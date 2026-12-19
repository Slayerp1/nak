use std::array;
use std::borrow::Cow;
use std::collections::HashMap;
use std::mem::offset_of;
use std::time::Instant;

use bytemuck::{Pod, Zeroable};

use super::*;
use crate::encoded_images::tests::{FILES, PNG, with_png_size};
use crate::glyphs::HostFonts;
use crate::measure::{measure, measure_timed_batch};
use crate::pages::{HostPage, build_status_page};
use crate::pipeline::filter_primitives;
use crate::renderer::{ImageTable, MAX_KEPT_BYTES};
use crate::sandbox::test_support::test_header;
use crate::scale::{CQ_PROGRESS_ONE, ZOOM_STEPS, compose_scale};
use crate::scroll::{
    HORIZONTAL, LANDED_AXIS, SCROLLBAR_BAND_PX, SavedScroll, ScrollOffset, ScrollTarget, THUMB_HOT_FILL,
    THUMB_REST_FILL, VERTICAL,
};
use crate::settings::SettingsState;
use crate::sim_world::SplitMix64;
use crate::text_edit::TextEdit;
use crate::view::image_decodes::ImageDecodes;
use nak_abi::element::{
    A11Y_BUSY, A11Y_DISABLED, A11Y_EXPANDABLE, A11Y_EXPANDED, A11Y_MODAL, A11Y_TAKES_POINTER, A11Y_TOGGLED,
    BORDER_BOTTOM, BORDER_LEFT, BORDER_TOP, CONTAINER_COL, CONTAINER_ROW, CURSOR_NOT_ALLOWED, CURSOR_POINTER, DIR_LTR,
    EXT_COLOR_FIELD, EXT_COLOR_FIELD_BLOCK_WORDS, EXT_IMAGE_BLOCK_WORDS, EXT_KEEPS_SCROLL, EXT_LABEL_FOR, EXT_LINK,
    EXT_LINK_BLOCK_WORDS, EXT_SLIDER, EXT_VIRTUAL_LIST_BLOCK_WORDS, FONT_PX_MASK, IMAGE_FIT_CONTAIN,
    MAX_EXT_RECORD_WORDS, PLACEMENT_TOP_LAYER, ROLE_BUTTON, ROLE_CHECKBOX, ROLE_DIALOG, ROLE_HEADING, ROLE_IMAGE,
    ROLE_LINK, ROLE_RADIO, ROLE_RADIO_GROUP, ROLE_SLIDER, ROLE_SWITCH, ROLE_TAB, ROLE_TABLE, TEXT_INPUT_HEADER_BYTES,
    WATCH_NONE, WATCH_SIZE_AND_VISIBILITY,
};
use nak_abi::frame::{FRAME_ELEMENTS_OFFSET, FRAME_OUTPUT_ACTIVE_BITS, calculate_max_watch_entries};
use nak_abi::icon;
use nak_abi::nak_file::{NakHeader, SectionLayout};
use nak_abi::queue::{
    MAX_LOG_BYTES, OP_ACTION, OP_CANCEL, OP_LOG_ERROR, OP_LOG_WARNING, OP_NAVIGATE_ROUTE, OP_QUERY,
    OP_SCROLL_INTO_VIEW, OP_STREAM_OPEN, OP_STREAM_READ, SQE_NO_0RTT, SQE_QUIC_ONLY, SQE_REPLACE_ROUTE,
    SQE_SCROLL_START, Sqe,
};
use nak_abi::wire::{MAX_SQE_META_BYTES, MAX_SQE_RECV_BYTES, MAX_SQE_SEND_BYTES_PER_FRAME};
use nak_ui::{
    BUTTON_HEIGHT, ButtonState, CHECKBOX_SIZE, Cursor, DISABLED_ALPHA, Ext, ICON_FONT_SIZE, IntoStyle,
    MAX_EXT_INDEX_RECORDS, Paint, Palette, SELECTION_COLOR, ScrollAlign, Style, Tone, Variant, id, item_id, item_index,
    with_alpha,
};

const CENTER_MAIN: u32 = ALIGN_CENTER << MAIN_ALIGN_SHIFT;
const CENTER_CROSS: u32 = ALIGN_CENTER << CROSS_ALIGN_SHIFT;
const MEASURED_FRAMES: u64 = 100;
const PAGE_ID: u64 = 9;
const MEASURED_TEXT_LINE: &str = "the quick brown fox jumps over the lazy dog 0123456789";
const HOST_BUTTON: u64 = id("go");
const HOST_ROOT_BG: u32 = 0x1E1E_2EFF;
const HOST_TEXT_COLOR: u32 = 0xCDD6_F4FF;
const HOST_U32_VALUES: [u32; 4] = [0, 9, 10, u32::MAX];
const FIELD: u64 = id("field");
const OTHER_FIELD: u64 = id("other_field");
const FILTER: u64 = id("page.filter");
const CARD: u64 = id("card");
const CARD_BUTTON: u64 = id("card_button");
const MENU_BUTTON: u64 = id("menu_button");
const MENU_PANEL: u64 = id("menu_panel");
const MENU_ITEM: u64 = id("menu_item");
const ROW: u64 = id("row");
const OTHER_ROW: u64 = id("other_row");
const PRESS_ONLY: u64 = id("press_only");
const PICTURE: u64 = id("picture");
const TAB: u64 = id("tab");
const TAB_CLOSE: u64 = id("tab_close");
const TAB_DOT_COLORS: [u32; 3] = [0xE619_4BFF, 0x3CB4_4BFF, 0x5B7B_F0FF];
pub(crate) const SCROLLED_LIST: u64 = id("scrolled_list");
const OTHER_SCROLLED_LIST: u64 = id("other_scrolled_list");
const THIRD_SCROLLED_LIST: u64 = id("third_scrolled_list");
const FOURTH_SCROLLED_LIST: u64 = id("fourth_scrolled_list");
const FIFTH_SCROLLED_LIST: u64 = id("fifth_scrolled_list");
const SIXTH_SCROLLED_LIST: u64 = id("sixth_scrolled_list");
const NESTED_ROWS: usize = 20;
const STICKY_LIST: u64 = id("sticky_list");
const TOP_BAR: u64 = id("top_bar");
const SECTION_HEADER_ID_NAME: &str = "section_header";
const HEADER_MARK: u64 = id("header_mark");
const FOOTED_LIST: u64 = id("footed_list");
const FOOTER: u64 = id("footer");
const LOW_HEADER_LIST: u64 = id("low_header_list");
const LOW_HEADER: u64 = id("low_header");
const SHORT_SECTION_LIST: u64 = id("short_section_list");
const LATE_HEADER: u64 = id("late_header");
const SHORT_CONTENT_LIST: u64 = id("short_content_list");
const DEEP_INSET_HEADER: u64 = id("deep_inset_header");
const STICKY_PAGE: u64 = id("sticky_page");
const WIDE_TABLE: u64 = id("wide_table");
const TABLE_HEAD: u64 = id("table_head");
const REGION_CELL_ID_NAME: &str = "region_cell";
const OUTER_LIST: u64 = id("outer_list");
const INNER_LIST: u64 = id("inner_list");
const INNER_HEAD: u64 = id("inner_head");
const STICKY_BAR: u64 = id("sticky_bar");
const BADGE: u64 = id("badge");
const BACKDROP: u64 = id("backdrop");
const MAP: u64 = id("map");
const MAP_CORNER: u64 = id("map_corner");
const MAP_HEAD_CELL_ID_NAME: &str = "map_head_cell";
const MAP_LABEL_ID_NAME: &str = "map_label";
const MAP_CELL_ID_NAME: &str = "map_cell";
const HEADED_LIST: u64 = id("headed_list");
const LIST_HEAD: u64 = id("list_head");
const LIST_ROW_ID_NAME: &str = "list_row";
const PADDED_LIST: u64 = id("padded_list");
const PADDED_HEAD: u64 = id("padded_head");
const PADDED_FOOT: u64 = id("padded_foot");
const PADDED_ROW_ID_NAME: &str = "padded_row";
const BOARD_LINE_ID_NAME: &str = "board_line";
const FLAT_LIST: u64 = id("flat_list");
const FLAT_ITEM_ID_NAME: &str = "flat_item";
const ANCHOR_OVERLAY: u64 = id("anchor_overlay");
const EMPTY_BOX: u64 = id("empty_box");
const BLOCK_LIST: u64 = id("block_list");
const BLOCK_ITEM_ID_NAME: &str = "block_item";
const BLOCK_WITH_ID: u64 = id("block_with_id");
const SPACED_LIST: u64 = id("spaced_list");
const SPACED_ITEM_ID_NAME: &str = "spaced_item";
const NESTING_LIST: u64 = id("nesting_list");
const NESTING_ITEM_ID_NAME: &str = "nesting_item";
const INNER_ITEM_ID_NAME: &str = "inner_item";
const SIDEWAYS_ROW: u64 = id("sideways_row");
const SIDEWAYS_CELL_ID_NAME: &str = "sideways_cell";
const KEPT_PAGE: u64 = id("kept_page");
const KEPT_ROW_ID_NAME: &str = "kept_row";
const VIRTUAL_LIST: u64 = id("virtual_list");
pub(crate) const VIRTUAL_ROW_ID_NAME: &str = "virtual_row";
const VIRTUAL_HEAD: u64 = id("virtual_head");
const TARGET_PAGE: u64 = id("target_page");
const TARGET_BAR: u64 = id("target_bar");
const TARGET_LIST: u64 = id("target_list");
const TARGET_ROW_ID_NAME: &str = "target_row";
const TARGET_STRIP: u64 = id("target_strip");
const TARGET_CELL_ID_NAME: &str = "target_cell";
const LATE_TARGET: u64 = id("late_target");
const ABSENT_LIST: u64 = id("absent_list");
const INTRO: u64 = id("intro");
const COMMENT_ID_NAME: &str = "comment";
const TWIN: u64 = id("twin");
const TOOLTIP_ANCHOR: u64 = id("tooltip_anchor");
const TOOLTIP_CHILD: u64 = id("tooltip_child");
const TWO_AXIS_LIST: u64 = id("two_axis_list");
const TWO_AXIS_ROW_ID_NAME: &str = "two_axis_row";
const LEAD_ROW_ID_NAME: &str = "lead_row";
pub(crate) const VIRTUAL_BOX: u64 = id("virtual_box");
pub(crate) const VIRTUAL_PAGE: u64 = id("virtual_page");
const PAGE_LIST: u64 = id("page_list");
const WRAPPED_CARD: u64 = id("wrapped_card");
const CUT_CARD: u64 = id("cut_card");
const DEEP_CUT_CARD: u64 = id("deep_cut_card");
const WRAPPED_PICTURE: u64 = id("wrapped_picture");
const CUT_PICTURE: u64 = id("cut_picture");
const SHADOW_LIST: u64 = id("shadow_list");
const SCROLLED_CARD: u64 = id("scrolled_card");
const PEEK_LIST: u64 = id("peek_list");
const PEEK_HEAD: u64 = id("peek_head");
const PEEK_CARD: u64 = id("peek_card");
const COLLAPSED_CARD: u64 = id("collapsed_card");
pub(crate) const VIRTUAL_LIST_H: u16 = 300;
pub(crate) const VIRTUAL_ROW_ESTIMATE: u32 = 40;
const VIRTUAL_SETTLE_FRAMES: usize = 8;
const FOCUS_AT_START: FocusedField = FocusedField {
    id: FIELD,
    caret: 0,
    anchor: 0,
    scroll_x: 0,
    scroll_y: 0,
    follows_caret: false,
};
const LIST_BORDER: u32 = 0x1111_11FF;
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
const SLIDER: u64 = id("slider");
const NOT_ALLOWED_RECORD: u32 = (CURSOR_NOT_ALLOWED as u32) << EXT_CURSOR_SHIFT;
const CQ_FLOOR: u16 = 100;
const CQ_CEIL: u16 = 300;
const CQ_TRACK: Style<Ext> = Style::new().col().cq_track(CQ_FLOOR, CQ_CEIL);
const HALF_PROGRESS: u32 = CQ_PROGRESS_ONE / 2;
const OUTER_TRACK: u8 = 1;
const INNER_TRACK: u8 = 2;
const OTHER_PALETTE: Palette = Palette {
    primary_hover: PAINT_BORDER,
    ..Palette::MOCHA
};
const TEXT_PALETTE: Palette = Palette {
    text: PAINT_BORDER,
    ..Palette::MOCHA
};
const CARD_ROWS: usize = 10_000;
const CARD_ROWS_WIDE_W: i32 = 1000;
const CARD_ROWS_NARROW_W: i32 = 300;
const MEASURED_CHAIN_FRAMES: u64 = 10;
const HIDDEN_BUTTON: u64 = id("hidden_button");
const HIDDEN_PANE: u64 = id("hidden_pane");
const HIDDEN_WATCHED: u64 = id("hidden_watched");
const HIDDEN_POPOVER: u64 = id("hidden_popover");
const HIDDEN_MODAL: u64 = id("hidden_modal");
const MODAL_BUTTON: u64 = id("modal_button");
const VISIBLE_BUTTON: u64 = id("visible_button");
const STATUS_LABEL: u64 = id("status_label");
const STATUS_ACTIONS: u64 = id("status_actions");
const PENDING_PATH: EncodedId = EncodedId {
    entry: [0; 2],
    generation: 1 << 63 | 1,
};
pub(crate) const PATH_RECORD: [u32; 5] = build_image_record(
    0,
    0,
    (IMAGE_MODE_BITS & !IMAGE_FIT_MASK) | IMAGE_FIT_NONE | IMAGE_SOURCE_PATH << IMAGE_SOURCE_SHIFT,
);
pub(crate) const PRIMITIVE_CAPACITY: usize = 1024;
const WIDE_GLYPH_PX: u16 = 16;
const WIDE_GLYPH_VIEW: [u16; 2] = [64, 48];
const FIELD_PAD: u16 = 5;
const RANDOM_TEXTS: usize = 20_000;
const UNEVEN_METRICS: UnevenMetrics = UnevenMetrics { space_26_6: 10 * 64 };

type ReadRequests = Result<Vec<(Sqe, Vec<u8>)>, LayoutError>;
type SqeEdit = fn(&mut Sqe);

#[derive(Default)]
struct DrawnGlyphs(String);

impl GlyphBitmaps for DrawnGlyphs {
    fn find_glyph(&mut self, ch: char, font_size: u16, phase: u8) -> Option<GlyphBitmap> {
        self.0.push(ch);
        DeterministicAtlas::default().find_glyph(ch, font_size, phase)
    }
    fn largest_ink_area(&self, font_size: u16) -> u64 {
        DeterministicAtlas::default().largest_ink_area(font_size)
    }
}

// Test metrics with a wide `m`, a narrow `i`, and configurable space width so line steps land on distinct characters.
#[derive(Copy, Clone)]
struct UnevenMetrics {
    space_26_6: i32,
}

impl FontMetrics for UnevenMetrics {
    type Size = Self;

    fn find_size(&mut self, _font_size: u16) -> &mut Self {
        self
    }

    fn find_fractional_size(&mut self, _font_size: u16, _px_26_6: u32) -> &mut Self {
        self
    }
}

impl SizeMetrics for UnevenMetrics {
    fn measure_advance_26_6(&mut self, ch: char) -> i32 {
        match ch {
            ' ' => self.space_26_6,
            'i' => 4 * 64,
            'm' => 12 * 64,
            '\u{6f22}' => 30 * 64,
            _ => 8 * 64 + 37,
        }
    }

    fn ascent(&self) -> i32 {
        10
    }

    fn line_height(&self) -> i32 {
        14
    }

    fn underline(&self) -> LineDecoration {
        DeterministicAtlas::default().underline()
    }

    fn strikethrough(&self) -> LineDecoration {
        DeterministicAtlas::default().strikethrough()
    }
}

#[derive(Default)]
struct WideGlyphs {
    largest_ink_area: u64,
    lookups: usize,
}

impl GlyphBitmaps for WideGlyphs {
    fn find_glyph(&mut self, _ch: char, _font_size: u16, _phase: u8) -> Option<GlyphBitmap> {
        self.lookups += 1;
        self.largest_ink_area = u64::from(WIDE_GLYPH_PX) * u64::from(WIDE_GLYPH_PX);
        Some(GlyphBitmap {
            width: WIDE_GLYPH_PX,
            height: WIDE_GLYPH_PX,
            atlas_offset: 64,
            ..GlyphBitmap::default()
        })
    }

    fn largest_ink_area(&self, _font_size: u16) -> u64 {
        self.largest_ink_area
    }
}

fn solve_wide_glyphs(solver: &mut LayoutSolver, fonts: &mut Fonts<DeterministicAtlas, WideGlyphs>) -> [u64; 3] {
    let [width, height] = WIDE_GLYPH_VIEW.map(i32::from);
    let mut primitives = vec![GpuPrimitive::default(); 2_000];
    let solved = solver.solve(
        ClipRect::from_viewport(0, 0, width, height),
        &ScrollStates::default(),
        -1,
        -1,
        0,
        None,
        None,
        fonts,
        &mut primitives,
    );
    assert!(solved.is_past_pixel_budget);
    let charged = (primitives[..solved.emitted_primitives].iter())
        .map(GpuPrimitive::calculate_drawn_area)
        .sum();
    let budget = MAX_DRAWN_VIEW_AREAS * (width * height) as u64;
    [charged, budget, solved.emitted_primitives as u64]
}

/// `DeterministicAtlas` with a count of the advances it measured.
#[derive(Default)]
struct CountingAtlas {
    atlas: DeterministicAtlas,
    advances: usize,
}

impl FontMetrics for CountingAtlas {
    type Size = Self;

    fn find_size(&mut self, font_size: u16) -> &mut Self {
        self.atlas.find_size(font_size);
        self
    }

    fn find_fractional_size(&mut self, font_size: u16, px_26_6: u32) -> &mut Self {
        self.atlas.find_fractional_size(font_size, px_26_6);
        self
    }
}

impl SizeMetrics for CountingAtlas {
    fn measure_advance_26_6(&mut self, ch: char) -> i32 {
        self.advances += 1;
        self.atlas.measure_advance_26_6(ch)
    }

    fn ascent(&self) -> i32 {
        self.atlas.ascent()
    }

    fn line_height(&self) -> i32 {
        self.atlas.line_height()
    }

    fn underline(&self) -> LineDecoration {
        self.atlas.underline()
    }

    fn strikethrough(&self) -> LineDecoration {
        self.atlas.strikethrough()
    }
}

/// The scroll states of a solve with the root scrolled to `scroll_y`, which moves the page when the root has `LAYOUT_SCROLL_Y`.
pub(crate) fn scroll_root(solver: &LayoutSolver, scroll_y: i32) -> ScrollStates {
    let root_id = solver.elements().first().map_or(0, |root| root.id);
    ScrollStates::with_offset(root_id, VERTICAL, scroll_y)
}

/// A page of a box, a list with `list_flags` of `rows` rows of 900 by 40 px in a box of 600 by 300 px with the id
/// `SCROLLED_LIST` when `has_list` holds, and a box of 2000 px, under a root with `root_flags`.
pub(crate) fn build_list_frame(rows: usize, has_list: bool, root_flags: u32, list_flags: u32) -> Vec<UiElement> {
    let element = |parent_index: u32, width: u16, height: u16| UiElement {
        parent_index,
        width,
        height,
        bg_color: 0x2020_20FF,
        ..UiElement::default()
    };
    let root = UiElement {
        layout_flags: CONTAINER_COL | root_flags,
        ..element(u32::MAX, 0, 0)
    };
    let list = UiElement {
        id: SCROLLED_LIST,
        layout_flags: CONTAINER_COL | list_flags,
        ..element(0, 600, 300)
    };
    let mut elements = vec![root, element(0, 100, 100)];
    if has_list {
        elements.push(list);
        elements.extend((0..rows).map(|_| element(2, 900, 40)));
    }
    elements.push(element(0, 100, 2000));
    elements
}

/// The thumbs of `prims` that start inside `rect`, found by their colors at rest and in the hover.
pub(crate) fn collect_thumbs(prims: &[GpuPrimitive], rect: NodeRect) -> Vec<GpuPrimitive> {
    let fills = [THUMB_REST_FILL, THUMB_HOT_FILL];
    (prims.iter().copied())
        .filter(|primitive| {
            let [x, y] = primitive.pos.map(|at| at as i32);
            primitive.kind_and_offset >> 24 == PRIM_KIND_BOX
                && fills.contains(&primitive.bg_color)
                && (rect.x..rect.x + rect.w).contains(&x)
                && (rect.y..rect.y + rect.h).contains(&y)
        })
        .collect()
}

pub(crate) fn collect_dot_colors(solver: &LayoutSolver, root: usize) -> Vec<u32> {
    let is_dot = |&index: &usize| {
        let rect = solver.node_rect(index);
        let radius = i32::from(solver.elements()[index].corner_radius);
        rect.w > 0 && rect.w == rect.h && radius == (rect.w + 1) / 2
    };
    (collect_subtree(solver, root).into_iter())
        .filter(is_dot)
        .map(|index| solver.elements()[index].bg_color)
        .collect()
}

pub(crate) fn collect_subtree(solver: &LayoutSolver, root: usize) -> Vec<usize> {
    let mut subtree = vec![root];
    for (index, element) in solver.elements().iter().enumerate().skip(root + 1) {
        if subtree.contains(&(element.parent_index as usize)) {
            subtree.push(index);
        }
    }
    subtree.split_off(1)
}

pub(crate) fn has_cut_line(solver: &LayoutSolver, index: usize, metrics: &mut impl FontMetrics) -> bool {
    let inner_w = solver.solved_nodes()[index].inner_w;
    let mut is_cut = false;
    solver.for_each_visible_element_line(index, metrics, |size, line| {
        let line_w = measure_unwrapped_text(size, line.text.trim_end(), true).w;
        is_cut |= line.ellipsis.is_some() || line_w > inner_w;
    });
    is_cut
}

impl LayoutSolver {
    pub(crate) fn capture_and_validate_pass0(
        &mut self,
        arena: &GuestArena,
        viewport: [u16; 2],
        images: &mut EncodedImages,
    ) -> Result<(), LayoutError> {
        let mut frame = CapturedFrame::default();
        self.swap_frame(&mut frame);
        frame.capture_and_validate_pass0(arena, viewport, images, &mut SqeList::default())?;
        self.swap_frame(&mut frame);
        Ok(())
    }

    /// The width and the height of the pixels of the picture `index`.
    pub(crate) fn read_pixels_size(&self, index: usize) -> [u32; 2] {
        self.frame.read_image_size(index).src.map(|side| side as u32)
    }
}

#[repr(C, align(64))]
#[derive(Copy, Clone, Pod, Zeroable)]
struct Line([u8; 64]);

#[rustfmt::skip]
pub(crate) struct TestArena {
    lines             : Vec<Line>,
    header            : NakHeader,
    pub(crate) layout : SectionLayout,
    ext               : [u32; 2],
    title_offset      : u32,
    title_len         : u16,
}

impl TestArena {
    pub(crate) fn new() -> Self {
        Self::with_rodata_size(4096)
    }

    pub(crate) fn with_rodata_size(rodata_size: u32) -> Self {
        let mut header = test_header(4, rodata_size, 64);
        header.frame_arena_size = 8 * 1024 * 1024;
        header.heap_size = 16 * 1024;
        let layout = SectionLayout::from_header(&header).unwrap();
        let len = (layout.heap_offset + layout.heap_size) as usize;
        Self {
            lines: bytemuck::zeroed_vec(len.div_ceil(64)),
            header,
            layout,
            ext: [0, 0],
            title_offset: 0,
            title_len: 0,
        }
    }

    fn as_bytes_mut(&mut self) -> &mut [u8] {
        bytemuck::cast_slice_mut(&mut self.lines)
    }

    pub(crate) fn view(&self) -> GuestArena<'_> {
        GuestArena::from_slice(bytemuck::cast_slice(&self.lines), &self.header)
    }

    fn write_frame_header(&mut self, element_count: u32, frame_bytes_used: u32) {
        let [ext_offset, ext_count] = self.ext;
        let context = FrameContext {
            element_count,
            frame_bytes_used,
            ext_offset,
            ext_count,
            title_offset: self.title_offset,
            title_len: self.title_len,
            ..Default::default()
        };
        let start = self.layout.frame_arena_offset as usize;
        let end = start + FRAME_ELEMENTS_OFFSET as usize;
        self.as_bytes_mut()[start..end].copy_from_slice(bytemuck::bytes_of(&context));
    }

    pub(crate) fn capture(
        &mut self,
        solver: &mut LayoutSolver,
        elements: &[UiElement],
        frame_bytes_used: u32,
    ) -> Result<(), LayoutError> {
        self.capture_with_images(solver, elements, frame_bytes_used, &mut EncodedImages::default())
    }

    pub(crate) fn capture_with_images(
        &mut self,
        solver: &mut LayoutSolver,
        elements: &[UiElement],
        frame_bytes_used: u32,
        images: &mut EncodedImages,
    ) -> Result<(), LayoutError> {
        self.capture_at(solver, elements, frame_bytes_used, 0, images)
    }

    /// Captures a frame that a render job runs at `now_us` of the clock of the Shell.
    pub(crate) fn capture_at(
        &mut self,
        solver: &mut LayoutSolver,
        elements: &[UiElement],
        frame_bytes_used: u32,
        now_us: u64,
        images: &mut EncodedImages,
    ) -> Result<(), LayoutError> {
        self.write_frame_header(elements.len() as u32, frame_bytes_used);
        let start = (self.layout.frame_arena_offset + FRAME_ELEMENTS_OFFSET) as usize;
        let bytes: &[u8] = bytemuck::cast_slice(elements);
        self.as_bytes_mut()[start..start + bytes.len()].copy_from_slice(bytes);
        images.start_frame(now_us);
        solver.capture_and_validate_pass0(&self.view(), [0, 0], images)
    }

    pub(crate) fn write_words(&mut self, offset: u32, words: &[u32]) {
        self.write_bytes(offset, bytemuck::cast_slice(words));
    }

    pub(crate) fn write_bytes(&mut self, offset: u32, bytes: &[u8]) {
        let start = offset as usize;
        self.as_bytes_mut()[start..start + bytes.len()].copy_from_slice(bytes);
    }

    /// Writes `words` as the ext table at the end of the Frame Arena and returns the bytes of the frame tail it takes.
    pub(crate) fn write_ext_table(&mut self, words: &[u32]) -> u32 {
        let bytes = size_of_val(words) as u32;
        let table = self.layout.frame_arena_offset + self.layout.frame_arena_size - bytes;
        self.write_words(table, words);
        self.ext = [table, words.len() as u32];
        bytes
    }

    pub(crate) fn write_text_input(&mut self, offset: u32, len: u32, bytes: &[u8]) {
        let start = offset as usize;
        let header_end = start + TEXT_INPUT_HEADER_BYTES;
        let memory = self.as_bytes_mut();
        memory[start..header_end].copy_from_slice(&len.to_le_bytes());
        memory[header_end..header_end + bytes.len()].copy_from_slice(bytes);
    }
}

pub(crate) struct HostFrame {
    arena: TestArena,
    elements: Vec<UiElement>,
    frame_bytes_used: u32,
}

impl HostFrame {
    pub(crate) fn capture(&mut self, solver: &mut LayoutSolver) -> Result<(), LayoutError> {
        self.arena.capture(solver, &self.elements, self.frame_bytes_used)
    }
}

fn measure_pixels_pass0(width: u32, height: u32) {
    let bytes = width * height * 4;
    let mut arena = TestArena::new();
    let table_bytes = arena.write_ext_table(&build_image_record(width, height, 0));
    let frame_end = arena.layout.frame_arena_offset + arena.layout.frame_arena_size - table_bytes;
    let pixels = (frame_end - bytes) & !63;
    arena.as_bytes_mut()[pixels as usize..frame_end as usize].fill(0x5A);
    let picture = UiElement {
        parent_index: u32::MAX,
        layout_flags: PIXELS_LEAF,
        text_offset: pixels,
        text_len: bytes,
        ext_index: 1,
        ..UiElement::default()
    };
    let mut solver = LayoutSolver::new();
    arena
        .capture(&mut solver, &[picture], frame_end + table_bytes - pixels)
        .unwrap();
    let view = arena.view();
    let name = format!("Pass 0 of one {width}x{height} pixels element");
    measure(&name, "byte", || {
        for _ in 0..MEASURED_FRAMES {
            solver
                .capture_and_validate_pass0(&view, [0, 0], &mut EncodedImages::default())
                .unwrap();
        }
        MEASURED_FRAMES * u64::from(bytes)
    });
}

fn measure_text_lines(name: &str, is_selected: bool) {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().col(), |ui| {
        for _ in 0..3_000 {
            let style = Style::new().font_size(16).text_color(HOST_TEXT_COLOR);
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
    let mut prims = vec![GpuPrimitive::default(); 200_000];
    measure(name, "primitive", || {
        let mut emitted = 0;
        for _ in 0..MEASURED_FRAMES {
            solver.clear_solve();
            emitted += solver
                .solve(
                    viewport,
                    &ScrollStates::default(),
                    -1,
                    -1,
                    0,
                    selection,
                    None,
                    &mut DeterministicFonts::default(),
                    &mut prims,
                )
                .emitted_primitives as u64;
        }
        emitted
    });
}

// 10,000 cards in a column that is a track, each with a padding and a title that follow it or, with `is_fluid` off, with the
// same lengths at full size
fn write_track_cards(solver: &mut LayoutSolver, is_fluid: bool) {
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().col().cq_track(600, 1400), |ui| {
        let card = Style::new().col().w(200).bg(HOST_ROOT_BG);
        let title = Style::new().text_color(HOST_TEXT_COLOR);
        let [card, title] = match is_fluid {
            true => [card.cq_pad(4, 8), title.cq_font_size(12, 16)],
            false => [card.pad(8).to_ext(), title.font_size(16).to_ext()],
        };
        let [card, title] = [card, title].map(|style| ui.bake(style));
        for _ in 0..10_000 {
            ui.container(card, |ui| {
                ui.text(title, "Card title");
            });
        }
    });
}

fn measure_track_cards(is_fluid: bool, cards: &str) {
    let rest = ScrollStates::default();
    let mut solver = LayoutSolver::new();
    write_track_cards(&mut solver, is_fluid);
    let elements = solver.elements().len() as u64;
    let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
    let mut solve = |solver: &mut LayoutSolver, view_w| {
        let viewport = ClipRect::from_viewport(0, 0, view_w, 800);
        let fonts = &mut DeterministicFonts::default();
        solver.solve(viewport, &rest, -1, -1, 0, None, None, fonts, &mut prims);
    };
    let name = format!("layout Passes 1..4, 10,000 {cards}");
    measure(&name, "element", || {
        for _ in 0..MEASURED_FRAMES {
            solver.clear_solve();
            solve(&mut solver, 1280);
        }
        MEASURED_FRAMES * elements
    });
    let name = format!("layout Passes 2..4, 10,000 {cards}, 1280 and 1279 px");
    measure(&name, "element", || {
        for frame in 0..MEASURED_FRAMES {
            solve(&mut solver, 1280 - (frame % 2) as i32);
        }
        MEASURED_FRAMES * elements
    });
}

fn measure_fluid_titles(title: &str, style_count: u16, view_ws: [i32; 2], name: &str) {
    let rest = ScrollStates::default();
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().col().cq_track(600, 1400), |ui| {
        let card = ui.bake(Style::new().col().w(200).bg(HOST_ROOT_BG).cq_pad(4, 8));
        let title_style = |step| {
            Style::new()
                .text_color(HOST_TEXT_COLOR)
                .cq_font_size(12 + step, 16 + step)
                .cq_linear()
        };
        let titles: Vec<Style> = (0..style_count).map(|step| ui.bake(title_style(step))).collect();
        for index in 0..10_000 {
            ui.container(card, |ui| {
                ui.text(titles[index % titles.len()], title);
            });
        }
    });
    let elements = solver.elements().len() as u64;
    let fonts = &mut HostFonts::with_empty_system();
    let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
    let name = format!("layout Passes 2..4, 10,000 cards on a track, {name}");
    measure(&name, "element", || {
        for frame in 0..MEASURED_FRAMES {
            let viewport = ClipRect::from_viewport(0, 0, view_ws[frame as usize % 2], 800);
            solver.solve(viewport, &rest, -1, -1, 0, None, None, fonts, &mut prims);
        }
        MEASURED_FRAMES * elements
    });
}

fn measure_card_board(board: Style, cards: &str) {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    ui.container(board.scroll_y(), |ui| {
        let card = Style::new().col().w(200).expand_w().pad(8).bg(HOST_ROOT_BG);
        let text = Style::new().wrap().expand_w().font_size(14);
        for _ in 0..10_000 {
            ui.container(card, |ui| {
                ui.text(text.text_color(HOST_TEXT_COLOR), MEASURED_TEXT_LINE);
            });
        }
    });
    let elements = solver.elements().len() as u64;
    let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
    let mut solve = |solver: &mut LayoutSolver, view_w, scrolls: &ScrollStates| {
        let viewport = ClipRect::from_viewport(0, 0, view_w, 800);
        solver.solve(
            viewport,
            scrolls,
            -1,
            -1,
            0,
            None,
            None,
            &mut DeterministicFonts::default(),
            &mut prims,
        )
    };
    let top = ScrollStates::default();
    solve(&mut solver, 1000, &top);
    let middle = scroll_root(&solver, solver.calculate_root_content_h() / 2);
    let scrolls = [&top, &middle];
    let name = format!("layout Passes 1..4, 10,000 {cards}");
    measure(&name, "element", || {
        for _ in 0..MEASURED_FRAMES {
            solver.clear_solve();
            solve(&mut solver, 1000, &top);
        }
        MEASURED_FRAMES * elements
    });
    let name = format!("layout place and emit, 10,000 {cards}, top and middle");
    measure(&name, "element", || {
        for frame in 0..MEASURED_FRAMES {
            solve(&mut solver, 1000, scrolls[(frame % 2) as usize]);
        }
        MEASURED_FRAMES * elements
    });
    let name = format!("layout Passes 2..4, 10,000 {cards}, 1000 and 999 px");
    measure(&name, "element", || {
        for frame in 0..MEASURED_FRAMES {
            solve(&mut solver, 1000 - (frame % 2) as i32, &top);
        }
        MEASURED_FRAMES * elements
    });
}

fn build_card_list(cards: usize) -> Vec<UiElement> {
    let mut elements = Vec::with_capacity(cards + 1);
    elements.push(UiElement {
        parent_index: u32::MAX,
        layout_flags: CONTAINER_COL | LAYOUT_SCROLL_Y,
        bg_color: 0x11111BFF,
        ..Default::default()
    });
    for index in 1..=cards {
        elements.push(UiElement {
            id: index as u64,
            parent_index: 0,
            layout_flags: LAYOUT_EXPAND_W,
            height: 80,
            bg_color: 0x1E1E2EFF,
            shadow_blur: 4,
            a11y_flags: A11Y_TAKES_POINTER,
            ..Default::default()
        });
    }
    elements
}

fn build_layout_tour(solver: &mut LayoutSolver) {
    let words = "word ".repeat(12);
    let text = Style::new().font_size(14).text_color(HOST_TEXT_COLOR);
    let mut ui = solver.begin_host_frame(0);
    let field = ui.style_text_field(FIELD);
    let area = ui.style_text_area(OTHER_FIELD).h(32);
    ui.container(Style::new().col().scroll_y().pad(8).gap(8).bg(HOST_ROOT_BG), |ui| {
        ui.container(Style::new().row().expand_w().gap(8), |ui| {
            ui.element(Style::new().w(16).h(16).bg(HOST_ROOT_BG));
            ui.text(text.wrap().expand_w(), &words);
            let card = Style::new().row().pad(4).bg(HOST_ROOT_BG).id(CARD).takes_pointer();
            ui.container(card.hover(Paint::new().border(PAINT_BORDER, 2).shadow(6)), |ui| {
                ui.button(CARD_BUTTON, "go", Variant::Primary);
            });
        });
        let wrap_row = Style::new().row().wrap().center_main().expand_w().gap(8);
        ui.container(wrap_row, |ui| {
            for width in [120, 90, 150, 60] {
                ui.element(Style::new().w(width).h(width / 3).bg(HOST_ROOT_BG));
            }
        });
        ui.container(Style::new().masonry().expand_w().gap(8), |ui| {
            for height in [40, 20, 30, 50] {
                ui.element(Style::new().w(100).expand_w().h(height).bg(HOST_ROOT_BG));
            }
        });
        ui.container(Style::new().col().center_cross().h(120).gap(4), |ui| {
            ui.element(Style::new().expand_h().w(50).bg(HOST_ROOT_BG));
            ui.text(text, "between");
            ui.element(Style::new().expand_h().w(30).bg(HOST_ROOT_BG));
        });
        ui.container(Style::new().row().center_cross().expand_w().gap(8), |ui| {
            ui.text(text, "name");
            ui.text_field_copy(field, "a field of one line");
        });
        ui.text_field_copy(area, &words);
        ui.pixels(Style::new(), &[], 64, 32, "");
        ui.container(Style::new().row().expand_w().gap(8), |ui| {
            for permille in [333, 250] {
                ui.element(Style::new().w_permille(permille).h(12).bg(HOST_ROOT_BG));
            }
            ui.element(Style::new().expand_w().h(12).bg(HOST_ROOT_BG));
        });
        let corner = Style::new().overlay().anchor_right().w(30).h(30);
        ui.element(corner.bg(HOST_ROOT_BG));
        let band = Style::new().overlay().anchor_center_y().expand_w().h(20);
        ui.element(band.bg(HOST_ROOT_BG));
        ui.container(Style::new().row().gap(8), |ui| {
            ui.text(text.wrap(), &words);
            ui.text(text, "end");
        });
    });
}

fn write_widths_with_no_sharing(ui: &mut Ui<&mut LayoutSolver>) {
    let node = Style::new().h(10).bg(HOST_ROOT_BG);
    ui.element(node.w(300).max_w(200));
    ui.element(node.w(100).min_w(150));
    ui.text(Style::new().font_size(10).max_w(50), &"word ".repeat(10));
    ui.element(node.w(100).min_w(150).max_w(120));
    ui.container(Style::new().col().w(500), |ui| {
        ui.element(node.expand_w().max_w(320));
        ui.element(node.w_permille(800).max_w(300));
    });
    ui.container(Style::new().col().w(100), |ui| {
        ui.text(Style::new().font_size(10).min_w(180), "ab");
    });
}

fn write_rows_that_share_up_to_caps(ui: &mut Ui<&mut LayoutSolver>) {
    let expanding = Style::new().expand_w().h(10).bg(HOST_ROOT_BG);
    ui.container(Style::new().row().w(2000), |ui| {
        ui.element(expanding);
        ui.element(expanding.max_w(600));
        ui.element(expanding);
    });
    ui.container(Style::new().row().w(1001), |ui| {
        ui.element(expanding.max_w(100));
        ui.element(expanding.max_w(700));
        ui.element(expanding);
    });
    ui.container(Style::new().row().w(500), |ui| {
        ui.element(expanding.min_w(120));
        ui.element(expanding);
    });
    ui.container(Style::new().row().center_main().w(1000), |ui| {
        ui.element(expanding.max_w(200));
        ui.element(expanding.max_w(200));
    });
    ui.container(Style::new().row().center_main().w(1000), |ui| {
        ui.element(Style::new().w_permille(500).max_w(150).h(10));
        ui.element(expanding.max_w(200));
        ui.element(expanding.max_w(200));
    });
    ui.container(Style::new().row(), |ui| {
        ui.container(Style::new().col().expand_w().min_w(120), |ui| {
            ui.element(Style::new().w(150).h(10));
        });
        ui.element(expanding.w(40));
    });
}

fn write_row_in_deficit_with_a_least_width(ui: &mut Ui<&mut LayoutSolver>) {
    let wrap = Style::new().wrap().font_size(10);
    ui.container(Style::new().row().w(250), |ui| {
        ui.text(wrap.min_w(120), &"word ".repeat(4));
        ui.text(wrap, &"word ".repeat(10));
        ui.element(Style::new().expand_w().min_w(60).h(10));
    });
}

fn write_heights_with_bounds(ui: &mut Ui<&mut LayoutSolver>) {
    let node = Style::new().w(10).bg(HOST_ROOT_BG);
    let expanding = node.h(10).expand_h();
    ui.element(node.h(20).min_h(30));
    ui.container(Style::new().col().max_h(50), |ui| {
        ui.element(node.h(40));
        ui.element(node.h(40));
    });
    ui.container(Style::new().row().h(80), |ui| {
        ui.element(node.expand_h().max_h(50));
    });
    ui.container(Style::new().col().h(101), |ui| {
        ui.element(expanding.max_h(30));
        ui.element(expanding);
        ui.element(expanding);
    });
    ui.container(Style::new().col().center_main().h(100), |ui| {
        ui.element(expanding.max_h(20));
        ui.element(expanding.max_h(30));
    });
    ui.element(node.overlay().expand_h().max_h(70));
}

fn write_fluid_masonry<E: Copy>(ui: &mut Ui<&mut LayoutSolver>, card: Style<E>)
where
    Style<E>: IntoStyle,
{
    ui.container(Style::new().masonry().expand_w().gap(10), |ui| {
        for height in [40, 60, 30, 50, 20] {
            ui.element(card.h(height));
        }
    });
}

fn write_wrap_row_of_every_kind(ui: &mut Ui<&mut LayoutSolver>, row: Style) {
    let words = "word ".repeat(8);
    ui.container(row, |ui| {
        ui.element(Style::new().w(90).h(10));
        ui.element(Style::new().w(40).expand_w().expand_h().h(10));
        ui.element(Style::new().min_w(30).max_w(120).expand_w().h(10));
        ui.text(Style::new().wrap().font_size(10), &words);
        ui.text(Style::new().wrap().expand_w().max_w(150).font_size(10), &words);
        ui.element(Style::new().w_permille(300).h(10));
        ui.container(Style::new().col().expand_w(), |ui| {
            ui.element(Style::new().w(70).h(10));
        });
        ui.text(Style::new().wrap().expand_w().font_size(10), "ab cd");
        ui.element(Style::new().expand_w().h(10));
    });
}

fn collect_spans(solver: &LayoutSolver, indices: Range<usize>) -> Vec<[i32; 3]> {
    indices
        .map(|index| {
            let rect = solver.node_rect(index);
            [rect.x, rect.y, rect.w]
        })
        .collect()
}

fn collect_listed_spans(solver: &LayoutSolver, indices: &[usize]) -> Vec<[i32; 3]> {
    indices
        .iter()
        .flat_map(|&index| collect_spans(solver, index..index + 1))
        .collect()
}

fn solve_drawn_glyphs(
    solver: &mut LayoutSolver,
    selection: Option<TextSelection>,
    focus: Option<FocusedField>,
) -> (String, Vec<GpuPrimitive>) {
    let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
    let mut fonts = Fonts {
        metrics: DeterministicAtlas::default(),
        glyphs: DrawnGlyphs::default(),
    };
    let solved = solver.solve(
        ClipRect::from_viewport(0, 0, 300, 300),
        &ScrollStates::default(),
        -1,
        -1,
        0,
        selection,
        focus,
        &mut fonts,
        &mut prims,
    );
    let glyphs = filter_primitives(&prims[..solved.emitted_primitives], PRIM_KIND_GLYPH_GRAY);
    (fonts.glyphs.0, glyphs.into_iter().copied().collect())
}

// Solves a field of `style` around `text` in a box `inner_w` wide and returns the caret at the byte `caret`.
fn solve_field_caret(solver: &mut LayoutSolver, style: Style, text: &str, inner_w: u16, caret: usize) -> ClipRect {
    let mut ui = solver.begin_host_frame(0);
    let field = style.id(FIELD).text_color(HOST_TEXT_COLOR).pad(FIELD_PAD);
    ui.container(Style::new(), |ui| {
        ui.text_field_copy(field.w(inner_w + 2 * FIELD_PAD).h(100), text)
    });
    let mut fonts = Fonts {
        metrics: UNEVEN_METRICS,
        glyphs: DeterministicAtlas::default(),
    };
    solver.solve(
        ClipRect::from_viewport(0, 0, 300, 300),
        &ScrollStates::default(),
        -1,
        -1,
        0,
        None,
        Some(focus_at(caret)),
        &mut fonts,
        &mut vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY],
    );
    solver.caret_rect().unwrap()
}

fn focus_at(caret: usize) -> FocusedField {
    FocusedField {
        caret,
        anchor: caret,
        ..FOCUS_AT_START
    }
}

// Reference line breaker following the wrapping rules directly, recomputing each line width from its start.
fn break_text_plainly(text: &str, mut metrics: UnevenMetrics, limit_px: i64) -> Vec<Range<usize>> {
    let mut lines = Vec::new();
    let mut offset = 0;
    for para in text.split('\n') {
        let chars: Vec<(usize, char)> = para.char_indices().collect();
        let byte = |at: usize| offset + chars.get(at).map_or(para.len(), |&(byte, _)| byte);
        let mut fits = |range: Range<usize>| {
            let advances = chars[range].iter().map(|&(_, ch)| metrics.measure_advance_26_6(ch));
            advances.sum::<i32>() <= limit_px as i32 * 64
        };
        let is_space = |at: usize| chars[at].1 == ' ';
        let mut start = 0;
        while let Some(over) = (start + 1..chars.len()).find(|&at| !is_space(at) && !fits(start..at + 1)) {
            let next = (start..over).rfind(|&at| is_space(at)).map(|space| space + 1);
            let mut end = next.unwrap_or(over);
            while next.is_some() && end > start && is_space(end - 1) {
                end -= 1;
            }
            lines.push(byte(start)..byte(end));
            start = next.unwrap_or(over);
        }
        let mut end = chars.len();
        while end > start && is_space(end - 1) && !fits(start..end) {
            end -= 1;
        }
        lines.push(byte(start)..byte(end));
        offset += para.len() + 1;
    }
    lines
}

fn solve_at(solver: &mut LayoutSolver, view_w: i32, scroll_y: i32) {
    solve_view(solver, ClipRect::from_viewport(0, 0, view_w, 300), scroll_y);
}

fn solve_view(solver: &mut LayoutSolver, viewport: ClipRect, scroll_y: i32) {
    solver.solve(
        viewport,
        &scroll_root(solver, scroll_y),
        -1,
        -1,
        0,
        None,
        None,
        &mut DeterministicFonts::default(),
        &mut [],
    );
}

fn collect_zoom_scales(others: &[u16]) -> Vec<u16> {
    let mut scales: Vec<u16> = [1000, 1250, 1500]
        .into_iter()
        .flat_map(|display| ZOOM_STEPS.map(|zoom_pct| compose_scale(display, zoom_pct)))
        .chain(others.iter().copied())
        .collect();
    scales.sort_unstable();
    scales.dedup();
    scales
}

fn solve_painted(solver: &mut LayoutSolver, [pointer_x, pointer_y]: [i32; 2], pressed_id: u64) -> Vec<GpuPrimitive> {
    let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
    let viewport = ClipRect::from_viewport(0, 0, 400, 300);
    let solved = solver.solve(
        viewport,
        &ScrollStates::default(),
        pointer_x,
        pointer_y,
        pressed_id,
        None,
        None,
        &mut DeterministicFonts::default(),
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
    let rect = solver.node_rect(index);
    [rect.x + rect.w / 2, rect.y + rect.h / 2]
}

fn collect_focus_rings(solver: &LayoutSolver, index: usize, view_rect: ClipRect) -> Vec<GpuPrimitive> {
    let mut rings = Vec::new();
    solver.for_each_focus_ring(index, view_rect, &mut |ring| rings.push(ring));
    rings
}

fn find_focus_ring(solver: &LayoutSolver, index: usize, view_rect: ClipRect) -> Option<GpuPrimitive> {
    let rings = collect_focus_rings(solver, index, view_rect);
    assert!(rings.len() <= 1, "element {index} has {} rings", rings.len());
    rings.first().copied()
}

pub(crate) fn find_element(solver: &LayoutSolver, id: u64) -> usize {
    let elements = solver.elements();
    elements.iter().position(|element| element.id == id).unwrap()
}

fn read_record(solver: &LayoutSolver, index: usize) -> &[u32] {
    match solver.elements()[index].ext_index as usize {
        0 => &[],
        ext_index => {
            let record = &solver.frame.ext_words[ext_index - 1..];
            &record[..count_ext_record_words(record).unwrap()]
        }
    }
}

fn find_text_hit(
    solver: &LayoutSolver,
    [pointer_x, pointer_y]: [i32; 2],
    extends_selection: bool,
) -> Option<(&str, usize)> {
    let hit = solver.find_text_pos_at(
        pointer_x,
        pointer_y,
        extends_selection,
        false,
        &mut DeterministicAtlas::default(),
    )?;
    let text = solver.element_text(hit.pos.element_index);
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
    let [pointer_x, pointer_y] = pointer;
    let collect_state = |solver: &LayoutSolver| {
        let nodes = (0..solver.count_solved_nodes())
            .map(|index| (solver.node_rect(index), solver.node_clip(index)))
            .collect::<Vec<_>>();
        let field = (solver.field_scroll(), solver.field_max_scroll(), solver.caret_rect());
        let hit = (
            solver.find_hot_id(pointer_x, pointer_y),
            solver.find_topmost_index_at(pointer_x, pointer_y),
        );
        (nodes, field, hit)
    };
    assert_eq!(collect_state(kept), collect_state(&fresh));
}

/// The ext record of a picture of `width` by `height` pixels whose word 1 is `mode`.
pub(crate) const fn build_image_record(width: u32, height: u32, mode: u32) -> [u32; 5] {
    [EXT_IMAGE, width | height << 16, mode, 0, 0]
}

/// The size a `PRIM_KIND_IMAGE` draws its picture at, from its low 16 and its high 4 bits.
pub(crate) fn read_image_dest(primitive: &GpuPrimitive) -> [u32; 2] {
    let fields = primitive.border_width_and_sides;
    let low = primitive.shadow_blur;
    [
        low & 0xFFFF | (fields >> 24 & 0xF) << 16,
        low >> 16 | (fields >> 28) << 16,
    ]
}

pub(crate) fn capture_host_frame(solver: &mut LayoutSolver, write: impl FnOnce(&mut Ui<&mut LayoutSolver>)) {
    build_host_frame(write).capture(solver).unwrap();
}

pub(crate) fn build_host_frame(write: impl FnOnce(&mut Ui<&mut LayoutSolver>)) -> HostFrame {
    let mut arena = TestArena::new();
    let layout = arena.layout;
    let mut host = LayoutSolver::new();
    write(&mut host.begin_host_frame(0));
    let text = host.frame.text_scratch.as_bytes();
    let text_at = layout.heap_offset as usize;
    arena.as_bytes_mut()[text_at..text_at + text.len()].copy_from_slice(text);
    let ext_words = &host.frame.ext_words;
    let frame_bytes_used = (ext_words.len() * size_of::<u32>()) as u32;
    if !ext_words.is_empty() {
        let table = layout.frame_arena_offset + layout.frame_arena_size - frame_bytes_used;
        arena.write_words(table, ext_words);
        arena.ext = [table, ext_words.len() as u32];
    }
    let elements: Vec<UiElement> = (host.elements().iter())
        .map(|element| UiElement {
            layout_flags: element.layout_flags & !(LAYOUT_HOST_SIZED | LAYOUT_HOST_VIRTUAL),
            text_offset: element.text_offset + layout.heap_offset,
            ..*element
        })
        .collect();
    HostFrame {
        arena,
        elements,
        frame_bytes_used,
    }
}

fn write_cq_tour(ui: &mut Ui<&mut LayoutSolver>) {
    ui.container(Style::new().col().gap(6).cq_track(200, 600), |ui| {
        let row = Style::new().row().expand_w().cq_gap(8, 4);
        ui.container(row, |ui| {
            ui.text(Style::new().cq_font_size(10, 20), "aaaaaaaa");
            let wrapped = Style::new().cq_font_size(10, 20).wrap();
            ui.text(wrapped, "bbbb bbbb bbbb");
            ui.element(Style::new().w(60).h(10));
            ui.container(Style::new().cq_pad_xy([15, 30], [0, 0]), |ui| {
                ui.element(Style::new().w(40).h(10));
            });
        });
        let card = Style::new().col().expand_w();
        let card = card.cq_pad(12, 24).cq_gap(5, 10);
        let card = card.cq_radius(6, 12).cq_shadow(3, 6);
        ui.container(card.cq_track(100, 500).bg(PAINT_REST_BG), |ui| {
            ui.text(Style::new().cq_font_size(16, 32), "Fluid");
            let body = Style::new().cq_font_size(9, 18).wrap().expand_w();
            ui.text(body, "cccc cccc cccc cccc cccc");
        });
    });
}

// Catches `capture_header_output` reading the title or `Sqe` list of a hidden or held frame whose `frame_bytes_used`
// overlaps the element array or input region
#[test]
fn a_hidden_or_held_frame_whose_bytes_reach_past_its_room_is_refused() {
    let mut arena = TestArena::new();
    let layout = arena.layout;
    let root = UiElement {
        parent_index: u32::MAX,
        ..Default::default()
    };
    arena.capture(&mut LayoutSolver::new(), &[root], 0).unwrap();
    let used_at = layout.frame_arena_offset as usize + offset_of!(FrameContext, frame_bytes_used);
    let used = layout.frame_arena_size.to_le_bytes();
    arena.as_bytes_mut()[used_at..used_at + 4].copy_from_slice(&used);
    let captured = capture_header_output(&arena.view(), [0, 0], &mut String::new(), &mut SqeList::default());
    assert!(matches!(captured, Err(LayoutError::FrameArenaOverlap { .. })));
}

// Catches a reserved output bit that Pass 0 or the read of a hidden frame lets through, a wake time either one refuses or
// drops, a text in the input region that Pass 0 cannot read, and elements that Pass 0 lets reach into the input region the
// Host wrote.
#[test]
fn pass0_and_a_hidden_frame_refuse_reserved_output_and_pass0_counts_the_input_region() {
    let mut arena = TestArena::new();
    let layout = arena.layout;
    let mut solver = LayoutSolver::new();
    let root = UiElement {
        parent_index: u32::MAX,
        ..Default::default()
    };
    let context = layout.frame_arena_offset as usize;
    let output_flags = context + offset_of!(FrameContext, output_flags);
    let mut title = String::new();
    arena.capture(&mut solver, &[root], 0).unwrap();
    arena.as_bytes_mut()[output_flags..output_flags + 4]
        .copy_from_slice(&(1u32 << (!FRAME_OUTPUT_ACTIVE_BITS).trailing_zeros()).to_le_bytes());
    let hidden = capture_header_output(&arena.view(), [0, 0], &mut title, &mut SqeList::default());
    let refused = solver.capture_and_validate_pass0(&arena.view(), [0, 0], &mut EncodedImages::default());
    assert_eq!(
        [refused, hidden.map(|_| ())],
        [
            Err(LayoutError::InvalidFrameOutput),
            Err(LayoutError::InvalidFrameOutput)
        ]
    );
    let wake_at = context + offset_of!(FrameContext, wake_at_us);
    arena.capture(&mut solver, &[root], 0).unwrap();
    arena.as_bytes_mut()[wake_at..wake_at + 8].copy_from_slice(&7u64.to_le_bytes());
    assert_eq!(
        capture_header_output(&arena.view(), [0, 0], &mut title, &mut SqeList::default())
            .map(|output| output.wake_at_us),
        Ok(7)
    );
    assert_eq!(
        solver.capture_and_validate_pass0(&arena.view(), [0, 0], &mut EncodedImages::default()),
        Ok(())
    );
    assert_eq!(solver.wake_at_us(), 7);

    let arena_end = layout.frame_arena_offset + layout.frame_arena_size;
    let text_at = arena_end - 8;
    arena.as_bytes_mut()[text_at as usize..arena_end as usize].copy_from_slice(b"from env");
    let text = UiElement {
        text_offset: text_at,
        text_len: 8,
        ..root
    };
    let outside = arena.capture(&mut solver, &[text], 0);
    assert!(matches!(outside, Err(LayoutError::TextSliceOutOfBounds { .. })));
    solver
        .capture_and_validate_pass0(
            &arena.view().with_host_input_bytes(8),
            [0, 0],
            &mut EncodedImages::default(),
        )
        .unwrap();
    assert_eq!(solver.element_text(0), "from env");
    let crowded = layout.frame_arena_size - FRAME_ELEMENTS_OFFSET - 56;
    let overlap = solver.capture_and_validate_pass0(
        &arena.view().with_host_input_bytes(crowded),
        [0, 0],
        &mut EncodedImages::default(),
    );
    assert!(matches!(overlap, Err(LayoutError::FrameArenaOverlap { .. })));
}

// Catches per-opcode `Sqe` violations accepted by visible Pass 0 or hidden-frame validation, oversized, unaligned, or
// empty-at-nonzero-offset tables accepted by either path, valid lists of every opcode rejected or reordered, failed reads
// leaving stale `SqeList` entries behind, truncated navigation paths, a navigation without a route passing, per-frame
// outgoing bytes exceeding `MAX_SQE_SEND_BYTES_PER_FRAME`, and a refused request that names a rule other than the one it
// breaks or the index of another request
#[test]
fn pass0_and_a_hidden_frame_read_the_requests_of_a_frame_by_the_rows_of_their_op() {
    // 16 requests whose body fills the section with a path of 2 bytes beside it reach the limit of a frame
    let body_section = MAX_SQE_SEND_BYTES_PER_FRAME / 16;
    let mut arena = TestArena::with_rodata_size(body_section);
    let layout = arena.layout;
    let path_at = layout.heap_offset;
    let recv_at = layout.heap_offset + 4096;
    let table_at = layout.heap_offset + 8192;
    arena.as_bytes_mut()[path_at as usize..path_at as usize + 2].copy_from_slice(b"/a");
    let network = |op, user_data| Sqe {
        user_data,
        op,
        path_offset: path_at,
        path_len: 2,
        recv_offset: recv_at,
        recv_len: 64,
        ..Sqe::default()
    };
    let valid = [
        network(OP_QUERY, 1),
        Sqe {
            recv_offset: 0,
            recv_len: 0,
            ..network(OP_ACTION, 2)
        },
        Sqe {
            meta_offset: path_at,
            meta_len: 2,
            send_offset: path_at,
            send_len: 2,
            ..network(OP_STREAM_OPEN, 3)
        },
        Sqe {
            user_data: 4,
            op: OP_STREAM_READ,
            handle: 9,
            recv_offset: recv_at,
            recv_len: 64,
            ..Sqe::default()
        },
        Sqe {
            user_data: 1,
            op: OP_CANCEL,
            ..Sqe::default()
        },
        Sqe {
            op: OP_NAVIGATE_ROUTE,
            flags: SQE_REPLACE_ROUTE,
            path_offset: path_at,
            path_len: 2,
            ..Sqe::default()
        },
        Sqe {
            user_data: id("target"),
            op: OP_SCROLL_INTO_VIEW,
            flags: SQE_SCROLL_START,
            ..Sqe::default()
        },
        Sqe {
            op: OP_CANCEL,
            handle: 9,
            ..Sqe::default()
        },
        Sqe {
            op: OP_LOG_WARNING,
            path_offset: path_at,
            path_len: 2,
            ..Sqe::default()
        },
    ];
    let expected: Vec<_> = (valid.iter())
        .map(|sqe| match sqe.op {
            OP_NAVIGATE_ROUTE | OP_QUERY | OP_ACTION | OP_LOG_WARNING => (*sqe, b"/a".to_vec()),
            OP_STREAM_OPEN => (*sqe, b"/a/a/a".to_vec()),
            _ => (*sqe, Vec::new()),
        })
        .collect();
    let read = read_sqe_table(&mut arena, table_at, &valid, valid.len() as u16);
    assert_eq!(read, [Ok(expected.clone()), Ok(expected)]);

    let refused: &[(usize, SqeEdit, SqeRefusal)] = &[
        (0, |sqe| sqe.user_data = 0, SqeRefusal::UserDataZero),
        (
            0,
            |sqe| sqe.flags = SQE_REPLACE_ROUTE,
            SqeRefusal::Flags(SQE_REPLACE_ROUTE),
        ),
        (
            0,
            |sqe| sqe.recv_offset = 8,
            SqeRefusal::RecvOutsideHeap { offset: 8, len: 64 },
        ),
        (
            0,
            |sqe| sqe.path_offset = 8,
            SqeRefusal::OutsideMemory {
                slice: SqeField::Path,
                offset: 8,
                len: 2,
            },
        ),
        (
            0,
            |sqe| sqe.meta_offset = 8,
            SqeRefusal::AddressWithoutLength {
                slice: SqeField::Meta,
                offset: 8,
            },
        ),
        (0, |sqe| sqe.reserved0 = 1, SqeRefusal::ReservedSet(SqeField::Reserved0)),
        (0, |sqe| sqe.reserved1 = 1, SqeRefusal::ReservedSet(SqeField::Reserved1)),
        (
            0,
            |sqe| [sqe.recv_offset, sqe.recv_len] = [0, 0],
            SqeRefusal::RecvLength { len: 0, min: 1 },
        ),
        (
            0,
            |sqe| {
                sqe.meta_offset = sqe.path_offset;
                sqe.meta_len = MAX_SQE_META_BYTES as u32 + 1;
            },
            SqeRefusal::MetaLength(MAX_SQE_META_BYTES as u32 + 1),
        ),
        (1, |sqe| sqe.flags = SQE_NO_0RTT, SqeRefusal::Flags(SQE_NO_0RTT)),
        (1, |sqe| sqe.content_type = 1, SqeRefusal::ContentTypeWithoutBody(1)),
        (
            2,
            |sqe| sqe.recv_len = MAX_SQE_RECV_BYTES + 1,
            SqeRefusal::RecvOutsideHeap {
                offset: recv_at,
                len: MAX_SQE_RECV_BYTES + 1,
            },
        ),
        (2, |sqe| sqe.handle = 1, SqeRefusal::FieldSet(SqeField::Handle)),
        (3, |sqe| sqe.handle = 0, SqeRefusal::HandleZero),
        (3, |sqe| sqe.flags = SQE_QUIC_ONLY, SqeRefusal::Flags(SQE_QUIC_ONLY)),
        (3, |sqe| sqe.timeout_ms = 1, SqeRefusal::FieldSet(SqeField::TimeoutMs)),
        (
            3,
            |sqe| [sqe.meta_offset, sqe.meta_len] = [sqe.recv_offset, 2],
            SqeRefusal::LengthSet {
                slice: SqeField::Meta,
                len: 2,
            },
        ),
        (4, |sqe| sqe.handle = 3, SqeRefusal::CancelTarget { names_both: true }),
        (4, |sqe| sqe.timeout_ms = 1, SqeRefusal::FieldSet(SqeField::TimeoutMs)),
        (
            4,
            |sqe| sqe.user_data = 0,
            SqeRefusal::CancelTarget { names_both: false },
        ),
        (5, |sqe| sqe.user_data = 1, SqeRefusal::FieldSet(SqeField::UserData)),
        (
            5,
            |sqe| sqe.path_offset = 0,
            SqeRefusal::OutsideMemory {
                slice: SqeField::Path,
                offset: 0,
                len: 2,
            },
        ),
        (
            5,
            |sqe| [sqe.path_offset, sqe.path_len] = [0, 0],
            SqeRefusal::PathLength {
                len: 0,
                max: MAX_ROUTE_BYTES as u32,
            },
        ),
        (
            5,
            |sqe| sqe.path_len = MAX_ROUTE_BYTES as u32 + 1,
            SqeRefusal::PathLength {
                len: MAX_ROUTE_BYTES as u32 + 1,
                max: MAX_ROUTE_BYTES as u32,
            },
        ),
        (
            5,
            |sqe| sqe.flags = SQE_SCROLL_START,
            SqeRefusal::Flags(SQE_SCROLL_START),
        ),
        (6, |sqe| sqe.user_data = 0, SqeRefusal::UserDataZero),
        (6, |sqe| sqe.user_data = DISABLED_ID, SqeRefusal::DisabledTarget),
        (6, |sqe| sqe.op = OP_LOG_ERROR + 1, SqeRefusal::UnknownOp),
        (8, |sqe| sqe.user_data = 1, SqeRefusal::FieldSet(SqeField::UserData)),
        (
            8,
            |sqe| sqe.flags = SQE_REPLACE_ROUTE,
            SqeRefusal::Flags(SQE_REPLACE_ROUTE),
        ),
        (8, |sqe| sqe.timeout_ms = 1, SqeRefusal::FieldSet(SqeField::TimeoutMs)),
        (
            8,
            |sqe| [sqe.path_offset, sqe.path_len] = [0, 0],
            SqeRefusal::PathLength {
                len: 0,
                max: MAX_LOG_BYTES as u32,
            },
        ),
        (
            8,
            |sqe| sqe.path_len = MAX_LOG_BYTES as u32 + 1,
            SqeRefusal::PathLength {
                len: MAX_LOG_BYTES as u32 + 1,
                max: MAX_LOG_BYTES as u32,
            },
        ),
        (
            8,
            |sqe| [sqe.send_offset, sqe.send_len] = [sqe.path_offset, 2],
            SqeRefusal::LengthSet {
                slice: SqeField::Send,
                len: 2,
            },
        ),
    ];
    for &(row, refuse, reason) in refused {
        let mut sqe = valid[row];
        refuse(&mut sqe);
        let error = Err(LayoutError::InvalidSqe {
            index: 0,
            op: sqe.op,
            reason,
        });
        let read = read_sqe_table(&mut arena, table_at, &[sqe], 1);
        assert_eq!(read, [error.clone(), error], "{sqe:?}");
    }
    let mut late = valid;
    late[5].path_offset = 8;
    let error = Err(LayoutError::InvalidSqe {
        index: 5,
        op: OP_NAVIGATE_ROUTE,
        reason: SqeRefusal::OutsideMemory {
            slice: SqeField::Path,
            offset: 8,
            len: 2,
        },
    });
    let read = read_sqe_table(&mut arena, table_at, &late, late.len() as u16);
    assert_eq!(read, [error.clone(), error], "a refusal names the index of its request");

    let list_error = |sqe_offset, sqe_count| Err(LayoutError::InvalidSqeList { sqe_offset, sqe_count });
    let past_limit = read_sqe_table(&mut arena, table_at, &valid[..1], 257);
    assert_eq!(past_limit, [list_error(table_at, 257), list_error(table_at, 257)]);
    let unaligned = read_sqe_table(&mut arena, table_at + 4, &valid[..1], 1);
    assert_eq!(unaligned, [list_error(table_at + 4, 1), list_error(table_at + 4, 1)]);
    let empty = read_sqe_table(&mut arena, table_at, &[], 0);
    assert_eq!(empty, [list_error(table_at, 0), list_error(table_at, 0)]);
    let unread = layout.frame_arena_offset + 0x1_0000;
    let unreadable = read_sqe_table(&mut arena, unread, &valid[..1], 1);
    assert_eq!(unreadable, [list_error(unread, 1), list_error(unread, 1)]);
    let large_body = Sqe {
        send_offset: layout.rodata_offset,
        send_len: body_section - 2,
        ..network(OP_QUERY, 1)
    };
    let bodies = [large_body; 17];
    let at_limit = read_sqe_table(&mut arena, table_at, &bodies[..16], 16);
    assert!(at_limit.iter().all(Result::is_ok));
    let past_limit = read_sqe_table(&mut arena, table_at, &bodies, 17);
    let error = Err(LayoutError::SqeBytesOverflow);
    assert_eq!(past_limit, [error.clone(), error]);
}

// Catches call metadata or body slices read from the wrong offset, leaked into the next entry, or shifted across calls
// without a body
#[test]
fn pass0_copies_the_path_the_meta_and_the_body_of_each_call_into_its_entry() {
    let mut arena = TestArena::new();
    let at = arena.layout.heap_offset;
    let bytes = b"/a/meta/body/b";
    arena.as_bytes_mut()[at as usize..at as usize + bytes.len()].copy_from_slice(bytes);
    let call = |op, user_data, [path, meta, body]: [[u32; 2]; 3]| Sqe {
        user_data,
        op,
        path_offset: at + path[0],
        path_len: path[1],
        meta_offset: if meta[1] == 0 { 0 } else { at + meta[0] },
        meta_len: meta[1],
        send_offset: if body[1] == 0 { 0 } else { at + body[0] },
        send_len: body[1],
        recv_offset: at + 4096,
        recv_len: 64,
        ..Sqe::default()
    };
    let sqes = [
        call(OP_QUERY, 1, [[0, 2], [2, 5], [7, 5]]),
        call(OP_ACTION, 2, [[12, 2], [0, 0], [0, 0]]),
        call(OP_ACTION, 3, [[0, 2], [0, 0], [7, 5]]),
    ];
    let read = read_sqe_table(&mut arena, at + 8192, &sqes, sqes.len() as u16);
    let expected = vec![
        (sqes[0], b"/a/meta/body".to_vec()),
        (sqes[1], b"/b".to_vec()),
        (sqes[2], b"/a/body".to_vec()),
    ];
    assert_eq!(read, [Ok(expected.clone()), Ok(expected)]);
}

// Catches a cause named for a field that Pass 0 takes, a field it refuses that gets `Unnamed`, and a repeated id that names
// another pair of fields, over a grid of fields that Pass 0 reads. `Unnamed` appears only for a field the check takes,
// which Pass 0 meets when a guest rewrites the length of its buffer between the check and the classifier.
#[test]
fn the_cause_of_a_refused_text_input_is_named_exactly_when_pass0_refuses_it() {
    let mut arena = TestArena::new();
    let mut solver = LayoutSolver::new();
    let layout = arena.layout;
    let frame_end = layout.frame_arena_offset + layout.frame_arena_size;
    let addresses = [
        layout.data_offset,
        layout.data_offset + 2,
        layout.data_offset + layout.data_bss_size - 8,
        layout.data_offset + layout.data_bss_size,
        layout.heap_offset,
        layout.rodata_offset,
        frame_end - 64,
    ];
    let root = UiElement {
        parent_index: u32::MAX,
        ..Default::default()
    };
    let mut taken = 0;
    for address in addresses {
        for len in [0, 4, 9] {
            arena.write_text_input(address, len, &[]);
            for capacity in [0, 4, 8, u32::MAX - 3] {
                for id in [0, 1, DISABLED_ID] {
                    for wraps_password in [false, true] {
                        let layout_flags = if wraps_password {
                            TEXT_INPUT_LEAF | LAYOUT_TEXT_WRAP
                        } else {
                            TEXT_INPUT_LEAF
                        };
                        let a11y_flags = if wraps_password { A11Y_PASSWORD } else { 0 };
                        let field = UiElement {
                            id,
                            parent_index: 0,
                            layout_flags,
                            a11y_flags,
                            text_offset: address,
                            text_len: capacity,
                            ..Default::default()
                        };
                        let case = format!("{address:#x} {len} {capacity} {id} {wraps_password}");
                        match arena.capture(&mut solver, &[root, field], 0) {
                            Ok(()) => {
                                taken += 1;
                                let reason =
                                    find_text_input_refusal(&arena.view(), id, address, capacity, wraps_password);
                                assert_eq!(reason, TextInputRefusal::Unnamed, "{case}");
                            }
                            Err(LayoutError::InvalidTextInput { index: 1, reason }) => {
                                assert_ne!(reason, TextInputRefusal::Unnamed, "{case}");
                            }
                            Err(error) => panic!("{case} {error:?}"),
                        }
                    }
                }
            }
        }
    }
    assert!(taken > 0, "the grid holds fields Pass 0 takes");

    let field = |id| UiElement {
        id,
        parent_index: 0,
        layout_flags: TEXT_INPUT_LEAF,
        text_offset: layout.data_offset,
        text_len: 4,
        ..Default::default()
    };
    arena.write_text_input(layout.data_offset, 0, &[]);
    let shared = arena.capture(&mut solver, &[root, field(1), field(3), field(1)], 0);
    let error = LayoutError::InvalidTextInput {
        index: 3,
        reason: TextInputRefusal::SharedId { other: 1 },
    };
    assert_eq!(shared, Err(error));
}

// Catches an ext record or a place of a block that Pass 0 refuses with `Unnamed`, over random frames whose elements mix
// containers, scrolls, leaves, alignments, expansions, placements, heights and texts with ext tables of every block. A rule
// added to the record or to the visit without its cause fails here.
#[test]
fn every_ext_record_pass0_refuses_has_a_named_cause() {
    let mut arena = TestArena::new();
    let layout = arena.layout;
    let mut solver = LayoutSolver::new();
    let mut random = SplitMix64::new(0x1234_5678_9ABC_DEF1);
    let lerp_flag = |flag: u8| u32::from(flag) << CQ_LERP_FLAGS_SHIFT;
    let mask_bits = [
        EXT_HOVER_PAINT,
        EXT_ACTIVE_PAINT,
        EXT_SIZING,
        EXT_CQ_LERP,
        EXT_OFFSET,
        EXT_CQ_TRACK,
        EXT_VIRTUAL_LIST,
        EXT_IMAGE,
        EXT_DRAG_CAPTURE,
        1 << EXT_CURSOR_SHIFT,
        (u32::from(MAX_CURSOR) + 1) << EXT_CURSOR_SHIFT,
        EXT_OFFSET_X_PERMILLE,
        EXT_OFFSET_Y_PERMILLE,
        EXT_MORE,
    ];
    let words = [
        0,
        0,
        0,
        0,
        1,
        2,
        5,
        1 << 16,
        300 << 16,
        100 | 300 << 16,
        300 | 100 << 16,
        u32::from(MAX_VIEW_PERMILLE) << 16,
        (u32::from(MAX_VIEW_PERMILLE) + 1) << 16,
        2 << EXT_SIZING_W_WEIGHT_SHIFT,
        3 << EXT_SIZING_H_WEIGHT_SHIFT,
        lerp_flag(CQ_LERP_GAP),
        lerp_flag(CQ_LERP_LINEAR),
        MAX_VIRTUAL_PX + 1,
        (MAX_OFFSET_PX + 1) as u32,
        EXT_LINK,
        EXT_KEEPS_SCROLL,
        layout.rodata_offset,
        4 | 1 << 16,
        IMAGE_FIT_NONE + 1,
        IMAGE_SOURCE_PATH << IMAGE_SOURCE_SHIFT,
        2 << IMAGE_SOURCE_SHIFT,
        u32::MAX,
    ];
    let flag_bits = [
        CONTAINER_ROW,
        LAYOUT_SCROLL_Y,
        PIXELS_LEAF,
        ALIGN_CENTER << MAIN_ALIGN_SHIFT,
        LAYOUT_EXPAND_H,
        LAYOUT_EXPAND_W,
        PLACEMENT_OVERLAY << PLACEMENT_SHIFT,
    ];
    let mut causes = HashSet::new();
    for _ in 0..60_000 {
        let len = 1 + random.pick(24);
        let mut table: Vec<u32> = (0..len).map(|_| words[random.pick(words.len())]).collect();
        for _ in 0..3 {
            let at = random.pick(len);
            table[at] = (mask_bits.iter()).fold(0, |mask, &bit| if random.pick(3) == 0 { mask | bit } else { mask });
        }
        let frame_bytes_used = arena.write_ext_table(&table);
        let elements: Vec<UiElement> = (0..2 + random.pick(3))
            .map(|index| {
                let layout_flags =
                    (flag_bits.iter()).fold(0, |flags, &bit| if random.pick(4) == 0 { flags | bit } else { flags });
                let text_len = if random.pick(4) == 0 { 4 } else { 0 };
                UiElement {
                    id: index as u64 + 1,
                    parent_index: if index == 0 {
                        u32::MAX
                    } else {
                        random.pick(index) as u32
                    },
                    layout_flags,
                    text_offset: if text_len > 0 { layout.rodata_offset } else { 0 },
                    text_len,
                    height: if random.pick(4) == 0 { 300 } else { 0 },
                    ext_index: if random.pick(3) == 0 {
                        0
                    } else {
                        1 + random.pick(len) as u32
                    },
                    ..Default::default()
                }
            })
            .collect();
        let captured = arena.capture(&mut solver, &elements, frame_bytes_used);
        if let Err(LayoutError::InvalidElementExt { reason, .. }) = captured {
            assert_ne!(reason, ExtRefusal::Unnamed, "{table:#x?} {elements:?}");
            causes.insert(mem::discriminant(&reason));
        }
    }
    assert!(
        causes.len() > 20,
        "the frames reach the rules of the record and of the visit, {}",
        causes.len()
    );
}

// Catches a refusal of a request list, a request, a text input or an ext record whose sentence names another cause than
// its own, or drops the value that broke the rule.
#[test]
fn each_refusal_of_a_request_a_field_or_an_ext_record_names_its_one_cause() {
    let request = |op, reason| LayoutError::InvalidSqe { index: 3, op, reason };
    let field = |reason| LayoutError::InvalidTextInput { index: 2, reason };
    let ext = |reason| LayoutError::InvalidElementExt { index: 4, reason };
    let list = |sqe_offset, sqe_count| LayoutError::InvalidSqeList { sqe_offset, sqe_count };
    let sentences = [
        (
            list(0x1_0000, 0),
            "the request list at 0x00010000 has 0 entries, and an empty list has the offset 0",
        ),
        (
            list(0x1_0004, 2),
            "the request list at 0x00010004 is not aligned to 8 bytes",
        ),
        (
            list(0x1_0000, 257),
            "the request list has 257 entries, past the limit of 256",
        ),
        (
            list(0x1_0000, 2),
            "the 2 requests at 0x00010000 lie outside the readable memory of the guest",
        ),
        (
            list(0x1_0000, 1),
            "the request at 0x00010000 lies outside the readable memory of the guest",
        ),
        (
            request(
                OP_QUERY,
                SqeRefusal::AddressWithoutLength {
                    slice: SqeField::Meta,
                    offset: 0x2_0000,
                },
            ),
            "request 3, OP_QUERY, sets meta_offset to 0x00020000 with a meta_len of 0",
        ),
        (
            request(OP_QUERY, SqeRefusal::ReservedSet(SqeField::Reserved0)),
            "request 3, OP_QUERY, sets the reserved field reserved0, which stays 0",
        ),
        (
            request(OP_NAVIGATE_ROUTE, SqeRefusal::FieldSet(SqeField::UserData)),
            "request 3, OP_NAVIGATE_ROUTE, sets user_data, which this op keeps at 0",
        ),
        (
            request(OP_ACTION, SqeRefusal::ContentTypeWithoutBody(1)),
            "request 3, OP_ACTION, sets content_type 1 with a send_len of 0",
        ),
        (
            request(
                OP_QUERY,
                SqeRefusal::OutsideMemory {
                    slice: SqeField::Path,
                    offset: 8,
                    len: 2,
                },
            ),
            "request 3, OP_QUERY, has path_offset 0x00000008 and path_len 2, outside the readable memory of the guest",
        ),
        (
            request(OP_QUERY, SqeRefusal::RecvOutsideHeap { offset: 8, len: 64 }),
            "request 3, OP_QUERY, has recv_offset 0x00000008 and recv_len 64, outside the heap of the guest",
        ),
        (
            request(99, SqeRefusal::UnknownOp),
            "request 3, op 99, names an op this Host does not know",
        ),
        (
            request(99, SqeRefusal::ReservedSet(SqeField::Reserved0)),
            "request 3, op 99, sets the reserved field reserved0, which stays 0",
        ),
        (
            request(OP_QUERY, SqeRefusal::UserDataZero),
            "request 3, OP_QUERY, has user_data 0, and a completion finds its request by user_data",
        ),
        (
            request(OP_SCROLL_INTO_VIEW, SqeRefusal::UserDataZero),
            "request 3, OP_SCROLL_INTO_VIEW, names the element with the id 0",
        ),
        (
            request(OP_STREAM_READ, SqeRefusal::HandleZero),
            "request 3, OP_STREAM_READ, has handle 0, and a read takes the handle of an open stream",
        ),
        (
            request(OP_CANCEL, SqeRefusal::CancelTarget { names_both: true }),
            "request 3, OP_CANCEL, sets both user_data and handle, and a cancel names one of the two",
        ),
        (
            request(OP_CANCEL, SqeRefusal::CancelTarget { names_both: false }),
            "request 3, OP_CANCEL, sets neither user_data nor handle, and a cancel names one of the two",
        ),
        (
            request(OP_SCROLL_INTO_VIEW, SqeRefusal::DisabledTarget),
            "request 3, OP_SCROLL_INTO_VIEW, names the element with the id DISABLED_ID",
        ),
        (
            request(
                OP_NAVIGATE_ROUTE,
                SqeRefusal::PathLength {
                    len: 0,
                    max: MAX_ROUTE_BYTES as u32,
                },
            ),
            "request 3, OP_NAVIGATE_ROUTE, has path_len 0, outside 1..=4096",
        ),
        (
            request(
                OP_LOG_WARNING,
                SqeRefusal::PathLength {
                    len: 1025,
                    max: MAX_LOG_BYTES as u32,
                },
            ),
            "request 3, OP_LOG_WARNING, has path_len 1025, outside 1..=1024",
        ),
        (
            request(OP_QUERY, SqeRefusal::MetaLength(4097)),
            "request 3, OP_QUERY, has meta_len 4097, past the limit of 4096",
        ),
        (
            request(OP_QUERY, SqeRefusal::RecvLength { len: 0, min: 1 }),
            "request 3, OP_QUERY, has recv_len 0, outside 1..=16777216",
        ),
        (
            request(
                OP_ACTION,
                SqeRefusal::RecvLength {
                    len: MAX_SQE_RECV_BYTES + 1,
                    min: 0,
                },
            ),
            "request 3, OP_ACTION, has recv_len 16777217, outside 0..=16777216",
        ),
        (
            request(
                OP_STREAM_READ,
                SqeRefusal::LengthSet {
                    slice: SqeField::Meta,
                    len: 2,
                },
            ),
            "request 3, OP_STREAM_READ, sets meta_len to 2, which this op keeps at 0",
        ),
        (
            request(OP_STREAM_READ, SqeRefusal::FieldSet(SqeField::TimeoutMs)),
            "request 3, OP_STREAM_READ, sets timeout_ms, which this op keeps at 0",
        ),
        (
            request(OP_QUERY, SqeRefusal::FieldSet(SqeField::Handle)),
            "request 3, OP_QUERY, sets handle, which this op keeps at 0",
        ),
        (
            request(
                OP_CANCEL,
                SqeRefusal::LengthSet {
                    slice: SqeField::Recv,
                    len: 64,
                },
            ),
            "request 3, OP_CANCEL, sets recv_len to 64, which this op keeps at 0",
        ),
        (
            request(OP_QUERY, SqeRefusal::Flags(SQE_REPLACE_ROUTE)),
            "request 3, OP_QUERY, has the flags 0x0002, with a bit this op does not take",
        ),
        (
            request(OP_QUERY, SqeRefusal::Unnamed),
            "request 3, OP_QUERY, fails a check of this Host",
        ),
        (
            field(TextInputRefusal::SharedId { other: 1 }),
            "text input element 2 has the id of text input element 1",
        ),
        (
            field(TextInputRefusal::IdZero),
            "text input element 2 has the id 0, which cannot take the focus",
        ),
        (
            field(TextInputRefusal::PasswordWraps),
            "text input element 2 sets A11Y_PASSWORD with LAYOUT_TEXT_WRAP, and a password field holds one line",
        ),
        (
            field(TextInputRefusal::Unaligned { address: 0x3_0002 }),
            "the buffer of text input element 2 at 0x00030002 is not aligned to 4 bytes",
        ),
        (
            field(TextInputRefusal::CapacityZero),
            "text input element 2 has a capacity of 0 bytes",
        ),
        (
            field(TextInputRefusal::InRodata { address: 0x2_0000 }),
            "the buffer of text input element 2 at 0x00020000 lies in .rodata, which the guest cannot write",
        ),
        (
            field(TextInputRefusal::OutsideMemory {
                address: 0x3_0000,
                capacity: 16,
            }),
            "the buffer of text input element 2 at 0x00030000, the 4 bytes of its length and a capacity of 16 bytes, lies outside .data, .bss and the heap",
        ),
        (
            field(TextInputRefusal::LengthPastCapacity { len: 9, capacity: 8 }),
            "text input element 2 holds the length 9 at the start of its buffer, past its capacity of 8 bytes",
        ),
        (
            field(TextInputRefusal::Unnamed),
            "text input element 2 fails a check of this Host",
        ),
        (
            ext(ExtRefusal::StartsPastTable { ext_index: 6, words: 5 }),
            "element 4 has ext_index 6, past the 5 words of the ext table",
        ),
        (
            ext(ExtRefusal::EndsPastTable { ext_index: 1, words: 5 }),
            "the ext record of element 4 at ext_index 1 runs past the end of the ext table of 5 words",
        ),
        (
            ext(ExtRefusal::WithoutBlock { mask: 4 }),
            "the ext record of element 4 has the mask 0x00000004, which does not name a paint or a block",
        ),
        (
            ext(ExtRefusal::EmptyMask2),
            "the ext record of element 4 sets EXT_MORE with a mask2 of 0",
        ),
        (
            ext(ExtRefusal::UnknownMask2(4)),
            "the ext record of element 4 has the mask2 0x00000004, with a bit this Host does not know",
        ),
        (
            ext(ExtRefusal::Cursor(13)),
            "the ext record of element 4 has the cursor 13, past MAX_CURSOR 12",
        ),
        (
            ext(ExtRefusal::WeightWithoutExpand {
                is_height: false,
                weight: 2,
            }),
            "the sizing block of element 4 has a width weight of 2 without LAYOUT_EXPAND_W",
        ),
        (
            ext(ExtRefusal::WeightWithoutExpand {
                is_height: true,
                weight: 3,
            }),
            "the sizing block of element 4 has a height weight of 3 without LAYOUT_EXPAND_H",
        ),
        (
            ext(ExtRefusal::ViewLength {
                is_height: false,
                permille: 1001,
            }),
            "the sizing block of element 4 has view_w 1001, past 1000 thousandths of the View",
        ),
        (
            ext(ExtRefusal::ViewLength {
                is_height: true,
                permille: 1001,
            }),
            "the sizing block of element 4 has view_h 1001, past 1000 thousandths of the View",
        ),
        (
            ext(ExtRefusal::LengthsWithoutFlag),
            "the EXT_CQ_LERP block of element 4 does not set the CQ_LERP flag of a length",
        ),
        (
            ext(ExtRefusal::LengthsHighBits(0x100)),
            "the EXT_CQ_LERP block of element 4 has word 5 0x00000100, with a bit above the name of its track",
        ),
        (
            ext(ExtRefusal::LengthsFontSize(0)),
            "the EXT_CQ_LERP block of element 4 sets CQ_LERP_FONT_SIZE with a font of 0 px, outside 1..=1023",
        ),
        (
            ext(ExtRefusal::LengthsSizeZero { is_height: false }),
            "the EXT_CQ_LERP block of element 4 sets CQ_LERP_WIDTH with a width of 0",
        ),
        (
            ext(ExtRefusal::LengthsSizeZero { is_height: true }),
            "the EXT_CQ_LERP block of element 4 sets CQ_LERP_HEIGHT with a height of 0",
        ),
        (
            ext(ExtRefusal::TrackBounds { floor: 300, ceil: 100 }),
            "the EXT_CQ_TRACK block of element 4 has the floor 300 at or above its ceil 100",
        ),
        (
            ext(ExtRefusal::TrackHighBits(0x100)),
            "the EXT_CQ_TRACK block of element 4 has word 1 0x00000100, with a bit above the name of its track",
        ),
        (
            ext(ExtRefusal::VirtualLength {
                is_below: false,
                px: MAX_VIRTUAL_PX + 1,
            }),
            "the EXT_VIRTUAL_LIST block of element 4 has above_h 536870913, past MAX_VIRTUAL_PX 536870912",
        ),
        (
            ext(ExtRefusal::VirtualLength {
                is_below: true,
                px: MAX_VIRTUAL_PX + 1,
            }),
            "the EXT_VIRTUAL_LIST block of element 4 has below_h 536870913, past MAX_VIRTUAL_PX 536870912",
        ),
        (
            ext(ExtRefusal::ImageModeBits(0x40)),
            "the EXT_IMAGE block of element 4 has word 1 0x00000040, with a reserved bit set",
        ),
        (
            ext(ExtRefusal::ImageFit(5)),
            "the EXT_IMAGE block of element 4 has the fit 5, past IMAGE_FIT_NONE",
        ),
        (
            ext(ExtRefusal::ImageSource(2)),
            "the EXT_IMAGE block of element 4 has the source 2, which this Host does not know",
        ),
        (
            ext(ExtRefusal::ImagePathSize(0x1_0000)),
            "the EXT_IMAGE block of element 4 reads a path and has the size word 0x00010000, with one side 0 and the other above 0",
        ),
        (
            ext(ExtRefusal::PermilleWithoutOffset { is_y: false }),
            "the ext record of element 4 sets EXT_OFFSET_X_PERMILLE without an EXT_OFFSET block",
        ),
        (
            ext(ExtRefusal::PermilleWithoutOffset { is_y: true }),
            "the ext record of element 4 sets EXT_OFFSET_Y_PERMILLE without an EXT_OFFSET block",
        ),
        (
            ext(ExtRefusal::OffsetRange {
                is_y: false,
                is_permille: false,
                value: MAX_OFFSET_PX + 1,
            }),
            "the EXT_OFFSET block of element 4 has the x offset 536870913 px, outside -536870912..=536870912",
        ),
        (
            ext(ExtRefusal::OffsetRange {
                is_y: true,
                is_permille: true,
                value: -10_001,
            }),
            "the EXT_OFFSET block of element 4 has the y offset -10001 thousandths, outside -10000..=10000",
        ),
        (
            LayoutError::InvalidElementExt {
                index: 0,
                reason: ExtRefusal::RootOffset,
            },
            "the root holds an EXT_OFFSET block, and the root does not move by an offset",
        ),
        (
            ext(ExtRefusal::KeepsScrollOnRoot),
            "the ext record of element 4 sets EXT_KEEPS_SCROLL on the root, whose scroll follows the route",
        ),
        (
            ext(ExtRefusal::KeepsScrollOnOtherElement),
            "the ext record of element 4 sets EXT_KEEPS_SCROLL without LAYOUT_SCROLL_X or LAYOUT_SCROLL_Y",
        ),
        (
            ext(ExtRefusal::LinkFlags(1)),
            "the link block of element 4 has the flags 0x0001, which are reserved",
        ),
        (
            ext(ExtRefusal::ImageOnOtherElement),
            "element 4 holds an EXT_IMAGE block and is not a LEAF_PIXELS element",
        ),
        (
            LayoutError::InvalidElementExt {
                index: 0,
                reason: ExtRefusal::VirtualOnRoot,
            },
            "the root holds an EXT_VIRTUAL_LIST block",
        ),
        (
            ext(ExtRefusal::VirtualOnOtherContainer),
            "element 4 holds an EXT_VIRTUAL_LIST block and is not a column",
        ),
        (
            ext(ExtRefusal::VirtualScrolls),
            "element 4 holds an EXT_VIRTUAL_LIST block and scrolls",
        ),
        (
            ext(ExtRefusal::VirtualOnLeaf),
            "element 4 holds an EXT_VIRTUAL_LIST block and is a leaf",
        ),
        (
            ext(ExtRefusal::VirtualMainAlign),
            "element 4 holds an EXT_VIRTUAL_LIST block with a main alignment other than start",
        ),
        (
            ext(ExtRefusal::VirtualWithText),
            "element 4 holds an EXT_VIRTUAL_LIST block and has text",
        ),
        (
            ext(ExtRefusal::VirtualHeight(300)),
            "element 4 holds an EXT_VIRTUAL_LIST block and sets the height 300",
        ),
        (
            ext(ExtRefusal::VirtualExpandH),
            "element 4 holds an EXT_VIRTUAL_LIST block and sets LAYOUT_EXPAND_H",
        ),
        (
            ext(ExtRefusal::VirtualHeightPermille),
            "element 4 holds an EXT_VIRTUAL_LIST block and sets LAYOUT_HEIGHT_PERMILLE",
        ),
        (
            ext(ExtRefusal::VirtualViewH(500)),
            "element 4 holds an EXT_VIRTUAL_LIST block and sets view_h 500 in its sizing block",
        ),
        (
            ext(ExtRefusal::VirtualMinMaxH { min_h: 0, max_h: 300 }),
            "element 4 holds an EXT_VIRTUAL_LIST block and sets min_h 0 and max_h 300 in its sizing block",
        ),
        (
            ext(ExtRefusal::Unnamed),
            "the ext record of element 4 fails a check of this Host",
        ),
    ];
    for (error, sentence) in sentences {
        assert_eq!(error.to_string(), sentence, "{error:?}");
    }
}

// Catches a range checked against a viewport the guest wrote into the arena, an end compared as included, an empty or
// inverted range that either path lets through, a check that skips one axis, and an encoding of an end of 0 that refuses the
// whole range or the last size.
#[test]
fn pass0_and_a_hidden_frame_refuse_a_range_that_leaves_out_the_viewport_they_were_built_at() {
    let mut arena = TestArena::new();
    let context = arena.layout.frame_arena_offset as usize;
    let mut solver = LayoutSolver::new();
    let root = UiElement {
        parent_index: u32::MAX,
        ..Default::default()
    };
    let mut title = String::new();
    let mut check = |ranges: [[u16; 2]; 2], viewport: [u16; 2], arena_viewport: [u16; 2]| {
        arena.capture(&mut solver, &[root], 0).unwrap();
        let fields = [
            (offset_of!(FrameContext, viewport_width), arena_viewport[0]),
            (offset_of!(FrameContext, viewport_height), arena_viewport[1]),
            (offset_of!(FrameContext, valid_w_min), ranges[0][0]),
            (offset_of!(FrameContext, valid_w_end), ranges[0][1]),
            (offset_of!(FrameContext, valid_h_min), ranges[1][0]),
            (offset_of!(FrameContext, valid_h_end), ranges[1][1]),
        ];
        for (offset, value) in fields {
            let at = context + offset;
            arena.as_bytes_mut()[at..at + 2].copy_from_slice(&value.to_le_bytes());
        }
        let hidden = capture_header_output(&arena.view(), viewport, &mut title, &mut SqeList::default()).map(|_| ());
        let shown = solver.capture_and_validate_pass0(&arena.view(), viewport, &mut EncodedImages::default());
        assert_eq!(hidden, shown, "{ranges:?} at {viewport:?}");
        if shown.is_ok() {
            assert_eq!(solver.valid_ranges(), ranges);
        }
        shown
    };
    let any = [0, 0];
    let refused = [
        [[1100, 0], any],
        [[600, 1000], any],
        [[900, 600], any],
        [any, [600, 0]],
        [any, [0, 500]],
        [any, [500, 400]],
    ];
    for ranges in refused {
        assert!(check(ranges, [1000, 500], [1000, 500]).is_err(), "{ranges:?}");
    }
    let accepted = [
        ([any, any], [0, 0]),
        ([[700, 701], [500, 501]], [700, 500]),
        ([[u16::MAX, 0], [u16::MAX, 0]], [u16::MAX, u16::MAX]),
    ];
    for (ranges, viewport) in accepted {
        assert_eq!(check(ranges, viewport, viewport), Ok(()), "{ranges:?}");
    }
    assert_eq!(
        check([[600, 900], any], [1000, 500], [700, 500]),
        Err(LayoutError::ViewportOutsideValidRange {
            axis: 0,
            min: 600,
            end: 900,
            viewport: 1000,
        })
    );
    let height = check([any, [600, 0]], [1000, 500], [1000, 500]).unwrap_err();
    assert_eq!(
        height.to_string(),
        "the frame is valid for viewport heights 600..65536 and was built at 500"
    );
}

// Catches Pass 0 rejecting a picture, a text, a text input, an ext record, a record with only bounds, only lengths or only a
// track, the longest record of a column and of a picture, a line gap, lengths, a track and offsets, or a stack aligned at the
// end at the edge where its rejection in the hostile .nak suite starts, a sizing or an offset block read at another word, a
// picture that loses its pixels or its paint once placed or is rejected at an odd address, a field of one line that keeps the
// line breaks its guest wrote or a field of many lines that loses them, and a failed frame that leaves elements to solve.
#[test]
fn pass0_accepts_pictures_texts_fields_and_ext_records_up_to_their_bounds() {
    let mut arena = TestArena::new();
    let layout = arena.layout;
    let mut solver = LayoutSolver::new();

    let rodata = layout.rodata_offset as usize;
    arena.as_bytes_mut()[rodata..rodata + 33].fill(0xFF);
    let stale = GpuPrimitive {
        size: [1.0, 1.0],
        ..GpuPrimitive::default()
    };
    let mut prims = vec![stale; PRIMITIVE_CAPACITY];
    let stretched = build_image_record(4, 2, IMAGE_FIT_FILL | IMAGE_PIXELATED);
    let record_bytes = arena.write_ext_table(&stretched);
    for pixels_offset in [layout.rodata_offset, layout.rodata_offset + 1] {
        let valid_rgba = [UiElement {
            parent_index: u32::MAX,
            layout_flags: PIXELS_LEAF,
            bg_color: PAINT_REST_BG,
            border_color: 0xCBA6F7FF,
            border_width: 2,
            corner_radius: 8,
            text_offset: pixels_offset,
            text_len: 32,
            width: 320,
            height: 200,
            ext_index: 1,
            ..Default::default()
        }];
        arena.capture(&mut solver, &valid_rgba, record_bytes).unwrap();
        prims.fill(stale);
        let solved = solver.solve(
            ClipRect::from_viewport(0, 0, 800, 600),
            &ScrollStates::default(),
            0,
            0,
            0,
            None,
            None,
            &mut DeterministicFonts::default(),
            &mut prims,
        );
        assert_eq!(solved.emitted_primitives, 1);
        let unplaced = GpuPrimitive::pack_kind_and_offset(PRIM_KIND_IMAGE, IMAGE_SLOT_NONE);
        assert_eq!(prims[0].kind_and_offset, unplaced);
        let dropped = solver.place_images(&mut prims, |offset, size, pixels| {
            assert_eq!([offset, size[0].into(), size[1].into()], [pixels_offset, 4, 2]);
            assert_eq!(pixels, [0xFF; 32]);
            Some(7)
        });
        assert_eq!(dropped, 0);
        assert_eq!(
            [
                prims[0].kind_and_offset,
                prims[0].shadow_blur,
                prims[0].border_width_and_sides
            ],
            [
                GpuPrimitive::pack_kind_and_offset(PRIM_KIND_IMAGE, 7),
                GpuPrimitive::pack_image_dest([320, 200]),
                GpuPrimitive::pack_border_width_and_sides(2, 0)
                    | GpuPrimitive::pack_image_fields([320, 200], u8::MAX, true),
            ]
        );
        assert_eq!([prims[0].bg_color, prims[0].border_color], [PAINT_REST_BG, 0xCBA6F7FF]);
    }
    arena.ext = [0, 0];

    let root = UiElement {
        parent_index: u32::MAX,
        ..Default::default()
    };
    let text = |text_offset: u32, text_len: u32| UiElement {
        text_offset,
        text_len,
        ..root
    };
    let frame_end = layout.frame_arena_offset + layout.frame_arena_size;
    assert_eq!(
        arena.capture(&mut solver, &[text(frame_end - 16, 16)], 16),
        Ok(()),
        "text in the frame tail"
    );
    assert_eq!(
        arena.capture(&mut solver, &[text(layout.data_offset, 64)], 0),
        Ok(()),
        "text in .data + .bss"
    );
    assert_eq!(
        arena.capture(&mut solver, &[text(layout.heap_offset, 8)], 0),
        Ok(()),
        "text in the heap"
    );

    let pixel_bytes = 32 * 32 * 4;
    let record_bytes = arena.write_ext_table(&build_image_record(32, 32, 0));
    let picture = UiElement {
        layout_flags: PIXELS_LEAF,
        ext_index: 1,
        ..text(layout.rodata_offset, pixel_bytes)
    };
    let mut pictures = vec![picture; (MAX_FRAME_ARENA_BYTES / pixel_bytes) as usize];
    pictures[1..].iter_mut().for_each(|element| element.parent_index = 0);
    assert_eq!(
        arena.capture(&mut solver, &pictures, record_bytes),
        Ok(()),
        "elements aliasing one buffer up to the pixel limit"
    );
    arena.ext = [0, 0];

    arena.write_text_input(layout.data_offset, 5, b"hello");
    arena.write_text_input(layout.heap_offset, 3, b"abc");
    arena.write_text_input(layout.heap_offset + 16, 4, b"a\nb\r");
    let field = |id: u64, text_offset: u32, flags: u32| UiElement {
        id,
        parent_index: 0,
        layout_flags: TEXT_INPUT_LEAF | flags,
        ..text(text_offset, 8)
    };
    let fields = [
        root,
        field(FIELD, layout.data_offset, 0),
        field(OTHER_FIELD, layout.heap_offset, 0),
        field(id("one_line"), layout.heap_offset + 16, 0),
        field(id("lines"), layout.heap_offset + 16, LAYOUT_TEXT_WRAP),
    ];
    assert_eq!(arena.capture(&mut solver, &fields, 0), Ok(()));
    let texts = [1, 2, 3, 4].map(|index| solver.element_text(index));
    assert_eq!(texts, ["hello", "abc", "ab", "a\nb\r"]);

    let frame_bytes_used = (MAX_EXT_RECORD_WORDS * size_of::<u32>()) as u32;
    let table = frame_end - frame_bytes_used;
    let hover_bg = EXT_HOVER_PAINT | EXT_PAINT_BG << EXT_HOVER_FIELDS_SHIFT;
    arena.write_words(table, &[hover_bg, PAINT_HOVER_BG, 0, 0, 0]);
    arena.ext = [table, 5];
    let plain = UiElement {
        parent_index: 0,
        ..Default::default()
    };
    let mut painted = plain;
    painted.ext_index = 1;
    assert_eq!(
        arena.capture(&mut solver, &[root, plain, painted], frame_bytes_used),
        Ok(()),
        "a record that fits its table"
    );
    arena.write_words(table, &[EXT_SIZING, 120 | 720 << 16, 68, 0, 0]);
    assert_eq!(
        arena.capture(&mut solver, &[root, plain, painted], frame_bytes_used),
        Ok(()),
        "a record with only bounds that fits its table"
    );
    let whole_view = u32::from(MAX_VIEW_PERMILLE) | u32::from(MAX_VIEW_PERMILLE) << 16;
    arena.write_words(table, &[EXT_SIZING, 0, 0, 0, whole_view]);
    assert_eq!(
        arena.capture(&mut solver, &[root, plain, painted], frame_bytes_used),
        Ok(()),
        "a record with lengths of the View at their bounds"
    );
    let lengths_flags = u32::from(CQ_LERP_FONT_SIZE) << CQ_LERP_FLAGS_SHIFT;
    let lengths = [EXT_CQ_LERP, 0, 0, 1 << 16, lengths_flags, 0, 0];
    arena.write_words(table, &lengths);
    arena.ext = [table, lengths.len() as u32];
    assert_eq!(
        arena.capture(&mut solver, &[root, plain, painted], frame_bytes_used),
        Ok(()),
        "a record with only lengths that fits its table"
    );
    arena.write_words(table, &[EXT_CQ_TRACK, 1 << 16, 0]);
    arena.ext = [table, 3];
    assert_eq!(
        arena.capture(&mut solver, &[root, plain, painted], frame_bytes_used),
        Ok(()),
        "a record with only a track that fits its table"
    );
    let active_bg = EXT_ACTIVE_PAINT | EXT_PAINT_BG << EXT_ACTIVE_FIELDS_SHIFT;
    let offset_bits = EXT_OFFSET | EXT_OFFSET_X_PERMILLE;
    let full = [
        hover_bg | active_bg | EXT_SIZING | EXT_CQ_LERP | offset_bits | EXT_CQ_TRACK,
        PAINT_HOVER_BG,
        0,
        0,
        0,
        PAINT_ACTIVE_BG,
        0,
        0,
        0,
        120 | 720 << 16,
        68,
        u32::from(u16::MAX),
        0,
        u32::MAX,
        u32::MAX,
        u32::from(u16::MAX) | u32::from(FONT_PX_MASK) << 16,
        u32::from(u16::MAX) | 0xFF << 16 | u32::from(CQ_LERP_LINEAR | CQ_LERP_LENGTH_FLAGS) << CQ_LERP_FLAGS_SHIFT,
        u32::MAX,
        u32::from(u8::MAX),
        (-MAX_OFFSET_PERMILLE) as u32,
        MAX_OFFSET_PX as u32,
        u32::from(u16::MAX) << 16,
        u32::from(u8::MAX),
    ];
    arena.write_words(table, &full);
    arena.ext = [table, full.len() as u32];
    let overlaid = UiElement {
        layout_flags: OVERLAY,
        ..painted
    };
    assert_eq!(
        arena.capture(&mut solver, &[root, plain, overlaid], frame_bytes_used),
        Ok(()),
        "a record with every block but the block of a virtual list, a line gap, lengths, a track and offsets at their bounds"
    );
    let viewport = ClipRect::from_viewport(0, 0, 800, 600);
    solver.solve(
        viewport,
        &ScrollStates::default(),
        -1,
        -1,
        0,
        None,
        None,
        &mut DeterministicFonts::default(),
        &mut [],
    );
    let rect = solver.node_rect(2);
    assert_eq!([rect.x, rect.y, rect.w, rect.h], [-8000, MAX_PX, 120, 68]);
    let more = [EXT_LINK | EXT_LABEL_FOR | EXT_SLIDER, 0, 0, 1, 0, u32::MAX, u32::MAX];
    let mut longest = full.to_vec();
    longest[0] |= EXT_VIRTUAL_LIST | EXT_MORE;
    let height_word = 10;
    longest[height_word] = 0;
    longest.extend([MAX_VIRTUAL_PX; 2]);
    longest.extend(more);
    let other_leaf_words = EXT_IMAGE_BLOCK_WORDS + EXT_COLOR_FIELD_BLOCK_WORDS;
    assert_eq!(longest.len() + other_leaf_words, MAX_EXT_RECORD_WORDS);
    arena.write_words(table, &longest);
    arena.ext = [table, longest.len() as u32];
    assert_eq!(
        arena.capture(&mut solver, &[root, plain, overlaid], frame_bytes_used),
        Ok(()),
        "a record with every block a column takes, the block of a virtual list among them, at its longest"
    );
    let mut pictured = full.to_vec();
    pictured[0] |= EXT_IMAGE | EXT_MORE;
    let mode = (IMAGE_MODE_BITS & !IMAGE_FIT_MASK) | IMAGE_FIT_NONE;
    pictured.extend([1 | 1 << 16, mode, 0, 0]);
    pictured.extend(more);
    let other_words = EXT_VIRTUAL_LIST_BLOCK_WORDS + EXT_COLOR_FIELD_BLOCK_WORDS;
    assert_eq!(pictured.len() + other_words, MAX_EXT_RECORD_WORDS);
    arena.write_words(table, &pictured);
    arena.ext = [table, pictured.len() as u32];
    let picture = UiElement {
        layout_flags: OVERLAY | PIXELS_LEAF,
        text_offset: layout.rodata_offset,
        text_len: 4,
        ..painted
    };
    assert_eq!(
        arena.capture(&mut solver, &[root, plain, picture], frame_bytes_used),
        Ok(()),
        "a record with every block a picture takes, the image block at its bounds among them, at its longest"
    );
    let mut colored = full.to_vec();
    colored[0] |= EXT_MORE;
    colored.extend(more);
    colored[full.len()] |= EXT_COLOR_FIELD;
    colored.extend([u32::MAX, COLOR_FIELD_ALPHA]);
    let other_words = EXT_VIRTUAL_LIST_BLOCK_WORDS + EXT_IMAGE_BLOCK_WORDS;
    assert_eq!(colored.len() + other_words, MAX_EXT_RECORD_WORDS);
    arena.write_words(table, &colored);
    arena.ext = [table, colored.len() as u32];
    let color_part = UiElement {
        layout_flags: OVERLAY | PIXELS_LEAF,
        ..painted
    };
    assert_eq!(
        arena.capture(&mut solver, &[root, plain, color_part], frame_bytes_used),
        Ok(()),
        "a record with every block a part of a color picker takes, the color block at its bounds among them"
    );
    arena.ext = [0, 0];
    let aligned = UiElement {
        layout_flags: CONTAINER_WRAP_STACK | ALIGN_SPACE_BETWEEN << MAIN_ALIGN_SHIFT | ALIGN_END << CROSS_ALIGN_SHIFT,
        ..root
    };
    assert_eq!(
        arena.capture(&mut solver, &[aligned], 0),
        Ok(()),
        "a stack that spreads its children and puts them at the end of its cross axis"
    );

    assert!(arena.capture(&mut solver, &[text(layout.stack_offset, 4)], 0).is_err());
    let solved = solver.solve(
        ClipRect::from_viewport(0, 0, 800, 600),
        &ScrollStates::default(),
        0,
        0,
        0,
        None,
        None,
        &mut DeterministicFonts::default(),
        &mut prims,
    );
    assert_eq!(solved.emitted_primitives, 0, "a failed Pass 0 leaves nothing to solve");
}

// Catches a Tab that follows the order of the ids after the duplicate check sorts them, a Shift+Tab that steps forward,
// and a requested focus that names no element of the frame that takes the focus.
#[test]
fn pass0_keeps_the_fields_in_tree_order_and_drops_a_focus_request_for_anything_else() {
    let mut arena = TestArena::new();
    let mut elements = [1, 3, 2].map(|id| UiElement {
        id,
        parent_index: 0,
        layout_flags: TEXT_INPUT_LEAF,
        text_offset: arena.layout.data_offset,
        text_len: 4,
        ..Default::default()
    });
    elements[0].parent_index = u32::MAX;
    let mut solver = LayoutSolver::new();
    arena.capture(&mut solver, &elements, 0).unwrap();
    let steps = [false, true].map(|is_backward| solver.find_next_focus(1, is_backward));
    assert_eq!(steps, [Some(3), Some(2)]);

    let request_focus = |arena: &mut TestArena, solver: &mut LayoutSolver, id: u64| {
        let start = arena.layout.frame_arena_offset as usize + core::mem::offset_of!(FrameContext, requested_focus_id);
        arena.as_bytes_mut()[start..start + 8].copy_from_slice(&id.to_le_bytes());
        solver
            .capture_and_validate_pass0(&arena.view(), [0, 0], &mut EncodedImages::default())
            .unwrap();
        solver.requested_focus()
    };
    let kept = [3, 7].map(|id| request_focus(&mut arena, &mut solver, id));
    assert_eq!(kept, [3, 0]);
}

// Catches a Tab that stops on an element with no role, a disabled one or the second copy of an id, a first Tab that finds
// nothing with no focus, a Shift+Tab that does not start from the last stop, a Tab that leaves an open modal or lands on the
// elements behind it, a modal with nothing to focus that hands the Tab elsewhere, and a ring drawn on an element it never
// takes or around the wrong box.
#[test]
fn tab_stops_once_per_focusable_id_and_stays_inside_the_last_open_modal() {
    let mut arena = TestArena::new();
    let mut solver = LayoutSolver::new();
    let element = |id, parent_index, role, a11y_flags| UiElement {
        id,
        parent_index,
        role,
        a11y_flags,
        width: 40,
        height: 20,
        ..Default::default()
    };
    let page = [
        UiElement {
            height: 600,
            ..element(1, u32::MAX, 0, 0)
        },
        element(2, 0, ROLE_BUTTON, 0),
        element(3, 0, 0, 0),
        element(4, 0, ROLE_CHECKBOX, A11Y_DISABLED),
        element(5, 0, ROLE_LINK, 0),
        element(2, 0, ROLE_BUTTON, 0),
        element(DISABLED_ID, 0, ROLE_BUTTON, 0),
        element(6, 0, ROLE_TAB, 0),
    ];
    arena.capture(&mut solver, &page, 0).unwrap();
    let walk = |solver: &LayoutSolver, is_backward| {
        let mut stops = Vec::new();
        let mut focused = 0;
        for _ in 0..4 {
            focused = solver.find_next_focus(focused, is_backward).unwrap();
            stops.push(focused);
        }
        stops
    };
    assert_eq!(walk(&solver, false), [2, 5, 6, 2]);
    assert_eq!(walk(&solver, true), [6, 5, 2, 6]);
    assert_eq!(solver.find_focusable_index(2), Some(1));

    let mut with_modal = page.to_vec();
    with_modal.extend([
        element(7, 0, ROLE_DIALOG, A11Y_MODAL),
        element(8, 8, ROLE_BUTTON, 0),
        element(9, 8, ROLE_SWITCH, 0),
        element(10, 0, ROLE_BUTTON, 0),
    ]);
    arena.capture(&mut solver, &with_modal, 0).unwrap();
    assert_eq!(solver.calculate_focus_scope(), 8..11);
    assert_eq!(walk(&solver, false), [8, 9, 8, 9]);
    assert_eq!(solver.find_focusable_index(2), None);
    with_modal.truncate(9);
    arena.capture(&mut solver, &with_modal, 0).unwrap();
    assert_eq!(solver.find_next_focus(2, false), None);

    arena.capture(&mut solver, &page, 0).unwrap();
    let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
    let viewport = ClipRect::from_viewport(0, 0, 800, 600);
    assert_eq!(find_focus_ring(&solver, 4, viewport), None);
    let solved = solver.solve(
        viewport,
        &ScrollStates::default(),
        -1,
        -1,
        0,
        None,
        None,
        &mut DeterministicFonts::default(),
        &mut prims,
    );
    assert_eq!(solved.emitted_primitives, 0);
    let link = solver.node_rect(4);
    let ring = find_focus_ring(&solver, 4, viewport).unwrap();
    assert_eq!(ring.pos, [link.x as f32 - 4.0, link.y as f32 - 4.0]);
    assert_eq!(ring.size, [link.w as f32 + 8.0, link.h as f32 + 8.0]);
    assert_eq!([ring.bg_color, ring.border_color], [0, solver.theme().focus_ring]);
    let outside = ClipRect::from_viewport(0, 600, 800, 600);
    assert_eq!(find_focus_ring(&solver, 4, outside), None);
}

// Catches a radio group that gets more than one Tab stop, drops a focused-but-not-yet-toggled radio back to the start of
// the page on Tab, hides non-radio focusables inside a group or standalone radios outside one, leaks across nested groups
// or modals, or fails to wrap arrow stepping across nested rows and disabled radios.
#[test]
fn radio_groups_use_roving_tab_and_wrap_arrow_steps() {
    let mut arena = TestArena::new();
    let mut solver = LayoutSolver::new();
    let element = |id, parent_index, role, a11y_flags| UiElement {
        id,
        parent_index,
        role,
        a11y_flags,
        width: 40,
        height: 20,
        ..Default::default()
    };
    let walk = |solver: &LayoutSolver, is_backward: bool, count: usize| {
        let mut stops = Vec::new();
        let mut focused = 0;
        for _ in 0..count {
            focused = solver.find_next_focus(focused, is_backward).unwrap();
            stops.push(focused);
        }
        stops
    };

    // 0 root, 1 button 10, 2 radio group (not focusable even with id 20)
    //   3 row wrapper -> 4 radio 21, 5 radio 22 (toggled), 6 link 23 (stays a Tab stop),
    //   7 radio 24 (disabled), 8 radio DISABLED_ID, 9 radio 25
    // 10 unselected radio group (id 30) -> 11 radio 31, 12 radio 32
    // 13 standalone radio 40 (outside any group), 14 slider 50
    let page = [
        UiElement {
            height: 600,
            ..element(1, u32::MAX, 0, 0)
        },
        element(10, 0, ROLE_BUTTON, 0),
        element(20, 0, ROLE_RADIO_GROUP, 0),
        element(0, 2, 0, 0),
        element(21, 3, ROLE_RADIO, 0),
        element(22, 3, ROLE_RADIO, A11Y_TOGGLED),
        element(23, 3, ROLE_LINK, 0),
        element(24, 3, ROLE_RADIO, A11Y_DISABLED),
        element(DISABLED_ID, 3, ROLE_RADIO, 0),
        element(25, 2, ROLE_RADIO, 0),
        element(30, 0, ROLE_RADIO_GROUP, 0),
        element(31, 10, ROLE_RADIO, 0),
        element(32, 10, ROLE_RADIO, 0),
        element(40, 0, ROLE_RADIO, 0),
        element(50, 0, ROLE_SLIDER, 0),
    ];
    arena.capture(&mut solver, &page, 0).unwrap();
    assert_eq!(solver.find_focusable_role(20), None);
    assert_eq!(solver.find_focusable_role(22), Some(ROLE_RADIO));
    assert_eq!(solver.find_focusable_role(50), Some(ROLE_SLIDER));
    // Forward Tab enters unselected group 10 at its first radio (31), and Shift+Tab enters at its last radio (32).
    assert_eq!(walk(&solver, false, 6), [10, 22, 23, 31, 40, 50]);
    assert_eq!(walk(&solver, true, 6), [50, 40, 32, 23, 22, 10]);
    // Focusing an unselected radio (e.g. arrow key before guest updates A11Y_TOGGLED) keeps it as the group stop so
    // Tab advances in tree order without wrapping to the first stop.
    assert_eq!(solver.find_next_focus(25, false), Some(31));
    assert_eq!(solver.find_next_focus(25, true), Some(23));
    assert_eq!(solver.find_next_focus(21, false), Some(23));
    assert_eq!(solver.find_next_focus(32, false), Some(40));

    // Arrow stepping wraps across nested rows, skips disabled radios and non-radio controls.
    assert_eq!(solver.find_radio_group_step(21, false), Some((22, true)));
    assert_eq!(solver.find_radio_group_step(22, false), Some((25, false)));
    assert_eq!(solver.find_radio_group_step(25, false), Some((21, false)));
    assert_eq!(solver.find_radio_group_step(21, true), Some((25, false)));
    assert_eq!(solver.find_radio_group_step(25, true), Some((22, true)));
    assert_eq!(solver.find_radio_group_step(40, false), None);
    assert_eq!(solver.find_radio_group_step(50, false), None);

    // Nested radio groups, single-radio groups, and modal boundaries stay isolated.
    let nested = [
        element(1, u32::MAX, 0, 0),
        element(100, 0, ROLE_RADIO_GROUP, 0),
        element(101, 1, ROLE_RADIO, A11Y_TOGGLED),
        element(200, 1, ROLE_RADIO_GROUP, 0),
        element(201, 3, ROLE_RADIO, 0),
        element(202, 3, ROLE_RADIO, A11Y_TOGGLED),
        element(102, 1, ROLE_RADIO, 0),
        element(300, 0, ROLE_RADIO_GROUP, 0),
        element(301, 7, ROLE_RADIO, 0),
    ];
    arena.capture(&mut solver, &nested, 0).unwrap();
    assert_eq!(walk(&solver, false, 3), [101, 202, 301]);
    assert_eq!(solver.find_radio_group_step(101, false), Some((102, false)));
    assert_eq!(solver.find_radio_group_step(102, false), Some((101, true)));
    assert_eq!(solver.find_radio_group_step(202, false), Some((201, false)));
    assert_eq!(solver.find_radio_group_step(301, false), Some((301, false)));
    assert_eq!(solver.find_radio_group_step(301, true), Some((301, false)));

    // A modal inside a radio group does not inherit the outer radio group across the modal boundary.
    let modal_inside_group = [
        element(1, u32::MAX, 0, 0),
        element(100, 0, ROLE_RADIO_GROUP, 0),
        element(101, 1, ROLE_RADIO, A11Y_TOGGLED),
        element(200, 1, ROLE_DIALOG, A11Y_MODAL),
        element(201, 3, ROLE_RADIO, 0),
        element(202, 3, ROLE_RADIO, 0),
    ];
    arena.capture(&mut solver, &modal_inside_group, 0).unwrap();
    assert_eq!(walk(&solver, false, 2), [201, 202]);
    assert_eq!(solver.find_radio_group_step(201, false), None);

    // A duplicate id inside a radio group loses to the earlier focusable, and a text input with ROLE_RADIO stays a text
    // input stop outside radio stepping.
    let mut text_radio = element(403, 2, ROLE_RADIO, 0);
    text_radio.layout_flags = TEXT_INPUT_LEAF;
    text_radio.text_offset = arena.layout.data_offset;
    text_radio.text_len = 4;
    let shadowed = [
        element(1, u32::MAX, 0, 0),
        element(401, 0, ROLE_BUTTON, 0),
        element(400, 0, ROLE_RADIO_GROUP, 0),
        element(401, 2, ROLE_RADIO, A11Y_TOGGLED),
        element(402, 2, ROLE_RADIO, 0),
        text_radio,
        element(404, 2, ROLE_RADIO, 0),
    ];
    arena.capture(&mut solver, &shadowed, 0).unwrap();
    assert_eq!(walk(&solver, false, 3), [401, 402, 403]);
    assert_eq!(solver.find_radio_group_step(401, false), None);
    assert_eq!(solver.find_radio_group_step(403, false), None);
    assert_eq!(solver.find_radio_group_step(402, false), Some((404, false)));
    assert_eq!(solver.find_radio_group_step(404, false), Some((402, false)));
}

// Catches a ring cut to the box of its own element, which erases it, a ring cut by a parent as tall as its element, which
// loses three of its sides in a row of buttons, a ring that reaches past the edge of an ancestor that cuts its element,
// and a ring drawn around an element clipped out of sight.
#[test]
fn the_focus_ring_keeps_to_the_edges_an_ancestor_cuts() {
    let mut arena = TestArena::new();
    let mut solver = LayoutSolver::new();
    let element = |id, parent_index, layout_flags, role, [width, height]: [u16; 2]| UiElement {
        id,
        parent_index,
        layout_flags,
        role,
        width,
        height,
        ..Default::default()
    };
    let mut root = element(1, u32::MAX, CONTAINER_COL, 0, [800, 600]);
    root.padding = [50; 4];
    let page = [
        root,
        element(0, 0, CONTAINER_ROW, 0, [0, 0]),
        element(2, 1, 0, ROLE_BUTTON, [40, 20]),
        element(0, 0, CONTAINER_COL, 0, [30, 10]),
        element(3, 3, 0, ROLE_BUTTON, [40, 20]),
        element(4, 3, 0, ROLE_BUTTON, [40, 20]),
    ];
    arena.capture(&mut solver, &page, 0).unwrap();
    let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
    let viewport = ClipRect::from_viewport(0, 0, 800, 600);
    solver.solve(
        viewport,
        &ScrollStates::default(),
        -1,
        -1,
        0,
        None,
        None,
        &mut DeterministicFonts::default(),
        &mut prims,
    );
    let ring_bounds = |index: usize| {
        let rect = solver.node_rect(index);
        ClipRect::from_rect(rect.x - 4, rect.y - 4, rect.w + 8, rect.h + 8)
    };

    let in_row = find_focus_ring(&solver, 2, viewport).unwrap();
    let bounds = ring_bounds(2);
    assert_eq!(
        [in_row.clip_min_xy, in_row.clip_max_xy],
        [bounds.pack_min(), bounds.pack_max()]
    );

    let cut = find_focus_ring(&solver, 4, viewport).unwrap();
    let parent = solver.node_rect(3);
    let bounds = ring_bounds(4);
    let expected = ClipRect {
        max_x: parent.x + parent.w,
        max_y: parent.y + parent.h,
        ..bounds
    };
    assert_eq!(
        [cut.clip_min_xy, cut.clip_max_xy],
        [expected.pack_min(), expected.pack_max()]
    );

    assert_eq!(find_focus_ring(&solver, 5, viewport), None);
}

// Catches a Pass 0 that accepts a frame whose last text ends inside a character, that drops the line breaks of a
// field of one line before its check so the character they cut joins again, that names an element other than the
// first text that is not UTF-8 by itself, that reads the pixels of a picture as text while it looks for that
// element, or that rejects texts and fields with characters of two to four bytes.
#[test]
fn pass0_names_the_first_text_that_is_not_utf8_by_itself() {
    let mut arena = TestArena::new();
    let layout = arena.layout;
    let pieces: [&[u8]; 6] = [
        b"ab",
        &[0x80, b'c'],
        &[b'a', 0xFF, b'b'],
        &[0xE2, 0x82],
        "é€😀".as_bytes(),
        &[0xFF],
    ];
    for (k, piece) in pieces.iter().enumerate() {
        let start = (layout.heap_offset as usize) + 16 * k;
        arena.as_bytes_mut()[start..start + piece.len()].copy_from_slice(piece);
    }
    let split_field_offset = layout.heap_offset + 256;
    let field_offset = split_field_offset + 16;
    arena.write_text_input(split_field_offset, 3, &[0xC3, b'\n', 0xA9]);
    arena.write_text_input(field_offset, 5, "x\r\né".as_bytes());
    let root = UiElement {
        parent_index: u32::MAX,
        ..Default::default()
    };
    let text = |k: usize| UiElement {
        parent_index: 0,
        text_offset: layout.heap_offset + 16 * k as u32,
        text_len: pieces[k].len() as u32,
        ..Default::default()
    };
    let field = |text_offset: u32| UiElement {
        id: FIELD,
        parent_index: 0,
        layout_flags: TEXT_INPUT_LEAF,
        text_offset,
        text_len: 8,
        ..Default::default()
    };
    let record_bytes = arena.write_ext_table(&build_image_record(1, 1, 0));
    let picture = UiElement {
        parent_index: 0,
        layout_flags: PIXELS_LEAF,
        text_offset: layout.rodata_offset,
        text_len: 4,
        ext_index: 1,
        ..Default::default()
    };
    let mut solver = LayoutSolver::new();
    let rejected = [
        ("a continuation byte at the start", vec![text(0), text(1)], 2),
        ("a bad byte in the middle", vec![text(0), text(2), text(0)], 2),
        ("the last text cut in a character", vec![text(0), text(3)], 2),
        (
            "a bad text before a bad field",
            vec![text(5), field(split_field_offset)],
            1,
        ),
        (
            "a line break that cuts a character",
            vec![text(0), field(split_field_offset)],
            2,
        ),
        ("a picture between two texts", vec![text(4), picture, text(5)], 3),
    ];
    for (name, children, index) in rejected {
        let elements = [&[root][..], &children].concat();
        let result = arena.capture(&mut solver, &elements, record_bytes);
        assert_eq!(result, Err(LayoutError::InvalidUtf8 { index }), "{name}");
    }
    let elements = [root, text(4), picture, text(0), field(field_offset)];
    assert_eq!(arena.capture(&mut solver, &elements, record_bytes), Ok(()));
    let texts = [1, 3, 4].map(|index| solver.element_text(index));
    assert_eq!(texts, ["é€😀", "ab", "xé"]);
}

// Catches a Pass 0 that lets through a watch no Host knows, a watched element the Host could not find by its id, two watched
// elements with one id or more than the limit of the Frame Arena, an error that is not the first in element order, and a list
// kept from an earlier frame.
#[test]
fn pass0_lists_the_watched_elements_and_refuses_one_the_host_cannot_find_by_its_id() {
    let mut arena = TestArena::new();
    let mut solver = LayoutSolver::new();
    let watched = |id: u64, watch: u32| UiElement {
        id,
        parent_index: 0,
        layout_flags: watch << WATCH_SHIFT,
        ..Default::default()
    };
    let root = UiElement {
        parent_index: u32::MAX,
        ..watched(ROW, WATCH_SIZE_AND_VISIBILITY)
    };
    let elements = [root, watched(0, WATCH_NONE), watched(CARD, WATCH_SCROLL)];
    arena.capture(&mut solver, &elements, 0).unwrap();
    assert_eq!(solver.frame.watched, [0, 2]);
    let invalid = |index, reason| LayoutError::InvalidWatch { index, reason };
    let refused = [
        (
            "the disabled id",
            vec![root, watched(DISABLED_ID, WATCH_SIZE_AND_VISIBILITY)],
            invalid(1, IdRefusal::Disabled),
        ),
        (
            "one id twice",
            vec![
                root,
                watched(CARD, WATCH_SIZE_AND_VISIBILITY),
                watched(CARD, WATCH_SCROLL),
            ],
            invalid(2, IdRefusal::Repeated),
        ),
        (
            "one id three times",
            vec![
                root,
                watched(CARD, WATCH_SIZE_AND_VISIBILITY),
                watched(CARD, WATCH_SIZE_AND_VISIBILITY),
                watched(CARD, WATCH_SIZE_AND_VISIBILITY),
            ],
            invalid(2, IdRefusal::Repeated),
        ),
        (
            "a repeated id before the id 0",
            vec![
                root,
                watched(CARD, WATCH_SIZE_AND_VISIBILITY),
                watched(CARD, WATCH_SIZE_AND_VISIBILITY),
                watched(0, WATCH_SIZE_AND_VISIBILITY),
            ],
            invalid(2, IdRefusal::Repeated),
        ),
        (
            "the id 0 before a repeated id",
            vec![
                root,
                watched(CARD, WATCH_SIZE_AND_VISIBILITY),
                watched(0, WATCH_SIZE_AND_VISIBILITY),
                watched(CARD, WATCH_SIZE_AND_VISIBILITY),
            ],
            invalid(2, IdRefusal::Zero),
        ),
    ];
    for (name, elements, error) in refused {
        let result = arena.capture(&mut solver, &elements, 0);
        assert_eq!(result, Err(error), "{name}");
        assert!(!solver.has_watches(), "{name}");
    }
    let limit = calculate_max_watch_entries(arena.layout.frame_arena_size);
    let mut crowded: Vec<UiElement> = iter::once(root)
        .chain((0..limit).map(|k| watched(item_id("cell", k), WATCH_SIZE_AND_VISIBILITY)))
        .collect();
    let crowded_end = crowded.len() - 1;
    assert_eq!(
        arena.capture(&mut solver, &crowded, 0),
        Err(invalid(crowded_end, IdRefusal::TooMany))
    );
    crowded.pop();
    arena.capture(&mut solver, &crowded, 0).unwrap();
    assert_eq!(solver.frame.watched.len(), limit as usize);
    let plain = UiElement {
        parent_index: u32::MAX,
        ..Default::default()
    };
    arena.capture(&mut solver, &[plain], 0).unwrap();
    assert!(!solver.has_watches());
}

// Catches a long title cut inside a character or read past the cut, a short title that ends inside a character, invalid UTF-8
// before the cut, a character a title never holds that stays in it, and a title kept from an earlier frame.
#[test]
fn pass0_cuts_a_long_title_on_a_character_and_leaves_out_what_a_title_never_holds() {
    let mut arena = TestArena::new();
    let layout = arena.layout;
    let mut solver = LayoutSolver::new();
    let long = |head: &str, tail: &[u8]| [head.as_bytes(), tail].concat();
    let cut_in_beta = long(&"a".repeat(127), "βcc".as_bytes());
    let bad_after_cut = long(&"a".repeat(MAX_TITLE_BYTES), &[0xFF; 8]);
    let bad_before_cut = long(&"a".repeat(10), &[0xFF; 150]);
    let accepted: [(&str, &[u8], &str); 6] = [
        ("a short title", b"E1M1: Hangar", "E1M1: Hangar"),
        ("no length", b"", ""),
        (
            "controls, a BiDi override and an icon",
            "Level\u{202E} 1\u{E00B}\n".as_bytes(),
            "Level 1",
        ),
        ("a cut inside a character", &cut_in_beta, &"a".repeat(127)),
        (
            "invalid bytes after the cut",
            &bad_after_cut,
            &"a".repeat(MAX_TITLE_BYTES),
        ),
        ("nothing a title holds", "\u{202E}\u{F0000}".as_bytes(), ""),
    ];
    let rodata = layout.rodata_offset;
    let root = [UiElement {
        parent_index: u32::MAX,
        ..Default::default()
    }];
    for (name, bytes, title) in accepted {
        let start = rodata as usize;
        arena.as_bytes_mut()[start..start + bytes.len()].copy_from_slice(bytes);
        arena.title_offset = if bytes.is_empty() { 0 } else { rodata };
        arena.title_len = bytes.len() as u16;
        assert_eq!(arena.capture(&mut solver, &root, 0), Ok(()), "{name}");
        assert_eq!(solver.title(), title, "{name}");
    }
    let refused: [&[u8]; 2] = [b"ab\xCE", &bad_before_cut];
    for bytes in refused {
        let start = rodata as usize;
        arena.as_bytes_mut()[start..start + bytes.len()].copy_from_slice(bytes);
        arena.title_offset = rodata;
        arena.title_len = bytes.len() as u16;
        let result = arena.capture(&mut solver, &root, 0);
        assert_eq!(result, Err(LayoutError::InvalidTitleUtf8), "{bytes:?}");
        assert_eq!(solver.title(), "", "{bytes:?}");
    }
}

// Catches a watched box measured outside its padding, off the origin of the View or before the scroll of the page, a root whose
// content leaves out its padding or whose scroll skips the clamp of the solve, a box out of sight marked visible, a wake for a
// move alone of a box watched for its size, and a missed wake for a new id, a new size, a change of visibility or a scroll or
// content the root watches.
#[test]
fn watched_boxes_hold_the_inner_box_inside_the_view_and_wake_the_guest_only_for_what_they_watch() {
    let mut arena = TestArena::new();
    let mut solver = LayoutSolver::new();
    let root = UiElement {
        id: ROW,
        parent_index: u32::MAX,
        layout_flags: CONTAINER_COL | LAYOUT_SCROLL_Y | WATCH_SCROLL << WATCH_SHIFT,
        padding: [10, 20, 30, 40],
        ..Default::default()
    };
    let card = UiElement {
        id: CARD,
        parent_index: 0,
        layout_flags: WATCH_SIZE_AND_VISIBILITY << WATCH_SHIFT,
        width: 100,
        height: 50,
        padding: [1, 2, 3, 4],
        ..Default::default()
    };
    let filler = UiElement {
        parent_index: 0,
        height: 3000,
        ..Default::default()
    };
    arena.capture(&mut solver, &[root, card, filler], 0).unwrap();
    let view_rect = ClipRect::from_viewport(5, 7, 800, 600);
    let solve = |solver: &mut LayoutSolver, scroll_y: i32| {
        solver.solve(
            view_rect,
            &scroll_root(solver, scroll_y),
            -1,
            -1,
            0,
            None,
            None,
            &mut DeterministicFonts::default(),
            &mut [],
        );
    };
    solve(&mut solver, 9999);
    let mut entries = Vec::new();
    assert!(solver.build_watch_entries(&[], &mut entries));
    let max_scroll_y = 10 + 50 + 3000 + 30 - 600;
    let root_entry = WatchEntry {
        id: ROW,
        x: 40,
        y: 10,
        width: 740,
        height: 560,
        content_width: 740,
        content_height: 3050,
        scroll_y: max_scroll_y,
        dev_inner_width: 740,
        dev_inner_height: 560,
        flags: WATCH_FLAG_VISIBLE,
        ..WatchEntry::default()
    };
    let card_entry = WatchEntry {
        id: CARD,
        x: 44,
        y: 10 + 1 - max_scroll_y,
        width: 94,
        height: 46,
        content_width: 94,
        content_height: 46,
        dev_inner_width: 94,
        dev_inner_height: 46,
        ..WatchEntry::default()
    };
    assert_eq!(entries, [root_entry, card_entry]);
    let sent = entries.clone();
    assert!(!solver.build_watch_entries(&sent, &mut entries));
    type EditSent = fn(&mut [WatchEntry]);
    let change = |edit: EditSent| {
        let mut changed = sent.clone();
        edit(&mut changed);
        changed
    };
    let quiet = change(|sent| {
        sent[0].x += 1;
        sent[1].x += 3;
        sent[1].y -= 3;
    });
    assert!(!solver.build_watch_entries(&quiet, &mut entries), "moves alone");
    let waking: [(&str, EditSent); 5] = [
        ("a new size", |sent| sent[1].width += 1),
        ("a box seen before", |sent| sent[1].flags = WATCH_FLAG_VISIBLE),
        ("a scroll of the root", |sent| sent[0].scroll_y -= 1),
        ("a content of the root", |sent| sent[0].content_height += 1),
        ("a new id", |sent| sent[1].id = OTHER_ROW),
    ];
    for (name, edit) in waking {
        assert!(solver.build_watch_entries(&change(edit), &mut entries), "{name}");
    }
    solve(&mut solver, 0);
    assert!(solver.build_watch_entries(&sent, &mut entries));
    assert_eq!(entries[1].flags, WATCH_FLAG_VISIBLE);
}

// Catches a lookup of the last entries that breaks past 32 watched elements, so a quiet frame wakes the guest or a new size
// does not.
#[test]
fn a_frame_with_more_than_32_watches_finds_the_last_entry_of_each_by_its_id() {
    let mut arena = TestArena::new();
    let mut solver = LayoutSolver::new();
    let root = UiElement {
        parent_index: u32::MAX,
        ..Default::default()
    };
    let cell = |k: u32| UiElement {
        id: item_id("cell", k),
        parent_index: 0,
        layout_flags: WATCH_SIZE_AND_VISIBILITY << WATCH_SHIFT,
        width: 100,
        height: 10,
        ..Default::default()
    };
    let elements: Vec<UiElement> = iter::once(root).chain((0..40).map(cell)).collect();
    arena.capture(&mut solver, &elements, 0).unwrap();
    solve_at(&mut solver, 800, 0);
    let mut entries = Vec::new();
    assert!(solver.build_watch_entries(&[], &mut entries));
    let mut sent = entries.clone();
    sent.reverse();
    assert!(!solver.build_watch_entries(&sent, &mut entries));
    sent[5].height += 1;
    assert!(solver.build_watch_entries(&sent, &mut entries));
}

// Catches a watched root that its solve leaves asleep after a resize that changes its box, a root of fixed size that a
// resize wakes, and a change of scale that leaves a root asleep, a root of fixed size included, whose device box changes.
#[test]
fn a_solve_wakes_a_watched_root_whose_box_a_resize_or_a_scale_changes() {
    let mut arena = TestArena::new();
    let watched_root = |layout_flags: u32, width: u16, height: u16| UiElement {
        id: ROW,
        parent_index: u32::MAX,
        layout_flags: CONTAINER_COL | layout_flags | WATCH_SIZE_AND_VISIBILITY << WATCH_SHIFT,
        width,
        height,
        padding: [10, 20, 30, 40],
        ..Default::default()
    };
    let child = UiElement {
        parent_index: 0,
        height: 40,
        ..Default::default()
    };
    let roots = [
        ("both axes follow", watched_root(0, 0, 0), true),
        ("a permille width", watched_root(LAYOUT_WIDTH_PERMILLE, 500, 300), true),
        ("a fixed width", watched_root(0, 400, 0), true),
        ("a fixed size", watched_root(0, 400, 300), false),
    ];
    let solved_rect = ClipRect::from_viewport(0, 0, 800, 600);
    let resized_rect = ClipRect::from_viewport(0, 0, 1000, 700);
    for (name, root, resize_wakes) in roots {
        let mut solver = LayoutSolver::new();
        arena.capture(&mut solver, &[root, child], 0).unwrap();
        solve_view(&mut solver, solved_rect, 0);
        let mut sent = Vec::new();
        solver.build_watch_entries(&[], &mut sent);
        let mut entries = Vec::new();
        solve_view(&mut solver, solved_rect, 0);
        assert!(!solver.build_watch_entries(&sent, &mut entries), "{name}");
        solve_view(&mut solver, resized_rect, 0);
        let wakes = solver.build_watch_entries(&sent, &mut entries);
        assert_eq!(wakes, resize_wakes, "{name} resized");
        solver.build_watch_entries(&[], &mut sent);
        solver.set_scale(1250);
        solve_view(&mut solver, resized_rect, 0);
        let wakes = solver.build_watch_entries(&sent, &mut entries);
        assert!(wakes, "{name} at a new scale");
    }
}

// Catches `i32` overflow in Passes 1..4 from guest-controlled `u16` fields, nested rows of expanding children whose
// preferred width doubles per level past `i64`, the losses of a row of 100,000 shrinking children past `i64` (a
// panic in debug builds), the column of a fluid masonry card at the widest width and gap, size bounds at the `u16`
// extremes with the least above the most on both axes, which a `clamp` turns into a panic, and the same bounds on
// the expanding children of a wrap row whose gap and padding are at the extremes.
#[test]
fn passes_1_to_4_survive_u16_extremes_without_overflow() {
    let mut arena = TestArena::new();
    let layout = arena.layout;
    let mut solver = LayoutSolver::new();
    let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
    let viewport = ClipRect::from_viewport(0, 0, 1000, 600);

    let chars = 863u32;
    let rodata = layout.rodata_offset as usize;
    arena.as_bytes_mut()[rodata..rodata + chars as usize].fill(b'a');
    let wide_text = [
        UiElement {
            parent_index: u32::MAX,
            layout_flags: CONTAINER_ROW,
            bg_color: 0x1111_1BFF,
            ..Default::default()
        },
        UiElement {
            parent_index: 0,
            text_offset: layout.rodata_offset,
            text_len: chars,
            font_size: FONT_PX_MASK,
            bg_color: 0x3132_44FF,
            ..Default::default()
        },
    ];
    arena.capture(&mut solver, &wide_text, 0).unwrap();
    solver.solve(
        viewport,
        &ScrollStates::default(),
        0,
        0,
        0,
        None,
        None,
        &mut DeterministicFonts::default(),
        &mut prims,
    );
    let advance_26_6 = i64::from(FONT_PX_MASK) * 38;
    let expected_w = ((chars as i64) * advance_26_6 + 63) >> 6;
    assert_eq!(prims[1].size[0] as i64, expected_w);

    let mut wide_row = vec![UiElement {
        parent_index: u32::MAX,
        layout_flags: CONTAINER_ROW,
        bg_color: 0x1111_1BFF,
        ..Default::default()
    }];
    wide_row.extend((0..32_769).map(|_| UiElement {
        parent_index: 0,
        width: u16::MAX,
        height: 10,
        bg_color: 0x3132_44FF,
        ..Default::default()
    }));
    arena.capture(&mut solver, &wide_row, 0).unwrap();
    let solved = solver.solve(
        viewport,
        &ScrollStates::default(),
        0,
        0,
        0,
        None,
        None,
        &mut DeterministicFonts::default(),
        &mut prims,
    );
    assert_eq!(
        solved.emitted_primitives, 2,
        "root and first child visible, the rest culled"
    );

    let mut nested_rows = vec![UiElement {
        parent_index: u32::MAX,
        layout_flags: CONTAINER_ROW,
        ..Default::default()
    }];
    for row in (0..120).step_by(2) {
        for layout_flags in [LAYOUT_EXPAND_W, CONTAINER_ROW | LAYOUT_EXPAND_W] {
            nested_rows.push(UiElement {
                parent_index: row,
                layout_flags,
                ..Default::default()
            });
        }
    }
    nested_rows.push(UiElement {
        parent_index: 120,
        width: u16::MAX,
        height: 10,
        ..Default::default()
    });
    arena.capture(&mut solver, &nested_rows, 0).unwrap();
    solver.solve(
        viewport,
        &ScrollStates::default(),
        0,
        0,
        0,
        None,
        None,
        &mut DeterministicFonts::default(),
        &mut prims,
    );
    assert_eq!(solver.node_rect(0).w, 1000);

    let mut shrinking_row = vec![UiElement {
        parent_index: u32::MAX,
        layout_flags: CONTAINER_ROW,
        gap: u16::MAX,
        ..Default::default()
    }];
    shrinking_row.extend((0..100_000).map(|_| UiElement {
        parent_index: 0,
        layout_flags: LAYOUT_TEXT_WRAP,
        text_offset: layout.rodata_offset,
        text_len: 8,
        font_size: FONT_PX_MASK,
        padding: [0, u16::MAX, 0, u16::MAX],
        ..Default::default()
    }));
    arena.capture(&mut solver, &shrinking_row, 0).unwrap();
    solver.solve(
        viewport,
        &ScrollStates::default(),
        0,
        0,
        0,
        None,
        None,
        &mut DeterministicFonts::default(),
        &mut prims,
    );
    let min_w = 2 * i32::from(u16::MAX);
    assert!((1..=100_000).all(|index| solver.node_rect(index).w == min_w));

    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().masonry().gap(u16::MAX), |ui| {
        ui.element(Style::new().w(u16::MAX).expand_w().h(10));
    });
    solver.solve(
        viewport,
        &ScrollStates::default(),
        0,
        0,
        0,
        None,
        None,
        &mut DeterministicFonts::default(),
        &mut prims,
    );
    assert_eq!(solver.node_rect(1).w, i32::from(u16::MAX));

    let least_above_most = Style::new().min_w(u16::MAX).max_w(1).min_h(u16::MAX).max_h(1);
    let widest = Style::new().max_w(u16::MAX).max_h(u16::MAX);
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().col().max_w(u16::MAX).max_h(u16::MAX), |ui| {
        ui.container(Style::new().row().w(u16::MAX).h(u16::MAX), |ui| {
            for _ in 0..3 {
                ui.element(least_above_most.expand_w().expand_h());
            }
            ui.element(widest.expand_w().expand_h());
        });
        ui.container(Style::new().col().w(u16::MAX).h(u16::MAX), |ui| {
            ui.element(least_above_most.expand_h());
            ui.element(widest.expand_w().expand_h());
        });
        ui.element(least_above_most.w_permille(1000));
        let line = Style::new().row().wrap().w(u16::MAX).gap(u16::MAX).pad(u16::MAX);
        ui.container(line, |ui| {
            ui.element(least_above_most.expand_w().expand_h());
            ui.element(widest.w(u16::MAX).expand_w().expand_h());
            ui.text(widest.wrap().expand_w().font_size(u16::MAX), "a b");
            ui.element(Style::new().expand_w().expand_h());
        });
    });
    solver.solve(
        viewport,
        &ScrollStates::default(),
        0,
        0,
        0,
        None,
        None,
        &mut DeterministicFonts::default(),
        &mut prims,
    );
    let least = [2, 3, 4, 7, 9, 11].map(|index| {
        let rect = solver.node_rect(index);
        [rect.w, rect.h]
    });
    assert_eq!(least, [[i32::from(u16::MAX); 2]; 6]);
}

// The running permille widths stay wide and only the stored width and position of a child are cut. Held in `i32`
// they stopped at `i32::MAX`, handed the children after it a width of 0 and wrapped their positions
#[test]
fn a_row_of_permille_children_past_i32_max_gives_every_child_its_share() {
    let mut solver = LayoutSolver::new();
    let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
    let view_w = 60_000;
    let count = (i32::MAX / view_w + 2) as usize;
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().row(), |ui| {
        for _ in 0..count {
            ui.element(Style::new().w_permille(1000).h(10));
        }
    });
    let viewport = ClipRect::from_viewport(0, 0, view_w, 600);
    solver.solve(
        viewport,
        &ScrollStates::default(),
        0,
        0,
        0,
        None,
        None,
        &mut DeterministicFonts::default(),
        &mut prims,
    );
    assert!((1..=count).all(|index| solver.node_rect(index).w == view_w));
    let xs: Vec<i32> = (1..=count).map(|index| solver.node_rect(index).x).collect();
    assert!(xs.is_sorted() && xs[count - 1] > view_w);
}

// The column heights of a masonry stay wide and a stored height or position is cut at the bound. Summed in `i32`
// they overflowed on a tall page and panicked or wrapped the cards below to negative positions
#[test]
fn a_masonry_whose_columns_pass_i32_max_places_its_first_cards_and_stops_the_rest_at_the_edge() {
    let cards = 65_538;
    let mut solver = LayoutSolver::new();
    let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().masonry().scroll_y().gap(1), |ui| {
        for _ in 0..cards {
            ui.element(Style::new().w(100).h(u16::MAX));
        }
    });
    let viewport = ClipRect::from_viewport(0, 0, 202, 600);
    solver.solve(
        viewport,
        &ScrollStates::default(),
        0,
        0,
        0,
        None,
        None,
        &mut DeterministicFonts::default(),
        &mut prims,
    );
    let stride = 101;
    let step = i32::from(u16::MAX) + 1;
    let first_cards = [1, 2, 3, 4].map(|index| {
        let rect = solver.node_rect(index);
        [rect.x, rect.y]
    });
    assert_eq!(first_cards, [[0, 0], [stride, 0], [0, step], [stride, step]]);
    let ys: Vec<i32> = (1..=cards).map(|index| solver.node_rect(index).y).collect();
    let content_h = solver.calculate_root_content_h();
    assert!(ys.is_sorted() && content_h >= ys[cards - 1] && ys[cards - 1] > step);
}

// Catches pixel loss in `LAYOUT_EXPAND_W` / `LAYOUT_EXPAND_H` when integer division has a
// non-zero remainder (`100 / 3`) or an expanding child whose content takes more than an equal
// share, and verifies cross-axis expand (`LAYOUT_EXPAND_W` in `CONTAINER_COL`).
#[test]
fn pass2_and_pass4_conserve_exact_pixels_across_main_and_cross_axes() {
    let mut arena = TestArena::new();
    let mut solver = LayoutSolver::new();
    let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];

    let elements = [
        UiElement {
            parent_index: u32::MAX,
            layout_flags: CONTAINER_ROW,
            padding: [10, 13, 10, 13],
            gap: 7,
            bg_color: 0x11111BFF,
            ..Default::default()
        },
        UiElement {
            parent_index: 0,
            width: 100,
            layout_flags: LAYOUT_EXPAND_H,
            bg_color: 0x313244FF,
            ..Default::default()
        },
        UiElement {
            parent_index: 0,
            layout_flags: CONTAINER_COL | LAYOUT_EXPAND_W | LAYOUT_EXPAND_H,
            bg_color: 0x45475AFF,
            ..Default::default()
        },
        UiElement {
            parent_index: 2,
            width: 80,
            height: 30,
            bg_color: 0x585B70FF,
            ..Default::default()
        },
        UiElement {
            parent_index: 0,
            layout_flags: LAYOUT_EXPAND_W | LAYOUT_EXPAND_H,
            bg_color: 0x313244FF,
            ..Default::default()
        },
        UiElement {
            parent_index: 0,
            layout_flags: LAYOUT_EXPAND_W | LAYOUT_EXPAND_H,
            bg_color: 0x313244FF,
            ..Default::default()
        },
    ];

    arena.capture(&mut solver, &elements, 0).unwrap();
    solver.solve(
        ClipRect::from_viewport(0, 0, 1000, 600),
        &ScrollStates::default(),
        0,
        0,
        0,
        None,
        None,
        &mut DeterministicFonts::default(),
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
    for index in [1, 2, 4, 5] {
        assert_eq!(prims[index].size[1] as i32, 580);
    }
}

// Catches Pass 3 vs Pass 4 line-break divergence and a short child off the middle of its line, and
// verifies 0-guest-cycle resize reflow (`1000x600` -> `500x600` -> `300x600`) on one snapshot.
#[test]
fn zero_guest_cycle_resize_reflows_wrapped_rows_and_text() {
    let mut arena = TestArena::new();
    let mut solver = LayoutSolver::new();
    let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];

    let elements = [
        UiElement {
            parent_index: u32::MAX,
            layout_flags: CONTAINER_COL,
            bg_color: 0x11111BFF,
            ..Default::default()
        },
        UiElement {
            parent_index: 0,
            layout_flags: CONTAINER_WRAP_GREEDY | LAYOUT_TEXT_WRAP | LAYOUT_EXPAND_W | CENTER_CROSS,
            bg_color: 0x1E1E2EFF,
            ..Default::default()
        },
        UiElement {
            parent_index: 1,
            width: 300,
            height: 20,
            bg_color: 0x313244FF,
            ..Default::default()
        },
        UiElement {
            parent_index: 1,
            width: 200,
            height: 100,
            bg_color: 0x45475AFF,
            ..Default::default()
        },
        UiElement {
            parent_index: 1,
            width: 300,
            height: 100,
            bg_color: 0x585B70FF,
            ..Default::default()
        },
        UiElement {
            parent_index: 0,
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
        &ScrollStates::default(),
        0,
        0,
        0,
        None,
        None,
        &mut DeterministicFonts::default(),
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
        &ScrollStates::default(),
        0,
        0,
        0,
        None,
        None,
        &mut DeterministicFonts::default(),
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
        &ScrollStates::default(),
        0,
        0,
        0,
        None,
        None,
        &mut DeterministicFonts::default(),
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
    for_each_text_line(
        "a b cdefg",
        &mut DeterministicAtlas::at(10),
        Some(32),
        true,
        |_, s, w, off| {
            lines.push((s, w, off));
            ControlFlow::Continue(())
        },
    );
    assert_eq!(lines, vec![("a b", 18, 0), ("cdefg", 30, 4)]);

    lines.clear();
    for_each_text_line(
        "a b cdefg",
        &mut DeterministicAtlas::at(10),
        Some(28),
        true,
        |_, s, w, off| {
            lines.push((s, w, off));
            ControlFlow::Continue(())
        },
    );
    assert_eq!(lines, vec![("a b", 18, 0), ("cdef", 24, 4), ("g", 6, 8)]);
}

// Catches a solve at a scroll past the end of the content, which drew the cards above the viewport and hit tested the
// pointer where nothing was drawn.
#[test]
fn a_scroll_past_the_end_solves_at_the_end() {
    let mut arena = TestArena::new();
    let mut solver = LayoutSolver::new();
    arena.capture(&mut solver, &build_card_list(100), 0).unwrap();
    let viewport = ClipRect::from_viewport(0, 0, 1000, 800);
    let mut at_end = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
    let mut past_end = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
    solver.solve(
        viewport,
        &ScrollStates::default(),
        -1,
        -1,
        0,
        None,
        None,
        &mut DeterministicFonts::default(),
        &mut at_end,
    );
    let content_h = solver.calculate_root_content_h();
    assert_eq!(content_h, 8_000);
    let end = solver.solve(
        viewport,
        &scroll_root(&solver, content_h - 800),
        500,
        790,
        0,
        None,
        None,
        &mut DeterministicFonts::default(),
        &mut at_end,
    );
    let past = solver.solve(
        viewport,
        &scroll_root(&solver, content_h + 5_000),
        500,
        790,
        0,
        None,
        None,
        &mut DeterministicFonts::default(),
        &mut past_end,
    );
    assert_eq!(end.hot_id, 100);
    assert_eq!(past.hot_id, end.hot_id);
    assert_eq!(past.emitted_primitives, end.emitted_primitives);
    assert_eq!(past_end[..past.emitted_primitives], at_end[..end.emitted_primitives]);
}

// Catches `u16` coordinate overflow (`800,000 px > 65,535`), negative `scroll_y` underflow,
// viewport culling leaks, and click-through hit-testing on clipped elements across 10,000 cards.
#[test]
fn ten_thousand_cards_scroll_culling_and_clipped_hit_testing() {
    let mut arena = TestArena::new();
    let mut solver = LayoutSolver::new();
    let elements = build_card_list(10_000);

    arena.capture(&mut solver, &elements, 0).unwrap();

    let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
    // Scroll down to `scroll_y = 400_000 px` (card #5001 at `y = 0`, well beyond `u16::MAX = 65,535`).
    let res = solver.solve(
        ClipRect::from_viewport(0, 0, 1000, 800),
        &scroll_root(&solver, 400_000),
        500,
        10,
        0,
        None,
        None,
        &mut DeterministicFonts::default(),
        &mut prims,
    );

    // Root + 12 visible/shadow-touching cards + the thumb of the root = 14 primitives (9,988 off-screen cards culled!).
    assert_eq!(res.emitted_primitives, 14);
    // Mouse at `(500, 10)` hits card #5001 (`y = 0..80`), NOT card #5000 (`y = -80..0`).
    assert_eq!(res.hot_id, 5001);

    // A five-slot slice catches a write cursor that advances without writing or writes without advancing.
    let mut capped = [GpuPrimitive::default(); 5];
    let capped_res = solver.solve(
        ClipRect::from_viewport(0, 0, 1000, 800),
        &scroll_root(&solver, 400_000),
        500,
        10,
        0,
        None,
        None,
        &mut DeterministicFonts::default(),
        &mut capped,
    );
    assert_eq!(
        capped_res,
        LayoutSolveResult {
            hot_id: 5001,
            hot_index: Some(5001),
            is_hot_pressable: false,
            emitted_primitives: 5,
            dropped_primitives: 9,
            is_past_pixel_budget: false,
        }
    );
    assert_eq!(solver.calculate_root_content_h(), 800_000);
    assert_eq!(capped[..], prims[..5]);
}

// Catches pictures left out of the pixel budget, here 200 pictures with a shadow of the size of the View on one spot. A
// picture writes its shadow and its box, so the one that crosses the budget draws two primitives past it
#[test]
fn stacked_pictures_stop_at_the_pixel_budget() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().expand_w().expand_h(), |ui| {
        for _ in 0..200 {
            ui.pixels(
                Style::new().overlay().expand_w().expand_h().shadow(8),
                &[],
                640,
                480,
                "",
            );
        }
    });
    let mut primitives = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
    let solved = solver.solve(
        ClipRect::from_viewport(0, 0, 640, 480),
        &ScrollStates::default(),
        -1,
        -1,
        0,
        None,
        None,
        &mut DeterministicFonts::default(),
        &mut primitives,
    );
    let charges = primitives[..solved.emitted_primitives]
        .iter()
        .map(GpuPrimitive::calculate_drawn_area);
    let largest = charges.clone().max().unwrap();
    let charged: u64 = charges.sum();
    let budget = MAX_DRAWN_VIEW_AREAS * 640 * 480;
    assert!(
        charged >= budget && charged <= budget + 2 * largest,
        "{charged} of {budget}"
    );
    assert!(solved.is_past_pixel_budget && solved.emitted_primitives < 400);
}

// Catches boxes without a blur left out of the pixel budget, here 200 boxes of the size of the View on one spot
#[test]
fn stacked_boxes_without_a_blur_stop_at_the_pixel_budget() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().expand_w().expand_h(), |ui| {
        for _ in 0..200 {
            ui.container(Style::new().overlay().expand_w().expand_h().bg(0x1020_30FF), |_| {});
        }
    });
    let mut primitives = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
    let solved = solver.solve(
        ClipRect::from_viewport(0, 0, 640, 480),
        &ScrollStates::default(),
        -1,
        -1,
        0,
        None,
        None,
        &mut DeterministicFonts::default(),
        &mut primitives,
    );
    let charged: u64 = primitives[..solved.emitted_primitives]
        .iter()
        .map(GpuPrimitive::calculate_drawn_area)
        .sum();
    assert_eq!(charged, MAX_DRAWN_VIEW_AREAS * 640 * 480);
    assert!(solved.is_past_pixel_budget);
}

// Catches lines under and through a text left out of the pixel budget. Each of 10,000 texts on one spot draws a letter
// after 63 spaces at 16 px, so its two lines cover more pixels than the square of its font size that every primitive of a
// text charges
#[test]
fn stacked_lines_under_and_through_text_stop_at_the_pixel_budget() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    let text = Style::new().overlay().font_size(16).text_color(HOST_TEXT_COLOR);
    let spaced = format!("{}a", " ".repeat(63));
    ui.container(Style::new().expand_w().expand_h(), |ui| {
        for _ in 0..10_000 {
            ui.text(text.underline().strikethrough(), &spaced);
        }
    });
    let mut primitives = vec![GpuPrimitive::default(); 30_000];
    let solved = solver.solve(
        ClipRect::from_viewport(0, 0, 640, 480),
        &ScrollStates::default(),
        -1,
        -1,
        0,
        None,
        None,
        &mut DeterministicFonts::default(),
        &mut primitives,
    );
    let charges = primitives[..solved.emitted_primitives]
        .iter()
        .map(GpuPrimitive::calculate_drawn_area);
    let largest = charges.clone().max().unwrap();
    let charged: u64 = charges.sum();
    let budget = MAX_DRAWN_VIEW_AREAS * 640 * 480;
    assert!(charged <= budget + largest, "{charged} of {budget}");
    assert!(solved.is_past_pixel_budget);
}

// Catches glyphs with more ink than the square of their font size that charge that square
#[test]
fn stacked_wide_glyphs_stop_at_the_pixel_budget() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    let text = Style::new().overlay().expand_w().expand_h().font_size(1);
    ui.container(Style::new().expand_w().expand_h(), |ui| {
        for _ in 0..1_000 {
            ui.text(text.text_color(HOST_TEXT_COLOR), "W");
        }
    });
    let mut fonts = Fonts {
        metrics: DeterministicAtlas::default(),
        glyphs: WideGlyphs::default(),
    };
    let [charged, budget, _] = solve_wide_glyphs(&mut solver, &mut fonts);
    let ink_area = fonts.glyphs.largest_ink_area;
    assert!(
        charged >= budget && charged <= budget + ink_area,
        "{charged} of {budget}"
    );
}

// Catches a glyph of more ink baked inside a text that keeps the glyphs past the budget, and glyphs past it looked up
#[test]
fn a_wide_glyph_baked_inside_a_text_takes_back_its_glyphs_past_the_pixel_budget() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    let text = Style::new()
        .expand_w()
        .expand_h()
        .font_size(1)
        .text_color(HOST_TEXT_COLOR);
    let lines = vec!["W".repeat(80); 17].join("\n");
    ui.container(Style::new().expand_w().expand_h(), |ui| {
        ui.text(text, &lines);
    });
    let mut fonts = Fonts {
        metrics: DeterministicAtlas::default(),
        glyphs: WideGlyphs::default(),
    };
    let [charged, budget, emitted] = solve_wide_glyphs(&mut solver, &mut fonts);
    let ink_area = fonts.glyphs.largest_ink_area;
    assert_eq!(fonts.glyphs.lookups, 17 * 80);
    assert_eq!([charged, emitted], [budget, budget / ink_area]);
    fonts.glyphs.lookups = 0;
    let [charged, _, emitted] = solve_wide_glyphs(&mut solver, &mut fonts);
    assert_eq!([charged, emitted], [budget, budget / ink_area]);
    assert_eq!(fonts.glyphs.lookups as u64, emitted);
}

// Catches an index hit test that skips id 0 elements or finds an element of a solve that was forgotten, swapped out
// or cleared, and a node rect or clip that misses the scroll offset.
#[test]
fn the_index_hit_test_finds_the_scrolled_card_and_an_element_without_an_id() {
    let mut arena = TestArena::new();
    let mut solver = LayoutSolver::new();
    let viewport = ClipRect::from_viewport(0, 0, 1000, 800);
    arena.capture(&mut solver, &build_card_list(10_000), 0).unwrap();
    solver.solve(
        viewport,
        &scroll_root(&solver, 400_000),
        500,
        10,
        0,
        None,
        None,
        &mut DeterministicFonts::default(),
        &mut [],
    );
    assert_eq!(solver.find_topmost_index_at(500, 10), Some(5001));
    let card = solver.node_rect(5001);
    assert_eq!([card.y, card.h], [0, 80]);
    assert_eq!(solver.node_clip(5001), ClipRect::from_viewport(0, 0, 1000, 80));
    solver.clear_solve();
    assert_eq!(solver.find_topmost_index_at(500, 10), None);
    solver.solve(
        viewport,
        &scroll_root(&solver, 400_000),
        500,
        10,
        0,
        None,
        None,
        &mut DeterministicFonts::default(),
        &mut [],
    );
    solver.swap_frame(&mut CapturedFrame::default());
    assert_eq!(solver.find_topmost_index_at(500, 10), None);

    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().col().pad(10), |ui| {
        ui.element(Style::new().w(100).h(50));
    });
    assert_eq!(solver.find_topmost_index_at(50, 30), None);
    solver.solve(
        viewport,
        &ScrollStates::default(),
        50,
        30,
        0,
        None,
        None,
        &mut DeterministicFonts::default(),
        &mut [],
    );
    assert_eq!(solver.find_hot_id(50, 30), 0);
    assert_eq!(solver.find_topmost_index_at(50, 30), Some(1));
}

// Catches a short tree that reports the viewport as its content height after Pass 4A stretches the root, while the
// 10,000-card test pins the tall case at 800,000.
#[test]
fn a_short_tree_reports_its_own_height_while_its_root_stretches_to_the_viewport() {
    let mut solver = LayoutSolver::new();
    let viewport = ClipRect::from_viewport(0, 0, 1000, 800);
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().col().scroll_y().pad(10).gap(4), |ui| {
        ui.element(Style::new().w(100).h(50));
        ui.element(Style::new().w(100).h(50));
    });
    solver.solve(
        viewport,
        &ScrollStates::default(),
        -1,
        -1,
        0,
        None,
        None,
        &mut DeterministicFonts::default(),
        &mut [],
    );
    assert_eq!(solver.calculate_root_content_h(), 124);
    assert_eq!(solver.node_rect(0).h, 800);
}

// Catches an expanding child that takes its share of the parent height before the parent took its share, a share that
// loses the odd pixel, a root with a fixed height stretched to the viewport, a column that centers children that
// took all its free height, and a list of expanding nodes kept from the frame before.
#[test]
fn expanding_children_share_the_final_height_of_their_parent_down_the_tree() {
    let mut solver = LayoutSolver::new();
    let viewport = ClipRect::from_viewport(0, 0, 400, 500);
    let node = |height| Style::new().w(10).h(height);
    for _ in 0..2 {
        let mut ui = solver.begin_host_frame(0);
        ui.container(Style::new().col().h(300), |ui| {
            ui.element(node(40));
            let column = Style::new().col().center_main().expand_h().w(100);
            ui.container(column, |ui| {
                ui.element(node(10).expand_h());
                ui.element(node(10).expand_h());
                ui.element(node(3));
            });
            ui.element(node(10).expand_h());
            ui.container(Style::new().col().center_main().h(60), |ui| {
                ui.element(node(20));
            });
        });
        solver.solve(
            viewport,
            &ScrollStates::default(),
            -1,
            -1,
            0,
            None,
            None,
            &mut DeterministicFonts::default(),
            &mut [],
        );
        let spans: Vec<[i32; 2]> = (1..9)
            .map(|index| {
                let rect = solver.node_rect(index);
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
    let message = "word ".repeat(40);
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().row().w(400).pad(8).gap(8), |ui| {
        ui.element(Style::new().w(16).h(16));
        ui.text(Style::new().wrap().expand_w().font_size(14), &message);
        ui.container(Style::new().row().wrap().expand_w().gap(8), |ui| {
            for _ in 0..4 {
                ui.element(Style::new().w(60).h(10));
            }
        });
        ui.element(Style::new().w(80).h(24));
    });
    let viewport = ClipRect::from_viewport(0, 0, 1000, 800);
    solver.solve(
        viewport,
        &ScrollStates::default(),
        -1,
        -1,
        0,
        None,
        None,
        &mut DeterministicFonts::default(),
        &mut [],
    );
    let row = solver.node_rect(0);
    let [icon, text, cards, button] = [1, 2, 3, 8].map(|index| solver.node_rect(index));
    assert_eq!(icon.w + text.w + cards.w + button.w + 3 * 8 + 2 * 8, row.w);
    assert!(text.h > DeterministicAtlas::at(14).line_height());
    assert!(cards.h > 10);
    assert!(button.x + button.w <= row.x + row.w - 8);
}

#[test]
fn a_child_wider_than_its_parent_stops_at_the_parent_unless_it_sets_a_width_or_holds_pixels() {
    let mut solver = LayoutSolver::new();
    let paragraph = "word ".repeat(200);
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().col(), |ui| {
        ui.container(Style::new().col().expand_w(), |ui| {
            ui.element(Style::new().w(800).h(20));
            ui.text(Style::new().wrap().expand_w().font_size(14), &paragraph);
            ui.text(Style::new().wrap().font_size(14), &paragraph);
        });
        ui.container(Style::new().col().w(200), |ui| {
            ui.element(Style::new().w(300).expand_w().h(10));
        });
        ui.container(Style::new().col().w(100), |ui| {
            ui.container(Style::new().col(), |ui| {
                ui.pixels(Style::new(), &[], 160, 10, "");
            });
        });
    });
    let viewport = ClipRect::from_viewport(0, 0, 500, 800);
    solver.solve(
        viewport,
        &ScrollStates::default(),
        -1,
        -1,
        0,
        None,
        None,
        &mut DeterministicFonts::default(),
        &mut [],
    );
    let [section, filling, hugging, sized, frame, pixels] = [1, 3, 4, 6, 8, 9].map(|index| solver.node_rect(index));
    assert_eq!([section.w, filling.w, hugging.w], [500, 500, 500]);
    assert!(
        filling.h > DeterministicAtlas::at(14).line_height() && hugging.h > DeterministicAtlas::at(14).line_height()
    );
    assert_eq!([sized.w, frame.w, pixels.w], [300, 100, 160]);
}

#[test]
fn a_row_without_a_width_gives_each_expanding_child_room_for_the_widest_one() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().col(), |ui| {
        ui.container(Style::new().row().pad(4).gap(8), |ui| {
            for width in [120, 40] {
                ui.container(Style::new().col().expand_w(), |ui| {
                    ui.element(Style::new().w(width).h(10));
                });
            }
        });
    });
    let viewport = ClipRect::from_viewport(0, 0, 1000, 800);
    solver.solve(
        viewport,
        &ScrollStates::default(),
        -1,
        -1,
        0,
        None,
        None,
        &mut DeterministicFonts::default(),
        &mut [],
    );
    let [row, wide, wide_content, narrow, narrow_content] = [1, 2, 3, 4, 5].map(|index| solver.node_rect(index));
    assert_eq!(wide.w + narrow.w + 8 + 2 * 4, row.w);
    assert!(wide.w >= wide_content.w && narrow.w >= narrow_content.w);
}

// Catches a row that leaves the widths of its permille children in the free width of its expanding children, a share
// computed per child that loses the odd pixel, a permille child that drops the width its row wrote, and a permille
// above 1000 that is not cut to the whole row.
#[test]
fn a_row_hands_its_permille_children_their_shares_before_its_expanding_children_take_the_rest() {
    let mut solver = LayoutSolver::new();
    let row = Style::new().row().w(1003 + 2 * 4).pad(4);
    let share = |permille| Style::new().w_permille(permille).h(10);
    let expanding = Style::new().expand_w().h(10);
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().col(), |ui| {
        ui.container(row.gap(7), |ui| {
            ui.element(share(300));
            ui.element(expanding);
        });
        ui.container(row.gap(7), |ui| {
            ui.element(share(333));
            ui.element(share(333));
            ui.element(expanding);
        });
        ui.container(row, |ui| {
            for permille in [333, 333, 334] {
                ui.element(share(permille));
            }
        });
        ui.container(row, |ui| {
            ui.element(share(1500));
        });
    });
    let viewport = ClipRect::from_viewport(0, 0, 1200, 800);
    solver.solve(
        viewport,
        &ScrollStates::default(),
        -1,
        -1,
        0,
        None,
        None,
        &mut DeterministicFonts::default(),
        &mut [],
    );
    let widths = [2, 3, 5, 6, 7, 9, 10, 11, 13].map(|index| solver.node_rect(index).w);
    assert_eq!(widths, [300, 696, 333, 334, 322, 333, 334, 336, 1003]);
}

// Catches a permille child of a column, a wrap row or an overlay that takes the width of the row walk or counts in
// the free width of its row, an overlay above 1000 that is not cut to its parent, a root that ignores the flag, and
// a parent with no width that counts a permille child in its own width.
#[test]
fn a_permille_child_takes_its_share_of_the_inner_width_of_any_other_parent_and_the_root_of_the_viewport() {
    let mut solver = LayoutSolver::new();
    let share = |permille| Style::new().w_permille(permille).h(10);
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().col().w_permille(750), |ui| {
        ui.container(Style::new().col().w(403), |ui| {
            ui.element(share(250));
        });
        ui.container(Style::new().row().wrap().w(403), |ui| {
            ui.element(share(500));
        });
        ui.container(Style::new().row().w(403), |ui| {
            ui.element(Style::new().expand_w().h(10));
            ui.element(share(1500).overlay());
        });
        ui.container(Style::new().col(), |ui| {
            ui.element(Style::new().w(400).h(10));
            ui.element(share(500));
        });
    });
    let viewport = ClipRect::from_viewport(0, 0, 1000, 800);
    solver.solve(
        viewport,
        &ScrollStates::default(),
        -1,
        -1,
        0,
        None,
        None,
        &mut DeterministicFonts::default(),
        &mut [],
    );
    let widths = [0, 2, 4, 6, 7, 10].map(|index| solver.node_rect(index).w);
    assert_eq!(widths, [750, 100, 201, 403, 403, 200]);
}

// Catches a row walk that skips a permille child of 0, which then keeps the width it got in an earlier solve
// because the scratch is never zeroed, and a permille child that keeps the width of an earlier size of its row.
#[test]
fn a_permille_child_of_a_row_follows_its_row_and_keeps_no_width_of_an_earlier_solve() {
    let mut solver = LayoutSolver::new();
    let build_row = |solver: &mut LayoutSolver, permille| {
        let mut ui = solver.begin_host_frame(0);
        ui.container(Style::new().row(), |ui| {
            ui.element(Style::new().w_permille(permille).h(10));
            ui.element(Style::new().expand_w().h(10));
        });
    };
    let solve_share = |solver: &mut LayoutSolver, view_w| {
        let viewport = ClipRect::from_viewport(0, 0, view_w, 800);
        solver.solve(
            viewport,
            &ScrollStates::default(),
            -1,
            -1,
            0,
            None,
            None,
            &mut DeterministicFonts::default(),
            &mut [],
        );
        solver.node_rect(1).w
    };
    build_row(&mut solver, 500);
    assert_eq!(solve_share(&mut solver, 1000), 500);
    assert_eq!(solve_share(&mut solver, 600), 300);
    build_row(&mut solver, 0);
    assert_eq!(solve_share(&mut solver, 600), 0);
}

// Catches an element with both the permille and the expand flag that counts as an expanding child of its row, so
// the real expanding child loses its width or a centered row stops centering.
#[test]
fn an_element_with_the_permille_and_the_expand_flag_is_a_permille_child_of_its_row() {
    let mut solver = LayoutSolver::new();
    let fit = Style::new().w(100).h(10);
    let both = Style::new().w_permille(250).expand_w().h(10);
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().col(), |ui| {
        ui.container(Style::new().row().w(400).gap(10), |ui| {
            ui.element(fit);
            ui.element(both);
            ui.element(Style::new().expand_w().h(10));
        });
        ui.container(Style::new().row().center_main().w(400).gap(10), |ui| {
            ui.element(fit);
            ui.element(both);
        });
    });
    let viewport = ClipRect::from_viewport(0, 0, 1000, 800);
    solver.solve(
        viewport,
        &ScrollStates::default(),
        -1,
        -1,
        0,
        None,
        None,
        &mut DeterministicFonts::default(),
        &mut [],
    );
    let spans = [2, 3, 4, 6, 7].map(|index| {
        let rect = solver.node_rect(index);
        [rect.x, rect.w]
    });
    assert_eq!(spans, [[0, 100], [110, 100], [220, 180], [95, 100], [205, 100]]);
}

// Catches a row too narrow for a paragraph and a button that pushes the button past its edge, a button that gives
// up width to the paragraph, and a paragraph that keeps its shrunk width once its row fits again.
#[test]
fn a_paragraph_beside_a_button_in_a_narrow_row_wraps_and_leaves_the_button_whole() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().col(), |ui| {
        ui.container(Style::new().row().gap(8), |ui| {
            ui.text(Style::new().wrap().font_size(10), &"word ".repeat(10));
            ui.button(HOST_BUTTON, "Go", Variant::Secondary);
        });
    });
    let mut solve_row = |view_w| {
        let viewport = ClipRect::from_viewport(0, 0, view_w, 800);
        solver.solve(
            viewport,
            &ScrollStates::default(),
            -1,
            -1,
            0,
            None,
            None,
            &mut DeterministicFonts::default(),
            &mut [],
        );
        [1, 2, 3].map(|index| solver.node_rect(index))
    };
    let wide = solve_row(1000);
    let [row, text, button] = solve_row(200);
    assert_eq!(button.w, wide[2].w);
    assert_eq!(button.x + button.w, row.x + row.w);
    assert!(text.h > wide[1].h);
    assert_eq!(solve_row(1000), wide);
}

// Catches a running sum replaced by a product per child that loses the odd pixel, a column that sums the minimums
// of its children or counts its gaps, a row that shrinks below its summed minimum, a text with no wrap or a picture
// that shrinks, a deficit past the room that pushes a child below its minimum, a centered row in deficit that shifts
// its children or counts an overlay in its room, an expanding child that takes a negative share or counts in the
// room, and a permille child that loses its share.
#[test]
fn a_row_in_deficit_shrinks_each_fit_child_in_proportion_to_its_room_above_its_minimum() {
    let mut solver = LayoutSolver::new();
    let wrap = Style::new().wrap().font_size(10);
    let long = "word ".repeat(10);
    let short = "word ".repeat(4);
    let node = |width| Style::new().w(width).h(10);
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().col(), |ui| {
        ui.container(Style::new().row().w(306).pad(3).gap(7), |ui| {
            ui.container(Style::new().col().pad(5).gap(6), |ui| {
                ui.text(wrap, &long);
                ui.element(node(40));
                ui.element(node(20));
            });
            ui.container(Style::new().row().pad(5).gap(4), |ui| {
                ui.text(wrap, &short);
                ui.element(node(20));
            });
        });
        ui.container(Style::new().row().center_main().w(200).gap(8), |ui| {
            ui.text(Style::new().font_size(10), "label");
            ui.text(wrap, &long);
            ui.element(Style::new().overlay().w(40).h(10));
        });
        ui.container(Style::new().row().w(50).gap(8), |ui| {
            ui.text(wrap.pad(2), &long);
            ui.element(node(60));
        });
        ui.container(Style::new().row().w(330).gap(8), |ui| {
            ui.container(Style::new().col().expand_w(), |ui| {
                ui.text(wrap, &long);
                ui.element(node(30));
            });
            ui.text(wrap, &long);
            ui.text(wrap, &short);
        });
        ui.container(Style::new().row().w(200).gap(8), |ui| {
            ui.element(Style::new().w_permille(500).h(10));
            ui.text(wrap, &long);
            ui.pixels(Style::new(), &[], 30, 10, "");
        });
    });
    let viewport = ClipRect::from_viewport(0, 0, 1000, 800);
    solver.solve(
        viewport,
        &ScrollStates::default(),
        -1,
        -1,
        0,
        None,
        None,
        &mut DeterministicFonts::default(),
        &mut [],
    );
    let widths = [2, 6, 7, 10, 11, 14, 15, 17, 20, 21, 23, 24, 25].map(|index| solver.node_rect(index).w);
    assert_eq!(widths, [193, 100, 66, 30, 162, 4, 60, 0, 225, 89, 100, 54, 30]);
    assert_eq!(solver.node_rect(10).x, 0);
}

// Catches a row walk that skips a row in deficit where no child has room, which leaves its children the
// widths of an earlier frame because the scratch is never zeroed, and a Pass 1 that keeps the minimum
// widths measured for the frame before.
#[test]
fn a_row_in_deficit_keeps_no_width_and_no_minimum_of_an_earlier_frame() {
    let mut solver = LayoutSolver::new();
    let viewport = ClipRect::from_viewport(0, 0, 1000, 800);
    let wrapping = ([Style::new().wrap(); 2], [46, 46]);
    let fixed = ([Style::new().w(70), Style::new().w(50)], [70, 50]);
    for (children, widths) in [wrapping, fixed, wrapping] {
        let mut ui = solver.begin_host_frame(0);
        ui.container(Style::new().col(), |ui| {
            ui.container(Style::new().row().w(100).gap(8), |ui| {
                for child in children {
                    ui.text(child.font_size(10), "word word word");
                }
            });
        });
        solver.solve(
            viewport,
            &ScrollStates::default(),
            -1,
            -1,
            0,
            None,
            None,
            &mut DeterministicFonts::default(),
            &mut [],
        );
        assert_eq!([2, 3].map(|index| solver.node_rect(index).w), widths);
    }
}

// Catches parts joined out of order, a number in the middle that loses its digits, and an empty part that moves
// the offset of the next text.
#[test]
fn a_host_text_of_three_parts_with_a_number_in_the_middle_and_an_empty_part_lands_as_one_text() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    let text_style = Style::new().font_size(16).text_color(HOST_TEXT_COLOR);
    ui.container(Style::new().col(), |ui| {
        ui.text(text_style, ("cards: ", 10_000, ""));
        ui.text(text_style, "after");
    });
    let texts: Vec<&str> = (0..3).map(|index| solver.element_text(index)).collect();
    assert_eq!(texts, ["", "cards: 10000", "after"]);
}

// Catches a wrong offset into text_scratch, a wrong current_parent after a container closes, and a button that
// turns into a container plus a text.
#[test]
fn a_host_frame_built_with_nak_ui_lands_in_the_solver_with_its_parents_texts_and_one_element_per_button() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    let text_style = Style::new().font_size(16).text_color(HOST_TEXT_COLOR);
    ui.container(Style::new().col().pad(8).gap(4).bg(HOST_ROOT_BG), |ui| {
        ui.container(Style::new().col().gap(4), |ui| {
            ui.text(text_style, "first");
            ui.text(text_style, "second");
        });
        ui.text(text_style, format_args!("count {}", 42));
        ui.button(HOST_BUTTON, "Go", Variant::Secondary);
    });
    assert_eq!(ui.element_count(), 6);

    let parents: Vec<u32> = solver.elements().iter().map(|element| element.parent_index).collect();
    assert_eq!(parents, [u32::MAX, 0, 1, 1, 0, 0]);
    let texts: Vec<&str> = (0..6).map(|index| solver.element_text(index)).collect();
    assert_eq!(texts, ["", "", "first", "second", "count 42", "Go"]);
    assert_eq!(solver.elements()[5].id, HOST_BUTTON);
    let glyphs: usize = texts
        .iter()
        .map(|text| text.chars().filter(|ch| !ch.is_whitespace()).count())
        .sum();

    let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
    let solved = solver.solve(
        ClipRect::from_viewport(0, 0, 400, 300),
        &ScrollStates::default(),
        0,
        0,
        0,
        None,
        None,
        &mut DeterministicFonts::default(),
        &mut prims,
    );
    assert_eq!(solved.emitted_primitives, 2 + glyphs);
}

// Catches an overlay that still takes space in its parent's flow, moves an in-flow sibling, or lands
// away from its anchored corner.
#[test]
fn overlays_leave_the_flow_untouched_and_land_at_the_inner_origin_the_center_and_the_bottom_right_corner() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    let root = Style::new()
        .row()
        .center_main()
        .w(400)
        .h(300)
        .pad(10)
        .gap(8)
        .bg(HOST_ROOT_BG);
    ui.container(root, |ui| {
        ui.element(Style::new().overlay().expand_w().h(20).bg(HOST_ROOT_BG));
        ui.element(Style::new().w(100).h(50).bg(HOST_ROOT_BG));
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
            ui.element(Style::new().w(40).h(20).bg(HOST_ROOT_BG));
            ui.element(Style::new().overlay().expand_h().w(20).bg(HOST_ROOT_BG));
        });
        ui.element(
            Style::new()
                .overlay()
                .anchor_right()
                .anchor_bottom()
                .w(40)
                .h(30)
                .bg(HOST_ROOT_BG),
        );
    });

    let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
    let solved = solver.solve(
        ClipRect::from_viewport(0, 0, 400, 300),
        &ScrollStates::default(),
        0,
        0,
        0,
        None,
        None,
        &mut DeterministicFonts::default(),
        &mut prims,
    );
    assert_eq!(solved.emitted_primitives, 7);
    let boxes: Vec<[[f32; 2]; 2]> = prims[..7].iter().map(|prim| [prim.pos, prim.size]).collect();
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

// Catches a masonry card placed under a taller column, a card placed without the container's content origin, a
// container height measured by the row wrap rule, and a block of columns off the middle.
#[test]
fn masonry_packs_cards_into_the_shortest_column_reflows_on_resize_and_centers_its_columns() {
    let rest = ScrollStates::default();
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().masonry().scroll_y().center_main().pad(5).gap(10), |ui| {
        for height in [100, 60, 80, 50] {
            ui.element(Style::new().w(100).h(height));
        }
    });
    let viewport = |width| ClipRect::from_viewport(0, 0, width, 400);
    let read_positions = |solver: &LayoutSolver| {
        [1, 2, 3, 4].map(|index| {
            let rect = solver.node_rect(index);
            [rect.x, rect.y]
        })
    };

    solver.solve(
        viewport(220),
        &ScrollStates::default(),
        -1,
        -1,
        0,
        None,
        None,
        &mut DeterministicFonts::default(),
        &mut [],
    );
    assert_eq!(solver.calculate_root_content_h(), 170);
    assert_eq!(read_positions(&solver), [[5, 5], [115, 5], [115, 75], [5, 115]]);
    solver.solve(
        viewport(330),
        &ScrollStates::default(),
        -1,
        -1,
        0,
        None,
        None,
        &mut DeterministicFonts::default(),
        &mut [],
    );
    assert_eq!(solver.calculate_root_content_h(), 130);
    assert_eq!(read_positions(&solver), [[5, 5], [115, 5], [225, 5], [115, 75]]);
    let wide = viewport(600);
    solver.solve(
        wide,
        &rest,
        -1,
        -1,
        0,
        None,
        None,
        &mut DeterministicFonts::default(),
        &mut [],
    );
    let [first, .., last] = [1, 2, 3, 4].map(|index| solver.node_rect(index));
    assert!(read_positions(&solver).iter().all(|&[_, y]| y == 5));
    assert!((first.x - 5).abs_diff(600 - 5 - (last.x + last.w)) <= 1);
}

// Catches a fluid card that keeps its own width or takes the whole masonry, a column width that counts one gap
// too many, a count of columns that wants a gap after the last column, a card below its width in a masonry
// narrower than one column, a card text that keeps its lines on a resize, and an overlay of a masonry that
// takes a column width.
#[test]
fn fluid_masonry_cards_share_the_inner_width_in_as_many_columns_as_fit_and_wrap_their_text_again() {
    let mut solver = LayoutSolver::new();
    let card = Style::new().col().w(100).expand_w();
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().col().scroll_y(), |ui| {
        ui.container(Style::new().masonry().expand_w().pad(5).gap(10), |ui| {
            ui.container(card, |ui| {
                ui.text(Style::new().wrap().expand_w().font_size(10), &"word ".repeat(8));
            });
            for height in [60, 80, 50] {
                ui.element(card.h(height));
            }
            ui.element(Style::new().overlay().w(50).expand_w().h(4));
        });
    });
    let mut solve_at = |view_w| {
        let viewport = ClipRect::from_viewport(0, 0, view_w, 800);
        solver.solve(
            viewport,
            &ScrollStates::default(),
            -1,
            -1,
            0,
            None,
            None,
            &mut DeterministicFonts::default(),
            &mut [],
        );
        let cards = [2, 4, 5, 6].map(|index| {
            let rect = solver.node_rect(index);
            [rect.x, rect.w]
        });
        let [text_card, overlay] = [2, 7].map(|index| solver.node_rect(index));
        (cards, text_card.h, solver.calculate_root_content_h(), overlay.w)
    };
    let three_columns = [[5, 101], [116, 101], [227, 101], [5, 101]];
    assert_eq!(solve_at(335), (three_columns, 39, 109, 325));
    let two_columns = [[5, 125], [140, 125], [5, 125], [140, 125]];
    assert_eq!(solve_at(270), (two_columns, 26, 130, 260));
    assert_eq!(solve_at(90), ([[5, 100]; 4], 39, 269, 80));
}

// Catches more than 16 columns, a division by zero for an expanding child with no width in a masonry with no gap,
// and a column width given to a child of a column with a stray masonry bit or of a wrap row with no masonry flag.
#[test]
fn a_fluid_masonry_stops_at_sixteen_columns_and_only_a_masonry_child_with_a_width_takes_a_column() {
    let mut solver = LayoutSolver::new();
    let fluid = Style::new().w(20).expand_w().h(10);
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().col(), |ui| {
        ui.container(Style::new().masonry().w(1000).gap(4), |ui| {
            for _ in 0..17 {
                ui.element(fluid);
            }
        });
        ui.container(Style::new().masonry().w(300), |ui| {
            ui.element(Style::new().expand_w().h(10));
            ui.element(Style::new().expand_w().h(10));
        });
        for parent in [Style::new().masonry().col(), Style::new().row().wrap()] {
            ui.container(parent.w(300).gap(10), |ui| {
                ui.element(fluid);
            });
        }
    });
    let viewport = ClipRect::from_viewport(0, 0, 1000, 800);
    solver.solve(
        viewport,
        &ScrollStates::default(),
        -1,
        -1,
        0,
        None,
        None,
        &mut DeterministicFonts::default(),
        &mut [],
    );
    let rect = |index| solver.node_rect(index);
    assert!((2..19).all(|index| rect(index).w == 58));
    assert_eq!([rect(17).x, rect(18).x, rect(18).y], [930, 0, 14]);
    assert_eq!([20, 21, 23, 25].map(|index| rect(index).w), [300; 4]);
    assert_eq!(rect(21).y - rect(20).y, 10);
}

// Catches a text hit on the wrong byte of a wrapped line, a press on a button under a transparent overlay that
// starts a selection, a press on empty space that starts one, a drag that stops over a button or above the text,
// a backward drag that copies nothing, a highlight box drawn over its glyphs, and a selection that outlives a
// change in the element count.
#[test]
fn text_selection_hits_wrapped_lines_skips_buttons_and_highlights_before_the_glyphs() {
    let mut solver = LayoutSolver::new();
    let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
    let style = Style::new().font_size(10).text_color(HOST_TEXT_COLOR);
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().col().w(36), |ui| {
        ui.text(style.wrap().w(36), "hello world");
        ui.container(Style::new().row(), |ui| {
            ui.text(style, "ok");
            ui.button(HOST_BUTTON, "Skip", Variant::Secondary);
        });
        ui.text(style, "καλημέρα");
        ui.element(Style::new().overlay().w(36).h(100));
    });
    let viewport = ClipRect::from_viewport(0, 0, 200, 200);
    solver.solve(
        viewport,
        &ScrollStates::default(),
        -1,
        -1,
        0,
        None,
        None,
        &mut DeterministicFonts::default(),
        &mut prims,
    );
    let hit = |x, y, extends_selection| {
        let pos = solver
            .find_text_pos_at(x, y, extends_selection, false, &mut DeterministicAtlas::default())?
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
    assert_eq!(solver.collect_selected_text(selection).as_deref(), Some("orld\nok\nκα"));
    let solved = solver.solve(
        viewport,
        &ScrollStates::default(),
        -1,
        -1,
        0,
        Some(selection),
        None,
        &mut DeterministicFonts::default(),
        &mut prims,
    );
    let boxes: Vec<usize> = (0..solved.emitted_primitives)
        .filter(|&index| prims[index].bg_color == SELECTION_COLOR)
        .collect();
    let placed: Vec<[f32; 4]> = boxes
        .iter()
        .map(|&index| [prims[index].pos, prims[index].size].concat().try_into().unwrap())
        .collect();
    assert_eq!(
        placed,
        [
            [6.0, 13.0, 24.0, 13.0],
            [0.0, 26.0, 12.0, 13.0],
            [0.0, 54.0, 12.0, 13.0]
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
        &ScrollStates::default(),
        -1,
        -1,
        0,
        Some(stale),
        None,
        &mut DeterministicFonts::default(),
        &mut prims,
    );
    assert!(
        prims[..solved.emitted_primitives]
            .iter()
            .all(|prim| prim.bg_color != SELECTION_COLOR)
    );
    assert_eq!(solver.collect_selected_text(stale), None);
}

// Catches an icon of the shared set that a press selects as text, the icons added last included
#[test]
fn a_press_on_an_icon_starts_no_selection() {
    let style = Style::new().font_size(10).text_color(HOST_TEXT_COLOR);
    let icons: Vec<String> = (0..icon::COUNT)
        .filter_map(|offset| char::from_u32(icon::CLOSE as u32 + offset))
        .map(String::from)
        .collect();
    let mut solver = LayoutSolver::new();
    let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().col(), |ui| {
        for icon in &icons {
            ui.text(style, icon.as_str());
        }
    });
    let viewport = ClipRect::from_viewport(0, 0, 200, 200);
    solver.solve(
        viewport,
        &ScrollStates::default(),
        -1,
        -1,
        0,
        None,
        None,
        &mut DeterministicFonts::default(),
        &mut prims,
    );
    for index in 1..=icons.len() {
        let rect = solver.node_rect(index);
        let hit = solver.find_text_pos_at(rect.x + 1, rect.y + 1, false, false, &mut DeterministicAtlas::default());
        assert!(hit.is_none(), "the icon of element {index} starts a selection");
    }
}

// Catches a drag through the empty space of a card that jumps to a text of the card beside it at the same height, a press there
// that starts a selection in that card, a drag between cards or past the last one that lands in another column, a transparent
// overlay or a hollow frame with a text that keeps a drag away from the text under it, an overlay box at an offset that reaches
// back to the corner of its parent and wins over the pane under the pointer, a text whose lines the clip hides that takes the hit
// from the visible text before it, and a drag past the short last row of a grid that jumps back to the row above.
#[test]
fn a_text_hit_resolves_inside_the_box_under_the_pointer() {
    let style = Style::new().font_size(10).text_color(HOST_TEXT_COLOR);
    let card = Style::new().col().w(60).gap(8).bg(PAINT_REST_BG);
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().row().gap(12), |ui| {
        ui.container(card, |ui| {
            ui.element(Style::new().h(2));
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

    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().col(), |ui| {
        ui.element(Style::new().h(30));
        ui.text(style, "page");
        let frame = Style::new().overlay().w(200).h(100).border(PAINT_BORDER, 1);
        ui.container(frame, |ui| {
            ui.text(style, "fps");
        });
    });
    solve_painted(&mut solver, NO_POINTER, 0);
    assert_eq!(find_text_hit(&solver, [5, 35], false), Some(("page", 1)));
    assert_eq!(find_text_hit(&solver, [100, 60], true), Some(("page", 4)));

    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().col(), |ui| {
        ui.container(Style::new().overlay().row().offset(0, 0), |ui| {
            ui.container(Style::new().col().w(100).h(50), |ui| {
                ui.text(style, "left");
            });
        });
        ui.container(Style::new().overlay().row().offset(100, 0), |ui| {
            ui.container(Style::new().col().w(100).h(100), |ui| {
                ui.text(style, "right");
            });
        });
    });
    solve_painted(&mut solver, NO_POINTER, 0);
    assert_eq!(find_text_hit(&solver, [20, 60], true), Some(("left", 4)));

    let mut ui = solver.begin_host_frame(0);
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
    let mut ui = solver.begin_host_frame(0);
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

// Catches a drag that starts on the text of a target without an id over a `no_select` target and does not select, a drag
// that starts on a named box over a `no_select` target and selects, and a press on a text that a wide transparent named box
// covers, which starts in the text at the far end of that box.
#[test]
fn a_selection_starts_by_the_elements_that_take_the_pointer_and_passes_a_named_box() {
    let style = Style::new().font_size(10).text_color(HOST_TEXT_COLOR);
    let mut solver = LayoutSolver::new();
    for (over, expected) in [(style.takes_pointer(), Some("over")), (style.id(ROW), None)] {
        let mut ui = solver.begin_host_frame(0);
        ui.container(Style::new().col(), |ui| {
            ui.element(Style::new().w(200).h(40).no_select().takes_pointer());
            ui.text(over.overlay().w(200).h(40), "over");
        });
        solve_painted(&mut solver, NO_POINTER, 0);
        let hit = find_text_hit(&solver, [5, 5], false).map(|(text, _)| text);
        assert_eq!(hit, expected);
    }

    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().col(), |ui| {
        ui.text(style, "under");
        ui.row(Style::new().overlay().w(300).h(40).id(ROW), |ui| {
            ui.spacer();
            ui.text(style, "far");
        });
    });
    solve_painted(&mut solver, NO_POINTER, 0);
    let hit = find_text_hit(&solver, [5, 5], false).map(|(text, _)| text);
    assert_eq!(hit, Some("under"));
}

// Catches a field whose long text widens the row it expands in, an empty field with no height, a caret left
// outside the box at the end of a long text, glyphs or a caret painted over the padding, a press on the padding
// that misses the field, and a solve into an empty slice that drops the scroll of the field.
#[test]
fn a_focused_field_fills_its_row_scrolls_to_its_caret_and_paints_inside_its_padding() {
    let long_text = "0123456789".repeat(20);
    let mut solver = LayoutSolver::new();
    let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
    let mut ui = solver.begin_host_frame(0);
    let field = ui.style_text_field(FIELD);
    let empty = ui.style_text_field(OTHER_FIELD).h(0);
    ui.container(Style::new().col().w(300), |ui| {
        ui.container(Style::new().row().w(300).gap(8), |ui| {
            ui.element(Style::new().w(50).h(20));
            ui.text_field_copy(field, &long_text);
            ui.element(Style::new().w(40).h(20));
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
        &ScrollStates::default(),
        -1,
        -1,
        0,
        None,
        Some(focus),
        &mut DeterministicFonts::default(),
        &mut prims,
    );
    let [label, field, button, empty] = [2, 3, 4, 5].map(|index| solver.node_rect(index));
    assert_eq!(label.w + field.w + button.w + 2 * 8, 300);
    let [top, _, bottom, _] = solver.elements()[5].padding.map(i32::from);
    let line_h = DeterministicAtlas::at(solver.elements()[5].font_size).line_height();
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
    assert_eq!(solver.find_hot_id(field.x + left / 2, field.y + field.h / 2), FIELD);
    let scroll = solver.field_scroll();
    solver.solve(
        viewport,
        &ScrollStates::default(),
        -1,
        -1,
        0,
        None,
        Some(focus),
        &mut DeterministicFonts::default(),
        &mut [],
    );
    assert_eq!(solver.field_scroll(), scroll);
}

// Catches a default write_text_u32 that drops a digit, writes them in reverse, or mishandles zero and the largest value.
#[test]
fn a_host_page_writes_each_number_as_its_decimal() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().col(), |ui| {
        for value in HOST_U32_VALUES {
            ui.text(Style::new(), value);
        }
    });
    let texts: Vec<&str> = (1..solver.elements().len())
        .map(|index| solver.element_text(index))
        .collect();
    assert_eq!(texts, HOST_U32_VALUES.map(|value| value.to_string()));
}

#[test]
fn a_host_page_writes_a_string_a_cow_and_format_arguments_as_given() {
    let mut solver = LayoutSolver::new();
    let owned = String::from("owned");
    let borrowed: Cow<'_, str> = Cow::Borrowed("borrowed");
    let copied: Cow<'_, str> = Cow::Owned(String::from("copied"));
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().col(), |ui| {
        ui.text(Style::new(), &owned);
        ui.text(Style::new(), &borrowed);
        ui.text(Style::new(), &copied);
        ui.text(Style::new(), format_args!("count {} of {}", 3, 7));
    });
    let texts: Vec<&str> = (1..solver.elements().len())
        .map(|index| solver.element_text(index))
        .collect();
    assert_eq!(texts, ["owned", "borrowed", "copied", "count 3 of 7"]);
}

#[test]
fn a_progress_bar_always_writes_its_fill_and_draws_it_only_past_zero_width() {
    for (permille, drawn) in [(0, 1), (500, 2)] {
        let mut solver = LayoutSolver::new();
        let mut ui = solver.begin_host_frame(0);
        ui.progress_bar(permille, Tone::Success);
        assert_eq!(ui.element_count(), 2);
        let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
        let viewport = ClipRect::from_viewport(0, 0, 1000, 800);
        let solved = solver.solve(
            viewport,
            &ScrollStates::default(),
            -1,
            -1,
            0,
            None,
            None,
            &mut DeterministicFonts::default(),
            &mut prims,
        );
        assert_eq!(solved.emitted_primitives, drawn, "permille {permille}");
    }
}

// Catches a card that loses its hover while the pointer is on a child that does or does not take the pointer, a hover that
// needs the owner to be the hot element, a chain without the ancestors of the hot element, a hover block read at the field
// shift of the active block, an active paint without a press, after a drag off the pressed button or under the hover fields
// it does not name, and a paint that outlives the pointer.
#[test]
fn a_card_lights_under_its_children_and_its_button_shows_its_active_paint_only_while_pressed_under_the_pointer() {
    let build = |solver: &mut LayoutSolver| {
        let mut ui = solver.begin_host_frame(0);
        ui.container(Style::new().col().pad(8), |ui| {
            let card = Style::new().col().pad(8).gap(8).radius(10).bg(PAINT_REST_BG);
            let lit = Paint::new().border(PAINT_BORDER, 2).shadow(6);
            ui.container(card.id(CARD).takes_pointer().hover(lit), |ui| {
                let line = Style::new().font_size(14).text_color(HOST_TEXT_COLOR);
                ui.text(line, "a line of text");
                let button = line.id(CARD_BUTTON).takes_pointer().pad(4).bg(PAINT_REST_BG);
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
        border_width_and_sides: 2,
        shadow_blur: 6.0f32.to_bits(),
        ..card
    };
    let hovered_button = GpuPrimitive {
        bg_color: PAINT_HOVER_BG,
        border_color: PAINT_BORDER,
        border_width_and_sides: 1,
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
fn a_pressed_paint_on_the_hot_element_or_on_a_child_it_owns_makes_it_pressable_and_a_hover_alone_does_not() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().col().pad(8).gap(8), |ui| {
        ui.button(PRESS_ONLY, "go", Variant::Secondary);
        ui.toggle(ROW, "Live", true);
        let text = Style::new().font_size(14).text_color(HOST_TEXT_COLOR);
        let lit = Paint::new().bg(PAINT_HOVER_BG);
        ui.text(text.id(CARD).takes_pointer().hover(lit), "hover only");
        ui.text(text, "plain");
        ui.tab(TAB, TAB_CLOSE, "tab", 160, None, None);
        ui.tab(OTHER_TAB, OTHER_TAB_CLOSE, "active", 160, Some(PAINT_REST_BG), None);
    });
    solve_painted(&mut solver, NO_POINTER, 0);
    let points = [1, 3, 5, 6, 7, 9, 10, 12].map(|index| calculate_center(&solver, index));
    let found = points.map(|[pointer_x, pointer_y]| {
        let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
        let viewport = ClipRect::from_viewport(0, 0, 400, 300);
        let solved = solver.solve(
            viewport,
            &ScrollStates::default(),
            pointer_x,
            pointer_y,
            0,
            None,
            None,
            &mut DeterministicFonts::default(),
            &mut prims,
        );
        solved.is_hot_pressable
    });
    assert_eq!(found, [true, true, true, false, false, false, true, false]);
}

// Catches a target without an id whose pressed paint shows the hand, while a press on it neither paints nor clicks.
#[test]
fn a_pressed_paint_on_a_target_without_an_id_does_not_make_it_pressable_and_with_an_id_does() {
    for (id, is_pressable) in [(0, false), (CARD, true)] {
        let mut solver = LayoutSolver::new();
        let mut ui = solver.begin_host_frame(0);
        ui.container(Style::new().col().pad(8), |ui| {
            let target = Style::new().w(80).h(30).bg(PAINT_REST_BG).id(id).takes_pointer();
            ui.element(target.active(Paint::new().bg(PAINT_ACTIVE_BG)));
        });
        solve_painted(&mut solver, NO_POINTER, 0);
        let [pointer_x, pointer_y] = calculate_center(&solver, 1);
        let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
        let solved = solver.solve(
            ClipRect::from_viewport(0, 0, 400, 300),
            &ScrollStates::default(),
            pointer_x,
            pointer_y,
            0,
            None,
            None,
            &mut DeterministicFonts::default(),
            &mut prims,
        );
        assert_eq!(solved.is_hot_pressable, is_pressable, "id {id}");
    }
}

// Catches a tab whose dots, title or close button reach past its box, a tab whose children leave part of its width
// unused, and a tab that draws its dots where they do not fit beside a title
#[test]
fn a_tab_draws_its_three_dots_only_where_they_fit_and_keeps_every_child_inside_its_box() {
    let [inactive_from, active_from] = find_narrowest_tabs_with_dots();
    let cases = [
        (inactive_from - 1, false, false),
        (inactive_from, false, true),
        (active_from - 1, true, false),
        (active_from, true, true),
        (80, false, true),
    ];
    for (width, active, has_dots) in cases {
        let mut solver = LayoutSolver::new();
        let mut ui = solver.begin_host_frame(0);
        ui.container(Style::new().row(), |ui| {
            let fill = active.then_some(PAINT_REST_BG);
            ui.tab(TAB, TAB_CLOSE, "a tab", width, fill, Some(TAB_DOT_COLORS));
        });
        solve_at(&mut solver, 400, 0);
        let tab = find_element(&solver, TAB);
        let tab_rect = solver.node_rect(tab);
        for index in collect_subtree(&solver, tab) {
            let rect = solver.node_rect(index);
            let is_inside = rect.x >= tab_rect.x && rect.x + rect.w <= tab_rect.x + tab_rect.w;
            let is_inside = is_inside && rect.y >= tab_rect.y && rect.y + rect.h <= tab_rect.y + tab_rect.h;
            assert!(is_inside, "{width} {active} {rect:?}");
        }
        let element = solver.elements()[tab];
        let children: Vec<usize> = (collect_subtree(&solver, tab).into_iter())
            .filter(|&index| solver.elements()[index].parent_index as usize == tab)
            .collect();
        let children_w: i32 = (children.iter()).map(|&index| solver.node_rect(index).w).sum();
        let gaps_w = i32::from(element.gap) * (children.len() as i32 - 1);
        let padding_w = i32::from(element.padding[1]) + i32::from(element.padding[3]);
        assert_eq!(children_w + gaps_w + padding_w, tab_rect.w, "{width} {active}");
        let expected = if has_dots { TAB_DOT_COLORS.to_vec() } else { Vec::new() };
        assert_eq!(collect_dot_colors(&solver, tab), expected, "{width} {active}");
    }
}

// The narrowest inactive and active tab whose padding, dots, close button and gaps leave a title one pixel wide, read
// off an 80 pixel active tab
fn find_narrowest_tabs_with_dots() -> [u16; 2] {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().row(), |ui| {
        ui.tab(TAB, TAB_CLOSE, "a tab", 80, Some(PAINT_REST_BG), Some(TAB_DOT_COLORS));
    });
    solve_at(&mut solver, 400, 0);
    let tab = find_element(&solver, TAB);
    let element = solver.elements()[tab];
    let dots = collect_subtree(&solver, tab)[0];
    let dots_w = solver.node_rect(dots).w as u16;
    let close_w = solver.node_rect(find_element(&solver, TAB_CLOSE)).w as u16;
    let inactive_from = element.padding[1] + element.padding[3] + dots_w + element.gap + 1;
    [inactive_from, inactive_from + element.gap + close_w]
}

// Catches an owner taken as the element itself, which leaves a track that does not take the pointer dark under the label of
// its row, a box that lights under another owner, an element without an owner that lights, an active block read past the
// record when a hover block does not come before it, an active paint that shows under the pointer without a press, a baked
// Style that does not name a record, a table that takes a record again where an equal one lies after another record, and a
// paint that names another record than the equal one it found.
#[test]
fn an_element_that_does_not_take_the_pointer_lights_only_with_its_nearest_target() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().col().pad(8).gap(8), |ui| {
        let block = Style::new().w(40).h(20).bg(PAINT_REST_BG);
        let lit = Paint::new().bg(PAINT_HOVER_BG);
        let pressed = Paint::new().bg(PAINT_ACTIVE_BG);
        let press_only = ui.bake(block.id(PRESS_ONLY).takes_pointer().active(pressed));
        let track = ui.bake(block.hover(lit));
        for row in [ROW, OTHER_ROW] {
            ui.container(Style::new().row().gap(8).id(row).takes_pointer(), |ui| {
                ui.element(track);
                ui.text(Style::new().font_size(14).text_color(HOST_TEXT_COLOR), "label");
            });
        }
        ui.element(block.hover(lit));
        ui.element(press_only);
    });
    assert_eq!(solver.frame.ext_words.len(), 10);
    let [baked, found] = [2, 7].map(|index| solver.elements()[index].ext_index);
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
    assert_eq!(collect_boxes(&solve_painted(&mut solver, on_press_only, 0)), rest);
    let pressed = GpuPrimitive {
        bg_color: PAINT_ACTIVE_BG,
        ..press_only
    };
    assert_eq!(
        collect_boxes(&solve_painted(&mut solver, on_press_only, PRESS_ONLY)),
        [track, other_track, ownerless, pressed]
    );
}

// Catches a picture that keeps its bg at rest under the pointer, a hover that changes the size that keys its GPU image, a
// picture border that drops the sides of its record, and a placement that builds the picture from the element at rest.
#[test]
fn a_picture_under_the_pointer_takes_its_hover_bg_and_border_and_keeps_its_buffer_size() {
    let mut arena = TestArena::new();
    let layout = arena.layout;
    let frame_end = layout.frame_arena_offset + layout.frame_arena_size;
    let pixels = frame_end - 16;
    let table = pixels - 36;
    arena.write_words(pixels, &[0xFF; 4]);
    let fields = EXT_PAINT_BG | EXT_PAINT_BORDER_COLOR | EXT_PAINT_BORDER_WIDTH;
    let sides = u32::from(BORDER_LEFT) << EXT_BORDER_SIDES_SHIFT;
    let mask = EXT_HOVER_PAINT | fields << EXT_HOVER_FIELDS_SHIFT | sides | EXT_IMAGE;
    let width_word = u32::from_le_bytes([0, 0, 3, 0]);
    let size_word = 2 | 2 << 16;
    let record = [mask, PAINT_HOVER_BG, PAINT_BORDER, 0, width_word, size_word, 0, 0, 0];
    arena.write_words(table, &record);
    arena.ext = [table, record.len() as u32];
    let picture = UiElement {
        id: PICTURE,
        parent_index: 0,
        layout_flags: PIXELS_LEAF,
        text_offset: pixels,
        text_len: 16,
        width: 20,
        height: 20,
        bg_color: PAINT_REST_BG,
        ext_index: 1,
        a11y_flags: A11Y_TAKES_POINTER,
        ..Default::default()
    };
    let elements = [
        UiElement {
            parent_index: u32::MAX,
            layout_flags: CONTAINER_COL,
            padding: [8; 4],
            ..Default::default()
        },
        picture,
    ];
    let mut solver = LayoutSolver::new();
    arena.capture(&mut solver, &elements, 52).unwrap();
    let mut place = |pointer| {
        let mut prims = solve_painted(&mut solver, pointer, 0);
        let dropped = solver.place_images(&mut prims, |_, size, _| {
            assert_eq!(size, [2, 2]);
            Some(0)
        });
        assert_eq!(dropped, 0);
        prims
            .into_iter()
            .find(|prim| prim.kind_and_offset >> 24 == PRIM_KIND_IMAGE)
            .unwrap()
    };
    let rest = place(NO_POINTER);
    assert_eq!(rest.bg_color, PAINT_REST_BG);
    let on_picture = [18, 18];
    let lit = GpuPrimitive {
        bg_color: PAINT_HOVER_BG,
        border_color: PAINT_BORDER,
        border_width_and_sides: GpuPrimitive::pack_border_width_and_sides(3, BORDER_LEFT) | rest.border_width_and_sides,
        ..rest
    };
    assert_eq!(place(on_picture), lit);
}

// Catches a fit that sizes the picture to the whole box, a contain or a cover that takes the other side of the box, a scale
// down that keeps the size of its pixels past the box or shrinks a picture that fits, a none or a scale down that leaves the
// scale out, and a cover of an extreme aspect cut at 16 bits.
#[test]
fn each_fit_draws_its_picture_at_the_size_css_gives_it_and_a_natural_size_follows_the_scale() {
    let mut arena = TestArena::new();
    let fits = [
        IMAGE_FIT_CONTAIN,
        IMAGE_FIT_COVER,
        IMAGE_FIT_FILL,
        IMAGE_FIT_NONE,
        IMAGE_FIT_SCALE_DOWN,
    ];
    let mut table: Vec<u32> = fits.iter().flat_map(|&fit| build_image_record(40, 20, fit)).collect();
    table.extend(build_image_record(1, 10_000, IMAGE_FIT_COVER));
    let table_bytes = arena.write_ext_table(&table);
    let wide_bytes = 40 * 20 * 4;
    let tall_bytes = 10_000 * 4;
    let frame_end = arena.layout.frame_arena_offset + arena.layout.frame_arena_size;
    let wide_pixels = frame_end - table_bytes - wide_bytes;
    let tall_pixels = wide_pixels - tall_bytes;
    let frame_bytes_used = table_bytes + wide_bytes + tall_bytes;
    let picture = |fit: u32, [width, height]: [u16; 2]| {
        let record = fits.iter().position(|&each| each == fit).unwrap() as u32;
        UiElement {
            parent_index: 0,
            layout_flags: PIXELS_LEAF,
            text_offset: wide_pixels,
            text_len: wide_bytes,
            width,
            height,
            ext_index: record * 5 + 1,
            ..UiElement::default()
        }
    };
    let elements = [
        UiElement {
            parent_index: u32::MAX,
            ..UiElement::default()
        },
        picture(IMAGE_FIT_CONTAIN, [200, 50]),
        picture(IMAGE_FIT_CONTAIN, [50, 200]),
        picture(IMAGE_FIT_COVER, [200, 50]),
        picture(IMAGE_FIT_COVER, [50, 200]),
        picture(IMAGE_FIT_FILL, [200, 50]),
        picture(IMAGE_FIT_NONE, [200, 50]),
        picture(IMAGE_FIT_SCALE_DOWN, [200, 50]),
        picture(IMAGE_FIT_SCALE_DOWN, [20, 20]),
        picture(IMAGE_FIT_NONE, [20, 20]),
        UiElement {
            text_offset: tall_pixels,
            text_len: tall_bytes,
            ext_index: fits.len() as u32 * 5 + 1,
            ..picture(IMAGE_FIT_COVER, [100, 100])
        },
    ];
    let mut solver = LayoutSolver::new();
    arena.capture(&mut solver, &elements, frame_bytes_used).unwrap();
    let mut solve_dests = |scale_permille: u16| {
        solver.set_scale(scale_permille);
        let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
        let viewport = ClipRect::from_viewport(0, 0, 4000, 4000);
        let solved = solver.solve(
            viewport,
            &ScrollStates::default(),
            -1,
            -1,
            0,
            None,
            None,
            &mut DeterministicFonts::default(),
            &mut prims,
        );
        let images = filter_primitives(&prims[..solved.emitted_primitives], PRIM_KIND_IMAGE);
        images.iter().map(|image| read_image_dest(image)).collect::<Vec<_>>()
    };
    let at_one = [
        [100, 50],
        [50, 25],
        [200, 100],
        [400, 200],
        [200, 50],
        [40, 20],
        [40, 20],
        [20, 10],
        [40, 20],
        [100, 1_000_000],
    ];
    assert_eq!(solve_dests(1000), at_one);
    let natural_sizes = |dests: Vec<[u32; 2]>| [dests[5], dests[6], dests[7], dests[8]];
    assert_eq!(
        natural_sizes(solve_dests(1250)),
        [[50, 25], [50, 25], [25, 13], [50, 25]]
    );
    assert_eq!(
        natural_sizes(solve_dests(2000)),
        [[80, 40], [80, 40], [40, 20], [80, 40]]
    );
}

// Catches a picture with one side set that keeps the other side of its pixels, a width from a set height that Pass 1 leaves
// at the width of the pixels, a padding counted in the aspect on either axis, a picture with no size whose sides do not
// each convert like a length at a fractional scale, and a height bound that leaves the width behind.
#[test]
fn a_picture_with_one_side_set_takes_the_other_from_the_aspect_of_its_pixels() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().col().w(400), |ui| {
        let sized = [
            Style::new(),
            Style::new().w(160),
            Style::new().h(50),
            Style::new().expand_w(),
            Style::new().w(160).pad(10),
            Style::new().h(50).pad(10),
        ];
        for style in sized {
            ui.pixels(style, &[], 320, 200, "");
        }
        ui.pixels(Style::new(), &[], 3, 7, "");
        for style in [
            Style::new().max_h(50),
            Style::new().h(20).min_h(50).pad(10),
            Style::new().max_h(300),
        ] {
            ui.pixels(style, &[], 320, 200, "");
        }
    });
    let mut solve_sizes = |scale_permille: u16| {
        solver.set_scale(scale_permille);
        solve_at(&mut solver, 2000, 0);
        (1..=10)
            .map(|index| {
                let rect = solver.node_rect(index);
                [rect.w, rect.h]
            })
            .collect::<Vec<_>>()
    };
    let at_one = [
        [320, 200],
        [160, 100],
        [80, 50],
        [400, 250],
        [160, 108],
        [68, 50],
        [3, 7],
        [80, 50],
        [68, 50],
        [320, 200],
    ];
    assert_eq!(solve_sizes(1000), at_one);
    let at_1250 = [
        [400, 250],
        [200, 125],
        [99, 62],
        [500, 313],
        [200, 134],
        [85, 62],
        [3, 8],
        [99, 62],
        [85, 62],
        [400, 250],
    ];
    assert_eq!(solve_sizes(1250), at_1250);
}

// Catches a contain or a cover that rounds the side across from the set one away from the box the aspect gave the picture.
#[test]
fn a_picture_with_one_side_set_draws_its_contain_and_its_cover_at_the_size_of_its_box() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    let pictures = [
        (Style::new().w(180), [593, 186]),
        (Style::new().w(732), [672, 52]),
        (Style::new().h(106), [100, 800]),
        (Style::new().h(100), [100, 800]),
    ];
    ui.container(Style::new().col(), |ui| {
        for (style, [width, height]) in pictures {
            ui.pixels(style, &[], width, height, "");
            ui.pixels(style.fit_cover(), &[], width, height, "");
        }
    });
    let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
    let solved = solver.solve(
        ClipRect::from_viewport(0, 0, 2000, 2000),
        &ScrollStates::default(),
        -1,
        -1,
        0,
        None,
        None,
        &mut DeterministicFonts::default(),
        &mut prims,
    );
    let images = filter_primitives(&prims[..solved.emitted_primitives], PRIM_KIND_IMAGE);
    let dests: Vec<[u32; 2]> = images.iter().map(|image| read_image_dest(image)).collect();
    let boxes: Vec<[u32; 2]> = (1..=8)
        .map(|index| {
            let rect = solver.node_rect(index);
            [rect.w as u32, rect.h as u32]
        })
        .collect();
    assert_eq!(
        boxes,
        [
            [180, 56],
            [180, 56],
            [732, 57],
            [732, 57],
            [13, 106],
            [13, 106],
            [13, 100],
            [13, 100]
        ]
    );
    assert_eq!(dests, boxes);
}

// Catches a contain past its content box or a cover short of it at a scale other than 1000, where one side of the box is the
// natural side of the picture, and a box of the natural size that draws another size.
#[test]
fn a_contain_stays_inside_its_content_box_and_a_cover_covers_it_at_every_scale() {
    let fits = [
        IMAGE_FIT_CONTAIN,
        IMAGE_FIT_COVER,
        IMAGE_FIT_FILL,
        IMAGE_FIT_NONE,
        IMAGE_FIT_SCALE_DOWN,
    ];
    let sources: [[u32; 2]; 6] = [[1000, 11], [3, 20], [1304, 67], [48, 30], [320, 200], [593, 186]];
    let dests = |[src_w, src_h]: [u32; 2], scale_permille: u16, content: [i64; 2]| {
        let size = ImageSize::new(src_w | src_h << 16, scale_permille);
        [IMAGE_FIT_CONTAIN, IMAGE_FIT_COVER].map(|fit| size.calculate_dest(fit, content))
    };
    assert_eq!(dests([1000, 11], 1250, [1230, 13]), [[1182, 13], [1230, 14]]);
    assert_eq!(dests([3, 20], 1250, [3, 24]), [[3, 20], [4, 24]]);
    assert_eq!(dests([1304, 67], 670, [868, 44]), [[856, 44], [868, 45]]);
    assert_eq!(dests([1973, 1], 250, [513, 1]), [[513, 1], [1973, 1]]);
    let mut rows = 0;
    let mut wrong = Vec::new();
    for scale_permille in [670, 1250, 1750] {
        for [src_w, src_h] in sources {
            let size = ImageSize::new(src_w | src_h << 16, scale_permille);
            let natural = size.natural;
            assert_eq!(
                fits.map(|fit| size.calculate_dest(fit, natural)),
                [natural.map(|side| side as u32); 5]
            );
            for dx in -24..=24 {
                for dy in -3..=3 {
                    let content = [natural[0] + dx, natural[1] + dy];
                    if content.iter().any(|&side| side < 1) {
                        continue;
                    }
                    rows += 1;
                    let [contain, cover] = [IMAGE_FIT_CONTAIN, IMAGE_FIT_COVER]
                        .map(|fit| size.calculate_dest(fit, content).map(i64::from));
                    let takes_a_side = |dest: [i64; 2]| dest[0] == content[0] || dest[1] == content[1];
                    let inside = contain[0] <= content[0] && contain[1] <= content[1];
                    let covers = cover[0] >= content[0] && cover[1] >= content[1];
                    if !inside || !covers || !takes_a_side(contain) || !takes_a_side(cover) {
                        wrong.push((scale_permille, [src_w, src_h], content, contain, cover));
                    }
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{} of {rows} rows: {wrong:?}", wrong.len());
}

// Catches a picture with no width whose height follows a track and whose width stays at the aspect of its full height.
#[test]
fn a_picture_whose_height_follows_a_track_takes_its_width_from_the_aspect_at_every_progress() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().col(), |ui| {
        for track_w in [100, 300] {
            ui.container(Style::new().col().w(track_w).cq_track(100, 500), |ui| {
                ui.pixels(Style::new().cq_h(20, 100).cq_linear(), &[], 320, 200, "");
            });
        }
    });
    solve_at(&mut solver, 2000, 0);
    let sizes = [2, 4].map(|index| {
        let rect = solver.node_rect(index);
        [rect.w, rect.h]
    });
    assert_eq!(sizes, [[32, 20], [96, 60]]);
}

// Catches an encoded picture that keeps the size 0 of its block, a broken picture that takes a size, a sized broken picture
// that drops its background, an encoded picture that counts as dropped, and a drawn size taken from the wrong picture.
#[test]
fn an_encoded_picture_takes_the_size_in_its_header_on_the_first_frame_and_a_broken_one_draws_its_box() {
    let mut arena = TestArena::new();
    let EncodedFiles { starts, broken } = write_encoded_files(&mut arena);
    let table_bytes = arena.write_ext_table(&build_image_record(0, 0, IMAGE_FIT_COVER));
    let bg = 0x3366_99FF;
    let elements = [
        build_column_root(),
        build_encoded_picture(starts[0], FILES[0]),
        UiElement {
            width: 12,
            ..build_encoded_picture(starts[1], FILES[1])
        },
        UiElement {
            height: 8,
            ext_index: 1,
            ..build_encoded_picture(starts[2], FILES[2])
        },
        build_encoded_picture(starts[3], FILES[3]),
        build_encoded_picture(broken, b"GIF89a"),
        UiElement {
            width: 20,
            height: 10,
            bg_color: bg,
            ..build_encoded_picture(broken, b"GIF89")
        },
    ];
    let mut images = EncodedImages::default();
    let mut solver = LayoutSolver::new();
    arena
        .capture_with_images(&mut solver, &elements, table_bytes, &mut images)
        .unwrap();
    assert_eq!(images.take_broken_lines().len(), 2);
    let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
    let solved = solver.solve(
        ClipRect::from_viewport(0, 0, 400, 400),
        &ScrollStates::default(),
        -1,
        -1,
        0,
        None,
        None,
        &mut DeterministicFonts::default(),
        &mut prims,
    );
    let sizes = (1..=6).map(|index| {
        let rect = solver.node_rect(index);
        [rect.w, rect.h]
    });
    let expected = [[6, 4], [12, 8], [12, 8], [6, 4], [0, 0], [20, 10]];
    assert_eq!(sizes.collect::<Vec<_>>(), expected);
    let images = filter_primitives(&prims[..solved.emitted_primitives], PRIM_KIND_IMAGE);
    let unplaced = GpuPrimitive::pack_kind_and_offset(PRIM_KIND_IMAGE, IMAGE_SLOT_NONE);
    assert!(images.iter().all(|image| image.kind_and_offset == unplaced));
    assert!(
        images
            .iter()
            .any(|image| image.bg_color == bg && image.size == [20.0, 10.0])
    );
    assert_eq!(read_image_dest(images[2]), [12, 8]);
    assert_eq!(solved.dropped_primitives, 0);
    let drawn = [[6, 4], [12, 8], [12, 8], [6, 4], [0, 0], [0, 0]];
    assert_eq!(solver.encoded_draws(), drawn);
}

// Catches a .rodata picture whose header is parsed again in a later frame, a broken .rodata picture parsed again, and a
// picture in the heap that keeps its size once its bytes change.
#[test]
fn a_rodata_picture_is_parsed_once_and_a_heap_picture_again_once_its_bytes_change() {
    let mut arena = TestArena::new();
    let rodata = arena.layout.rodata_offset;
    let heap = arena.layout.heap_offset;
    let broken = rodata + 512;
    let mut unknown = PNG.to_vec();
    unknown[0] = 0;
    arena.write_bytes(rodata, PNG);
    arena.write_bytes(heap, PNG);
    arena.write_bytes(broken, &unknown);
    let elements = [
        build_column_root(),
        build_encoded_picture(rodata, PNG),
        build_encoded_picture(heap, PNG),
        build_encoded_picture(broken, PNG),
    ];
    let mut images = EncodedImages::default();
    let mut solver = LayoutSolver::new();
    let mut solve_sizes = |arena: &mut TestArena| {
        arena
            .capture_with_images(&mut solver, &elements, 0, &mut images)
            .unwrap();
        solve_at(&mut solver, 400, 0);
        [1, 2, 3].map(|index| {
            let rect = solver.node_rect(index);
            [rect.w, rect.h]
        })
    };
    assert_eq!(solve_sizes(&mut arena), [[6, 4], [6, 4], [0, 0]]);
    let wider = with_png_size(7, 4);
    arena.write_bytes(rodata, &wider);
    arena.write_bytes(heap, &wider);
    arena.write_bytes(broken, PNG);
    assert_eq!(solve_sizes(&mut arena), [[6, 4], [7, 4], [0, 0]]);
}

// Catches a store that keeps the copies of the frames before and fails a frame under its limit, and one that takes a
// frame past its limit.
#[test]
fn the_store_drops_the_copies_a_frame_left_out_at_its_end_and_fails_a_frame_past_its_limit() {
    let mut arena = TestArena::new();
    let tail = 4 << 20;
    let start = arena.layout.frame_arena_offset + arena.layout.frame_arena_size - tail;
    let len = 7 << 19;
    let build_frame = |first: u32, count: u32| {
        let pictures = (first..first + count).map(|shorter| UiElement {
            parent_index: 0,
            layout_flags: PIXELS_LEAF,
            text_offset: start,
            text_len: len - shorter,
            ..UiElement::default()
        });
        iter::once(build_column_root()).chain(pictures).collect::<Vec<_>>()
    };
    let mut images = EncodedImages::default();
    let mut solver = LayoutSolver::new();
    for first in [0, 4] {
        let frame = build_frame(first, 4);
        let captured = arena.capture_with_images(&mut solver, &frame, tail, &mut images);
        assert_eq!(captured, Ok(()));
    }
    let past_the_limit = build_frame(8, 5);
    assert_eq!(
        arena.capture_with_images(&mut solver, &past_the_limit, tail, &mut images),
        Err(LayoutError::EncodedImageOverflow)
    );
}

// Catches a list of encoded pictures that takes the sizes of their headers in a later frame, which would move every row
// below the first once they come.
#[test]
fn a_list_of_1000_encoded_pictures_has_its_final_layout_on_the_first_frame() {
    let mut arena = TestArena::new();
    let EncodedFiles { starts, .. } = write_encoded_files(&mut arena);
    let pictures = (0..1000).map(|row| {
        let file = row % FILES.len();
        let picture = build_encoded_picture(starts[file], FILES[file]);
        let width = if row % 2 == 0 { 0 } else { 12 };
        UiElement { width, ..picture }
    });
    let elements: Vec<_> = iter::once(build_column_root()).chain(pictures).collect();
    let mut solver = LayoutSolver::new();
    arena.capture(&mut solver, &elements, 0).unwrap();
    solve_at(&mut solver, 400, 0);
    let mut y = 0;
    for row in 0..1000 {
        let rect = solver.node_rect(row + 1);
        let size = if row % 2 == 0 { [6, 4] } else { [12, 8] };
        assert_eq!([rect.y, rect.w, rect.h], [y, size[0], size[1]]);
        y += size[1];
    }
}

// Catches a scroll container grown past one size of what shows of it, a list under a parent that clips without
// scrolling whose growth the parent cuts back, a closed container whose pictures count, a margin picture at another drawn
// size than a drawn one of its box, and a margin out of the order of its distance.
#[test]
fn the_decode_margin_holds_the_pictures_within_one_size_of_their_scroll_container_nearest_first() {
    let mut arena = TestArena::new();
    let heap = arena.layout.heap_offset;
    let container = |id: u64, parent_index: u32, height: u16, flags: u32| UiElement {
        id,
        parent_index,
        layout_flags: CONTAINER_COL | flags,
        width: 40,
        height,
        ..UiElement::default()
    };
    let picture = |index: u32, parent_index: u32| UiElement {
        parent_index,
        width: 40,
        height: 40,
        ..build_encoded_picture(heap + index * 512, PNG)
    };
    let mut elements = vec![build_column_root(), container(1, 0, 100, LAYOUT_SCROLL_Y)];
    elements.extend((0..6).map(|index| picture(index, 1)));
    elements.push(container(2, 0, 0, LAYOUT_SCROLL_Y));
    elements.push(picture(6, 8));
    elements.push(container(0, 0, 30, 0));
    elements.push(container(3, 10, 100, LAYOUT_SCROLL_Y));
    elements.extend((7..9).map(|index| picture(index, 11)));
    elements.push(container(4, 0, 40, LAYOUT_SCROLL_Y));
    elements.extend((9..11).map(|index| picture(index, 14)));
    for index in 0..11 {
        arena.write_bytes(heap + index * 512, PNG);
    }
    let mut solver = LayoutSolver::new();
    let mut images = EncodedImages::default();
    arena
        .capture_with_images(&mut solver, &elements, 0, &mut images)
        .unwrap();
    let mut primitives = vec![GpuPrimitive::default(); 64];
    solver.solve(
        ClipRect::from_viewport(0, 0, 400, 300),
        &ScrollStates::default(),
        -1,
        -1,
        0,
        None,
        None,
        &mut DeterministicFonts::default(),
        &mut primitives,
    );
    let margin = solver.margin_pictures();
    let found: Vec<_> = (margin.iter())
        .map(|margin| [margin.picture, margin.distance as u32])
        .collect();
    assert_eq!(found, [[10, 0], [8, 10], [3, 20], [4, 60]]);
    assert!(margin.iter().all(|margin| margin.drawn == solver.encoded_draws()[0]));
}

// Catches a carousel whose growth on x the page cuts back to its box because the page scrolls only on y, and a margin
// that reaches the slide two widths away.
#[test]
fn the_decode_margin_of_a_carousel_in_a_page_holds_its_next_slide_and_leaves_the_one_after() {
    let mut arena = TestArena::new();
    let heap = arena.layout.heap_offset;
    for index in 0..3 {
        arena.write_bytes(heap + index * 512, PNG);
    }
    let carousel = UiElement {
        id: 1,
        parent_index: 0,
        layout_flags: CONTAINER_ROW | LAYOUT_SCROLL_X,
        width: 400,
        height: 100,
        ..UiElement::default()
    };
    let slides = (0..3).map(|index| UiElement {
        parent_index: 1,
        width: 400,
        height: 100,
        ..build_encoded_picture(heap + index * 512, PNG)
    });
    let page = UiElement {
        layout_flags: CONTAINER_COL | LAYOUT_SCROLL_Y,
        ..build_column_root()
    };
    let elements: Vec<_> = [page, carousel].into_iter().chain(slides).collect();
    assert_eq!(solve_margin(&mut arena, &elements, 3), [[1, 0]]);
}

// Catches a picture the margin reads at the first element that shows it, which leaves out a picture whose first element
// lies outside every clip while another lies in the margin, and a picture that enters the margin once per element.
#[test]
fn the_decode_margin_holds_a_picture_that_several_elements_show_at_the_nearest_of_them() {
    let mut arena = TestArena::new();
    let heap = arena.layout.heap_offset;
    for index in 0..3 {
        arena.write_bytes(heap + index * 512, PNG);
    }
    let shown = |index: u32, parent_index: u32| UiElement {
        parent_index,
        width: 400,
        height: 50,
        ..build_encoded_picture(heap + index * 512, PNG)
    };
    let closed = UiElement {
        parent_index: 0,
        layout_flags: CONTAINER_COL,
        width: 400,
        height: 50,
        ..UiElement::default()
    };
    let spacer = UiElement {
        parent_index: 1,
        width: 400,
        height: 400,
        ..UiElement::default()
    };
    let list = UiElement {
        id: 2,
        parent_index: 0,
        layout_flags: CONTAINER_COL | LAYOUT_SCROLL_Y,
        width: 400,
        height: 100,
        ..UiElement::default()
    };
    let elements = [
        build_column_root(),
        closed,
        spacer,
        shown(0, 1),
        list,
        shown(1, 4),
        shown(2, 4),
        shown(0, 4),
        shown(0, 4),
    ];
    assert_eq!(solve_margin(&mut arena, &elements, 3), [[0, 0]]);
}

// Catches a list in a shell that clips without scrolling, whose growth the shell cuts back to its box, and a margin that
// reaches past one height of the list.
#[test]
fn the_decode_margin_of_a_list_in_a_fixed_shell_holds_the_rows_within_one_height_below_it() {
    let mut arena = TestArena::new();
    let heap = arena.layout.heap_offset;
    for index in 0..5 {
        arena.write_bytes(heap + index * 512, PNG);
    }
    let shell = UiElement {
        parent_index: 0,
        layout_flags: CONTAINER_COL,
        width: 400,
        height: 100,
        ..UiElement::default()
    };
    let list = UiElement {
        id: 2,
        parent_index: 1,
        layout_flags: CONTAINER_COL | LAYOUT_SCROLL_Y,
        width: 400,
        height: 100,
        ..UiElement::default()
    };
    let rows = (0..5).map(|index| UiElement {
        parent_index: 2,
        width: 400,
        height: 50,
        ..build_encoded_picture(heap + index * 512, PNG)
    });
    let elements: Vec<_> = [build_column_root(), shell, list].into_iter().chain(rows).collect();
    assert_eq!(solve_margin(&mut arena, &elements, 5), [[2, 0], [3, 50]]);
}

// Catches a margin that reaches a scroll container five screens below the page.
#[test]
fn the_decode_margin_leaves_out_a_container_five_screens_below() {
    let mut arena = TestArena::new();
    let heap = arena.layout.heap_offset;
    for index in 0..2 {
        arena.write_bytes(heap + index * 512, PNG);
    }
    let page = UiElement {
        layout_flags: CONTAINER_COL | LAYOUT_SCROLL_Y,
        ..build_column_root()
    };
    let spacer = UiElement {
        parent_index: 0,
        width: 400,
        height: 5 * 300,
        ..UiElement::default()
    };
    let container = UiElement {
        id: 3,
        parent_index: 0,
        layout_flags: CONTAINER_COL | LAYOUT_SCROLL_Y,
        width: 400,
        height: 100,
        ..UiElement::default()
    };
    let pictures = (0..2).map(|index| UiElement {
        parent_index: 2,
        width: 400,
        height: 50,
        ..build_encoded_picture(heap + index * 512, PNG)
    });
    let elements: Vec<_> = [page, spacer, container].into_iter().chain(pictures).collect();
    assert!(solve_margin(&mut arena, &elements, 2).is_empty());
}

// Catches a margin pass that walks every ancestor of every picture, which a deep chain of containers turns into a solve
// that grows with the square of the frame, a clip of a deep chain that loses its rows, a walk that computes the clip of
// an ancestor once per picture, and a solve after a scroll of the list that keeps the clips of the solve before.
#[test]
fn the_decode_margin_of_10000_pictures_under_10000_nested_containers_holds_the_rows_below_the_list() {
    let count = 10_000;
    let len = PNG.len() as u32;
    let mut arena = TestArena::with_rodata_size(count * len);
    let rodata = arena.layout.rodata_offset;
    for index in 0..count {
        arena.write_bytes(rodata + index * len, PNG);
    }
    let nested = (1..count).map(|index| UiElement {
        parent_index: index - 1,
        layout_flags: CONTAINER_COL,
        width: 400,
        ..UiElement::default()
    });
    let list = UiElement {
        id: 4,
        parent_index: count - 1,
        layout_flags: CONTAINER_COL | LAYOUT_SCROLL_Y,
        width: 400,
        height: 100,
        ..UiElement::default()
    };
    let rows = (0..count).map(|index| UiElement {
        parent_index: count,
        width: 400,
        height: 10,
        ..build_encoded_picture(rodata + index * len, PNG)
    });
    let elements: Vec<_> = iter::once(build_column_root())
        .chain(nested)
        .chain([list])
        .chain(rows)
        .collect();
    let mut solver = solve_in_view(&mut arena, &elements, count as usize);
    let expected: Vec<_> = (10..20).map(|row| [row, (row - 10) * 10]).collect();
    assert_eq!(read_margin(&solver), expected);
    assert_eq!(solver.margin_clip_count, count as usize + 1);
    solve_in_view_at(&mut solver, &ScrollStates::with_offset(4, VERTICAL, 50));
    let above = (0..5).map(|row| [row, (4 - row) * 10]);
    let mut expected: Vec<_> = above.chain((15..25).map(|row| [row, (row - 15) * 10])).collect();
    expected.sort_unstable_by_key(|&[row, distance]| (distance, row));
    assert_eq!(read_margin(&solver), expected);
    assert_eq!(solver.margin_clip_count, count as usize + 1);
}

// Catches a margin pass that computes the clip of every element before the last picture the solve left out, so a page
// with one picture below the fold pays one step per element of the page in every solve, and a solve after a scroll of
// the page that keeps the clips of the solve before, which leaves the picture out of the margin it reached.
#[test]
fn the_decode_margin_of_one_picture_below_5000_elements_computes_the_clips_of_its_ancestors() {
    let count = 5_000;
    let mut arena = TestArena::new();
    let heap = arena.layout.heap_offset;
    arena.write_bytes(heap, PNG);
    let rows = (0..count).map(|_| UiElement {
        parent_index: 0,
        width: 400,
        height: 10,
        ..UiElement::default()
    });
    let containers = [0, count + 1].map(|parent_index| UiElement {
        parent_index,
        layout_flags: CONTAINER_COL,
        width: 400,
        ..UiElement::default()
    });
    let picture = UiElement {
        parent_index: count + 2,
        width: 400,
        height: 50,
        ..build_encoded_picture(heap, PNG)
    };
    let mut elements: Vec<_> = iter::once(build_column_root())
        .chain(rows)
        .chain(containers)
        .chain([picture])
        .collect();
    let page = UiElement {
        id: PAGE_ID,
        layout_flags: CONTAINER_COL | LAYOUT_SCROLL_Y,
        ..build_column_root()
    };
    elements[0] = page;
    let mut solver = solve_in_view(&mut arena, &elements, 1);
    assert!(read_margin(&solver).is_empty());
    assert_eq!(solver.margin_clip_count, 3);
    solve_in_view_at(
        &mut solver,
        &ScrollStates::with_offset(PAGE_ID, VERTICAL, 10 * count as i32 - 400),
    );
    assert_eq!(read_margin(&solver), [[0, 100]]);
    assert_eq!(solver.margin_clip_count, 3);
}

// Catches a guest bit on a picture without a record that the visit hides from the walk, a walk that blames a picture
// for the bit of the Host, and a picture of the host sink without a record that does not get the bit.
#[test]
fn a_picture_without_a_record_takes_the_host_sizing_bit_and_a_guest_one_fails_the_frame() {
    let mut arena = TestArena::new();
    let EncodedFiles { starts, .. } = write_encoded_files(&mut arena);
    let picture = build_encoded_picture(starts[0], FILES[0]);
    let mut solver = LayoutSolver::new();
    let flagged = UiElement {
        layout_flags: PIXELS_LEAF | LAYOUT_HOST_SIZED,
        ..picture
    };
    assert_eq!(
        arena.capture(&mut solver, &[build_column_root(), flagged], 0),
        Err(LayoutError::UnsupportedLayoutFlags {
            index: 1,
            flags: PIXELS_LEAF | LAYOUT_HOST_SIZED,
        })
    );
    let unsupported = UiElement {
        parent_index: 0,
        layout_flags: LAYOUT_HOST_VIRTUAL,
        ..UiElement::default()
    };
    assert_eq!(
        arena.capture(&mut solver, &[build_column_root(), picture, unsupported], 0),
        Err(LayoutError::UnsupportedLayoutFlags {
            index: 2,
            flags: LAYOUT_HOST_VIRTUAL,
        })
    );
    arena.capture(&mut solver, &[build_column_root(), picture], 0).unwrap();
    assert_ne!(solver.elements()[1].layout_flags & LAYOUT_HOST_SIZED, 0);
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new(), |ui| ui.image_bytes(Style::new(), PNG, ""));
    let host_picture = solver.elements()[1];
    assert_eq!(host_picture.ext_index, 0);
    assert_ne!(host_picture.layout_flags & LAYOUT_HOST_SIZED, 0);
}

// Catches a guest bit on a picture whose visit failed before the Host set its own, which the walk took for the Host's,
// so the first error came from the visit or left the bit out of its flags.
#[test]
fn a_picture_whose_visit_failed_keeps_the_guest_sizing_bit_in_the_first_error() {
    let mut arena = TestArena::new();
    let EncodedFiles { starts, .. } = write_encoded_files(&mut arena);
    let flagged = UiElement {
        layout_flags: PIXELS_LEAF | LAYOUT_HOST_SIZED,
        ..build_encoded_picture(starts[0], FILES[0])
    };
    let scrolled = PIXELS_LEAF | LAYOUT_HOST_SIZED | LAYOUT_SCROLL_Y;
    let cases = [
        (
            UiElement {
                ext_index: 1,
                ..flagged
            },
            LayoutError::UnsupportedLayoutFlags {
                index: 1,
                flags: PIXELS_LEAF | LAYOUT_HOST_SIZED,
            },
        ),
        (
            UiElement {
                layout_flags: scrolled,
                ..flagged
            },
            LayoutError::UnsupportedLayoutFlags {
                index: 1,
                flags: scrolled,
            },
        ),
    ];
    let mut solver = LayoutSolver::new();
    let (pictures, errors): (Vec<_>, Vec<_>) = cases.into_iter().unzip();
    let captured: Vec<_> = (pictures.into_iter())
        .map(|picture| arena.capture(&mut solver, &[build_column_root(), picture], 0))
        .collect();
    assert_eq!(captured, errors.into_iter().map(Err).collect::<Vec<_>>());
}

// Catches a picture of 0 bytes whose offset is checked, which fails the whole pane for the dangling pointer of an empty
// slice, one that counts as broken, and one that the solve or the placement takes for a picture to decode or to upload.
#[test]
fn a_picture_of_0_bytes_lays_out_at_0_by_0_without_a_check_of_its_offset() {
    let mut arena = TestArena::new();
    let mut images = EncodedImages::default();
    let mut solver = LayoutSolver::new();
    let elements = [build_column_root(), build_encoded_picture(1, &[])];
    (arena)
        .capture_with_images(&mut solver, &elements, 0, &mut images)
        .unwrap();
    assert_eq!(solver.encoded_pictures()[0].size_word, 0);
    assert!(images.take_broken_lines().is_empty());
    let mut primitives = vec![GpuPrimitive::default(); 16];
    solver.solve(
        ClipRect::from_viewport(0, 0, 400, 300),
        &ScrollStates::default(),
        -1,
        -1,
        0,
        None,
        None,
        &mut DeterministicFonts::default(),
        &mut primitives,
    );
    let rect = solver.node_rect(1);
    assert_eq!([rect.w, rect.h], [0, 0]);
    assert!(solver.margin_pictures().is_empty());
    let mut image_decodes = ImageDecodes::default();
    let mut table = ImageTable::new(64, 4096, MAX_KEPT_BYTES);
    table.start_frame(1);
    image_decodes.place(&solver, 1, &mut table, &mut primitives);
    image_decodes.stage(&solver, &mut table, &mut [0; 64], &mut primitives);
    assert!(image_decodes.requests().is_empty() && image_decodes.margin_requests().is_empty());
    assert_eq!(table.count_view_images(1), 0);
}

// Catches a slice outside the memory of the guest that fails as an overflow of the bytes a View holds, where every other
// slice of Pass 0 fails as out of bounds first.
#[test]
fn a_picture_outside_the_memory_of_the_guest_fails_out_of_bounds_past_the_bytes_a_view_holds() {
    let mut arena = TestArena::new();
    let offset = u32::MAX - 64;
    let len = 20 << 20;
    let outside = UiElement {
        text_len: len,
        ..build_encoded_picture(offset, &[])
    };
    let mut solver = LayoutSolver::new();
    assert_eq!(
        arena.capture(&mut solver, &[build_column_root(), outside], 0),
        Err(LayoutError::EncodedImageOutOfBounds { index: 1, offset, len })
    );
}

// Catches a failed Pass 0 that leaves the copies and the inline levels of its pictures in a View that stays failed, and a copy that leaves while its images stay in the table.
#[test]
fn a_failed_pass_0_drops_the_pictures_it_read() {
    let mut arena = TestArena::new();
    let rodata = arena.layout.rodata_offset;
    let heap = arena.layout.heap_offset;
    let unknown = b"not an image";
    arena.write_bytes(rodata, PNG);
    arena.write_bytes(heap, unknown);
    let mut images = EncodedImages::default();
    let mut solver = LayoutSolver::new();
    let broken = [build_column_root(), build_encoded_picture(heap, unknown)];
    (arena)
        .capture_with_images(&mut solver, &broken, 0, &mut images)
        .unwrap();
    assert_eq!(images.take_broken_lines().len(), 1);
    let orphan = UiElement {
        parent_index: 5,
        ..UiElement::default()
    };
    let failed = [build_column_root(), build_encoded_picture(rodata, PNG), orphan];
    let captured = arena.capture_with_images(&mut solver, &failed, 0, &mut images);
    assert!(captured.is_err());
    assert!(images.take_inline_levels().is_empty());
    let dead = images.take_dead_generations();
    assert_eq!(
        dead.iter().map(|dead| dead.entry).collect::<Vec<_>>(),
        [[heap, unknown.len() as u32]]
    );
}

// Catches a path slot whose file is not here that a fetch leaves out, a box without area that misses the view, a far slot
// fetched ahead of a near one, a fetch that stops inside the half view past the margin, and a drawn slot whose fetch stops.
#[test]
fn pending_path_slots_are_wanted_nearest_first_and_kept_up_to_half_a_view_past_the_margin() {
    let mut arena = TestArena::new();
    let rodata = arena.layout.rodata_offset;
    let paths: Vec<String> = (0..30).map(|index| format!("/p{index:02}")).collect();
    arena.write_bytes(rodata, b"/u");
    arena.write_bytes(rodata + 2, paths.concat().as_bytes());
    let table_bytes = arena.write_ext_table(&PATH_RECORD);
    let root = UiElement {
        id: 1,
        layout_flags: CONTAINER_COL | LAYOUT_SCROLL_Y,
        ..build_column_root()
    };
    let rows = (0..30).map(|index| UiElement {
        width: 40,
        height: 20,
        ..build_path_picture(rodata + 2 + index * 4, paths[index as usize].as_bytes())
    });
    let elements: Vec<_> = [root, build_path_picture(rodata, b"/u")]
        .into_iter()
        .chain(rows)
        .collect();
    let mut solver = LayoutSolver::new();
    arena.capture(&mut solver, &elements, table_bytes).unwrap();
    let mut generation = 1 << 63;
    let drawn_size = 40 | 20 << 16;
    solver.bind_path_pictures(|path| {
        generation += 1;
        let size_word = if path == Ok("/p01") { drawn_size } else { 0 };
        let id = EncodedId {
            entry: [0; 2],
            generation,
        };
        (id, size_word)
    });
    let solve_at_scroll = |solver: &mut LayoutSolver, scroll_y: i32| {
        solver.solve(
            ClipRect::from_viewport(0, 0, 40, 100),
            &scroll_root(solver, scroll_y),
            -1,
            -1,
            0,
            None,
            None,
            &mut DeterministicFonts::default(),
            &mut vec![GpuPrimitive::default(); 128],
        );
        let wanted: Vec<_> = (solver.wanted_path_slots().iter())
            .map(|wanted| wanted.picture)
            .collect();
        (wanted, solver.kept_path_slots().to_vec())
    };
    let (wanted, kept) = solve_at_scroll(&mut solver, 0);
    assert_eq!(wanted, [0, 1, 3, 4, 5, 6, 7, 8, 9, 10]);
    assert_eq!(kept, (0..=13).collect::<Vec<u32>>());
    let (wanted, kept) = solve_at_scroll(&mut solver, 300);
    let nearest_first = [15, 16, 17, 18, 19, 20, 21, 14, 22, 13, 23, 12, 24, 11, 25];
    assert_eq!(wanted, nearest_first);
    assert_eq!(kept, (8..=28).collect::<Vec<u32>>());
}

// Catches a pending path slot in an open top layer below its anchor that takes the clip of the anchor, so it does not fetch.
#[test]
fn a_pending_path_slot_in_an_open_top_layer_below_its_anchor_is_wanted() {
    let mut arena = TestArena::new();
    let rodata = arena.layout.rodata_offset;
    arena.write_bytes(rodata, b"/a");
    let anchor = UiElement {
        parent_index: 0,
        width: 100,
        height: 20,
        ..UiElement::default()
    };
    let layer = UiElement {
        id: MENU_PANEL,
        parent_index: 1,
        layout_flags: CONTAINER_COL | PLACEMENT_TOP_LAYER << PLACEMENT_SHIFT,
        width: 100,
        height: 60,
        ..UiElement::default()
    };
    let picture = UiElement {
        parent_index: 2,
        width: 40,
        height: 20,
        ..build_path_picture(rodata, b"/a")
    };
    let elements = [build_column_root(), anchor, layer, picture];
    let mut solver = capture_pending_paths(&mut arena, &elements);
    assert_eq!(read_wanted_paths(&mut solver), [0]);
    assert!(solver.node_rect(3).y >= 20);
}

// Catches a pending path slot in a hover layer whose tooltip is not shown that takes the clip of the anchor it sits on, so
// it fetches a picture the user does not see.
#[test]
fn a_pending_path_slot_in_a_hover_layer_is_wanted_only_while_its_tooltip_shows() {
    let mut arena = TestArena::new();
    let rodata = arena.layout.rodata_offset;
    arena.write_bytes(rodata, b"/a");
    let anchor = UiElement {
        id: CARD,
        parent_index: 0,
        width: 100,
        height: 20,
        a11y_flags: A11Y_TAKES_POINTER,
        ..UiElement::default()
    };
    let layer = UiElement {
        parent_index: 1,
        layout_flags: CONTAINER_COL | PLACEMENT_TOP_LAYER_HOVER << PLACEMENT_SHIFT,
        width: 100,
        height: 60,
        ..UiElement::default()
    };
    let picture = UiElement {
        parent_index: 2,
        width: 40,
        height: 20,
        ..build_path_picture(rodata, b"/a")
    };
    let elements = [build_column_root(), anchor, layer, picture];
    let mut solver = capture_pending_paths(&mut arena, &elements);
    assert!(read_wanted_paths(&mut solver).is_empty());
    solver.set_shown_tooltip(Some(TooltipTrigger {
        index: 1,
        id: CARD,
        is_cut_text: false,
        line: 0,
    }));
    assert_eq!(read_wanted_paths(&mut solver), [0]);
}

// Catches a pending path slot that a compaction hid, which sits at 0 by 0 on the origin of its parent and fetches by that
// point a picture the user does not see.
#[test]
fn a_pending_path_slot_a_compaction_hid_is_not_wanted() {
    let mut arena = TestArena::new();
    let rodata = arena.layout.rodata_offset;
    arena.write_bytes(rodata, b"/a");
    let row = UiElement {
        layout_flags: CONTAINER_ROW,
        ..build_column_root()
    };
    let wide = UiElement {
        parent_index: 0,
        width: 380,
        height: 20,
        ..UiElement::default()
    };
    let picture = build_path_picture(rodata, b"/a");
    let optional = UiElement {
        layout_flags: picture.layout_flags | LAYOUT_OPTIONAL,
        width: 50,
        height: 20,
        ..picture
    };
    let mut solver = capture_pending_paths(&mut arena, &[row, wide, optional]);
    assert!(read_wanted_paths(&mut solver).is_empty());
    assert!(solver.node_clip(2).is_empty());
}

// Catches a pending path slot of 0 by 0 inside a wrapper that fits it, whose box without area leaves an empty clip, so the
// picture does not fetch and the wrapper keeps its size of 0.
#[test]
fn a_pending_path_slot_in_a_wrapper_that_fits_it_is_wanted() {
    let mut arena = TestArena::new();
    let rodata = arena.layout.rodata_offset;
    arena.write_bytes(rodata, b"/a");
    let row = UiElement {
        layout_flags: CONTAINER_ROW,
        ..build_column_root()
    };
    let wrapper = UiElement {
        parent_index: 0,
        layout_flags: CONTAINER_ROW,
        ..UiElement::default()
    };
    let picture = UiElement {
        parent_index: 1,
        ..build_path_picture(rodata, b"/a")
    };
    let mut solver = capture_pending_paths(&mut arena, &[row, wrapper, picture]);
    assert_eq!(read_wanted_paths(&mut solver), [0]);
    let NodeRect { w, h, .. } = solver.node_rect(1);
    assert_eq!([w, h], [0, 0]);
}

// Catches leaves of one path that take a slot each, and a second copy of a path left in the text of the frame.
#[test]
fn the_leaves_of_one_path_share_one_slot() {
    let mut arena = TestArena::new();
    let rodata = arena.layout.rodata_offset;
    let heap = arena.layout.heap_offset;
    arena.write_bytes(rodata, b"/a.png/b.png");
    arena.write_bytes(heap, b"/a.png");
    let table_bytes = arena.write_ext_table(&PATH_RECORD);
    let elements = [
        build_column_root(),
        build_encoded_picture(1, &[]),
        build_path_picture(rodata, b"/a.png"),
        build_path_picture(heap, b"/a.png"),
        build_path_picture(rodata, b"/a.png"),
        build_path_picture(rodata + 6, b"/b.png"),
    ];
    let mut solver = LayoutSolver::new();
    arena.capture(&mut solver, &elements, table_bytes).unwrap();
    let paths: Vec<_> = solver.path_pictures().collect();
    assert_eq!(paths, [(1, Ok("/a.png")), (2, Ok("/b.png"))]);
    assert_eq!(solver.frame.text_scratch, "/a.png/b.png");
    let slots = (2..6).map(|index| solver.frame.snap_text_offsets[index]);
    assert_eq!(slots.collect::<Vec<_>>(), [1, 1, 1, 2]);
}

// Catches refused paths that fail the frame, which stops the View for everyone who sees a name a server hands out,
// refused paths of one kind that take a slot each, the bytes of a path that is not UTF-8 left in the text, and a path
// past `MAX_ROUTE_BYTES` outside the memory of the guest that takes a slot.
#[test]
fn refused_paths_share_one_broken_slot_per_kind_without_failing_the_frame() {
    let mut arena = TestArena::new();
    let rodata = arena.layout.rodata_offset;
    let heap = arena.layout.heap_offset;
    let too_long = vec![b'/'; MAX_ROUTE_BYTES + 2];
    arena.write_bytes(heap, &too_long);
    arena.write_bytes(rodata, b"/\xFF.png");
    let table_bytes = arena.write_ext_table(&PATH_RECORD);
    let empties = (1..=64).map(|offset| build_path_picture(offset, b""));
    let elements: Vec<_> = iter::once(build_column_root())
        .chain(empties)
        .chain([
            build_path_picture(heap, &too_long[1..]),
            build_path_picture(heap + 1, &too_long[1..]),
            build_path_picture(rodata, b"/\xFF.png"),
            build_path_picture(rodata + 1, b"\xFF.png"),
        ])
        .collect();
    let mut solver = LayoutSolver::new();
    arena.capture(&mut solver, &elements, table_bytes).unwrap();
    let paths: Vec<_> = solver.path_pictures().collect();
    let refused = [
        (0, Err(TargetError::Empty)),
        (1, Err(TargetError::TooLong)),
        (2, Err(TargetError::NotUtf8)),
    ];
    assert_eq!(paths, refused);
    let slots = (1..elements.len()).map(|index| solver.frame.snap_text_offsets[index]);
    let shared: Vec<_> = iter::repeat_n(0, 64).chain([1, 1, 2, 2]).collect();
    assert_eq!(slots.collect::<Vec<_>>(), shared);
    assert!(solver.frame.text_scratch.is_empty());
    let offset = u32::MAX - 64;
    let outside = [build_column_root(), build_path_picture(offset, &too_long)];
    assert_eq!(
        arena.capture(&mut solver, &outside, table_bytes),
        Err(LayoutError::EncodedImageOutOfBounds {
            index: 1,
            offset,
            len: too_long.len() as u32
        })
    );
}

// Catches copies of paths that leave the text again without a count, which let a frame copy a path of 4 KiB for each
// leaf past `MAX_TEXT_BYTES`, and leaves of one path at one offset that copy its bytes each.
#[test]
fn copies_of_paths_that_leave_the_text_count_against_the_text_of_a_frame() {
    let len = MAX_ROUTE_BYTES as u32;
    let leaves = (MAX_TEXT_BYTES / MAX_ROUTE_BYTES) as u32 + 1;
    let path_bytes = leaves + len;
    let mut arena = TestArena::new();
    let table_bytes = arena.write_ext_table(&PATH_RECORD);
    let frame_end = arena.layout.frame_arena_offset + arena.layout.frame_arena_size;
    let start = frame_end - table_bytes - path_bytes;
    let build_frame = |step: u32| -> Vec<_> {
        let pictures = (0..leaves).map(|leaf| UiElement {
            text_len: len,
            ..build_path_picture(start + leaf * step, &[])
        });
        iter::once(build_column_root()).chain(pictures).collect()
    };
    let frame_bytes = table_bytes + path_bytes;
    let mut solver = LayoutSolver::new();
    for byte in [0xFF, b'/'] {
        arena.write_bytes(start, &vec![byte; path_bytes as usize]);
        assert_eq!(
            arena.capture(&mut solver, &build_frame(1), frame_bytes),
            Err(LayoutError::TextScratchOverflow)
        );
    }
    arena.capture(&mut solver, &build_frame(0), frame_bytes).unwrap();
    assert_eq!(solver.path_pictures().count(), 1);
    assert_eq!(solver.frame.text_scratch.len(), MAX_ROUTE_BYTES);
}

// Catches the paths of a failed frame kept for the Host to fetch, and a frame that reads the path of the frame before in
// place of the bytes at its offset now.
#[test]
fn a_failed_frame_keeps_no_path_and_the_next_frame_reads_its_paths_again() {
    let mut arena = TestArena::new();
    let heap = arena.layout.heap_offset;
    arena.write_bytes(heap, b"/a.png");
    let table_bytes = arena.write_ext_table(&PATH_RECORD);
    let offset = u32::MAX - 64;
    let failed = [
        build_column_root(),
        build_path_picture(heap, b"/a.png"),
        build_path_picture(offset, b"/b.png"),
    ];
    let mut solver = LayoutSolver::new();
    assert_eq!(
        arena.capture(&mut solver, &failed, table_bytes),
        Err(LayoutError::EncodedImageOutOfBounds {
            index: 2,
            offset,
            len: 6
        })
    );
    assert_eq!(solver.path_pictures().count(), 0);
    let frame = [build_column_root(), build_path_picture(heap, b"/a.png")];
    arena.capture(&mut solver, &frame, table_bytes).unwrap();
    arena.write_bytes(heap, b"/b.png");
    arena.capture(&mut solver, &frame, table_bytes).unwrap();
    let paths: Vec<_> = solver.path_pictures().collect();
    assert_eq!(paths, [(0, Ok("/b.png"))]);
}

// Catches `image_bytes` that writes a record for a style without an image field, a baked fit that writes one record per
// picture, and a picture that keeps the leaf kind or the role of its style.
#[test]
fn image_bytes_does_not_write_a_record_for_a_plain_style_and_writes_one_for_a_baked_fit() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    let covered = ui.bake(Style::new().fit_cover());
    ui.container(Style::new(), |ui| {
        ui.image_bytes(Style::new(), PNG, "");
        ui.image_bytes(Style::new().w(40), PNG, "");
        ui.image_bytes(covered, PNG, "");
        ui.image_bytes(covered.h(8), PNG, "");
    });
    let elements = solver.elements();
    assert_eq!([1, 2].map(|index| elements[index].ext_index), [0, 0]);
    assert_eq!(elements[3].ext_index, elements[4].ext_index);
    assert_eq!(read_record(&solver, 3), [EXT_IMAGE, 0, IMAGE_FIT_COVER, 0, 0]);
    let is_picture =
        |element: &UiElement| (element.layout_flags & LEAF_KIND_MASK) == PIXELS_LEAF && element.role == ROLE_IMAGE;
    assert!(elements[1..].iter().all(is_picture));
}

// Catches `image_path` that writes a picture of bytes, a source a baked fit drops, a second picture of one style that
// takes another record, the record of the style before kept for another style, and a leaf that misses its path.
#[test]
fn image_path_writes_its_source_into_the_image_block_and_points_the_leaf_at_the_path() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    let covered = ui.bake(Style::new().fit_cover());
    ui.container(Style::new(), |ui| {
        ui.image_path(Style::new(), "/a.png", "");
        ui.image_path(covered, ("/photos/", 7, ".webp"), "");
        ui.image_path(covered, "/c.png", "");
        ui.image_path(Style::new().w(40), "/a.png", "");
        ui.image_path(Style::new().fit_cover(), "/b.png", "");
    });
    let source = IMAGE_SOURCE_PATH << IMAGE_SOURCE_SHIFT;
    let plain = [EXT_IMAGE, 0, source, 0, 0];
    let cover = [EXT_IMAGE, 0, IMAGE_FIT_COVER | source, 0, 0];
    let records = [1, 2, 3, 4, 5].map(|index| read_record(&solver, index));
    let expected = [&plain[..], &cover[..], &cover[..], &plain[..], &cover[..]];
    assert_eq!(records, expected);
    let elements = solver.elements();
    let paths = [1, 2, 3, 4, 5].map(|index| {
        let start = elements[index].text_offset as usize;
        &solver.frame.text_scratch[start..start + elements[index].text_len as usize]
    });
    let expected = ["/a.png", "/photos/7.webp", "/c.png", "/a.png", "/b.png"];
    assert_eq!(paths, expected);
    let is_picture =
        |element: &UiElement| (element.layout_flags & LEAF_KIND_MASK) == PIXELS_LEAF && element.role == ROLE_IMAGE;
    assert!(elements[1..].iter().all(is_picture));
}

// Catches `image_path_sized` writing its size without the path source, which reads the path as pixels, losing the fit of
// a baked style, or writing a size with one side 0, which fails the frame on a row of a server without a height.
#[test]
fn image_path_sized_writes_its_size_and_the_path_source_into_the_image_block() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    let covered = ui.bake(Style::new().fit_cover());
    ui.container(Style::new(), |ui| {
        ui.image_path_sized(Style::new(), "/a.png", 120, 80, "");
        ui.image_path_sized(covered, "/b.png", 30, 20, "");
        ui.image_path_sized(Style::new(), "/c.png", 120, 0, "");
    });
    let source = IMAGE_SOURCE_PATH << IMAGE_SOURCE_SHIFT;
    let plain = [EXT_IMAGE, 120 | 80 << 16, source, 0, 0];
    let cover = [EXT_IMAGE, 30 | 20 << 16, IMAGE_FIT_COVER | source, 0, 0];
    let without_size = [EXT_IMAGE, 0, source, 0, 0];
    let records = [1, 2, 3].map(|index| read_record(&solver, index));
    assert_eq!(records, [&plain[..], &cover[..], &without_size[..]]);
}

// Catches the copies of .rodata pictures kept or counted against the bytes a View holds, which fails a page of photos far
// below the screen as soon as one picture outside .rodata needs a copy, and copies outside .rodata that pass that limit.
#[test]
fn pictures_in_rodata_past_the_bytes_a_view_holds_pass_and_copies_outside_rodata_past_them_fail() {
    let picture_bytes = 13 << 19;
    let copy_bytes = 7 << 19;
    let tail = 4 << 20;
    let mut arena = TestArena::with_rodata_size(2 * picture_bytes);
    let rodata = arena.layout.rodata_offset;
    let start = arena.layout.frame_arena_offset + arena.layout.frame_arena_size - tail;
    for offset in [rodata, rodata + picture_bytes, start] {
        arena.write_bytes(offset, PNG);
    }
    let in_rodata = (0..2).map(|index| UiElement {
        text_len: picture_bytes,
        ..build_encoded_picture(rodata + index * picture_bytes, PNG)
    });
    let copies = |count| {
        (0..count).map(move |shorter| UiElement {
            text_len: copy_bytes - shorter,
            ..build_encoded_picture(start, PNG)
        })
    };
    let frame: Vec<_> = iter::once(build_column_root())
        .chain(in_rodata)
        .chain(copies(2))
        .collect();
    assert!((2 * picture_bytes + 2 * copy_bytes) as usize > MAX_ENCODED_BYTES);
    let mut images = EncodedImages::default();
    let mut solver = LayoutSolver::new();
    arena
        .capture_with_images(&mut solver, &frame, tail, &mut images)
        .unwrap();
    let sizes = solver.encoded_pictures().iter().map(|picture| picture.size_word);
    assert_eq!(sizes.collect::<Vec<_>>(), [6 | 4 << 16; 4]);
    let past_the_copies: Vec<_> = iter::once(build_column_root()).chain(copies(5)).collect();
    let captured = arena.capture_with_images(&mut solver, &past_the_copies, tail, &mut images);
    assert_eq!(captured, Err(LayoutError::EncodedImageOverflow));
}

// Catches new .rodata entries of one frame that copy past the bytes of .rodata, which keys that cut one file many ways
// spend on copies and header reads of many times its bytes, and keys of an earlier frame counted again.
#[test]
fn the_new_rodata_entries_of_a_frame_copy_at_most_the_bytes_of_rodata() {
    let picture_bytes = 100 << 10;
    let mut arena = TestArena::with_rodata_size(picture_bytes);
    let rodata = arena.layout.rodata_offset;
    arena.write_bytes(rodata, PNG);
    let cut = |count: u32| -> Vec<_> {
        let pictures = (0..count).map(|shorter| UiElement {
            text_len: picture_bytes - shorter,
            ..build_encoded_picture(rodata, PNG)
        });
        iter::once(build_column_root()).chain(pictures).collect()
    };
    let mut images = EncodedImages::default();
    let mut solver = LayoutSolver::new();
    let mut capture = |elements: &[UiElement]| arena.capture_with_images(&mut solver, elements, 0, &mut images);
    assert_eq!(capture(&cut(1)), Ok(()));
    assert_eq!(capture(&cut(2)), Ok(()));
    assert_eq!(capture(&cut(4)), Err(LayoutError::EncodedImageOverflow));
}

// Catches a path picture with the size of the guest that fails Pass 0, takes the size of the guest on a refused or unbound
// slot, lays out at 0 by 0 while its file is on the way, keeps the size of the guest once the header gives another, counts
// as dropped pixels, or takes the size of the guest back after its file fails to decode.
#[test]
fn a_sized_path_picture_takes_the_guest_size_while_pending_then_the_header_size_and_0_by_0_once_broken() {
    let mut arena = TestArena::new();
    let rodata = arena.layout.rodata_offset;
    arena.write_bytes(rodata, b"/a");
    let table_bytes = arena.write_ext_table(&build_image_record(120, 80, PATH_RECORD[2]));
    let elements = [build_column_root(), build_path_picture(rodata, b"/a")];
    let mut solver = LayoutSolver::new();
    arena.capture(&mut solver, &elements, table_bytes).unwrap();
    let solve = |solver: &mut LayoutSolver| {
        let (solved, _) = solve_in_view_at(solver, &ScrollStates::default());
        let node = solver.solved_nodes()[1];
        ([node.w, node.h], solved.dropped_primitives)
    };
    assert_eq!(solve(&mut solver), ([0, 0], 0));
    solver.bind_path_pictures(|_| (PENDING_PATH, 0));
    assert_eq!(solve(&mut solver), ([120, 80], 0));
    assert_eq!(solver.wanted_path_slots().len(), 1);
    solver.bind_path_pictures(|_| (PENDING_PATH, 40 | 30 << 16));
    assert_eq!(solve(&mut solver), ([40, 30], 0));
    assert!(solver.break_encoded_picture(PENDING_PATH));
    assert_eq!(solve(&mut solver), ([0, 0], 0));
}

// Catches the draw of a sized path picture that keeps the aspect the guest gave once the header gives another, which draws
// the file squeezed into the box.
#[test]
fn a_sized_path_picture_draws_at_the_aspect_of_its_header_once_it_arrives() {
    let mut arena = TestArena::new();
    let rodata = arena.layout.rodata_offset;
    arena.write_bytes(rodata, b"/a");
    let contain = (PATH_RECORD[2] & !IMAGE_FIT_MASK) | IMAGE_FIT_CONTAIN;
    let table_bytes = arena.write_ext_table(&build_image_record(120, 80, contain));
    let picture = UiElement {
        width: 120,
        height: 120,
        ..build_path_picture(rodata, b"/a")
    };
    let mut solver = LayoutSolver::new();
    arena
        .capture(&mut solver, &[build_column_root(), picture], table_bytes)
        .unwrap();
    let mut draw = |size_word| {
        solver.bind_path_pictures(|_| (PENDING_PATH, size_word));
        let (solved, primitives) = solve_in_view_at(&mut solver, &ScrollStates::default());
        let images = filter_primitives(&primitives[..solved.emitted_primitives], PRIM_KIND_IMAGE);
        read_image_dest(images[0])
    };
    assert_eq!(draw(0), [120, 80]);
    assert_eq!(draw(30 | 60 << 16), [60, 120]);
}

// The margin pictures of a frame solved in a View of 400 by 300, each as its index and its distance
fn solve_margin(arena: &mut TestArena, elements: &[UiElement], pictures: usize) -> Vec<[u32; 2]> {
    read_margin(&solve_in_view(arena, elements, pictures))
}

// The solver of a frame with `pictures` encoded pictures, solved in a View of 400 by 300
fn solve_in_view(arena: &mut TestArena, elements: &[UiElement], pictures: usize) -> LayoutSolver {
    let mut solver = LayoutSolver::new();
    let mut images = EncodedImages::default();
    (arena.capture_with_images(&mut solver, elements, 0, &mut images)).unwrap();
    assert_eq!(solver.encoded_pictures().len(), pictures);
    assert!(solver.encoded_pictures().iter().all(|picture| picture.size_word != 0));
    solve_in_view_at(&mut solver, &ScrollStates::default());
    solver
}

// Solves the last frame of `solver` again in a View of 400 by 300 at the offsets of `scrolls`, with its primitives
fn solve_in_view_at(solver: &mut LayoutSolver, scrolls: &ScrollStates) -> (LayoutSolveResult, Vec<GpuPrimitive>) {
    let mut primitives = vec![GpuPrimitive::default(); 256];
    let solved = solver.solve(
        ClipRect::from_viewport(0, 0, 400, 300),
        scrolls,
        -1,
        -1,
        0,
        None,
        None,
        &mut DeterministicFonts::default(),
        &mut primitives,
    );
    (solved, primitives)
}

// The solver of a frame whose pictures all read `PATH_RECORD`, with every path bound to a slot whose file is not here
fn capture_pending_paths(arena: &mut TestArena, elements: &[UiElement]) -> LayoutSolver {
    let table_bytes = arena.write_ext_table(&PATH_RECORD);
    let mut solver = LayoutSolver::new();
    arena.capture(&mut solver, elements, table_bytes).unwrap();
    let mut generation = 0;
    solver.bind_path_pictures(|_| {
        generation += 1;
        let id = EncodedId {
            entry: [0; 2],
            generation,
        };
        (id, 0)
    });
    solver
}

// Solves the last frame of `solver` in a View of 400 by 300 and returns the path slots it wants fetched
fn read_wanted_paths(solver: &mut LayoutSolver) -> Vec<u32> {
    solve_in_view_at(solver, &ScrollStates::default());
    (solver.wanted_path_slots().iter())
        .map(|wanted| wanted.picture)
        .collect()
}

// Each margin picture of the last solve of `solver` as its index and its distance
fn read_margin(solver: &LayoutSolver) -> Vec<[u32; 2]> {
    let margin = solver.margin_pictures().iter();
    margin.map(|margin| [margin.picture, margin.distance as u32]).collect()
}

pub(crate) fn build_column_root() -> UiElement {
    UiElement {
        parent_index: u32::MAX,
        layout_flags: CONTAINER_COL,
        ..UiElement::default()
    }
}

pub(crate) const PICKER_PARTS: [u32; 3] = [COLOR_FIELD_SQUARE, COLOR_FIELD_HUE, COLOR_FIELD_ALPHA];

pub(crate) fn capture_color_picker(
    arena: &mut TestArena,
    solver: &mut LayoutSolver,
    rgba: u32,
    more_parts: &[(u32, [u16; 2])],
) {
    let records = PICKER_PARTS.map(|part| [EXT_MORE, EXT_COLOR_FIELD, rgba, part]);
    let record_bytes = arena.write_ext_table(records.as_flattened());
    let build_part = |part: u32, id: u64, [width, height]: [u16; 2]| UiElement {
        id,
        parent_index: 0,
        layout_flags: PIXELS_LEAF,
        padding: [8; 4],
        width,
        height,
        ext_index: part * 4 + 1,
        ..Default::default()
    };
    let mut elements = vec![UiElement {
        parent_index: u32::MAX,
        ..Default::default()
    }];
    elements.extend(PICKER_PARTS.map(|part| {
        let height = if part == COLOR_FIELD_SQUARE { 116 } else { 30 };
        build_part(part, 100 + u64::from(part), [216, height])
    }));
    elements.extend(more_parts.iter().map(|&(part, size)| build_part(part, 0, size)));
    arena.capture(solver, &elements, record_bytes).unwrap();
}

pub(crate) fn build_encoded_picture(text_offset: u32, bytes: &[u8]) -> UiElement {
    UiElement {
        parent_index: 0,
        layout_flags: PIXELS_LEAF,
        text_offset,
        text_len: bytes.len() as u32,
        ..UiElement::default()
    }
}

// A picture whose record is `PATH_RECORD` at the start of the ext table
pub(crate) fn build_path_picture(text_offset: u32, path: &[u8]) -> UiElement {
    UiElement {
        ext_index: 1,
        ..build_encoded_picture(text_offset, path)
    }
}

struct EncodedFiles {
    starts: [u32; 4],
    broken: u32,
}

fn write_encoded_files(arena: &mut TestArena) -> EncodedFiles {
    let rodata = arena.layout.rodata_offset;
    let starts = [0, 512, 1024, 1536].map(|start| rodata + start);
    for (&start, file) in starts.iter().zip(FILES) {
        arena.write_bytes(start, file);
    }
    let broken = rodata + 2048;
    arena.write_bytes(broken, b"GIF89a");
    EncodedFiles { starts, broken }
}

// Catches a picture that reads its image block from the table converted to a scale, where the sizing block of another record
// that overlaps its record holds device pixels.
#[test]
fn a_picture_reads_its_image_block_from_the_table_pass0_checked_at_every_scale() {
    let mut arena = TestArena::new();
    // Word 1 is the width bounds of the sizing block, at most 8, and the mask of the record of the picture
    let table = [EXT_SIZING, EXT_IMAGE, 1 | 1 << 16, 0, 0, 0];
    let table_bytes = arena.write_ext_table(&table);
    let frame_end = arena.layout.frame_arena_offset + arena.layout.frame_arena_size;
    let elements = [
        UiElement {
            parent_index: u32::MAX,
            ..UiElement::default()
        },
        UiElement {
            parent_index: 0,
            ext_index: 1,
            ..UiElement::default()
        },
        UiElement {
            parent_index: 0,
            layout_flags: PIXELS_LEAF,
            text_offset: frame_end - table_bytes - 4,
            text_len: 4,
            ext_index: 2,
            ..UiElement::default()
        },
    ];
    let mut solver = LayoutSolver::new();
    arena.capture(&mut solver, &elements, table_bytes + 4).unwrap();
    solver.set_scale(2000);
    let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
    solver.solve(
        ClipRect::from_viewport(0, 0, 200, 200),
        &ScrollStates::default(),
        -1,
        -1,
        0,
        None,
        None,
        &mut DeterministicFonts::default(),
        &mut prims,
    );
    let mut placed = Vec::new();
    let dropped = solver.place_images(&mut prims, |_, size, pixels| {
        placed.push((size, pixels.len()));
        Some(0)
    });
    assert_eq!((dropped, placed), (0, vec![([1, 1], 4)]));
    let rect = solver.node_rect(2);
    assert_eq!([rect.w, rect.h], [2, 2]);
}

// Catches a picture whose shadow is missing, drawn after it or opaque at a lower opacity, a picture that loses its opacity
// or samples the nearest pixel unasked, a picture that waits for its GPU image with a primitive that draws no box, and a full
// slot that gives the shadow the place of the picture.
#[test]
fn a_shadowed_picture_draws_its_shadow_first_and_its_box_until_its_image_is_placed() {
    let mut arena = TestArena::new();
    let mode = u32::from(u8::MAX - 128) << IMAGE_TRANSPARENCY_SHIFT;
    let table_bytes = arena.write_ext_table(&build_image_record(1, 1, mode));
    let frame_end = arena.layout.frame_arena_offset + arena.layout.frame_arena_size;
    let pixels = frame_end - table_bytes - 4;
    let elements = [
        UiElement {
            parent_index: u32::MAX,
            padding: [20; 4],
            ..UiElement::default()
        },
        UiElement {
            parent_index: 0,
            layout_flags: PIXELS_LEAF,
            text_offset: pixels,
            text_len: 4,
            width: 40,
            height: 20,
            bg_color: PAINT_REST_BG,
            corner_radius: 4,
            shadow_blur: 6,
            ext_index: 1,
            ..UiElement::default()
        },
    ];
    let mut solver = LayoutSolver::new();
    arena.capture(&mut solver, &elements, table_bytes + 4).unwrap();
    let solve_into = |solver: &mut LayoutSolver, prims: &mut [GpuPrimitive]| {
        solver.solve(
            ClipRect::from_viewport(0, 0, 200, 200),
            &ScrollStates::default(),
            -1,
            -1,
            0,
            None,
            None,
            &mut DeterministicFonts::default(),
            prims,
        )
    };
    let mut prims = vec![GpuPrimitive::default(); 2];
    let solved = solve_into(&mut solver, &mut prims);
    assert_eq!([solved.emitted_primitives, solved.dropped_primitives], [2, 0]);
    let [shadow, picture] = [prims[0], prims[1]];
    assert_eq!(
        [shadow.pos, shadow.size, picture.pos, picture.size],
        [[20.0, 20.0], [40.0, 20.0], [20.0, 20.0], [40.0, 20.0]]
    );
    assert_eq!(
        [shadow.kind_and_offset >> 24, shadow.bg_color, shadow.shadow_blur],
        [PRIM_KIND_SHADOW, 51, 6.0f32.to_bits()]
    );
    let unplaced = GpuPrimitive::pack_kind_and_offset(PRIM_KIND_IMAGE, IMAGE_SLOT_NONE);
    assert_eq!(
        [
            picture.kind_and_offset,
            picture.bg_color,
            picture.border_width_and_sides
        ],
        [
            unplaced,
            PAINT_REST_BG,
            GpuPrimitive::pack_image_fields([40, 20], 128, false)
        ]
    );
    assert_eq!(solver.place_images(&mut prims, |_, _, _| None), 1);
    assert_eq!(prims[1], picture);
    assert_eq!(solver.place_images(&mut prims, |_, _, _| Some(3)), 0);
    let placed = GpuPrimitive::pack_kind_and_offset(PRIM_KIND_IMAGE, 3);
    assert_eq!(
        prims[1],
        GpuPrimitive {
            kind_and_offset: placed,
            ..picture
        }
    );
    let mut full = vec![GpuPrimitive::default(); 1];
    let solved = solve_into(&mut solver, &mut full);
    assert_eq!([solved.emitted_primitives, solved.dropped_primitives], [1, 1]);
    assert_eq!(full[0].kind_and_offset, unplaced);
}

// Catches a shadow cut at a wrapper that holds its box whole, a shadow that passes a parent or a grandparent that cuts its
// box, a picture whose shadow takes another clip than a box, and a shadow of a scrolled card that leaves its list.
#[test]
fn a_shadow_passes_the_containers_that_hold_its_box_whole_and_stops_at_its_scroll_container() {
    let mut solver = LayoutSolver::new();
    {
        let mut ui = solver.begin_host_frame(0);
        let card = Style::new().w(100).h(40).bg(PAINT_REST_BG).radius(12).shadow(8);
        let narrow = Style::new().col().w(30);
        ui.container(Style::new().col().pad(20).gap(30), |ui| {
            ui.container(Style::new().col(), |ui| ui.element(card.id(WRAPPED_CARD)));
            ui.container(narrow, |ui| ui.element(card.id(CUT_CARD)));
            ui.container(narrow, |ui| {
                ui.container(Style::new().col().w(100), |ui| ui.element(card.id(DEEP_CUT_CARD)))
            });
            ui.container(Style::new().col(), |ui| {
                ui.pixels(card.id(WRAPPED_PICTURE), &[[0; 4]], 1, 1, "")
            });
            ui.container(narrow, |ui| ui.pixels(card.id(CUT_PICTURE), &[[0; 4]], 1, 1, ""));
            ui.container(Style::new().col(), |ui| {
                let list = Style::new().col().w(300).h(200).scroll_y().shadow(8);
                ui.container(list.id(SHADOW_LIST), |ui| {
                    ui.container(Style::new().col(), |ui| ui.element(card.id(SCROLLED_CARD)));
                    ui.element(Style::new().w(100).h(1000));
                });
            });
        });
    }
    let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
    let scrolls = ScrollStates::with_offset(SHADOW_LIST, VERTICAL, 20);
    let solved = solve_scrolled(&mut solver, &scrolls, &mut prims);
    prims.truncate(solved.emitted_primitives);
    let find_clip = |id: u64, kind: u32| {
        let rect = solver.node_rect(find_element(&solver, id));
        let primitive = (prims.iter())
            .find(|prim| prim.kind_and_offset >> 24 == kind && prim.pos == [rect.x as f32, rect.y as f32])
            .expect("the element draws its shadow");
        [primitive.clip_min_xy, primitive.clip_max_xy]
    };
    let clip_of_parent = |id: u64| {
        let parent = solver.elements()[find_element(&solver, id)].parent_index as usize;
        let clip = solver.scratch[parent].clip_rect;
        [clip.pack_min(), clip.pack_max()]
    };
    let view = ClipRect::from_viewport(0, 0, 800, 600);
    let view = [view.pack_min(), view.pack_max()];
    let list = solver.scratch[find_element(&solver, SHADOW_LIST)].clip_rect;
    assert_eq!(
        [
            find_clip(WRAPPED_CARD, PRIM_KIND_BOX),
            find_clip(CUT_CARD, PRIM_KIND_BOX),
            find_clip(DEEP_CUT_CARD, PRIM_KIND_BOX),
            find_clip(WRAPPED_PICTURE, PRIM_KIND_SHADOW),
            find_clip(CUT_PICTURE, PRIM_KIND_SHADOW),
            find_clip(SHADOW_LIST, PRIM_KIND_BOX),
            find_clip(SCROLLED_CARD, PRIM_KIND_BOX),
        ],
        [
            view,
            clip_of_parent(CUT_CARD),
            clip_of_parent(DEEP_CUT_CARD),
            view,
            clip_of_parent(CUT_PICTURE),
            view,
            [list.pack_min(), list.pack_max()],
        ]
    );
}

// Catches a card just past the edge of its list whose shadow is not drawn or leaves the list, a shadow out of a parent
// that cuts its card, and a card painted twice, never or over a sticky header it lies under.
#[test]
fn a_shadow_reaches_into_its_list_from_a_card_scrolled_out_of_sight_inside_a_wrapper() {
    let mut solver = LayoutSolver::new();
    {
        let mut ui = solver.begin_host_frame(0);
        let card = Style::new().w(100).h(40).bg(PAINT_REST_BG).shadow(8);
        ui.container(Style::new().col().pad(100), |ui| {
            let list = Style::new().col().w(300).h(200).scroll_y();
            ui.container(list.id(PEEK_LIST), |ui| {
                let head = Style::new().w(300).h(20).bg(PAINT_HOVER_BG).sticky_y();
                ui.element(head.id(PEEK_HEAD));
                ui.container(Style::new().row(), |ui| {
                    ui.container(Style::new().col(), |ui| ui.element(card.id(PEEK_CARD)));
                    ui.container(Style::new().col().h(1), |ui| ui.element(card.id(COLLAPSED_CARD)));
                });
                ui.element(Style::new().w(100).h(1000));
            });
        });
    }
    let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
    let scrolls = ScrollStates::with_offset(PEEK_LIST, VERTICAL, 64);
    let solved = solve_scrolled(&mut solver, &scrolls, &mut prims);
    prims.truncate(solved.emitted_primitives);
    let list_index = find_element(&solver, PEEK_LIST);
    let [list, peek] = [list_index, find_element(&solver, PEEK_CARD)].map(|at| solver.node_rect(at));
    assert_eq!(peek.y + peek.h, list.y - 4);
    let boxes_of = |id: u64| {
        let rect = solver.node_rect(find_element(&solver, id));
        (prims.iter().enumerate())
            .filter(|(_, prim)| prim.kind_and_offset >> 24 == PRIM_KIND_BOX)
            .filter(|(_, prim)| prim.pos == [rect.x as f32, rect.y as f32])
            .map(|(at, prim)| (at, [prim.clip_min_xy, prim.clip_max_xy]))
            .collect::<Vec<_>>()
    };
    let list_clip = solver.scratch[list_index].clip_rect;
    let [card, head] = [PEEK_CARD, PEEK_HEAD].map(&boxes_of);
    assert_eq!([card.len(), head.len(), boxes_of(COLLAPSED_CARD).len()], [1, 1, 0]);
    assert_eq!(card[0].1, [list_clip.pack_min(), list_clip.pack_max()]);
    assert!(card[0].0 < head[0].0);
}

// Catches a clip edge past the 16 bits of the shader that wraps to the other side of the window.
#[test]
fn a_clip_past_the_range_of_the_shader_stops_at_its_ends() {
    let mut solver = LayoutSolver::new();
    {
        let mut ui = solver.begin_host_frame(0);
        ui.container(Style::new().col().expand_w().expand_h().bg(0x2040_80FF), |ui| {
            let text = Style::new()
                .expand_w()
                .expand_h()
                .font_size(16)
                .text_color(HOST_TEXT_COLOR);
            ui.text(text, "clip");
        });
    }
    let view = ClipRect {
        min_x: -100,
        min_y: -100,
        max_x: 70_000,
        max_y: 70_000,
    };
    let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
    let fonts = &mut DeterministicFonts::default();
    let solved = solver.solve(view, &ScrollStates::default(), -1, -1, 0, None, None, fonts, &mut prims);
    let kinds: Vec<_> = (prims[..solved.emitted_primitives].iter())
        .map(|prim| prim.kind_and_offset >> 24)
        .collect();
    assert!(
        kinds.contains(&PRIM_KIND_BOX) && kinds.contains(&PRIM_KIND_GLYPH_GRAY),
        "{kinds:?}"
    );
    let ends = [GpuPrimitive::pack_xy(0, 0), GpuPrimitive::pack_xy(u16::MAX, u16::MAX)];
    for prim in &prims[..solved.emitted_primitives] {
        assert_eq!([prim.clip_min_xy, prim.clip_max_xy], ends);
    }
    let ring = find_focus_ring(&solver, 1, view).expect("the text draws a focus ring");
    assert_eq!([ring.clip_min_xy, ring.clip_max_xy], ends);
}

// Catches a paint that follows the owners of an earlier frame, which Pass 1 of a new frame with as many elements drops.
#[test]
fn each_frame_paints_by_its_own_owners_while_the_ids_move_between_its_elements() {
    let mut solver = LayoutSolver::new();
    let mut lit = Vec::new();
    let target = |style: Style, id: u64| style.id(id).when(id != 0, |style| style.takes_pointer());
    for [root, row, child] in [[0, ROW, 0], [0, 0, PRESS_ONLY], [CARD, 0, 0]] {
        let mut ui = solver.begin_host_frame(0);
        ui.container(target(Style::new().col().pad(8), root), |ui| {
            ui.container(target(Style::new().row().pad(4), row), |ui| {
                let block = target(Style::new().w(40).h(20).bg(PAINT_REST_BG), child);
                ui.element(block.hover(Paint::new().bg(PAINT_HOVER_BG)));
            });
        });
        solve_painted(&mut solver, NO_POINTER, 0);
        let on_child = calculate_center(&solver, 2);
        let boxes = collect_boxes(&solve_painted(&mut solver, on_child, 0));
        lit.push(boxes[0].bg_color);
    }
    assert_eq!(lit, [PAINT_HOVER_BG; 3]);
}

// Catches an active tab that changes under the pointer, a button around a pressed button that keeps its hover
// paint, an inactive tab that darkens under its pressed close button, a component that takes the kept paint of
// another variant or of the other state of a toggle, and a button that keeps the paint of the palette
// set before it.
#[test]
fn each_component_names_the_paint_of_its_variant_and_of_the_palette_it_was_built_with() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    let palette = ui.palette;
    ui.container(Style::new().row().wrap().gap(8).id(ROW), |ui| {
        ui.tab(TAB, TAB_CLOSE, "active", 160, Some(PAINT_REST_BG), None);
        ui.tab(OTHER_TAB, OTHER_TAB_CLOSE, "other", 160, None, None);
        let frame = ui.style_button(CARD, Variant::Secondary).row().h(40).pad(4);
        ui.container(frame, |ui| {
            ui.button(CARD_BUTTON, "in", Variant::Ghost);
        });
        ui.button(PRIMARY_BUTTON, "go", Variant::Primary);
        ui.toggle(TOGGLE_ON, "", true);
        ui.toggle(TOGGLE_OFF, "", false);
        ui.palette = &OTHER_PALETTE;
        ui.button(OTHER_PRIMARY_BUTTON, "go", Variant::Primary);
    });
    let rest = solve_painted(&mut solver, NO_POINTER, 0);
    let [tab, other_tab, other_close] = [TAB, OTHER_TAB, OTHER_TAB_CLOSE].map(|id| find_element(&solver, id));
    let on_tab = calculate_center(&solver, tab + 1);
    assert_eq!(solve_painted(&mut solver, on_tab, 0), rest);
    let on_close = calculate_center(&solver, other_close);
    let [tab_rect, close_rect] = [other_tab, other_close].map(|index| solver.node_rect(index));
    let hovered = solve_painted(&mut solver, on_close, 0);
    let pressed = solve_painted(&mut solver, on_close, OTHER_TAB_CLOSE);
    let [hovered_tab, pressed_tab, pressed_close] = [
        find_box(&hovered, tab_rect),
        find_box(&pressed, tab_rect),
        find_box(&pressed, close_rect),
    ];
    assert_eq!(hovered_tab.bg_color, palette.surface_hover);
    assert_eq!(pressed_tab.bg_color, palette.surface_hover);
    assert_eq!(pressed_close.bg_color, palette.surface_active);
    let [frame, frame_button] = [CARD, CARD_BUTTON].map(|id| find_element(&solver, id));
    let on_frame_button = calculate_center(&solver, frame_button);
    let pressed = solve_painted(&mut solver, on_frame_button, CARD_BUTTON);
    let pressed_frame = find_box(&pressed, solver.node_rect(frame));
    assert_eq!(pressed_frame.bg_color, palette.surface_active);
    let [primary, track_on, track_off, other_primary] = [
        find_element(&solver, PRIMARY_BUTTON),
        find_element(&solver, TOGGLE_ON) + 1,
        find_element(&solver, TOGGLE_OFF) + 1,
        find_element(&solver, OTHER_PRIMARY_BUTTON),
    ];
    let hover_bgs = [primary, track_on, track_off, other_primary].map(|index| {
        let rect = solver.node_rect(index);
        let on_element = calculate_center(&solver, index);
        find_box(&solve_painted(&mut solver, on_element, 0), rect).bg_color
    });
    let expected = [
        palette.primary_hover,
        palette.primary_hover,
        palette.surface_active,
        OTHER_PALETTE.primary_hover,
    ];
    assert_eq!(hover_bgs, expected);
}

// Catches a button or a toggle with DISABLED_ID that names a record, keeps the colors of the enabled control or
// fades another color, changes its size when it turns off, and a component with an id that changes with it.
#[test]
fn text_with_no_color_set_draws_in_the_text_color_of_the_current_palette() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    let text = ui.palette.text;
    ui.container(Style::new().col().id(ROW), |ui| {
        ui.text(Style::new(), "text");
        ui.text_copy(Style::new(), "copy");
        ui.text_field_copy(Style::new().id(FIELD), "field");
        ui.text(Style::new().text_color(HOST_TEXT_COLOR), "set");
        ui.text(Style::new().text_color(0xFFFF_FF00), "clear");
        ui.text(Style::new().text_color(0), "zero");
        ui.palette = &TEXT_PALETTE;
        ui.text(Style::new(), "other palette");
    });
    solve_painted(&mut solver, NO_POINTER, 0);
    let colors: Vec<u32> = solver.elements()[1..]
        .iter()
        .map(|element| element.text_color)
        .collect();
    assert_eq!(
        colors,
        [text, text, text, HOST_TEXT_COLOR, 0xFFFF_FF00, 0, PAINT_BORDER]
    );
}

#[test]
fn text_with_no_font_size_set_measures_at_14_px() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().col().id(ROW), |ui| {
        ui.text(Style::new(), MEASURED_TEXT_LINE);
        ui.text(Style::new().font_size(14), MEASURED_TEXT_LINE);
        ui.text(Style::new().font_size(12), MEASURED_TEXT_LINE);
    });
    solve_at(&mut solver, 1280, 0);
    let [unset, fourteen, twelve] = [1, 2, 3].map(|index| solver.node_rect(index));
    assert_eq!([unset.w, unset.h], [fourteen.w, fourteen.h]);
    assert_ne!([unset.w, unset.h], [twelve.w, twelve.h]);
}

#[test]
fn a_component_with_disabled_id_is_disabled_in_the_faded_colors_of_its_state_at_its_enabled_size() {
    let fade = |color| with_alpha(color, DISABLED_ALPHA);
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    let palette = ui.palette;
    ui.container(Style::new().col().gap(8).id(ROW), |ui| {
        for variant in [Variant::Primary, Variant::Secondary, Variant::Ghost] {
            ui.button(CARD_BUTTON, "go", variant);
            ui.button(DISABLED_ID, "go", variant);
        }
        for on in [false, true] {
            ui.toggle(TOGGLE_ON, "Live", on);
            ui.toggle(DISABLED_ID, "Live", on);
        }
    });
    solve_painted(&mut solver, NO_POINTER, 0);
    let elements = solver.elements();
    let collect_indices = |is_wanted: fn(&UiElement) -> bool| -> Vec<usize> {
        (0..elements.len())
            .filter(|&index| is_wanted(&elements[index]))
            .collect()
    };
    assert_eq!(collect_indices(|element| element.id == DISABLED_ID), [2, 4, 6, 11, 19]);
    assert_eq!(
        collect_indices(|element| element.ext_index != 0),
        [1, 2, 3, 4, 5, 6, 8, 11, 16, 19]
    );
    for disabled in [2, 4, 6, 11, 19] {
        let ext_index = elements[disabled].ext_index as usize;
        assert_eq!(solver.frame.ext_words[ext_index - 1], NOT_ALLOWED_RECORD);
    }
    let read_colors = |index: usize| {
        let element = elements[index];
        [element.bg_color, element.text_color, element.border_color]
    };
    let read_toggle_colors = |row: usize| {
        let [track, knob, label] = [row + 1, row + 2, row + 3].map(|index| elements[index]);
        [track.bg_color, knob.bg_color, label.text_color]
    };
    let Palette {
        primary,
        on_primary,
        surface,
        surface_hover,
        text,
        text_muted,
        border,
        ..
    } = *palette;
    assert_eq!(read_colors(1), [primary, on_primary, 0]);
    assert_eq!(read_colors(2), [fade(primary), fade(on_primary), 0]);
    assert_eq!(read_colors(3), [surface, text, border]);
    assert_eq!(read_colors(4), [fade(surface), fade(text), fade(border)]);
    assert_eq!(read_colors(5), [0, text, 0]);
    assert_eq!(read_colors(6), [0, fade(text), 0]);
    assert_eq!(read_toggle_colors(7), [surface_hover, text, text]);
    assert_eq!(
        read_toggle_colors(11),
        [fade(surface_hover), fade(text), fade(text_muted)]
    );
    assert_eq!(read_toggle_colors(15), [primary, on_primary, text]);
    assert_eq!(
        read_toggle_colors(19),
        [fade(primary), fade(on_primary), fade(text_muted)]
    );
    for [enabled, disabled] in [[1, 2], [3, 4], [5, 6], [7, 11], [15, 19]] {
        let [enabled, disabled] = [enabled, disabled].map(|index| solver.node_rect(index));
        assert_eq!([enabled.w, enabled.h], [disabled.w, disabled.h]);
    }
}

// Catches a busy or a successful button that takes another size than its ready button, which moves the row around it
// while its work runs, at 100, 125 and 150 %, and a busy button that does not carry A11Y_BUSY
#[test]
fn a_button_keeps_the_size_of_its_ready_state_while_busy_and_after_success() {
    let states = [ButtonState::Ready, ButtonState::Busy, ButtonState::Success];
    for scale in [1000, 1250, 1500] {
        let mut solver = LayoutSolver::new();
        solver.set_scale(scale);
        let mut ui = solver.begin_host_frame(0);
        ui.container(Style::new().col().gap(4), |ui| {
            for variant in [Variant::Primary, Variant::Secondary, Variant::Ghost] {
                for state in states {
                    ui.button_with_state(CARD_BUTTON, "Save changes", variant, state);
                    ui.icon_button_with_state(CARD_BUTTON, icon::PLUS, variant, state);
                }
            }
        });
        solve_view(&mut solver, ClipRect::from_viewport(0, 0, 1000, 2000), 0);
        let elements = solver.elements();
        let buttons: Vec<usize> = (1..elements.len())
            .filter(|&index| elements[index].parent_index == 0)
            .collect();
        assert_eq!(buttons.len(), 3 * 2 * states.len());
        for variant in buttons.chunks(2 * states.len()) {
            let sizes = variant.iter().map(|&index| {
                let rect = solver.node_rect(index);
                [rect.w, rect.h]
            });
            let sizes: Vec<[i32; 2]> = sizes.collect();
            assert_eq!(sizes[2..4], sizes[0..2], "busy at {scale}");
            assert_eq!(sizes[4..6], sizes[0..2], "success at {scale}");
            for &busy in &variant[2..4] {
                assert_eq!(elements[busy].id, DISABLED_ID);
                assert_ne!(elements[busy].a11y_flags & A11Y_BUSY, 0);
            }
        }
    }
}

// Catches a disabled control of nak-ui that shows the cursor of an enabled one or takes the hint of a card around it, and
// a busy or a successful button or an enabled slider that shows another cursor than the plain arrow
#[test]
fn disabled_controls_show_not_allowed_and_busy_buttons_and_sliders_show_the_arrow() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().col().w(400), |ui| {
        let card = Style::new().col().w(400).gap(8).cursor(Cursor::Pointer);
        ui.container(card, |ui| {
            ui.button(DISABLED_ID, "off", Variant::Primary);
            ui.icon_button(DISABLED_ID, icon::PLUS, Variant::Ghost);
            ui.choice(DISABLED_ID, "off", true);
            ui.toggle(DISABLED_ID, "off", true);
            ui.checkbox(DISABLED_ID, "off", true);
            ui.radio(DISABLED_ID, "off", true);
            ui.slider(DISABLED_ID, &mut 500);
            ui.disclosure(DISABLED_ID, "off", false, |_| {});
            ui.link(DISABLED_ID, Style::new(), "off");
            ui.button_with_state(CARD_BUTTON, "busy", Variant::Primary, ButtonState::Busy);
            ui.button_with_state(CARD_BUTTON, "done", Variant::Primary, ButtonState::Success);
        });
        ui.slider(SLIDER, &mut 500);
    });
    solve_view(&mut solver, ClipRect::from_viewport(0, 0, 1000, 800), 0);
    let read_cursor = |index: usize| {
        let rect = solver.node_rect(index);
        solver.find_cursor_at(rect.x + rect.w / 2, rect.y + rect.h / 2)
    };
    let elements = solver.elements();
    let cursors: Vec<u8> = (2..elements.len())
        .filter(|&index| elements[index].parent_index == 1)
        .map(read_cursor)
        .collect();
    assert_eq!(
        cursors,
        [[CURSOR_NOT_ALLOWED; 9].as_slice(), &[CURSOR_AUTO; 2]].concat()
    );
    assert_eq!(read_cursor(find_element(&solver, SLIDER)), CURSOR_AUTO);
}

// Catches a slider thumb whose center leaves the end of the fill, a pointer at the center of the drawn thumb that reads
// another value, at 100 and 125 %, a slider without an id or disabled that fails Pass 0, and a pointer left of the
// track or a track without a width that reads a value other than 0
#[test]
fn a_slider_thumb_sits_where_its_fill_ends_and_the_pointer_there_reads_its_value() {
    for scale in [1000, 1250] {
        for permille in [0, 250, 500, 1000] {
            let mut solver = LayoutSolver::new();
            solver.set_scale(scale);
            capture_host_frame(&mut solver, |ui| {
                ui.container(Style::new().col().w(300), |ui| {
                    ui.slider(SLIDER, &mut { permille });
                    ui.slider(0, &mut { permille });
                    ui.slider(DISABLED_ID, &mut { permille });
                });
            });
            solve_view(&mut solver, ClipRect::from_viewport(0, 0, 1000, 300), 0);
            let slider = find_element(&solver, SLIDER);
            let [track, fill, thumb] = [1, 2, 3].map(|offset| solver.node_rect(slider + offset));
            let doubled_center = 2 * thumb.x + thumb.w;
            let fill_end = if permille == 0 { track.x } else { fill.x + fill.w };
            assert!((doubled_center - 2 * fill_end).abs() <= 2, "{permille} at {scale}");
            let read = solver.calculate_slider_permille(slider, doubled_center / 2);
            assert!(read.abs_diff(permille) <= 10, "{read} for {permille} at {scale}");
            assert_eq!(solver.calculate_slider_permille(slider, track.x - 50), 0);
        }
    }
    let mut solver = LayoutSolver::new();
    capture_host_frame(&mut solver, |ui| {
        ui.container(Style::new().col().w(nak_ui::SLIDER_THUMB_SIZE), |ui| {
            ui.slider(SLIDER, &mut 500)
        });
    });
    solve_view(&mut solver, ClipRect::from_viewport(0, 0, 1000, 300), 0);
    let slider = find_element(&solver, SLIDER);
    assert_eq!(
        [0, 40, 400].map(|x| solver.calculate_slider_permille(slider, x)),
        [0; 3]
    );
}

// Catches a part that draws another kind, part or color than its block gives, a handle away from its color or of
// another size than twice the padding, a box without pixels that draws, which
// makes the shader divide by 0, and a pointer before a part or along a side without pixels that reads past 0
#[test]
fn a_color_field_draws_its_part_with_its_handle_and_a_box_without_pixels_draws_neither() {
    const RGBA: u32 = 0xCC33_CC80;
    let mut arena = TestArena::new();
    let mut solver = LayoutSolver::new();
    let boxes_without_pixels = [(COLOR_FIELD_SQUARE, [16, 16]), (COLOR_FIELD_HUE, [100, 16])];
    capture_color_picker(&mut arena, &mut solver, RGBA, &boxes_without_pixels);
    let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
    let solved = solver.solve(
        ClipRect::from_viewport(0, 0, 800, 600),
        &ScrollStates::default(),
        -1,
        -1,
        0,
        None,
        None,
        &mut DeterministicFonts::default(),
        &mut prims,
    );
    assert_eq!([solved.emitted_primitives, solved.dropped_primitives], [6, 0]);
    let [square, hues, alphas] = [0, 2, 4].map(|at| {
        let [field, handle] = [prims[at], prims[at + 1]];
        assert_eq!(handle.kind_and_offset >> 24, PRIM_KIND_BOX);
        assert_eq!([handle.size, [handle.radius; 2]], [[16.0; 2], [8.0; 2]]);
        let center = [0, 1].map(|axis| (handle.pos[axis] + handle.size[axis] / 2.0 - field.pos[axis]) as i32);
        (field, handle.bg_color, center)
    });
    let kinds = PICKER_PARTS.map(|part| GpuPrimitive::pack_kind_and_offset(PRIM_KIND_COLOR_FIELD, part));
    assert_eq!([square.0, hues.0, alphas.0].map(|field| field.kind_and_offset), kinds);
    assert_eq!([square.0.pos, square.0.size], [[8.0, 8.0], [200.0, 100.0]]);
    assert_eq!([hues.0.pos, hues.0.size], [[8.0, 124.0], [200.0, 14.0]]);
    assert_eq!([square.0.bg_color, alphas.0.bg_color], [0xFF00_FFFF, RGBA | 0xFF]);
    assert_eq!([square.1, hues.1, alphas.1], [RGBA | 0xFF, 0xFF00_FFFF, RGBA | 0xFF]);
    assert_eq!([square.2, hues.2, alphas.2], [[150, 20], [166, 7], [100, 7]]);

    assert_eq!(solver.calculate_field_permille(1, [0, 0]), [0, 0]);
    assert_eq!(solver.calculate_field_permille(1, [108, 58]), [500, 500]);
    assert_eq!(solver.calculate_field_permille(1, [900, 900]), [1000, 1000]);
    assert_eq!(solver.calculate_field_permille(4, [400, 400]), [0, 0]);
    assert_eq!(solver.calculate_field_permille(5, [400, 400]), [1000, 0]);
}

// Catches a block of a color field or of a slider read from the words the conversion to a scale wrote, where the
// sizing block of a record that overlaps it changes the part its value goes by after Pass 0 checked it
#[test]
fn a_value_block_under_the_sizing_block_of_another_record_reads_as_pass0_checked_it_at_a_scale() {
    const SLIDER_WORD: u32 = 7;
    let mut arena = TestArena::new();
    let mut solver = LayoutSolver::new();
    solver.set_scale(2000);
    let color = [EXT_MORE, EXT_COLOR_FIELD, EXT_SIZING, COLOR_FIELD_ALPHA, 0, 0, 0];
    let slider = [EXT_MORE, EXT_SLIDER, EXT_SIZING, SLIDER_WORD, 0, 0, 0];
    let record_bytes = arena.write_ext_table(&[color, slider].concat());
    let build_child = |layout_flags: u32, ext_index: u32| UiElement {
        parent_index: 0,
        layout_flags,
        width: 20,
        height: 20,
        ext_index,
        ..Default::default()
    };
    let elements = [
        build_column_root(),
        build_child(PIXELS_LEAF, 1),
        build_child(0, 3),
        build_child(0, 8),
        build_child(0, 10),
    ];
    arena.capture(&mut solver, &elements, record_bytes).unwrap();
    let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
    solver.solve(
        ClipRect::from_viewport(0, 0, 800, 600),
        &ScrollStates::default(),
        -1,
        -1,
        0,
        None,
        None,
        &mut DeterministicFonts::default(),
        &mut prims,
    );
    assert_eq!(solver.find_color_block(1), Some([EXT_SIZING, COLOR_FIELD_ALPHA]));
    assert_eq!(solver.find_slider_block(3), Some([EXT_SIZING, SLIDER_WORD]));
}

// Catches a handle drawn after its field used up the pixel budget of the frame
#[test]
fn a_color_field_that_uses_up_the_pixel_budget_drops_its_handle() {
    let mut arena = TestArena::new();
    let mut solver = LayoutSolver::new();
    let record_bytes = arena.write_ext_table(&[EXT_MORE, EXT_COLOR_FIELD, 0x0000_00FF, COLOR_FIELD_SQUARE]);
    let part = UiElement {
        parent_index: 0,
        layout_flags: PIXELS_LEAF | LAYOUT_EXPAND_W | LAYOUT_EXPAND_H | PLACEMENT_OVERLAY << PLACEMENT_SHIFT,
        ext_index: 1,
        ..Default::default()
    };
    let mut elements = vec![UiElement {
        layout_flags: CONTAINER_COL | LAYOUT_EXPAND_W | LAYOUT_EXPAND_H,
        ..build_column_root()
    }];
    elements.extend([part; 2 * MAX_DRAWN_VIEW_AREAS as usize]);
    arena.capture(&mut solver, &elements, record_bytes).unwrap();
    let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
    let solved = solver.solve(
        ClipRect::from_viewport(0, 0, 640, 480),
        &ScrollStates::default(),
        -1,
        -1,
        0,
        None,
        None,
        &mut DeterministicFonts::default(),
        &mut prims,
    );
    assert!(solved.is_past_pixel_budget);
    assert_eq!(solved.emitted_primitives, 2 * MAX_DRAWN_VIEW_AREAS as usize - 1);
    let last = prims[solved.emitted_primitives - 1];
    assert_eq!(last.kind_and_offset >> 24, PRIM_KIND_COLOR_FIELD);
}

// Catches a handle whose place across a side of more than two million pixels is worked out in 32 bits
#[test]
fn a_color_field_stretched_past_two_million_pixels_places_its_handle() {
    const TALL_BOXES: usize = 40;
    let mut arena = TestArena::new();
    let mut solver = LayoutSolver::new();
    let record_bytes = arena.write_ext_table(&[EXT_MORE, EXT_COLOR_FIELD, 0x0000_00FF, COLOR_FIELD_SQUARE]);
    let child_of = |parent_index: u32| UiElement {
        parent_index,
        ..Default::default()
    };
    let mut elements = vec![
        child_of(u32::MAX),
        UiElement {
            layout_flags: CONTAINER_ROW,
            ..child_of(0)
        },
        child_of(1),
    ];
    elements.extend(
        [UiElement {
            height: u16::MAX,
            ..child_of(2)
        }; TALL_BOXES],
    );
    let part = elements.len();
    elements.push(UiElement {
        layout_flags: PIXELS_LEAF | LAYOUT_EXPAND_H,
        padding: [8; 4],
        width: 100,
        ext_index: 1,
        ..child_of(1)
    });
    arena.capture(&mut solver, &elements, record_bytes).unwrap();
    let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
    let solved = solver.solve(
        ClipRect::from_viewport(0, 0, 800, 600),
        &ScrollStates::default(),
        -1,
        -1,
        0,
        None,
        None,
        &mut DeterministicFonts::default(),
        &mut prims,
    );
    assert!(solver.node_rect(part).h > i32::MAX / 1000);
    let drawn = &prims[..solved.emitted_primitives];
    let field = (drawn.iter())
        .position(|primitive| primitive.kind_and_offset >> 24 == PRIM_KIND_COLOR_FIELD)
        .unwrap();
    let handle_center = drawn[field + 1].pos[1] + drawn[field + 1].size[1] / 2.0;
    assert_eq!(handle_center, drawn[field].pos[1] + drawn[field].size[1]);
}

// Catches a disclosure that writes its body while closed, puts its body beside its header inside a row, or leaves its
// header without A11Y_EXPANDED while open, and a link without its role, its underline or the Pointer of a pressable control
#[test]
fn a_disclosure_holds_its_body_under_its_header_while_open_and_a_link_takes_the_pointer() {
    for expanded in [false, true] {
        let mut solver = LayoutSolver::new();
        let mut ui = solver.begin_host_frame(0);
        ui.container(Style::new().row().w(400), |ui| {
            ui.disclosure(CARD, "More", expanded, |ui| ui.text(Style::new(), "body"));
            ui.link(CARD_BUTTON, Style::new(), "link");
        });
        solve_painted(&mut solver, NO_POINTER, 0);
        let elements = solver.elements();
        let header = find_element(&solver, CARD);
        let a11y_flags = elements[header].a11y_flags;
        let open_flag = if expanded { A11Y_EXPANDED } else { 0 };
        assert_eq!(
            a11y_flags & (A11Y_EXPANDABLE | A11Y_EXPANDED),
            A11Y_EXPANDABLE | open_flag
        );
        let body = (0..elements.len()).find(|&index| solver.element_text(index) == "body");
        assert_eq!(body.is_some(), expanded);
        if let Some(body) = body {
            let [header, body] = [header, body].map(|index| solver.node_rect(index));
            assert!(body.y >= header.y + header.h && body.x < header.x + header.w);
        }
        let link = find_element(&solver, CARD_BUTTON);
        assert_eq!(elements[link].role, ROLE_LINK);
        assert_ne!(elements[link].font_size & FONT_UNDERLINE, 0);
        let [pointer_x, pointer_y] = calculate_center(&solver, link);
        let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
        let viewport = ClipRect::from_viewport(0, 0, 400, 300);
        let solved = solver.solve(
            viewport,
            &ScrollStates::default(),
            pointer_x,
            pointer_y,
            0,
            None,
            None,
            &mut DeterministicFonts::default(),
            &mut prims,
        );
        assert!(solved.is_hot_pressable);
    }
}

// Catches a radio or a slider of nak-ui written without the role by which the Host gives a group one Tab stop and hands
// a slider its keys
#[test]
fn the_radios_of_a_group_take_one_tab_stop_and_the_slider_after_them_takes_its_keys() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    let sizes = [0, 1, 2].map(|index| item_id("size", index));
    ui.container(Style::new().col().w(300), |ui| {
        ui.container(Style::new().col().radio_group(), |ui| {
            for (index, &size) in sizes.iter().enumerate() {
                ui.radio(size, "size", index == 1);
            }
        });
        ui.slider(SLIDER, &mut 500);
    });
    assert_eq!(solver.find_next_focus(0, false), Some(sizes[1]));
    assert_eq!(solver.find_next_focus(sizes[1], false), Some(SLIDER));
    assert_eq!(solver.find_radio_group_step(sizes[1], false), Some((sizes[2], false)));
    assert_eq!(solver.find_focusable_role(SLIDER), Some(ROLE_SLIDER));
}

// Catches a disabled control that loses its own cursor hint, the hint of a card that reaches a disabled control inside it,
// and a frame of a guest or of the host whose hints the Host never looks up.
#[test]
fn a_cursor_hint_reaches_the_children_of_its_element_and_a_disabled_control_keeps_its_own() {
    let write = |ui: &mut Ui<&mut LayoutSolver>| {
        ui.container(Style::new().col().w(200).cursor(Cursor::Pointer), |ui| {
            ui.text(Style::new().h(20), "card");
            ui.text(Style::new().id(DISABLED_ID).h(20), "off");
            let blocked = Style::new().id(DISABLED_ID).h(20);
            ui.text(blocked.cursor(Cursor::NotAllowed), "blocked");
        });
    };
    for is_guest in [false, true] {
        let mut solver = LayoutSolver::new();
        if is_guest {
            capture_host_frame(&mut solver, write);
        } else {
            write(&mut solver.begin_host_frame(0));
        }
        solve_at(&mut solver, 400, 0);
        let cursors = [10, 30, 50].map(|y| solver.find_cursor_at(10, y));
        assert_eq!(cursors, [CURSOR_POINTER, CURSOR_AUTO, CURSOR_NOT_ALLOWED]);
    }
}

// Catches a style with border sides and no other record that loses them, a side that Pass 0 refuses or that never reaches
// the primitive from a guest frame or from the host sink, and a plain border that stops drawing all four sides.
#[test]
fn the_border_sides_of_a_style_reach_the_primitive_of_its_box() {
    let write = |ui: &mut Ui<&mut LayoutSolver>| {
        ui.container(Style::new().col().w(200), |ui| {
            ui.element(Style::new().w(100).h(20).border(PAINT_BORDER, 1));
            ui.element(Style::new().w(100).h(20).border_bottom(PAINT_BORDER, 1));
            let corner = Style::new().w(100).h(20).border_top(PAINT_BORDER, 2);
            ui.element(corner.border_left(PAINT_BORDER, 2).cursor(Cursor::Pointer));
        });
    };
    let pack = GpuPrimitive::pack_border_width_and_sides;
    for is_guest in [false, true] {
        let mut solver = LayoutSolver::new();
        if is_guest {
            capture_host_frame(&mut solver, write);
        } else {
            write(&mut solver.begin_host_frame(0));
        }
        let boxes = collect_boxes(&solve_painted(&mut solver, NO_POINTER, 0));
        let borders: Vec<_> = boxes.iter().map(|prim| prim.border_width_and_sides).collect();
        assert_eq!(
            borders,
            [pack(1, 0), pack(1, BORDER_BOTTOM), pack(2, BORDER_TOP | BORDER_LEFT)]
        );
    }
}

// Catches a disabled button that lights the card around it, shows the card as pressable, hands its own id or the
// ids of its ancestors to the guest as a hover, or hit tests as the card, a card that stops lighting beside it,
// and a host frame that takes the id of a disabled button of the bar as its hot id.
#[test]
fn a_disabled_button_leaves_the_card_around_it_at_rest_and_the_card_lights_beside_it() {
    let lit = Paint::new().border(PAINT_BORDER, 2);
    let pressed = Paint::new().bg(PAINT_ACTIVE_BG);
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().col().pad(8), |ui| {
        let card = Style::new()
            .row()
            .pad(8)
            .gap(8)
            .bg(PAINT_REST_BG)
            .id(CARD)
            .takes_pointer();
        ui.container(card.hover(lit).active(pressed), |ui| {
            ui.button(DISABLED_ID, "off", Variant::Secondary);
            ui.text(Style::new().font_size(14).text_color(HOST_TEXT_COLOR), "beside");
        });
    });
    let rest = collect_boxes(&solve_painted(&mut solver, NO_POINTER, 0));
    let [on_button, beside] = [2, 3].map(|index| calculate_center(&solver, index));
    let [pointer_x, pointer_y] = on_button;
    assert_eq!(solver.find_hot_id(pointer_x, pointer_y), DISABLED_ID);
    assert_eq!(solver.collect_hover_ids(pointer_x, pointer_y), [0; FRAME_HOVER_IDS]);
    let [card, button] = rest[..] else {
        panic!("two boxes, {rest:?}");
    };
    let lit_card = GpuPrimitive {
        border_color: PAINT_BORDER,
        border_width_and_sides: 2,
        ..card
    };
    let mut solve_at = |[pointer_x, pointer_y]: [i32; 2]| {
        let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
        let viewport = ClipRect::from_viewport(0, 0, 400, 300);
        let solved = solver.solve(
            viewport,
            &ScrollStates::default(),
            pointer_x,
            pointer_y,
            0,
            None,
            None,
            &mut DeterministicFonts::default(),
            &mut prims,
        );
        let boxes = collect_boxes(&prims[..solved.emitted_primitives]);
        (boxes, solved.is_hot_pressable)
    };
    assert_eq!(solve_at(on_button), (rest.clone(), false));
    assert_eq!(solve_at(beside), (vec![lit_card, button], true));
    let mut ui = solver.begin_host_frame(DISABLED_ID);
    assert!(!ui.is_hovered(DISABLED_ID));
}

// Catches a spacer that sets expand_h or draws a primitive or leaves free width before the trailing sibling, and
// a checkbox whose empty label adds a gap or whose unchecked state draws a glyph or whose disabled form loses
// DISABLED_ID or its enabled size.
#[test]
fn spacer_pushes_trailing_siblings_and_checkbox_sizes_and_fades_its_states() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    let palette = ui.palette;
    ui.container(Style::new().col().expand_w().gap(8), |ui| {
        ui.container(Style::new().row().expand_w().gap(8), |ui| {
            ui.checkbox(TOGGLE_OFF, "", false);
            ui.spacer();
            ui.checkbox(TOGGLE_ON, "Done", true);
        });
        ui.checkbox(DISABLED_ID, "Done", true);
    });
    let elements = solver.elements();
    let spacer_index = 4;
    assert_eq!(elements[spacer_index].layout_flags, LAYOUT_EXPAND_W);
    let [bare, enabled, disabled] = [find_element(&solver, TOGGLE_OFF), find_element(&solver, TOGGLE_ON), 9];
    assert_eq!(elements[disabled].id, DISABLED_ID);
    let ext_index = elements[disabled].ext_index as usize;
    assert_eq!(solver.frame.ext_words[ext_index - 1], NOT_ALLOWED_RECORD);
    let fade = |color| with_alpha(color, DISABLED_ALPHA);
    assert_eq!(
        [
            elements[disabled + 1].bg_color,
            elements[disabled + 2].text_color,
            elements[disabled + 3].text_color,
        ],
        [
            fade(palette.primary),
            fade(palette.on_primary),
            fade(palette.text_muted),
        ]
    );
    let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
    for view_w in [400, 280] {
        let viewport = ClipRect::from_viewport(0, 0, view_w, 200);
        let solved = solver.solve(
            viewport,
            &ScrollStates::default(),
            -1,
            -1,
            0,
            None,
            None,
            &mut DeterministicFonts::default(),
            &mut prims,
        );
        let box_size = i32::from(CHECKBOX_SIZE);
        let bare_rect = solver.node_rect(bare);
        assert_eq!([bare_rect.w, bare_rect.h], [box_size, box_size]);
        let enabled_rect = solver.node_rect(enabled);
        let disabled_rect = solver.node_rect(disabled);
        assert_eq!([enabled_rect.w, enabled_rect.h], [disabled_rect.w, disabled_rect.h]);
        assert_eq!(enabled_rect.x + enabled_rect.w, view_w);
        assert_eq!(
            solver.node_rect(spacer_index).w,
            view_w - box_size - enabled_rect.w - 16
        );
        // Three checkbox boxes plus two check marks plus eight glyph primitives for the two "Done" labels, and
        // zero primitives from the spacer or the unchecked mark.
        assert_eq!(solved.emitted_primitives, 13);
    }
    let tight = ClipRect::from_viewport(0, 0, 40, 200);
    solver.solve(
        tight,
        &ScrollStates::default(),
        -1,
        -1,
        0,
        None,
        None,
        &mut DeterministicFonts::default(),
        &mut prims,
    );
    assert_eq!(solver.node_rect(spacer_index).w, 0);
}

// Catches an icon_button that ignores its variant, a button with an id of 0 that turns disabled and swallows its parent
// card click, and a Ui that lets DISABLED_ID answer as hovered.
#[test]
fn icon_button_takes_its_variant_and_id_0_delegates_to_its_card_while_disabled_id_answers_false() {
    let mut solver = LayoutSolver::new();
    let frame = FrameContext {
        hover_ids: [DISABLED_ID, 0, 0, 0, 0, 0],
        ..FrameContext::default()
    };
    let mut ui = Ui::new(&mut solver, &frame);
    let palette = ui.palette;
    assert!(!ui.is_hovered(DISABLED_ID));
    ui.container(Style::new().col().gap(8), |ui| {
        let card = Style::new()
            .row()
            .pad(8)
            .gap(8)
            .bg(PAINT_REST_BG)
            .id(CARD)
            .takes_pointer();
        ui.container(card.hover(Paint::new().bg(PAINT_HOVER_BG)), |ui| {
            ui.button(0, "Open", Variant::Secondary);
            ui.icon_button(CARD_BUTTON, icon::PLUS, Variant::Secondary);
        });
    });
    let icon_index = find_element(&solver, CARD_BUTTON);
    let icon_element = solver.elements()[icon_index];
    assert_eq!(icon_element.font_size, ICON_FONT_SIZE);
    assert_eq!(icon_element.bg_color, palette.surface);
    assert_eq!(icon_element.border_color, palette.border);
    solve_painted(&mut solver, NO_POINTER, 0);
    let icon_rect = solver.node_rect(icon_index);
    let square = i32::from(BUTTON_HEIGHT);
    assert_eq!([icon_rect.w, icon_rect.h], [square, square]);
    let [on_passive_button, _] = [2, icon_index].map(|index| calculate_center(&solver, index));
    assert_eq!(solver.find_hot_id(on_passive_button[0], on_passive_button[1]), CARD);
    let hovered = solve_painted(&mut solver, on_passive_button, 0);
    let card_rect = solver.node_rect(1);
    assert_eq!(find_box(&hovered, card_rect).bg_color, PAINT_HOVER_BG);
}

// Catches a hover walk that tests only the element under the pointer for `DISABLED_ID`, so a control with an id
// inside a disabled container hands the id of the container to the guest as a hover and lights the card past it.
#[test]
fn a_disabled_container_hides_itself_and_the_card_past_it_from_the_hover_of_a_control_inside_it() {
    let lit = Paint::new().border(PAINT_BORDER, 2);
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().col().pad(8), |ui| {
        let card = Style::new().row().pad(8).bg(PAINT_REST_BG).id(CARD).takes_pointer();
        ui.container(card.hover(lit), |ui| {
            let off = ui.style_button(DISABLED_ID, Variant::Ghost).h(60).pad(8);
            ui.container(off, |ui| {
                ui.button(CARD_BUTTON, "on", Variant::Secondary);
            });
        });
    });
    let rest = collect_boxes(&solve_painted(&mut solver, NO_POINTER, 0));
    let [pointer_x, pointer_y] = calculate_center(&solver, 3);
    assert_eq!(solver.find_hot_id(pointer_x, pointer_y), CARD_BUTTON);
    let mut hover_ids = [0; FRAME_HOVER_IDS];
    hover_ids[0] = CARD_BUTTON;
    assert_eq!(solver.collect_hover_ids(pointer_x, pointer_y), hover_ids);
    let lit_boxes = collect_boxes(&solve_painted(&mut solver, [pointer_x, pointer_y], 0));
    assert_eq!(lit_boxes.len(), rest.len());
    assert_eq!(lit_boxes[0], rest[0]);
    assert_ne!(lit_boxes.last(), rest.last());
}

// Catches a named child that takes the pointer from the target around it, which leaves the target out of the hit test,
// its pressed paint off and its press not pressable, and a hover paint of the named child that stays off while the target
// is hovered.
#[test]
fn a_named_child_inside_a_target_passes_the_pointer_to_the_target_and_lights_with_it() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().col().pad(8), |ui| {
        let card = Style::new().row().pad(8).bg(PAINT_REST_BG).id(CARD).takes_pointer();
        let pressed = Paint::new().bg(PAINT_ACTIVE_BG);
        ui.container(card.hover(Paint::new().bg(PAINT_HOVER_BG)).active(pressed), |ui| {
            let child = Style::new().w(40).h(20).bg(PAINT_REST_BG).id(ROW);
            ui.element(child.hover(Paint::new().border(PAINT_BORDER, 2)));
        });
    });
    let rest = collect_boxes(&solve_painted(&mut solver, NO_POINTER, 0));
    let [card, child] = rest[..] else {
        panic!("two boxes, {rest:?}");
    };
    let on_child = calculate_center(&solver, 2);
    assert_eq!(solver.find_hot_id(on_child[0], on_child[1]), CARD);
    let lit_child = GpuPrimitive {
        border_color: PAINT_BORDER,
        border_width_and_sides: 2,
        ..child
    };
    let [hovered_card, pressed_card] =
        [PAINT_HOVER_BG, PAINT_ACTIVE_BG].map(|bg_color| GpuPrimitive { bg_color, ..card });
    assert_eq!(
        collect_boxes(&solve_painted(&mut solver, on_child, 0)),
        [hovered_card, lit_child]
    );
    assert_eq!(
        collect_boxes(&solve_painted(&mut solver, on_child, CARD)),
        [pressed_card, lit_child]
    );
    let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
    let solved = solver.solve(
        ClipRect::from_viewport(0, 0, 400, 300),
        &ScrollStates::default(),
        on_child[0],
        on_child[1],
        0,
        None,
        None,
        &mut DeterministicFonts::default(),
        &mut prims,
    );
    assert!(solved.is_hot_pressable);
}

// Catches a target without an id that lets the pointer through to the named target painted beneath it, and a hover walk
// that leaves a target without an id out, which keeps its own hover paint off.
#[test]
fn a_target_without_an_id_over_a_named_target_takes_the_pointer_and_lights_its_own_hover() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().col().pad(8), |ui| {
        let below = Style::new().w(200).h(100).bg(PAINT_REST_BG).id(CARD).takes_pointer();
        ui.element(below.hover(Paint::new().bg(PAINT_HOVER_BG)));
        let cover = Style::new().overlay().w(200).h(100).bg(PAINT_REST_BG).takes_pointer();
        ui.element(cover.hover(Paint::new().border(PAINT_BORDER, 2)));
    });
    let rest = collect_boxes(&solve_painted(&mut solver, NO_POINTER, 0));
    let [below, cover] = rest[..] else {
        panic!("two boxes, {rest:?}");
    };
    let [pointer_x, pointer_y] = calculate_center(&solver, 2);
    assert_eq!(solver.find_hot_index(pointer_x, pointer_y), Some(2));
    assert_eq!(solver.find_hot_id(pointer_x, pointer_y), 0);
    let lit_cover = GpuPrimitive {
        border_color: PAINT_BORDER,
        border_width_and_sides: 2,
        ..cover
    };
    assert_eq!(
        collect_boxes(&solve_painted(&mut solver, [pointer_x, pointer_y], 0)),
        [below, lit_cover]
    );
}

// Catches a hover walk that hands the guest the id of a named box between two targets, and one that hands it the 0 of a
// target without an id ahead of the target around it.
#[test]
fn the_hover_ids_leave_out_a_named_box_and_a_target_without_an_id() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().col().pad(8), |ui| {
        let outer = Style::new().col().pad(8).gap(8).id(CARD).takes_pointer();
        ui.container(outer, |ui| {
            ui.container(Style::new().pad(8).id(ROW), |ui| {
                ui.element(Style::new().w(40).h(20).id(CARD_BUTTON).takes_pointer());
            });
            ui.element(Style::new().w(40).h(20).takes_pointer());
        });
    });
    solve_painted(&mut solver, NO_POINTER, 0);
    let [on_inner, on_unnamed] = [3, 4].map(|index| calculate_center(&solver, index));
    assert_eq!(
        solver.collect_hover_ids(on_inner[0], on_inner[1]),
        [CARD_BUTTON, CARD, 0, 0, 0, 0]
    );
    assert_eq!(
        solver.collect_hover_ids(on_unnamed[0], on_unnamed[1]),
        [CARD, 0, 0, 0, 0, 0]
    );
}

// Catches a text input or a top layer of the placement 5 without the bit that lets a press reach the target beneath it, and
// a hover layer that takes the press from the target beneath it.
#[test]
fn a_text_input_and_a_top_layer_take_the_pointer_by_their_kind_and_a_hover_layer_lets_it_through() {
    let mut arena = TestArena::new();
    let mut solver = LayoutSolver::new();
    let root = UiElement {
        parent_index: u32::MAX,
        layout_flags: CONTAINER_COL,
        ..UiElement::default()
    };
    let card = UiElement {
        id: CARD,
        parent_index: 0,
        layout_flags: CONTAINER_COL,
        width: 300,
        height: 200,
        padding: [60, 8, 8, 8],
        a11y_flags: A11Y_TAKES_POINTER,
        ..UiElement::default()
    };
    let layer = |id: u64, placement: u32| UiElement {
        id,
        parent_index: 1,
        layout_flags: placement << PLACEMENT_SHIFT | LAYER_ALIGN_INSIDE,
        width: 40,
        height: 40,
        ..UiElement::default()
    };
    let field = UiElement {
        id: FIELD,
        parent_index: 1,
        layout_flags: TEXT_INPUT_LEAF,
        text_offset: arena.layout.data_offset,
        text_len: 4,
        width: 100,
        height: 20,
        ..UiElement::default()
    };
    let elements = [root, card, layer(MENU_PANEL, PLACEMENT_TOP_LAYER), field];
    arena.capture(&mut solver, &elements, 0).unwrap();
    solve_in_view_at(&mut solver, &ScrollStates::default());
    for (index, id) in [(2, MENU_PANEL), (3, FIELD)] {
        let [x, y] = calculate_center(&solver, index);
        assert_eq!(solver.find_hot_id(x, y), id);
    }

    let elements = [root, card, layer(MENU_PANEL, PLACEMENT_TOP_LAYER_HOVER), field];
    arena.capture(&mut solver, &elements, 0).unwrap();
    solver.set_shown_tooltip(Some(TooltipTrigger {
        index: 1,
        id: CARD,
        is_cut_text: false,
        line: 0,
    }));
    solve_in_view_at(&mut solver, &ScrollStates::default());
    let on_tooltip = calculate_center(&solver, 2);
    assert!(!solver.node_clip(2).is_empty());
    assert_eq!(solver.find_hot_id(on_tooltip[0], on_tooltip[1]), CARD);
}

// Catches a builder that resets the parts set before it, a bound or a length written into the other half of its word or
// into another word, a merge that drops a paint block, a bound, a track or a length of its base, mixes a new bound with
// the one of its base or keeps a block that `Paint::NONE` removed, a record left with no component, a name, a `cq_of` or a
// `cq_linear` with no length that writes a record, a `cq_pad_xy` whose full sides are other than those of `pad_xy` or whose
// floor sides take the place of the full ones, a `cq_w` or a `cq_h` with a floor of 0 that Pass 0 refuses, a Style with nothing
// new that names another record than its base, and buttons with one sized style that write their record twice.
#[test]
fn a_style_sets_each_part_of_its_record_in_any_order_on_top_of_the_record_it_names() {
    let lit = Paint::new().bg(PAINT_HOVER_BG);
    let pressed = Paint::new().bg(PAINT_ACTIVE_BG);
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    let palette = ui.palette;
    ui.container(Style::new().col(), |ui| {
        let sized = Style::new()
            .row()
            .hover(lit)
            .min_w(80)
            .active(pressed)
            .max_w(400)
            .cq_name(INNER_TRACK)
            .cq_pad(2, 4)
            .cq_w(60, 100)
            .cq_track(CQ_FLOOR, CQ_CEIL)
            .min_h(20)
            .cq_linear()
            .id(CARD)
            .max_h(60);
        let reordered = Style::new()
            .max_h(60)
            .id(CARD)
            .cq_linear()
            .min_h(20)
            .cq_track(CQ_FLOOR, CQ_CEIL)
            .cq_w(60, 100)
            .cq_pad(2, 4)
            .cq_name(INNER_TRACK)
            .max_w(400)
            .active(pressed)
            .min_w(80)
            .hover(lit)
            .row();
        ui.element(sized);
        ui.element(reordered);
        for index in 0..2 {
            let button = ui.style_button(item_id("sized_button", index), Variant::Secondary);
            ui.element(button.min_w(120));
        }
        let button = ui.style_button(CARD_BUTTON, Variant::Secondary);
        ui.element(button);
        ui.element(button.hover(lit));
        ui.element(button.hover(Paint::NONE));
        ui.element(button.hover(Paint::NONE).active(Paint::NONE));
        ui.element(button.hover(Paint::NONE).active(Paint::NONE).max_h(40));
        ui.element(button.min_w(0));
        let baked = Style::new().hover(lit).active(pressed);
        let baked = baked.min_w(100).max_w(300).min_h(20).max_h(50);
        let baked = ui.bake(baked.cq_pad(3, 6).cq_h(30, 40));
        let kept = baked.active(Paint::NONE).min_w(140).max_h(70);
        ui.element(kept.cq_gap(5, 9));
        ui.element(Style::new().cq_name(OUTER_TRACK));
        ui.element(Style::new().cq_of(OUTER_TRACK));
        ui.element(Style::new().cq_linear());
        ui.element(Style::new().cq_pad_xy([3, 7], [5, 9]));
        ui.element(Style::new().cq_w(0, 10).cq_h(0, 10));
    });
    let hover = EXT_HOVER_PAINT | EXT_PAINT_BG << EXT_HOVER_FIELDS_SHIFT;
    let active = EXT_ACTIVE_PAINT | EXT_PAINT_BG << EXT_ACTIVE_FIELDS_SHIFT;
    let [lit, pressed] = [[PAINT_HOVER_BG, 0, 0, 0], [PAINT_ACTIVE_BG, 0, 0, 0]];
    let [rest_hover, rest_active] = [[palette.surface_hover, 0, 0, 0], [palette.surface_active, 0, 0, 0]];
    let track = u32::from(CQ_FLOOR) | u32::from(CQ_CEIL) << 16;
    let flags = |flags: u8| u32::from(flags) << CQ_LERP_FLAGS_SHIFT;
    let records = [1, 3, 5, 6, 7, 8, 9, 11].map(|index| read_record(&solver, index).to_vec());
    let expected = [
        [
            &[hover | active | EXT_SIZING | EXT_CQ_LERP | EXT_CQ_TRACK][..],
            &lit,
            &pressed,
            &[80 | 400 << 16, 20 | 60 << 16, 0, 0],
            &[
                2 | 2 << 16,
                2 | 2 << 16,
                0,
                flags(CQ_LERP_PADDING | CQ_LERP_LINEAR | CQ_LERP_WIDTH),
                60,
                0,
            ],
            &[track, INNER_TRACK.into()],
        ]
        .concat(),
        [
            &[hover | active | EXT_SIZING][..],
            &rest_hover,
            &rest_active,
            &[120, 0, 0, 0],
        ]
        .concat(),
        [&[hover | active][..], &rest_hover, &rest_active].concat(),
        [&[hover | active][..], &lit, &rest_active].concat(),
        [&[active][..], &rest_active].concat(),
        Vec::new(),
        vec![EXT_SIZING, 0, 40 << 16, 0, 0],
        [
            &[hover | EXT_SIZING | EXT_CQ_LERP][..],
            &lit,
            &[140 | 300 << 16, 20 | 70 << 16, 0, 0],
            &[
                3 | 3 << 16,
                3 | 3 << 16,
                5,
                flags(CQ_LERP_PADDING | CQ_LERP_GAP | CQ_LERP_HEIGHT),
                30 << 16,
                0,
            ],
        ]
        .concat(),
    ];
    assert_eq!(records, expected);
    let elements = solver.elements();
    assert_eq!(elements[1], elements[2]);
    let [first, second, base, kept] = [3, 4, 5, 10].map(|index| elements[index].ext_index);
    assert_eq!([first, kept], [second, base]);
    let bare = [12, 13, 14].map(|index| elements[index].ext_index);
    assert_eq!(bare, [0; 3]);
    assert_eq!(elements[15].padding, [9, 7, 9, 7]);
    let sides = [5 | 3 << 16, 5 | 3 << 16, 0, flags(CQ_LERP_PADDING), 0, 0];
    assert_eq!(read_record(&solver, 15), [&[EXT_CQ_LERP][..], &sides].concat());
    let sizes = [0, 0, 0, flags(CQ_LERP_WIDTH | CQ_LERP_HEIGHT), 1 | 1 << 16, 0];
    assert_eq!(read_record(&solver, 16), [&[EXT_CQ_LERP][..], &sizes].concat());
    assert_eq!(solver.frame.ext_words.len(), 110);
}

// Catches a bake that writes a copy of the record of a component for every element of a loop once the index of the records
// is full, and a bake that drops a track name or a `cq_of` laid over a baked record
#[test]
fn a_style_that_adds_nothing_keeps_its_record_and_a_name_merges_over_a_baked_record() {
    let bounds = (MAX_EXT_INDEX_RECORDS + 1) as u16;
    let buttons = 50;
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new(), |ui| {
        for width in 1..=bounds {
            ui.element(Style::new().min_w(width));
        }
        for index in 0..buttons {
            let button = ui.style_button(item_id("button", index), Variant::Primary);
            ui.text(button.when(false, |style| style.min_w(120)), "Go");
        }
        let track = ui.bake(Style::new().cq_track(100, 400));
        ui.element(track.cq_name(1));
        let padding = ui.bake(Style::new().cq_pad(100, 20));
        ui.element(padding.cq_of(2));
    });
    let first_button = 1 + usize::from(bounds);
    let button_ext_index = solver.elements()[first_button].ext_index;
    let button_records = (first_button..first_button + buttons as usize)
        .filter(|&index| solver.elements()[index].ext_index != button_ext_index)
        .count();
    assert_eq!(button_records, 0);
    let named = first_button + buttons as usize;
    assert_eq!(read_record(&solver, named)[..3], [EXT_CQ_TRACK, 100 | 400 << 16, 1]);
    let of_track = read_record(&solver, named + 1);
    assert_eq!([of_track[0], of_track[6]], [EXT_CQ_LERP, 2]);
}

// Catches a search of the ext table that steps over a record with a `mask2` by its first mask and lands inside its link
// block, two links that share one record, and a style laid over a link that drops its target.
#[test]
fn a_bound_after_a_link_finds_its_record_and_a_style_over_a_link_keeps_its_target() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new(), |ui| {
        ui.link_to(id("first"), Style::new(), "First", "/a");
        ui.link_to(id("second"), Style::new(), "Second", "/a");
        ui.element(Style::new().min_w(7).id(id("bound")));
        ui.element(Style::new().min_w(7).id(id("same_bound")));
        let card = ui.with_link(id("card"), Style::new().pad(4), "/b");
        ui.element(card.min_w(10));
    });
    let [first, second, bound, same_bound, card] =
        ["first", "second", "bound", "same_bound", "card"].map(|name| find_element(&solver, id(name)));
    let ext_index = |index: usize| solver.elements()[index].ext_index;
    assert_ne!(ext_index(first), ext_index(second));
    assert_eq!(ext_index(bound), ext_index(same_bound));
    let targets = [first, second, card].map(|index| solver.find_link(index));
    assert_eq!(targets, [Some(Ok("/a")), Some(Ok("/a")), Some(Ok("/b"))]);
    let card_record = read_record(&solver, card);
    assert_eq!(card_record[1] & 0xFFFF, 10);
}

// Catches a link of either kind whose text a selection that crosses it leaves out of the copy
#[test]
fn a_selection_across_links_copies_their_text() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().row(), |ui| {
        ui.text(Style::new(), "Read ");
        ui.link_to(id("host"), Style::new(), "the guide", "/guide");
        ui.text(Style::new(), " or ");
        ui.link(id("guest"), Style::new(), "the notes");
    });
    solve_at(&mut solver, 800, 0);
    let count = solver.elements().len();
    let selection = TextSelection {
        anchor: TextPos {
            element_index: 0,
            byte_offset: 0,
        },
        focus: TextPos {
            element_index: count - 1,
            byte_offset: usize::MAX,
        },
        element_count: count,
    };
    let copied = solver.collect_selected_text(selection).unwrap();
    assert!(copied.contains("the guide") && copied.contains("the notes"), "{copied}");
}

// Catches a link of the Host that loses its target, an invalid target that fails the frame where it keeps the View, a
// target past `MAX_ROUTE_BYTES` from `nak-ui` taken as valid, and a link block on an element other than a link of the
// Host kept as a link, a link that does not take the pointer among them.
#[test]
fn pass0_copies_the_target_of_a_host_link_and_marks_an_invalid_one_without_failing_the_frame() {
    let mut arena = TestArena::new();
    let rodata = arena.layout.rodata_offset;
    arena.write_bytes(rodata, b"/gallery\xFF\xFE");
    let block = |offset: u32, len: u32| [EXT_MORE, EXT_LINK, offset, len];
    let past = MAX_ROUTE_BYTES as u32 + 1;
    let table = [block(rodata, 8), block(0, 0), block(0, past), block(rodata + 8, 2)].concat();
    let table_bytes = arena.write_ext_table(&table);
    let element = |id: u64, role: u8, record: u32| UiElement {
        id,
        parent_index: 0,
        role,
        ext_index: 1 + 4 * record,
        a11y_flags: A11Y_TAKES_POINTER,
        ..UiElement::default()
    };
    let elements = [
        UiElement {
            parent_index: u32::MAX,
            ..UiElement::default()
        },
        element(1, ROLE_LINK, 0),
        element(2, ROLE_LINK, 1),
        element(3, ROLE_LINK, 2),
        element(4, ROLE_LINK, 3),
        element(5, ROLE_BUTTON, 0),
        element(DISABLED_ID, ROLE_LINK, 0),
        element(0, ROLE_LINK, 0),
        UiElement {
            a11y_flags: 0,
            ..element(6, ROLE_LINK, 0)
        },
    ];
    let mut solver = LayoutSolver::new();
    arena.capture(&mut solver, &elements, table_bytes).unwrap();
    let links: Vec<_> = (0..elements.len()).map(|index| solver.find_link(index)).collect();
    let invalid = |reason| Some(Err(reason));
    assert_eq!(
        links,
        [
            None,
            Some(Ok("/gallery")),
            invalid(TargetError::Empty),
            invalid(TargetError::TooLong),
            invalid(TargetError::NotUtf8),
            None,
            None,
            None,
            None
        ]
    );

    let mut ui = solver.begin_host_frame(0);
    ui.link_to(id("long"), Style::new(), "Long", &"a".repeat(MAX_ROUTE_BYTES + 1));
    ui.link_to(
        id("formatted"),
        Style::new(),
        "Formatted",
        format_args!("/{}", "a".repeat(1 << 16)),
    );
    for name in ["long", "formatted"] {
        let link = find_element(&solver, id(name));
        assert_eq!(solver.find_link(link), invalid(TargetError::TooLong));
        let record = &solver.frame.ext_words[solver.elements()[link].ext_index as usize - 1..];
        assert_eq!(read_link_block(record).unwrap()[1], MAX_ROUTE_BYTES as u32 + 1);
    }
}

// Catches Pass 0 that copies the target of an element other than a link of the Host, and a target that fails UTF-8 whose
// dropped bytes stay outside the text budget of the frame
#[test]
fn pass0_reads_only_the_range_of_another_element_and_counts_a_dropped_target_against_the_text_budget() {
    let mut arena = TestArena::new();
    let rodata = arena.layout.rodata_offset;
    let len = MAX_ROUTE_BYTES as u32;
    arena.write_bytes(rodata, &[0xFF; MAX_ROUTE_BYTES]);
    let table_bytes = arena.write_ext_table(&[EXT_MORE, EXT_LINK, rodata, len]);
    let links = MAX_FRAME_ARENA_BYTES / len + 1;
    let elements = |role: u8, count: u32| {
        let root = UiElement {
            parent_index: u32::MAX,
            ..UiElement::default()
        };
        let element = |index: u32| UiElement {
            id: u64::from(index) + 1,
            parent_index: 0,
            role,
            ext_index: 1,
            a11y_flags: A11Y_TAKES_POINTER,
            ..UiElement::default()
        };
        [root].into_iter().chain((0..count).map(element)).collect::<Vec<_>>()
    };
    let mut solver = LayoutSolver::new();
    arena
        .capture(&mut solver, &elements(ROLE_BUTTON, links), table_bytes)
        .unwrap();
    let overflow = arena.capture(&mut solver, &elements(ROLE_LINK, links), table_bytes);
    assert!(matches!(overflow, Err(LayoutError::TextScratchOverflow)));
}

// Catches a `mask2` that the scaled sizing block of an overlapping record leaves changed, and a box in device pixels whose
// copy of its record loses its `mask2` and its link block.
#[test]
fn a_scale_keeps_the_mask2_pass0_checked_and_a_device_box_copies_its_whole_record() {
    let mut arena = TestArena::new();
    // The bounds of the sizing block of the first record hold the mask word and the `mask2` of the second
    let table = [EXT_SIZING, EXT_MORE, EXT_LINK, 0, 0];
    let table_bytes = arena.write_ext_table(&table);
    let elements = [
        UiElement {
            parent_index: u32::MAX,
            ..UiElement::default()
        },
        UiElement {
            parent_index: 0,
            ext_index: 1,
            ..UiElement::default()
        },
        UiElement {
            parent_index: 0,
            ext_index: 2,
            ..UiElement::default()
        },
    ];
    let mut solver = LayoutSolver::new();
    arena.capture(&mut solver, &elements, table_bytes).unwrap();
    solver.set_scale(2000);
    solve_at(&mut solver, 400, 0);
    assert_eq!(solver.frame.ext_words[1..3], [EXT_MORE, EXT_LINK]);

    let mut ui = solver.begin_host_frame(0);
    let bounded = ui.bake(Style::new().max_w(32));
    let linked = ui.with_link(id("link"), bounded, "/a");
    ui.device_px_container(linked, |_| {});
    solver.set_scale(1250);
    solve_at(&mut solver, 400, 0);
    let record = read_record(&solver, find_element(&solver, id("link")));
    let first = count_first_mask_words(record[0]);
    assert_eq!(record.len(), first + 1 + EXT_LINK_BLOCK_WORDS);
    assert_eq!(record[first], EXT_LINK);
}

// Catches a paint pass that builds the owners table for a frame whose records hold only bounds, which walks every
// element of the frame.
#[test]
fn a_frame_whose_records_hold_only_bounds_builds_no_owners_table() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().col().pad(8).id(ROW), |ui| {
        let block = Style::new().w(40).h(20).bg(PAINT_REST_BG).id(CARD);
        ui.element(block.min_w(40));
    });
    let rest = solve_painted(&mut solver, NO_POINTER, 0);
    let on_block = calculate_center(&solver, 1);
    assert_eq!(solve_painted(&mut solver, on_block, 0), rest);
    assert!(solver.owners.is_empty());
}

// Catches a preferred width that ignores its bounds, a cut written with the bounds swapped or with `clamp`, which
// leaves the most or panics when the least is above it, an expanding or a permille child of a column that passes
// its `max_w`, a text that a narrow parent squeezes below its `min_w`, and a root that keeps the whole viewport
// past its `max_w`.
#[test]
fn an_element_takes_its_width_inside_its_bounds_and_its_least_wins_over_its_most_and_its_parent() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().col().max_w(600), write_widths_with_no_sharing);
    let viewport = ClipRect::from_viewport(0, 0, 1000, 800);
    solver.solve(
        viewport,
        &ScrollStates::default(),
        -1,
        -1,
        0,
        None,
        None,
        &mut DeterministicFonts::default(),
        &mut [],
    );
    let widths: [i32; 10] = array::from_fn(|index| solver.node_rect(index).w);
    assert_eq!(widths, [600, 200, 150, 50, 150, 500, 320, 300, 100, 180]);
}

// Catches a root that reads its bounds in the logical pixels the frame was written in, so a root with a `max_w` and a
// `max_h` keeps its logical size on a screen at 125 %.
#[test]
fn a_root_takes_its_bounds_in_the_device_pixels_of_its_scale() {
    let mut solver = LayoutSolver::new();
    solver.set_scale(1250);
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().col().max_w(300).max_h(200), |_| {});
    solve_view(&mut solver, ClipRect::from_viewport(0, 0, 1000, 800), 0);
    let root = solver.node_rect(0);
    assert_eq!([root.w, root.h], [375, 250]);
}

// Catches a capped child that takes an equal share past its cap, a share that loses the pixels left or hands them
// to a child with no room, a least width left out of the basis, a row whose capped children leave the free width
// uncentered, a helper that leaves the count of its row above 0 or what it handed out in the free width, a permille
// child that passes its `max_w` or leaves its uncut width out of the free width, and a row with no width that
// measures the content of an expanding child past its `width` field where its basis is its `min_w`.
#[test]
fn a_row_hands_its_free_width_to_its_expanding_children_up_to_their_caps_exact_to_the_pixel() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().col(), write_rows_that_share_up_to_caps);
    let viewport = ClipRect::from_viewport(0, 0, 2100, 800);
    solver.solve(
        viewport,
        &ScrollStates::default(),
        -1,
        -1,
        0,
        None,
        None,
        &mut DeterministicFonts::default(),
        &mut [],
    );
    let spans = [2, 3, 4, 6, 7, 8, 10, 11, 13, 14, 16, 17, 18, 20, 22].map(|index| {
        let rect = solver.node_rect(index);
        [rect.x, rect.w]
    });
    let search_in_the_middle = [[0, 700], [700, 600], [1300, 700]];
    let pixel_left_on_the_last_with_room = [[0, 100], [100, 450], [550, 451]];
    let least_plus_share = [[0, 310], [310, 190]];
    let capped_and_centered = [[300, 200], [500, 200]];
    let permille_beside_them = [[225, 150], [375, 200], [575, 200]];
    let row_with_no_width = [[0, 150], [150, 70]];
    let expected = [
        &search_in_the_middle[..],
        &pixel_left_on_the_last_with_room,
        &least_plus_share,
        &capped_and_centered,
        &permille_beside_them,
        &row_with_no_width,
    ]
    .concat();
    assert_eq!(spans.to_vec(), expected);
}

// Catches a minimum width that ignores `min_w`, so a child with a least width shrinks below it beside a sibling
// that keeps its room, and a basis that counts on one side of the room of a row in deficit.
#[test]
fn a_child_with_a_least_width_keeps_it_in_a_row_in_deficit_while_its_siblings_shrink() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().col(), write_row_in_deficit_with_a_least_width);
    let viewport = ClipRect::from_viewport(0, 0, 1000, 800);
    solver.solve(
        viewport,
        &ScrollStates::default(),
        -1,
        -1,
        0,
        None,
        None,
        &mut DeterministicFonts::default(),
        &mut [],
    );
    let widths = [2, 3, 4].map(|index| solver.node_rect(index).w);
    assert_eq!(widths, [120, 70, 60]);
}

// Catches a height that ignores its bounds and a content height that keeps the uncut heights, an overlay, a
// stretched child of a row or a root that passes its `max_h`, a share of a column that passes a cap, loses the
// pixel left or lands twice, and a column whose capped children leave the free height uncentered.
#[test]
fn heights_stay_inside_their_bounds_and_a_column_shares_its_free_height_up_to_the_caps() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().col().scroll_y().max_h(500), write_heights_with_bounds);
    let viewport = ClipRect::from_viewport(0, 0, 400, 600);
    solver.solve(
        viewport,
        &ScrollStates::default(),
        -1,
        -1,
        0,
        None,
        None,
        &mut DeterministicFonts::default(),
        &mut [],
    );
    assert_eq!(solver.calculate_root_content_h(), 361);
    let spans = [0, 1, 2, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14].map(|index| {
        let rect = solver.node_rect(index);
        [rect.y, rect.h]
    });
    let root_and_bounded = [[0, 500], [0, 30], [30, 50]];
    let stretched_in_a_row = [[80, 80], [80, 50]];
    let column_shares = [[160, 101], [160, 30], [190, 35], [225, 36]];
    let capped_and_centered = [[261, 100], [286, 20], [306, 30]];
    let overlay = [[0, 70]];
    let expected = [
        &root_and_bounded[..],
        &stretched_in_a_row,
        &column_shares,
        &capped_and_centered,
        &overlay,
    ]
    .concat();
    assert_eq!(spans.to_vec(), expected);
}

// Catches a fluid masonry card that finds its column from its `width` field and skips its `min_w`, so a card
// with only a least width spans the whole masonry.
#[test]
fn fluid_masonry_cards_with_a_least_width_land_where_cards_of_that_width_land() {
    let viewport = ClipRect::from_viewport(0, 0, 700, 800);
    let collect_cards = |solver: &mut LayoutSolver| {
        solver.solve(
            viewport,
            &ScrollStates::default(),
            -1,
            -1,
            0,
            None,
            None,
            &mut DeterministicFonts::default(),
            &mut [],
        );
        (2..7).map(|index| solver.node_rect(index)).collect::<Vec<_>>()
    };
    let card = Style::new().col().expand_w().bg(HOST_ROOT_BG);
    let mut sized = LayoutSolver::new();
    let mut ui = sized.begin_host_frame(0);
    ui.container(Style::new().col(), |ui| write_fluid_masonry(ui, card.w(220)));
    let mut least = LayoutSolver::new();
    let mut ui = least.begin_host_frame(0);
    ui.container(Style::new().col(), |ui| {
        write_fluid_masonry(ui, card.min_w(220));
    });
    let cards = collect_cards(&mut sized);
    assert!(cards.iter().all(|card| card.w == 226));
    assert_eq!(collect_cards(&mut least), cards);
}

// Catches a helper that writes the widths of the capped children of a row and leaves another expanding child of
// that row the `inner_w` of an earlier solve or frame, the same for an expanding child of a wrap row whose lines
// move with the width, and any read of a bound that depends on what an earlier solve left in the scratch.
#[test]
fn a_frame_with_bounds_solved_after_another_frame_lays_out_like_a_new_solver() {
    let build_bounded_tour = |solver: &mut LayoutSolver| {
        let mut ui = solver.begin_host_frame(0);
        ui.container(Style::new().col().max_w(1800).max_h(2000), |ui| {
            write_widths_with_no_sharing(ui);
            write_rows_that_share_up_to_caps(ui);
            write_row_in_deficit_with_a_least_width(ui);
            write_heights_with_bounds(ui);
            let card = Style::new().col().min_w(220).expand_w().bg(HOST_ROOT_BG);
            write_fluid_masonry(ui, card);
            write_wrap_row_of_every_kind(ui, Style::new().row().wrap().expand_w().gap(10));
        });
    };
    let mut kept = LayoutSolver::new();
    build_layout_tour(&mut kept);
    let tour_view = ClipRect::from_viewport(0, 0, 640, 200);
    kept.solve(
        tour_view,
        &ScrollStates::default(),
        -1,
        -1,
        0,
        None,
        None,
        &mut DeterministicFonts::default(),
        &mut [],
    );
    build_bounded_tour(&mut kept);
    for view_w in [2100, 900, 2100] {
        let viewport = ClipRect::from_viewport(0, 0, view_w, 800);
        assert_solves_like_a_new_solver(
            &mut kept,
            build_bounded_tour,
            PRIMITIVE_CAPACITY,
            NO_POINTER,
            |solver, [pointer_x, pointer_y], prims| {
                solver.solve(
                    viewport,
                    &ScrollStates::default(),
                    pointer_x,
                    pointer_y,
                    0,
                    None,
                    None,
                    &mut DeterministicFonts::default(),
                    prims,
                )
            },
        );
    }
}

// Catches a Pass 0 that never sets the sized bit, which leaves the bounds of a guest record unread, and one that sets it for a
// record with paints only, whose paint block would be read as bounds.
#[test]
fn pass0_sets_the_sized_bit_from_the_record() {
    let mut arena = TestArena::new();
    let layout = arena.layout;
    let frame_bytes_used = 40;
    let table = layout.frame_arena_offset + layout.frame_arena_size - frame_bytes_used;
    let hover_bg = EXT_HOVER_PAINT | EXT_PAINT_BG << EXT_HOVER_FIELDS_SHIFT;
    let paint_record = [hover_bg, PAINT_HOVER_BG, PAINT_BORDER, 0, 0];
    let sizing_record = [EXT_SIZING, 120 | 160 << 16, 30 | 40 << 16, 0, 0];
    arena.write_words(table, &[paint_record, sizing_record].concat());
    arena.ext = [table, 10];
    let node = |ext_index| {
        let mut element = UiElement {
            parent_index: 0,
            width: 200,
            height: 20,
            bg_color: HOST_ROOT_BG,
            ..Default::default()
        };
        element.ext_index = ext_index;
        element
    };
    let root = UiElement {
        parent_index: u32::MAX,
        layout_flags: CONTAINER_COL,
        ..Default::default()
    };
    let elements = [root, node(0), node(1), node(6)];
    let mut solver = LayoutSolver::new();
    arena.capture(&mut solver, &elements, frame_bytes_used).unwrap();
    let sized: Vec<bool> = (0..4)
        .map(|index| (solver.elements()[index].layout_flags & LAYOUT_HOST_SIZED) != 0)
        .collect();
    assert_eq!(sized, [false, false, false, true]);
    let viewport = ClipRect::from_viewport(0, 0, 400, 300);
    solver.solve(
        viewport,
        &ScrollStates::default(),
        -1,
        -1,
        0,
        None,
        None,
        &mut DeterministicFonts::default(),
        &mut [],
    );
    let [paint_only, sized] = [2, 3].map(|index| solver.node_rect(index));
    assert_eq!([paint_only.w, paint_only.h], [200, 20]);
    assert_eq!([sized.w, sized.h], [160, 30]);
}

// Catches Pass 0 naming a sized element in place of the first refused one, from the bit the Host sets on it, and the
// sized bit of a guest on an element whose record sizes it passing under the bit of the Host.
#[test]
fn pass0_reports_the_first_refused_element_after_a_sized_one() {
    let mut arena = TestArena::new();
    let layout = arena.layout;
    let frame_bytes_used = 20;
    let table = layout.frame_arena_offset + layout.frame_arena_size - frame_bytes_used;
    arena.write_words(table, &[EXT_SIZING, 120 | 160 << 16, 30 | 40 << 16, 0, 0]);
    arena.ext = [table, 5];
    let root = UiElement {
        parent_index: u32::MAX,
        layout_flags: CONTAINER_COL,
        ..Default::default()
    };
    let sized = UiElement {
        parent_index: 0,
        ext_index: 1,
        ..Default::default()
    };
    let refused = UiElement {
        parent_index: 0,
        role: MAX_ROLE + 1,
        ..Default::default()
    };
    let mut solver = LayoutSolver::new();
    assert_eq!(
        arena.capture(&mut solver, &[root, sized, refused], frame_bytes_used),
        Err(LayoutError::UnsupportedSemantics {
            index: 2,
            role: MAX_ROLE + 1,
            dir_level_side: 0,
            a11y_flags: 0,
        }),
        "a role past the last one after a sized element"
    );
    let sized_text = UiElement {
        text_offset: layout.stack_offset,
        text_len: 4,
        ..sized
    };
    assert_eq!(
        arena.capture(&mut solver, &[root, sized_text], frame_bytes_used),
        Err(LayoutError::TextSliceOutOfBounds {
            index: 1,
            offset: layout.stack_offset,
            len: 4,
        }),
        "a text in the stack on a sized element"
    );
    let guest_sized = UiElement {
        layout_flags: LAYOUT_HOST_SIZED,
        ..sized
    };
    assert_eq!(
        arena.capture(&mut solver, &[root, guest_sized], frame_bytes_used),
        Err(LayoutError::UnsupportedLayoutFlags {
            index: 1,
            flags: LAYOUT_HOST_SIZED,
        }),
        "the sized bit of the guest on an element its record sizes"
    );
}

// Catches an expanding child of a wrap row that takes the whole inner width and starts a line of one, a line
// broken without its gaps, a free width that loses the pixels left or goes to a child of another line, and a
// line with no expanding child whose children grow.
#[test]
fn the_expanding_children_of_a_wrap_row_break_lines_at_their_widths_and_fill_each_line() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().row().wrap().gap(10), |ui| {
        for width in [100, 100, 100, 250] {
            ui.element(Style::new().w(width).expand_w().h(20));
        }
        ui.element(Style::new().w(200).h(20));
        ui.element(Style::new().w(180).h(20));
        ui.element(Style::new().w(100).expand_w().h(20));
    });
    let viewport = ClipRect::from_viewport(0, 0, 400, 300);
    solver.solve(
        viewport,
        &ScrollStates::default(),
        -1,
        -1,
        0,
        None,
        None,
        &mut DeterministicFonts::default(),
        &mut [],
    );
    let pixels_left_on_the_last = [[0, 0, 126], [136, 0, 127], [273, 0, 127]];
    let whole_line = [[0, 30, 400]];
    let no_expanding_child = [[0, 60, 200], [210, 60, 180]];
    let whole_line_below = [[0, 90, 400]];
    let expected = [
        &pixels_left_on_the_last[..],
        &whole_line,
        &no_expanding_child,
        &whole_line_below,
    ]
    .concat();
    assert_eq!(collect_spans(&solver, 1..8), expected);
}

// Catches a capped child of a wrap row that takes a share past its cap or gives the pixels left to an earlier child, a
// least width left out of the basis of a line, and the only child of a line that stops short of its cap or ignores
// `center_main`.
#[test]
fn capped_children_of_a_wrap_row_share_each_line_up_to_their_caps_and_a_lone_one_is_centered() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().row().wrap().center_main().gap(10), |ui| {
        for _ in 0..3 {
            ui.element(Style::new().min_w(100).max_w(150).expand_w().h(20));
        }
    });
    let all_on_one_line = [[0, 0, 126], [136, 0, 127], [273, 0, 127]];
    let two_and_one = [[0, 0, 145], [155, 0, 145], [75, 30, 150]];
    let one_per_line = [[25, 0, 150], [25, 30, 150], [25, 60, 150]];
    for (view_w, expected) in [(400, all_on_one_line), (300, two_and_one), (200, one_per_line)] {
        let viewport = ClipRect::from_viewport(0, 0, view_w, 300);
        solver.solve(
            viewport,
            &ScrollStates::default(),
            -1,
            -1,
            0,
            None,
            None,
            &mut DeterministicFonts::default(),
            &mut [],
        );
        assert_eq!(collect_spans(&solver, 1..4), expected, "row of {view_w}");
    }
}

// Catches a wrapping text with a `max_w` that starts its line at the whole width and pushes its sibling below, a
// wrapping text with no `max_w` that shares a line, an expanding column that starts its line at a content width
// past the row or at no width, one with a `min_w` that starts its line at its content width, and a row that wraps
// inside a wrap row and takes a whole line like a text that wraps.
#[test]
fn a_wrapping_text_and_an_expanding_column_start_their_line_at_their_basis() {
    let mut solver = LayoutSolver::new();
    let words = "word ".repeat(12);
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().col(), |ui| {
        let line = Style::new().row().wrap().expand_w().gap(10);
        let text = Style::new().wrap().expand_w().font_size(10);
        let node = Style::new().w(100).h(20);
        ui.container(line, |ui| {
            ui.text(text.max_w(200), &words);
            ui.element(node);
        });
        ui.container(line, |ui| {
            ui.text(text, &words);
            ui.element(node);
        });
        ui.container(Style::new().row().wrap().w(300).gap(10), |ui| {
            ui.element(Style::new().w(50).h(20));
            ui.container(Style::new().col().expand_w(), |ui| {
                ui.text(Style::new().font_size(10), "ab");
            });
            ui.container(Style::new().col().expand_w(), |ui| {
                ui.text(Style::new().font_size(10), &"word ".repeat(30));
            });
        });
        ui.container(Style::new().row().wrap().w(300).gap(10), |ui| {
            ui.container(Style::new().col().min_w(40).expand_w(), |ui| {
                ui.element(Style::new().w(100).h(10));
            });
            ui.element(Style::new().w(200).h(20));
        });
        ui.container(Style::new().row().wrap().w(300).gap(10), |ui| {
            ui.element(Style::new().w(100).h(20));
            ui.container(Style::new().row().wrap().expand_w(), |ui| {
                ui.element(Style::new().w(60).h(20));
                ui.element(Style::new().w(60).h(20));
            });
        });
    });
    let viewport = ClipRect::from_viewport(0, 0, 400, 300);
    solver.solve(
        viewport,
        &ScrollStates::default(),
        -1,
        -1,
        0,
        None,
        None,
        &mut DeterministicFonts::default(),
        &mut [],
    );
    let wrap_row_beside_its_sibling = collect_spans(&solver, 18..20);
    assert_eq!(wrap_row_beside_its_sibling, [[0, 132, 100], [110, 132, 190]]);
    let text_beside_its_sibling = collect_spans(&solver, 2..4);
    let text_over_its_sibling = collect_spans(&solver, 5..7);
    let columns = [8, 9, 11, 14, 16].map(|index| {
        let rect = solver.node_rect(index);
        [rect.x, rect.y, rect.w]
    });
    assert_eq!(text_beside_its_sibling, [[0, 0, 200], [210, 0, 100]]);
    assert_eq!(text_over_its_sibling, [[0, 26, 400], [0, 49, 100]]);
    let content_cut_to_the_row = [[0, 69, 50], [60, 69, 240], [0, 99, 300]];
    let least_width_beside_its_sibling = [[0, 112, 90], [100, 112, 200]];
    assert_eq!(
        columns.to_vec(),
        [&content_cut_to_the_row[..], &least_width_beside_its_sibling].concat()
    );
}

// Catches a child of a wrap row that expands in height and keeps its own height on its line, a stretch past its
// `max_h`, a stretch to the height of another line or of the row, a wrap row with a fixed height that stretches
// nothing, and a stretched child whose expanding child keeps the free height it had before the stretch.
#[test]
fn a_child_of_a_wrap_row_that_expands_in_height_fills_its_line_inside_its_bounds() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    let node = |height| Style::new().w(100).h(height);
    ui.container(Style::new().col(), |ui| {
        let line = Style::new().row().wrap().w(400).gap(10);
        ui.container(line, |ui| {
            ui.element(node(20).expand_h());
            ui.element(node(60));
            ui.element(node(10).expand_h().max_h(30));
            ui.element(node(15).expand_h());
            ui.element(node(35));
        });
        ui.container(line.h(100), |ui| {
            ui.element(node(10).expand_h());
            ui.element(node(40));
        });
        ui.container(line, |ui| {
            ui.container(Style::new().col().w(100).expand_h(), |ui| {
                ui.element(Style::new().w(10).h(10).expand_h());
                ui.element(Style::new().w(10).h(5));
            });
            ui.element(node(50));
        });
    });
    let viewport = ClipRect::from_viewport(0, 0, 400, 600);
    solver.solve(
        viewport,
        &ScrollStates::default(),
        -1,
        -1,
        0,
        None,
        None,
        &mut DeterministicFonts::default(),
        &mut [],
    );
    let spans = (1..15)
        .map(|index| {
            let rect = solver.node_rect(index);
            [rect.y, rect.h]
        })
        .collect::<Vec<_>>();
    let two_lines = [[0, 105], [0, 60], [0, 60], [0, 30], [70, 35], [70, 35]];
    let fixed_height = [[105, 100], [105, 40], [105, 40]];
    let stretched_column = [[205, 50], [205, 50], [205, 45], [250, 5], [205, 50]];
    let expected = [&two_lines[..], &fixed_height, &stretched_column].concat();
    assert_eq!(spans, expected);
}

// Catches Pass 2 and `measure_wrap_line` breaking a wrap row at different children, which leaves a line that holds
// an uncapped expanding child short of the right edge or pushes a child of a shared line past it, at any width
// from 60 to 700 px.
#[test]
fn each_line_of_a_wrap_row_with_an_uncapped_expanding_child_ends_at_its_edge_at_every_width() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    write_wrap_row_of_every_kind(&mut ui, Style::new().row().wrap().pad(5).gap(6));
    let children = (1..solver.elements().len())
        .filter(|&index| solver.elements()[index].parent_index == 0)
        .collect::<Vec<_>>();
    let is_uncapped = |solver: &LayoutSolver, index: usize| {
        let element = &solver.elements()[index];
        let is_expanding = (element.layout_flags & (LAYOUT_EXPAND_W | LAYOUT_WIDTH_PERMILLE)) == LAYOUT_EXPAND_W;
        is_expanding && read_size_bounds(&solver.frame.ext_words, element).max_w == i64::MAX
    };
    let mut filled_shared_lines = 0;
    for inner_w in 60..=700 {
        let viewport = ClipRect::from_viewport(0, 0, inner_w + 10, 800);
        solver.solve(
            viewport,
            &ScrollStates::default(),
            -1,
            -1,
            0,
            None,
            None,
            &mut DeterministicFonts::default(),
            &mut [],
        );
        let mut lines: Vec<Vec<usize>> = Vec::new();
        for &child in &children {
            let y = solver.node_rect(child).y;
            match lines.last_mut() {
                Some(line) if solver.node_rect(line[0]).y == y => line.push(child),
                _ => lines.push(vec![child]),
            }
        }
        let right_edge = 5 + inner_w;
        let end = |index: usize| {
            let rect = solver.node_rect(index);
            rect.x + rect.w
        };
        for line in &lines {
            let has_uncapped = line.iter().any(|&child| is_uncapped(&solver, child));
            if has_uncapped {
                assert_eq!(end(line[line.len() - 1]), right_edge, "inner width {inner_w}");
            }
            if line.len() > 1 {
                assert!(
                    line.iter().all(|&child| end(child) <= right_edge),
                    "inner width {inner_w}"
                );
                filled_shared_lines += usize::from(has_uncapped);
            }
        }
    }
    assert!(filled_shared_lines > 600);
}

// Catches a stack that pushes a button below a field that fits beside it, keeps a field with a `min_w` on the line of its
// button below the sum of their widths, keeps the decision of an earlier width, gives the pixels left on its one line to
// no child or past its edge, stretches a lone child short of its line, and packs two choices on one line.
#[test]
fn a_stack_holds_its_children_on_one_line_while_they_fit_and_one_per_line_below() {
    let mut solver = LayoutSolver::new();
    let field_beside = |solver: &mut LayoutSolver, min_w: u16| {
        let mut ui = solver.begin_host_frame(0);
        ui.container(Style::new(), |ui| {
            ui.container(Style::new().row_or_col().gap(8).expand_w(), |ui| {
                let field = ui.style_text_field(FIELD);
                ui.text_field_copy(field.min_w(min_w), "");
                ui.element(Style::new().w(80).h(32));
            });
        });
    };
    field_beside(&mut solver, 0);
    solve_at(&mut solver, 400, 0);
    assert_eq!(collect_spans(&solver, 2..4), [[0, 0, 312], [320, 0, 80]]);
    field_beside(&mut solver, 200);
    let stacked = [[0, 0, 287], [0, 36, 80]];
    let one_line = [[0, 0, 200], [208, 0, 80]];
    for (view_w, expected) in [(287, stacked), (288, one_line), (287, stacked)] {
        solve_at(&mut solver, view_w, 0);
        assert_eq!(collect_spans(&solver, 2..4), expected, "stack of {view_w}");
    }

    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new(), |ui| {
        ui.container(Style::new().row_or_col().gap(8).expand_w(), |ui| {
            for width in [150, 120, 60] {
                ui.element(Style::new().w(width).expand_w().h(20));
            }
        });
    });
    let shared = vec![[0, 0, 168], [176, 0, 138], [322, 0, 78]];
    let at_preferred = vec![[0, 0, 150], [158, 0, 120], [286, 0, 60]];
    let whole_lines = vec![[0, 0, 345], [0, 28, 345], [0, 56, 345]];
    for (view_w, expected) in [(400, shared), (346, at_preferred), (345, whole_lines)] {
        solve_at(&mut solver, view_w, 0);
        assert_eq!(collect_spans(&solver, 2..5), expected, "choices in {view_w}");
    }

    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new(), |ui| {
        ui.container(Style::new().row_or_col().gap(10).expand_w(), |ui| {
            for _ in 0..3 {
                ui.element(Style::new().w(100).h(20));
            }
        });
    });
    solve_at(&mut solver, 250, 0);
    let one_per_line = [[0, 0, 100], [0, 30, 100], [0, 60, 100]];
    assert_eq!(collect_spans(&solver, 2..5), one_per_line);
    assert_eq!(solver.node_rect(1).h, 80);
    solve_at(&mut solver, 320, 0);
    let one_line = [[0, 0, 100], [110, 0, 100], [220, 0, 100]];
    assert_eq!(collect_spans(&solver, 2..5), one_line);
    assert_eq!(solver.node_rect(1).h, 20);
}

// Catches a spread that leaves its last child short of the end or past it, a remainder that opens a seam before the last
// child, a lone child that leaves the start, a column that spreads along its width, a line of a wrap row that spreads by
// the free width or the count of another line, and a place that runs alone and starts the count of a spread past its first
// child.
#[test]
fn space_between_puts_the_first_child_at_the_start_and_the_last_at_the_end_of_each_line() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().scroll_y().gap(5), |ui| {
        ui.container(Style::new().row().space_between().expand_w(), |ui| {
            ui.element(Style::new().w(50).h(10));
            ui.element(Style::new().w(70).h(10));
        });
        ui.container(Style::new().row().space_between().gap(10).w(301), |ui| {
            for _ in 0..3 {
                ui.element(Style::new().w(50).h(10));
            }
        });
        ui.container(Style::new().row().space_between().expand_w(), |ui| {
            ui.element(Style::new().w(50).h(10));
        });
        ui.container(Style::new().space_between().h(100), |ui| {
            ui.element(Style::new().w(50).h(30));
            ui.element(Style::new().w(50).h(30));
        });
        let wrap_row = Style::new().row().wrap().space_between().gap(10).expand_w();
        ui.container(wrap_row, |ui| {
            for _ in 0..3 {
                ui.element(Style::new().w(100).h(20));
            }
        });
        ui.element(Style::new().h(400));
    });
    let children = [2, 3, 5, 6, 7, 9, 11, 12, 14, 15, 16];
    let at_the_top = [
        [0, 0, 50],
        [230, 0, 70],
        [0, 15, 50],
        [125, 15, 50],
        [251, 15, 50],
        [0, 30, 50],
        [0, 45, 50],
        [0, 115, 50],
        [0, 150, 100],
        [200, 150, 100],
        [0, 180, 100],
    ];
    let scrolled = at_the_top.map(|[x, y, w]| [x, y - 10, w]);
    for (scroll_y, expected) in [(0, at_the_top), (10, scrolled), (0, at_the_top)] {
        solve_at(&mut solver, 300, scroll_y);
        let spans = collect_listed_spans(&solver, &children);
        assert_eq!(spans, expected, "scroll of {scroll_y}");
    }
}

// Catches an end alignment that leaves the children at the start or takes the free room of another line, a masonry that
// keeps its columns at the start, and a cross alignment at the end that stops short of the bottom of a row or of a line or
// of the right edge of a column.
#[test]
fn end_alignments_put_the_children_against_the_end_of_each_axis() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().gap(5), |ui| {
        let row = Style::new().row().end_main().end_cross().expand_w().h(40);
        ui.container(row, |ui| {
            ui.element(Style::new().w(50).h(10));
            ui.element(Style::new().w(70).h(20));
        });
        ui.container(Style::new().end_main().end_cross().w(100).h(60), |ui| {
            ui.element(Style::new().w(50).h(10));
            ui.element(Style::new().w(30).h(20));
        });
        let wrap_row = Style::new().row().wrap().end_main().end_cross().gap(10);
        ui.container(wrap_row.expand_w(), |ui| {
            ui.element(Style::new().w(100).h(20));
            ui.element(Style::new().w(100).h(10));
            ui.element(Style::new().w(150).h(20));
        });
        ui.container(Style::new().masonry().end_main().gap(10).expand_w(), |ui| {
            ui.element(Style::new().w(100).h(20));
            ui.element(Style::new().w(100).h(20));
        });
    });
    solve_at(&mut solver, 300, 0);
    let children = [2, 3, 5, 6, 8, 9, 10, 12, 13];
    let expected = [
        [180, 30, 50],
        [230, 20, 70],
        [50, 75, 50],
        [70, 85, 30],
        [90, 110, 100],
        [200, 120, 100],
        [150, 140, 150],
        [90, 165, 100],
        [200, 165, 100],
    ];
    assert_eq!(collect_listed_spans(&solver, &children), expected);
}

// Catches a text that leaves the start of its lines or of its height at an end alignment, and a text with space between
// that moves its line off the start.
#[test]
fn a_text_at_the_end_lies_against_the_end_and_a_spread_text_stays_at_the_start() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new(), |ui| {
        let text = Style::new().w(200).h(40).font_size(10);
        ui.text(text.end_cross().end_main(), "abcd");
        ui.text(text.space_between(), "abcd");
    });
    solve_at(&mut solver, 300, 0);
    let starts = [1, 2].map(|index| {
        let mut start = None;
        solver.for_each_visible_element_line(index, &mut DeterministicAtlas::default(), |_, line| {
            start = Some([line.start_x, line.top_y]);
        });
        start
    });
    assert_eq!(starts, [Some([176, 27]), Some([0, 40])]);
}

// Catches a line gap that changes the room between two children of a line, leaves the room between two lines of a wrap
// row, of a stack or between two cards of a column of a masonry at `gap`, a `line_gap(0)` that counts as no line gap, and
// a height of a row that leaves its line gaps out.
#[test]
fn line_gap_sets_the_room_between_two_lines_and_gap_the_room_inside_a_line() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new(), |ui| {
        ui.container(Style::new().row().wrap().gap(10).line_gap(4).expand_w(), |ui| {
            for _ in 0..3 {
                ui.element(Style::new().w(100).h(20));
            }
        });
        ui.container(Style::new().row_or_col().gap(10).line_gap(0).expand_w(), |ui| {
            for _ in 0..3 {
                ui.element(Style::new().w(110).h(20));
            }
        });
        ui.container(Style::new().masonry().gap(10).line_gap(2).expand_w(), |ui| {
            for h in [20, 30, 20] {
                ui.element(Style::new().w(100).h(h));
            }
        });
    });
    solve_at(&mut solver, 300, 0);
    let children = [2, 3, 4, 6, 7, 8, 10, 11, 12];
    let expected = [
        [0, 0, 100],
        [110, 0, 100],
        [0, 24, 100],
        [0, 44, 110],
        [0, 64, 110],
        [0, 84, 110],
        [0, 104, 100],
        [110, 104, 100],
        [0, 126, 100],
    ];
    assert_eq!(collect_listed_spans(&solver, &children), expected);
    let heights = [1, 5, 9].map(|index| solver.node_rect(index).h);
    assert_eq!(heights, [44, 60, 42]);
}

// Catches an overlay row that starts away from its offset inside the inner box of its parent, an offset that ignores
// the anchors or cuts a negative offset at 0, thousandths read against the other size of the parent, and a record with an
// offset that a second overlay finds and shares.
#[test]
fn an_offset_moves_an_overlay_from_where_its_anchors_put_it() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().pad(10).w(220).h(120), |ui| {
        ui.container(Style::new().overlay().row().offset(30, 40), |ui| {
            ui.element(Style::new().w(20).h(20));
        });
        let corner = Style::new().overlay().w(20).h(20);
        ui.element(corner.anchor_right().offset(-15, 5));
        ui.element(corner.anchor_bottom().offset_permille(500, -250));
        ui.container(Style::new().overlay().row().offset(30, 40), |ui| {
            ui.element(Style::new().w(20).h(20));
        });
    });
    solve_at(&mut solver, 300, 0);
    let corners = [1, 2, 3, 4, 5, 6].map(|index| {
        let rect = solver.node_rect(index);
        [rect.x, rect.y]
    });
    assert_eq!(corners, [[40, 50], [40, 50], [175, 15], [110, 65], [40, 50], [40, 50]]);
    let elements = solver.elements();
    assert_ne!(elements[1].ext_index, elements[5].ext_index);
    assert_eq!(read_record(&solver, 1), read_record(&solver, 5));
}

// Catches a merge onto a baked offset that drops its offset block, reads a block of the base at another word, or writes a
// line gap the base and the style never set.
#[test]
fn a_style_on_a_baked_offset_keeps_the_offset_and_the_paint_of_its_base() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    let hover = Paint::new().bg(PAINT_HOVER_BG);
    let base = ui.bake(Style::new().overlay().offset(7, -9).hover(hover));
    ui.container(Style::new(), |ui| {
        ui.element(base.min_w(30));
        ui.element(base.line_gap(3));
    });
    let mask = EXT_HOVER_PAINT | EXT_PAINT_BG << EXT_HOVER_FIELDS_SHIFT | EXT_SIZING | EXT_OFFSET;
    let up = (-9i32) as u32;
    let bounded = [mask, PAINT_HOVER_BG, 0, 0, 0, 30, 0, 0, 0, 7, up];
    let spaced = [mask, PAINT_HOVER_BG, 0, 0, 0, 0, 0, 4, 0, 7, up];
    assert_eq!(read_record(&solver, 1), bounded);
    assert_eq!(read_record(&solver, 2), spaced);
}

// Catches a picture whose record drops the paint or the bounds of its base or writes its size before them, a fit over a
// pixelated base that drops the sampling, an opacity of 255 that keeps the transparency of its base, a contain that keeps the
// cover of its base, and two pictures of one size that write two records.
#[test]
fn a_picture_writes_its_image_block_last_and_its_style_wins_over_its_base_one_field_at_a_time() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    let hover = Paint::new().bg(PAINT_HOVER_BG);
    let base = ui.bake(Style::new().min_w(30).hover(hover).pixelated().opacity(100));
    let covered_base = ui.bake(base.fit_cover());
    ui.container(Style::new(), |ui| {
        ui.pixels(base.fit_cover(), &[], 4, 2, "");
        ui.pixels(base.opacity(u8::MAX), &[], 4, 2, "");
        ui.pixels(covered_base.fit_contain(), &[], 4, 2, "");
        ui.pixels(Style::new(), &[], 4, 2, "");
        ui.pixels(Style::new(), &[], 4, 2, "");
    });
    let mask = EXT_HOVER_PAINT | EXT_PAINT_BG << EXT_HOVER_FIELDS_SHIFT | EXT_SIZING | EXT_IMAGE;
    let size = 4 | 2 << 16;
    let transparency = u32::from(u8::MAX - 100) << IMAGE_TRANSPARENCY_SHIFT;
    let covered = IMAGE_FIT_COVER | IMAGE_PIXELATED | transparency;
    let bounded = [mask, PAINT_HOVER_BG, 0, 0, 0, 30, 0, 0, 0, size];
    assert_eq!(read_record(&solver, 1), [&bounded[..], &[covered, 0, 0]].concat());
    assert_eq!(
        read_record(&solver, 2),
        [&bounded[..], &[IMAGE_PIXELATED, 0, 0]].concat()
    );
    assert_eq!(
        read_record(&solver, 3),
        [&bounded[..], &[IMAGE_PIXELATED | transparency, 0, 0]].concat()
    );
    assert_eq!(read_record(&solver, 4), [EXT_IMAGE, size, 0, 0, 0]);
    let elements = solver.elements();
    assert_eq!(elements[4].ext_index, elements[5].ext_index);
}

// Catches a virtual list whose record drops its window, writes it before the track of its base, drops the track of its
// base, takes a window of (0, 0) for no window, or shares the record of another list.
#[test]
fn a_virtual_list_writes_its_window_after_the_track_of_its_base() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    let base = ui.bake(Style::new().cq_track(100, 300).cq_name(2));
    ui.container(Style::new(), |ui| {
        ui.element(Style::new().virtual_list(40, 2000).id(id("alone")));
        ui.element(base.virtual_list(400, 0).id(id("over_a_track")));
        ui.element(Style::new().virtual_list(0, 0).id(id("first_empty")));
        ui.element(Style::new().virtual_list(0, 0).id(id("second_empty")));
    });
    let track = 100 | 300 << 16;
    let mask = CONTAINER_MODE_MASK | SCROLL_BITS | WATCH_MASK | LAYOUT_HOST_VIRTUAL;
    let flags = CONTAINER_COL | WATCH_SCROLL << WATCH_SHIFT | LAYOUT_HOST_VIRTUAL;
    assert_eq!(read_record(&solver, 1), [EXT_VIRTUAL_LIST, 40, 2000]);
    assert_eq!(
        read_record(&solver, 2),
        [EXT_CQ_TRACK | EXT_VIRTUAL_LIST, track, 2, 400, 0]
    );
    assert_eq!(read_record(&solver, 3), [EXT_VIRTUAL_LIST, 0, 0]);
    let elements = solver.elements();
    assert_ne!(elements[3].ext_index, elements[4].ext_index);
    assert!((1..5).all(|index| (elements[index].layout_flags & mask) == flags));
}

// Catches hover ids that start above the target under the pointer, come outermost first, take a box or a target without an
// id, keep an id past the sixth or stay set with the pointer outside.
#[test]
fn the_hover_ids_are_the_target_under_the_pointer_and_the_nearest_five_targets_around_it_with_an_id() {
    let mut solver = LayoutSolver::new();
    let ids: [u64; 8] = array::from_fn(|depth| item_id("level", depth as u32));
    let mut ui = solver.begin_host_frame(0);
    fn write_level(ui: &mut Ui<&mut LayoutSolver>, ids: &[u64]) {
        let Some((&id, inner)) = ids.split_first() else {
            ui.element(Style::new().w(20).h(20).bg(PAINT_REST_BG));
            return;
        };
        ui.container(Style::new().col().pad(4).id(id).takes_pointer(), |ui| {
            ui.container(Style::new().col().pad(4), |ui| write_level(ui, inner));
        });
    }
    write_level(&mut ui, &ids);
    solve_painted(&mut solver, NO_POINTER, 0);
    let innermost = solver.elements().len() - 1;
    let [x, y] = calculate_center(&solver, innermost);
    let nearest_first: [u64; FRAME_HOVER_IDS] = array::from_fn(|slot| ids[7 - slot]);
    assert_eq!(solver.collect_hover_ids(x, y), nearest_first);
    let on_second_level = [solver.node_rect(2).x + 1, solver.node_rect(2).y + 1];
    assert_eq!(
        solver.collect_hover_ids(on_second_level[0], on_second_level[1]),
        [ids[1], ids[0], 0, 0, 0, 0]
    );
    assert_eq!(solver.collect_hover_ids(-1, -1), [0; FRAME_HOVER_IDS]);
}

// Catches a hover walk that climbs from a top layer to the element it opened from, so the button of an open menu takes
// the hover id of an item and the hover and pressed paint of the item under the pointer
#[test]
fn an_item_of_an_open_menu_hovers_the_item_and_the_menu_and_leaves_the_button_at_rest() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().col().pad(8), |ui| {
        let button = ui.style_button(MENU_BUTTON, Variant::Secondary);
        ui.text(button, "Menu");
        ui.dropdown(MENU_PANEL, |ui| ui.menu_item(MENU_ITEM, "Item"));
    });
    let rest = solve_painted(&mut solver, NO_POINTER, 0);
    let button_rect = solver.node_rect(find_element(&solver, MENU_BUTTON));
    let [pointer_x, pointer_y] = calculate_center(&solver, find_element(&solver, MENU_ITEM));
    assert_eq!(solver.find_hot_id(pointer_x, pointer_y), MENU_ITEM);
    assert_eq!(
        solver.collect_hover_ids(pointer_x, pointer_y),
        [MENU_ITEM, MENU_PANEL, 0, 0, 0, 0]
    );
    for pressed_id in [0, MENU_ITEM] {
        let prims = solve_painted(&mut solver, [pointer_x, pointer_y], pressed_id);
        assert_eq!(find_box(&prims, button_rect), find_box(&rest, button_rect));
    }
}

// Catches an is_hovered that reads only the id under the pointer, answers for the id 0, or leaves the wake
// unasked, and a frame of the Host that hands its hot id to no hover id.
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
    assert!(solver.begin_host_frame(ROW).is_hovered(ROW));
}

// Catches a solve that skips measure, place or the field scroll while its inputs changed, or keeps a size, a
// position, a caret, a field scroll, a hit or a hover chain from an earlier solve of the same frame.
#[test]
fn every_solve_of_a_kept_frame_lays_out_like_a_new_solver_of_the_same_inputs() {
    let rest = ScrollStates::default();
    let mut kept = LayoutSolver::new();
    build_layout_tour(&mut kept);
    let wide = ClipRect::from_viewport(0, 0, 640, 200);
    let narrow = ClipRect::from_viewport(0, 0, 280, 200);
    let short = ClipRect::from_viewport(0, 0, 280, 150);
    let moved = ClipRect::from_viewport(30, 20, 280, 150);
    let pointer = [100, 100];
    let other_pointer = [60, 110];
    let mut probe = LayoutSolver::new();
    build_layout_tour(&mut probe);
    probe.solve(
        wide,
        &rest,
        -1,
        -1,
        0,
        None,
        None,
        &mut DeterministicFonts::default(),
        &mut [],
    );
    let on_button = calculate_center(&probe, find_element(&probe, CARD_BUTTON));
    let on_card = calculate_center(&probe, find_element(&probe, CARD));
    let on_card = [on_card[0], probe.node_rect(find_element(&probe, CARD)).y + 1];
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
    let end = 10_000;
    let scrolls = [0, 60, end].map(|scroll_y| ScrollStates::with_offset(0, VERTICAL, scroll_y));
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
            |solver, [pointer_x, pointer_y], prims| {
                let at = [0, 60, end].iter().position(|&y| y == scroll_y).unwrap();
                solver.solve(
                    view_rect,
                    &scrolls[at],
                    pointer_x,
                    pointer_y,
                    pressed_id,
                    selection,
                    focused_field,
                    &mut DeterministicFonts::default(),
                    prims,
                )
            },
        );
    };
    let full = PRIMITIVE_CAPACITY;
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

// Catches a new frame with as many elements that keeps the widths, the child lists, the widest child or an
// expand count of the frame it replaced.
#[test]
fn a_frame_that_replaces_one_with_as_many_elements_lays_out_like_it_does_in_a_new_solver() {
    let rest = ScrollStates::default();
    let node = |parent_index, layout_flags, width, height| UiElement {
        parent_index,
        layout_flags,
        width,
        height,
        bg_color: HOST_ROOT_BG,
        ..Default::default()
    };
    let root = node(u32::MAX, CONTAINER_COL, 0, 0);
    let row_frame = [
        root,
        node(0, CONTAINER_ROW, 0, 0),
        node(1, LAYOUT_EXPAND_H, 60, 20),
        node(1, 0, 60, 30),
        node(0, 0, 70, 10),
    ];
    let column_frame = [
        root,
        node(0, CONTAINER_COL | CENTER_MAIN, 0, 100),
        node(1, 0, 40, 20),
        node(1, 0, 40, 30),
        node(0, 0, 50, 10),
    ];
    let mut arena = TestArena::new();
    let mut kept = LayoutSolver::new();
    let viewport = ClipRect::from_viewport(0, 0, 400, 300);
    arena.capture(&mut kept, &row_frame, 0).unwrap();
    kept.solve(
        viewport,
        &rest,
        -1,
        -1,
        0,
        None,
        None,
        &mut DeterministicFonts::default(),
        &mut [],
    );
    arena.capture(&mut kept, &column_frame, 0).unwrap();
    assert_solves_like_a_new_solver(
        &mut kept,
        |solver| arena.capture(solver, &column_frame, 0).unwrap(),
        PRIMITIVE_CAPACITY,
        [-1, -1],
        |solver, [pointer_x, pointer_y], prims| {
            solver.solve(
                viewport,
                &ScrollStates::default(),
                pointer_x,
                pointer_y,
                0,
                None,
                None,
                &mut DeterministicFonts::default(),
                prims,
            )
        },
    );
}

// Catches a solve that composes a preedit with the widths or the minimum widths of the solve before it, a solve
// after a preedit that keeps the widths of the composed text, and an empty field sized by its text that squeezes
// a preedit into the width of its caret or shrinks in a row in deficit.
#[test]
fn a_solve_with_a_preedit_and_the_solve_after_it_lay_out_like_a_new_solver() {
    let build_field_row = |solver: &mut LayoutSolver, text: &str| {
        let mut ui = solver.begin_host_frame(0);
        let field = Style::new().id(FIELD).font_size(14).pad(4);
        ui.container(Style::new().col(), |ui| {
            ui.container(Style::new().row().gap(8).bg(HOST_ROOT_BG), |ui| {
                ui.text_field_copy(field.text_color(HOST_TEXT_COLOR), text);
                ui.element(Style::new().w(20).h(10).bg(HOST_ROOT_BG));
                ui.text(Style::new().wrap().font_size(14), &"word ".repeat(20));
            });
        });
    };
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
            |solver, [pointer_x, pointer_y], prims| {
                solver.set_preedit(preedit);
                let focus = Some(focus_at(3));
                solver.solve(
                    viewport,
                    &ScrollStates::default(),
                    pointer_x,
                    pointer_y,
                    0,
                    None,
                    focus,
                    &mut DeterministicFonts::default(),
                    prims,
                )
            },
        );
    }

    let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
    let mut solve_field_w = |text: &str, preedit| {
        let mut solver = LayoutSolver::new();
        build_field_row(&mut solver, text);
        solver.set_preedit(preedit);
        let focus = Some(focus_at(text.len()));
        solver.solve(
            viewport,
            &ScrollStates::default(),
            -1,
            -1,
            0,
            None,
            focus,
            &mut DeterministicFonts::default(),
            &mut prims,
        );
        solver.node_rect(2).w
    };
    assert_eq!(solve_field_w("", "xyz"), solve_field_w("xyz", ""));
}

// Catches a baseline row that lines its children up by their tops, a container that takes no baseline from its first text,
// a box with no text that sits on anything but its bottom edge, and a row that is only as tall as its tallest child.
#[test]
fn a_baseline_row_lines_up_texts_containers_and_boxes_on_their_first_baselines() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new(), |ui| {
        ui.container(Style::new().row().baseline_cross().gap(4), |ui| {
            ui.text(Style::new().font_size(10), "ab");
            ui.text(Style::new().font_size(20), "ab");
            ui.element(Style::new().w(10).h(30));
            ui.container(Style::new().pad(5), |ui| {
                ui.text(Style::new().font_size(10), "ab");
            });
        });
    });
    solve_at(&mut solver, 300, 0);
    let tops_and_heights = [1, 2, 3, 4, 5, 6].map(|index| {
        let rect = solver.node_rect(index);
        [rect.y, rect.h]
    });
    assert_eq!(
        tops_and_heights,
        [[0, 40], [22, 13], [14, 25], [0, 30], [17, 23], [22, 13]]
    );
}

// Catches a wrapping row on the baseline whose lines keep the height of their tallest child, which overlaps the second line
// with the deepest child of the first, and a stack on one line that aligns by the tops.
#[test]
fn each_line_of_a_baseline_wrap_and_a_stack_on_one_line_sit_on_their_own_baselines() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new(), |ui| {
        ui.container(Style::new().row().wrap().baseline_cross().w(100), |ui| {
            ui.text(Style::new().font_size(20), "abcd");
            ui.element(Style::new().w(40).h(40));
            ui.text(Style::new().font_size(10), "abcd");
            ui.element(Style::new().w(20).h(5));
        });
        ui.container(Style::new().row_or_col().baseline_cross().w(200), |ui| {
            ui.text(Style::new().font_size(20), "ab");
            ui.text(Style::new().font_size(10), "ab");
        });
    });
    solve_at(&mut solver, 300, 0);
    let tops_and_heights = [1, 2, 3, 4, 5, 6, 7, 8].map(|index| {
        let rect = solver.node_rect(index);
        [rect.y, rect.h]
    });
    assert_eq!(
        tops_and_heights,
        [
            [0, 62],
            [24, 25],
            [0, 40],
            [49, 13],
            [52, 5],
            [62, 25],
            [62, 25],
            [70, 13]
        ]
    );
}

// Catches a column on the baseline that moves its children by one and a half times the free width, the value the cross
// offset gives the field before the baseline had a meaning.
#[test]
fn a_column_on_the_baseline_keeps_its_children_at_the_start() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().col().baseline_cross().w(100), |ui| {
        ui.element(Style::new().w(40).h(10));
        ui.text(Style::new().font_size(10), "ab");
    });
    solve_at(&mut solver, 300, 0);
    assert_eq!(collect_spans(&solver, 1..3), [[0, 0, 40], [0, 10, 12]]);
}

// Catches an underline or a strikethrough off the baseline, thinner than the metrics give, wider or narrower than the pen of
// its line, or drawn for a text with neither bit.
#[test]
fn underline_and_strikethrough_draw_one_rect_per_line_from_the_metrics_in_the_text_color() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    let text = Style::new().font_size(20).text_color(HOST_TEXT_COLOR);
    ui.container(Style::new().pad(4), |ui| {
        ui.text(text.underline().strikethrough(), "abcd\nab");
        ui.text(text, "abcd");
    });
    let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
    let solved = solver.solve(
        ClipRect::from_viewport(0, 0, 300, 300),
        &ScrollStates::default(),
        -1,
        -1,
        0,
        None,
        None,
        &mut DeterministicFonts::default(),
        &mut prims,
    );
    let rects: Vec<[f32; 4]> = filter_primitives(&prims[..solved.emitted_primitives], PRIM_KIND_BOX)
        .iter()
        .map(|prim| {
            assert_eq!(prim.bg_color, HOST_TEXT_COLOR);
            [prim.pos[0], prim.pos[1], prim.size[0], prim.size[1]]
        })
        .collect();
    assert_eq!(
        rects,
        [
            [4.0, 23.0, 48.0, 2.0],
            [4.0, 14.0, 48.0, 2.0],
            [4.0, 48.0, 24.0, 2.0],
            [4.0, 39.0, 24.0, 2.0]
        ]
    );
}

// Catches a text with `FONT_ELLIPSIS` that draws glyphs past its box at 100 % or 125 %, a cut that keeps fewer characters
// than the room `…` leaves, a space kept before `…`, and `…` after a text that fits.
#[test]
fn a_line_wider_than_its_box_ends_with_the_ellipsis_inside_the_box_at_every_scale() {
    for scale_permille in [1000, 1250] {
        let draw = |text: &str| {
            let mut solver = LayoutSolver::new();
            solver.set_scale(scale_permille);
            let mut ui = solver.begin_host_frame(0);
            let style = Style::new().w(60).font_size(20).text_color(HOST_TEXT_COLOR);
            ui.container(Style::new(), |ui| ui.text(style.ellipsis(), text));
            let (drawn, glyphs) = solve_drawn_glyphs(&mut solver, None, None);
            let rect = solver.node_rect(1);
            let right = (rect.x + rect.w) as f32;
            assert!(
                glyphs.iter().all(|glyph| glyph.pos[0] + glyph.size[0] <= right),
                "{scale_permille}"
            );
            drawn
        };
        assert_eq!(draw("abcdefghij"), "abcd…", "{scale_permille}");
        assert_eq!(draw("abc defgh"), "abc…", "{scale_permille}");
        assert_eq!(draw("abc"), "abc", "{scale_permille}");
    }
}

// Catches a box too narrow for three characters and `…` that draws `…` or drops the whole characters it holds, a box
// narrower than one character that draws a glyph, and a box wide enough for three characters and `…` that loses its `…`
#[test]
fn a_box_too_narrow_for_three_characters_and_the_ellipsis_keeps_the_whole_characters_it_holds() {
    let text = "abcdefghij";
    let mut atlas = DeterministicAtlas::default();
    let char_w = measure_text_width(&mut atlas, "a", 20);
    let ellipsis_w = measure_text_width(&mut atlas, "…", 20);
    let draw = |width: i32| {
        let mut solver = LayoutSolver::new();
        let mut ui = solver.begin_host_frame(0);
        let style = (Style::new().w(width as u16).font_size(20)).text_color(HOST_TEXT_COLOR);
        ui.container(Style::new(), |ui| ui.text(style.ellipsis(), text));
        solve_drawn_glyphs(&mut solver, None, None).0
    };
    let narrow = char_w + ellipsis_w - 1;
    assert_eq!(draw(narrow), text[..(narrow / char_w) as usize]);
    let two = 2 * char_w + ellipsis_w;
    assert_eq!(draw(two), text[..(two / char_w) as usize]);
    assert_eq!(draw(char_w - 1), "");
    assert_eq!(draw(3 * char_w + ellipsis_w), "abc…");
}

// Catches a wrapped text with `FONT_ELLIPSIS` that draws more lines than its height holds, a last line without `…` while
// words follow it, `…` on a text whose lines all fit, and a centered clamp placed by the lines it hides.
#[test]
fn a_wrapped_text_bounded_to_two_lines_draws_two_and_ends_the_second_with_the_ellipsis() {
    let draw = |bound: fn(Style) -> Style| {
        let mut solver = LayoutSolver::new();
        let mut ui = solver.begin_host_frame(0);
        let text = Style::new().wrap().ellipsis().w(60).font_size(20);
        ui.container(Style::new(), |ui| {
            ui.text(bound(text.text_color(HOST_TEXT_COLOR)), "aaaa bbbbb cc")
        });
        let (drawn, glyphs) = solve_drawn_glyphs(&mut solver, None, None);
        let top = glyphs.iter().map(|glyph| glyph.pos[1]).fold(f32::MAX, f32::min);
        (drawn, top - solver.node_rect(1).y as f32)
    };
    assert_eq!(draw(|text| text.h(50)).0, "aaaabbbb…");
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    let style = Style::new().ellipsis().w(60).h(50).font_size(20);
    ui.container(Style::new(), |ui| {
        ui.text(style.text_color(HOST_TEXT_COLOR), "aa\nbb\n")
    });
    assert_eq!(solve_drawn_glyphs(&mut solver, None, None).0, "aabb");
    assert_eq!(draw(|text| text).0, "aaaabbbbbcc");
    let centered = draw(|text| text.h(70).center_main().center_cross());
    assert_eq!(centered, ("aaaabbbb…".to_string(), 10.0));
}

// Catches a space that ends a line before a word that fits, a line that keeps a space past its edge, a loop that drops the
// only letter of a narrow box with the spaces after it, and a wider box that takes more lines.
#[test]
fn random_wrapped_texts_match_a_plain_walk_and_fit_their_box() {
    let mut random = SplitMix64::new(0x3F17_5000_0001);
    for case in 0..RANDOM_TEXTS {
        let metrics = UnevenMetrics {
            space_26_6: [10 * 64, 3 * 64 + 11, 0][random.pick(3)],
        };
        let len = random.below(40);
        let text: String = (0..len)
            .map(|_| [' ', ' ', ' ', 'm', 'm', 'i', 'a', 'b', '\u{6f22}', '\n'][random.pick(10)])
            .collect();
        let mut line_count = usize::MAX;
        let first_width = random.below(60) as i64;
        for width in (first_width..).step_by(7).take(12) {
            let mut lines = Vec::new();
            for_each_text_line(
                &text,
                &mut metrics.clone(),
                Some(width),
                false,
                |_, line, line_w, start| {
                    let is_wide_char = line.chars().count() == 1;
                    assert!(
                        line_w <= width.max(1) || is_wide_char,
                        "case {case}, {width} px, {text:?}"
                    );
                    lines.push(start..start + line.len());
                    ControlFlow::Continue(())
                },
            );
            let plain = break_text_plainly(&text, metrics, width.max(1));
            assert_eq!(lines, plain, "case {case}, {width} px, {text:?}");
            assert!(lines.len() <= line_count, "case {case}, {width} px, {text:?}");
            line_count = lines.len();
        }
    }
}

// Catches a line that keeps the spaces past its edge, which moves a centered text to the left, draws its underline and its
// selection over them, and cuts a text that fits with `…`.
#[test]
fn spaces_past_the_edge_are_not_painted_or_counted_in_line_width() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    let text = Style::new().wrap().w(66).font_size(20).text_color(HOST_TEXT_COLOR);
    ui.container(Style::new(), |ui| {
        ui.text(text.center_cross().underline(), "ab      \ncd");
        ui.text(text.ellipsis(), "ab      ");
    });
    let [anchor, focus] = [0, 8].map(|byte_offset| TextPos {
        element_index: 1,
        byte_offset,
    });
    let selection = TextSelection {
        anchor,
        focus,
        element_count: 3,
    };
    let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
    let mut fonts = Fonts {
        metrics: DeterministicAtlas::default(),
        glyphs: DrawnGlyphs::default(),
    };
    let view = ClipRect::from_viewport(0, 0, 300, 300);
    let rest = ScrollStates::default();
    let solved = solver.solve(view, &rest, -1, -1, 0, Some(selection), None, &mut fonts, &mut prims);
    assert_eq!(fonts.glyphs.0.replace(' ', ""), "abcdab");
    // `ab` with the three spaces that fit is 60 px wide
    let boxes = filter_primitives(&prims[..solved.emitted_primitives], PRIM_KIND_BOX);
    let span_of = |color: u32| {
        let first = boxes.iter().find(|prim| prim.bg_color == color).unwrap();
        [first.pos[0], first.size[0]]
    };
    assert_eq!([SELECTION_COLOR, HOST_TEXT_COLOR].map(span_of), [[3.0, 60.0]; 2]);
}

// Catches End, an arrow and a press that stop before the spaces past the edge of a line, where the next typed letter
// splits them, a step from a caret in those spaces that starts before the edge, an End that jumps over the spaces of a
// break to the next line, a step from those that starts at the edge, a double click that misses a line of such spaces, and
// an End or a press that lands between the two bytes of a Windows line end.
#[test]
fn keys_and_presses_at_line_end_land_after_overflowing_spaces() {
    let mut solver = LayoutSolver::new();
    let area = Style::new().wrap();
    let move_caret =
        |solver: &mut LayoutSolver, text: &str, inner_w: u16, caret: usize, step: isize, x: Option<i32>| {
            solve_field_caret(solver, area, text, inner_w, caret);
            let target = solver.find_field_byte(focus_at(caret), step, x, &mut { UNEVEN_METRICS });
            target.unwrap().byte
        };
    for inner_w in [60, 62, 66] {
        assert_eq!(move_caret(&mut solver, "mmmmm\nmmmmm   ", inner_w, 5, 1, None), 14);
        assert_eq!(move_caret(&mut solver, "mmmmm   \nmmmmm   ", inner_w, 17, -1, None), 8);
        for (text, end, last_char) in [
            ("mmmmm   ", 8, 4),
            ("mmmmm   \r\nm", 8, 4),
            ("mm\r\nm", 2, 1),
            ("mm\r", 3, 2),
        ] {
            assert_eq!(move_caret(&mut solver, text, inner_w, 2, 0, Some(i32::MAX)), end);
            let press = |picks| solver.find_input_byte_at(FIELD, 64, 10, picks, &mut { UNEVEN_METRICS });
            assert_eq!([press(false), press(true)], [Some(end), Some(last_char)]);
        }
    }
    let narrow = format!("mmmmm   \n{}", "i".repeat(16));
    assert_eq!(move_caret(&mut solver, &narrow, 66, 7, 1, None), narrow.len());
    assert_eq!(move_caret(&mut solver, "mm      mmmmm", 60, 0, 0, Some(i32::MAX)), 2);
    assert_eq!(move_caret(&mut solver, "mmm      mmmmm", 60, 5, 1, None), 12);
    solve_field_caret(&mut solver, area, "   ", 8, 0);
    let press = |picks| solver.find_input_byte_at(FIELD, 9, 10, picks, &mut { UNEVEN_METRICS });
    assert_eq!([press(false), press(true)], [Some(3), Some(0)]);
}

// Catches a caret that the clip of a wrapping field cuts at its right edge, one that leaves the edge while it passes the
// spaces beyond it, one that jumps to the edge at a break in the middle of a text, and a field of one line that holds its
// caret at the edge while the text under it is scrolled away.
#[test]
fn the_caret_of_a_wrapping_field_stays_inside_its_box() {
    let mut solver = LayoutSolver::new();
    let mut find_caret = |style: Style, text: &str, inner_w: u16, caret: usize| {
        let caret = solve_field_caret(&mut solver, style, text, inner_w, caret);
        [caret.min_x - i32::from(FIELD_PAD), caret.min_y - i32::from(FIELD_PAD)]
    };
    let area = Style::new().wrap();
    assert_eq!(find_caret(area, "mmmmm", 60, 5), [59, 0]);
    let after_word = [5, 6, 10].map(|caret| find_caret(area, "mmmmm     ", 64, caret));
    assert_eq!(after_word, [[60, 0], [63, 0], [63, 0]]);
    let at_break = [3, 5, 9, 10].map(|caret| find_caret(area, "mmm      mmmmm", 60, caret));
    assert_eq!(at_break, [[36, 0], [36, 0], [0, 14], [12, 14]]);
    assert_eq!(find_caret(Style::new(), "mmmmmmmmmm", 60, 10)[0], 120);

    // The box is 1 px wide at this scale and the caret 2
    solver.set_scale(2500);
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new(), |ui| {
        ui.text_field_copy(area.id(FIELD).text_color(HOST_TEXT_COLOR).pad(1).w(2).h(20), "m")
    });
    solve_drawn_glyphs(&mut solver, None, Some(focus_at(1)));
    let caret = solver.caret_rect().unwrap();
    assert_eq!([caret.min_x, caret.max_x], [2, 4]);
}

// Catches a press on `…` that lands on a hidden character under it, a selection of hidden bytes that leaves `…` unmarked,
// and a copy that keeps only the drawn characters.
#[test]
fn the_ellipsis_stands_for_the_hidden_bytes_under_a_press_a_selection_and_a_copy() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    let style = Style::new().w(60).font_size(20).text_color(HOST_TEXT_COLOR);
    ui.container(Style::new(), |ui| ui.text(style.ellipsis(), "abcdefghij"));
    solve_drawn_glyphs(&mut solver, None, None);
    let hit = |x| {
        let hit = solver.find_text_pos_at(x, 5, false, false, &mut DeterministicAtlas::default());
        hit.unwrap().pos.byte_offset
    };
    assert_eq!([hit(2), hit(30), hit(50), hit(59)], [0, 3, 10, 10]);
    let hit_glyph = solver
        .find_text_pos_at(50, 5, false, true, &mut DeterministicAtlas::default())
        .unwrap();
    assert_eq!(hit_glyph.pos.byte_offset, 9);
    let select = |start, end| TextSelection {
        anchor: TextPos {
            element_index: 1,
            byte_offset: start,
        },
        focus: TextPos {
            element_index: 1,
            byte_offset: end,
        },
        element_count: 2,
    };
    assert_eq!(solver.collect_selected_text(select(2, 10)).as_deref(), Some("cdefghij"));
    let mut solve_selection_box = |start, end| {
        let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
        let solved = solver.solve(
            ClipRect::from_viewport(0, 0, 300, 300),
            &ScrollStates::default(),
            -1,
            -1,
            0,
            Some(select(start, end)),
            None,
            &mut DeterministicFonts::default(),
            &mut prims,
        );
        let selection = (prims[..solved.emitted_primitives].iter())
            .find(|prim| prim.bg_color == SELECTION_COLOR)
            .unwrap();
        [selection.pos[0], selection.size[0]]
    };
    assert_eq!(solve_selection_box(2, 10), [24.0, 36.0]);
    assert_eq!(solve_selection_box(6, 9), [48.0, 12.0]);
    assert_eq!(solve_selection_box(1, 3), [12.0, 24.0]);
}

// Catches a paragraph of a text without wrap whose `…` hides the bytes of the next paragraph, and a double click on `…`
// that lands on the line break after the hidden bytes, which selects a character nobody sees.
#[test]
fn a_text_without_wrap_cuts_each_paragraph_and_a_double_click_on_the_ellipsis_takes_its_last_word() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    let style = Style::new().w(60).font_size(20).text_color(HOST_TEXT_COLOR);
    ui.container(Style::new(), |ui| ui.text(style.ellipsis(), "abcdefghij\nklmnopqrst"));
    assert_eq!(solve_drawn_glyphs(&mut solver, None, None).0, "abcd…klmn…");
    let hit = |y, picks_glyph_cell| {
        let mut atlas = DeterministicAtlas::default();
        let hit = solver.find_text_pos_at(50, y, false, picks_glyph_cell, &mut atlas);
        hit.unwrap().pos.byte_offset
    };
    assert_eq!(
        [hit(5, false), hit(5, true), hit(30, false), hit(30, true)],
        [10, 9, 21, 20]
    );
    let text = solver.element_text(1);
    let word = crate::text_edit::find_unit_range(text, hit(5, true), crate::text_edit::TextUnit::Word);
    assert_eq!(&text[word], "abcdefghij");

    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new(), |ui| {
        ui.text(style.h(24).ellipsis(), "abcdefghij\r\nklm\r\n")
    });
    assert_eq!(solve_drawn_glyphs(&mut solver, None, None).0, "abcd…");
    let hit = solver.find_text_pos_at(50, 5, false, true, &mut DeterministicAtlas::default());
    assert_eq!(hit.unwrap().pos.byte_offset, 14);
}

// Catches a text input with `FONT_ELLIPSIS` that draws its whole text while it lacks the focus, and a focused field that
// cuts its text, which hides the characters its caret moves over.
#[test]
fn a_text_input_draws_the_ellipsis_only_while_it_lacks_the_focus() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    let field = Style::new().w(60).h(30).font_size(20).text_color(HOST_TEXT_COLOR);
    ui.container(Style::new(), |ui| {
        ui.text_field_copy(field.ellipsis().id(FIELD), "abcdefghij")
    });
    let (unfocused, _) = solve_drawn_glyphs(&mut solver, None, None);
    let (focused, _) = solve_drawn_glyphs(&mut solver, None, Some(FOCUS_AT_START));
    assert_eq!([unfocused.as_str(), focused.as_str()], ["abcd…", "abcdefg"]);
}

// Catches a password whose frame text keeps what the guest wrote, which every pass, hit test and inspector of the Host reads,
// a field copy that starts from the bullets or from the line break Pass 0 dropped, and a caret the field copy hands the
// solver as a byte of the text, which lands inside the bullets of the characters before it.
#[test]
fn pass0_draws_a_password_as_one_bullet_for_each_character_and_keeps_its_text_for_the_field_copy() {
    let mut arena = TestArena::new();
    let layout = arena.layout;
    let mut solver = LayoutSolver::new();
    arena.write_text_input(layout.data_offset, 7, "aé b\nc".as_bytes());
    let root = UiElement {
        parent_index: u32::MAX,
        ..Default::default()
    };
    let field = UiElement {
        id: FIELD,
        parent_index: 0,
        layout_flags: TEXT_INPUT_LEAF,
        a11y_flags: A11Y_PASSWORD,
        text_offset: layout.data_offset,
        text_len: 16,
        width: 200,
        height: 30,
        font_size: 20,
        text_color: HOST_TEXT_COLOR,
        ..Default::default()
    };
    assert_eq!(arena.capture(&mut solver, &[root, field], 0), Ok(()));
    let bullets = MASK_CHAR.to_string().repeat(5);
    let input = solver.find_text_input(FIELD).unwrap();
    assert_eq!(solver.frame_text(1), bullets);
    assert_eq!((solver.field_text(&input), input.guest_len), ("aé bc", 7));

    let mut edit = TextEdit::new(solver.field_text(&input), 16, false, true);
    let mut solve_caret_x = |edit: &TextEdit| {
        let (drawn, _) = solve_drawn_glyphs(&mut solver, None, Some(edit.to_focused_field(FIELD)));
        assert_eq!(drawn, bullets);
        solver.caret_rect().unwrap().min_x
    };
    edit.place_caret(0, false);
    let start_x = solve_caret_x(&edit);
    edit.place_caret("aé".len(), false);
    let two_bullets = measure_text_width(&mut DeterministicAtlas::default(), &bullets[..6], 20);
    assert_eq!(solve_caret_x(&edit) - start_x, two_bullets);
}

// Catches a text with `FONT_ELLIPSIS` that keeps its whole width in a row too narrow for it and the box beside it, which
// pushes the box out of the row, and a text without the bit that shrinks under its characters.
#[test]
fn a_text_with_the_ellipsis_shrinks_beside_a_fixed_box_in_a_row_too_narrow_for_both() {
    let solve_spans = |title: Style| {
        let mut solver = LayoutSolver::new();
        let mut ui = solver.begin_host_frame(0);
        ui.container(Style::new().row().w(100), |ui| {
            ui.text(title, "abcdefghij");
            ui.element(Style::new().w(40).h(10));
        });
        solve_at(&mut solver, 300, 0);
        collect_spans(&solver, 1..3)
    };
    let title = Style::new().font_size(20);
    assert_eq!(solve_spans(title.ellipsis()), [[0, 0, 60], [60, 0, 40]]);
    assert_eq!(solve_spans(title), [[0, 0, 119], [119, 0, 40]]);
}

// Catches a Pass 0 that still refuses the style bits of `font_size` or the baseline, which fails every guest that uses them,
// and a guest frame whose row on the baseline lays its children out by their tops, because Pass 0 left the frame unmarked.
#[test]
fn pass0_accepts_every_style_of_the_font_and_a_guest_row_lines_up_on_the_baseline() {
    let mut arena = TestArena::new();
    let mut solver = LayoutSolver::new();
    let font_size = 16 | FONT_BOLD | FONT_ITALIC | FONT_MONO | FONT_UNDERLINE | FONT_STRIKETHROUGH | FONT_ELLIPSIS;
    let row = UiElement {
        parent_index: u32::MAX,
        layout_flags: CONTAINER_ROW | BASELINE_CROSS,
        font_size,
        ..Default::default()
    };
    let tall = UiElement {
        parent_index: 0,
        width: 10,
        height: 30,
        ..Default::default()
    };
    let short = UiElement { height: 10, ..tall };
    arena.capture(&mut solver, &[row, tall, short], 0).unwrap();
    solve_at(&mut solver, 300, 0);
    assert_eq!(collect_spans(&solver, 1..3), [[0, 0, 10], [10, 20, 10]]);
}

// Catches a masonry on the baseline that gives a row on the baseline the baselines of its children, which no row measured,
// so the masonry sat on 0 or on what an earlier frame left at those indices.
#[test]
fn a_masonry_on_the_baseline_gives_a_baseline_row_the_baseline_of_its_first_child() {
    let solve_tops = |inner: Style| {
        let mut solver = LayoutSolver::new();
        let mut ui = solver.begin_host_frame(0);
        ui.container(Style::new().row().baseline_cross(), |ui| {
            ui.text(Style::new().font_size(40), "ab");
            ui.element(Style::new().w(10).h(10));
            ui.text(Style::new().font_size(40), "ab");
        });
        solve_at(&mut solver, 300, 0);
        let mut ui = solver.begin_host_frame(0);
        ui.container(Style::new().row().baseline_cross(), |ui| {
            ui.text(Style::new().font_size(20), "ab");
            ui.container(inner.w(40), |ui| {
                ui.text(Style::new().font_size(10), "ab");
            });
        });
        solve_at(&mut solver, 300, 0);
        [1, 2, 3].map(|index| solver.node_rect(index).y)
    };
    assert_eq!(
        solve_tops(Style::new().masonry().baseline_cross()),
        solve_tops(Style::new())
    );
}

// Catches a line of a wrap or a stack on the baseline whose children all reach below their bottoms to their baselines,
// which started the next line below the baseline and past the height Pass 3 gave the row.
#[test]
fn the_next_line_of_a_baseline_wrap_starts_where_pass3_ended_a_line_of_overflowing_texts() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new(), |ui| {
        for row in [Style::new().row().wrap(), Style::new().row_or_col()] {
            ui.container(row.baseline_cross().w(100), |ui| {
                ui.text(Style::new().font_size(40).w(60).h(10), "ab");
                ui.element(Style::new().w(60).h(10));
            });
        }
    });
    solve_at(&mut solver, 300, 0);
    for [row, last] in [[1, 3], [4, 6]] {
        let [row, last] = [row, last].map(|index| solver.node_rect(index));
        assert_eq!([last.y + last.h, row.h], [row.y + row.h, 20]);
    }
}

// Catches a child with `expand_h` in a row on the baseline that takes the height of the line below its baseline, so its
// bottom passes the bottom of the row and of its line in a wrap.
#[test]
fn expand_h_leaves_the_children_of_a_baseline_row_at_their_heights() {
    let solve_boxes = |expand: Style| {
        let mut solver = LayoutSolver::new();
        let mut ui = solver.begin_host_frame(0);
        ui.container(Style::new(), |ui| {
            for row in [
                Style::new().row(),
                Style::new().row().wrap().w(100),
                Style::new().row_or_col().w(200),
            ] {
                ui.container(row.baseline_cross(), |ui| {
                    ui.text(Style::new().font_size(40), "ab");
                    ui.text(expand.font_size(14), "ab");
                });
            }
        });
        solve_at(&mut solver, 300, 0);
        (1..10)
            .map(|index| {
                let rect = solver.node_rect(index);
                [rect.x, rect.y, rect.w, rect.h]
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(solve_boxes(Style::new().expand_h()), solve_boxes(Style::new()));
}

// Catches a Pass 4 that looks up the glyphs of a text past a full slot of primitives, which rasterizes glyphs that draw
// nothing, as many as the visible text of a guest holds.
#[test]
fn pass4_looks_up_no_glyph_past_a_full_slot_of_primitives() {
    struct CountedGlyphs(usize);
    impl GlyphBitmaps for CountedGlyphs {
        fn find_glyph(&mut self, ch: char, font_size: u16, phase: u8) -> Option<GlyphBitmap> {
            self.0 += 1;
            DeterministicAtlas::default().find_glyph(ch, font_size, phase)
        }
        fn largest_ink_area(&self, font_size: u16) -> u64 {
            DeterministicAtlas::default().largest_ink_area(font_size)
        }
    }
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new(), |ui| {
        ui.text(Style::new().font_size(10).text_color(HOST_TEXT_COLOR), "abcdefghij");
    });
    let mut prims = vec![GpuPrimitive::default(); 4];
    let mut fonts = Fonts {
        metrics: DeterministicAtlas::default(),
        glyphs: CountedGlyphs(0),
    };
    let solved = solver.solve(
        ClipRect::from_viewport(0, 0, 300, 300),
        &ScrollStates::default(),
        -1,
        -1,
        0,
        None,
        None,
        &mut fonts,
        &mut prims,
    );
    assert_eq!(
        [fonts.glyphs.0, solved.emitted_primitives, solved.dropped_primitives],
        [4, 4, 6]
    );
}

// Catches a seam or an overlap of one device pixel between siblings that share a row at a fractional scale, which a length
// rounded on its own after the solve would leave, and a last sibling that stops short of the inner edge of its row.
#[test]
fn siblings_that_share_a_row_meet_edge_to_edge_at_every_fractional_scale() {
    for scale_permille in collect_zoom_scales(&[1083, 1333, 2750]) {
        for count in 3..=7_u16 {
            let shares = [Style::new().expand_w(), Style::new().w_permille(1000 / count)];
            for (kind, share) in shares.into_iter().enumerate() {
                let mut solver = LayoutSolver::new();
                let mut ui = solver.begin_host_frame(0);
                ui.container(Style::new().row().w(301).pad(3), |ui| {
                    for child in 1..=count {
                        let share = match kind {
                            1 if child == count => Style::new().w_permille(1000 - (count - 1) * (1000 / count)),
                            _ => share,
                        };
                        ui.container(share.h(10), |_| {});
                    }
                });
                solver.set_scale(scale_permille);
                solve_at(&mut solver, 400, 0);
                let row = solver.scratch[0];
                let inner_left = row.x + i32::from(solver.frame.elements()[0].padding[3]);
                let edges: Vec<[i32; 2]> = (1..=usize::from(count))
                    .map(|index| {
                        let rect = solver.node_rect(index);
                        [rect.x, rect.x + rect.w]
                    })
                    .collect();
                let case = format!("{count} children of kind {kind} at {scale_permille}");
                assert_eq!(edges[0][0], inner_left, "{case}");
                assert!(edges.windows(2).all(|pair| pair[0][1] == pair[1][0]), "{case}");
                assert_eq!(edges[edges.len() - 1][1], inner_left + row.inner_w, "{case}");
            }
        }
    }
}

// Catches a length rounded up or to the nearest, which makes a row of fixed cells that fills its parent at 1x overflow and
// wrap its last cell at another scale.
#[test]
fn fixed_cells_that_fill_their_row_at_one_to_one_stay_on_one_line_at_every_scale() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().col(), |ui| {
        ui.container(Style::new().row().wrap().w(132).gap(4), |ui| {
            for _ in 0..4 {
                ui.container(Style::new().w(30).h(10), |_| {});
            }
        });
    });
    for scale_permille in 250..=10_000 {
        solver.set_scale(scale_permille);
        solve_at(&mut solver, 30_000, 0);
        let row = solver.node_rect(1);
        let last = solver.node_rect(5);
        assert_eq!(last.y, row.y, "{scale_permille}");
        assert!(last.x + last.w <= row.x + row.w, "{scale_permille}");
    }
}

// Catches a length rounded up or to the nearest, a width, a height, a border or a shadow of 1 that a scale below 1 drops to
// 0, a converted permille width, a font of 0 converted before it takes its default, a picture whose sides do not each
// convert like a length, bounds of a shared record converted twice, the gap word of a line converted with its plus one, an
// offset rounded toward 0, a hover paint that keeps its logical radius, and a hover border of 1 that a scale below 1 drops to
// 0.
#[test]
fn every_length_of_a_frame_converts_down_and_a_set_size_keeps_at_least_one_device_pixel() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().col(), |ui| {
        let lit = Paint::new().border(PAINT_BORDER, 1).radius(8);
        let card = Style::new()
            .id(CARD)
            .takes_pointer()
            .w(21)
            .h(21)
            .pad(1)
            .gap(3)
            .radius(5);
        let card = card.bg(PAINT_REST_BG).border(PAINT_BORDER, 1).shadow(1);
        ui.container(card.hover(lit), |_| {});
        ui.container(Style::new().w(1).h(1), |_| {});
        ui.container(Style::new().w_permille(500).h(4), |_| {});
        ui.text(Style::new().text_color(HOST_TEXT_COLOR), "a");
        ui.pixels(Style::new(), &[[0; 4]; 15], 3, 5, "");
        let bounded = Style::new().expand_w().max_w(30).min_h(10);
        ui.container(bounded, |_| {});
        ui.container(bounded, |_| {});
        ui.container(Style::new().row().wrap().w(10).line_gap(3), |ui| {
            ui.container(Style::new().w(10).h(4), |_| {});
            ui.container(Style::new().w(10).h(4), |_| {});
        });
        ui.container(Style::new().overlay().offset(-3, 0).w(4).h(4), |_| {});
    });
    assert_eq!(solver.elements().len(), 12);
    assert_eq!(solver.elements()[6].ext_index, solver.elements()[7].ext_index);
    let cases = [
        (1250, [26, 26, 1, 3, 6, 1, 1], 17, [3, 6], [37, 12], 8, -4, (1, 10.0)),
        (500, [10, 10, 0, 1, 2, 1, 1], 7, [1, 2], [15, 5], 3, -2, (1, 4.0)),
    ];
    for (scale_permille, card, font_px, picture, bounded, line_step, offset_x, painted) in cases {
        solver.set_scale(scale_permille);
        let center = [5, 5];
        let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
        let viewport = ClipRect::from_viewport(0, 0, 400, 300);
        let solved = solver.solve(
            viewport,
            &ScrollStates::default(),
            center[0],
            center[1],
            0,
            None,
            None,
            &mut DeterministicFonts::default(),
            &mut prims,
        );
        let elements = solver.frame.elements();
        let e = elements[1];
        let read = [
            e.width,
            e.height,
            e.padding[0],
            e.gap,
            e.corner_radius,
            e.border_width.into(),
            e.shadow_blur.into(),
        ];
        assert_eq!(read, card, "{scale_permille}");
        assert_eq!([elements[2].width, elements[2].height], [1, 1], "{scale_permille}");
        assert_eq!(elements[3].width, 500, "{scale_permille}");
        assert_eq!(elements[4].font_size & FONT_PX_MASK, font_px, "{scale_permille}");
        let rect = |index| solver.node_rect(index);
        assert_eq!([rect(5).w, rect(5).h], picture, "{scale_permille}");
        for index in [6, 7] {
            assert_eq!([rect(index).w, rect(index).h], bounded, "{scale_permille}");
        }
        assert_eq!(rect(10).y - rect(9).y, line_step, "{scale_permille}");
        assert_eq!(rect(11).x, offset_x, "{scale_permille}");
        assert_eq!(solved.hot_id, CARD, "{scale_permille}");
        let lit_box = find_box(&prims[..solved.emitted_primitives], rect(1));
        assert_eq!(
            (lit_box.border_width_and_sides, lit_box.radius),
            painted,
            "{scale_permille}"
        );
    }
}

// Catches a box of the Host in device pixels whose size, offset, hover paint or bounds the conversion scales, and a record it
// shares with a box in logical pixels that converts for both of them or for neither.
#[test]
fn a_device_box_of_the_host_keeps_what_it_wrote_beside_a_logical_box_that_shares_its_record() {
    let shared = Style::new().w(40).h(20).max_w(32).bg(PAINT_REST_BG);
    let lit = Paint::new().border(PAINT_BORDER, 4).radius(8);
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().col(), |ui| {
        ui.container(Style::new().h(100), |ui| {
            ui.device_px_container(shared.hover(lit).id(CARD).takes_pointer(), |_| {});
        });
        ui.container(Style::new().h(100), |ui| {
            ui.container(shared.hover(lit).id(ROW).takes_pointer(), |_| {});
        });
        ui.container(Style::new().expand_w().h(100), |ui| {
            let moved = Style::new().overlay().offset(8, 4).w(10).h(10);
            let moved = moved.bg(PAINT_REST_BG).id(PICTURE).takes_pointer();
            ui.device_px_container(moved.hover(lit), |_| {});
        });
    });
    let elements = solver.elements();
    assert_eq!(elements[2].ext_index, elements[4].ext_index);
    solver.set_scale(1250);
    for (index, rect, painted) in [
        (2, [0, 0, 32, 20], (4, 8.0)),
        (4, [0, 125, 40, 25], (5, 10.0)),
        (6, [8, 254, 10, 10], (4, 8.0)),
    ] {
        let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
        let solved = solver.solve(
            ClipRect::from_viewport(0, 0, 400, 300),
            &ScrollStates::default(),
            rect[0] + 1,
            rect[1] + 1,
            0,
            None,
            None,
            &mut DeterministicFonts::default(),
            &mut prims,
        );
        let solved_rect = solver.node_rect(index);
        let read = [solved_rect.x, solved_rect.y, solved_rect.w, solved_rect.h];
        assert_eq!(read, rect, "element {index}");
        let lit_box = find_box(&prims[..solved.emitted_primitives], solved_rect);
        assert_eq!(
            (lit_box.border_width_and_sides, lit_box.radius),
            painted,
            "element {index}"
        );
    }
}

// Catches a caret, a preedit line or a focus ring that keeps its width at every scale, and a field that leaves out its caret.
#[test]
fn the_caret_the_preedit_line_and_the_focus_ring_widen_with_the_scale() {
    let rest = ScrollStates::default();
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().col(), |ui| {
        ui.text_field_copy(Style::new().id(FIELD).text_color(HOST_TEXT_COLOR), "ab");
        ui.button(HOST_BUTTON, "Go", Variant::Secondary);
    });
    let [field, button] = [FIELD, HOST_BUTTON].map(|id| find_element(&solver, id));
    let focus = FocusedField {
        id: FIELD,
        caret: 2,
        anchor: 2,
        scroll_x: 0,
        scroll_y: 0,
        follows_caret: true,
    };
    let viewport = ClipRect::from_viewport(0, 0, 400, 300);
    let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
    for (scale_permille, line_px, ring_w, reach) in [(1999, 1, 3, 6), (2000, 2, 4, 8)] {
        solver.set_scale(scale_permille);
        solver.set_preedit("x");
        let fonts = &mut DeterministicFonts::default();
        let solved = solver.solve(viewport, &rest, -1, -1, 0, None, Some(focus), fonts, &mut prims);
        let caret = solver.caret_rect().expect("the field shows its caret");
        assert_eq!(caret.width(), line_px as u16, "{scale_permille}");
        let underline = (prims[..solved.emitted_primitives].iter())
            .find(|prim| prim.bg_color == HOST_TEXT_COLOR && prim.size[0] > prim.size[1] && prim.size[1] < 3.0);
        assert_eq!(
            underline.map(|prim| prim.size[1]),
            Some(line_px as f32),
            "{scale_permille}"
        );
        solver.solve(viewport, &rest, -1, -1, 0, None, Some(focus), fonts, &mut []);
        let element = solver.frame.elements()[field];
        let text_w = measure_text_width(&mut DeterministicAtlas::default(), "ab", element.font_size);
        let pad_w = i32::from(element.padding[1]) + i32::from(element.padding[3]);
        assert_eq!(solver.node_rect(field).w, text_w + line_px + pad_w, "{scale_permille}");
        let rect = solver.node_rect(button);
        let ring = find_focus_ring(&solver, button, viewport).unwrap();
        assert_eq!(ring.border_width_and_sides, ring_w as u32, "{scale_permille}");
        assert_eq!(ring.pos, [(rect.x - reach) as f32, (rect.y - reach) as f32]);
    }
}

// Catches a conversion that reads the elements a scale before converted, which multiplies the scales of two solves, a text
// that keeps the width Pass 1 measured at the scale before, and a frame of the host that a solve back at 1000 leaves in the
// device pixels of the last scale.
#[test]
fn a_frame_solved_at_one_scale_after_another_lays_out_like_a_new_solve_at_each() {
    let rest = ScrollStates::default();
    let build = |solver: &mut LayoutSolver| {
        let mut ui = solver.begin_host_frame(0);
        ui.container(Style::new().col().pad(5).gap(3), |ui| {
            ui.text(Style::new().text_color(HOST_TEXT_COLOR), "a text in its own width");
            ui.container(Style::new().row().gap(7), |ui| {
                ui.container(Style::new().w(33).h(21).pad(2), |_| {});
                ui.container(Style::new().expand_w().h(21), |_| {});
            });
            ui.container(Style::new().expand_w().max_w(30).min_h(10), |_| {});
        });
    };
    let mut kept = LayoutSolver::new();
    build(&mut kept);
    for scale_permille in [1250, 1500, 1000, 1750] {
        kept.set_scale(scale_permille);
        let capture = |fresh: &mut LayoutSolver| {
            build(fresh);
            fresh.set_scale(scale_permille);
        };
        assert_solves_like_a_new_solver(
            &mut kept,
            capture,
            PRIMITIVE_CAPACITY,
            NO_POINTER,
            |solver, _, prims| {
                let viewport = ClipRect::from_viewport(0, 0, 400, 300);
                let fonts = &mut DeterministicFonts::default();
                solver.solve(viewport, &rest, -1, -1, 0, None, None, fonts, prims)
            },
        );
    }
}

// Catches a bound that passes `u16::MAX` device pixels at a scale, where a width of the same element stops there.
#[test]
fn a_bound_stops_at_the_largest_device_width() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().col(), |ui| {
        ui.container(Style::new().expand_w().max_w(40_000).h(4), |_| {});
    });
    solver.set_scale(2000);
    solve_view(&mut solver, ClipRect::from_viewport(0, 0, 200_000, 100), 0);
    assert_eq!(solver.node_rect(1).w, i32::from(u16::MAX));
}

// Catches a conversion that leaves the mask of a record under the sizing block of another record whose start lies before
// it, which hands the solver a mask Pass 0 never checked, and a conversion that changes the table the guest wrote.
#[test]
fn a_sizing_block_over_the_mask_of_another_record_leaves_that_mask_as_pass0_read_it() {
    let mut arena = TestArena::new();
    let layout = arena.layout;
    let frame_end = layout.frame_arena_offset + layout.frame_arena_size;
    let frame_bytes_used = 64;
    let table = frame_end - frame_bytes_used;
    let words = [EXT_SIZING, EXT_SIZING, 50 << 16, 0, 0, 0];
    arena.write_words(table, &words);
    arena.ext = [table, words.len() as u32];
    let root = UiElement {
        parent_index: u32::MAX,
        layout_flags: CONTAINER_COL,
        ..UiElement::default()
    };
    let first = UiElement {
        parent_index: 0,
        height: 4,
        ext_index: 1,
        ..UiElement::default()
    };
    let second = UiElement {
        parent_index: 0,
        layout_flags: LAYOUT_EXPAND_W,
        height: 4,
        ext_index: 2,
        ..UiElement::default()
    };
    let mut solver = LayoutSolver::new();
    arena
        .capture(&mut solver, &[root, first, second], frame_bytes_used)
        .unwrap();
    solver.set_scale(2000);
    solve_view(&mut solver, ClipRect::from_viewport(0, 0, 400, 300), 0);
    assert_eq!(solver.frame.logical_ext_words(), words);
    assert_eq!(solver.frame.ext_words[1], EXT_SIZING);
    assert_eq!(solver.node_rect(2).w, 100);
}

// Catches a frame the worker converted at one scale that the solve at another converts from its device pixels, a Pass 0
// that keeps the scale of the frame before and leaves a new frame unconverted, and a cleared frame that still hands the
// elements of the frame before to the DevTools and leaves the next frame of the host unconverted.
#[test]
fn a_frame_converted_on_the_worker_converts_again_from_what_the_guest_wrote() {
    let mut arena = TestArena::new();
    let root = UiElement {
        parent_index: u32::MAX,
        layout_flags: CONTAINER_COL,
        padding: [5; 4],
        ..UiElement::default()
    };
    let card = UiElement {
        parent_index: 0,
        width: 100,
        height: 21,
        ..UiElement::default()
    };
    let collect_rects = |solver: &LayoutSolver| [0, 1].map(|index| solver.node_rect(index));
    let mut expected = LayoutSolver::new();
    arena.capture(&mut expected, &[root, card], 0).unwrap();
    expected.set_scale(1500);
    solve_at(&mut expected, 400, 0);

    let mut solver = LayoutSolver::new();
    arena.capture(&mut solver, &[root, card], 0).unwrap();
    solver.frame.convert_to_scale(1250);
    solver.set_scale(1500);
    solve_at(&mut solver, 400, 0);
    assert_eq!(collect_rects(&solver), collect_rects(&expected));
    assert_eq!(solver.elements(), [root, card]);

    let narrow = UiElement { width: 60, ..card };
    let mut expected = LayoutSolver::new();
    arena.capture(&mut expected, &[root, narrow], 0).unwrap();
    expected.set_scale(1250);
    solve_at(&mut expected, 400, 0);
    arena.capture(&mut solver, &[root, narrow], 0).unwrap();
    solver.frame.convert_to_scale(1250);
    solver.set_scale(1250);
    solve_at(&mut solver, 400, 0);
    assert_eq!(collect_rects(&solver), collect_rects(&expected));

    solver.clear();
    assert_eq!(solver.frame.scale_permille(), DEFAULT_SCALE_PERMILLE);
    assert!(solver.elements().is_empty());
}

// Catches a watched size rounded down, which reads back 20 for a box the guest wrote 21 wide, a position rounded down, a
// scroll and a content height that miss each other at the end of the page, a root wider than the viewport its guest reads,
// a size that overflows its box once converted, and a box of 0 device pixels that a scale below 1 reads as 1.
#[test]
fn a_watched_box_reads_back_what_the_guest_wrote_and_fits_the_device_box() {
    let mut arena = TestArena::new();
    let watched_root = |watch: u32, padding: u16| UiElement {
        id: ROW,
        parent_index: u32::MAX,
        layout_flags: CONTAINER_COL | LAYOUT_SCROLL_Y | watch << WATCH_SHIFT,
        padding: [padding; 4],
        ..UiElement::default()
    };
    let card = UiElement {
        id: CARD,
        parent_index: 0,
        layout_flags: WATCH_SIZE_AND_VISIBILITY << WATCH_SHIFT,
        width: 21,
        height: 21,
        ..UiElement::default()
    };
    let mut solver = LayoutSolver::new();
    let mut entries = Vec::new();
    let from_whole_px = |scales: Vec<u16>| scales.into_iter().filter(|&scale| scale >= 1000);
    for scale_permille in from_whole_px(collect_zoom_scales(&[])) {
        arena
            .capture(&mut solver, &[watched_root(WATCH_SIZE_AND_VISIBILITY, 0), card], 0)
            .unwrap();
        solver.set_scale(scale_permille);
        solve_at(&mut solver, 400, 0);
        solver.build_watch_entries(&[], &mut entries);
        assert_eq!([entries[1].width, entries[1].height], [21, 21], "{scale_permille}");
    }

    let filler = |height: u16| UiElement {
        parent_index: 0,
        height,
        ..UiElement::default()
    };
    for scale_permille in collect_zoom_scales(&[1083, 1333, 2750]) {
        solver.set_scale(scale_permille);
        for content_h in [1, 21, 333, 1001] {
            let scrolled = [watched_root(WATCH_SCROLL, 3), filler(content_h)];
            arena.capture(&mut solver, &scrolled, 0).unwrap();
            for view_h in [7, 100, 301] {
                let viewport = ClipRect::from_viewport(0, 0, 200, view_h);
                solve_view(&mut solver, viewport, i32::MAX);
                solver.build_watch_entries(&[], &mut entries);
                let root = entries[0];
                let case = format!("{content_h} in {view_h} at {scale_permille}");
                assert!(
                    root.scroll_y as i64 + root.height as i64 >= root.content_height as i64,
                    "{case}"
                );
            }
        }
        arena
            .capture(&mut solver, &[watched_root(WATCH_SIZE_AND_VISIBILITY, 0)], 0)
            .unwrap();
        for device_w in 1..=300 {
            solve_view(&mut solver, ClipRect::from_viewport(0, 0, device_w, 50), 0);
            solver.build_watch_entries(&[], &mut entries);
            let viewport_width = to_logical_size(device_w.into(), scale_permille);
            assert_eq!(
                i64::from(entries[0].width),
                viewport_width,
                "{device_w} at {scale_permille}"
            );
            let child_w = to_device_size(entries[0].width, scale_permille);
            let child_h = to_device_size(entries[0].height, scale_permille);
            assert!(
                child_w <= device_w as u32 && child_h <= 50,
                "{device_w} at {scale_permille}"
            );
            let past_w = to_device_px(entries[0].width + 1, scale_permille);
            assert!(past_w > device_w as u32, "{device_w} at {scale_permille}");
        }
    }

    let page = [watched_root(WATCH_SIZE_AND_VISIBILITY, 0), card, filler(400)];
    arena.capture(&mut solver, &page, 0).unwrap();
    solver.set_scale(1250);
    solve_view(&mut solver, ClipRect::from_viewport(0, 0, 200, 300), 6);
    solver.build_watch_entries(&[], &mut entries);
    assert_eq!(entries[1].y, -4);
    assert_eq!([entries[1].dev_inner_width, entries[1].dev_inner_height], [26, 26]);

    arena
        .capture(&mut solver, &[watched_root(WATCH_SIZE_AND_VISIBILITY, 0)], 0)
        .unwrap();
    solver.set_scale(500);
    solve_view(&mut solver, ClipRect::from_viewport(0, 0, 0, 50), 0);
    solver.build_watch_entries(&[], &mut entries);
    assert_eq!(entries[0].width, 0);
}

// Catches a length that misses its floor below the floor of its track or its full size above the ceil, a floor in logical
// pixels at a scale, a length between the two off the line from its floor to its full size, a font that loses its style
// bits, and a length with no flag that moves.
#[test]
fn each_length_runs_from_its_floor_to_its_full_size_at_every_scale_and_a_length_with_no_flag_stays() {
    let full = Style::new().w(50).h(10).pad_xy(20, 12).gap(10).font_size(30).bold();
    let full = full.radius(12).shadow(8);
    let floor = Style::new().w(50).h(10).pad_xy(4, 2).gap(2).font_size(10).bold();
    let floor = floor.radius(2).shadow(1).w(20).h(4);
    let fluid = Style::new()
        .bold()
        .cq_w(20, 50)
        .cq_h(4, 10)
        .cq_pad_xy([4, 20], [2, 12])
        .cq_gap(2, 10)
        .cq_font_size(10, 30)
        .cq_radius(2, 12)
        .cq_shadow(1, 8);
    let solve = |scale_permille: u16, track_w: u16, child: Style<Ext>| {
        let mut solver = LayoutSolver::new();
        capture_host_frame(&mut solver, |ui| {
            ui.container(Style::new().col(), |ui| {
                ui.container(CQ_TRACK.w(track_w), |ui| {
                    ui.element(child);
                    ui.element(full.cq_gap(2, 10));
                });
            });
        });
        solver.set_scale(scale_permille);
        solve_at(&mut solver, 2000, 0);
        let elements = solver.frame.elements();
        (elements[2], elements[3], solver.find_cq_progress(2))
    };
    for scale_permille in collect_zoom_scales(&[]) {
        let (floor_element, ..) = solve(scale_permille, 50, floor.to_ext());
        let (full_element, ..) = solve(scale_permille, 50, full.to_ext());
        for track_w in [50, 200, 1000] {
            let (child, sibling, progress) = solve(scale_permille, track_w, fluid);
            let progress = progress.expect("the child follows the track");
            let lerp = |floor: u16, full: u16| calculate_cq_length(floor.into(), full.into(), progress) as u16;
            let font_px_26_6 = |element: UiElement| u32::from(element.font_size & FONT_PX_MASK) << 6;
            let font_px_26_6 = calculate_cq_length(font_px_26_6(floor_element), font_px_26_6(full_element), progress);
            let expected = match track_w {
                50 => floor_element,
                1000 => full_element,
                _ => UiElement {
                    width: lerp(floor_element.width, full_element.width),
                    height: lerp(floor_element.height, full_element.height),
                    padding: array::from_fn(|side| lerp(floor_element.padding[side], full_element.padding[side])),
                    gap: lerp(floor_element.gap, full_element.gap),
                    font_size: FONT_BOLD | ((font_px_26_6 + 32) >> 6) as u16,
                    corner_radius: lerp(floor_element.corner_radius, full_element.corner_radius),
                    shadow_blur: lerp(floor_element.shadow_blur.into(), full_element.shadow_blur.into()) as u8,
                    ..full_element
                },
            };
            let at = format!("{scale_permille} {track_w}");
            let ext_index = child.ext_index;
            assert_eq!(child, UiElement { ext_index, ..expected }, "{at}");
            let ext_index = sibling.ext_index;
            let gap = child.gap;
            assert_eq!(
                sibling,
                UiElement {
                    gap,
                    ext_index,
                    ..full_element
                },
                "{at}"
            );
        }
    }
}

// Catches the floor and the ceil of a track taken in device pixels, where two of them fall on one device pixel at a scale
// below 1 and divide by 0, and a progress read from the device pixels of the inner width of the track.
#[test]
fn a_track_takes_its_floor_and_its_ceil_in_logical_pixels_at_every_scale() {
    let find_progress = |scale_permille: u16, track_w: u16, floor: u16, ceil: u16| {
        let mut solver = LayoutSolver::new();
        capture_host_frame(&mut solver, |ui| {
            ui.container(Style::new().col(), |ui| {
                ui.container(Style::new().col().w(track_w).cq_track(floor, ceil), |ui| {
                    ui.element(Style::new().h(4).cq_pad(1, 0));
                });
            });
        });
        solver.set_scale(scale_permille);
        solve_at(&mut solver, 1000, 0);
        solver.find_cq_progress(2)
    };
    assert_eq!(find_progress(500, 100, 100, 101), Some(CQ_PROGRESS_ONE));
    assert_eq!(find_progress(250, 2, 1, 3), Some(CQ_PROGRESS_ONE));
    assert_eq!(find_progress(1000, 200, CQ_FLOOR, CQ_CEIL), Some(HALF_PROGRESS));
    for scale_permille in collect_zoom_scales(&[]) {
        let device_w = to_device_size(200, scale_permille);
        let inner_w = to_logical_size(device_w.into(), scale_permille);
        let progress = calculate_cq_progress(inner_w, CQ_FLOOR, CQ_CEIL, false);
        let found = find_progress(scale_permille, 200, CQ_FLOOR, CQ_CEIL);
        assert_eq!(found, Some(progress), "{scale_permille}");
    }
}

// Catches a lerp that loses its sign when the floor of a length lies above its full size, and a row that keeps the used
// width of the full size of a child that grew, which leaves the row out of deficit.
#[test]
fn a_length_whose_floor_lies_above_its_full_size_grows_toward_its_floor_and_puts_its_row_in_deficit() {
    let mut solver = LayoutSolver::new();
    capture_host_frame(&mut solver, |ui| {
        ui.container(CQ_TRACK, |ui| {
            ui.container(Style::new().row().w(100), |ui| {
                ui.text(Style::new().font_size(10).cq_pad_xy([20, 0], [0, 0]), "abcd");
                ui.element(Style::new().w(40).h(10));
            });
        });
    });
    solve_at(&mut solver, CQ_CEIL.into(), 0);
    assert!(solver.scratch[1].remaining_free_w >= 0);
    solve_at(&mut solver, 200, 0);
    assert_eq!(solver.elements()[2].padding, [0, 10, 0, 10]);
    solve_at(&mut solver, CQ_FLOOR.into(), 0);
    assert_eq!(solver.elements()[2].padding, [0, 20, 0, 20]);
    assert!(solver.scratch[1].remaining_free_w < 0);
}

// Catches a text that reads the track of its direct parent, which the fit row inside the card does not declare, and a row
// whose width follows the scaled text inside it.
#[test]
fn a_text_in_a_row_of_a_card_follows_the_track_of_the_card() {
    let mut solver = LayoutSolver::new();
    capture_host_frame(&mut solver, |ui| {
        ui.container(Style::new().col(), |ui| {
            ui.container(CQ_TRACK.w(200), |ui| {
                ui.container(Style::new().row(), |ui| {
                    ui.text(Style::new().cq_font_size(10, 20), "abcd");
                });
            });
        });
    });
    solve_at(&mut solver, 400, 0);
    assert_eq!(solver.find_cq_progress(3), Some(HALF_PROGRESS));
    assert_eq!(solver.elements()[3].font_size, 15);
    let [row, text] = [2, 3].map(|index| solver.node_rect(index).w);
    assert_eq!([row, text], [48, 36]);
}

// Catches a font that follows its track in whole pixels, whose text keeps the width of the whole size below it until the
// next whole size widens it at once.
#[test]
fn a_text_between_two_whole_font_sizes_measures_between_their_widths() {
    let solve_text_w = |text: Style<Ext>| {
        let mut solver = LayoutSolver::new();
        capture_host_frame(&mut solver, |ui| {
            ui.container(Style::new().col(), |ui| {
                ui.container(CQ_TRACK.w(153), |ui| {
                    ui.container(Style::new().row(), |ui| {
                        ui.text(text, "abcdefghij");
                    });
                });
            });
        });
        solve_at(&mut solver, 400, 0);
        solver.node_rect(3).w
    };
    let [below, above] = [20, 21].map(|px| solve_text_w(Style::new().font_size(px).to_ext()));
    let between = solve_text_w(Style::new().cq_font_size(16, 32).cq_linear());
    assert!(below < between && between < above, "{below} {between} {above}");
}

// Catches a wrapping text whose font follows its track in whole pixels, which at each new whole size widens every line at
// once and takes a word to a new line while its box grows by one pixel.
#[test]
fn the_lines_of_a_wrapping_text_on_a_track_move_one_way_as_its_track_grows() {
    let text = "a ".repeat(200);
    let fluid = Style::new().wrap().expand_w().cq_font_size(8, 12).cq_linear();
    let mut line_counts = Vec::new();
    for track_w in CQ_FLOOR..=CQ_CEIL {
        let mut solver = LayoutSolver::new();
        capture_host_frame(&mut solver, |ui| {
            ui.container(Style::new().col(), |ui| {
                ui.container(CQ_TRACK.w(track_w), |ui| {
                    ui.text(fluid, text.as_str());
                });
            });
        });
        solve_at(&mut solver, 400, 0);
        let mut metrics = DeterministicAtlas::default();
        let line_h = solver.find_text_size(2, &mut metrics).line_height();
        line_counts.push(solver.node_rect(2).h / line_h);
    }
    let steps: Vec<i32> = (line_counts.windows(2))
        .map(|pair| (pair[1] - pair[0]).signum())
        .filter(|&step| step != 0)
        .collect();
    assert!(steps.windows(2).all(|pair| pair[0] == pair[1]), "{line_counts:?}");
}

// Catches a text between two whole font sizes whose glyphs come from the whole size below it, which draws them up to a
// pixel smaller than the nearest whole size.
#[test]
fn a_text_between_two_whole_font_sizes_draws_the_glyphs_of_the_nearest_whole_size() {
    struct GlyphSizes(Vec<u16>);
    impl GlyphBitmaps for GlyphSizes {
        fn find_glyph(&mut self, ch: char, font_size: u16, phase: u8) -> Option<GlyphBitmap> {
            self.0.push(font_size & FONT_PX_MASK);
            DeterministicAtlas::default().find_glyph(ch, font_size, phase)
        }
        fn largest_ink_area(&self, font_size: u16) -> u64 {
            DeterministicAtlas::default().largest_ink_area(font_size)
        }
    }
    let fluid = Style::new().text_color(HOST_TEXT_COLOR);
    let fluid = fluid.cq_font_size(16, 32).cq_linear();
    for (track_w, px) in [(153, 20), (160, 21)] {
        let mut solver = LayoutSolver::new();
        capture_host_frame(&mut solver, |ui| {
            ui.container(Style::new().col(), |ui| {
                ui.container(CQ_TRACK.w(track_w), |ui| {
                    ui.text(fluid, "abc");
                });
            });
        });
        let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
        let mut fonts = Fonts {
            metrics: DeterministicAtlas::default(),
            glyphs: GlyphSizes(Vec::new()),
        };
        let viewport = ClipRect::from_viewport(0, 0, 400, 300);
        let rest = ScrollStates::default();
        solver.solve(viewport, &rest, -1, -1, 0, None, None, &mut fonts, &mut prims);
        assert_eq!(fonts.glyphs.0, [px; 3], "{track_w}");
    }
}

// Catches a hit test that measures a text between two whole font sizes at a whole size, which finds the letter after the
// one under the pointer at the size below and the letter before it at the size above.
#[test]
fn a_click_in_a_letter_of_a_text_between_two_whole_font_sizes_finds_that_letter() {
    let mut solver = LayoutSolver::new();
    capture_host_frame(&mut solver, |ui| {
        ui.container(Style::new().col(), |ui| {
            ui.container(CQ_TRACK.w(160), |ui| {
                ui.text(Style::new().cq_font_size(16, 32).cq_linear(), "abcdefghij");
            });
        });
    });
    solve_at(&mut solver, 400, 0);
    let rect = solver.node_rect(2);
    let hit = |x: i32| {
        let mut metrics = DeterministicAtlas::default();
        let hit = solver.find_text_pos_at(rect.x + x, rect.y + 4, false, true, &mut metrics);
        hit.map(|hit| hit.pos.byte_offset)
    };
    assert_eq!([108, 112].map(hit), [Some(8), Some(9)]);
}

// Catches a node that reads a track past the nearest one, a search that ignores the name of `cq_of` and stops at the inner
// track, and a node with no `cq_of` that skips a track with a name.
#[test]
fn the_nearest_track_wins_and_cq_of_reads_the_nearest_track_of_its_name_past_the_others() {
    let mut solver = LayoutSolver::new();
    capture_host_frame(&mut solver, |ui| {
        ui.container(Style::new().col(), |ui| {
            let outer = Style::new().col().w(400).cq_track(100, 500);
            ui.container(outer.cq_name(OUTER_TRACK), |ui| {
                ui.container(CQ_TRACK.w(200).cq_name(INNER_TRACK), |ui| {
                    let fluid = Style::new().h(4).cq_pad(1, 0);
                    ui.element(fluid);
                    ui.element(fluid.cq_of(OUTER_TRACK));
                    ui.element(fluid.cq_of(INNER_TRACK));
                });
            });
        });
    });
    solve_at(&mut solver, 1000, 0);
    let outer = calculate_cq_progress(400, 100, 500, false);
    let progress = [3, 4, 5].map(|index| solver.find_cq_progress(index));
    assert_eq!(progress, [Some(HALF_PROGRESS), Some(outer), Some(HALF_PROGRESS)]);
}

// Catches a track whose lengths follow its own progress, and the children of a track that read the track above it.
#[test]
fn a_track_with_lengths_follows_the_track_above_it_and_its_children_follow_it() {
    let mut solver = LayoutSolver::new();
    capture_host_frame(&mut solver, |ui| {
        ui.container(Style::new().col().cq_track(100, 500), |ui| {
            ui.container(CQ_TRACK.w(200).cq_pad(10, 20), |ui| {
                ui.element(Style::new().h(4).cq_pad(1, 0));
            });
        });
    });
    solve_at(&mut solver, 300, 0);
    assert_eq!(solver.find_cq_progress(1), Some(HALF_PROGRESS));
    assert_eq!(solver.elements()[1].padding, [15; 4]);
    let inner = calculate_cq_progress(170, CQ_FLOOR, CQ_CEIL, false);
    assert_eq!(solver.find_cq_progress(2), Some(inner));
}

// Catches a node with no track above it, a node whose `cq_of` names no track above it and a node on the root, any of which
// stays in the list and takes the lengths of its floor, and a lengths block on the root that fails Pass 0.
#[test]
fn lengths_with_no_track_to_follow_solve_like_the_frame_without_them() {
    let rest = ScrollStates::default();
    let write = |solver: &mut LayoutSolver, is_fluid: bool| {
        let fluid = |pad: u16, font_px: u16, radius: u16, name: u8| {
            if is_fluid {
                let style = Style::new().cq_pad(2, pad).cq_font_size(5, font_px);
                style.cq_radius(1, radius).cq_of(name)
            } else {
                let style = Style::new().pad(pad).font_size(font_px);
                style.radius(radius).to_ext()
            }
        };
        capture_host_frame(solver, |ui| {
            ui.container(fluid(8, 0, 0, 0).col(), |ui| {
                ui.text(fluid(6, 20, 4, 0), "abcd");
                ui.container(CQ_TRACK.cq_name(OUTER_TRACK), |ui| {
                    ui.text(fluid(6, 20, 0, INNER_TRACK), "efgh");
                });
            });
        });
    };
    let mut kept = LayoutSolver::new();
    write(&mut kept, true);
    assert_solves_like_a_new_solver(
        &mut kept,
        |fresh| write(fresh, false),
        PRIMITIVE_CAPACITY,
        NO_POINTER,
        |solver, _, prims| {
            let viewport = ClipRect::from_viewport(0, 0, CQ_FLOOR.into(), 300);
            let fonts = &mut DeterministicFonts::default();
            solver.solve(viewport, &rest, -1, -1, 0, None, None, fonts, prims)
        },
    );
}

// Catches a label or a button whose box keeps its full width around its smaller text, a sibling placed after the full
// width, a padding scaled on one side only, and a track with no width that takes its width from the lengths of its children.
#[test]
fn a_label_and_a_button_close_on_their_scaled_text_and_a_track_with_no_width_keeps_its_full_width() {
    let mut solver = LayoutSolver::new();
    capture_host_frame(&mut solver, |ui| {
        ui.container(Style::new().col(), |ui| {
            let row = Style::new().row().gap(10).cq_track(CQ_FLOOR, CQ_CEIL);
            ui.container(row, |ui| {
                ui.text(Style::new().cq_font_size(10, 20), "abcd");
                ui.element(Style::new().w(30).h(10));
            });
            ui.container(CQ_TRACK.w(CQ_FLOOR), |ui| {
                let button = Style::new().cq_font_size(10, 20);
                ui.text(button.cq_pad_xy([10, 20], [2, 4]), "abcd");
            });
        });
    });
    solve_at(&mut solver, 400, 0);
    let [row, label, sibling, button] = [1, 2, 3, 5].map(|index| solver.node_rect(index));
    assert_eq!([label.w, sibling.x - label.x, row.w], [24, 34, 88]);
    let text = solver.calculate_content_rect(5);
    let margins = [text.min_x - button.x, button.x + button.w - text.max_x];
    assert_eq!([margins[0], margins[1], text.max_x - text.min_x], [10, 10, 24]);
}

// Catches a wrapping text that breaks its lines at its full size inside the width it takes.
#[test]
fn an_expanding_wrapping_text_that_follows_a_track_breaks_its_lines_at_its_scaled_size() {
    let mut solver = LayoutSolver::new();
    capture_host_frame(&mut solver, |ui| {
        ui.container(CQ_TRACK, |ui| {
            let text = Style::new().cq_font_size(10, 20).wrap().expand_w();
            ui.text(text, "aaaa aaaa aaaa aaaa");
        });
    });
    solve_at(&mut solver, CQ_FLOOR.into(), 0);
    let text = solver.node_rect(1);
    assert_eq!([text.w, text.h], [100, 26]);
}

// Catches a frame solved at one width after another that keeps the lengths, the preferred widths, the minimum widths or
// the used width of a row of the width before, above the ceil, below the floor and between them.
#[test]
fn a_frame_with_tracks_solved_at_one_width_after_another_lays_out_like_a_new_solver() {
    let rest = ScrollStates::default();
    let mut kept = LayoutSolver::new();
    capture_host_frame(&mut kept, write_cq_tour);
    for view_w in [700, 120, 300, 120, 700] {
        let capture = |fresh: &mut LayoutSolver| capture_host_frame(fresh, write_cq_tour);
        assert_solves_like_a_new_solver(
            &mut kept,
            capture,
            PRIMITIVE_CAPACITY,
            NO_POINTER,
            |solver, _, prims| {
                let viewport = ClipRect::from_viewport(0, 0, view_w, 300);
                let fonts = &mut DeterministicFonts::default();
                solver.solve(viewport, &rest, -1, -1, 0, None, None, fonts, prims)
            },
        );
    }
}

// Catches a walk over the tracks that keeps the children, the sources or the path of the frame before, and one that
// allocates its lists again for a frame that fits in them.
#[test]
fn a_frame_with_other_tracks_reuses_the_lists_of_the_walk_and_lays_out_like_a_new_solver() {
    let write_bare_then_tracked = |ui: &mut Ui<&mut LayoutSolver>| {
        ui.container(Style::new().col(), |ui| {
            ui.element(Style::new().h(4).cq_pad(1, 8));
            ui.element(Style::new().h(4).cq_pad(2, 8));
            ui.container(CQ_TRACK.w(200), |ui| {
                ui.element(Style::new().h(4).cq_pad(3, 8));
            });
        });
    };
    let rest = ScrollStates::default();
    let mut kept = LayoutSolver::new();
    capture_host_frame(&mut kept, write_cq_tour);
    solve_at(&mut kept, 300, 0);
    let read_lists = |solver: &LayoutSolver| {
        let walk = &solver.cq_walk;
        [&walk.first_children, &walk.next_siblings, &walk.sources, &walk.path]
            .map(|list| (list.as_ptr(), list.capacity()))
    };
    let lists = read_lists(&kept);
    capture_host_frame(&mut kept, write_bare_then_tracked);
    assert_solves_like_a_new_solver(
        &mut kept,
        |fresh: &mut LayoutSolver| capture_host_frame(fresh, write_bare_then_tracked),
        PRIMITIVE_CAPACITY,
        NO_POINTER,
        |solver, _, prims| {
            let viewport = ClipRect::from_viewport(0, 0, 300, 300);
            let fonts = &mut DeterministicFonts::default();
            solver.solve(viewport, &rest, -1, -1, 0, None, None, fonts, prims)
        },
    );
    let progress = [1, 2, 4].map(|index| kept.find_cq_progress(index));
    assert_eq!(progress, [None, None, Some(HALF_PROGRESS)]);
    assert_eq!(read_lists(&kept), lists);
}

// Catches a row in deficit that shrinks a child that follows a track from the minimum width of its full size, which lies
// above its scaled preferred width and widens it past that width.
#[test]
fn a_row_in_deficit_widens_no_child_that_follows_a_track_past_its_preferred_width() {
    let mut solver = LayoutSolver::new();
    capture_host_frame(&mut solver, write_cq_tour);
    solve_at(&mut solver, 120, 0);
    assert!(solver.scratch[1].remaining_free_w < 0);
    for child in [2, 3, 4, 5] {
        let pref_w = solver.intrinsic[child].pref_w;
        assert!(solver.node_rect(child).w <= pref_w, "{child}");
    }
}

// Catches a resize that runs Pass 1 again for a frame with lengths that follow a track, which measures again every text of
// the frame, and a text with only a radius and a blur that follow a track, which a resize measures again.
#[test]
fn a_resize_measures_again_only_the_texts_whose_width_follows_a_track() {
    let rest = ScrollStates::default();
    let mut solver = LayoutSolver::new();
    capture_host_frame(&mut solver, |ui| {
        ui.container(CQ_TRACK, |ui| {
            ui.text(Style::new().cq_font_size(10, 20), "abcd");
            ui.text(Style::new().font_size(20), "efghij");
            let rounded = Style::new().font_size(20);
            ui.text(rounded.cq_radius(2, 4).cq_shadow(1, 2), "klm");
        });
    });
    let mut fonts = Fonts {
        metrics: CountingAtlas::default(),
        glyphs: DeterministicAtlas::default(),
    };
    for (view_w, advances) in [(100, 17), (200, 4)] {
        fonts.metrics.advances = 0;
        let viewport = ClipRect::from_viewport(0, 0, view_w, 300);
        solver.solve(viewport, &rest, -1, -1, 0, None, None, &mut fonts, &mut []);
        assert_eq!(fonts.metrics.advances, advances, "{view_w}");
    }
}

// Catches a conversion from the lengths of a progress, which writes them into the logical elements and scales them twice,
// and a new scale that keeps the lengths of the scale before.
#[test]
fn a_new_scale_with_tracks_converts_what_the_guest_wrote_and_solves_like_a_new_solver() {
    let rest = ScrollStates::default();
    let mut kept = LayoutSolver::new();
    capture_host_frame(&mut kept, write_cq_tour);
    let written = kept.elements().to_vec();
    solve_at(&mut kept, 120, 0);
    for scale_permille in collect_zoom_scales(&[1000]) {
        kept.set_scale(scale_permille);
        let capture = |fresh: &mut LayoutSolver| {
            capture_host_frame(fresh, write_cq_tour);
            fresh.set_scale(scale_permille);
        };
        assert_solves_like_a_new_solver(
            &mut kept,
            capture,
            PRIMITIVE_CAPACITY,
            NO_POINTER,
            |solver, _, prims| {
                let viewport = ClipRect::from_viewport(0, 0, 120, 300);
                let fonts = &mut DeterministicFonts::default();
                solver.solve(viewport, &rest, -1, -1, 0, None, None, fonts, prims)
            },
        );
        if scale_permille != DEFAULT_SCALE_PERMILLE {
            assert_eq!(kept.frame.logical_elements(), written, "{scale_permille}");
        }
    }
}

// Catches a length of the View that keeps the View it was first solved at, a parent without a width that leaves the view
// width out of its preferred width, and a length of the View taken from the logical size of the View at a scale.
#[test]
fn a_length_of_the_view_follows_the_view_at_every_scale_and_widens_its_parent() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().col(), |ui| {
        ui.container(Style::new().col().pad(8), |ui| {
            ui.element(Style::new().w_view_permille(500).h_view_permille(250));
        });
    });
    for scale_permille in [1000, 1250] {
        solver.set_scale(scale_permille);
        for [view_w, view_h] in [[800, 600], [1000, 400]] {
            solve_view(&mut solver, ClipRect::from_viewport(0, 0, view_w, view_h), 0);
            let [card, sized] = [1, 2].map(|index| solver.node_rect(index));
            let pad = sized.x - card.x;
            assert_eq!(
                [sized.w, sized.h],
                [view_w / 2, view_h / 4],
                "{scale_permille} {view_w}"
            );
            assert_eq!(card.w, sized.w + 2 * pad, "{scale_permille} {view_w}");
        }
    }
}

// Catches a length of the View that its bounds leave uncut, a scroll container that grows to a child with a height of the
// View, and a height in pixels on a baked height of the View that loses to it.
#[test]
fn bounds_cut_a_length_of_the_view_a_scroll_container_scrolls_past_it_and_pixels_take_its_place() {
    const SCROLLER: u64 = id("scroller");
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    let half_view = ui.bake(Style::new().h_view_permille(500));
    ui.container(Style::new().col(), |ui| {
        ui.element(Style::new().w(10).h_view_permille(500).min_h(100).max_h(300));
        ui.container(Style::new().col().scroll_y().h(150).id(SCROLLER), |ui| {
            ui.element(half_view.w(10));
        });
        ui.element(half_view.w(10).h(30));
    });
    let mut solved = Vec::new();
    for view_h in [100, 400, 1000] {
        let scrolls = ScrollStates::with_offset(SCROLLER, VERTICAL, 10_000);
        let viewport = ClipRect::from_viewport(0, 0, 200, view_h);
        let fonts = &mut DeterministicFonts::default();
        solver.solve(viewport, &scrolls, -1, -1, 0, None, None, fonts, &mut []);
        let [bounded, scroller, scrolled, pixels] = [1, 2, 3, 4].map(|index| solver.node_rect(index));
        solved.push([bounded.h, scrolled.h, scroller.y - scrolled.y, pixels.h]);
    }
    assert_eq!(solved, [[100, 50, 0, 30], [200, 200, 50, 30], [300, 500, 350, 30]]);
    let written = [1, 3, 4].map(|index| solver.restore_written_element(index).height);
    assert_eq!(written, [0, 0, 30]);
}

// Catches a Pass 1 that keeps the width a picture took from its aspect at the height of the View of its first solve.
#[test]
fn a_picture_with_a_height_of_the_view_takes_its_width_from_its_aspect_at_every_height_of_the_view() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().col(), |ui| {
        ui.pixels(Style::new().h_view_permille(250), &[], 200, 100, "");
    });
    for view_h in [400, 800] {
        solve_view(&mut solver, ClipRect::from_viewport(0, 0, 1000, view_h), 0);
        let rect = solver.node_rect(1);
        assert_eq!([rect.w, rect.h], [view_h / 2, view_h / 4]);
    }
}

// Catches a track that writes the height of its capture back over a height of the View after a resize, and a `cq_h` under
// a height of the View that moves the height along the track.
#[test]
fn a_track_leaves_a_height_of_the_view_to_the_view_and_a_resize_solves_like_a_new_solver() {
    let rest = ScrollStates::default();
    let build = |solver: &mut LayoutSolver| {
        let mut ui = solver.begin_host_frame(0);
        let tracked_h = ui.bake(Style::new().cq_h(10, 50));
        ui.container(CQ_TRACK, |ui| {
            ui.element(Style::new().w(20).cq_pad(4, 8).h_view_permille(500));
            ui.element(tracked_h.w(20).h_view_permille(500));
        });
    };
    let mut kept = LayoutSolver::new();
    build(&mut kept);
    let mut heights = Vec::new();
    for [view_w, view_h] in [[120, 400], [280, 800]] {
        solve_view(&mut kept, ClipRect::from_viewport(0, 0, view_w, view_h), 0);
        heights.push([1, 2].map(|index| kept.node_rect(index).h));
    }
    assert_eq!(heights, [[200, 200], [400, 400]]);
    let viewport = ClipRect::from_viewport(0, 0, 280, 800);
    assert_solves_like_a_new_solver(&mut kept, build, PRIMITIVE_CAPACITY, NO_POINTER, |solver, _, prims| {
        let fonts = &mut DeterministicFonts::default();
        solver.solve(viewport, &rest, -1, -1, 0, None, None, fonts, prims)
    });
}

// Catches a conversion that takes a length of the View for a length the guest wrote and scales it into the logical
// elements, and a new scale that keeps the lengths of the View of the scale before.
#[test]
fn a_new_scale_converts_what_the_guest_wrote_under_lengths_of_the_view_and_solves_like_a_new_solver() {
    let rest = ScrollStates::default();
    let build = |solver: &mut LayoutSolver| {
        let mut ui = solver.begin_host_frame(0);
        ui.container(CQ_TRACK, |ui| {
            let sized = Style::new().cq_pad(4, 8).w_view_permille(250);
            ui.element(sized.h_view_permille(500));
            ui.text(Style::new().w_view_permille(400), "abcd");
        });
    };
    let mut kept = LayoutSolver::new();
    build(&mut kept);
    let written = kept.elements().to_vec();
    let viewport = ClipRect::from_viewport(0, 0, 200, 600);
    solve_view(&mut kept, viewport, 0);
    for scale_permille in [1250, 1000] {
        kept.set_scale(scale_permille);
        let capture = |fresh: &mut LayoutSolver| {
            build(fresh);
            fresh.set_scale(scale_permille);
        };
        assert_solves_like_a_new_solver(
            &mut kept,
            capture,
            PRIMITIVE_CAPACITY,
            NO_POINTER,
            |solver, _, prims| {
                let fonts = &mut DeterministicFonts::default();
                solver.solve(viewport, &rest, -1, -1, 0, None, None, fonts, prims)
            },
        );
        let found = (0..written.len()).map(|index| kept.restore_written_element(index));
        assert_eq!(found.collect::<Vec<_>>(), written, "{scale_permille}");
        if scale_permille != DEFAULT_SCALE_PERMILLE {
            assert_eq!(kept.frame.logical_elements(), written, "{scale_permille}");
        }
    }
}

// Catches a Pass 1 that runs again for a preedit over the lengths of a progress between the floor and the ceil, which
// takes them as the full size and moves them a second time.
#[test]
fn a_preedit_in_a_frame_with_a_track_solves_like_a_new_solver() {
    let rest = ScrollStates::default();
    let build = |solver: &mut LayoutSolver| {
        let mut ui = solver.begin_host_frame(0);
        ui.container(CQ_TRACK, |ui| {
            ui.text_field_copy(Style::new().id(FIELD), "ab");
            let text = Style::new().cq_font_size(10, 20);
            ui.text(text.cq_pad(4, 8), "abcd");
        });
    };
    let focus = FocusedField {
        id: FIELD,
        caret: 2,
        anchor: 2,
        scroll_x: 0,
        scroll_y: 0,
        follows_caret: true,
    };
    let viewport = ClipRect::from_viewport(0, 0, 200, 300);
    let mut kept = LayoutSolver::new();
    build(&mut kept);
    solve_view(&mut kept, viewport, 0);
    assert_solves_like_a_new_solver(&mut kept, build, PRIMITIVE_CAPACITY, NO_POINTER, |solver, _, prims| {
        solver.set_preedit("x");
        let fonts = &mut DeterministicFonts::default();
        solver.solve(viewport, &rest, -1, -1, 0, None, Some(focus), fonts, prims)
    });
}

// Catches a hover radius or blur drawn at full size on an element whose radius and blur rest below their full size, and a
// hover radius or blur that a full radius or blur of 0 divides by 0 or takes to 0.
#[test]
fn the_hover_radius_and_blur_of_an_element_follow_the_ratio_of_its_lengths() {
    let mut solver = LayoutSolver::new();
    capture_host_frame(&mut solver, |ui| {
        ui.container(Style::new().col().cq_track(400, 800), |ui| {
            let hover = Paint::new().radius(20).shadow(9);
            let card = Style::new().id(CARD).takes_pointer().w(80).h(30).bg(PAINT_REST_BG);
            let card = card.cq_radius(8, 16).cq_shadow(3, 6);
            ui.element(card.hover(hover));
            let square = Style::new().id(ROW).takes_pointer().w(80).h(30).bg(PAINT_REST_BG);
            ui.element(square.cq_radius(4, 0).hover(hover));
            let pill = Style::new().id(OTHER_ROW).takes_pointer().w(80).h(30).bg(PAINT_REST_BG);
            let pill = pill.cq_radius(5, 12);
            ui.element(pill.hover(Paint::new().radius(12)));
        });
    });
    let prims = solve_painted(&mut solver, NO_POINTER, 0);
    let [card, square, pill] = [1, 2, 3].map(|index| solver.node_rect(index));
    assert_eq!(find_box(&prims, card).radius, 8.0);
    let [card_center, square_center] = [1, 2].map(|index| calculate_center(&solver, index));
    let pill_center = calculate_center(&solver, 3);
    let prims = solve_painted(&mut solver, pill_center, 0);
    assert_eq!(find_box(&prims, pill).radius, 5.0);
    let prims = solve_painted(&mut solver, card_center, 0);
    let hovered = find_box(&prims, card);
    assert_eq!([hovered.radius, f32::from_bits(hovered.shadow_blur)], [10.0, 4.0]);
    let prims = solve_painted(&mut solver, square_center, 0);
    let hovered = find_box(&prims, square);
    assert_eq!([hovered.radius, f32::from_bits(hovered.shadow_blur)], [20.0, 9.0]);
}

// Catches a row that hands out the room of the full width of a child whose width follows a track, a preferred width left
// at full size, and a row in deficit that takes such a child off its width.
#[test]
fn a_row_hands_out_the_room_that_a_width_on_a_track_leaves_and_keeps_that_width_in_deficit() {
    let solve = |track_w: u16| {
        let mut solver = LayoutSolver::new();
        capture_host_frame(&mut solver, |ui| {
            ui.container(Style::new().col(), |ui| {
                let track = Style::new().row().w(track_w);
                ui.container(track.cq_track(CQ_FLOOR, CQ_CEIL), |ui| {
                    ui.element(Style::new().h(10).cq_w(20, 60));
                    ui.element(Style::new().h(10).expand_w());
                    ui.element(Style::new().h(10).cq_w(30, 40));
                });
            });
        });
        solve_at(&mut solver, 2000, 0);
        let [first, filler, last] = [2, 3, 4].map(|index| solver.node_rect(index));
        [first.w, filler.w, last.w, last.x - first.x]
    };
    assert_eq!(solve(CQ_FLOOR), [20, 50, 30, 70]);
    assert_eq!(solve(CQ_CEIL), [60, 200, 40, 260]);
    assert_eq!(solve(40), [20, 0, 30, 20]);
}

// Catches a floor that gives a width in pixels to an element whose content or whose parent sets its width, and a floor
// that gives a height to an element whose content sets it.
#[test]
fn a_width_or_a_height_that_the_element_does_not_set_in_pixels_follows_no_track() {
    let solve = |is_fluid: bool| {
        let fluid = |style: Style| match is_fluid {
            true => style.cq_w(5, 0).cq_h(5, 0),
            false => style.to_ext(),
        };
        let mut solver = LayoutSolver::new();
        capture_host_frame(&mut solver, |ui| {
            ui.container(Style::new().col(), |ui| {
                ui.container(CQ_TRACK.w(CQ_FLOOR), |ui| {
                    ui.text(fluid(Style::new().font_size(20)), "abcd");
                    ui.element(fluid(Style::new().pad(8)).w_permille(500));
                });
            });
        });
        solve_at(&mut solver, 2000, 0);
        let rects = [2, 3].map(|index| solver.node_rect(index));
        rects.map(|rect| [rect.x, rect.y, rect.w, rect.h])
    };
    assert_eq!(solve(true), solve(false));
}

// Catches a walk that keeps the track of a subtree it left, a name that reads a track of another name, and a walk that
// takes the children of an element from the elements right after it.
#[test]
fn elements_written_between_the_children_of_another_parent_find_the_tracks_above_them() {
    let mut arena = TestArena::new();
    let layout = arena.layout;
    let bounds = u32::from(CQ_FLOOR) | u32::from(CQ_CEIL) << 16;
    let padding_flag = u32::from(CQ_LERP_PADDING) << CQ_LERP_FLAGS_SHIFT;
    let track = |name: u8| [EXT_CQ_TRACK, bounds, name.into()];
    let lengths = |name: u8| [EXT_CQ_LERP, 0, 0, 0, padding_flag, 0, name.into()];
    let tracks = [track(OUTER_TRACK), track(INNER_TRACK)].concat();
    let blocks = [lengths(0), lengths(OUTER_TRACK), lengths(INNER_TRACK)].concat();
    let words = [tracks, blocks].concat();
    let frame_bytes_used = (words.len() * size_of::<u32>()) as u32;
    let table = layout.frame_arena_offset + layout.frame_arena_size - frame_bytes_used;
    arena.write_words(table, &words);
    arena.ext = [table, words.len() as u32];
    let root = UiElement {
        parent_index: u32::MAX,
        layout_flags: CONTAINER_COL,
        ..UiElement::default()
    };
    let element = |parent_index, width, ext_index| UiElement {
        parent_index,
        width,
        height: 4,
        layout_flags: CONTAINER_COL,
        ext_index,
        ..UiElement::default()
    };
    let [outer, inner] = [1, 4];
    let [any, of_outer, of_inner] = [7, 14, 21];
    let elements = [
        root,
        element(0, 0, any),
        element(0, 200, outer),
        element(0, 300, inner),
        element(2, 0, of_inner),
        element(3, 0, any),
        element(2, 0, of_outer),
        element(2, 0, any),
    ];
    let mut solver = LayoutSolver::new();
    arena.capture(&mut solver, &elements, frame_bytes_used).unwrap();
    solve_at(&mut solver, 1000, 0);
    let progress = [1, 4, 5, 6, 7].map(|index| solver.find_cq_progress(index));
    let half = Some(HALF_PROGRESS);
    assert_eq!(progress, [None, None, Some(CQ_PROGRESS_ONE), half, half]);
}

// Catches the minimum widths of the whole frame measured after every Pass 1 for lengths that find no track or move no
// width, which a frame with no row in deficit never reads.
#[test]
fn only_lengths_that_move_a_width_measure_the_minimum_widths_before_a_row_is_in_deficit() {
    let solve = |lengths: fn(Style) -> Style<Ext>, track: Style<Ext>| {
        let mut solver = LayoutSolver::new();
        capture_host_frame(&mut solver, |ui| {
            ui.container(track, |ui| {
                ui.element(lengths(Style::new().w(80).h(30).pad(8).radius(12)));
            });
        });
        solve_at(&mut solver, 1000, 0);
        solver.min_widths.is_empty()
    };
    let radius: fn(Style) -> Style<Ext> = |style| style.cq_radius(5, 12);
    let padding: fn(Style) -> Style<Ext> = |style| style.cq_pad(4, 8);
    assert!(solve(radius, CQ_TRACK));
    assert!(solve(padding, Style::new().col().to_ext()));
    assert!(!solve(padding, CQ_TRACK));
}

// Catches a progress kept per record, so two elements that share one record of the ext table take the progress of the
// first.
#[test]
fn elements_that_share_a_record_take_the_progress_of_their_own_tracks() {
    let mut solver = LayoutSolver::new();
    capture_host_frame(&mut solver, |ui| {
        ui.container(Style::new().col(), |ui| {
            for track_w in [CQ_FLOOR, CQ_CEIL] {
                ui.container(CQ_TRACK.w(track_w), |ui| {
                    ui.element(Style::new().h(4).cq_pad(1, 0));
                });
            }
        });
    });
    solve_at(&mut solver, 400, 0);
    assert_eq!(solver.elements()[2].ext_index, solver.elements()[4].ext_index);
    let progress = [2, 4].map(|index| solver.find_cq_progress(index));
    assert_eq!(progress, [Some(0), Some(CQ_PROGRESS_ONE)]);
}

// Catches a page of the host, which takes no Pass 0, whose lengths never follow its track.
#[test]
fn a_page_of_the_host_with_a_track_takes_it() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    ui.container(CQ_TRACK, |ui| {
        ui.element(Style::new().cq_pad(10, 20).h(4));
    });
    solve_at(&mut solver, CQ_FLOOR.into(), 0);
    assert_eq!(solver.elements()[1].padding, [10; 4]);
}

// Catches lengths read from the device copy of the ext table, where at a scale the sizing block of another record converts
// the words of their floor.
#[test]
fn lengths_under_the_sizing_block_of_another_record_read_the_words_the_guest_wrote() {
    let mut arena = TestArena::new();
    let layout = arena.layout;
    let padding_flag = u32::from(CQ_LERP_PADDING) << CQ_LERP_FLAGS_SHIFT;
    let track = u32::from(CQ_FLOOR) | u32::from(CQ_CEIL) << 16;
    let words = [
        EXT_SIZING,
        EXT_CQ_LERP,
        20,
        20,
        0,
        padding_flag,
        0,
        0,
        EXT_CQ_TRACK,
        track,
        0,
    ];
    let frame_bytes_used = (words.len() * size_of::<u32>()) as u32;
    let table = layout.frame_arena_offset + layout.frame_arena_size - frame_bytes_used;
    arena.write_words(table, &words);
    arena.ext = [table, words.len() as u32];
    let root = UiElement {
        parent_index: u32::MAX,
        layout_flags: CONTAINER_COL,
        ext_index: 9,
        ..UiElement::default()
    };
    let element = |ext_index, padding| UiElement {
        parent_index: 0,
        height: 4,
        padding,
        ext_index,
        ..UiElement::default()
    };
    let elements = [root, element(1, [0; 4]), element(2, [40, 0, 40, 0])];
    let mut solver = LayoutSolver::new();
    arena.capture(&mut solver, &elements, frame_bytes_used).unwrap();
    solver.set_scale(1250);
    solve_at(&mut solver, 250, 0);
    assert_ne!(solver.frame.ext_words[2..4], words[2..4]);
    let [floor, full] = [20, 40].map(|px| to_device_px(px, 1250));
    let top = calculate_cq_length(floor, full, HALF_PROGRESS);
    assert_eq!(u32::from(solver.frame.elements()[2].padding[0]), top);
}

// Catches the sum of the grown widths added to a used width cut at the largest `i32`, which takes the cut sum below the
// inner width of a row whose children are wider than it.
#[test]
fn a_track_in_a_row_whose_used_width_passes_i32_max_leaves_the_row_in_deficit() {
    let mut solver = LayoutSolver::new();
    let shrinking = |pad_x: u16| Style::new().cq_pad_xy([0, pad_x], [0, 0]);
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().row().cq_track(2000, 3000), |ui| {
        ui.element(Style::new().w(u16::MAX).h(4));
        for _ in 0..16_384 {
            ui.element(shrinking(u16::MAX));
        }
        ui.element(shrinking(15_900));
    });
    solve_at(&mut solver, 1000, 0);
    assert_eq!(solver.intrinsic[0].used_child_w, i32::MAX);
    assert!(solver.scratch[0].remaining_free_w < 0);
}

#[test]
#[ignore]
fn measure_pixels_320x200_pass0() {
    measure_pixels_pass0(320, 200);
}

#[test]
#[ignore]
fn measure_pictures_in_five_fits_place_and_emit_at_two_scrolls() {
    let mut arena = TestArena::new();
    let fits = [
        IMAGE_FIT_CONTAIN,
        IMAGE_FIT_COVER,
        IMAGE_FIT_FILL,
        IMAGE_FIT_NONE,
        IMAGE_FIT_SCALE_DOWN,
    ];
    let table: Vec<u32> = (fits.iter())
        .flat_map(|&fit| build_image_record(8, 6, fit | IMAGE_PIXELATED))
        .collect();
    let table_bytes = arena.write_ext_table(&table);
    let pixels = arena.layout.heap_offset;
    arena.write_words(pixels, &[u32::MAX; 8 * 6]);
    let boxes = [[40, 40], [60, 30], [30, 60]];
    let root = UiElement {
        parent_index: u32::MAX,
        layout_flags: CONTAINER_WRAP_GREEDY | LAYOUT_SCROLL_Y,
        gap: 4,
        ..UiElement::default()
    };
    let pictures = (0..1_000).map(|index| {
        let [width, height] = boxes[index % boxes.len()];
        UiElement {
            parent_index: 0,
            layout_flags: PIXELS_LEAF,
            text_offset: pixels,
            text_len: 8 * 6 * 4,
            width,
            height,
            bg_color: PAINT_REST_BG,
            ext_index: (index % fits.len()) as u32 * 5 + 1,
            ..UiElement::default()
        }
    });
    let elements: Vec<UiElement> = iter::once(root).chain(pictures).collect();
    let mut solver = LayoutSolver::new();
    arena.capture(&mut solver, &elements, table_bytes).unwrap();
    let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
    let viewport = ClipRect::from_viewport(0, 0, 1280, 800);
    let scrolls = [0, 100].map(|scroll_y| scroll_root(&solver, scroll_y));
    let solve = |solver: &mut LayoutSolver, scrolls: &ScrollStates, prims: &mut [GpuPrimitive]| {
        solver.solve(
            viewport,
            scrolls,
            -1,
            -1,
            0,
            None,
            None,
            &mut DeterministicFonts::default(),
            prims,
        )
    };
    let images = scrolls.each_ref().map(|scrolls| {
        let emitted = solve(&mut solver, scrolls, &mut prims).emitted_primitives;
        filter_primitives(&prims[..emitted], PRIM_KIND_IMAGE).len() as u64
    });
    let name = "1,000 pictures in five fits, place and emit, two scrolls";
    println!("{name}: {images:?} pictures emitted");
    measure(name, "picture", || {
        let mut placed = 0;
        for frame in 0..MEASURED_FRAMES {
            let scroll = (frame % 2) as usize;
            solve(&mut solver, &scrolls[scroll], &mut prims);
            placed += images[scroll];
        }
        placed
    });
}

#[test]
#[ignore]
fn measure_pixels_1024x512_pass0() {
    measure_pixels_pass0(1024, 512);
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
            solver
                .capture_and_validate_pass0(&view, [0, 0], &mut EncodedImages::default())
                .unwrap();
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
    let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
    measure("layout Passes 1..4, 10,000 cards", "element", || {
        for _ in 0..MEASURED_FRAMES {
            solver.clear_solve();
            solver.solve(
                ClipRect::from_viewport(0, 0, 1000, 800),
                &scroll_root(&solver, 400_000),
                500,
                10,
                0,
                None,
                None,
                &mut DeterministicFonts::default(),
                &mut prims,
            );
        }
        MEASURED_FRAMES * elements.len() as u64
    });
}

#[test]
#[ignore]
fn measure_layout_solve_on_ten_thousand_fluid_cards() {
    measure_card_board(Style::new().masonry().gap(8), "fluid cards");
}

#[test]
#[ignore]
fn measure_layout_solve_on_ten_thousand_cards_that_fill_wrap_lines() {
    measure_card_board(Style::new().row().wrap().gap(8), "cards that fill wrap lines");
}

#[test]
#[ignore]
fn measure_layout_solve_on_ten_thousand_cards_in_a_row_of_columns() {
    measure_card_board(Style::new().wrap_columns().gap(8), "cards in a row of columns");
}

#[test]
#[ignore]
fn measure_layout_solve_on_ten_thousand_fluid_cards_with_a_baked_max_w() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().masonry().gap(8), |ui| {
        let card = Style::new().col().w(200).expand_w().pad(8).bg(HOST_ROOT_BG);
        let card = ui.bake(card.max_w(320));
        let text = Style::new().wrap().expand_w().font_size(14);
        for index in 0..10_000 {
            ui.container(card.id(item_id("card", index)), |ui| {
                ui.text(text.text_color(HOST_TEXT_COLOR), MEASURED_TEXT_LINE);
            });
        }
    });
    let elements = solver.elements().len() as u64;
    let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
    let viewport = ClipRect::from_viewport(0, 0, 1000, 800);
    solver.solve(
        viewport,
        &ScrollStates::default(),
        -1,
        -1,
        0,
        None,
        None,
        &mut DeterministicFonts::default(),
        &mut prims,
    );
    let on_card = calculate_center(&solver, 1);
    let pointers = [("pointer outside", NO_POINTER), ("pointer on a card", on_card)];
    for (pointer_name, [pointer_x, pointer_y]) in pointers {
        let name = format!("layout Passes 1..4, 10,000 fluid cards with a baked max_w, {pointer_name}");
        measure(&name, "element", || {
            for _ in 0..MEASURED_FRAMES {
                solver.clear_solve();
                solver.solve(
                    viewport,
                    &ScrollStates::default(),
                    pointer_x,
                    pointer_y,
                    0,
                    None,
                    None,
                    &mut DeterministicFonts::default(),
                    &mut prims,
                );
            }
            MEASURED_FRAMES * elements
        });
    }
}

#[test]
#[ignore]
fn measure_layout_solve_on_ten_thousand_cards_on_a_track() {
    measure_track_cards(true, "cards on a track");
}

#[test]
#[ignore]
fn measure_layout_solve_on_ten_thousand_cards_under_a_track_they_do_not_follow() {
    measure_track_cards(false, "cards with no fluid length");
}

#[test]
#[ignore]
fn measure_layout_solve_of_cards_on_a_track_at_a_new_font_size() {
    let rest = ScrollStates::default();
    let mut solver = LayoutSolver::new();
    write_track_cards(&mut solver, true);
    let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
    let mut solve = |solver: &mut LayoutSolver, fonts: &mut HostFonts, view_w| {
        let viewport = ClipRect::from_viewport(0, 0, view_w, 800);
        let started = Instant::now();
        solver.solve(viewport, &rest, -1, -1, 0, None, None, fonts, &mut prims);
        started.elapsed()
    };
    for (name, solves_at_floor) in [("a new", 1), ("a known", 2)] {
        let name = format!("layout Passes 2..4, 10,000 cards on a track, at {name} font size");
        measure_timed_batch(&name, "solve", 1, |samples| {
            let solve_sample = |_| {
                let fonts = &mut HostFonts::with_empty_system();
                solver.clear_solve();
                solve(&mut solver, fonts, 1400);
                let times = [0; 2].map(|_| {
                    let time = solve(&mut solver, fonts, 600);
                    solve(&mut solver, fonts, 1400);
                    time
                });
                times[solves_at_floor - 1]
            };
            (0..samples).map(solve_sample).collect()
        });
    }
}

#[test]
#[ignore]
fn measure_layout_solve_of_cards_on_a_track_between_two_whole_font_sizes() {
    for (script, title) in [("ASCII", "Card title"), ("Greek", "Τίτλος κάρτας")] {
        let name = format!("1 style, {script}, whole sizes");
        measure_fluid_titles(title, 1, [1000, 1200], &name);
        let name = format!("1 style, {script}, between whole sizes");
        measure_fluid_titles(title, 1, [1032, 1232], &name);
    }
}

#[test]
#[ignore]
fn measure_layout_solve_of_cards_on_a_track_in_many_font_sizes() {
    measure_fluid_titles("Card title", 9, [1000, 1200], "9 styles, whole sizes");
    measure_fluid_titles("Card title", 8, [1032, 1232], "8 styles, between whole sizes");
    measure_fluid_titles("Card title", 9, [1032, 1232], "9 styles, between whole sizes");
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

// Catches a scroll container that takes the height of its content past its `max_h`, scrolls past its last row, measures no
// content under a height or counts no lines of its own text, and an `expand_h` pane of a wrap, a stack, a masonry or a row
// on the baseline left at 0 px.
#[test]
fn a_scroll_container_measures_its_content_at_every_height_and_takes_the_height_its_parent_allows() {
    let mut solver = LayoutSolver::new();
    let mut solve_list = |rows: usize, list: Style<Ext>| {
        let mut ui = solver.begin_host_frame(0);
        ui.container(Style::new().col(), |ui| {
            ui.container(list, |ui| {
                for _ in 0..rows {
                    ui.element(Style::new().w(100).h(20));
                }
            });
        });
        let scrolls = ScrollStates::with_offset(SCROLLED_LIST, VERTICAL, i32::MAX);
        solve_scrolled(&mut solver, &scrolls, &mut []);
        let rows: Vec<NodeRect> = (2..2 + rows).map(|index| solver.node_rect(index)).collect();
        (solver.node_rect(1), solver.scroll_containers()[0], rows)
    };
    let bounded = Style::new().col().scroll_y().id(SCROLLED_LIST).max_h(300);
    let (short, record, _) = solve_list(2, bounded);
    assert_eq!([short.h, record.content[1]], [40, 40]);
    let (long, record, rows) = solve_list(50, bounded);
    assert_eq!([long.h, record.content[1], record.offset[1]], [300, 1000, 700]);
    let last = rows.last().unwrap();
    assert_eq!(last.y + last.h, long.y + long.h);
    let fixed = Style::new().col().scroll_y().id(SCROLLED_LIST).h(200).to_ext();
    let (fixed, record, _) = solve_list(50, fixed);
    assert_eq!([fixed.h, record.content[1], record.offset[1]], [200, 1000, 800]);

    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().col(), |ui| {
        let text = Style::new().w(600).h(300).scroll_y().id(SCROLLED_LIST).font_size(16);
        let lines = "line\n".repeat(49) + "last";
        ui.text(text.text_color(HOST_TEXT_COLOR), &lines);
    });
    let scrolls = ScrollStates::with_offset(SCROLLED_LIST, VERTICAL, i32::MAX);
    solve_scrolled(&mut solver, &scrolls, &mut []);
    let line_h = DeterministicFonts::default().metrics.find_size(16).line_height();
    assert_eq!(solver.scroll_containers()[0].content[1], 50 * line_h);
    let text = solver.node_rect(1);
    let mut bottoms = Vec::new();
    let metrics = &mut DeterministicFonts::default().metrics;
    solver.for_each_visible_element_line(1, metrics, |_, line| {
        bottoms.push(line.top_y + line.line_h);
    });
    assert_eq!(bottoms.last().copied(), Some(i64::from(text.y + text.h)));

    let parents = [
        ("a wrap", Style::new().row().wrap().to_ext()),
        ("a stack", Style::new().row_or_col().to_ext()),
        ("a masonry", Style::new().masonry().to_ext()),
        ("a row on the baseline", Style::new().row().baseline_cross().to_ext()),
    ];
    for (name, parent) in parents {
        let mut ui = solver.begin_host_frame(0);
        ui.container(Style::new().col(), |ui| {
            ui.container(parent.w(400).h(500), |ui| {
                let pane = Style::new().col().w(100).expand_h().scroll_y().id(SCROLLED_LIST);
                ui.container(pane, |ui| {
                    for _ in 0..3 {
                        ui.element(Style::new().w(100).h(20));
                    }
                });
            });
        });
        solve_scrolled(&mut solver, &ScrollStates::default(), &mut []);
        assert_eq!(solver.node_rect(2).h, 60, "{name}");
    }
}

// Catches a pane of a 3-pane layout that takes the height of its content, which pushes the page past the window, and a root
// with no `scroll_y` that scrolls.
#[test]
fn panes_that_expand_and_scroll_take_the_height_left_and_the_root_stays_still() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().col(), |ui| {
        ui.element(Style::new().w(100).h(50));
        ui.container(Style::new().row().expand_w().expand_h(), |ui| {
            for pane in [SCROLLED_LIST, OTHER_SCROLLED_LIST] {
                let style = Style::new().col().w(200).expand_h().scroll_y().id(pane);
                ui.container(style, |ui| {
                    for _ in 0..100 {
                        ui.element(Style::new().w(100).h(50));
                    }
                });
            }
        });
    });
    let scrolls = scroll_root(&solver, 300);
    solve_scrolled(&mut solver, &scrolls, &mut []);
    assert_eq!(solver.find_root_scroll(), None);
    assert_eq!(solver.node_rect(0).h, 600);
    for pane in [3, 104] {
        assert_eq!(solver.node_rect(pane).h, 550);
        assert_eq!(solver.node_rect(pane).y, 50);
    }
    assert!(
        solver
            .scroll_containers()
            .iter()
            .all(|record| record.content[1] == 5000)
    );
}

// Catches a pane with `expand_h` and `scroll_y` that gives no height to a parent sized by its children and ends at 0 px, a
// pane that a cut of its parent leaves past the bottom of the parent, a row that stretches a pane only up to its content,
// two panes that share a cut evenly or past a `min_h`, and a pane under a parent with a given height that stops taking the
// height left.
#[test]
fn a_pane_under_a_parent_sized_by_its_children_gives_its_content_and_takes_the_cut() {
    #[rustfmt::skip]
    struct PaneCase {
        name       : &'static str,
        parent     : Style<Ext>,
        beside_h   : u16,
        contents   : &'static [u16],
        last_min_h : u16,
        parent_h   : i32,
        pane_hs    : &'static [i32],
    }
    let col = Style::new().col().w(300);
    let row = Style::new().row().w(300);
    let cases = [
        PaneCase {
            name: "a col with no height",
            parent: col.to_ext(),
            beside_h: 30,
            contents: &[1000],
            last_min_h: 0,
            parent_h: 1030,
            pane_hs: &[1000],
        },
        PaneCase {
            name: "a col with max_h",
            parent: col.max_h(400),
            beside_h: 30,
            contents: &[1000],
            last_min_h: 0,
            parent_h: 400,
            pane_hs: &[370],
        },
        PaneCase {
            name: "a col with a height",
            parent: col.h(400).to_ext(),
            beside_h: 30,
            contents: &[1000],
            last_min_h: 0,
            parent_h: 400,
            pane_hs: &[370],
        },
        PaneCase {
            name: "a row with no height",
            parent: row.to_ext(),
            beside_h: 500,
            contents: &[1000],
            last_min_h: 0,
            parent_h: 1000,
            pane_hs: &[1000],
        },
        PaneCase {
            name: "a row with max_h",
            parent: row.max_h(600),
            beside_h: 500,
            contents: &[1000],
            last_min_h: 0,
            parent_h: 600,
            pane_hs: &[600],
        },
        PaneCase {
            name: "a col with min_h",
            parent: col.min_h(400),
            beside_h: 30,
            contents: &[100],
            last_min_h: 0,
            parent_h: 400,
            pane_hs: &[370],
        },
        PaneCase {
            name: "a col with expand_h under the root",
            parent: col.expand_h().to_ext(),
            beside_h: 30,
            contents: &[1000],
            last_min_h: 0,
            parent_h: 600,
            pane_hs: &[570],
        },
        PaneCase {
            name: "two panes under a col with max_h",
            parent: col.max_h(400),
            beside_h: 0,
            contents: &[1000, 200],
            last_min_h: 0,
            parent_h: 400,
            pane_hs: &[333, 67],
        },
        PaneCase {
            name: "two panes under a col with max_h, the second with min_h",
            parent: col.max_h(400),
            beside_h: 0,
            contents: &[1000, 200],
            last_min_h: 150,
            parent_h: 400,
            pane_hs: &[250, 150],
        },
    ];
    let ids = [SCROLLED_LIST, OTHER_SCROLLED_LIST];
    for case in cases {
        let mut solver = LayoutSolver::new();
        let mut ui = solver.begin_host_frame(0);
        ui.container(Style::new().col(), |ui| {
            ui.container(case.parent, |ui| {
                if case.beside_h > 0 {
                    ui.element(Style::new().w(100).h(case.beside_h));
                }
                for (at, (&content_h, &id)) in case.contents.iter().zip(&ids).enumerate() {
                    let pane = Style::new().col().w(200).expand_h().scroll_y().id(id);
                    let row = |ui: &mut Ui<&mut LayoutSolver>| {
                        ui.element(Style::new().w(100).h(content_h));
                    };
                    if at + 1 == case.contents.len() && case.last_min_h > 0 {
                        ui.container(pane.min_h(case.last_min_h), row);
                    } else {
                        ui.container(pane, row);
                    }
                }
            });
        });
        let name = case.name;
        let mut scrolls = ScrollStates::default();
        for &id in &ids {
            scrolls = scrolls.add_offset(id, VERTICAL, i32::MAX);
        }
        solve_scrolled(&mut solver, &scrolls, &mut []);
        assert_eq!(solver.node_rect(1).h, case.parent_h, "{name}");
        let records = solver.scroll_containers().to_vec();
        let pane_hs: Vec<i32> = (records.iter())
            .map(|record| solver.node_rect(record.index as usize).h)
            .collect();
        assert_eq!(pane_hs, case.pane_hs, "{name}");
        for (record, &content_h) in records.iter().zip(case.contents) {
            let pane = solver.node_rect(record.index as usize);
            let max_scroll = (i32::from(content_h) - pane.h).max(0);
            assert_eq!(solver.calculate_max_scroll(record)[1], max_scroll, "{name}");
            let last_row = solver.node_rect(record.index as usize + 1);
            if max_scroll > 0 {
                assert_eq!(last_row.y + last_row.h, pane.y + pane.h, "{name}");
            }
        }
    }
}

// Catches an element of a list inside a page that misses one of the two offsets, an overlay child of a list that follows its
// scroll, the text of a scroll container that stays where it was, and two `ScrollStates` built apart with other offsets
// that place the solver once.
#[test]
fn a_list_inside_a_page_moves_its_flow_by_both_offsets_and_keeps_its_overlay_in_place() {
    let mut solver = LayoutSolver::new();
    write_nested_list(&mut solver);
    let rest = ScrollStates::default();
    solve_scrolled(&mut solver, &rest, &mut []);
    let list_at_rest = solver.node_rect(2);
    let text = 3;
    let row_at_rest = solver.node_rect(4);
    let overlay = 4 + NESTED_ROWS;
    let overlay_at_rest = solver.node_rect(overlay);
    let read_line_tops = |solver: &LayoutSolver| {
        let mut tops = HashMap::new();
        let metrics = &mut DeterministicFonts::default().metrics;
        solver.for_each_visible_element_line(text, metrics, |_, line| {
            tops.insert(line.byte_offset, line.top_y);
        });
        tops
    };
    let text_at_rest = read_line_tops(&solver);
    let scrolled = (ScrollStates::with_offset(0, VERTICAL, 50).add_offset(SCROLLED_LIST, VERTICAL, 30)).add_offset(
        OTHER_SCROLLED_LIST,
        VERTICAL,
        20,
    );
    solve_scrolled(&mut solver, &scrolled, &mut []);
    assert_eq!(solver.node_rect(2).y, list_at_rest.y - 50);
    assert_eq!(solver.node_rect(4).y, row_at_rest.y - 80);
    assert_eq!(solver.node_rect(overlay).y, overlay_at_rest.y - 50);
    let text_scrolled = read_line_tops(&solver);
    let shared = (text_scrolled.iter())
        .find_map(|(byte, top)| text_at_rest.get(byte).map(|rest| rest - top))
        .unwrap();
    assert_eq!(shared, 100);

    let first = ScrollStates::with_offset(0, VERTICAL, 50);
    solve_scrolled(&mut solver, &first, &mut []);
    assert_eq!(solver.node_rect(4).y, row_at_rest.y - 50);
    let second = ScrollStates::with_offset(0, VERTICAL, 80);
    solve_scrolled(&mut solver, &second, &mut []);
    assert_eq!(solver.node_rect(4).y, row_at_rest.y - 80);
}

// Catches a row that scrolls and centers a child taller than itself above its top, where the scroll can never reach it.
#[test]
fn a_scroll_container_starts_a_child_taller_than_itself_at_its_start() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().col(), |ui| {
        let row = Style::new()
            .row()
            .center_cross()
            .center_main()
            .scroll_y()
            .id(SCROLLED_LIST);
        ui.container(row.w(300).h(100), |ui| {
            ui.element(Style::new().w(500).h(400));
        });
        let column = Style::new().col().center_main().scroll_y().id(OTHER_SCROLLED_LIST);
        ui.container(column.w(300).h(100), |ui| {
            ui.element(Style::new().w(100).h(400));
        });
    });
    solve_scrolled(&mut solver, &ScrollStates::default(), &mut []);
    for [container, child] in [[1, 2], [3, 4]] {
        let [container, child] = [container, child].map(|index| solver.node_rect(index));
        assert_eq!([child.x, child.y], [container.x, container.y]);
    }
}

// Catches scrollbars written at the end of the frame, over an overlay that follows the list, a scrollbar of a list with
// `hide_scrollbar` or with a content that fits, a thumb that no ancestor clips, a border written under the content that
// scrolls, and a border at the close that misses the paint of the hover.
#[test]
fn each_scroll_container_closes_with_its_border_and_its_thumb_right_after_its_subtree() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().col().scroll_y().bg(HOST_ROOT_BG), |ui| {
        let border = Paint::new().border(PAINT_BORDER, 2);
        let list = Style::new()
            .col()
            .scroll_y()
            .id(SCROLLED_LIST)
            .takes_pointer()
            .w(300)
            .h(200);
        ui.container(list.border(LIST_BORDER, 2).hover(border), |ui| {
            for _ in 0..20 {
                ui.element(Style::new().w(300).h(40).bg(PAINT_REST_BG));
            }
        });
        ui.element(Style::new().overlay().w(10).h(10).bg(PAINT_ACTIVE_BG));
        let hidden = Style::new().col().scroll_y().hide_scrollbar().id(OTHER_SCROLLED_LIST);
        ui.container(hidden.w(300).h(100), |ui| {
            for _ in 0..20 {
                ui.element(Style::new().w(300).h(40).bg(PAINT_HOVER_BG));
            }
        });
        let short = Style::new().col().scroll_y().id(THIRD_SCROLLED_LIST);
        ui.container(short.w(300).h(100), |ui| {
            ui.element(Style::new().w(300).h(40).bg(PAINT_HOVER_BG));
        });
        ui.element(Style::new().w(10).h(3000));
    });
    let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
    let scrolls = scroll_root(&solver, 150);
    let list = |solver: &LayoutSolver| solver.node_rect(1);
    let viewport = ClipRect::from_viewport(0, 0, 800, 600);
    let fonts = &mut DeterministicFonts::default();
    solver.solve(viewport, &scrolls, -1, -1, 0, None, None, fonts, &mut prims);
    let rect = list(&solver);
    assert!(rect.y < 0 && rect.y + rect.h > 0);
    let solved = solver.solve(
        viewport,
        &scrolls,
        20,
        rect.y + rect.h - 5,
        0,
        None,
        None,
        fonts,
        &mut prims,
    );
    let prims = &prims[..solved.emitted_primitives];
    let is_thumb = |primitive: &GpuPrimitive| {
        primitive.kind_and_offset >> 24 == PRIM_KIND_BOX
            && [THUMB_REST_FILL, THUMB_HOT_FILL].contains(&primitive.bg_color)
    };
    let thumbs: Vec<usize> = (0..prims.len()).filter(|&at| is_thumb(&prims[at])).collect();
    assert_eq!(
        thumbs.len(),
        2,
        "the list and the root, the hidden and the short bar left out"
    );
    let last_row = (prims.iter())
        .rposition(|primitive| primitive.bg_color == PAINT_REST_BG)
        .unwrap();
    let overlay = (prims.iter())
        .position(|primitive| primitive.bg_color == PAINT_ACTIVE_BG)
        .unwrap();
    let border = (prims.iter())
        .position(|primitive| primitive.bg_color == 0 && primitive.border_color != 0)
        .unwrap();
    assert!(last_row < border && border < thumbs[0] && thumbs[0] < overlay);
    assert_eq!(prims[border].border_color, PAINT_BORDER);
    assert_eq!(thumbs[1], prims.len() - 1);
    let list_thumb = prims[thumbs[0]];
    let clip_min_y = (list_thumb.clip_min_xy >> 16) as i32;
    assert!(list_thumb.pos[1] < 0.0 && clip_min_y >= 0);
}

// Catches a thumb placed inside the border a hover paints, which leaves the band that takes the presses and jumps each time
// the hover comes or goes.
#[test]
fn the_thumb_of_a_list_keeps_its_band_while_a_hover_thickens_the_border() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().col(), |ui| {
        let list = Style::new()
            .col()
            .scroll_y()
            .id(SCROLLED_LIST)
            .takes_pointer()
            .w(300)
            .h(200);
        let thick = Paint::new().border(PAINT_BORDER, 4);
        ui.container(list.border(LIST_BORDER, 1).hover(thick), |ui| {
            for _ in 0..20 {
                ui.element(Style::new().w(300).h(40).bg(PAINT_REST_BG));
            }
        });
    });
    let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
    let viewport = ClipRect::from_viewport(0, 0, 800, 600);
    let fonts = &mut DeterministicFonts::default();
    let scrolls = ScrollStates::default();
    let mut solve = |[mx, my]: [i32; 2]| {
        let solved = solver.solve(viewport, &scrolls, mx, my, 0, None, None, fonts, &mut prims);
        let prims = &prims[..solved.emitted_primitives];
        let thumb = (prims.iter())
            .find(|primitive| primitive.bg_color == THUMB_REST_FILL)
            .unwrap();
        let is_thick = (prims.iter()).any(|primitive| primitive.border_color == PAINT_BORDER);
        ([thumb.pos, thumb.size], is_thick)
    };
    let (at_rest, rest_is_thick) = solve(NO_POINTER);
    let (hovered, hover_is_thick) = solve([150, 100]);
    assert_eq!([rest_is_thick, hover_is_thick], [false, true]);
    assert_eq!(hovered, at_rest);
    let band = solver.calculate_scroll_band(1, VERTICAL, DEFAULT_SCALE_PERMILLE);
    let [[x, y], [w, h]] = at_rest;
    assert!(x >= band.min_x as f32 && x + w <= band.max_x as f32);
    assert!(y >= band.min_y as f32 && y + h <= band.max_y as f32);
}

// Catches lists that scroll on y and wraps that scroll on x nested in depth with huge content and scrolled to their ends,
// whose starts sum past `i32::MIN` with no floor and overflow the box of a shadow.
#[test]
fn five_nested_containers_of_huge_content_scrolled_to_their_ends_on_each_axis_solve() {
    let ids = [
        SCROLLED_LIST,
        OTHER_SCROLLED_LIST,
        THIRD_SCROLLED_LIST,
        FOURTH_SCROLLED_LIST,
        FIFTH_SCROLLED_LIST,
    ];
    fn write_level(ui: &mut Ui<&mut LayoutSolver>, ids: &[u64], axis: usize) {
        let Some((&id, inner)) = ids.split_first() else {
            return;
        };
        let [container, content, cell] = if axis == HORIZONTAL {
            [
                Style::new().row().wrap().scroll_x(),
                Style::new().row(),
                Style::new().w(u16::MAX).h(10),
            ]
        } else {
            [
                Style::new().col().scroll_y().w(100),
                Style::new().col().w(100),
                Style::new().w(10).h(u16::MAX),
            ]
        };
        ui.container(container.id(id).h(100), |ui| {
            write_level(ui, inner, axis);
            ui.container(content.shadow(4).bg(PAINT_REST_BG), |ui| {
                for _ in 0..8193 {
                    ui.element(cell);
                }
            });
        });
    }
    for axis in [HORIZONTAL, VERTICAL] {
        let name = ["x", "y"][axis];
        let mut solver = LayoutSolver::new();
        let mut ui = solver.begin_host_frame(0);
        ui.container(Style::new().col(), |ui| write_level(ui, &ids, axis));
        let mut scrolls = ScrollStates::default();
        for id in ids {
            scrolls = scrolls.add_offset(id, axis, i32::MAX);
        }
        let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
        let solved = solve_scrolled(&mut solver, &scrolls, &mut prims);
        assert!(solved.emitted_primitives > 0, "{name}");
        let records = solver.scroll_containers();
        assert!(records.iter().all(|record| record.offset[axis] > MAX_PX / 2), "{name}");
    }
}

// Catches a frame whose child comes after the subtree of its parent closed, which a stack of open containers that trusts the
// tree order would read past its end, and a paint order of a frame with a sticky element that drops such a child.
#[test]
fn a_child_after_the_subtree_of_its_scroll_container_closed_paints() {
    let element = |parent_index: u32, layout_flags: u32, id: u64, height: u16| UiElement {
        id,
        parent_index,
        layout_flags,
        width: 100,
        height,
        bg_color: HOST_ROOT_BG,
        ..UiElement::default()
    };
    let elements = [
        element(u32::MAX, CONTAINER_COL | LAYOUT_SCROLL_Y, 0, 0),
        element(0, CONTAINER_COL | LAYOUT_SCROLL_Y, SCROLLED_LIST, 50),
        element(1, 0, 0, 40),
        element(0, 0, 0, 10),
        element(1, 0, 0, 20),
        element(0, PLACEMENT_STICKY_Y << PLACEMENT_SHIFT, 0, 10),
    ];
    for count in [5, 6] {
        let mut solver = LayoutSolver::new();
        TestArena::new().capture(&mut solver, &elements[..count], 0).unwrap();
        let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
        let solved = solve_scrolled(&mut solver, &ScrollStates::default(), &mut prims);
        let late_child = solver.node_rect(4);
        assert!(late_child.y < solver.node_rect(1).y + 50);
        let prims = &prims[..solved.emitted_primitives];
        find_box(prims, late_child);
        assert_eq!(collect_boxes(prims).len(), count + 1);
    }
}

// Catches a watched list that reports the content and the scroll of the root or misses its content or its scroll on x, and a
// watched element inside a scrolled list of a scrolled page that misses one of the scrolls.
#[test]
fn a_watched_list_reports_its_content_and_scroll_and_an_element_in_it_follows_both_scrolls() {
    let mut arena = TestArena::new();
    let mut solver = LayoutSolver::new();
    let list_flags = LAYOUT_SCROLL_X | LAYOUT_SCROLL_Y;
    let mut elements = build_list_frame(20, true, LAYOUT_SCROLL_Y, list_flags);
    elements[2].layout_flags |= WATCH_SCROLL << WATCH_SHIFT;
    elements[3 + 10] = UiElement {
        id: ROW,
        layout_flags: WATCH_SIZE_AND_VISIBILITY << WATCH_SHIFT,
        ..elements[3 + 10]
    };
    arena.capture(&mut solver, &elements, 0).unwrap();
    let scrolls = (ScrollStates::with_offset(0, VERTICAL, 50))
        .add_offset(SCROLLED_LIST, VERTICAL, 30)
        .add_offset(SCROLLED_LIST, HORIZONTAL, 25);
    solve_scrolled(&mut solver, &scrolls, &mut []);
    let mut entries = Vec::new();
    solver.build_watch_entries(&[], &mut entries);
    let list = entries.iter().find(|entry| entry.id == SCROLLED_LIST).unwrap();
    assert_eq!(
        [list.content_width, list.width, list.content_height, list.height],
        [900, 600, 800, 300]
    );
    assert_eq!([list.scroll_x, list.scroll_y], [25, 30]);
    let row = entries.iter().find(|entry| entry.id == ROW).unwrap();
    assert_eq!([row.x, row.y], [-25, 100 - 50 + 10 * 40 - 30]);
}

// Catches the sentence each refusal of a scroll, of a picture and of a record of a picture prints, and a valid frame whose
// records leave the check of the ids out of the order of the elements.
#[test]
fn each_refusal_prints_its_sentence_and_a_valid_frame_keeps_its_scroll_records_in_order() {
    let scroll = |index, reason| LayoutError::InvalidScroll { index, reason };
    let input_flags = CONTAINER_COL | TEXT_INPUT_LEAF | LAYOUT_SCROLL_Y;
    let sentences = [
        (scroll(1, IdRefusal::Zero), "element 1 scrolls with the id 0"),
        (scroll(1, IdRefusal::Disabled), "element 1 scrolls with DISABLED_ID"),
        (
            scroll(2, IdRefusal::Repeated),
            "element 2 scrolls with the id of another scroll container",
        ),
        (
            LayoutError::UnsupportedLayoutFlags {
                index: 1,
                flags: input_flags,
            },
            "element 1 has the layout flags 0x01000040, with a value this Host does not lay out",
        ),
        (
            LayoutError::InvalidPixels {
                index: 0,
                src_w: 0,
                src_h: 2,
                offset: 0x1000,
                len: 32,
            },
            "the 0 by 2 pixels of element 0, 32 bytes at 0x00001000, have a side of 0, are of another length or lie outside the readable memory of the guest",
        ),
        (
            LayoutError::EncodedImageOutOfBounds {
                index: 3,
                offset: 0x2000,
                len: 900,
            },
            "the 900 bytes of the encoded picture of element 3 at 0x00002000 lie outside the readable memory of the guest",
        ),
        (
            LayoutError::EncodedImageOverflow,
            "the encoded pictures of the frame pass the limit of 16777216 bytes",
        ),
        (
            LayoutError::LinkSliceOutOfBounds {
                index: 4,
                offset: 0x3000,
                len: 7,
            },
            "the 7 bytes of the link target of element 4 at 0x00003000 lie outside the readable memory of the guest",
        ),
        (
            LayoutError::AltSliceOutOfBounds {
                index: 5,
                offset: 0x4000,
                len: 9,
            },
            "the 9 bytes of the alt text of element 5 at 0x00004000 lie outside the readable memory of the guest",
        ),
        (
            LayoutError::InvalidAltUtf8 { index: 5 },
            "the alt text of element 5 is not valid UTF-8",
        ),
    ];
    for (error, sentence) in sentences {
        assert_eq!(error.to_string(), sentence);
    }
    let mut arena = TestArena::new();
    let mut solver = LayoutSolver::new();
    let root = UiElement {
        parent_index: u32::MAX,
        layout_flags: CONTAINER_COL | LAYOUT_SCROLL_Y,
        ..UiElement::default()
    };
    let list = |id: u64| UiElement {
        id,
        parent_index: 0,
        layout_flags: CONTAINER_COL | LAYOUT_SCROLL_Y,
        ..UiElement::default()
    };
    let passed = [root, list(3), list(2), list(1)];
    assert_eq!(arena.capture(&mut solver, &passed, 0), Ok(()));
    let records = solver.scroll_containers().iter();
    let order: Vec<[u64; 2]> = records.map(|record| [record.index.into(), record.id]).collect();
    assert_eq!(order, [[0, 0], [1, 3], [2, 2], [3, 1]]);
}

// Catches a page of the Host whose scroll containers share an id or have none, which no Pass 0 checks there.
#[test]
fn every_page_of_the_host_passes_the_check_of_the_scroll_ids() {
    let mut solver = LayoutSolver::new();
    let settings = SettingsState::default();
    for page in [
        HostPage::Home,
        HostPage::Licenses,
        HostPage::Settings,
        HostPage::Shortcuts,
        HostPage::Updates,
    ] {
        let mut ui = solver.begin_host_frame(0);
        page.build(&mut ui, &settings);
        assert!(solver.find_root_scroll().is_some());
        assert_eq!(solver.frame.validate_scroll_ids(), Ok(()));
    }
    let mut ui = solver.begin_host_frame(0);
    build_status_page(&mut ui, "nak://example.org/page", "Loading");
    assert_eq!(solver.frame.validate_scroll_ids(), Ok(()));
}

// Catches the content of a container that scrolls on x taken from its box or from the preferred widths of Pass 1, a row
// whose last cell ends short of or past the inner right edge at the end of the scroll, a text that scrolls on x and leaves
// the width of its text out, a container that scrolls on both axes with one range missing, and a row or a column that
// centers a child wider than itself left of its start.
#[test]
fn a_container_that_scrolls_on_x_measures_its_content_from_the_final_widths() {
    let mut solver = LayoutSolver::new();
    let line = "x".repeat(80);
    let ids = [
        SCROLLED_LIST,
        OTHER_SCROLLED_LIST,
        THIRD_SCROLLED_LIST,
        FOURTH_SCROLLED_LIST,
    ];
    capture_host_frame(&mut solver, |ui| {
        ui.container(Style::new().col(), |ui| {
            let row = Style::new().row().scroll_x().id(ids[0]).w(300).h(60);
            ui.container(row.pad(10).gap(10), |ui| {
                for _ in 0..5 {
                    ui.element(Style::new().w(100).h(40));
                }
            });
            let text = Style::new().w(300).scroll_x().id(ids[1]).pad(8).font_size(16);
            ui.text(text.text_color(HOST_TEXT_COLOR), &line);
            let both = Style::new().col().scroll_x().scroll_y().id(ids[2]).w(300).h(200);
            ui.container(both, |ui| {
                for _ in 0..20 {
                    ui.element(Style::new().w(600).h(40));
                }
            });
            let track = CQ_TRACK.w(200).scroll_x().id(ids[3]).pad(5);
            ui.container(track, |ui| {
                ui.element(Style::new().h(10).cq_w(60, 400));
            });
            let centered = Style::new().row().center_main().scroll_x().id(FIFTH_SCROLLED_LIST);
            ui.container(centered.w(300).h(60), |ui| {
                ui.element(Style::new().w(500).h(40));
            });
            let column = Style::new().col().center_cross().scroll_x().id(SIXTH_SCROLLED_LIST);
            ui.container(column.w(300).h(60), |ui| {
                ui.element(Style::new().w(500).h(40));
            });
        });
    });
    let mut scrolls = ScrollStates::default();
    for id in ids {
        scrolls = scrolls.add_offset(id, HORIZONTAL, i32::MAX);
    }
    solve_scrolled(&mut solver, &scrolls, &mut []);
    struct SolvedScroll {
        record: ScrollContainer,
        rect: NodeRect,
    }
    let records = solver.scroll_containers().to_vec();
    let read = |at: usize| SolvedScroll {
        record: records[at],
        rect: solver.node_rect(records[at].index as usize),
    };

    let row = read(0);
    assert_eq!(row.record.content[0], 5 * 100 + 4 * 10 + 2 * 10);
    assert_eq!(row.record.offset[0], row.record.content[0] - 300);
    let last_cell = solver.node_rect(row.record.index as usize + 5);
    assert_eq!(last_cell.x + last_cell.w, row.rect.x + row.rect.w - 10);

    let text = read(1);
    let text_w = measure_text_width(&mut DeterministicFonts::default().metrics, &line, 16);
    assert_eq!(text.record.content[0], text_w + 2 * 8);

    let both = read(2);
    assert_eq!(both.record.content, [600, 800]);
    assert_eq!(solver.calculate_max_scroll(&both.record), [300, 600]);
    assert_eq!(both.rect.w, 300);

    let track = read(3);
    let child_w = solver.node_rect(track.record.index as usize + 1).w;
    assert!(
        child_w > track.rect.w - 10 && child_w < 400,
        "the child follows the track"
    );
    assert_eq!(track.record.content[0], child_w + 2 * 5);

    for at in [4, 5] {
        let centered = read(at);
        let child = solver.node_rect(centered.record.index as usize + 1);
        assert_eq!(child.x, centered.rect.x);
    }
}

// Catches a scroll container around an `expand_h` pane that the pass of `expand_h` cut to the `max_h` of the container while
// the container kept the content of Pass 3, so it drew a second bar and scrolled into empty space, around a pane under a
// header in a column, around a pane in a row and around two nested panes.
#[test]
fn a_container_around_a_pane_cut_to_its_max_h_takes_the_cut_pane_as_its_content() {
    #[rustfmt::skip]
    struct Case {
        name        : &'static str,
        outer       : Style,
        max_h       : u16,
        header_h    : u16,
        is_nested   : bool,
        max_scrolls : &'static [i32],
        heights     : &'static [i32],
    }
    let cases = [
        Case {
            name: "a column with a header",
            outer: Style::new().col(),
            max_h: 400,
            header_h: 30,
            is_nested: false,
            max_scrolls: &[0, 630],
            heights: &[400, 370],
        },
        Case {
            name: "a row",
            outer: Style::new().row(),
            max_h: 300,
            header_h: 0,
            is_nested: false,
            max_scrolls: &[0, 700],
            heights: &[300, 300],
        },
        Case {
            name: "two nested panes",
            outer: Style::new().col(),
            max_h: 300,
            header_h: 0,
            is_nested: true,
            max_scrolls: &[0, 0, 700],
            heights: &[300, 300, 300],
        },
    ];
    let pane = Style::new().col().expand_h().scroll_y().w(300);
    for case in cases {
        let mut solver = LayoutSolver::new();
        let mut ui = solver.begin_host_frame(0);
        ui.container(Style::new().col(), |ui| {
            let outer = case.outer.scroll_y().id(SCROLLED_LIST).w(300);
            ui.container(outer.max_h(case.max_h), |ui| {
                if case.header_h > 0 {
                    ui.element(Style::new().w(300).h(case.header_h));
                }
                ui.container(pane.id(OTHER_SCROLLED_LIST), |ui| {
                    if case.is_nested {
                        ui.container(pane.id(THIRD_SCROLLED_LIST), |ui| {
                            ui.element(Style::new().w(100).h(1000));
                        });
                    } else {
                        ui.element(Style::new().w(100).h(1000));
                    }
                });
            });
        });
        solve_scrolled(&mut solver, &ScrollStates::default(), &mut []);
        let records = solver.scroll_containers().to_vec();
        let max_scrolls: Vec<i32> = (records.iter())
            .map(|record| solver.calculate_max_scroll(record)[1])
            .collect();
        assert_eq!(max_scrolls, case.max_scrolls, "{}", case.name);
        let heights: Vec<i32> = (records.iter())
            .map(|record| solver.node_rect(record.index as usize).h)
            .collect();
        assert_eq!(heights, case.heights, "{}", case.name);
    }
}

// Catches a root with only `scroll_x` that scrolls on y, draws a vertical thumb, or gives its content of Pass 3 as its
// height in its content and in its `WATCH` entry.
#[test]
fn a_root_that_scrolls_only_on_x_has_its_box_as_its_vertical_content() {
    let mut arena = TestArena::new();
    let mut solver = LayoutSolver::new();
    let root = UiElement {
        id: ROW,
        parent_index: u32::MAX,
        layout_flags: CONTAINER_COL | LAYOUT_SCROLL_X | WATCH_SCROLL << WATCH_SHIFT,
        ..UiElement::default()
    };
    let child = UiElement {
        parent_index: 0,
        width: 1200,
        height: 3000,
        bg_color: PAINT_REST_BG,
        ..UiElement::default()
    };
    arena.capture(&mut solver, &[root, child], 0).unwrap();
    let scrolls = ScrollStates::with_offset(ROW, VERTICAL, 400).add_offset(ROW, HORIZONTAL, 100);
    let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
    let solved = solve_scrolled(&mut solver, &scrolls, &mut prims);
    let root = solver.find_root_scroll().unwrap();
    let rect = solver.node_rect(0);
    assert_eq!(rect.h, 600);
    assert_eq!(solver.calculate_max_scroll(&root), [400, 0]);
    assert_eq!(root.offset, [100, 0]);
    assert_eq!(solver.calculate_root_content_h(), 600);
    let thumbs = collect_thumbs(&prims[..solved.emitted_primitives], rect);
    assert_eq!(thumbs.len(), 1);
    assert!(thumbs[0].size[0] > thumbs[0].size[1], "the thumb lies along x");
    let mut entries = Vec::new();
    solver.build_watch_entries(&[], &mut entries);
    let entry = entries[0];
    assert_eq!([entry.content_width, entry.content_height], [1200, entry.height]);
    assert_eq!([entry.scroll_x, entry.scroll_y], [100, 0]);
}

// Catches a container that scrolls on x and shrinks no further than its content in a row that does not fit, its width in
// pixels given up there, which shrinks the column around it, and the minimum width a progress of a track writes for it.
#[test]
fn a_container_that_scrolls_on_x_shrinks_to_its_min_w_in_a_row_that_does_not_fit() {
    let mut solver = LayoutSolver::new();
    let wide = |ui: &mut Ui<&mut LayoutSolver>| {
        ui.element(Style::new().w(400).h(40));
    };
    capture_host_frame(&mut solver, |ui| {
        ui.container(Style::new().col(), |ui| {
            ui.container(Style::new().row().w(300), |ui| {
                ui.element(Style::new().w(200).h(40));
                ui.container(Style::new().col().scroll_x().id(SCROLLED_LIST), wide);
            });
            ui.container(Style::new().row().w(300), |ui| {
                ui.element(Style::new().w(200).h(40));
                ui.container(Style::new().col(), |ui| {
                    let fixed = Style::new().col().expand_w().w(300).scroll_x();
                    ui.container(fixed.id(OTHER_SCROLLED_LIST), wide);
                });
            });
            ui.container(CQ_TRACK.w(300), |ui| {
                ui.container(Style::new().row().w(300), |ui| {
                    ui.element(Style::new().w(200).h(40));
                    let fluid = Style::new().col().scroll_x().cq_pad(2, 10);
                    ui.container(fluid.id(THIRD_SCROLLED_LIST), wide);
                });
            });
        });
    });
    solve_scrolled(&mut solver, &ScrollStates::default(), &mut []);
    let records = solver.scroll_containers().to_vec();
    let widths: Vec<i32> = (records.iter())
        .map(|record| solver.node_rect(record.index as usize).w)
        .collect();
    assert_eq!(widths, [100, 300, 100]);
    let column = solver.node_rect(records[1].index as usize - 1);
    assert_eq!(column.w, 300);
    assert!(solver.calculate_max_scroll(&records[0])[0] > 0);
    assert!(solver.calculate_max_scroll(&records[2])[0] > 0);
}

// Catches a wrap that scrolls on x with lines that stay at the start of its box, so its content past the inner width never
// comes into sight.
#[test]
fn every_line_of_a_wrap_that_scrolls_on_x_moves_by_its_offset() {
    let mut solver = LayoutSolver::new();
    let widths = [100, 600, 100, 100];
    let write = |solver: &mut LayoutSolver| {
        let mut ui = solver.begin_host_frame(0);
        ui.container(Style::new().col(), |ui| {
            let wrap = Style::new().row().wrap().gap(10).scroll_x().id(SCROLLED_LIST);
            ui.container(wrap.w(300).pad(10), |ui| {
                for w in widths {
                    ui.element(Style::new().w(w).h(20));
                }
            });
        });
    };
    write(&mut solver);
    solve_scrolled(&mut solver, &ScrollStates::default(), &mut []);
    let at_rest: Vec<i32> = (2..6).map(|index| solver.node_rect(index).x).collect();
    assert_eq!(solver.scroll_containers()[0].content[0], 600 + 2 * 10);
    let scrolls = ScrollStates::with_offset(SCROLLED_LIST, HORIZONTAL, 70);
    solve_scrolled(&mut solver, &scrolls, &mut []);
    let scrolled: Vec<i32> = (2..6).map(|index| solver.node_rect(index).x).collect();
    let moved: Vec<i32> = at_rest.iter().zip(&scrolled).map(|(rest, now)| rest - now).collect();
    assert_eq!(moved, [70; 4]);
}

// Catches a horizontal thumb outside its band at the bottom inside the border, two bars that overlap in the corner, a corner
// taken from the thumbs drawn, which leaves it to the bar on x of a box too short for a vertical thumb, and a hidden bar on
// either axis that draws.
#[test]
fn the_bar_on_x_lies_at_the_bottom_and_two_bars_leave_the_corner_to_the_page() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    let rows = |count: usize| {
        move |ui: &mut Ui<&mut LayoutSolver>| {
            for _ in 0..count {
                ui.element(Style::new().w(600).h(40).bg(PAINT_REST_BG));
            }
        }
    };
    ui.container(Style::new().col(), |ui| {
        let sideways = Style::new().col().scroll_x().id(SCROLLED_LIST).w(300).h(100);
        ui.container(sideways.border(LIST_BORDER, 2), rows(1));
        let both = Style::new().col().scroll_x().scroll_y().id(OTHER_SCROLLED_LIST);
        ui.container(both.w(300).h(200), rows(20));
        let short = Style::new().col().scroll_x().scroll_y().id(THIRD_SCROLLED_LIST);
        ui.container(short.w(300).h(40), rows(3));
        let hidden = (Style::new().col().scroll_x().scroll_y().hide_scrollbar()).id(FOURTH_SCROLLED_LIST);
        ui.container(hidden.w(300).h(200), rows(20));
    });
    let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
    let solved = solve_scrolled(&mut solver, &ScrollStates::default(), &mut prims);
    let prims = &prims[..solved.emitted_primitives];
    let band_px = i32::from(SCROLLBAR_BAND_PX);
    let band = |index: usize, axis: usize| solver.calculate_scroll_band(index, axis, DEFAULT_SCALE_PERMILLE);
    let records = solver.scroll_containers().to_vec();
    let [sideways, both, short, hidden] = [0, 1, 2, 3].map(|at| records[at].index as usize);

    let rect = solver.node_rect(sideways);
    assert_eq!(
        band(sideways, HORIZONTAL),
        ClipRect::from_viewport(rect.x + 2, rect.y + rect.h - 2 - band_px, rect.w - 4, band_px)
    );
    let thumbs = collect_thumbs(prims, rect);
    assert_eq!(thumbs.len(), 1);
    let [[x, y], [w, h]] = [thumbs[0].pos, thumbs[0].size];
    let bottom = band(sideways, HORIZONTAL);
    assert!(x >= bottom.min_x as f32 && x + w <= bottom.max_x as f32);
    assert!(y >= bottom.min_y as f32 && y + h <= bottom.max_y as f32);

    let rect = solver.node_rect(both);
    assert_eq!(band(both, VERTICAL).max_y, rect.y + rect.h - band_px);
    assert_eq!(band(both, HORIZONTAL).max_x, rect.x + rect.w - band_px);
    assert_eq!(collect_thumbs(prims, rect).len(), 2);

    let rect = solver.node_rect(short);
    assert_eq!(band(short, HORIZONTAL).max_x, rect.x + rect.w - band_px);
    let thumbs = collect_thumbs(prims, rect);
    assert_eq!(thumbs.len(), 1, "the vertical track has no room for a thumb");
    assert!(thumbs[0].size[0] > thumbs[0].size[1]);

    assert!(collect_thumbs(prims, solver.node_rect(hidden)).is_empty());
}

// Catches a fit row of a column that scrolls on x cut at the inner width, so its cells past the box never come into sight,
// the same row with bounds cut there too, a wrapping paragraph, a block that scrolls on x or an `expand_w` row that keep
// their content width past the box, a row that scrolls on x and shrinks a fixed card, a carousel inside a fit row of a page
// that scrolls on x that leaves its cards to the page, and an `expand_w` row of a wrap that scrolls on x cut at the inner
// width of the wrap.
#[test]
fn the_children_of_a_container_that_scrolls_on_x_take_the_widths_a_browser_gives() {
    let mut solver = LayoutSolver::new();
    let long_text = "word ".repeat(200);
    let cards = |ui: &mut Ui<&mut LayoutSolver>, count: usize| {
        for _ in 0..count {
            ui.element(Style::new().w(300).h(40));
        }
    };
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().col(), |ui| {
        let table = Style::new().col().scroll_x().id(SCROLLED_LIST).pad(10);
        ui.container(table, |ui| {
            ui.container(Style::new().row(), |ui| {
                for _ in 0..6 {
                    ui.element(Style::new().w(200).h(30));
                }
            });
            let paragraph = Style::new().wrap().font_size(16).text_color(HOST_TEXT_COLOR);
            ui.text(paragraph, &long_text);
            let block = Style::new().col().scroll_x().id(OTHER_SCROLLED_LIST);
            ui.container(block, |ui| {
                ui.element(Style::new().w(1500).h(30));
            });
            ui.container(Style::new().row().expand_w(), |ui| {
                ui.element(Style::new().w(1200).h(30));
            });
            ui.container(Style::new().row().max_w(5000), |ui| {
                for _ in 0..6 {
                    ui.element(Style::new().w(200).h(30));
                }
            });
        });
        let strip = Style::new().row().scroll_x().id(THIRD_SCROLLED_LIST).w(500);
        ui.container(strip, |ui| {
            cards(ui, 2);
            for _ in 0..2 {
                ui.text(Style::new().wrap().font_size(16), &long_text);
            }
        });
        let page = Style::new().col().scroll_x().id(FOURTH_SCROLLED_LIST).w(600);
        ui.container(page, |ui| {
            ui.container(Style::new().row(), |ui| {
                let carousel = Style::new().row().expand_w().scroll_x();
                ui.container(carousel.id(FIFTH_SCROLLED_LIST), |ui| cards(ui, 5));
            });
        });
        let wrap = Style::new().row().wrap().scroll_x().id(SIXTH_SCROLLED_LIST);
        ui.container(wrap.w(500), |ui| {
            ui.container(Style::new().row().expand_w(), |ui| cards(ui, 3));
            ui.element(Style::new().expand_w().h(30));
        });
    });
    let scrolls = ScrollStates::with_offset(SCROLLED_LIST, HORIZONTAL, i32::MAX);
    solve_scrolled(&mut solver, &scrolls, &mut []);
    let records = solver.scroll_containers().to_vec();
    let rect = |index: usize| solver.node_rect(index);
    let [table, block, strip, page, carousel, wrap] = [0, 1, 2, 3, 4, 5].map(|at| records[at]);
    let table_rect = rect(table.index as usize);
    let inner_w = table_rect.w - 20;
    let row = table.index as usize + 1;
    assert_eq!(rect(row).w, 1200);
    assert_eq!(table.content[0], 1200 + 20);
    let last_cell = rect(row + 6);
    assert_eq!(last_cell.x + last_cell.w, table_rect.x + table_rect.w - 10);
    let paragraph = row + 7;
    assert_eq!(rect(paragraph).w, inner_w);
    assert_eq!(rect(block.index as usize).w, inner_w);
    assert_eq!(solver.calculate_max_scroll(&block)[0], 1500 - inner_w);
    assert_eq!(rect(block.index as usize + 2).w, inner_w);
    assert_eq!(rect(block.index as usize + 4).w, 1200);

    let strip_index = strip.index as usize;
    let widths = [1, 2, 3, 4].map(|at| rect(strip_index + at).w);
    assert_eq!(widths, [300, 300, 0, 0]);
    assert_eq!(solver.calculate_max_scroll(&strip)[0], 2 * 300 - 500);

    assert_eq!(solver.calculate_max_scroll(&page)[0], 0);
    assert_eq!(rect(carousel.index as usize).w, 600);
    assert_eq!(solver.calculate_max_scroll(&carousel)[0], 5 * 300 - 600);

    assert_eq!(rect(wrap.index as usize + 1).w, 3 * 300);
    assert_eq!(solver.calculate_max_scroll(&wrap)[0], 3 * 300 - 500);
}

// Catches a sticky header that leaves the scrollport, one that ignores its inset or stays out of the end of its section, a
// header that is a child of the list and lets go before the end of the content, a child of a header that stays where the
// flow put the header, and a zoom that scales the inset apart from the boxes.
#[test]
fn section_headers_hold_below_the_bar_of_a_list_and_give_way_to_the_end_of_their_section() {
    for scale_permille in [DEFAULT_SCALE_PERMILLE, 1500] {
        let mut solver = LayoutSolver::new();
        capture_host_frame(&mut solver, write_sectioned_list);
        solver.set_scale(scale_permille);
        let px = |logical: i32| logical * i32::from(scale_permille) / 1000;
        let mut solve_at_scroll = |scroll: i32| {
            let scrolls = ScrollStates::with_offset(STICKY_LIST, VERTICAL, px(scroll));
            solve_scrolled(&mut solver, &scrolls, &mut []);
            let ids = [
                TOP_BAR,
                item_id(SECTION_HEADER_ID_NAME, 0),
                HEADER_MARK,
                item_id(SECTION_HEADER_ID_NAME, 1),
            ];
            ids.map(|id| solver.node_rect(find_element(&solver, id)).y)
        };
        assert_eq!(solve_at_scroll(0), [0, 20, 20, 250].map(px));
        assert_eq!(solve_at_scroll(100), [0, 20, 20, 150].map(px));
        assert_eq!(solve_at_scroll(250), [0, -30, -30, 20].map(px));
        assert_eq!(solve_at_scroll(410), [0, -190, -190, 20].map(px));
    }
}

// Catches a bottom sticky that ignores its inset or its edge, an inset in thousandths taken of the inner box of the parent
// where the scrollport sets it, a child of a list held inside the box of the list where its whole content holds it, and the
// formula that cuts at the end of the parent last, which moves a box that overflows its parent off its place in the flow. It
// also catches a port that starts inside the border of its list, which the flow children never do, and the end of a list
// taken at its content where the content is shorter than its box, which holds a header above its inset.
#[test]
fn a_sticky_keeps_its_inset_inside_the_content_of_its_parent_and_moves_only_toward_its_edge() {
    let mut solver = LayoutSolver::new();
    {
        let mut ui = solver.begin_host_frame(0);
        let list = |id: u64| Style::new().col().w(200).h(300).scroll_y().id(id);
        let row = Style::new().w(200).h(40);
        ui.container(Style::new().row(), |ui| {
            ui.container(list(FOOTED_LIST), |ui| {
                for _ in 0..10 {
                    ui.element(row);
                }
                let footer = Style::new().w(200).h(30).sticky_y().anchor_bottom();
                ui.element(footer.offset(0, 10).id(FOOTER));
            });
            ui.container(list(LOW_HEADER_LIST).border(LIST_BORDER, 5), |ui| {
                let header = Style::new().w(200).h(40).sticky_y();
                ui.element(header.offset_permille(0, 900).id(LOW_HEADER));
                for _ in 0..10 {
                    ui.element(row);
                }
            });
            ui.container(list(SHORT_SECTION_LIST), |ui| {
                ui.container(Style::new().col().w(200).h(50), |ui| {
                    ui.element(row);
                    ui.element(Style::new().w(200).h(30).sticky_y().id(LATE_HEADER));
                });
                for _ in 0..10 {
                    ui.element(row);
                }
            });
            ui.container(list(SHORT_CONTENT_LIST), |ui| {
                let header = Style::new().w(200).h(40).sticky_y().offset(0, 100);
                ui.element(header.id(DEEP_INSET_HEADER));
                ui.element(Style::new().w(200).h(20));
            });
        });
    }
    let mut solve_at_scroll = |scroll: i32| {
        let scrolls = ScrollStates::with_offset(FOOTED_LIST, VERTICAL, scroll)
            .add_offset(LOW_HEADER_LIST, VERTICAL, scroll)
            .add_offset(SHORT_SECTION_LIST, VERTICAL, scroll);
        solve_scrolled(&mut solver, &scrolls, &mut []);
        [FOOTER, LOW_HEADER, LATE_HEADER, DEEP_INSET_HEADER].map(|id| solver.node_rect(find_element(&solver, id)).y)
    };
    let low_header_y = 300 * 900 / 1000;
    assert_eq!(solve_at_scroll(0), [300 - 10 - 30, low_header_y, 40, 100]);
    assert_eq!(solve_at_scroll(100), [300 - 10 - 30, low_header_y, -60, 100]);
}

// Catches a sticky port that takes in the padding of its scroll container, which holds a header and a footer over the
// padding and lets the focus land under them.
#[test]
fn the_padding_of_a_scroll_container_keeps_its_sticky_children_and_the_focus_off_its_edges() {
    let mut solver = LayoutSolver::new();
    {
        let mut ui = solver.begin_host_frame(0);
        ui.container(Style::new().col(), |ui| {
            let list = Style::new().col().w(200).h(300).pad(20).scroll_y();
            ui.container(list.id(PADDED_LIST), |ui| {
                ui.element(Style::new().w(160).h(30).sticky_y().id(PADDED_HEAD));
                for line in 0..10 {
                    let row = Style::new().w(160).h(40);
                    ui.element(row.id(item_id(PADDED_ROW_ID_NAME, line)));
                }
                let footer = Style::new().w(160).h(30).sticky_y().anchor_bottom();
                ui.element(footer.id(PADDED_FOOT));
            });
        });
    }
    let scrolls = ScrollStates::with_offset(PADDED_LIST, VERTICAL, 100);
    solve_scrolled(&mut solver, &scrolls, &mut []);
    let y = |id: u64| solver.node_rect(find_element(&solver, id)).y;
    assert_eq!([y(PADDED_HEAD), y(PADDED_FOOT)], [20, 300 - 20 - 30]);
    let row = find_element(&solver, item_id(PADDED_ROW_ID_NAME, 5));
    let list = find_element(&solver, PADDED_LIST);
    assert_eq!(solver.calculate_sticky_cover(row, list, VERTICAL), [20 + 30, 20 + 30]);
}

// Catches a sticky record past the solved elements that the cover reads before it checks the index.
#[test]
fn a_sticky_record_past_the_solved_elements_leaves_the_cover_of_its_container_as_it_is() {
    let mut solver = LayoutSolver::new();
    {
        let mut ui = solver.begin_host_frame(0);
        ui.container(Style::new().col(), |ui| {
            ui.container(Style::new().col().w(200).h(300).scroll_y().id(PADDED_LIST), |ui| {
                ui.element(Style::new().w(200).h(30).sticky_y().id(PADDED_HEAD));
                for line in 0..10 {
                    ui.element(Style::new().w(200).h(40).id(item_id(PADDED_ROW_ID_NAME, line)));
                }
            });
        });
    }
    solve_scrolled(
        &mut solver,
        &ScrollStates::with_offset(PADDED_LIST, VERTICAL, 100),
        &mut [],
    );
    let row = find_element(&solver, item_id(PADDED_ROW_ID_NAME, 5));
    let list = find_element(&solver, PADDED_LIST);
    let cover = solver.calculate_sticky_cover(row, list, VERTICAL);
    assert_eq!(cover, [30, 0]);
    let past = StickyNode {
        index: solver.elements().len() as u32,
        scrollers: [list as u32; 2],
    };
    solver.frame.stickies.push(past);
    assert_eq!(solver.calculate_sticky_cover(row, list, VERTICAL), cover);
}

// Catches one scroll container for both axes, which sticks the header of a table that scrolls only on x to the table where
// the page holds it, a first column that scrolls out of the table, and a header in a nested list that sticks to the outer
// list.
#[test]
fn each_axis_of_a_sticky_element_sticks_to_the_nearest_container_that_scrolls_on_it() {
    let mut solver = LayoutSolver::new();
    {
        let mut ui = solver.begin_host_frame(0);
        ui.container(Style::new().col().scroll_y().id(STICKY_PAGE), |ui| {
            ui.element(Style::new().w(400).h(100));
            let table = Style::new().col().w(300).h(200).scroll_x();
            ui.container(table.id(WIDE_TABLE), |ui| {
                for line in 0..9 {
                    let row = Style::new().row();
                    let row = if line == 0 { row.sticky_y().id(TABLE_HEAD) } else { row };
                    ui.container(row, |ui| {
                        let region = Style::new().w(100).h(20).sticky_x();
                        ui.element(region.id(item_id(REGION_CELL_ID_NAME, line)));
                        for _ in 0..5 {
                            ui.element(Style::new().w(100).h(20));
                        }
                    });
                }
            });
            let outer = Style::new().col().w(300).h(200).scroll_y();
            ui.container(outer.id(OUTER_LIST), |ui| {
                let inner = Style::new().col().w(300).h(100).scroll_y();
                ui.container(inner.id(INNER_LIST), |ui| {
                    ui.element(Style::new().w(300).h(20).sticky_y().id(INNER_HEAD));
                    for _ in 0..10 {
                        ui.element(Style::new().w(300).h(20));
                    }
                });
                for _ in 0..20 {
                    ui.element(Style::new().w(300).h(20));
                }
            });
            ui.element(Style::new().w(400).h(1000));
        });
    }
    let scrolls = ScrollStates::with_offset(STICKY_PAGE, VERTICAL, 150)
        .add_offset(WIDE_TABLE, HORIZONTAL, 120)
        .add_offset(OUTER_LIST, VERTICAL, 50)
        .add_offset(INNER_LIST, VERTICAL, 40);
    solve_scrolled(&mut solver, &scrolls, &mut []);
    let rect = |id: u64| solver.node_rect(find_element(&solver, id));
    assert_eq!(rect(WIDE_TABLE).y, -50);
    assert_eq!([rect(TABLE_HEAD).x, rect(TABLE_HEAD).y], [-120, 0]);
    let header_cell = rect(item_id(REGION_CELL_ID_NAME, 0));
    let third_cell = rect(item_id(REGION_CELL_ID_NAME, 3));
    assert_eq!(
        [header_cell.x, header_cell.y, third_cell.x, third_cell.y],
        [0, 0, 0, 10]
    );
    assert_eq!([rect(INNER_LIST).y, rect(INNER_HEAD).y], [100, 100]);
}

// Catches a sticky bar painted over a modal written after it or under a badge of the content, a corner, a header row and a
// first column of a table painted out of the order CSS paints them, a sticky header painted over the scrollbar of its list,
// and a hit test that walks the tree order and finds what lies under a stuck element.
#[test]
fn sticky_subtrees_paint_after_their_flow_siblings_under_later_overlays_and_under_the_scrollbar() {
    for has_modal in [false, true] {
        let mut solver = LayoutSolver::new();
        write_sticky_page(&mut solver, has_modal);
        let scrolls = ScrollStates::with_offset(STICKY_PAGE, VERTICAL, 50)
            .add_offset(MAP, HORIZONTAL, 30)
            .add_offset(MAP, VERTICAL, 30)
            .add_offset(HEADED_LIST, VERTICAL, 60);
        let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
        let solved = solve_scrolled(&mut solver, &scrolls, &mut prims);
        let prims = &prims[..solved.emitted_primitives];
        let find_top_id = |x, y| (solver.find_topmost_index_at(x, y)).map(|index| solver.elements()[index].id);
        let top = if has_modal { BACKDROP } else { STICKY_BAR };
        assert_eq!(find_top_id(5, 5), Some(top));
        if has_modal {
            continue;
        }
        assert_eq!(solver.node_rect(find_element(&solver, BADGE)).y, -10);
        assert_eq!(find_top_id(30, 100), Some(MAP_CORNER));
        assert_eq!(find_top_id(60, 100), Some(item_id(MAP_HEAD_CELL_ID_NAME, 0)));
        assert_eq!(find_top_id(30, 135), Some(item_id(MAP_LABEL_ID_NAME, 2)));
        assert_eq!(find_top_id(100, 300), Some(LIST_HEAD));

        let list = solver.node_rect(find_element(&solver, HEADED_LIST));
        let head = solver.node_rect(find_element(&solver, LIST_HEAD));
        assert_eq!(head.y, list.y);
        let thumbs = collect_thumbs(prims, list);
        assert_eq!(thumbs.len(), 1);
        let at = |wanted: GpuPrimitive| prims.iter().position(|prim| *prim == wanted).unwrap();
        assert!(at(find_box(prims, head)) < at(thumbs[0]));
    }
}

// Catches the line search of a text selection that counts a stuck bar among the flow children, whose top lies below the
// top of the scrolled content, so a press in a gap of the content selects the text of the bar.
#[test]
fn a_press_in_a_gap_under_a_stuck_bar_selects_the_line_above_the_pointer() {
    let mut solver = LayoutSolver::new();
    {
        let mut ui = solver.begin_host_frame(0);
        let style = Style::new().font_size(10).text_color(HOST_TEXT_COLOR);
        ui.container(Style::new().col().scroll_y().id(STICKY_PAGE), |ui| {
            let bar = Style::new().col().w(800).h(40).bg(HOST_ROOT_BG).sticky_y();
            ui.container(bar.id(STICKY_BAR), |ui| {
                ui.text(style, "bar");
            });
            ui.container(Style::new().col().gap(20), |ui| {
                for line in 0..10 {
                    let text = style.h(20).id(item_id(BOARD_LINE_ID_NAME, line));
                    ui.text(text, "line");
                }
            });
            ui.element(Style::new().w(800).h(1000));
        });
    }
    let scrolls = ScrollStates::with_offset(STICKY_PAGE, VERTICAL, 200);
    solve_scrolled(&mut solver, &scrolls, &mut []);
    let line = find_element(&solver, item_id(BOARD_LINE_ID_NAME, 7));
    assert_eq!(solver.node_rect(line).y, 40 + 7 * 40 - 200);
    let hit = solver
        .find_text_pos_at(400, 150, true, false, &mut DeterministicAtlas::default())
        .map(|hit| hit.pos.element_index);
    assert_eq!(hit, Some(line));
}

// Catches an anchor taken from an overlay, a sticky bar, a row seen only through its shadow, a box of zero area, an element
// with the id 0, the content of a nested list, a box past the first one inside the scrollport or a box the scrollport cuts
// that holds no anchor, a row of a container that scrolls only on x left out, an anchor at a scroll of 0, and a frame
// with fewer containers than the last one that keeps the anchors of the last one.
#[test]
fn a_scrolled_container_anchors_the_first_box_with_an_id_inside_its_scrollport_in_tree_order() {
    let mut solver = LayoutSolver::new();
    capture_host_frame(&mut solver, write_anchor_lists);
    for (list, offset, anchor_id) in [
        (FLAT_LIST, 0, 0),
        (BLOCK_LIST, 40, item_id(BLOCK_ITEM_ID_NAME, 2)),
        (BLOCK_LIST, 120, BLOCK_WITH_ID),
        (SPACED_LIST, 20, item_id(SPACED_ITEM_ID_NAME, 1)),
        (NESTING_LIST, 30, INNER_LIST),
        (NESTING_LIST, 90, item_id(SIDEWAYS_CELL_ID_NAME, 0)),
        (FLAT_LIST, 50, item_id(FLAT_ITEM_ID_NAME, 2)),
    ] {
        let scrolls = ScrollStates::with_offset(list, VERTICAL, offset);
        solve_scrolled(&mut solver, &scrolls, &mut []);
        assert_eq!(find_anchor(&solver, list).id, anchor_id, "{offset}");
    }
    write_sticky_page(&mut solver, false);
    let scrolls = ScrollStates::with_offset(STICKY_PAGE, VERTICAL, 50);
    solve_scrolled(&mut solver, &scrolls, &mut []);
    assert_eq!(find_anchor(&solver, STICKY_PAGE).id, MAP);
    let counts = [solver.scroll_containers().len(), solver.scroll_anchors().len()];
    assert_eq!(counts, [3, 3]);
}

// Catches a watch entry that carries no anchor, one whose offset leaves out the scroll or the padding, and one that keeps
// an anchor at a scroll of 0.
#[test]
fn a_watch_entry_carries_the_anchor_of_its_list_and_its_distance_from_the_top_of_the_padding() {
    let mut solver = LayoutSolver::new();
    capture_host_frame(&mut solver, write_anchor_lists);
    let read_anchors = |solver: &LayoutSolver| {
        let mut entries = Vec::new();
        solver.build_watch_entries(&[], &mut entries);
        (entries.iter())
            .map(|entry| (entry.anchor_id, entry.anchor_offset))
            .collect::<Vec<_>>()
    };
    let scrolls = ScrollStates::with_offset(FLAT_LIST, VERTICAL, 50);
    solve_scrolled(&mut solver, &scrolls, &mut []);
    assert_eq!(read_anchors(&solver), [(item_id(FLAT_ITEM_ID_NAME, 2), 10)]);
    solve_scrolled(&mut solver, &ScrollStates::default(), &mut []);
    assert_eq!(read_anchors(&solver), [(0, 0)]);
}

// Catches an anchor chosen past the text input with focus, so the field moves down when a box above it and below the first
// row grows.
#[test]
fn the_text_input_with_focus_is_the_anchor_of_its_list() {
    let write_list = |solver: &mut LayoutSolver, box_h: u16| {
        let mut ui = solver.begin_host_frame(0);
        ui.container(Style::new().col(), |ui| {
            let list = Style::new().col().w(400).h(100).scroll_y();
            ui.container(list.id(SCROLLED_LIST), |ui| {
                for item in 0..2 {
                    ui.element(Style::new().w(300).h(40).id(item_id(FLAT_ITEM_ID_NAME, item)));
                }
                ui.element(Style::new().w(300).h(box_h));
                ui.text_field_copy(Style::new().w(300).h(30).id(FIELD), "field");
                for item in 2..7 {
                    ui.element(Style::new().w(300).h(40).id(item_id(FLAT_ITEM_ID_NAME, item)));
                }
            });
        });
    };
    let focus = FocusedField {
        id: FIELD,
        caret: 0,
        anchor: 0,
        scroll_x: 0,
        scroll_y: 0,
        follows_caret: false,
    };
    let viewport = ClipRect::from_viewport(0, 0, 800, 600);
    let fonts = &mut DeterministicFonts::default();
    let mut solver = LayoutSolver::new();
    let mut scrolls = ScrollStates::with_offset(SCROLLED_LIST, VERTICAL, 40);
    for (box_h, offset) in [(20, 40), (80, 100)] {
        write_list(&mut solver, box_h);
        solver.solve(viewport, &scrolls, -1, -1, 0, None, Some(focus), fonts, &mut []);
        let record = find_record(&solver, SCROLLED_LIST);
        assert_eq!(
            [find_anchor(&solver, SCROLLED_LIST).id, record.offset[VERTICAL] as u64],
            [FIELD, offset]
        );
        let find_max = |record: &ScrollContainer| solver.calculate_max_scroll(record);
        let (records, anchors) = (solver.scroll_containers(), solver.scroll_anchors());
        scrolls.keep_solved(records, anchors, solver.virtual_lists(), find_max, false);
    }
}

// Catches a list cut by the window that chooses its anchor again while only the page scrolls, and a list that keeps its
// anchor after it scrolled itself, both seen through the text input with focus that a new choice takes.
#[test]
fn a_list_keeps_its_anchor_until_it_scrolls_itself() {
    let mut solver = LayoutSolver::new();
    let mut scrolls = ScrollStates::default();
    write_kept_anchor_page(&mut solver, Style::new().scroll_y(), 20);
    solve_and_keep(&mut solver, &mut scrolls, None);
    assert!(scrolls.scroll_to(Scrollbar::vertical(SCROLLED_LIST), 40));
    solve_and_keep(&mut solver, &mut scrolls, None);
    let anchor = find_anchor(&solver, SCROLLED_LIST);
    assert_eq!(anchor.id, item_id(KEPT_ROW_ID_NAME, 1));
    assert!(scrolls.scroll_to(Scrollbar::vertical(KEPT_PAGE), 150));
    solve_and_keep(&mut solver, &mut scrolls, Some(FOCUS_AT_START));
    assert_eq!(find_anchor(&solver, SCROLLED_LIST), anchor);
    assert!(scrolls.scroll_by(Scrollbar::vertical(SCROLLED_LIST), -1));
    solve_and_keep(&mut solver, &mut scrolls, Some(FOCUS_AT_START));
    assert_eq!(find_anchor(&solver, SCROLLED_LIST).id, FIELD);
}

// Catches a kept anchor that the pin of a list stuck to the bottom carried above its scrollport, which a correction would
// then hold out of sight.
#[test]
fn a_kept_anchor_that_leaves_the_scrollport_is_chosen_again() {
    let mut solver = LayoutSolver::new();
    let mut scrolls = ScrollStates::default();
    for (rows, item) in [(20, 12), (40, 32)] {
        write_kept_anchor_page(&mut solver, Style::new().stick_to_bottom(), rows);
        solve_and_keep(&mut solver, &mut scrolls, None);
        let anchor = find_anchor(&solver, SCROLLED_LIST);
        assert_eq!(anchor.id, item_id(KEPT_ROW_ID_NAME, item), "{rows} rows");
    }
}

// Catches a fragment that misses `id(name)` or `item_id(name, 42)`, one that lands on an element a compaction hid or inside a
// closed tooltip, and one that takes the second of two elements with its id
#[test]
fn a_fragment_finds_the_first_shown_element_with_its_id() {
    let mut solver = LayoutSolver::new();
    capture_host_frame(&mut solver, |ui| {
        ui.container(Style::new().col(), |ui| {
            let cell = Style::new().w(100).h(20);
            ui.element(cell.id(INTRO));
            ui.element(cell.id(item_id(COMMENT_ID_NAME, 42)));
            ui.element(cell.id(TWIN));
            ui.element(cell.id(TWIN));
            ui.container(cell.id(TOOLTIP_ANCHOR), |ui| {
                let layer = Style::new().hover_layer().w(50).h(20);
                ui.container(layer, |ui| ui.element(Style::new().w(10).h(10).id(TOOLTIP_CHILD)));
            });
        });
    });
    solve_scrolled(&mut solver, &ScrollStates::default(), &mut []);
    let first_twin = find_element(&solver, TWIN);
    for (fragment, found) in [
        ("intro", Some(find_element(&solver, INTRO))),
        ("comment-42", Some(find_element(&solver, item_id(COMMENT_ID_NAME, 42)))),
        ("twin", Some(first_twin)),
        ("tooltip_child", None),
        ("missing", None),
    ] {
        assert_eq!(find_fragment_element(&solver, fragment), found, "{fragment}");
    }

    write_hidden_parts(&mut solver);
    solve_at(&mut solver, 700, 0);
    assert!(solver.find_element_by_ids(HIDDEN_BUTTON, None).is_some());
    solve_at(&mut solver, 250, 0);
    assert_eq!(solver.find_element_by_ids(HIDDEN_BUTTON, None), None);
}

// Catches a fragment that lands under a sticky bar, a container aligned to its end, a page aligned before the list inside it
// moved, a horizontal target aligned to the start, and a target that stays after it applied
#[test]
fn a_fragment_lands_at_the_start_of_each_container_below_a_sticky_bar_and_at_the_nearest_edge_on_x() {
    let mut solver = LayoutSolver::new();
    let mut scrolls = ScrollStates::default();
    write_target_page(&mut solver, 20, false);
    solve_and_keep(&mut solver, &mut scrolls, None);
    let fragment = ScrollTarget::from_fragment("target_row-5");
    scrolls.arm_target(fragment, false);
    solve_and_keep(&mut solver, &mut scrolls, None);
    assert_eq!(scrolls.target(), None);
    assert_eq!(scrolls.find_offset(TARGET_LIST), [0, 200]);
    assert_eq!(scrolls.find_offset(TARGET_PAGE), [0, 100]);
    let row = find_element(&solver, item_id(TARGET_ROW_ID_NAME, 5));
    assert_eq!(solver.node_rect(row).y, 40);

    scrolls.arm_target(ScrollTarget::from_fragment("target_cell-1"), false);
    solve_and_keep(&mut solver, &mut scrolls, None);
    assert_eq!(scrolls.find_offset(TARGET_STRIP), [200, 0]);
    assert_eq!(scrolls.find_offset(TARGET_PAGE), [0, 400]);
    assert_eq!(scrolls.find_offset(TARGET_LIST), [0, 200]);
}

// Catches a target on a container that moves the content inside the container, a missing target that clears, a missing
// `#top` that keeps the page, and a target that waits in a frame without a scroll container
#[test]
fn a_target_moves_the_containers_around_its_element_once_the_element_is_in_the_frame() {
    let mut solver = LayoutSolver::new();
    let mut scrolls = ScrollStates::default();
    write_target_page(&mut solver, 20, false);
    solve_and_keep(&mut solver, &mut scrolls, None);
    assert!(scrolls.scroll_to(Scrollbar::vertical(TARGET_LIST), 100));
    scrolls.arm_target(ScrollTarget::from_fragment("target_list"), false);
    solve_and_keep(&mut solver, &mut scrolls, None);
    assert_eq!(scrolls.find_offset(TARGET_LIST), [0, 100]);
    assert_eq!(scrolls.find_offset(TARGET_PAGE), [0, 100]);

    scrolls.arm_target(ScrollTarget::from_fragment("late_target"), false);
    solve_and_keep(&mut solver, &mut scrolls, None);
    assert!(scrolls.target().is_some());
    assert_eq!(scrolls.find_offset(TARGET_PAGE), [0, 100]);
    write_target_page(&mut solver, 20, true);
    solve_and_keep(&mut solver, &mut scrolls, None);
    assert_eq!(scrolls.target(), None);
    assert_eq!(scrolls.find_offset(TARGET_PAGE), [0, 440]);

    scrolls.arm_target(ScrollTarget::from_fragment("top"), false);
    solve_and_keep(&mut solver, &mut scrolls, None);
    assert_eq!(scrolls.find_offset(TARGET_PAGE), [0, 0]);
    assert_eq!(scrolls.find_offset(TARGET_LIST), [0, 100]);

    capture_host_frame(&mut solver, |ui| {
        ui.element(Style::new().w(100).h(20).id(INTRO));
    });
    for target in [ScrollTarget::Top, ScrollTarget::from_fragment("intro")] {
        scrolls.arm_target(target, false);
        solve_and_keep(&mut solver, &mut scrolls, None);
        assert_eq!(scrolls.target(), None);
    }
}

// Catches a scroll the guest asks for that aligns by the wrong edge or on one axis only, a missing element that stays armed
// or moves a container, and a scroll to the last row of a container that keeps to its bottom which lets go of it
#[test]
fn an_element_the_guest_asks_for_lands_at_its_alignment_on_both_axes_and_a_missing_one_clears() {
    let grid = id("grid");
    let cell = item_id("grid_cell", 7);
    let write_grid = |solver: &mut LayoutSolver| {
        let mut ui = solver.begin_host_frame(0);
        ui.container(Style::new().col(), |ui| {
            let scroller = Style::new().col().w(200).h(200).scroll_x().scroll_y();
            ui.container(scroller.id(grid), |ui| {
                for row in 0..3 {
                    ui.row(Style::new(), |ui| {
                        for column in 0..5 {
                            let id = item_id("grid_cell", row * 5 + column);
                            ui.element(Style::new().w(100).h(100).id(id));
                        }
                    });
                }
            });
        });
    };
    let mut solver = LayoutSolver::new();
    for (align, offset) in [(ScrollAlign::Nearest, [100, 0]), (ScrollAlign::Start, [200, 100])] {
        let mut scrolls = ScrollStates::default();
        write_grid(&mut solver);
        solve_and_keep(&mut solver, &mut scrolls, None);
        scrolls.arm_target(ScrollTarget::Element { id: cell, align }, false);
        solve_and_keep(&mut solver, &mut scrolls, None);
        assert_eq!(scrolls.target(), None);
        assert_eq!(scrolls.find_offset(grid), offset, "{align:?}");
        let missing = ScrollTarget::Element {
            id: id("missing"),
            align,
        };
        scrolls.arm_target(missing, false);
        solve_and_keep(&mut solver, &mut scrolls, None);
        assert_eq!(scrolls.target(), None);
        assert_eq!(scrolls.find_offset(grid), offset, "{align:?}");
    }

    let mut scrolls = ScrollStates::default();
    write_kept_anchor_page(&mut solver, Style::new().stick_to_bottom(), 20);
    solve_and_keep(&mut solver, &mut scrolls, None);
    assert!(scrolls.scroll_to(Scrollbar::vertical(SCROLLED_LIST), 0));
    solve_and_keep(&mut solver, &mut scrolls, None);
    assert!(!scrolls.is_stuck(SCROLLED_LIST));
    let last_row = ScrollTarget::Element {
        id: item_id(KEPT_ROW_ID_NAME, 19),
        align: ScrollAlign::Nearest,
    };
    scrolls.arm_target(last_row, false);
    solve_and_keep(&mut solver, &mut scrolls, None);
    assert!(scrolls.is_stuck(SCROLLED_LIST));
}

// Catches saved offsets that a short frame clamps and drops, a pair whose container the frame lacks that is dropped or
// applied elsewhere, and a moved container that keeps the anchor it had before the target
#[test]
fn saved_offsets_wait_for_a_frame_tall_enough_and_a_moved_container_chooses_its_anchor_again() {
    let saved = |pairs: &[(u64, [i32; 2])]| {
        ScrollTarget::Offsets(SavedScroll {
            scale_permille: DEFAULT_SCALE_PERMILLE,
            stuck_ids: Vec::new(),
            offsets: (pairs.iter())
                .map(|&(id, offset)| ScrollOffset { id, offset })
                .collect(),
        })
    };
    let mut solver = LayoutSolver::new();
    let mut scrolls = ScrollStates::default();
    write_target_page(&mut solver, 5, false);
    solve_and_keep(&mut solver, &mut scrolls, None);
    scrolls.arm_target(saved(&[(TARGET_LIST, [0, 400])]), false);
    solve_and_keep(&mut solver, &mut scrolls, None);
    assert_eq!(scrolls.find_offset(TARGET_LIST), [0, 0]);
    let waiting = saved(&[(TARGET_LIST, [LANDED_AXIS, 400])]);
    assert_eq!(scrolls.target(), Some(&waiting));
    write_target_page(&mut solver, 20, false);
    solve_and_keep(&mut solver, &mut scrolls, None);
    assert_eq!(scrolls.find_offset(TARGET_LIST), [0, 400]);
    assert_eq!(scrolls.target(), None);

    let pairs = [(ABSENT_LIST, [0, 50]), (TARGET_LIST, [0, 40])];
    scrolls.arm_target(saved(&pairs), false);
    solve_and_keep(&mut solver, &mut scrolls, None);
    assert_eq!(scrolls.find_offset(TARGET_LIST), [0, 40]);
    assert_eq!(scrolls.target(), Some(&saved(&pairs[..1])));
    scrolls.clear_target();

    assert!(scrolls.scroll_to(Scrollbar::vertical(TARGET_LIST), 100));
    solve_and_keep(&mut solver, &mut scrolls, None);
    assert_eq!(find_anchor(&solver, TARGET_LIST).id, item_id(TARGET_ROW_ID_NAME, 2));
    scrolls.arm_target(saved(&[(TARGET_LIST, [0, 60])]), false);
    solve_and_keep(&mut solver, &mut scrolls, None);
    assert_eq!(find_anchor(&solver, TARGET_LIST).id, item_id(TARGET_ROW_ID_NAME, 1));
}

// Catches a list stuck to its bottom that the next frame puts back at its end after a target moved it up, a save that leaves
// out a container at 0 or turns the fraction of a text area into a pair, and a target glide that the states lose
#[test]
fn a_moved_container_lets_go_of_its_end_and_a_save_holds_each_container_of_the_frame() {
    let saved_list = |y: i32| {
        ScrollTarget::Offsets(SavedScroll {
            scale_permille: DEFAULT_SCALE_PERMILLE,
            stuck_ids: Vec::new(),
            offsets: vec![ScrollOffset {
                id: SCROLLED_LIST,
                offset: [0, y],
            }],
        })
    };
    let mut solver = LayoutSolver::new();
    let mut scrolls = ScrollStates::default();
    write_kept_anchor_page(&mut solver, Style::new().stick_to_bottom(), 20);
    solve_and_keep(&mut solver, &mut scrolls, None);
    assert_eq!(scrolls.find_offset(SCROLLED_LIST), [0, 530]);
    scrolls.arm_target(saved_list(100), false);
    solve_and_keep(&mut solver, &mut scrolls, None);
    write_kept_anchor_page(&mut solver, Style::new().stick_to_bottom(), 20);
    solve_and_keep(&mut solver, &mut scrolls, None);
    assert_eq!(scrolls.find_offset(SCROLLED_LIST), [0, 100]);
    assert!(!scrolls.is_stuck(SCROLLED_LIST));

    let find_max = |record: &ScrollContainer| solver.calculate_max_scroll(record);
    let (records, anchors) = (solver.scroll_containers(), solver.scroll_anchors());
    scrolls.keep_solved(records, anchors, solver.virtual_lists(), find_max, true);
    scrolls.take_whole_px(Scrollbar::vertical(FIELD), 0.5);
    let mut saved = scrolls.collect_offsets(DEFAULT_SCALE_PERMILLE).offsets;
    saved.sort_by_key(|pair| pair.id);
    let mut expected = [
        ScrollOffset {
            id: KEPT_PAGE,
            offset: [0, 0],
        },
        ScrollOffset {
            id: SCROLLED_LIST,
            offset: [0, 100],
        },
    ];
    expected.sort_by_key(|pair| pair.id);
    assert_eq!(saved, expected);

    scrolls.is_smooth = true;
    scrolls.arm_target(saved_list(500), true);
    solve_and_keep(&mut solver, &mut scrolls, None);
    let bar = Scrollbar::vertical(SCROLLED_LIST);
    assert_eq!(scrolls.find_offset(SCROLLED_LIST), [0, 100]);
    assert_eq!(scrolls.calculate_glide_destination(bar), 500);
    assert!(scrolls.is_gliding(bar) && !scrolls.is_stuck(SCROLLED_LIST));
}

// Catches a container left at its bottom that comes back above its new bottom, unpinned, after its content grew
#[test]
fn a_container_left_at_its_bottom_returns_to_its_new_bottom() {
    let mut solver = LayoutSolver::new();
    let mut scrolls = ScrollStates::default();
    write_kept_anchor_page(&mut solver, Style::new().stick_to_bottom(), 20);
    solve_and_keep(&mut solver, &mut scrolls, None);
    let find_max = |record: &ScrollContainer| solver.calculate_max_scroll(record);
    let (records, anchors) = (solver.scroll_containers(), solver.scroll_anchors());
    scrolls.keep_solved(records, anchors, solver.virtual_lists(), find_max, true);
    let saved = scrolls.collect_offsets(DEFAULT_SCALE_PERMILLE);
    let mut returned = ScrollStates::default();
    write_kept_anchor_page(&mut solver, Style::new().stick_to_bottom(), 22);
    returned.arm_target(ScrollTarget::Offsets(saved), false);
    solve_and_keep(&mut solver, &mut returned, None);
    assert_eq!(returned.find_offset(SCROLLED_LIST), [0, 610]);
    assert!(returned.is_stuck(SCROLLED_LIST));
}

// Catches a saved pair that waits on x and sets y back on every place, over the correction of its anchor
#[test]
fn a_pair_that_waits_on_x_keeps_the_anchor_correction_of_y() {
    let mut solver = LayoutSolver::new();
    let mut scrolls = ScrollStates::default();
    write_two_axis_list(&mut solver, 0);
    solve_and_keep(&mut solver, &mut scrolls, None);
    let saved = SavedScroll {
        scale_permille: DEFAULT_SCALE_PERMILLE,
        stuck_ids: Vec::new(),
        offsets: vec![ScrollOffset {
            id: TWO_AXIS_LIST,
            offset: [500, 400],
        }],
    };
    scrolls.arm_target(ScrollTarget::Offsets(saved), false);
    solve_and_keep(&mut solver, &mut scrolls, None);
    assert_eq!(scrolls.find_offset(TWO_AXIS_LIST), [50, 400]);
    write_two_axis_list(&mut solver, 1);
    solve_and_keep(&mut solver, &mut scrolls, None);
    assert_eq!(scrolls.find_offset(TWO_AXIS_LIST), [50, 440]);
}

// Catches a chat left at its top that a frame without a range makes stuck, so the next frame with messages snaps it to the
// bottom
#[test]
fn a_container_left_at_its_top_stays_at_its_top_once_its_content_grows() {
    let mut solver = LayoutSolver::new();
    let mut scrolls = ScrollStates::default();
    let saved = SavedScroll {
        scale_permille: DEFAULT_SCALE_PERMILLE,
        offsets: vec![ScrollOffset {
            id: SCROLLED_LIST,
            offset: [0, 0],
        }],
        stuck_ids: Vec::new(),
    };
    write_kept_anchor_page(&mut solver, Style::new().stick_to_bottom(), 5);
    scrolls.arm_target(ScrollTarget::Offsets(saved), false);
    solve_and_keep(&mut solver, &mut scrolls, None);
    write_kept_anchor_page(&mut solver, Style::new().stick_to_bottom(), 150);
    solve_and_keep(&mut solver, &mut scrolls, None);
    assert_eq!(scrolls.find_offset(SCROLLED_LIST), [0, 0]);
}

// Catches a merge that writes the landed mark of a waiting pair into a save whose frame lost the container, and a merge
// whose waiting pair landed on y and drops the stuck id the collected save holds
#[test]
fn a_merge_keeps_the_landed_mark_inside_the_waiting_target_and_the_stuck_ids_of_the_save() {
    let save = |offsets: Vec<ScrollOffset>, stuck_ids: Vec<u64>| SavedScroll {
        scale_permille: DEFAULT_SCALE_PERMILLE,
        offsets,
        stuck_ids,
    };
    let pair = |id: u64, offset: [i32; 2]| ScrollOffset { id, offset };
    let mut collected = save(vec![pair(SCROLLED_LIST, [0, 500])], vec![SCROLLED_LIST]);
    let waiting = save(
        vec![
            pair(TARGET_LIST, [LANDED_AXIS, 400]),
            pair(SCROLLED_LIST, [80, LANDED_AXIS]),
        ],
        Vec::new(),
    );
    collected.merge(&waiting);
    let expected = save(
        vec![pair(SCROLLED_LIST, [80, 500]), pair(TARGET_LIST, [0, 400])],
        vec![SCROLLED_LIST],
    );
    assert_eq!(collected, expected);
}

// Catches a walk of the focus that starts at the element itself, aligns a row below its list to the start of the list, or
// leaves the sticky bar of the page over the row
#[test]
fn the_walk_of_the_focus_brings_a_row_to_the_nearest_edge_of_each_container_below_the_bar() {
    let mut solver = LayoutSolver::new();
    let mut scrolls = ScrollStates::default();
    write_target_page(&mut solver, 20, false);
    solve_and_keep(&mut solver, &mut scrolls, None);
    assert!(scrolls.scroll_to(Scrollbar::vertical(TARGET_PAGE), 500));
    solve_and_keep(&mut solver, &mut scrolls, None);
    let row = find_element(&solver, item_id(TARGET_ROW_ID_NAME, 10));
    let expected = [
        ScrollOffset {
            id: TARGET_LIST,
            offset: [0, 140],
        },
        ScrollOffset {
            id: TARGET_PAGE,
            offset: [0, 360],
        },
    ];
    assert_eq!(
        solver.calculate_into_view_offsets(row, [false; 2], |record| record.offset),
        expected
    );
    let strip = find_element(&solver, TARGET_STRIP);
    let walked = solver.calculate_into_view_offsets(strip, [false; 2], |record| record.offset);
    let ids: Vec<u64> = walked.iter().map(|pair| pair.id).collect();
    assert_eq!(ids, [TARGET_PAGE]);
}

// Catches written rows placed at the top of the list, a list whose height leaves out its window, and a window of (0, 0)
// that lays out a list other than the same list with no block.
#[test]
fn a_virtual_list_places_its_rows_below_the_rows_it_leaves_out_and_its_scroller_scrolls_over_all_of_them() {
    let mut solver = LayoutSolver::new();
    let list = virtual_list([4000, 2000]);
    capture_host_frame(&mut solver, |ui| {
        write_virtual_list(ui, virtual_box(), list, 100..110, 40)
    });
    let scrolls = ScrollStates::with_offset(VIRTUAL_BOX, VERTICAL, 3950);
    solve_scrolled(&mut solver, &scrolls, &mut []);
    let record = find_record(&solver, VIRTUAL_BOX);
    assert_eq!(
        solver.calculate_scroll_content(&record)[VERTICAL],
        4000 + 10 * 40 + 2000
    );
    assert_eq!(solver.calculate_max_scroll(&record)[VERTICAL], 6400 - 300);
    let read_y = |id: u64| solver.node_rect(find_element(&solver, id)).y;
    let first_y = read_y(item_id(VIRTUAL_ROW_ID_NAME, 100));
    assert_eq!(first_y - read_y(VIRTUAL_LIST), 4000);
    assert_eq!(first_y - read_y(VIRTUAL_BOX), 4000 - 3950);

    let solve_rows = |list: Style<Ext>| {
        let mut solver = LayoutSolver::new();
        capture_host_frame(&mut solver, |ui| write_virtual_list(ui, virtual_box(), list, 0..10, 40));
        let scrolls = ScrollStates::with_offset(VIRTUAL_BOX, VERTICAL, 60);
        solve_scrolled(&mut solver, &scrolls, &mut []);
        let content = solver.calculate_scroll_content(&find_record(&solver, VIRTUAL_BOX));
        let rects: Vec<NodeRect> = (0..solver.elements().len())
            .map(|index| solver.node_rect(index))
            .collect();
        (content, rects)
    };
    let plain = Style::new().w(400).col().watch_scroll();
    let plain = plain.id(VIRTUAL_LIST).to_ext();
    assert_eq!(solve_rows(virtual_list([0, 0])), solve_rows(plain));
}

// Catches a list under a header whose entry reads the view from the top of the page, or takes the box of the list for the
// view.
#[test]
fn a_virtual_list_under_a_header_reads_the_view_of_the_page_from_its_own_top() {
    let mut solver = LayoutSolver::new();
    capture_host_frame(&mut solver, |ui| {
        ui.container(Style::new().col().scroll_y().id(VIRTUAL_PAGE), |ui| {
            ui.element(Style::new().w(400).h(200));
            ui.container(virtual_list([0, 4000]), |ui| {
                for row in 0..20 {
                    ui.element(virtual_row(row, 40));
                }
            });
        });
    });
    let scrolls = ScrollStates::with_offset(VIRTUAL_PAGE, VERTICAL, 50);
    solve_scrolled(&mut solver, &scrolls, &mut []);
    let mut entries = Vec::new();
    solver.build_watch_entries(&[], &mut entries);
    let entry = entries.iter().find(|entry| entry.id == VIRTUAL_LIST).unwrap();
    assert_eq!(entry.scroll_y, -150);
    assert_eq!([entry.height, u32::from(entry.dev_inner_height)], [600, 600]);
    assert_eq!([entry.content_height, entry.rendered_height], [800 + 4000, 800]);
    assert_eq!(entry.anchor_id, item_id(VIRTUAL_ROW_ID_NAME, 0));
    assert_eq!(entry.anchor_offset, 150);
}

// Catches a sticky bar before a virtual list that lets go of the top while the list scrolls under it, at Home and at End
// included.
#[test]
fn a_sticky_bar_before_a_virtual_list_stays_at_the_top_at_every_scroll_of_the_page() {
    let mut solver = LayoutSolver::new();
    capture_host_frame(&mut solver, |ui| {
        write_paged_virtual_list(ui, virtual_list([4000, 2000]), 100..110, 40)
    });
    for offset in [0, 3000, 5850, i32::MAX] {
        let scrolls = ScrollStates::with_offset(VIRTUAL_PAGE, VERTICAL, offset);
        solve_scrolled(&mut solver, &scrolls, &mut []);
        let head_y = solver.node_rect(find_element(&solver, VIRTUAL_HEAD)).y;
        assert_eq!(head_y, 0, "{offset}");
    }
    let record = find_record(&solver, VIRTUAL_PAGE);
    assert_eq!(record.offset[VERTICAL], 50 + 6400 - 600);
}

// Catches a new range whose estimate is off that moves the rows on screen, and a frame of the same range that moves the
// scroll again.
#[test]
fn a_new_range_whose_estimate_is_short_keeps_its_rows_on_screen_with_one_correction() {
    let mut solver = LayoutSolver::new();
    let mut scrolls = ScrollStates::with_offset(VIRTUAL_BOX, VERTICAL, 4040);
    let list = virtual_list([4000, 2000]);
    capture_host_frame(&mut solver, |ui| {
        write_virtual_list(ui, virtual_box(), list, 100..110, 40)
    });
    solve_and_keep(&mut solver, &mut scrolls, None);
    let row = item_id(VIRTUAL_ROW_ID_NAME, 101);
    let read_row_y = |solver: &LayoutSolver| solver.node_rect(find_element(solver, row)).y;
    let on_screen = read_row_y(&solver);
    let list = virtual_list([3500, 2000]);
    for frame in 0..2 {
        capture_host_frame(&mut solver, |ui| {
            write_virtual_list(ui, virtual_box(), list, 95..110, 40)
        });
        solve_and_keep(&mut solver, &mut scrolls, None);
        let offset = scrolls.find_offset(VIRTUAL_BOX)[VERTICAL];
        assert_eq!(offset, 4040 - 300, "frame {frame}");
        assert_eq!(read_row_y(&solver), on_screen, "frame {frame}");
    }
}

// Catches rows taller than their estimate whose last row the wheel never reaches, since the scroller takes the end of the
// written rows for the end of the list.
#[test]
fn rows_taller_than_their_estimate_reach_the_last_row_by_the_wheel() {
    let mut solver = LayoutSolver::new();
    let mut scrolls = ScrollStates::default();
    let mut guest = VirtualGuest::new(1000, 60);
    guest.write(&mut solver);
    let bar = Scrollbar::vertical(VIRTUAL_BOX);
    let mut has_reached_end = false;
    for _ in 0..2000 {
        settle_virtual_list(&mut solver, &mut scrolls, &mut guest);
        if !scrolls.scroll_by(bar, -120) {
            has_reached_end = true;
            break;
        }
    }
    assert!(has_reached_end);
    assert_eq!(guest.range[1], 1000);
    assert_eq!(find_last_row_gap(&solver, 1000), Some(0));
}

// Catches a window that overflows `i32` at a large scale, or a list past `MAX_PX`.
#[test]
fn a_window_at_its_bounds_at_a_scale_of_2500_permille_cuts_the_list_at_max_px() {
    let mut solver = LayoutSolver::new();
    solver.set_scale(2500);
    let list = virtual_list([MAX_VIRTUAL_PX, MAX_VIRTUAL_PX]);
    capture_host_frame(&mut solver, |ui| write_virtual_list(ui, virtual_box(), list, 0..10, 40));
    let scrolls = ScrollStates::with_offset(VIRTUAL_BOX, VERTICAL, i32::MAX);
    solve_scrolled(&mut solver, &scrolls, &mut []);
    let record = find_record(&solver, VIRTUAL_BOX);
    let box_h = solver.node_rect(find_element(&solver, VIRTUAL_BOX)).h;
    assert_eq!(box_h, 750);
    assert_eq!(solver.node_rect(find_element(&solver, VIRTUAL_LIST)).h, MAX_PX);
    assert_eq!(solver.calculate_scroll_content(&record)[VERTICAL], MAX_PX);
    assert_eq!(record.offset[VERTICAL], MAX_PX - box_h);
    let read_y = |id: u64| solver.node_rect(find_element(&solver, id)).y;
    let first_y = read_y(item_id(VIRTUAL_ROW_ID_NAME, 0));
    assert_eq!(first_y - read_y(VIRTUAL_LIST), MAX_PX);
}

// Catches a virtual block that Pass 0 lets through on a text, and a list that keeps the bit of the Host in the walk that
// finds the first unsupported element, so a later element that fails blames the list.
#[test]
fn pass0_refuses_a_virtual_list_on_a_text_and_blames_the_element_after_a_list() {
    let mut solver = LayoutSolver::new();
    let mut arena = TestArena::new();
    let layout = arena.layout;
    let frame_end = layout.frame_arena_offset + layout.frame_arena_size;
    let frame_bytes_used = (MAX_EXT_RECORD_WORDS * size_of::<u32>()) as u32;
    let table = frame_end - frame_bytes_used;
    arena.write_words(table, &[EXT_VIRTUAL_LIST, 0, 0]);
    arena.ext = [table, 3];
    let root = UiElement {
        parent_index: u32::MAX,
        ..Default::default()
    };
    let list = UiElement {
        id: VIRTUAL_LIST,
        parent_index: 0,
        ext_index: 1,
        ..Default::default()
    };
    let text = UiElement {
        text_offset: layout.data_offset,
        text_len: 4,
        ..list
    };
    assert_eq!(
        arena.capture(&mut solver, &[root, text], frame_bytes_used),
        Err(LayoutError::InvalidElementExt {
            index: 1,
            reason: ExtRefusal::VirtualWithText,
        })
    );
    let refused = UiElement {
        parent_index: 0,
        layout_flags: LAYOUT_HOST_SIZED,
        ..Default::default()
    };
    assert_eq!(
        arena.capture(&mut solver, &[root, list, refused], frame_bytes_used),
        Err(LayoutError::UnsupportedLayoutFlags {
            index: 2,
            flags: LAYOUT_HOST_SIZED
        })
    );
}

// Catches a host sink that marks no virtual list or reads its block otherwise than Pass 0, beside other scroll containers.
#[test]
fn a_page_of_the_host_lays_out_a_virtual_list_as_pass0_does() {
    let write = |ui: &mut Ui<&mut LayoutSolver>| {
        ui.container(Style::new().col().scroll_y(), |ui| {
            ui.element(Style::new().w(100).h(100));
            write_virtual_list(ui, virtual_box(), virtual_list([400, 800]), 10..20, 40);
            ui.container(virtual_list([400, 800]).id(PAGE_LIST), |ui| {
                for row in 30..40 {
                    ui.element(virtual_row(row, 40));
                }
            });
            ui.element(Style::new().w(100).h(2000));
        });
    };
    let solve = |solver: &mut LayoutSolver| {
        let scrolls = ScrollStates::with_offset(VIRTUAL_BOX, VERTICAL, 300);
        let scrolls = scrolls.add_offset(0, VERTICAL, 700);
        solve_scrolled(solver, &scrolls, &mut []);
        let rects: Vec<NodeRect> = (0..solver.elements().len())
            .map(|index| solver.node_rect(index))
            .collect();
        let records = solver.scroll_containers();
        let contents: Vec<[i32; 2]> = (records.iter())
            .map(|record| solver.calculate_scroll_content(record))
            .collect();
        (contents, rects)
    };
    let mut guest = LayoutSolver::new();
    capture_host_frame(&mut guest, write);
    let mut host = LayoutSolver::new();
    write(&mut host.begin_host_frame(0));
    let (contents, rects) = solve(&mut host);
    let heights: Vec<i32> = contents.iter().map(|content| content[VERTICAL]).collect();
    assert_eq!(heights, [100 + 300 + 400 + 400 + 800 + 2000, 400 + 400 + 800]);
    assert_eq!((contents, rects), solve(&mut guest));
}

// Catches a virtual list that wakes its guest on a scroll inside its written rows, on a scroll toward an end of the list,
// on a new range that brings no scroll, a second time for the same frame or with `WATCH_SIZE_AND_VISIBILITY`, and one that
// sleeps through a resize, a scroll within half a view height of an end of its written rows or a jump of the thumb past
// them.

#[test]
fn a_virtual_list_wakes_its_guest_near_an_end_of_its_written_rows_that_is_no_end_of_the_list() {
    let mut solver = LayoutSolver::new();
    let list = |window: [u32; 2]| {
        let list = Style::new().expand_w().virtual_list(window[0], window[1]);
        list.id(VIRTUAL_LIST)
    };
    let write = |solver: &mut LayoutSolver, list: Style<Ext>, rows: Range<u32>| {
        let scroll_box = Style::new().expand_w().h(VIRTUAL_LIST_H).col().scroll_y();
        capture_host_frame(solver, |ui| {
            write_virtual_list(ui, scroll_box.id(VIRTUAL_BOX), list, rows, 40)
        });
    };
    let solve_list_at = |solver: &mut LayoutSolver, offset: i32, view_w: i32, sent: &[WatchEntry]| {
        let viewport = ClipRect::from_viewport(0, 0, view_w, 600);
        let scrolls = ScrollStates::with_offset(VIRTUAL_BOX, VERTICAL, offset);
        let fonts = &mut DeterministicFonts::default();
        solver.solve(viewport, &scrolls, -1, -1, 0, None, None, fonts, &mut []);
        let mut entries = Vec::new();
        let wakes = solver.build_watch_entries(sent, &mut entries);
        (wakes, entries)
    };
    write(&mut solver, list([4000, 2000]), 100..130);
    let (_, sent) = solve_list_at(&mut solver, 4300, 800, &[]);
    for (offset, wakes) in [(4400, false), (4750, false), (4760, true), (4160, false), (4140, true)] {
        assert_eq!(solve_list_at(&mut solver, offset, 800, &sent).0, wakes, "{offset}");
    }
    assert!(solve_list_at(&mut solver, 4400, 700, &sent).0, "a resize");
    let (_, near) = solve_list_at(&mut solver, 4760, 800, &sent);
    write(&mut solver, list([4000, 2000]), 100..130);
    assert!(!solve_list_at(&mut solver, 4760, 800, &near).0, "the same frame again");
    let (wakes, jumped) = solve_list_at(&mut solver, 1000, 800, &sent);
    assert!(wakes, "a jump of the thumb");
    assert_eq!(jumped[0].anchor_id, 0);
    write(&mut solver, list([3900, 2000]), 99..130);
    assert!(
        !solve_list_at(&mut solver, 4400, 800, &sent).0,
        "a new range with no scroll"
    );
    write(&mut solver, list([4000, 0]), 100..130);
    let (_, sent) = solve_list_at(&mut solver, 4300, 800, &[]);
    assert!(!solve_list_at(&mut solver, 4900, 800, &sent).0, "the end of the list");
    write(&mut solver, list([4000, 2000]).watch_size_and_visibility(), 100..130);
    let (_, sent) = solve_list_at(&mut solver, 4300, 800, &[]);
    assert!(!solve_list_at(&mut solver, 4760, 800, &sent).0, "a watch of the size");
}

// Catches an `expand_h` child of a virtual list that takes the rows the list leaves out as free height.
#[test]
fn an_expand_h_child_of_a_virtual_list_takes_none_of_the_rows_it_leaves_out() {
    let solve_rows = |window: [u32; 2]| {
        let mut solver = LayoutSolver::new();
        capture_host_frame(&mut solver, |ui| {
            ui.container(Style::new().col(), |ui| {
                ui.container(virtual_box(), |ui| {
                    ui.container(virtual_list(window), |ui| {
                        ui.element(Style::new().w(400).expand_h());
                        for row in 0..5 {
                            ui.element(virtual_row(row, 40));
                        }
                    });
                });
            });
        });
        solve_scrolled(&mut solver, &ScrollStates::default(), &mut []);
        let list_y = solver.node_rect(find_element(&solver, VIRTUAL_LIST)).y;
        let read_y = |row: u32| {
            let index = find_element(&solver, item_id(VIRTUAL_ROW_ID_NAME, row));
            solver.node_rect(index).y - list_y
        };
        (0..5).map(read_y).collect::<Vec<i32>>()
    };
    let windowed = solve_rows([4000, 2000]).into_iter().map(|y| y - 4000);
    assert_eq!(windowed.collect::<Vec<i32>>(), solve_rows([0, 0]));
}

// Catches a virtual list as wide as its widest written row, so a new range with a wider row wakes the guest.
#[test]
fn a_new_range_with_a_wider_row_leaves_the_width_of_a_virtual_list() {
    let mut solver = LayoutSolver::new();
    let write = |solver: &mut LayoutSolver, row_w: u16| {
        capture_host_frame(solver, |ui| {
            ui.container(Style::new().col(), |ui| {
                ui.container(virtual_box(), |ui| {
                    ui.container(virtual_list([4000, 2000]), |ui| {
                        for row in 100..130 {
                            let id = item_id(VIRTUAL_ROW_ID_NAME, row);
                            ui.element(Style::new().w(row_w).h(40).id(id));
                        }
                    });
                });
            });
        });
    };
    let scrolls = ScrollStates::with_offset(VIRTUAL_BOX, VERTICAL, 4300);
    write(&mut solver, 200);
    solve_scrolled(&mut solver, &scrolls, &mut []);
    let mut sent = Vec::new();
    solver.build_watch_entries(&[], &mut sent);
    write(&mut solver, 300);
    solve_scrolled(&mut solver, &scrolls, &mut []);
    assert!(!solver.build_watch_entries(&sent, &mut Vec::new()));
}

pub(crate) fn find_anchor(solver: &LayoutSolver, id: u64) -> Anchor {
    let records = solver.scroll_containers();
    let at = records.iter().position(|record| record.id == id).unwrap();
    solver.scroll_anchors()[at]
}

#[rustfmt::skip]
pub(crate) struct VirtualGuest {
    pub(crate) count : u32,
    pub(crate) range : [u32; 2],
    row_h            : u16,
    is_in_page       : bool,
    sent             : Vec<WatchEntry>,
}

impl VirtualGuest {
    pub(crate) fn new(count: u32, row_h: u16) -> Self {
        Self {
            count,
            range: calculate_virtual_rows(None, [0; 2], count),
            row_h,
            is_in_page: false,
            sent: Vec::new(),
        }
    }

    pub(crate) fn in_page(self) -> Self {
        Self {
            is_in_page: true,
            ..self
        }
    }

    pub(crate) fn write(&self, solver: &mut LayoutSolver) {
        let [first, end] = self.range;
        let window = [first, self.count - end].map(|rows| rows * VIRTUAL_ROW_ESTIMATE);
        let list = virtual_list(window);
        capture_host_frame(solver, |ui| {
            if self.is_in_page {
                write_paged_virtual_list(ui, list, first..end, self.row_h);
            } else {
                write_virtual_list(ui, virtual_box(), list, first..end, self.row_h);
            }
        });
    }

    pub(crate) fn follow(&mut self, solver: &mut LayoutSolver) -> bool {
        let mut entries = Vec::new();
        if !solver.build_watch_entries(&self.sent, &mut entries) {
            return false;
        }
        let entry = entries.iter().find(|entry| entry.id == VIRTUAL_LIST);
        self.range = calculate_virtual_rows(entry, self.range, self.count);
        self.sent = entries;
        self.write(solver);
        true
    }
}

pub(crate) fn find_last_row_gap(solver: &LayoutSolver, count: u32) -> Option<i32> {
    let list = solver.node_rect(find_element(solver, VIRTUAL_LIST));
    let last = item_id(VIRTUAL_ROW_ID_NAME, count - 1);
    let index = (solver.elements().iter()).position(|element| element.id == last)?;
    let row = solver.node_rect(index);
    Some(list.y + list.h - (row.y + row.h))
}

fn find_record(solver: &LayoutSolver, id: u64) -> ScrollContainer {
    (solver.scroll_containers().iter())
        .find(|record| record.id == id)
        .copied()
        .unwrap()
}

fn solve_scrolled(solver: &mut LayoutSolver, scrolls: &ScrollStates, prims: &mut [GpuPrimitive]) -> LayoutSolveResult {
    let viewport = ClipRect::from_viewport(0, 0, 800, 600);
    let fonts = &mut DeterministicFonts::default();
    solver.solve(viewport, scrolls, -1, -1, 0, None, None, fonts, prims)
}

fn write_nested_list(solver: &mut LayoutSolver) {
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().col().scroll_y(), |ui| {
        ui.element(Style::new().w(100).h(100));
        let list = Style::new().col().scroll_y().id(SCROLLED_LIST).w(300).h(300);
        ui.container(list, |ui| {
            let text = Style::new().w(300).h(60).scroll_y().id(OTHER_SCROLLED_LIST);
            ui.text(text.font_size(16).text_color(HOST_TEXT_COLOR), &"line\n".repeat(20));
            for _ in 0..NESTED_ROWS {
                ui.element(Style::new().w(300).h(40));
            }
            ui.element(Style::new().overlay().w(10).h(10));
        });
        ui.element(Style::new().w(100).h(2000));
    });
}

fn write_sectioned_list(ui: &mut Ui<&mut LayoutSolver>) {
    ui.container(Style::new().col().w(400), |ui| {
        let list = Style::new().col().w(400).h(300).scroll_y();
        ui.container(list.id(STICKY_LIST), |ui| {
            ui.element(Style::new().w(400).h(20).sticky_y().id(TOP_BAR));
            for section in 0..3 {
                ui.container(Style::new().col().w(400), |ui| {
                    let header = Style::new().col().w(400).h(30).sticky_y().offset(0, 20);
                    ui.container(header.id(item_id(SECTION_HEADER_ID_NAME, section)), |ui| {
                        if section == 0 {
                            ui.element(Style::new().w(10).h(10).id(HEADER_MARK));
                        }
                    });
                    for _ in 0..5 {
                        ui.element(Style::new().w(400).h(40));
                    }
                });
            }
        });
    });
}

fn write_sticky_page(solver: &mut LayoutSolver, has_modal: bool) {
    let mut ui = solver.begin_host_frame(0);
    let filled = |w: u16, h: u16| Style::new().w(w).h(h).bg(HOST_ROOT_BG);
    ui.container(Style::new().col().scroll_y().id(STICKY_PAGE), |ui| {
        ui.element(filled(800, 40).sticky_y().id(STICKY_BAR));
        ui.container(filled(200, 100).col(), |ui| {
            ui.element(filled(20, 20).overlay().id(BADGE));
        });
        let map = Style::new().col().w(300).h(200).scroll_x().scroll_y();
        ui.container(map.id(MAP), |ui| {
            ui.container(Style::new().row().sticky_y(), |ui| {
                ui.element(filled(50, 20).sticky_xy().id(MAP_CORNER));
                for column in 0..6 {
                    ui.element(filled(50, 20).id(item_id(MAP_HEAD_CELL_ID_NAME, column)));
                }
            });
            for line in 0..10 {
                ui.container(Style::new().row(), |ui| {
                    ui.element(filled(50, 20).sticky_x().id(item_id(MAP_LABEL_ID_NAME, line)));
                    for column in 0..6 {
                        ui.element(filled(50, 20).id(item_id(MAP_CELL_ID_NAME, line * 6 + column)));
                    }
                });
            }
        });
        let list = Style::new().col().w(300).h(100).scroll_y();
        ui.container(list.border(LIST_BORDER, 2).id(HEADED_LIST), |ui| {
            ui.element(filled(300, 30).sticky_y().id(LIST_HEAD));
            for line in 0..10 {
                ui.element(filled(300, 30).id(item_id(LIST_ROW_ID_NAME, line)));
            }
        });
        ui.element(Style::new().w(800).h(1000));
        if has_modal {
            ui.element(filled(800, 600).overlay().id(BACKDROP));
        }
    });
}

fn write_anchor_lists(ui: &mut Ui<&mut LayoutSolver>) {
    let list = Style::new().col().w(400).h(100).scroll_y();
    let row = |h: u16| Style::new().w(300).h(h);
    ui.container(Style::new().col(), |ui| {
        ui.container(list.pad(10).watch_scroll().id(FLAT_LIST), |ui| {
            ui.element(row(20).id(item_id(FLAT_ITEM_ID_NAME, 0)));
            ui.element(row(20).shadow(8).id(item_id(FLAT_ITEM_ID_NAME, 1)));
            ui.element(Style::new().w(50).h(10).overlay().id(ANCHOR_OVERLAY));
            ui.element(Style::new().w(0).h(20).shadow(4).id(EMPTY_BOX));
            for item in 2..10 {
                ui.element(row(20).id(item_id(FLAT_ITEM_ID_NAME, item)));
            }
        });
        ui.container(list.id(BLOCK_LIST), |ui| {
            ui.container(Style::new().col(), |ui| {
                for item in 0..5 {
                    ui.element(row(20).id(item_id(BLOCK_ITEM_ID_NAME, item)));
                }
            });
            ui.container(Style::new().col().id(BLOCK_WITH_ID), |ui| {
                for _ in 0..5 {
                    ui.element(row(20));
                }
            });
            ui.element(row(100));
        });
        ui.container(list.id(SPACED_LIST), |ui| {
            ui.element(row(20).id(item_id(SPACED_ITEM_ID_NAME, 0)));
            ui.element(row(20));
            for item in 1..10 {
                ui.element(row(20).id(item_id(SPACED_ITEM_ID_NAME, item)));
            }
        });
        ui.container(list.id(NESTING_LIST), |ui| {
            ui.element(row(20).id(item_id(NESTING_ITEM_ID_NAME, 0)));
            let inner = Style::new().col().w(400).h(60).scroll_y();
            ui.container(inner.id(INNER_LIST), |ui| {
                for item in 0..10 {
                    ui.element(row(20).id(item_id(INNER_ITEM_ID_NAME, item)));
                }
            });
            let sideways = Style::new().row().w(400).h(40).scroll_x();
            ui.container(sideways.id(SIDEWAYS_ROW), |ui| {
                for cell in 0..2 {
                    let cell_style = Style::new().w(300).h(40);
                    ui.element(cell_style.id(item_id(SIDEWAYS_CELL_ID_NAME, cell)));
                }
            });
            for item in 1..10 {
                ui.element(row(20).id(item_id(NESTING_ITEM_ID_NAME, item)));
            }
        });
    });
}

// A page with the list `SCROLLED_LIST` of 400 by 300 px below a box of 100 px, with `rows` rows of 40 px and the text input
// `FIELD` of 30 px after the third row
fn write_kept_anchor_page(solver: &mut LayoutSolver, list: Style, rows: u32) {
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().col().scroll_y().id(KEPT_PAGE), |ui| {
        ui.element(Style::new().w(100).h(100));
        ui.container(list.col().w(400).h(300).id(SCROLLED_LIST), |ui| {
            for item in 0..rows {
                if item == 3 {
                    ui.text_field_copy(Style::new().w(300).h(30).id(FIELD), "field");
                }
                ui.element(Style::new().w(400).h(40).id(item_id(KEPT_ROW_ID_NAME, item)));
            }
        });
        ui.element(Style::new().w(100).h(2000));
    });
}

// The requests a frame on screen and a hidden frame read from `sqes` written at `table_at` and named with `count`
fn read_sqe_table(arena: &mut TestArena, table_at: u32, sqes: &[Sqe], count: u16) -> [ReadRequests; 2] {
    let root = UiElement {
        parent_index: u32::MAX,
        ..Default::default()
    };
    arena.capture(&mut LayoutSolver::new(), &[root], 0).unwrap();
    let table = table_at as usize;
    let written = bytemuck::cast_slice::<Sqe, u8>(sqes);
    arena.as_bytes_mut()[table..table + written.len()].copy_from_slice(written);
    let context = arena.layout.frame_arena_offset as usize;
    let fields: [(usize, &[u8]); 2] = [
        (offset_of!(FrameContext, sqe_offset), &table_at.to_le_bytes()),
        (offset_of!(FrameContext, sqe_count), &count.to_le_bytes()),
    ];
    for (offset, value) in fields {
        arena.as_bytes_mut()[context + offset..context + offset + value.len()].copy_from_slice(value);
    }
    let collect = |list: &mut SqeList| {
        (list.iter_mut())
            .map(|entry| (entry.sqe, [entry.path, entry.meta, entry.body].concat()))
            .collect::<Vec<_>>()
    };
    let mut shown = SqeList::default();
    let shown_read = CapturedFrame::default()
        .capture_and_validate_pass0(&arena.view(), [0, 0], &mut EncodedImages::default(), &mut shown)
        .map(|()| collect(&mut shown));
    let mut hidden = SqeList::default();
    let hidden_read =
        capture_header_output(&arena.view(), [0, 0], &mut String::new(), &mut hidden).map(|_| collect(&mut hidden));
    for (read, list) in [(&shown_read, &shown), (&hidden_read, &hidden)] {
        assert!(read.is_ok() || list.is_empty(), "a refused list must be cleared");
    }
    [shown_read, hidden_read]
}

fn write_target_page(solver: &mut LayoutSolver, rows: u32, has_late: bool) {
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().col().scroll_y().id(TARGET_PAGE), |ui| {
        ui.element(Style::new().w(800).h(40).sticky_y().id(TARGET_BAR));
        ui.element(Style::new().w(100).h(100));
        let list = Style::new().col().w(400).h(300).scroll_y();
        ui.container(list.id(TARGET_LIST), |ui| {
            for row in 0..rows {
                ui.element(Style::new().w(400).h(40).id(item_id(TARGET_ROW_ID_NAME, row)));
            }
        });
        let strip = Style::new().row().w(400).h(40).scroll_x();
        ui.container(strip.id(TARGET_STRIP), |ui| {
            for cell in 0..2 {
                ui.element(Style::new().w(300).h(40).id(item_id(TARGET_CELL_ID_NAME, cell)));
            }
        });
        if has_late {
            ui.element(Style::new().w(100).h(20).id(LATE_TARGET));
        }
        ui.element(Style::new().w(100).h(2000));
    });
}

fn write_two_axis_list(solver: &mut LayoutSolver, lead_rows: u32) {
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().col(), |ui| {
        let list = Style::new().col().w(400).h(300).scroll_x().scroll_y();
        ui.container(list.id(TWO_AXIS_LIST), |ui| {
            for row in 0..lead_rows {
                ui.element(Style::new().w(450).h(40).id(item_id(LEAD_ROW_ID_NAME, row)));
            }
            for row in 0..20 {
                ui.element(Style::new().w(450).h(40).id(item_id(TWO_AXIS_ROW_ID_NAME, row)));
            }
        });
    });
}

fn find_fragment_element(solver: &LayoutSolver, fragment: &str) -> Option<usize> {
    match ScrollTarget::from_fragment(fragment) {
        ScrollTarget::Fragment { plain, item, .. } => solver.find_element_by_ids(plain, item),
        _ => None,
    }
}

fn solve_and_keep(solver: &mut LayoutSolver, scrolls: &mut ScrollStates, focused_field: Option<FocusedField>) {
    let viewport = ClipRect::from_viewport(0, 0, 800, 600);
    let fonts = &mut DeterministicFonts::default();
    let solved = solver.solve_with_target(viewport, scrolls, -1, -1, 0, None, focused_field, fonts, &mut []);
    let find_max = |record: &ScrollContainer| solver.calculate_max_scroll(record);
    let (records, anchors) = (solver.scroll_containers(), solver.scroll_anchors());
    scrolls.keep_solved(records, anchors, solver.virtual_lists(), find_max, false);
    if let Some(outcome) = solved.target {
        scrolls.keep_target_outcome(&outcome);
    }
}

fn virtual_box() -> Style {
    let scroll_box = Style::new().w(400).h(VIRTUAL_LIST_H).col().scroll_y();
    scroll_box.id(VIRTUAL_BOX)
}

fn virtual_list(window: [u32; 2]) -> Style<Ext> {
    Style::new().virtual_list(window[0], window[1]).id(VIRTUAL_LIST)
}

fn virtual_row(row: u32, row_h: u16) -> Style {
    Style::new().w(400).h(row_h).id(item_id(VIRTUAL_ROW_ID_NAME, row))
}

fn write_virtual_list(
    ui: &mut Ui<&mut LayoutSolver>,
    scroll_box: Style,
    list: Style<Ext>,
    rows: Range<u32>,
    row_h: u16,
) {
    ui.container(Style::new().col(), |ui| {
        ui.container(scroll_box, |ui| {
            ui.container(list, |ui| {
                for row in rows {
                    ui.element(virtual_row(row, row_h));
                }
            });
        });
    });
}

fn write_paged_virtual_list(ui: &mut Ui<&mut LayoutSolver>, list: Style<Ext>, rows: Range<u32>, row_h: u16) {
    ui.container(Style::new().col().scroll_y().id(VIRTUAL_PAGE), |ui| {
        ui.container(Style::new().col(), |ui| {
            ui.element(Style::new().w(400).h(50).sticky_y().id(VIRTUAL_HEAD));
            ui.container(list, |ui| {
                for row in rows {
                    ui.element(virtual_row(row, row_h));
                }
            });
        });
    });
}

fn calculate_virtual_rows(entry: Option<&WatchEntry>, [first, end]: [u32; 2], count: u32) -> [u32; 2] {
    let Some(entry) = entry else {
        let rows = (2 * u32::from(VIRTUAL_LIST_H)).div_ceil(VIRTUAL_ROW_ESTIMATE);
        return [0, rows.min(count)];
    };
    let written = end.saturating_sub(first);
    let row_h = (entry.rendered_height.checked_div(written)).map_or(VIRTUAL_ROW_ESTIMATE, |h| h.max(1));
    let anchor = item_index(entry.anchor_id, VIRTUAL_ROW_ID_NAME).filter(|&row| row < count);
    let (anchor, anchor_offset) = match anchor {
        Some(row) => (row, i64::from(entry.anchor_offset)),
        None => {
            let scroll_y = entry.scroll_y.max(0) as u32;
            let row = (scroll_y / VIRTUAL_ROW_ESTIMATE).min(count - 1);
            let top = i64::from(row * VIRTUAL_ROW_ESTIMATE);
            (row, top - i64::from(scroll_y))
        }
    };
    let h = i64::from(entry.height);
    let above = (h + anchor_offset).max(0) as u32;
    let below = (2 * h - anchor_offset).max(h) as u32;
    let first = anchor.saturating_sub(above.div_ceil(row_h));
    let end = anchor.saturating_add(below.div_ceil(row_h).max(1));
    [first, end.min(count)]
}

fn settle_virtual_list(solver: &mut LayoutSolver, scrolls: &mut ScrollStates, guest: &mut VirtualGuest) {
    for _ in 0..VIRTUAL_SETTLE_FRAMES {
        solve_and_keep(solver, scrolls, None);
        if !guest.follow(solver) {
            return;
        }
    }
    panic!("the guest of the virtual list settles");
}

fn write_card_rows(solver: &mut LayoutSolver, spark: impl IntoStyle) {
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().col().scroll_y(), |ui| {
        let spark = spark.into_style(ui);
        let row = Style::new().row().expand_w().pad(8).gap(8).bg(HOST_ROOT_BG);
        let title = Style::new().font_size(14).text_color(HOST_TEXT_COLOR);
        let action = Style::new().w(80).h(24).bg(HOST_ROOT_BG);
        for _ in 0..CARD_ROWS {
            ui.container(row, |ui| {
                ui.text(title, "Requests per second");
                ui.element(spark);
                ui.element(action);
            });
        }
    });
}

fn measure_card_rows(cards: &str, spark: impl IntoStyle) {
    let mut solver = LayoutSolver::new();
    write_card_rows(&mut solver, spark);
    let elements = solver.elements().len() as u64;
    let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
    let top = ScrollStates::default();
    let mut solve = |solver: &mut LayoutSolver, view_w: i32| {
        let viewport = ClipRect::from_viewport(0, 0, view_w, 800);
        solver.solve(
            viewport,
            &top,
            -1,
            -1,
            0,
            None,
            None,
            &mut DeterministicFonts::default(),
            &mut prims,
        )
    };
    for (state, view_w) in [("wide", CARD_ROWS_WIDE_W), ("narrow", CARD_ROWS_NARROW_W)] {
        let name = format!("layout Passes 1..4, 10,000 {cards}, {state}");
        measure(&name, "element", || {
            for _ in 0..MEASURED_FRAMES {
                solver.clear_solve();
                solve(&mut solver, view_w);
            }
            MEASURED_FRAMES * elements
        });
        let name = format!("layout Passes 2..4, 10,000 {cards}, {state}, one pixel narrower");
        solve(&mut solver, view_w);
        measure(&name, "element", || {
            for frame in 0..MEASURED_FRAMES {
                solve(&mut solver, view_w - 1 + (frame % 2) as i32);
            }
            MEASURED_FRAMES * elements
        });
    }
    let name = format!("layout Passes 2..4, 10,000 {cards}, wide and narrow in turn");
    measure(&name, "element", || {
        for frame in 0..MEASURED_FRAMES {
            let view_w = if frame % 2 == 0 {
                CARD_ROWS_NARROW_W
            } else {
                CARD_ROWS_WIDE_W
            };
            solve(&mut solver, view_w);
        }
        MEASURED_FRAMES * elements
    });
}

#[test]
#[ignore]
fn measure_layout_solve_on_ten_thousand_card_rows() {
    measure_card_rows("card rows", Style::new().w(140).h(20).bg(HOST_ROOT_BG));
}

#[test]
#[ignore]
fn measure_layout_solve_on_ten_thousand_card_rows_with_an_expanding_or_a_weighted_part() {
    let spark = Style::new().h(20).bg(HOST_ROOT_BG);
    measure_card_rows("card rows with an expanding part", spark.expand_w());
    measure_card_rows("card rows with a weighted part", spark.grow_w(2));
}

#[test]
#[ignore]
fn measure_layout_solve_on_ten_thousand_card_rows_with_an_optional_part() {
    measure_card_rows(
        "card rows with an optional part",
        Style::new().w(140).h(20).bg(HOST_ROOT_BG).optional(),
    );
}

fn assert_resized_solve_matches_a_new_solver(write: impl Fn(&mut LayoutSolver), earlier_widths: &[i32], view_w: i32) {
    let mut kept = LayoutSolver::new();
    write(&mut kept);
    for &width in earlier_widths {
        solve_at(&mut kept, width, 0);
    }
    let solve = |solver: &mut LayoutSolver, [pointer_x, pointer_y]: [i32; 2], prims: &mut [GpuPrimitive]| {
        let viewport = ClipRect::from_viewport(0, 0, view_w, 300);
        let fonts = &mut DeterministicFonts::default();
        let scrolls = ScrollStates::default();
        solver.solve(viewport, &scrolls, pointer_x, pointer_y, 0, None, None, fonts, prims)
    };
    assert_solves_like_a_new_solver(&mut kept, &write, PRIMITIVE_CAPACITY, [-1, -1], solve);
}

fn write_toolbar(solver: &mut LayoutSolver) {
    let mut ui = solver.begin_host_frame(0);
    let cell = Style::new().h(16).bg(HOST_ROOT_BG);
    ui.container(Style::new().row().gap(8), |ui| {
        ui.element(cell.w(100));
        ui.element(Style::new().expand_w());
        for label_w in [40, 70] {
            ui.container(Style::new().row().pad(8).gap(6), |ui| {
                ui.element(cell.w(16));
                ui.element(cell.w(label_w).optional());
            });
        }
    });
}

// Catches a row in deficit that keeps an optional label, hands the room it frees to another child than its spacer, or keeps
// the boxes of the narrow solve once it widens again
#[test]
fn a_toolbar_one_pixel_too_narrow_drops_every_label_and_hands_the_room_to_its_spacer() {
    let mut solver = LayoutSolver::new();
    write_toolbar(&mut solver);
    solve_at(&mut solver, 310, 0);
    let widths = |solver: &LayoutSolver| [2, 3, 5, 6, 8].map(|index| solver.node_rect(index).w);
    assert_eq!(widths(&solver), [0, 78, 40, 108, 70]);
    solve_at(&mut solver, 309, 0);
    assert_eq!(widths(&solver), [121, 32, 0, 32, 0]);
    assert_eq!(solver.node_rect(3).x, 237);
    assert_eq!(solver.node_rect(6).x, 277);
    assert!(solver.node_clip(5).is_empty() && solver.node_clip(8).is_empty());
    assert_resized_solve_matches_a_new_solver(write_toolbar, &[400, 309, 150, 309], 400);
}

fn write_optional_card(solver: &mut LayoutSolver) {
    let mut ui = solver.begin_host_frame(0);
    let cell = Style::new().h(16).bg(HOST_ROOT_BG);
    ui.container(Style::new().col(), |ui| {
        ui.container(Style::new().row_or_col().gap(8), |ui| {
            ui.element(cell.w(180));
            ui.element(cell.w(140).optional());
            ui.element(cell.w(80));
        });
    });
}

// Catches a stack that goes to a column while hiding its optional child fits it in a row, or that shows the child again once
// it is a column
#[test]
fn a_stack_drops_its_optional_child_before_it_stacks() {
    let mut solver = LayoutSolver::new();
    write_optional_card(&mut solver);
    solve_at(&mut solver, 500, 0);
    assert_eq!(solver.node_rect(4).x, 336);
    assert!(!solver.node_clip(3).is_empty());
    solve_at(&mut solver, 320, 0);
    let action = solver.node_rect(4);
    assert_eq!([action.x, action.y], [188, 0]);
    assert!(solver.node_clip(3).is_empty());
    assert_eq!(solver.node_rect(1).h, 16);
    solve_at(&mut solver, 220, 0);
    let action = solver.node_rect(4);
    assert_eq!([action.x, action.y], [0, 24]);
    assert!(solver.node_clip(3).is_empty());
    assert_eq!(solver.node_rect(1).h, 40);
    assert_resized_solve_matches_a_new_solver(write_optional_card, &[500, 320, 220, 320], 500);
}

fn write_blocked_toolbar(solver: &mut LayoutSolver) {
    let mut ui = solver.begin_host_frame(0);
    let cell = Style::new().h(16).bg(HOST_ROOT_BG);
    ui.container(Style::new().row(), |ui| {
        ui.container(Style::new().col(), |ui| {
            ui.element(cell.w(400));
            ui.container(Style::new().row(), |ui| {
                ui.element(cell.w(16));
                ui.element(cell.w(100).optional());
            });
        });
        ui.element(cell.w(300));
    });
}

// Catches a compaction that hides an optional part of a column whose width another child sets, where hiding it
// does not free any width
#[test]
fn a_column_as_wide_as_another_child_keeps_the_optional_parts_inside_it() {
    let mut solver = LayoutSolver::new();
    write_blocked_toolbar(&mut solver);
    solve_at(&mut solver, 650, 0);
    assert_eq!(solver.node_rect(5).w, 100);
    assert!(!solver.node_clip(5).is_empty());
    assert_eq!(solver.node_rect(3).w, 116);
    assert_resized_solve_matches_a_new_solver(write_blocked_toolbar, &[650, 100], 800);
}

fn write_ribbon(solver: &mut LayoutSolver) {
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().row(), |ui| {
        for _ in 0..2 {
            ui.container(Style::new().col().pad(4), |ui| {
                ui.element(Style::new().w(24).h(24).bg(HOST_ROOT_BG));
                ui.element(Style::new().w(60).h(12).bg(HOST_ROOT_BG).optional());
            });
        }
        ui.element(Style::new().w(200).h(16).bg(HOST_ROOT_BG));
    });
}

// Catches a hidden label that still counts in the height of its column or in the width its row hands to the siblings
#[test]
fn a_column_button_loses_the_width_and_the_height_of_its_optional_label() {
    let mut solver = LayoutSolver::new();
    write_ribbon(&mut solver);
    solve_at(&mut solver, 400, 0);
    let button = solver.node_rect(1);
    assert_eq!([button.w, button.h], [68, 44]);
    solve_at(&mut solver, 300, 0);
    let button = solver.node_rect(1);
    assert_eq!([button.w, button.h], [32, 32]);
    assert_eq!(solver.node_rect(4).x, 32);
    assert_resized_solve_matches_a_new_solver(write_ribbon, &[300, 90, 300], 400);
}

fn write_nested_rows(solver: &mut LayoutSolver, levels: usize, is_blocked: bool) {
    solver.clear();
    let mut sink = &mut *solver;
    let mut parent = u32::MAX;
    for _ in 0..levels {
        let row = sink.frame.elements.len() as u32;
        sink.write_element(UiElement {
            parent_index: parent,
            layout_flags: CONTAINER_ROW,
            ..UiElement::default()
        });
        let mut text = UiElement {
            parent_index: row,
            font_size: 14 | FONT_ELLIPSIS,
            text_color: HOST_TEXT_COLOR,
            ..UiElement::default()
        };
        sink.borrow_text(&mut text, "shrinkable");
        sink.write_element(text);
        parent = row;
        if is_blocked {
            let column = sink.frame.elements.len() as u32;
            sink.write_element(UiElement {
                parent_index: row,
                layout_flags: CONTAINER_COL,
                ..UiElement::default()
            });
            sink.write_element(UiElement {
                parent_index: column,
                width: 400,
                height: 4,
                ..UiElement::default()
            });
            parent = column;
        }
    }
    sink.write_element(UiElement {
        parent_index: parent,
        layout_flags: LAYOUT_OPTIONAL,
        width: 50,
        height: 10,
        ..UiElement::default()
    });
}

// Catches an undo list that gives a chain of rows in deficit back in the wrong order, or a column that stops the walk too
// late, so a resize gives other boxes than a fresh solve
#[test]
fn a_chain_of_rows_in_deficit_widens_back_to_the_boxes_of_a_fresh_solve() {
    for is_blocked in [false, true] {
        let write = |solver: &mut LayoutSolver| write_nested_rows(solver, 200, is_blocked);
        let mut solver = LayoutSolver::new();
        write(&mut solver);
        solve_at(&mut solver, 2000, 0);
        let leaf = solver.count_solved_nodes() - 1;
        assert_eq!(solver.node_rect(leaf).w == 0, !is_blocked);
        assert_resized_solve_matches_a_new_solver(write, &[2000, 1999, 500, 40_000, 3000], 100_000);
    }
}

fn measure_chain(elements: usize, is_blocked: bool) {
    let levels = elements / if is_blocked { 4 } else { 2 };
    let mut solver = LayoutSolver::new();
    write_nested_rows(&mut solver, levels, is_blocked);
    let elements = solver.elements().len() as u64;
    solve_at(&mut solver, 2000, 0);
    let kind = if is_blocked { "blocked " } else { "" };
    let name = format!("layout Passes 2..4, {kind}chain of rows in deficit, {elements} elements");
    let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
    let top = ScrollStates::default();
    measure(&name, "element", || {
        for frame in 0..MEASURED_CHAIN_FRAMES {
            let viewport = ClipRect::from_viewport(0, 0, 1999 + frame as i32 % 2, 800);
            solver.solve(
                viewport,
                &top,
                -1,
                -1,
                0,
                None,
                None,
                &mut DeterministicFonts::default(),
                &mut prims,
            );
        }
        MEASURED_CHAIN_FRAMES * elements
    });
}

#[test]
#[ignore]
fn measure_layout_solve_on_a_chain_of_rows_in_deficit() {
    for is_blocked in [false, true] {
        measure_chain(10_000, is_blocked);
        measure_chain(100_000, is_blocked);
    }
}

// Catches LAYOUT_OPTIONAL on a placed element, an expanding one, a share or a virtual list, whose width does not come from
// its content, so hiding it does not give the row any width back
#[test]
fn pass0_refuses_an_optional_placed_expanding_shared_or_virtual_element() {
    let mut arena = TestArena::new();
    let mut solver = LayoutSolver::new();
    let optional = |layout_flags: u32| UiElement {
        parent_index: 0,
        layout_flags: layout_flags | LAYOUT_OPTIONAL,
        width: 40,
        ..UiElement::default()
    };
    for flags in [
        OVERLAY,
        STICKY_BITS,
        PLACEMENT_TOP_LAYER << PLACEMENT_SHIFT,
        PLACEMENT_TOP_LAYER_HOVER << PLACEMENT_SHIFT,
        LAYOUT_EXPAND_W,
        LAYOUT_WIDTH_PERMILLE,
    ] {
        let row = UiElement {
            layout_flags: CONTAINER_ROW,
            ..build_column_root()
        };
        assert_eq!(
            arena.capture(&mut solver, &[row, optional(flags)], 0),
            Err(LayoutError::UnsupportedLayoutFlags {
                index: 1,
                flags: flags | LAYOUT_OPTIONAL,
            }),
            "{flags:#x}"
        );
    }
    let frame_bytes_used = arena.write_ext_table(&[EXT_VIRTUAL_LIST, 0, 0]);
    let list = UiElement {
        id: VIRTUAL_LIST,
        ext_index: 1,
        ..optional(0)
    };
    assert_eq!(
        arena.capture(&mut solver, &[build_column_root(), list], frame_bytes_used),
        Err(LayoutError::UnsupportedLayoutFlags {
            index: 1,
            flags: LAYOUT_OPTIONAL,
        })
    );
}

// Catches DevTools that loses the bit the guest wrote, or that shows it on a descendant the compaction hid with it, at 100 %
// where the working copy carries the hidden bit and at 125 % where the logical copy does not
#[test]
fn the_written_element_shows_the_optional_bit_where_the_guest_set_it() {
    for scale_permille in [DEFAULT_SCALE_PERMILLE, 1250] {
        let mut solver = LayoutSolver::new();
        solver.set_scale(scale_permille);
        write_hidden_parts(&mut solver);
        solve_at(&mut solver, 240, 0);
        assert!(solver.node_clip(3).is_empty());
        let flags = [2, 3].map(|index| solver.restore_written_element(index).layout_flags & LAYOUT_OPTIONAL);
        assert_eq!(flags, [LAYOUT_OPTIONAL, 0], "{scale_permille}");
    }
}

fn write_hidden_parts(solver: &mut LayoutSolver) {
    let cell = Style::new().h(16).bg(HOST_ROOT_BG);
    solver.begin_host_frame(0).row(Style::new().gap(8), |ui| {
        ui.element(cell.w(300));
        ui.container(Style::new().gap(4).optional(), |ui| {
            let button = ui.style_button(HIDDEN_BUTTON, Variant::Secondary);
            ui.text(button, "Go");
            ui.popover(HIDDEN_POPOVER, |ui| ui.label("Popover"));
            ui.container(Style::new().id(HIDDEN_MODAL), |ui| {
                let button = ui.style_button(MODAL_BUTTON, Variant::Secondary);
                ui.text(button, "Ok");
            });
            let pane = Style::new().w(60).h(40).scroll_y().id(HIDDEN_PANE);
            ui.container(pane, |ui| ui.element(cell.w(40).h(200)));
            ui.element(cell.w(30).id(HIDDEN_WATCHED).watch_size_and_visibility());
            ui.element(cell.w(10).h(10).overlay());
            ui.element(cell.w(20).sticky_y());
        });
        let button = ui.style_button(VISIBLE_BUTTON, Variant::Secondary);
        ui.text(button, "Ok");
    });
    // nak-ui writes `A11Y_MODAL` only on the panel of a `modal` in the top layer, and a guest writes it on any element
    let modal = find_element(solver, HIDDEN_MODAL);
    solver.frame.elements[modal].0.a11y_flags |= A11Y_MODAL;
}

// Catches a hidden element that keeps the focus, a hidden modal that keeps the focus inside it, a scroll, a watch that changes
// with every resize, or a placed descendant, a top layer or a sticky element that still draws, as under `display: none`
#[test]
fn a_hidden_subtree_does_not_take_the_focus_a_scroll_or_a_watch_or_draw_its_layers() {
    let mut solver = LayoutSolver::new();
    write_hidden_parts(&mut solver);
    let watched = (solver.elements().iter())
        .position(|element| element.id == HIDDEN_WATCHED)
        .unwrap();
    let read_watch = |solver: &LayoutSolver| solver.build_watch_entry(watched, solver.place_key.unwrap());
    let visible = find_element(&solver, VISIBLE_BUTTON);
    solve_at(&mut solver, 700, 0);
    assert_eq!(solver.find_next_focus(0, false), Some(MODAL_BUTTON));
    assert_ne!(read_watch(&solver).width, 0);
    for view_w in [250, 240] {
        solve_at(&mut solver, view_w, 0);
        assert_eq!(solver.find_next_focus(0, false), Some(VISIBLE_BUTTON));
        assert!(solver.is_hidden_id(HIDDEN_BUTTON));
        let pane = solver.scroll_containers()[0];
        assert_eq!(solver.calculate_max_scroll(&pane), [0, 0]);
        let hidden = WatchEntry {
            id: HIDDEN_WATCHED,
            ..WatchEntry::default()
        };
        assert_eq!(read_watch(&solver), hidden);
        for index in 3..visible {
            let rect = solver.node_rect(index);
            assert!(
                solver.node_clip(index).is_empty() && [rect.w, rect.h] == [0, 0],
                "{index}"
            );
        }
    }
    assert_resized_solve_matches_a_new_solver(write_hidden_parts, &[700, 250, 240], 700);
}

fn write_tracked_toolbar(solver: &mut LayoutSolver) {
    let mut ui = solver.begin_host_frame(0);
    let cell = Style::new().h(16).bg(HOST_ROOT_BG);
    let page = Style::new().expand_w().cq_track(100, 600);
    ui.container(page, |ui| {
        ui.row(Style::new().gap(8), |ui| {
            ui.element(cell.w(200));
            ui.row(Style::new().gap(6), |ui| {
                ui.element(Style::new().h(16).cq_w(40, 120).bg(HOST_ROOT_BG));
                ui.element(cell.w(30));
                ui.element(cell.w(80).optional());
            });
            ui.element(cell.w(60).optional());
        });
    });
}

// Catches a compaction that rebuilds the sums of a container whose child a track scales, which mixes the scaled widths of
// the solve before with the full ones the Pass 2 loop adds the growth to, so a resize gives other boxes than a fresh solve
#[test]
fn a_row_with_a_tracked_child_widens_and_narrows_to_the_boxes_of_a_fresh_solve() {
    for final_w in [330, 420, 900] {
        assert_resized_solve_matches_a_new_solver(write_tracked_toolbar, &[900, 330, 600, 420, 300], final_w);
    }
}

fn write_titled_status(solver: &mut LayoutSolver, actions_w: u16, has_outer_label: bool) {
    let cell = Style::new().h(16).bg(HOST_ROOT_BG);
    let title = Style::new().font_size(16).ellipsis().text_color(HOST_TEXT_COLOR);
    solver.begin_host_frame(0).row(Style::new(), |ui| {
        ui.row(Style::new(), |ui| {
            if has_outer_label {
                ui.element(cell.w(40).optional());
            }
            ui.container(Style::new().col(), |ui| {
                ui.text(title, "A title cut at its end");
                ui.row(Style::new(), |ui| {
                    ui.element(cell.w(16));
                    ui.element(cell.w(60).optional().id(STATUS_LABEL));
                });
            });
        });
        ui.element(cell.w(actions_w).id(STATUS_ACTIONS));
    });
}

// Catches a row that shrinks to the minimum widths with the label of a nested status line still shown and overflows, at one
// level and under a row the first walk compacted, and a label that hides while the shrink fits the row with it
#[test]
fn a_status_label_under_a_cut_title_hides_when_the_row_does_not_fit_at_the_minimum_widths() {
    for (actions_w, has_outer_label, is_hidden) in [
        (300, false, true),
        (300, true, true),
        (250, false, false),
        (250, true, false),
    ] {
        let write = |solver: &mut LayoutSolver| write_titled_status(solver, actions_w, has_outer_label);
        let mut solver = LayoutSolver::new();
        write(&mut solver);
        solve_at(&mut solver, 350, 0);
        let label = find_element(&solver, STATUS_LABEL);
        let actions = solver.node_rect(find_element(&solver, STATUS_ACTIONS));
        let case = format!("{actions_w} {has_outer_label}");
        assert_eq!(solver.node_clip(label).is_empty(), is_hidden, "{case}");
        assert_eq!(actions.x + actions.w, 350, "{case}");
        assert_resized_solve_matches_a_new_solver(write, &[900, 350, 600], 350);
    }
}

fn write_stacked_status(solver: &mut LayoutSolver, parent: Style, has_outer_label: bool) {
    let cell = Style::new().h(16).bg(HOST_ROOT_BG);
    let title = Style::new().font_size(16).ellipsis().text_color(HOST_TEXT_COLOR);
    solver.begin_host_frame(0).container(parent, |ui| {
        ui.row(Style::new(), |ui| {
            if has_outer_label {
                ui.element(cell.w(40).optional());
            }
            ui.container(Style::new().col(), |ui| {
                ui.text(title, "A title cut at its end");
                ui.row(Style::new(), |ui| {
                    ui.element(cell.w(16));
                    ui.element(cell.w(60).optional().id(STATUS_LABEL));
                });
            });
            ui.element(cell.w(300).id(STATUS_ACTIONS));
        });
        ui.element(cell.w(200));
    });
}

// Catches a row in a `row_or_col` that stacks, whose status label stays shown at the minimum widths because the walk of
// the stack rolled its column back first, so its actions run past the edge where the same row in a column fits
#[test]
fn a_status_label_hides_in_a_row_of_a_stacked_row_or_col() {
    for (name, parent) in [("col", Style::new().col()), ("row_or_col", Style::new().row_or_col())] {
        for has_outer_label in [false, true] {
            let write = |solver: &mut LayoutSolver| write_stacked_status(solver, parent, has_outer_label);
            let mut solver = LayoutSolver::new();
            write(&mut solver);
            solve_at(&mut solver, 350, 0);
            let label = find_element(&solver, STATUS_LABEL);
            let actions = solver.node_rect(find_element(&solver, STATUS_ACTIONS));
            let case = format!("{name} {has_outer_label}");
            assert!(solver.node_clip(label).is_empty(), "{case}");
            assert_eq!(actions.x + actions.w, 350, "{case}");
            assert_resized_solve_matches_a_new_solver(write, &[900, 350, 600], 350);
        }
    }
}

fn write_shared_row(solver: &mut LayoutSolver) {
    let mut ui = solver.begin_host_frame(0);
    let cell = Style::new().h(16).bg(HOST_ROOT_BG);
    ui.row(Style::new().expand_w().gap(8), |ui| {
        ui.element(cell.w_permille(300));
        ui.element(cell.expand_w().min_w(60));
        ui.element(cell.w(120).optional());
        ui.element(cell.w(100));
    });
}

// Catches a compaction of a row with a share and an expanding child that overwrites the width of the share, or that
// counts the gap of the hidden child, when the row fits after the compaction and when it stays in deficit
#[test]
fn a_row_with_a_share_and_an_expanding_child_compacts_to_the_boxes_of_a_fresh_solve() {
    let mut solver = LayoutSolver::new();
    write_shared_row(&mut solver);
    for view_w in [400, 200] {
        solve_at(&mut solver, view_w, 0);
        let [share, expanding, optional, fixed] = [1, 2, 3, 4].map(|index| solver.node_rect(index));
        assert_eq!(share.w, view_w * 300 / 1000);
        assert!(solver.node_clip(3).is_empty() && optional.w == 0);
        assert_eq!(expanding.x, share.x + share.w + 8);
        assert_eq!(fixed.x, expanding.x + expanding.w + 8);
        assert_resized_solve_matches_a_new_solver(write_shared_row, &[900, view_w, 700], view_w);
    }
}

// Catches a width weight on an element that does not expand on the width, a height weight on one that does not expand on
// the height, a refusal of a weight on an expanding element or on one whose `w_permille` keeps its share, and a refusal
// that names the weight of the other axis
#[test]
fn pass0_refuses_a_weight_on_an_element_that_does_not_expand_on_its_axis() {
    let mut solver = LayoutSolver::new();
    let w_weight = 2 << EXT_SIZING_W_WEIGHT_SHIFT;
    let h_weight = 3 << EXT_SIZING_H_WEIGHT_SHIFT;
    let width_refused = Some(ExtRefusal::WeightWithoutExpand {
        is_height: false,
        weight: 2,
    });
    let height_refused = Some(ExtRefusal::WeightWithoutExpand {
        is_height: true,
        weight: 3,
    });
    let cases = [
        (w_weight, 0, width_refused),
        (w_weight, LAYOUT_EXPAND_H, width_refused),
        (w_weight, LAYOUT_EXPAND_W, None),
        (w_weight, LAYOUT_EXPAND_W | LAYOUT_WIDTH_PERMILLE, None),
        (h_weight, LAYOUT_EXPAND_W, height_refused),
        (h_weight, LAYOUT_EXPAND_H, None),
    ];
    for (word, layout_flags, refusal) in cases {
        let mut arena = TestArena::new();
        let frame_bytes_used = arena.write_ext_table(&[EXT_SIZING, 0, 0, word, 0]);
        let child = UiElement {
            parent_index: 0,
            ext_index: 1,
            layout_flags,
            ..UiElement::default()
        };
        let captured = arena.capture(&mut solver, &[build_column_root(), child], frame_bytes_used);
        let expected = match refusal {
            None => Ok(()),
            Some(reason) => Err(LayoutError::InvalidElementExt { index: 1, reason }),
        };
        assert_eq!(captured.map(|_| ()), expected, "{word:#x} {layout_flags:#x}");
    }
}

fn write_weighted_row(solver: &mut LayoutSolver, parts: &[Style<Ext>]) {
    solver.begin_host_frame(0).row(Style::new().gap(10), |ui| {
        ui.element(Style::new().w(100).h(10).bg(HOST_ROOT_BG));
        for &part in parts {
            ui.element(part.h(10));
        }
    });
}

// Catches a row that shares its free width in equal parts beside weights, loses or misplaces the pixels left, passes the
// cap of a weighted child, gives its room to the others out of proportion, takes a residue past the room of a child near
// its cap, or divides by residues of 0 when every child sits at its cap
#[test]
fn a_row_shares_its_free_width_by_the_weights_of_its_children() {
    let grow = |weight: u8| Style::new().grow_w(weight);
    let rows = [
        (
            400,
            vec![grow(1), grow(2), grow(1)],
            vec![[110, 67], [187, 135], [332, 68]],
        ),
        (
            400,
            vec![grow(1), grow(2).max_w(80), grow(1)],
            vec![[110, 95], [215, 80], [305, 95]],
        ),
        (
            400,
            vec![grow(1), grow(2).max_w(80), grow(3)],
            vec![[110, 47], [167, 80], [257, 143]],
        ),
        (
            141,
            vec![grow(3).max_w(10), grow(3).max_w(100)],
            vec![[110, 9], [129, 12]],
        ),
        (
            400,
            vec![grow(2).max_w(50), grow(3).max_w(60)],
            vec![[110, 50], [170, 60]],
        ),
    ];
    for (view_w, parts, expected) in rows {
        let mut solver = LayoutSolver::new();
        write_weighted_row(&mut solver, &parts);
        solve_at(&mut solver, view_w, 0);
        let spans: Vec<[i32; 2]> = (2..2 + parts.len())
            .map(|index| {
                let rect = solver.node_rect(index);
                [rect.x, rect.w]
            })
            .collect();
        assert_eq!(spans, expected, "{view_w} {expected:?}");
    }
}

fn write_equal_shares(solver: &mut LayoutSolver, cap: u16, is_row: bool) {
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new(), |ui| {
        let parent = if is_row {
            Style::new().row().w(406)
        } else {
            Style::new().col().h(401)
        };
        let child = if is_row {
            Style::new().expand_w()
        } else {
            Style::new().expand_h()
        };
        ui.container(parent, |ui| {
            for index in 0..4 {
                match (index, is_row) {
                    (1, true) if cap > 0 => ui.element(child.max_w(cap)),
                    (1, false) if cap > 0 => ui.element(child.max_h(cap)),
                    _ => ui.element(child),
                }
            }
        });
    });
}

// Catches a cold share, the one for a child with a bound, that gives the pixels left to other children than the share of
// the loop does, on a row and on a column, with a bound past the free length and one below it that binds nothing
#[test]
fn a_bound_that_binds_nothing_leaves_the_equal_shares_of_a_row_and_a_column_as_they_were() {
    let read_spans = |solver: &LayoutSolver, is_row: bool| {
        (2..6)
            .map(|index| {
                let rect = solver.node_rect(index);
                if is_row { [rect.x, rect.w] } else { [rect.y, rect.h] }
            })
            .collect::<Vec<_>>()
    };
    for is_row in [true, false] {
        let mut solver = LayoutSolver::new();
        write_equal_shares(&mut solver, 0, is_row);
        solve_at(&mut solver, 1000, 0);
        let inline = read_spans(&solver, is_row);
        let expected = if is_row {
            [[0, 101], [101, 101], [202, 102], [304, 102]]
        } else {
            [[0, 100], [100, 100], [200, 100], [300, 101]]
        };
        assert_eq!(inline, expected);
        for cap in [1000, 300] {
            write_equal_shares(&mut solver, cap, is_row);
            solve_at(&mut solver, 1000, 0);
            assert_eq!(read_spans(&solver, is_row), inline, "{is_row} {cap}");
        }
    }
}

// Catches a row with no width that measures its weighted children as equal shares, so a child with a small weight gets
// less than its content, and an extra per weight rounded down, so a heavy child gets one pixel less than its content
#[test]
fn a_row_with_no_width_holds_the_content_of_every_weighted_child() {
    for (contents, expected) in [([60, 90], [240, 60, 180]), ([20, 100], [136, 34, 102])] {
        let mut solver = LayoutSolver::new();
        solver.begin_host_frame(0).row(Style::new(), |ui| {
            ui.row(Style::new(), |ui| {
                for (weight, content_w) in [1, 3].into_iter().zip(contents) {
                    let part = Style::new().grow_w(weight);
                    ui.container(part, |ui| ui.element(Style::new().w(content_w).h(10)));
                }
            });
        });
        solve_at(&mut solver, 1000, 0);
        let widths = [1, 2, 4].map(|index| solver.node_rect(index).w);
        assert_eq!(widths, expected);
    }
}

// Catches a compaction that hands the free width of a row out in equal parts beside weights, and a `w_permille` that loses
// its share to the weight beside it
#[test]
fn a_compacted_row_and_a_permille_child_keep_the_weights() {
    let mut solver = LayoutSolver::new();
    solver.begin_host_frame(0).row(Style::new(), |ui| {
        ui.element(Style::new().grow_w(1).h(10));
        ui.element(Style::new().grow_w(2).h(10));
        ui.element(Style::new().w(200).h(10).optional());
    });
    solve_at(&mut solver, 150, 0);
    let widths = [1, 2, 3].map(|index| solver.node_rect(index).w);
    assert_eq!(widths, [50, 100, 0]);
    solver.begin_host_frame(0).row(Style::new(), |ui| {
        ui.element(Style::new().w_permille(300).grow_w(2).h(10));
        ui.element(Style::new().grow_w(1).h(10));
    });
    solve_at(&mut solver, 400, 0);
    let widths = [1, 2].map(|index| solver.node_rect(index).w);
    assert_eq!(widths, [120, 280]);
}

// Catches a column that shares its free height in equal parts beside height weights
#[test]
fn a_column_shares_its_free_height_by_the_weights_of_its_children() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new(), |ui| {
        ui.container(Style::new().col().h(403), |ui| {
            ui.element(Style::new().grow_h(1));
            ui.element(Style::new().grow_h(3));
        });
    });
    solve_at(&mut solver, 1000, 0);
    let spans = [2, 3].map(|index| {
        let rect = solver.node_rect(index);
        [rect.y, rect.h]
    });
    assert_eq!(spans, [[0, 100], [100, 303]]);
}

// Catches a line of a wrapping row or of a stack that shares its free width in equal parts beside weights
#[test]
fn a_line_of_a_wrapping_row_and_of_a_stack_shares_its_free_width_by_the_weights() {
    for parent in [Style::new().row().wrap(), Style::new().row_or_col()] {
        let mut solver = LayoutSolver::new();
        let mut ui = solver.begin_host_frame(0);
        ui.container(Style::new(), |ui| {
            ui.container(parent.expand_w(), |ui| {
                ui.element(Style::new().grow_w(1).min_w(50).h(10));
                ui.element(Style::new().grow_w(2).min_w(50).h(10));
            });
        });
        solve_at(&mut solver, 300, 0);
        assert_eq!(collect_spans(&solver, 2..4), [[0, 0, 116], [116, 0, 184]]);
    }
}

// Catches a scale of the sizing block that drops the weights, so a row at 125 % shares its free width in equal parts
#[test]
fn a_weighted_row_keeps_its_proportions_at_another_scale() {
    let mut solver = LayoutSolver::new();
    solver.set_scale(1250);
    let parts = [Style::new().grow_w(1), Style::new().grow_w(2)];
    write_weighted_row(&mut solver, &parts);
    solve_at(&mut solver, 500, 0);
    let [first, middle] = [2, 3].map(|index| solver.node_rect(index).w);
    assert!((middle - 2 * first).abs() <= 2, "{first} {middle}");
}

fn write_card_grid(solver: &mut LayoutSolver, card: Style<Ext>) {
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new(), |ui| {
        let grid = Style::new().wrap_columns().expand_w().gap(10).line_gap(20);
        ui.container(grid, |ui| {
            for content_h in [20, 40, 30, 50, 10] {
                ui.container(card.expand_h(), |ui| ui.element(Style::new().w(40).h(content_h)));
            }
            ui.element(Style::new().expand_w().h(10));
            ui.element(Style::new().expand_w().max_w(300).h(10));
        });
    });
}

// Catches a row of columns whose cards keep their own widths, through the loop of Pass 2 or the cold width of a bounded
// child, stretch the cards of a short last line to the whole width as a wrapping row does, share a line by weights, cut a
// card at its `max_w`, break lines at another count, leave the cards of a line at their own heights, give a child without
// a basis less than a whole line or more than its `max_w`, or keep the boxes of another width after a resize
#[test]
fn a_row_of_columns_gives_every_card_one_width_and_its_line_one_height() {
    let cards = [
        Style::new().w(180).expand_w().to_ext(),
        Style::new().min_w(180).max_w(190).expand_w(),
        Style::new().min_w(180).grow_w(2),
    ];
    for card in cards {
        let write = |solver: &mut LayoutSolver| write_card_grid(solver, card);
        let mut solver = LayoutSolver::new();
        write(&mut solver);
        solve_at(&mut solver, 600, 0);
        let boxes: Vec<[i32; 4]> = [2, 4, 6, 8, 10, 12, 13]
            .into_iter()
            .map(|index| {
                let rect = solver.node_rect(index);
                [rect.x, rect.y, rect.w, rect.h]
            })
            .collect();
        let expected = [
            [0, 0, 193, 40],
            [203, 0, 193, 40],
            [406, 0, 193, 40],
            [0, 60, 193, 50],
            [203, 60, 193, 50],
            [0, 130, 600, 10],
            [0, 160, 300, 10],
        ];
        assert_eq!(boxes, expected);
        assert_eq!(solver.node_rect(1).h, 170);
        assert_resized_solve_matches_a_new_solver(write, &[600, 400, 900], 600);
    }
}

// Catches a row of columns that leaves `baseline_cross` out, so the texts of a line keep their tops apart from their
// baselines
#[test]
fn a_row_of_columns_lines_its_cards_up_on_their_first_baseline() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new(), |ui| {
        let grid = Style::new().wrap_columns().expand_w().baseline_cross().gap(10);
        ui.container(grid, |ui| {
            for px in [14, 28] {
                ui.text(Style::new().w(180).expand_w().font_size(px), "Card");
            }
        });
    });
    solve_at(&mut solver, 600, 0);
    let [small, large] = [2, 3].map(|index| solver.node_rect(index).y);
    assert_eq!(small - large, 11);
}

// Catches a row of columns that stops at the sixteen columns of a masonry, so the small tiles of a wide grid come out
// wider than their width, and a short last line that leaves the width of a column
#[test]
fn a_row_of_columns_holds_more_columns_than_a_masonry() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new(), |ui| {
        ui.container(Style::new().wrap_columns().expand_w().gap(8), |ui| {
            for _ in 0..30 {
                ui.element(Style::new().w(48).expand_w().h(10));
            }
        });
    });
    solve_at(&mut solver, 1200, 0);
    for tile in 0..30 {
        let rect = solver.node_rect(tile + 2);
        let expected = [(tile as i32 % 21) * 57, (tile as i32 / 21) * 18, 49];
        assert_eq!([rect.x, rect.y, rect.w], expected, "tile {tile}");
    }
}

// Catches a field of a page of the Host that the focus, the keys and the clipboard cannot find, a field that records
// another capacity, text or element, and any other element of the page recorded as a field
#[test]
fn a_host_field_records_a_text_input_with_its_capacity_text_and_index() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_page_frame(0);
    ui.container(Style::new().col(), |ui| {
        ui.text(Style::new(), "Header");
        let copy = ui.style_text_field(id("page.copy"));
        ui.text_field_copy(copy, "copied");
        let field = ui.style_text_field(FILTER);
        ui.host_text_field(field, "chat", 64, "Filter");
        let unnamed = ui.style_text_field(0);
        ui.host_text_field(unnamed, "", 64, "Unnamed");
    });
    let input = solver.find_text_input(FILTER).unwrap();
    assert_eq!(solver.elements()[input.index].id, FILTER);
    assert_eq!((input.capacity, solver.field_text(&input)), (64, "chat"));
    assert_eq!(solver.frame.text_inputs.len(), 1);
    let next = solver.elements()[input.index + 1];
    assert_ne!(
        next.parent_index, input.index as u32,
        "a field with a text does not hold a placeholder"
    );
}

// Catches a capped row whose status label stays shown at its minimum widths because the second walk of an outer row
// rolled the capped row back first, so the status line runs past the edge of the capped row
#[test]
fn a_status_label_hides_in_a_capped_row_that_an_outer_walk_rolled_back() {
    let write = |solver: &mut LayoutSolver| {
        let cell = Style::new().h(16).bg(HOST_ROOT_BG);
        let title = Style::new().font_size(16).ellipsis().text_color(HOST_TEXT_COLOR);
        solver.begin_host_frame(0).row(Style::new(), |ui| {
            ui.row(Style::new().min_w(160).max_w(160), |ui| {
                ui.container(Style::new().col(), |ui| {
                    ui.text(title, "A title cut at its end");
                    ui.row(Style::new(), |ui| {
                        ui.element(cell.w(16));
                        ui.element(cell.w(150).optional().id(STATUS_LABEL));
                    });
                });
            });
            ui.element(cell.w(300).id(STATUS_ACTIONS));
        });
    };
    let mut solver = LayoutSolver::new();
    write(&mut solver);
    solve_at(&mut solver, 350, 0);
    let label = find_element(&solver, STATUS_LABEL);
    assert!(solver.node_clip(label).is_empty());
    assert_resized_solve_matches_a_new_solver(write, &[900, 350, 600], 350);
}

#[test]
fn flow_offset_shifts_box_and_subtree_without_moving_siblings_or_double_offsetting_overlays() {
    const SHIFTED: u64 = id("flow_shifted");
    const CHILD: u64 = id("flow_child");
    const SIBLING: u64 = id("flow_sibling");
    const PERMILLE: u64 = id("flow_permille");
    const OVERLAY: u64 = id("flow_overlay");

    let write = |solver: &mut LayoutSolver| {
        solver.begin_host_frame(0).container(Style::new().col(), |ui| {
            ui.container(Style::new().w(100).h(40).offset(10, -4).id(SHIFTED), |ui| {
                ui.element(Style::new().w(20).h(10).id(CHILD));
            });
            ui.element(Style::new().w(100).h(30).id(SIBLING));
            ui.element(Style::new().w(80).h(40).offset_permille(500, -250).id(PERMILLE));
            ui.element(Style::new().overlay().w(20).h(20).offset(7, 9).id(OVERLAY));
        });
    };

    let mut solver = LayoutSolver::new();
    write(&mut solver);
    solve_at(&mut solver, 400, 300);

    let rect_of = |solver: &LayoutSolver, target: u64| {
        let n = solver.scratch[find_element(solver, target)];
        [n.x, n.y, n.w, n.h]
    };

    assert_eq!(rect_of(&solver, SHIFTED), [10, -4, 100, 40]);
    assert_eq!(rect_of(&solver, CHILD), [10, -4, 20, 10]);
    assert_eq!(rect_of(&solver, SIBLING), [0, 40, 100, 30]);
    assert_eq!(rect_of(&solver, PERMILLE), [40, 60, 80, 40]);
    assert_eq!(rect_of(&solver, OVERLAY), [7, 9, 20, 20]);
    assert_resized_solve_matches_a_new_solver(write, &[400, 250, 500], 300);

    let mut arena = TestArena::new();
    arena.write_ext_table(&[EXT_OFFSET, 10, 0]);
    let used = FRAME_ELEMENTS_OFFSET + 2 * size_of::<UiElement>() as u32;
    let bad_root = UiElement {
        parent_index: u32::MAX,
        ext_index: 1,
        ..Default::default()
    };
    let ok_root = UiElement {
        parent_index: u32::MAX,
        ..Default::default()
    };
    let ok_child = UiElement {
        parent_index: 0,
        ext_index: 1,
        ..Default::default()
    };
    assert_eq!(
        arena.capture(&mut solver, &[bad_root], used),
        Err(LayoutError::InvalidElementExt {
            index: 0,
            reason: ExtRefusal::RootOffset,
        })
    );
    assert_eq!(arena.capture(&mut solver, &[ok_root, ok_child], used), Ok(()));
    assert!(solver.frame.has_flow_offsets);
}

#[test]
fn flow_offset_subtree_is_skipped_by_scroll_anchoring_even_after_starting_to_move() {
    const LIST: u64 = id("shake_list");
    const ROW_0: u64 = id("shake_row_0");
    const ROW_1: u64 = id("shake_row_1");
    const ROW_2: u64 = id("shake_row_2");

    let write = |solver: &mut LayoutSolver, dy: i32| {
        solver
            .begin_host_frame(0)
            .container(Style::new().col().w(200).h(120).scroll_y().id(LIST), |ui| {
                ui.element(Style::new().w(180).h(40).id(ROW_0));
                let row1 = if dy == 0 {
                    Style::new().col().w(180).h(40).id(ROW_1).to_ext()
                } else {
                    Style::new().col().w(180).h(40).offset(0, dy).id(ROW_1)
                };
                ui.container(row1, |ui| {
                    ui.text_field_copy(Style::new().w(120).h(24).id(FIELD), "12");
                });
                ui.element(Style::new().w(180).h(40).id(ROW_2));
                for k in 0..8 {
                    ui.element(Style::new().w(180).h(40).id(item_id("shake_tail", k)));
                }
            });
    };

    let mut solver = LayoutSolver::new();
    let mut scrolls = ScrollStates::default();
    write(&mut solver, 0);
    solve_and_keep(&mut solver, &mut scrolls, None);
    assert!(scrolls.scroll_to(Scrollbar::vertical(LIST), 40));
    solve_and_keep(&mut solver, &mut scrolls, None);
    assert_eq!(find_anchor(&solver, LIST).id, ROW_1);

    write(&mut solver, 6);
    solve_and_keep(&mut solver, &mut scrolls, Some(FOCUS_AT_START));
    assert_eq!(scrolls.find_offset(LIST), [0, 40]);
    assert_eq!(find_anchor(&solver, LIST).id, ROW_2);
}

mod widgets;

// Solves `elements` in a 400 by 300 px View and returns every element rect and emitted primitive.
fn solve_captured(arena: &mut TestArena, elements: &[UiElement]) -> (Vec<[i32; 4]>, Vec<GpuPrimitive>) {
    let mut solver = LayoutSolver::new();
    arena.capture(&mut solver, elements, 0).unwrap();
    let (solved, mut prims) = solve_in_view_at(&mut solver, &ScrollStates::default());
    prims.truncate(solved.emitted_primitives);
    let rects = (0..elements.len()).map(|index| {
        let NodeRect { x, y, w, h } = solver.node_rect(index);
        [x, y, w, h]
    });
    (rects.collect(), prims)
}

// Catches a side writing to the vertical axis, losing to horizontal alignment, or being ignored by children, text, or
// paragraph lines in any container mode.
#[test]
fn a_side_takes_the_place_of_the_horizontal_alignment_in_every_container_mode() {
    const TEXT: &[u8] = b"some words that wrap over a few lines of their box";
    let mut arena = TestArena::new();
    let rodata = arena.layout.rodata_offset;
    arena.write_bytes(rodata, TEXT);
    for mode in CONTAINER_COL..=CONTAINER_TABLE {
        let [horizontal, vertical] = if matches!(mode, CONTAINER_COL | CONTAINER_TABLE) {
            [CROSS_ALIGN_SHIFT, MAIN_ALIGN_SHIFT]
        } else {
            [MAIN_ALIGN_SHIFT, CROSS_ALIGN_SHIFT]
        };
        for has_text in [false, true] {
            if has_text && mode == CONTAINER_TABLE {
                continue;
            }
            let mut solve = |align: u32, side: u8| {
                let holder = UiElement {
                    parent_index: 0,
                    layout_flags: mode | align << horizontal | ALIGN_CENTER << vertical | LAYOUT_TEXT_WRAP,
                    width: 200,
                    height: 200,
                    text_offset: rodata,
                    text_len: if has_text { TEXT.len() as u32 } else { 0 },
                    text_color: HOST_TEXT_COLOR,
                    dir_level_side: side,
                    ..UiElement::default()
                };
                let child = |width: u16| UiElement {
                    parent_index: 1,
                    width,
                    height: 20,
                    bg_color: HOST_ROOT_BG,
                    ..UiElement::default()
                };
                let children = if has_text && mode != CONTAINER_PARAGRAPH { 0 } else { 2 };
                let mut elements = vec![build_column_root(), holder];
                elements.extend([30, 50].into_iter().take(children).map(child));
                solve_captured(&mut arena, &elements)
            };
            let sides = [
                (ALIGN_SIDE_LEFT, solve(ALIGN_START, 0)),
                (ALIGN_SIDE_CENTER, solve(ALIGN_CENTER, 0)),
                (ALIGN_SIDE_RIGHT, solve(ALIGN_END, 0)),
            ];
            for align in [ALIGN_START, ALIGN_CENTER, ALIGN_END] {
                for (side, expected) in &sides {
                    assert!(
                        solve(align, *side) == *expected,
                        "mode {mode}, text {has_text}, {align}, side {side}"
                    );
                }
            }
            let [left, center, right] = sides.map(|(_, drawn)| drawn);
            assert!(
                left != center && center != right && left != right,
                "mode {mode}, text {has_text}"
            );
        }
    }
}

// Catches a direction, heading level, or new structural role changing element layout or emitted primitives, and Pass 0
// rejecting the highest direction, level and side together.
#[test]
fn directions_levels_and_roles_draw_the_frame_without_them() {
    const TEXT: &[u8] = b"words of a page";
    let mut arena = TestArena::new();
    let rodata = arena.layout.rodata_offset;
    arena.write_bytes(rodata, TEXT);
    let mut build = |dir_level_side: u8, role: u8| {
        let mark = UiElement {
            dir_level_side,
            role,
            ..UiElement::default()
        };
        let mut elements = vec![UiElement {
            parent_index: u32::MAX,
            ..mark
        }];
        for mode in [CONTAINER_COL, CONTAINER_ROW, CONTAINER_PARAGRAPH] {
            elements.push(UiElement {
                parent_index: 0,
                layout_flags: mode | CENTER_MAIN,
                width: 300,
                text_offset: rodata,
                text_len: TEXT.len() as u32,
                text_color: HOST_TEXT_COLOR,
                ..mark
            });
        }
        solve_captured(&mut arena, &elements)
    };
    let plain = build(0, 0);
    assert!(!plain.1.is_empty());
    for direction in [DIR_LTR, DIR_AUTO] {
        for level in 0..=MAX_HEADING_LEVEL {
            assert!(build(direction | level << HEADING_LEVEL_SHIFT, ROLE_HEADING) == plain);
        }
    }
    for role in ROLE_TABLE..=MAX_ROLE {
        assert!(build(0, role) == plain);
    }
    let center = build(ALIGN_SIDE_CENTER, 0);
    assert!(center != plain);
    let highest = DIR_AUTO | MAX_HEADING_LEVEL << HEADING_LEVEL_SHIFT | ALIGN_SIDE_CENTER;
    assert!(build(highest, ROLE_HEADING) == center);
}

// Catches a Host page scroll container whose `keeps_scroll` flag fails to reach the scroll record read on navigation.
#[test]
fn a_list_of_a_host_page_keeps_its_scroll_by_its_flag() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().scroll_y(), |ui| {
        ui.element(Style::new().id(CARD).scroll_y().keeps_scroll());
        ui.element(Style::new().id(PICTURE).scroll_y());
    });
    let flags = solver.scroll_containers().iter().map(|record| record.keeps_scroll);
    assert_eq!(flags.collect::<Vec<_>>(), [false, true, false]);
}

// Catches `alt` text leaking into retained frame text, or repeated images sharing one long `alt` slice bypassing
// `MAX_TEXT_BYTES`.
#[test]
fn alt_texts_leave_the_frame_text_and_count_against_its_limit() {
    const LEN: u32 = 64 * 1024;
    let mut arena = TestArena::new();
    let record_bytes = arena.write_ext_table(&[EXT_IMAGE, 1 | 1 << 16, 0, 0, 0]);
    let frame_bytes = record_bytes + LEN;
    let start = arena.layout.frame_arena_offset + arena.layout.frame_arena_size - frame_bytes;
    arena.write_bytes(start, &vec![b'a'; LEN as usize]);
    arena.write_ext_table(&[EXT_IMAGE, 1 | 1 << 16, 0, start, LEN]);
    let pixel = arena.layout.rodata_offset;
    let build_frame = |count: usize| -> Vec<_> {
        let picture = UiElement {
            ext_index: 1,
            ..build_encoded_picture(pixel, &[0; 4])
        };
        iter::once(build_column_root())
            .chain(iter::repeat_n(picture, count))
            .collect()
    };
    let mut solver = LayoutSolver::new();
    let most = MAX_TEXT_BYTES / LEN as usize;
    arena.capture(&mut solver, &build_frame(most), frame_bytes).unwrap();
    assert_eq!(solver.frame.text_scratch, "");
    assert_eq!(
        arena.capture(&mut solver, &build_frame(most + 1), frame_bytes),
        Err(LayoutError::TextScratchOverflow)
    );
}

impl LayoutSolver {
    /// Byte offset and length of a picture's alt text in guest memory or the host text buffer.
    pub(crate) fn find_alt(&self, index: usize) -> [u32; 2] {
        let record = &self.frame.ext_words[self.frame.elements()[index].ext_index as usize - 1..];
        let block = count_ext_words_before(record[0], EXT_IMAGE);
        [2, 3].map(|word| record[block + word])
    }
}

// Catches picture emitters, fit modifiers, or links overwriting an ext record and dropping `alt` text or links, and an
// empty `alt` text writing an ext record. Catches a picture taking the role of its link, and a second `alt` text losing
// to the first.
#[test]
fn every_picture_keeps_the_alt_text_and_the_link_of_its_style() {
    const ALT: &str = "A lighthouse at dusk";
    const PIXELS: [[u8; 4]; 4] = [[0xFF; 4]; 4];
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    let mut links = Vec::new();
    ui.container(Style::new(), |ui| {
        let fitted = ui.bake(Style::new().max_w(40).hover(Paint::new().bg(HOST_ROOT_BG)).fit_cover());
        let linked = ui.with_link(PICTURE, fitted, "/photo");
        for (style, is_link) in [(Style::new().w(40), false), (fitted, false), (linked, true)] {
            ui.pixels(style, &PIXELS, 2, 2, ALT);
            ui.image_bytes(style, PNG, ALT);
            ui.image_path(style, "/photo.webp", ALT);
            ui.image_path_sized(style, "/photo.webp", 20, 10, ALT);
            ui.image_path(style.fit_fill(), "/photo.webp", ALT);
            links.extend([is_link; 5]);
        }
    });
    let frame = &solver.frame;
    for (index, is_link) in (1..).zip(&links) {
        let element = &frame.elements()[index];
        let record = &frame.ext_words[element.ext_index as usize - 1..];
        let [offset, len] = solver.find_alt(index).map(|word| word as usize);
        assert_eq!(&frame.text_scratch[offset..offset + len], ALT);
        let target =
            read_link_block(record).map(|[offset, len]| &frame.text_scratch[offset as usize..][..len as usize]);
        assert_eq!(target, is_link.then_some("/photo"));
        assert_eq!(solver.find_link(index), is_link.then_some(Ok("/photo")));
        assert_eq!(element.role, if *is_link { ROLE_LINK } else { ROLE_IMAGE });
    }
    assert_eq!(links.len() + 1, frame.elements().len());
}
