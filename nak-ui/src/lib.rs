//! Immediate-mode UI builder for NAK guest apps and the host shell.
//! Provides `Ui`, `Style`, `Palette`, and built-in widgets (`button`, `checkbox`, `text_field`, and
//! others) with zero heap allocation.
//!
//! Guests use this crate through `nak_sdk`, which passes a fresh `Ui` to `render` on every frame
//! (see `nak_sdk` for a complete example).
//!
//! # The frame
//!
//! A frame is a tree of elements emitted in order, starting with the root element.
//! `Ui::container` emits a parent node and runs its closure so every element emitted inside becomes
//! its child.
//! Layout runs on the Host after `render` returns, so guests never query sizes or coordinates
//! during tree emission. Viewport changes (window resize, zoom, pane divider drags) wake the guest
//! only when the viewport crosses a threshold compared on the previous frame (`Ui::viewport_width`,
//! `Ui::viewport_height`), and watched elements wake the guest after a solve changes their box.
//!
//! Containers scroll vertically only with `Style::scroll_y` and horizontally only with
//! `Style::scroll_x` (including the root), clipping overflow on non-scrolling axes (text inputs
//! scroll internally). `Style::stick_to_bottom` keeps a vertical scroll container pinned to the
//! bottom as content grows until the user scrolls up, and `Ui::scroll_into_view` scrolls any emitted
//! element into sight. `Style::virtual_list` sizes a column to `above_h + rows + below_h` inside a
//! scroll container so long lists emit only the rows near the viewport (with `VirtualRows::scroll_to_row`
//! jumping to off-screen rows). `Style::sticky_y` and `Style::sticky_x` keep an element in flow while
//! pinning it to the nearest scrolling ancestor's edge within its parent. Top-layer popovers, menus,
//! selects, modals, and zero-wake tooltips (`Ui::popover`, `Ui::dropdown`, `Ui::select`, `Ui::modal`,
//! `Ui::tooltip`, `Style::tooltip_when_cut`) render above the page and handle flipping, clamping,
//! and dismissal on the Host.
//!
//! # Responsive layout
//!
//! Pages adapt at three levels (all shown in `guests/responsive`):
//! 1. **Layout modes (Host-only, zero guest CPU):** `Style::wrap`, `Style::wrap_columns`,
//!    `Style::row_or_col`, `Style::masonry`, `Style::expand_w`, `Style::grow_w`, `Style::w_permille`,
//!    `Style::optional`, and min/max size bounds.
//! 2. **Fluid lengths (Host-only, zero guest CPU):** `Style::cq_track` and `cq_*` lengths scale
//!    paddings, gaps, font sizes, and dimensions with container width.
//! 3. **Structural breakpoints (Guest):** compare `Ui::viewport_width` or `Ui::viewport_height` against
//!    logical pixel thresholds on every frame. The Host runs `render` again only when the viewport
//!    crosses a compared threshold.
//!
//! # Styles
//!
//! Every builder accepts a `Style` configured via `const` methods such as
//! `Style::new().gap(8).pad(12).bg(hex("#1E1E2E"))`.
//! Reusable styles can live in `const` values, in helper functions taking `&Palette`, or in
//! conditional chains using `Style::when`.
//! Extended styles (`Style<Ext>`, carrying hover/active paints, size bounds, weights, or fluid
//! lengths) can be baked once before a loop with `Ui::bake`.
//! Sizes are integer logical pixels scaled to the display by the Host, and colors use
//! straight-alpha `0xRRGGBBAA` values written with `rgb`, `rgba` or `hex` (`rgba(255, 0, 0, 128)` is 50% red).
//! Containers default to vertical columns, while `Ui::row` emits a horizontal row.
//!
//! # Ids and input
//!
//! Controls, scroll containers, watches, and `#name` or `#name-42` fragment targets use ids
//! created with `id`, `item_id`, or `child_id`. An id names the element without taking the
//! pointer, `Style::takes_pointer` declares a target of the pointer, the built-in controls set it
//! when given an id other than `0`, and `DISABLED_ID` disables the element while blocking hover
//! and presses.
//! At the top of `render`, read what happened since the previous frame from `nak_sdk::Frame`
//! (`clicked_id`, `pressed_id`, `submitted_id`, `focused_id`, `is_dismissed`, `events`, `find_watch`),
//! update `App` state, and emit the tree into `Ui`.
//! The Host handles hover/active `Paint` states and tooltips on its own, waking `render` only on
//! presses, top-layer dismissals, text edits, redraw requests, scheduled wakes, watched box
//! changes, viewport threshold crossings, and queried `Ui::is_hovered` transitions, keeping idle
//! pages at zero guest CPU cost.
//!
//! # Components
//!
//! Built-in components (`Ui::button`, `Ui::icon_button`, `Ui::checkbox`, `Ui::toggle`,
//! `Ui::text_field`, `Ui::banner`, and others) compose the same primitives using colors from
//! `Ui::palette`.
//! Each `style_*` method returns the base `Style` of its component so callers can customize
//! dimensions or colors before emitting it with `Ui::text` or `Ui::container`.
#![no_std]
#![forbid(unsafe_code)]
#![deny(missing_docs)]
#![warn(clippy::indexing_slicing)]

mod color;

use core::fmt;
use core::iter;
use core::mem;
use core::ops::Range;
use core::sync::atomic::{AtomicU32, Ordering};

use nak_abi::element::{
    A11Y_BUSY, A11Y_EXPANDABLE, A11Y_EXPANDED, A11Y_INVALID, A11Y_MODAL, A11Y_PASSWORD, A11Y_READ_ONLY, A11Y_SELECTED,
    A11Y_SELECTS_ON_FOCUS, A11Y_TAKES_POINTER, A11Y_TAKES_RIGHT_CLICK, A11Y_TOGGLED, A11Y_TOOLTIP_WHEN_CUT,
    ALIGN_BASELINE, ALIGN_CENTER, ALIGN_END, ALIGN_SIDE_CENTER, ALIGN_SIDE_LEFT, ALIGN_SIDE_MASK, ALIGN_SIDE_RIGHT,
    ALIGN_SPACE_BETWEEN, ALIGN_START, ANCHOR_BLOCK_END, ANCHOR_CENTER_BLOCK, ANCHOR_CENTER_INLINE, ANCHOR_INLINE_END,
    BORDER_BOTTOM, BORDER_LEFT, BORDER_RIGHT, BORDER_TOP, COLOR_FIELD_ALPHA, COLOR_FIELD_HUE, COLOR_FIELD_SQUARE,
    CONTAINER_COL, CONTAINER_MODE_MASK, CONTAINER_PARAGRAPH, CONTAINER_ROW, CONTAINER_TABLE, CONTAINER_WRAP_COLUMNS,
    CONTAINER_WRAP_GREEDY, CONTAINER_WRAP_MASONRY, CONTAINER_WRAP_STACK, CQ_LERP_FLAGS_SHIFT, CQ_LERP_FONT_SIZE,
    CQ_LERP_GAP, CQ_LERP_HEIGHT, CQ_LERP_LENGTH_FLAGS, CQ_LERP_LINEAR, CQ_LERP_PADDING, CQ_LERP_RADIUS, CQ_LERP_SHADOW,
    CQ_LERP_WIDTH, CROSS_ALIGN_MASK, CROSS_ALIGN_SHIFT, CURSOR_AUTO, CURSOR_COL_RESIZE, CURSOR_CROSSHAIR,
    CURSOR_DEFAULT, CURSOR_GRAB, CURSOR_GRABBING, CURSOR_MOVE, CURSOR_NESW_RESIZE, CURSOR_NOT_ALLOWED,
    CURSOR_NWSE_RESIZE, CURSOR_POINTER, CURSOR_ROW_RESIZE, CURSOR_TEXT, DEFAULT_FONT_PX, DISABLED_ID,
    EXT_ACTIVE_FIELDS_SHIFT, EXT_ACTIVE_PAINT, EXT_BORDER_SIDES_MASK, EXT_BORDER_SIDES_SHIFT, EXT_COLOR_FIELD,
    EXT_COLOR_FIELD_BLOCK_WORDS, EXT_CQ_LERP, EXT_CQ_LERP_BLOCK_WORDS, EXT_CQ_TRACK, EXT_CQ_TRACK_BLOCK_WORDS,
    EXT_CURSOR_MASK, EXT_CURSOR_SHIFT, EXT_DRAG_CAPTURE, EXT_HOVER_FIELDS_SHIFT, EXT_HOVER_PAINT, EXT_IMAGE,
    EXT_IMAGE_BLOCK_WORDS, EXT_KEEPS_SCROLL, EXT_LABEL_FOR, EXT_LABEL_FOR_BLOCK_WORDS, EXT_LINK, EXT_LINK_BLOCK_WORDS,
    EXT_MORE, EXT_OFFSET, EXT_OFFSET_BLOCK_WORDS, EXT_OFFSET_X_PERMILLE, EXT_OFFSET_Y_PERMILLE, EXT_PAINT_BG,
    EXT_PAINT_BLOCK_WORDS, EXT_PAINT_BORDER_COLOR, EXT_PAINT_BORDER_WIDTH, EXT_PAINT_RADIUS, EXT_PAINT_SHADOW,
    EXT_PAINT_TEXT_COLOR, EXT_SIZING, EXT_SIZING_BLOCK_WORDS, EXT_SIZING_H_WEIGHT_SHIFT, EXT_SIZING_W_WEIGHT_SHIFT,
    EXT_SLIDER, EXT_SLIDER_BLOCK_WORDS, EXT_VIRTUAL_LIST, EXT_VIRTUAL_LIST_BLOCK_WORDS, FONT_BOLD, FONT_ELLIPSIS,
    FONT_ITALIC, FONT_MONO, FONT_PX_MASK, FONT_STRIKETHROUGH, FONT_UNDERLINE, HEADING_LEVEL_MASK, HEADING_LEVEL_SHIFT,
    IMAGE_FIT_CONTAIN, IMAGE_FIT_COVER, IMAGE_FIT_FILL, IMAGE_FIT_MASK, IMAGE_FIT_NONE, IMAGE_FIT_SCALE_DOWN,
    IMAGE_MODE_BITS, IMAGE_PIXELATED, IMAGE_SOURCE_MASK, IMAGE_SOURCE_PATH, IMAGE_SOURCE_SHIFT,
    IMAGE_TRANSPARENCY_SHIFT, LAYER_ALIGN_CENTER, LAYER_ALIGN_END, LAYER_ALIGN_INSIDE, LAYER_ALIGN_MASK,
    LAYER_ALIGN_START, LAYER_AT_CONTEXT_POINT, LAYER_SIDE_BLOCK_END, LAYER_SIDE_BLOCK_START, LAYER_SIDE_INLINE_END,
    LAYER_SIDE_INLINE_START, LAYER_SIDE_MASK, LAYOUT_EXPAND_H, LAYOUT_EXPAND_W, LAYOUT_HIDE_SCROLLBAR,
    LAYOUT_NO_SELECT, LAYOUT_OPTIONAL, LAYOUT_SCROLL_X, LAYOUT_SCROLL_Y, LAYOUT_STICK_TO_BOTTOM, LAYOUT_TEXT_WRAP,
    LAYOUT_WIDTH_PERMILLE, LEAF_KIND_MASK, LEAF_KIND_SHIFT, LEAF_PIXELS, LEAF_TEXT_INPUT, MAIN_ALIGN_MASK,
    MAIN_ALIGN_SHIFT, MAX_EXT_RECORD_WORDS, MAX_EXT_WORDS, MAX_HEADING_LEVEL, MAX_VIEW_PERMILLE, PLACEMENT_MASK,
    PLACEMENT_OVERLAY, PLACEMENT_SHIFT, PLACEMENT_STICKY_X, PLACEMENT_STICKY_XY, PLACEMENT_STICKY_Y,
    PLACEMENT_TOP_LAYER, PLACEMENT_TOP_LAYER_HOVER, ROLE_BANNER, ROLE_BUTTON, ROLE_CHECKBOX, ROLE_CODE, ROLE_DIALOG,
    ROLE_HEADER_ROW, ROLE_HEADING, ROLE_IMAGE, ROLE_LINK, ROLE_LIST, ROLE_LIST_ITEM, ROLE_LISTBOX, ROLE_MENU,
    ROLE_MENU_ITEM, ROLE_NONE, ROLE_OPTION, ROLE_PROGRESS, ROLE_QUOTE, ROLE_RADIO, ROLE_RADIO_GROUP, ROLE_ROW,
    ROLE_SLIDER, ROLE_SWITCH, ROLE_TAB, ROLE_TABLE, ROLE_TEXT_INPUT, ROLE_TOOLTIP, SLIDER_KEY_NONE, UiElement,
    WATCH_MASK, WATCH_SCROLL, WATCH_SHIFT, WATCH_SIZE_AND_VISIBILITY, count_ext_record_words, count_ext_words_before,
    count_first_mask_words, read_link_block, read_mask2,
};
use nak_abi::event::ENV_DARK;
use nak_abi::frame::{FRAME_HOVER_IDS, FRAME_INPUT_TEXT_EDITED, FrameContext, TextSplice, WatchEntry};
use nak_abi::icon;
use nak_abi::queue::{OP_SCROLL_INTO_VIEW, SQE_SCROLL_START, Sqe};
use nak_abi::wire::MAX_ROUTE_BYTES;

pub use color::{__oklch_to_rgba, HEX_COLOR_BYTES, calculate_contrast, hex, rgb, rgba};
use color::{calculate_luminance, parse_hex_color, write_hex_color};
pub use nak_abi::id::{ID_PLAIN_MASK, child_id};

/// The font size of `Ui::badge`, in pixels.
pub const BADGE_FONT_SIZE: u16 = 14;
/// The left and the right padding of `Ui::badge`, in pixels.
pub const BADGE_PADDING_X: u16 = 8;
/// The alpha out of 255 of the color of a tone that fills a badge and a banner.
pub const TONE_FILL_ALPHA: u8 = 0x33;
/// The font size of the label of `Ui::button` and of `Ui::style_button`, in pixels.
pub const BUTTON_FONT_SIZE: u16 = 14;
/// The height of `Ui::button`, `Ui::icon_button`, `Ui::choice`, `Ui::tab` and `Ui::text_field`, in pixels. An icon button is
/// as wide as it is tall.
pub const BUTTON_HEIGHT: u16 = 28;
/// The width and the height of the box of a checkbox, in pixels.
pub const CHECKBOX_SIZE: u16 = 16;
/// The alpha out of 255 that a disabled button, icon button, choice, toggle or checkbox draws its colors with.
pub const DISABLED_ALPHA: u8 = 0x60;
/// The font size of the icon of `Ui::icon_button` and `Ui::banner`, in pixels.
pub const ICON_FONT_SIZE: u16 = 18;
/// The records an `ExtIndex` holds in one frame, half of its slots, so a search reaches an empty slot within a few
/// steps. A record written after them is written again for each element that uses it.
#[doc(hidden)]
pub const MAX_EXT_INDEX_RECORDS: usize = 512;
/// The font size of the label of `Ui::tab`, in pixels.
#[doc(hidden)]
pub const TAB_FONT_SIZE: u16 = 14;
/// The padding of `Ui::style_choice_group` and the room between two of its choices, in pixels.
pub const CHOICE_GROUP_SPACING: u16 = 3;
/// The minimum width in pixels the Host window bar gives an inactive `Ui::tab`. Beside the dots, its label holds
/// any capital letter at `TAB_FONT_SIZE` in the Host font.
#[doc(hidden)]
pub const INACTIVE_TAB_MIN_WIDTH: u16 = 44;
/// The width in pixels from which `Ui::tab` gives an inactive tab a close button.
#[doc(hidden)]
pub const CLOSABLE_TAB_MIN_WIDTH: u16 = 80;
/// The default color the Host paints behind selected text inside an app, `0xRRGGBBAA`.
pub const SELECTION_COLOR: u32 = with_alpha(MOCHA_BLUE, SELECTION_ALPHA);
#[doc(hidden)]
pub const SELECTION_ALPHA: u8 = 0x55;
/// The height of `Ui::slider`, in pixels.
pub const SLIDER_HEIGHT: u16 = 24;
/// The width and the height of the thumb of `Ui::slider`, in pixels.
pub const SLIDER_THUMB_SIZE: u16 = 16;
/// The height of the switch of `Ui::toggle`, in pixels.
pub const TOGGLE_HEIGHT: u16 = 22;
/// The width of the switch of `Ui::toggle`, in pixels.
pub const TOGGLE_WIDTH: u16 = 40;
/// The width and the height of the knob inside the switch of `Ui::toggle`, in pixels.
pub const TOGGLE_KNOB_SIZE: u16 = 16;
/// The most decimal digits of a `u32`, the room a sink needs for a number.
#[doc(hidden)]
pub const U32_DIGITS: usize = 10;
const FNV32_OFFSET_BASIS: u32 = 0x811c_9dc5;
const FNV32_PRIME: u32 = 0x0100_0193;
const EXT_INDEX_SLOTS: usize = 2 * MAX_EXT_INDEX_RECORDS;
const EXT_INDEX_SHIFT: u32 = u32::BITS - EXT_INDEX_SLOTS.trailing_zeros();
const EXT_INDEX_IDX_BITS: u32 = 23;
const EXT_INDEX_IDX_MASK: u32 = (1 << EXT_INDEX_IDX_BITS) - 1;
const EXT_INDEX_LAST_FRAME: u32 = u32::MAX >> EXT_INDEX_IDX_BITS;
const EXT_UNIQUE_RECORD: u32 = EXT_OFFSET | EXT_VIRTUAL_LIST | EXT_MORE;
const _: () = assert!(EXT_INDEX_SLOTS.is_power_of_two() && MAX_EXT_WORDS <= EXT_INDEX_IDX_MASK);
const UNBOUNDED_END: u32 = 1 << 16;
const BADGE_HEIGHT: u16 = 24;
const CHECKBOX_RADIUS: u16 = 4;
const COLOR_SQUARE_HEIGHT: u16 = 200;
const COLOR_STRIP_HEIGHT: u16 = 14;
const COLOR_STRIP_PADDING_Y: u16 = (COLOR_HANDLE_SIZE - COLOR_STRIP_HEIGHT) / 2;
const COLOR_HANDLE_SIZE: u16 = 16;
const COLOR_PART_GAP: u16 = 6;
const COLOR_PART_RADIUS: u16 = 6;
const COLOR_SWATCH_SIZE: u16 = 32;
const COLOR_HEX_WIDTH: u16 = 112;
const COLOR_HEX_ID_OFFSET: u64 = 3;
const CHECK_MARK_FONT_SIZE: u16 = 14;
const TEXT_FIELD_PADDING: u16 = 10;
const TEXT_FIELD_FONT_SIZE: u16 = 14;
const TEXT_AREA_PADDING_Y: u16 = 6;
// One text for each icon, in the order of the codepoints from `icon::CLOSE`, so an icon added to `nak_abi::icon` without its
// text here does not compile
const ICON_TEXTS: [&str; icon::COUNT as usize] = [
    "\u{E000}", "\u{E001}", "\u{E002}", "\u{E003}", "\u{E004}", "\u{E005}", "\u{E006}", "\u{E007}", "\u{E008}",
    "\u{E009}", "\u{E00A}", "\u{E00B}", "\u{E00C}", "\u{E00D}", "\u{E00E}", "\u{E00F}", "\u{E010}", "\u{E011}",
    "\u{E012}", "\u{E013}", "\u{E014}", "\u{E015}", "\u{E016}", "\u{E017}", "\u{E018}",
];
const BANNER_PANEL: u64 = id("nak_ui::banner");
const MODAL_BACKDROP_ALPHA: u8 = 0xB0;
const MODAL_PANEL: u64 = 1;
const MODAL_MARGIN: u16 = 16;
const PROGRESS_BAR_HEIGHT: u16 = 8;
const PROGRESS_BAR_RADIUS: u16 = 4;
const TAB_PADDING: u16 = 6;
const TAB_GAP: u16 = 4;
const TAB_DOT_SIZE: u16 = 6;
const TAB_DOT_GAP: u16 = 2;
const TAB_DOTS_WIDTH: u16 = 2 * TAB_DOT_SIZE + TAB_DOT_GAP;
const TAB_CLOSE_SIZE: u16 = 20;
const TAB_CLOSE_FONT_SIZE: u16 = 12;
const CHOICE_PADDING_X: u16 = 14;
const CHOICE_RADIUS: u16 = 7;
const CHOICE_GROUP_RADIUS: u16 = 10;
const PANEL_RADIUS: u16 = 8;
const RESIZE_EDGE_SIZE: u16 = 14;
const RESIZE_EDGE_FONT_SIZE: u16 = 20;
const RESIZE_CORNER_SIZE: u16 = 20;
const RESIZE_CORNER_FONT_SIZE: u16 = 18;
const RESIZE_CORNER_PADDING: u16 = 5;
const RESIZE_LINE_WIDTH: u16 = 2;
const RESIZE_CORNER_ARM: u16 = 10;
const BUSY_ALPHA: u8 = 0xB3;
const BUSY_DOT_SIZE: u16 = 5;
const BUSY_DOT_GAP: u16 = 4;
const BUSY_DOT_ALPHAS: [u8; 3] = [0x59, 0xA6, 0xFF];
const RADIO_SIZE: u16 = 16;
const RADIO_DOT_SIZE: u16 = 6;
const SLIDER_TRACK_HEIGHT: u16 = 6;
const SLIDER_MARK_WIDTH: u16 = 2;
const SLIDER_MARK_HEIGHT: u16 = 12;
const SLIDER_LABEL_GAP: u16 = 12;
const SLIDER_STEP: u16 = 10;
const SLIDER_PAGE_STEP: u16 = 100;
const PERMILLE_MAX: u16 = 1000;
const DISCLOSURE_GAP: u16 = 6;
const DISCLOSURE_BODY_PADDING_X: u16 = 16;
const DISCLOSURE_BODY_PADDING_Y: u16 = 4;
const DISCLOSURE_BODY_GAP: u16 = 8;
const TOOLTIP_FONT_SIZE: u16 = 14;
const TOOLTIP_PADDING_X: u16 = 6;
const TOOLTIP_PADDING_Y: u16 = 4;
const TOOLTIP_RADIUS: u16 = 6;
const TOOLTIP_MAX_WIDTH: u16 = 320;
const POPUP_GAP: i32 = 4;
const POPUP_PADDING: u16 = 4;
const POPUP_SHADOW: u8 = 12;
const MENU_GAP: u16 = 2;
const MENU_ITEM_PADDING_X: u16 = 8;
const SELECT_GAP: u16 = 8;
const SELECT_LIST: u64 = 1;
const TRANSPARENT: u32 = 0x0000_0000;
const TEXT_COLOR_SET: u32 = 1;
const MOCHA_CRUST: u32 = 0x1111_1BFF;
const MOCHA_MANTLE: u32 = 0x1818_25FF;
const MOCHA_BASE: u32 = 0x1E1E_2EFF;
const MOCHA_SURFACE0: u32 = 0x3132_44FF;
const MOCHA_SURFACE1: u32 = 0x4547_5AFF;
const MOCHA_SURFACE2: u32 = 0x585B_70FF;
const MOCHA_SUBTEXT0: u32 = 0xA6AD_C8FF;
const MOCHA_TEXT: u32 = 0xCDD6_F4FF;
const MOCHA_BLUE: u32 = 0x89B4_FAFF;
const MOCHA_LAVENDER: u32 = 0xB4BE_FEFF;
const MOCHA_SAPPHIRE: u32 = 0x74C7_ECFF;
const MOCHA_GREEN: u32 = 0xA6E3_A1FF;
const MOCHA_YELLOW: u32 = 0xF9E2_AFFF;
const MOCHA_RED: u32 = 0xF38B_A8FF;
// @PERF The longest record of a `Style` holds every block apart from the label, slider, and color field blocks, which
// `Ui::label_for`, `Ui::emit_slider`, and `Ui::emit_color_part` write whole. A merge zeroes and copies a record of this
// length, and the two words of the label block in it cost the virtual grid of the dashboard 32 instructions a frame
const STYLE_RECORD_WORDS: usize =
    MAX_EXT_RECORD_WORDS - EXT_LABEL_FOR_BLOCK_WORDS - EXT_SLIDER_BLOCK_WORDS - EXT_COLOR_FIELD_BLOCK_WORDS;
const PRIMARY_PAINT: usize = 0;
const SURFACE_PAINT: usize = 1;
const TOGGLE_ON_PAINT: usize = 2;
const TOGGLE_OFF_PAINT: usize = 3;
const LINK_PAINT: usize = 4;
const BOX_OFF_PAINT: usize = 5;
const COMPONENT_PAINTS: usize = 6;
// The gray of a switch that is off, `text_muted` at this alpha over `bg`, at rest and under the pointer
const SWITCH_OFF_ALPHA: u8 = 0xAD;
const SWITCH_OFF_HOVER_ALPHA: u8 = 0xD6;
// Minimum WCAG 2 contrast ratios for non-text marks and small text, in hundredths.
const MARK_CONTRAST: u32 = 300;
const TEXT_CONTRAST: u32 = 450;
const PAINT_FIELDS: u32 = EXT_PAINT_BG
    | EXT_PAINT_BORDER_COLOR
    | EXT_PAINT_TEXT_COLOR
    | EXT_PAINT_RADIUS
    | EXT_PAINT_BORDER_WIDTH
    | EXT_PAINT_SHADOW;
const CQ_BLUR_BITS: u32 = 0xFF << 16;
// `Ext::image_mode` holds word 1 of an image block in its low half and the bits a style set in its high half
const IMAGE_SET_BITS_SHIFT: u32 = 16;
const BUTTON_STYLE: Style = Style::new()
    .center_main()
    .center_cross()
    .no_select()
    .h(BUTTON_HEIGHT)
    .pad_xy(12, 0)
    .font_size(BUTTON_FONT_SIZE)
    .radius(6)
    .with_role(ROLE_BUTTON);
const _: () = assert!(size_of::<Style>() == size_of::<UiElement>());

/// Immediate-mode UI builder for a single frame.
/// Emit containers, text, and built-in widgets on it, or call `style_button`, `style_badge`, and
/// `style_panel` to customize a widget's `Style` before emitting it.
/// Copy `ui.palette` into a local when a child closure needs palette colors while borrowing `ui`.
// @PERF Builders and `ElementSink` writes carry `#[inline]` so `opt-level` 3 or `"s"` folds them
// into the caller, while `"z"` keeps them as calls and multiplies frame instructions.
#[rustfmt::skip]
pub struct Ui<'p, S> {
    /// The colors the components take. A frame starts with `Palette::GRAY` in dark mode (`ENV_DARK` of the frame) and
    /// with `Palette::LIGHT` in light mode. A guest that sets another `&'static Palette` changes the components written
    /// after it.
    pub palette          : &'p Palette,

    sink                 : S,
    count                : u32,
    current_parent       : u32,
    overflow             : bool,

    redraw_requested     : bool,
    redraw_at_us         : u64,
    wake_at_us           : u64,
    capture_requested    : bool,
    hover_wake_requested : bool,

    hover_ids            : [u64; FRAME_HOVER_IDS],
    pressed_id           : u64,
    focused_id           : u64,
    has_text_edit        : bool,
    requested_focus      : u64,
    title                : WrittenText,

    component_paints     : [u32; COMPONENT_PAINTS],
    painted_palette      : &'p Palette,
    disabled_cursor_ext  : u32,
    tooltip_ext          : u32,
    path_record          : PathRecord,
    sized_path_record    : SizedPathRecord,

    viewport             : [u16; 2],
    valid_ranges         : [ValidRange; 2],
}

impl<'p, S: ElementSink> Ui<'p, S> {
    /// Starts a frame that writes into `sink` and answers from the input of `frame`. `nak_sdk` calls it before
    /// `render`, so a guest never does.
    #[doc(hidden)]
    pub fn new(sink: S, frame: &FrameContext) -> Self {
        let clear_disabled = |id| if id == DISABLED_ID { 0 } else { id };
        let palette = if frame.env_flags & ENV_DARK != 0 {
            &Palette::GRAY
        } else {
            &Palette::LIGHT
        };
        Self {
            palette,
            sink,
            count: 0,
            current_parent: 0,
            overflow: false,
            redraw_requested: false,
            redraw_at_us: 0,
            wake_at_us: 0,
            capture_requested: false,
            hover_wake_requested: false,
            hover_ids: frame.hover_ids.map(clear_disabled),
            pressed_id: frame.pressed_id,
            focused_id: frame.focused_id,
            has_text_edit: frame.input_flags & FRAME_INPUT_TEXT_EDITED != 0,
            requested_focus: 0,
            title: WrittenText { offset: 0, len: 0 },
            component_paints: [0; COMPONENT_PAINTS],
            painted_palette: palette,
            disabled_cursor_ext: 0,
            tooltip_ext: 0,
            path_record: PathRecord {
                style_ext_index: u32::MAX,
                ext_index: 0,
            },
            sized_path_record: SizedPathRecord {
                path_ext_index: u32::MAX,
                size_word: 0,
                ext_index: 0,
            },
            viewport: [frame.viewport_width, frame.viewport_height],
            valid_ranges: [ValidRange {
                min: 0,
                end: UNBOUNDED_END,
            }; 2],
        }
    }

    /// Emits an element with `style`, runs `children`, and makes the elements they write its children.
    /// A container with `Style::scroll_y` scrolls its children vertically and one with `Style::scroll_x` horizontally, and a
    /// container cuts off the part of a child past its edges on an axis it does not scroll.
    #[inline]
    pub fn container(&mut self, style: impl IntoStyle, children: impl FnOnce(&mut Self)) {
        let index = self.count;
        self.element(style);
        let parent = self.current_parent;
        self.current_parent = index;
        children(self);
        self.current_parent = parent;
    }

    /// Like `container`, laying children out left to right. Combining with `wrap` breaks the row into lines. Because
    /// `row` sets the container mode, use `container` instead for `row_or_col`, `wrap_columns`, or `masonry`.
    #[inline]
    pub fn row(&mut self, style: impl IntoStyle, children: impl FnOnce(&mut Self)) {
        let style = style.into_style(self).row();
        self.container(style, children);
    }

    /// Emits a data table. Children at the same position in each `row` and `header_row` share a column.
    ///
    /// ```
    /// # use nak_ui::{ElementSink, Style, Ui, Variant, id};
    /// # const SORT_SIZE: u64 = id("sort_size");
    /// # struct File { name: &'static str, size: u32 }
    /// # fn render<S: ElementSink>(ui: &mut Ui<S>, files: &[File]) {
    /// let cell = Style::new().pad_xy(13, 6);
    /// let row = Style::new().border_bottom(ui.palette.border, 1);
    /// ui.table(Style::new().expand_w(), |ui| {
    ///     ui.header_row(row, |ui| {
    ///         ui.text(cell.bold().expand_w(), "Name");
    ///         ui.button(SORT_SIZE, "Size", Variant::Ghost);
    ///     });
    ///     for file in files {
    ///         ui.row(row, |ui| {
    ///             ui.text(cell.wrap(), file.name);
    ///             ui.text(cell.align_right(), file.size);
    ///         });
    ///     }
    /// });
    /// # }
    /// ```
    ///
    /// A column is as wide as its widest cell. `expand_w` on any cell makes its column fill remaining width. On a cell
    /// of the first row, `w`, `w_permille`, `min_w`, and `max_w` apply to the entire column.
    ///
    /// In a narrow table, cells with `wrap` break between words. Below their widest-word width, a `scroll_x` container
    /// directly around the table scrolls. Non-row children, such as a caption or checkbox, stay outside the columns.
    ///
    /// A cell cannot be `optional` or set `cq_w`, and a table and its rows cannot set any `cq_*` length
    /// (`InvalidTable`). For a long table use a `VirtualList` with `Role::Table`, where plain rows with the same `w`
    /// and `expand_w` cells line up.
    #[inline]
    pub fn table(&mut self, style: impl IntoStyle, children: impl FnOnce(&mut Self)) {
        let style = style.into_style(self).table().with_page_role(ROLE_TABLE);
        self.container(style, children);
    }

    /// Like `row`, for the header row naming a table's columns.
    #[inline]
    pub fn header_row(&mut self, style: impl IntoStyle, children: impl FnOnce(&mut Self)) {
        let style = style.into_style(self).with_page_role(ROLE_HEADER_ROW);
        self.row(style, children);
    }

    /// Aligns rows into shared columns like `table`, for forms or key-value lists. A `text_field` in any row makes its
    /// column fill the remaining width.
    #[inline]
    pub fn aligned_rows(&mut self, style: impl IntoStyle, children: impl FnOnce(&mut Self)) {
        let style = style.into_style(self).table();
        self.container(style, children);
    }

    /// Emits an element with no text and no children, such as a box, a line or a spacer.
    #[inline]
    pub fn element(&mut self, style: impl IntoStyle) {
        let element = self.build_element(style);
        self.emit(element);
    }

    /// Emits a text element from any `TextSource`: a reference to `AsRef<str>` (such as `&str` or `&TextBuffer`),
    /// `char`, integers (`u8`..`u32`, `i8`..`i32`), `format_args!`, or a 2-to-4 element tuple such as `("clicks ", n)`.
    ///
    /// In a guest, borrowed strings are stored by address and must remain valid until `render()` returns (string
    /// literals and `static`s work directly). A `&str` pointing to the stack fails the frame with
    /// `TextSliceOutOfBounds` (use `text_copy` instead). Characters, integers, `format_args!`, and tuple parts
    /// (including stack `&str`s inside tuples) are copied into the Frame Arena automatically.
    ///
    /// Reusing a mutable buffer in `.data`, `.bss`, or the heap across multiple `text` calls in one frame renders its
    /// final contents in every element, because the Host reads text bytes after `render()` returns.
    ///
    /// Text renders with embedded Inter and Cascadia Mono plus built-in `icon::*` glyphs, falling back to OS system
    /// fonts for unsupported codepoints (missing glyphs render as empty boxes). A tab takes the width of four spaces, and
    /// a `\r` takes none.
    ///
    /// Directly inside `paragraph`, a text flows with the lines around it. Outside one it is a single line, and
    /// `Style::wrap` breaks it at the width of its parent.
    #[inline]
    pub fn text(&mut self, style: impl IntoStyle, text: impl TextSource) {
        let mut element = self.build_text_element(style);
        if !self.overflow && !text.write_into(&mut self.sink, &mut element) {
            self.overflow = true;
        }
        self.emit(element);
    }

    /// Emits `text` with `Style::new()` (body color `palette.text`, default font size), following the same lifetime
    /// rules as `text`.
    #[inline]
    pub fn label(&mut self, text: impl TextSource) {
        self.text(Style::new(), text);
    }

    /// Emits `text` as `label` does, as the label of the control `id`, as `<label for>` is. A press on it gives a text
    /// field or a slider the focus, with all the text of a field selected, and presses any other control. A label of
    /// `DISABLED_ID` does not act, so a label takes the id its control is written with, and an `id` of 0 emits a plain
    /// `label`.
    pub fn label_for(&mut self, id: u64, text: impl TextSource) {
        if id == 0 {
            self.label(text);
            return;
        }
        let ext_index = self.write_more_block(EXT_LABEL_FOR, [id as u32, (id >> 32) as u32]);
        self.text(Style::new().takes_pointer().ext(ext_index), text);
    }

    /// Emits a paragraph whose direct children flow inline across wrapped lines. `text`, `text_copy`, `label`, `link`,
    /// and `link_to` flow as runs, and a nested `paragraph` groups runs under one style, such as a link containing bold
    /// words or code. Any other child becomes an inline box aligned to the line baseline, such as an image, badge, or
    /// container. A text whose style sets a size, size bound, offset, `ellipsis`, scroll flag, or container mode also
    /// stays an inline box. A pill whose words stay on one line is a `row` around its text.
    ///
    /// Lines break at spaces and `\n`, and run boundaries do not introduce breaks. Spaces at a break, and those that do
    /// not fit at the end of a line, do not take up width. `center_main` and `end_main` align each line, and `gap`
    /// (overridden by `line_gap`) sets the vertical spacing between lines. Each line box is as tall as its tallest run
    /// or inline box, and at least as tall as the paragraph's `font_size` when nonzero. Horizontal padding on a run
    /// reserves space before its first character and after its last character. Vertical padding expands its painted `bg`
    /// box without changing line height, so inline code chips match surrounding line heights. Inline pictures clamp to
    /// the inner width of the paragraph, and `expand_w` has no effect on a run.
    ///
    /// A multi-line link receives pointer input only where it or its inline contents are painted, with one focus ring per
    /// line. Text selection, double-clicking, triple-clicking, and copy flow across its runs and inline boxes.
    ///
    /// ```
    /// # use nak_ui::{ElementSink, Style, Ui, id};
    /// # fn render<S: ElementSink>(ui: &mut Ui<S>) {
    /// let body = Style::new().font_size(16);
    /// let link = body.text_color(ui.palette.accent).underline();
    /// ui.paragraph(body, |ui| {
    ///     ui.text(body, "Read ");
    ///     let docs = ui.with_link(id("docs"), body, "/docs");
    ///     ui.paragraph(docs, |ui| {
    ///         ui.text(link, "the ");
    ///         ui.text(link.bold(), "guide");
    ///     });
    ///     ui.text(body, " first.");
    /// });
    /// # }
    /// ```
    ///
    /// Runs and groups do not inherit font, color, or decoration from enclosing paragraphs, so each text sets its own
    /// style.
    ///
    /// A code block is a paragraph placed directly inside a `scroll_x` container. Its lines break only at `\n` and the
    /// box scrolls.
    ///
    /// ```
    /// # use nak_ui::{ElementSink, Style, Ui, id};
    /// # fn render<S: ElementSink>(ui: &mut Ui<S>) {
    /// let code = Style::new().font_size(14).mono();
    /// ui.container(Style::new().expand_w().scroll_x().id(id("code")), |ui| {
    ///     ui.paragraph(code, |ui| {
    ///         ui.text(code.bold(), "fn ");
    ///         ui.text(code, "main() {\n    run();\n}");
    ///     });
    /// });
    /// # }
    /// ```
    ///
    /// Pass 0 rejects `scroll_y`, `scroll_x`, `space_between`, or `ellipsis` on a paragraph or group, and `optional`,
    /// `sticky_y`, `sticky_x`, `expand_h`, or `grow_h` on a flow child. It also rejects `offset` on a group, and inline
    /// group nesting deeper than 16 levels (`InvalidParagraph`).
    #[inline]
    pub fn paragraph(&mut self, style: impl IntoStyle, children: impl FnOnce(&mut Self)) {
        let style = style.into_style(self).paragraph();
        self.container(style, children);
    }

    /// Emits `text` as a heading of `level` 1 to 6 by applying `Style::heading` to `style`. Font and size still come
    /// from `style`. The heading breaks into lines at the width of its parent, and `Style::ellipsis` keeps it on one
    /// line. For a heading containing inline links or code, or a linked heading, use
    /// `ui.paragraph(style.heading(level), ...)` (interactive controls like links keep their own role).
    #[inline]
    pub fn heading(&mut self, style: impl IntoStyle, level: u8, text: impl TextSource) {
        let style = style.into_style(self).heading(level);
        let is_one_line = (style.element.font_size & FONT_ELLIPSIS) != 0;
        self.text(if is_one_line { style } else { style.wrap() }, text);
    }

    /// Like `text`, with a copy of `text` written into the Frame Arena, so `text` may live on the stack or change
    /// later in the frame. Each call copies the bytes again. A buffer in `.data`, `.bss` or the heap that `render`
    /// writes again after this element goes through `text_copy`, because `text` points at the buffer and the Host
    /// reads it after `render()` returns.
    pub fn text_copy(&mut self, style: impl IntoStyle, text: &str) {
        let mut element = self.build_text_element(style);
        if !self.overflow && !self.sink.write_text_copy(&mut element, text) {
            self.overflow = true;
        }
        self.emit(element);
    }

    /// Emits a picture. `pixels` holds `width * height` premultiplied `[R, G, B, A]` pixels in rows, and the element
    /// takes that size in logical pixels. With one of `w` and `h` set, the other side follows the aspect of the pixels,
    /// as on an `<img>` of HTML. The picture takes the largest size of its aspect inside the content box, over the `bg`
    /// of the style, and `Style::fit_cover`, `fit_fill`, `fit_scale_down` and `fit_none` pick another fit.
    /// `Style::pixelated` samples the nearest pixel, and `Style::opacity` draws the picture with its background, border
    /// and shadow translucent. A style with one of these on an element that is no picture fails the frame with
    /// `InvalidElementExt`. Premultiplied means each color channel is already multiplied by the alpha, unlike the
    /// straight alpha of a `Style` color, and `to_pixel` turns a `Style` color into a pixel. In a guest the slice is
    /// written as its address and has to live until `render()` returns, so it lives in `.rodata`, `.data`, `.bss` or
    /// the heap, because the Host reads no slice on the stack. A slice of another length, or one of `width` and
    /// `height` at 0 with the other above 0, fails the frame with `InvalidPixels`, and both at 0 read the slice as the
    /// file of `image_bytes`. The pixels of all the pictures of one frame add up to at most 16 MB, and more fails the
    /// frame with `PixelScratchOverflow`. The Host copies the pixels when `render()` returns and draws that copy until
    /// the next `render()`, so a buffer changed in place shows the change from the next frame on. The Host keeps each
    /// picture in an image on the GPU and uploads it again only after a `render()`. A picture wider or taller than the
    /// largest image of the GPU stays undrawn and adds one to the `dropped` row of DevTools. Every GPU takes at least
    /// 4,096 pixels a side, and desktop GPUs 16,384 or more. A pane shows up to 4,096 pictures at once, and of the new
    /// pictures of one frame it shows the first 256 in that frame and the others in the frames after it. A canvas
    /// painted in device pixels sets a size or an expand on its box, `Style::fit_fill` and `Style::pixelated`, and
    /// takes its buffer size from the `dev_inner_w` and `dev_inner_h` of its `WatchEntry`, because a box sized by its
    /// buffer would grow with each frame.
    /// `alt` describes the picture, as in `image_bytes`.
    pub fn pixels(&mut self, style: impl IntoStyle, pixels: &[[u8; 4]], width: u16, height: u16, alt: impl TextSource) {
        let alt = self.write_label(alt);
        let mut style = style.into();
        style.ext.image_size = u32::from(width) | u32::from(height) << 16;
        style.ext.image_alt = [alt.offset, alt.len];
        let image_size = style.ext.image_size;
        let mut element = self.build_picture_element(style);
        // A paint or a bound with no room leaves its element in the frame, and a picture with no record fails Pass 0, so a
        // sized picture whose record found no room ends the frame
        self.overflow |= element.ext_index == 0 && image_size != 0;
        if !self.overflow && !self.sink.borrow_picture(&mut element, pixels.as_flattened()) {
            self.overflow = true;
        }
        self.emit(element);
    }

    /// Emits a picture from the bytes of a PNG, JPEG or WebP file. The element takes the size the header of the file
    /// gives, turned by its EXIF orientation, in logical pixels, and the fits, `Style::pixelated` and `Style::opacity`
    /// of `pixels` apply. A style without a fit, a sampler or an opacity does not add an image block, and a style
    /// baked with `bake` gives every picture of a loop one record.
    /// In a guest the slice is written as its address, as in `pixels`, so it lives in `.rodata`, `.data`, `.bss` or the
    /// heap. The Host reads the header of bytes in `.rodata` once, and of other bytes again whenever they change.
    /// Bytes the Host cannot read draw the broken image, the `bg` of the style in the box with a natural size of 0 by 0,
    /// and add a line to the log and to the Network tab of DevTools. Until its pixels are decoded a picture shows the
    /// `bg` of the style, and a file in `.rodata` of 64 KB or less can decode in the frame that brings it. A slice outside
    /// those sections fails the frame with `EncodedImageOutOfBounds`. The Host keeps a copy of the files outside
    /// `.rodata` to compare them, at most 16 MiB for one pane, past which the frame fails with `EncodedImageOverflow`.
    ///
    /// `alt` describes the picture for assistive technology, and `""` marks a decoration. It takes any `TextSource`,
    /// under the lifetime rules of `text`. This version does not display it.
    ///
    /// ```
    /// # use nak_ui::{ElementSink, Style, Ui};
    /// # fn render<S: ElementSink>(ui: &mut Ui<S>, photo: &'static [u8]) {
    /// ui.image_bytes(Style::new().w(320), photo, "A lighthouse at dusk");
    /// # }
    /// ```
    pub fn image_bytes(&mut self, style: impl IntoStyle, bytes: &[u8], alt: impl TextSource) {
        let alt = self.write_label(alt);
        let style = if alt.len == 0 {
            style.into_style(self)
        } else {
            self.bake_with_alt(style.into(), alt)
        };
        let mut element = self.build_picture_element(style);
        if !self.overflow && !self.sink.borrow_picture(&mut element, bytes) {
            self.overflow = true;
        }
        self.emit(element);
    }

    /// Emits a picture fetched from the View's origin at `path` (a PNG, JPEG, or WebP file), with the description `alt`
    /// of `image_bytes`. The same fit modes, `Style::pixelated`, and `Style::opacity` as `pixels` apply.
    ///
    /// `path` accepts any `TextSource`, as in `text` (such as a literal, `format_args!`, or a tuple like
    /// `("/photos/", id, ".webp")`), and must start with `/`. A `?query` stays part of the path, while a `#fragment`
    /// is stripped.
    ///
    /// When the app carries a signed asset index (`nak-pack --assets`) listing `path`, the picture takes its indexed size
    /// as soon as the index is verified. Otherwise it has a natural size of 0 by 0 and shows the style's `bg` until the
    /// file header arrives, then takes the size reported by the header. Setting `Style::w` and `Style::h`, packing with
    /// `--assets`, or passing known dimensions with `image_path_sized` avoids layout shift while pictures load. Fetches
    /// do not carry credentials, so private pictures should use a signed path issued by the server in an authenticated
    /// `Query`.
    ///
    /// In a guest, borrowed strings are stored by address and read by Pass 0 after `render()` returns. String literals
    /// and `static`s work directly, while a `&str` pointing to the call stack or outside guest memory fails the frame
    /// with `EncodedImageOutOfBounds`. Characters, integers, `format_args!`, and tuple parts (including stack `&str`s
    /// inside tuples) are copied into the Frame Arena automatically. Reusing a mutable buffer in `.data`, `.bss`, or
    /// the heap across multiple `image_path` calls in one frame gives every leaf that buffer's final bytes. Paths in a
    /// frame count against its text budget.
    ///
    /// A path that is empty, exceeds `MAX_ROUTE_BYTES` (4096 bytes), is not valid UTF-8, or fails path syntax checks
    /// draws the broken image (the style's `bg` in the box, natural size 0 by 0) with a row in the Network tab of
    /// DevTools, without failing the frame. The same applies when the View has no origin, the file cannot be fetched or
    /// decoded, or its bytes differ from the length or SHA-256 in the app's signed asset index.
    pub fn image_path(&mut self, style: impl IntoStyle, path: impl TextSource, alt: impl TextSource) {
        self.image_path_sized(style, path, 0, 0, alt);
    }

    /// Emits a picture fetched from the View's origin at `path`, as `image_path` does, using `width` by `height` in
    /// logical pixels as its initial natural size (for example, dimensions sent by a server alongside a dynamic path).
    /// While the file is pending, the picture lays out at that size until the app's signed asset index or the file
    /// header provides the size the Host measured. If the path is invalid, the View has no origin, the file cannot be
    /// fetched or decoded, or its bytes fail the signed asset index check, it draws the broken image with a natural size
    /// of 0 by 0. If either `width` or `height` is 0, the picture starts at 0 by 0 as in `image_path`.
    ///
    /// Each size other than the last one writes a new extension record, as `pixels` does.
    #[inline]
    pub fn image_path_sized(
        &mut self,
        style: impl IntoStyle,
        path: impl TextSource,
        width: u16,
        height: u16,
        alt: impl TextSource,
    ) {
        let size_word = if width != 0 && height != 0 {
            u32::from(width) | u32::from(height) << 16
        } else {
            0
        };
        let alt = self.write_label(alt);
        let style = if alt.len != 0 {
            let source = IMAGE_SOURCE_PATH << IMAGE_SOURCE_SHIFT;
            let mut style = style.into().with_image_mode(source, IMAGE_SOURCE_MASK);
            style.ext.image_size = size_word;
            self.bake_with_alt(style, alt)
        } else {
            let style = style.into_path_style(self);
            if size_word == 0 {
                style
            } else {
                self.find_sized_path_record(style, size_word)
            }
        };
        self.emit_path_picture(style, path);
    }

    /// Writes `style`'s extension record into the frame's ext table once and returns a plain `Style` referencing it.
    /// Call before a loop to share paints, bounds, or weights across every iteration without per-element ext writes.
    /// If `style` adds no new extension fields (for example, a `Style::when` whose condition was `false`), it preserves
    /// the existing record reference and writes nothing.
    #[inline(always)]
    pub fn bake(&mut self, style: Style<Ext>) -> Style {
        let Style { element, ext } = style;
        let base_ext_index = element.ext_index;
        let has_more_than_paints = (ext.min_w | ext.max_w | ext.min_h | ext.max_h | ext.line_gap_plus_one | ext.grow)
            != 0
            || (ext.view[0] | ext.view[1]) != 0
            || (ext.cq_track | ext.cq_lengths[3] | ext.offset_mask) != 0
            || (ext.cursor | ext.border_sides | ext.cq_name | ext.cq_of) != 0
            || ext.drag_capture
            || ext.keeps_scroll
            || ext.has_virtual_list
            || (ext.image_size | ext.image_mode | ext.image_alt[1]) != 0;
        if !has_more_than_paints && ext.hover.is_none() && ext.active.is_none() {
            return Style { element, ext: () };
        }
        let ext_index = if base_ext_index == 0 && !has_more_than_paints {
            let hover = ext.hover.unwrap_or(Paint::NONE);
            let active = ext.active.unwrap_or(Paint::NONE);
            self.write_paint(hover, active, true)
        } else {
            let merged = merge_ext_record(self.sink.ext_table(), base_ext_index, ext);
            match merged.words.get(..merged.len) {
                Some(record @ [mask, ..]) if !self.overflow => {
                    let ext_index = self.sink.write_ext(record);
                    if ext_index == 0 {
                        core::hint::cold_path();
                        self.overflow |= (*mask & EXT_MORE) != 0;
                    }
                    ext_index
                }
                _ => 0,
            }
        };
        Style { element, ext: () }.ext(ext_index)
    }

    /// Emits a button `BUTTON_HEIGHT` pixels tall with `label` at `BUTTON_FONT_SIZE` pixels in the colors of
    /// `variant`. Passing `DISABLED_ID` as `id` emits a disabled button. `label` is any `TextSource`, as in `text`.
    pub fn button(&mut self, id: u64, label: impl TextSource, variant: Variant) {
        let style = self.style_button(id, variant);
        self.text(style, label);
    }

    /// Emits a square button in the colors of `variant` with the `icon::*` character `icon` at `ICON_FONT_SIZE`
    /// pixels. Any other character emits an empty button.
    /// Passing `DISABLED_ID` as `id` emits a disabled button, as in `style_button`.
    pub fn icon_button(&mut self, id: u64, icon: char, variant: Variant) {
        let style = self.style_icon_button(id, variant);
        self.text(style, icon_text(icon));
    }

    /// Emits `Ui::button` in `state`. A `ButtonState::Ready` button is `Ui::button` as it is. A busy or a successful
    /// button keeps the size of the ready one, does not take a press or the focus, and shows the plain arrow.
    pub fn button_with_state(&mut self, id: u64, label: impl TextSource, variant: Variant, state: ButtonState) {
        if state == ButtonState::Ready {
            self.button(id, label, variant);
            return;
        }
        let label = self.write_label(label);
        self.emit_state_button(BUTTON_STYLE, label, variant, state);
    }

    /// Emits `Ui::icon_button` in `state`, as `button_with_state` emits `Ui::button`.
    pub fn icon_button_with_state(&mut self, id: u64, icon: char, variant: Variant, state: ButtonState) {
        if state == ButtonState::Ready {
            self.icon_button(id, icon, variant);
            return;
        }
        let label = self.write_label(icon_text(icon));
        self.emit_state_button(to_icon_button(BUTTON_STYLE), label, variant, state);
    }

    /// Emits a tab of the Host window bar `width` pixels wide with `id`. With `dot_colors`, draws three 6 pixel dots in
    /// a triangle before `label` from 31 pixels wide, or from 55 on the active tab. Draws `label` in the width
    /// `calculate_tab_label_width` leaves when above 0, cut with `…` when wider. Adds a close button with `close_id`
    /// on the active tab or when `width` is 80 pixels or more. The active tab is the one with an `active_fill`, the
    /// color of its box.
    pub fn tab(
        &mut self,
        id: u64,
        close_id: u64,
        label: &str,
        width: u16,
        active_fill: Option<u32>,
        dot_colors: Option<[u32; 3]>,
    ) where
        S: HostSink,
    {
        let palette = self.palette;
        let active = active_fill.is_some();
        let tab = BUTTON_STYLE
            .control_id(id)
            .row()
            .w(width)
            .pad_xy(TAB_PADDING, 0)
            .gap(TAB_GAP)
            .with_role(ROLE_TAB);
        let tab = if let Some(fill) = active_fill {
            tab.bg(fill).selected(true)
        } else {
            self.bake(tab.hover(Paint::new().bg(palette.surface_hover)))
        };
        let label_color = if active { palette.text } else { palette.text_muted };
        let shows_close = active || width >= CLOSABLE_TAB_MIN_WIDTH;
        let label_width = calculate_tab_label_width(width, active, dot_colors.is_some());
        let dot_colors = dot_colors.filter(|_| has_tab_dots(width, active));
        self.container(tab, |ui| {
            if let Some(colors) = dot_colors {
                let [top, left, right] = colors;
                let dot = |color| {
                    Style::new()
                        .w(TAB_DOT_SIZE)
                        .h(TAB_DOT_SIZE)
                        .radius(TAB_DOT_SIZE.div_ceil(2))
                        .bg(color)
                };
                let column = Style::new().col().center_cross().gap(TAB_DOT_GAP);
                ui.container(column, |ui| {
                    ui.element(dot(top));
                    ui.container(Style::new().row().gap(TAB_DOT_GAP), |ui| {
                        ui.element(dot(left));
                        ui.element(dot(right));
                    });
                });
            }
            if label_width > 0 {
                let label_style = Style::new()
                    .w(label_width)
                    .ellipsis()
                    .font_size(TAB_FONT_SIZE)
                    .text_color(label_color);
                ui.text(label_style, label);
            }
            if !shows_close {
                return;
            }
            let close = ui
                .style_button(close_id, Variant::Ghost)
                .w(TAB_CLOSE_SIZE)
                .h(TAB_CLOSE_SIZE)
                .pad(0)
                .radius(4)
                .font_size(TAB_CLOSE_FONT_SIZE);
            ui.text(close, icon_text(icon::CLOSE));
        });
    }

    /// Emits a single-line text input backed by `buffer` using `style_text_field` (see `text_input` for full rules).
    pub fn text_field<'a>(
        &'a mut self,
        id: u64,
        buffer: &mut impl TextInputBuffer,
        placeholder: &'a str,
    ) -> TextInput<'a, 'p, S> {
        let style = self.style_text_field(id);
        self.text_input(style, buffer, placeholder)
    }

    /// Emits a multi-line text input backed by `buffer` using `style_text_area` (see `text_input` for full rules).
    /// `Enter` inserts a newline, and `Ctrl+Enter` submits.
    pub fn text_area<'a>(
        &'a mut self,
        id: u64,
        buffer: &mut impl TextInputBuffer,
        placeholder: &'a str,
    ) -> TextInput<'a, 'p, S> {
        let style = self.style_text_area(id);
        self.text_input(style, buffer, placeholder)
    }

    /// Emits a text input backed by `buffer` using a style from `style_text_field` or `style_text_area`, displaying
    /// `placeholder` when empty and unfocused, and returns a `TextInput` that emits it once it is dropped, so
    /// `.read_only()` and `.invalid(..)` follow on the same line.
    ///
    /// User edits since the previous `render()` are applied to `buffer` before emitting (unless already modified earlier
    /// in this frame). `id` must be unique within the frame and other than `0`, or Pass 0 rejects the frame. A field
    /// with `DISABLED_ID` shows its text faded and takes no focus, and any number of them may share a frame. In a
    /// guest, `buffer` is a `nak_sdk::TextBuffer` living in `.data`, `.bss`, or the heap (stack buffers fail with
    /// `InvalidTextInput`). Without `wrap`, line breaks in `buffer` are stripped on display. A disabled text area does
    /// not scroll, so a long text that stays as it is goes into a field with `.read_only()`.
    pub fn text_input<'a>(
        &'a mut self,
        style: impl IntoStyle,
        buffer: &mut impl TextInputBuffer,
        placeholder: &'a str,
    ) -> TextInput<'a, 'p, S> {
        let mut style = style.into_style(self).text_input_leaf();
        style.element.text_color = self.pick_text_color(style.has_text_color(), style.element.text_color);
        self.apply_text_splice(style.element.id, buffer);
        style.element.text_offset = buffer.address();
        style.element.text_len = buffer.capacity();
        TextInput {
            ui: self,
            style,
            is_empty: buffer.is_empty(),
            is_invalid: false,
            placeholder,
        }
    }

    /// Host-only text input that stores a copy of `text` directly in the frame. Guests should use `text_field`.
    pub fn text_field_copy(&mut self, style: impl IntoStyle, text: &str)
    where
        S: HostSink,
    {
        let style = style.into_style(self).text_input_leaf();
        self.text(style, text);
    }

    /// Host-only text input of a page that owns its text, which shows `placeholder` while `text` is empty and the field
    /// does not have the focus. The Host records it as a field of the frame that holds at most `capacity` bytes, so the
    /// focus, the keys, the selection, the clipboard and undo act on it as on a field of a guest. A field with the id 0 or
    /// `DISABLED_ID` is not recorded.
    pub fn host_text_field(&mut self, style: impl IntoStyle, text: &str, capacity: u32, placeholder: &str)
    where
        S: HostSink,
    {
        let mut style = style.into_style(self).text_input_leaf();
        style.element.text_color = self.pick_text_color(style.has_text_color(), style.element.text_color);
        if !self.sink.borrow_text(&mut style.element, text) {
            self.overflow = true;
            return;
        }
        let index = self.count;
        self.emit_field_box(style, text.is_empty(), placeholder);
        if self.count > index {
            self.sink.record_text_input(index, capacity);
        }
    }

    /// Host-only square, hue strip, and optional alpha strip of a color picker, without its swatch and hex field.
    /// The parts use ids `id`, `id + 1`, and `id + 2`, and the page supplies the updated `rgba` on its next frame.
    pub fn host_color_surface(&mut self, id: u64, rgba: u32, has_alpha: bool)
    where
        S: HostSink,
    {
        // @PERF The three calls are written out here too. With one function for both, the code of `color_picker` in an
        // app changed
        self.container(Style::new().expand_w().gap(COLOR_PART_GAP), |ui| {
            ui.emit_color_part(id, rgba, COLOR_FIELD_SQUARE);
            ui.emit_color_part(id, rgba, COLOR_FIELD_HUE);
            if has_alpha {
                ui.emit_color_part(id, rgba, COLOR_FIELD_ALPHA);
            }
        });
    }

    /// Emits a container like `container` whose lengths, offset and paint are device pixels the Host took from a box it
    /// solved, which the Host draws as written at every scale. The elements `children` emits are logical pixels.
    pub fn device_px_container(&mut self, style: impl IntoStyle, children: impl FnOnce(&mut Self))
    where
        S: HostSink,
    {
        let index = self.count;
        self.container(style, |ui| {
            if ui.count > index {
                ui.sink.mark_device_px_element(index);
            }
            children(ui);
        });
    }

    /// Copies `text` like `text_copy`, marking its lengths and font size as Host device pixels so it renders unscaled
    /// at any display scale.
    pub fn device_px_text(&mut self, style: impl IntoStyle, text: &str)
    where
        S: HostSink,
    {
        let index = self.count;
        self.text_copy(style, text);
        if self.count > index {
            self.sink.mark_device_px_element(index);
        }
    }

    /// Emits a small rounded label in the color of `tone` over a faint fill of that color.
    /// A badge does not take a press. For one that does, pass `ui.style_badge(tone).id(id).takes_pointer()` to `ui.text`.
    pub fn badge(&mut self, label: impl TextSource, tone: Tone) {
        self.text(self.style_badge(tone), label);
    }

    /// Emits a row as wide as its parent with `text` over a fill of the color of `tone`, a warning icon first for
    /// `Tone::Warning` and `Tone::Danger`, and the elements `actions` emits at its end.
    pub fn banner(&mut self, tone: Tone, text: impl TextSource, actions: impl FnOnce(&mut Self)) {
        let message = self.write_label(text);
        self.emit_banner(tone, message, actions);
    }

    /// Emits a line one pixel tall in `Palette::border` across the width of a column.
    pub fn separator(&mut self) {
        self.element(Style::new().expand_w().h(1).bg(self.palette.border));
    }

    /// Emits an empty element that takes the free width of a row, pushing the siblings after it to the end of the row.
    pub fn spacer(&mut self) {
        self.element(Style::new().expand_w());
    }

    /// Emits a top-layer backdrop (`backdrop_id`) covering its parent's border box with a centered dialog panel of `width`
    /// logical pixels for `children`. Emit directly under the root so the backdrop covers the View above the page and any
    /// earlier top layers. A panel taller or wider than the View starts at the top left of the backdrop, which then
    /// scrolls.
    ///
    /// A press on the backdrop and `Esc` emit `EVENT_DISMISSED` for `backdrop_id`, so `frame.is_dismissed(backdrop_id)`
    /// covers both. A press in the panel or on a scrollbar of the backdrop does not.
    pub fn modal(&mut self, backdrop_id: u64, width: u16, children: impl FnOnce(&mut Self)) {
        let backdrop = Style::new()
            .top_layer()
            .layer_inside()
            .expand_w()
            .expand_h()
            .scroll_y()
            .scroll_x()
            .center_main()
            .center_cross()
            .pad(MODAL_MARGIN)
            .no_select()
            .bg(with_alpha(self.palette.bg, MODAL_BACKDROP_ALPHA))
            .id(backdrop_id);
        let panel = self
            .style_panel()
            .w(width)
            .pad(16)
            .gap(12)
            .id(child_id(backdrop_id, MODAL_PANEL))
            .takes_pointer()
            .with_role(ROLE_DIALOG)
            .a11y(A11Y_MODAL);
        self.container(backdrop, |ui| {
            ui.container(panel, children);
        });
    }

    /// Attaches a Host-managed tooltip with `text` to the preceding sibling (or, if called first inside a container, to
    /// that container). After a brief hover delay or keyboard focus on the anchor, the Host shows the tooltip centered
    /// below it and hides it when the pointer leaves or a press or key arrives, with zero guest `render()` calls.
    /// Emits a single `ROLE_TOOLTIP` element wrapped at 320 logical pixels. Pointer presses pass through to underlying
    /// elements.
    pub fn tooltip(&mut self, text: impl TextSource) {
        let palette = self.palette;
        let style = Style::new()
            .hover_layer()
            .layer_align_center()
            .no_select()
            .wrap()
            .pad_xy(TOOLTIP_PADDING_X, TOOLTIP_PADDING_Y)
            .radius(TOOLTIP_RADIUS)
            .font_size(TOOLTIP_FONT_SIZE)
            .bg(palette.surface)
            .border(palette.border, 1)
            .text_color(palette.text)
            .with_role(ROLE_TOOLTIP)
            .ext(self.declare_tooltip_bounds());
        let anchor = self.find_layer_anchor();
        let parent = mem::replace(&mut self.current_parent, anchor);
        self.text(style, text);
        self.current_parent = parent;
    }

    /// Emits a standalone `icon::*` glyph (`ICON_FONT_SIZE` pixels, `palette.text_muted`, brightening to
    /// `palette.text` on hover) with a Host-managed tooltip carrying `text`. Unlike [`Ui::icon_button`], it does not
    /// draw a button box or a pointer cursor and does not take clicks or keyboard focus. Any character outside
    /// `icon::*` emits an empty anchor.
    pub fn icon_tooltip(&mut self, icon: char, text: impl TextSource) {
        let palette = self.palette;
        let style = Style::new()
            .font_size(ICON_FONT_SIZE)
            .text_color(palette.text_muted)
            .no_select()
            .takes_pointer()
            .hover(Paint::new().text_color(palette.text));
        self.text(style, icon_text(icon));
        self.tooltip(text);
    }

    /// Emits a top-layer panel (`id`) anchored 4 pixels below the preceding sibling (or parent container if called first,
    /// matching `tooltip`), aligned to its start edge, and populates it with `children`. The Host automatically flips it
    /// above or clamps it inside the View when space is tight, and emits `EVENT_DISMISSED` for `id` on an outside press
    /// or `Esc`. Clicking the anchor while open dismisses the popover without clicking the anchor, so opening on
    /// `frame.clicked_id() == anchor` and closing on `frame.is_dismissed(id)` toggles it.
    pub fn popover(&mut self, id: u64, children: impl FnOnce(&mut Self)) {
        let panel = self
            .style_panel()
            .top_layer()
            .pad(POPUP_PADDING)
            .shadow(POPUP_SHADOW)
            .id(id)
            .offset(0, POPUP_GAP);
        self.emit_layer(panel, children);
    }

    /// Emits a `popover` menu (`ROLE_MENU`) holding a vertical column of `menu_item` elements that scrolls if clipped by
    /// the View. `ArrowUp`, `ArrowDown`, `Home`, and `End` move focus across its items.
    pub fn dropdown(&mut self, id: u64, children: impl FnOnce(&mut Self)) {
        let menu = self.style_menu(id).offset(0, POPUP_GAP);
        self.emit_layer(menu, children);
    }

    /// Emits a full-width menu item with `label` inside a `dropdown` or `context_menu`. Clicking it triggers `id`.
    pub fn menu_item(&mut self, id: u64, label: impl TextSource) {
        let style = self.style_menu_item(id);
        self.text(style, label);
    }

    /// Base `Style` for `menu_item` (`ROLE_MENU_ITEM`): a full-width, start-aligned ghost button row.
    pub fn style_menu_item(&mut self, id: u64) -> Style {
        self.style_button(id, Variant::Ghost)
            .row()
            .start_main()
            .expand_w()
            .pad_xy(MENU_ITEM_PADDING_X, 0)
            .with_role(ROLE_MENU_ITEM)
    }

    /// Emits a select button (`id`) showing the truncated `labels[selected]` and a chevron. When `is_open` is `true`,
    /// also emits a matching-width `ROLE_LISTBOX` dropdown below it containing one `ROLE_OPTION` per label, with
    /// `A11Y_SELECTED` on the active option.
    ///
    /// `frame.update_select` in `nak-sdk` opens and closes the dropdown and updates the selection at the top of
    /// `render()`. Label slices follow `text` lifetime rules (must outlive `render()`). A select with `DISABLED_ID`
    /// does not open. Returns a `Select` that emits it once it is dropped, so `.invalid(..)` follows on the same line.
    pub fn select<'a>(
        &'a mut self,
        id: u64,
        labels: &'a [&'a str],
        selected: usize,
        is_open: bool,
    ) -> Select<'a, 'p, S> {
        Select {
            ui: self,
            id,
            labels,
            selected,
            is_open,
            is_invalid: false,
        }
    }

    /// Emits a top-layer menu (`id`, behaving like `dropdown`) at the point where the Host opened the context menu of the
    /// View (`LAYER_AT_CONTEXT_POINT`), flipped and clamped inside the View, under any parent. Write it while
    /// `nak_sdk::Frame::is_context_menu_open` returns `true` for the element with `Style::takes_right_click`.
    pub fn context_menu(&mut self, id: u64, children: impl FnOnce(&mut Self)) {
        let mut menu = self.style_menu(id);
        menu.element.layout_flags |= LAYER_AT_CONTEXT_POINT;
        self.container(menu, children);
    }

    /// Emits a switch, on when `on`, with `label` to its right. A press anywhere on the row clicks `id`, and the guest
    /// flips its state when `frame.clicked_id() == id`. Passing `DISABLED_ID` as `id` emits a disabled toggle. The
    /// switch is `TOGGLE_WIDTH` by `TOGGLE_HEIGHT` pixels, and an empty `label` emits the switch without a label beside
    /// it. Over an enabled toggle the Host shows the `Pointer` and paints the switch in its hover color, and in its
    /// pressed color while the row is pressed.
    pub fn toggle(&mut self, id: u64, label: impl TextSource, on: bool) {
        let label = self.write_label(label);
        self.emit_toggle(id, label, on);
    }

    /// Emits a box `CHECKBOX_SIZE` pixels square, filled and with a check mark when `checked`, with `label` to its
    /// right. A press anywhere on the row clicks `id`, and the guest flips its state when `frame.clicked_id() == id`.
    /// Passing `DISABLED_ID` as `id` emits a disabled checkbox. The box takes the colors and the hover of the switch of
    /// `toggle`, and an empty `label` emits the box without a label beside it.
    pub fn checkbox(&mut self, id: u64, label: impl TextSource, checked: bool) {
        let label = self.write_label(label);
        self.emit_checkbox(id, label, checked);
    }

    /// Emits one choice of a choice group (`ROLE_RADIO`, `A11Y_TOGGLED` when `selected`), in the primary colors when
    /// `selected` and as a ghost button otherwise. Passing `DISABLED_ID` as `id` emits a disabled choice. Put the
    /// choices inside a container with `style_choice_group` or `Style::radio_group` so `Tab` stops once on the group
    /// and the arrow keys move and select.
    #[inline]
    pub fn choice(&mut self, id: u64, label: impl TextSource, selected: bool) {
        let style = self.style_choice(id, selected);
        self.text(style, label);
    }

    /// Emits a round box with a dot when `selected` and `label` to its right, in the colors of `checkbox`, that clicks
    /// `id`. The radios of one choice go inside `Style::radio_group`, where `Tab` stops once and the arrows move and
    /// select.
    pub fn radio(&mut self, id: u64, label: impl TextSource, selected: bool) {
        let label = self.write_label(label);
        self.emit_radio(id, label, selected);
    }

    /// Emits a slider `SLIDER_HEIGHT` pixels tall spanning its parent's width, with its thumb at `permille` (`0..=1000`).
    /// The Host computes a new value on press, drag, and focused keys, and this call writes that value into `permille`
    /// before drawing so the slider shows it in the same frame. Arrows move by 10, page keys by 100, and `Home`/`End`
    /// jump to the ends.
    pub fn slider(&mut self, id: u64, permille: &mut u16) {
        if let Some(value) = self.sink.find_changed_value(id) {
            *permille = value as u16;
        }
        let at = if *permille > PERMILLE_MAX {
            PERMILLE_MAX
        } else {
            *permille
        };
        let keys = [
            at.saturating_sub(SLIDER_STEP),
            add_permille(at, SLIDER_STEP),
            at.saturating_sub(SLIDER_PAGE_STEP),
            add_permille(at, SLIDER_PAGE_STEP),
        ];
        self.emit_slider(id, at, keys, iter::empty());
    }

    /// Emits a stepped slider over `values` at `index`, returning a `SliderSteps` builder that emits on drop so
    /// `.evenly()`, `.suffix("%")`, `.labels(&[..])`, and `.no_label()` can be chained. Each step renders a tick mark at
    /// its proportional position across the track (or evenly spaced with `.evenly()`), and the selected value sits to the
    /// right of the track in a box sized to the widest label. The Host computes the new position on press, drag, and
    /// focused keys. Arrows step by one, `Home`/`End` jump to the ends, and page keys pass through to the page. An empty
    /// `values` slice emits an empty slider.
    pub fn slider_steps<'a, T: Copy + Into<i32>>(
        &'a mut self,
        id: u64,
        index: &'a mut usize,
        values: &'a [T],
    ) -> SliderSteps<'a, 'p, S, T> {
        SliderSteps {
            ui: self,
            id,
            index,
            values,
            labels: &[],
            suffix: "",
            evenly: false,
            shows_value: true,
        }
    }

    /// Emits a color picker as wide as its parent with a swatch and hex field, returning a `ColorPicker` builder that
    /// emits on drop so `.alpha()` can be chained. The Host computes the color on press, drag, and focused keys, and
    /// drop writes it into `color` before drawing. The picker reserves four consecutive ids (`id` square, `id + 1` hue
    /// strip, `id + 2` alpha strip, `id + 3` hex field even without `.alpha()`), so space pickers apart and keep `id`
    /// below `DISABLED_ID - 3`.
    pub fn color_picker<'a, C: ColorInput>(&'a mut self, id: u64, color: &'a mut C) -> ColorPicker<'a, 'p, S, C> {
        ColorPicker {
            ui: self,
            id,
            color,
            has_alpha: false,
        }
    }

    /// Emits a ghost header with a chevron and `label` that clicks `id`, and under it what `body` emits when
    /// `expanded`, in one column, as `<details>` holds `<summary>` and its content.
    pub fn disclosure(&mut self, id: u64, label: impl TextSource, expanded: bool, body: impl FnOnce(&mut Self)) {
        let label = self.write_label(label);
        let chevron = if expanded {
            icon::CHEVRON_DOWN
        } else {
            icon::CHEVRON_RIGHT
        };
        let header = self
            .style_button(id, Variant::Ghost)
            .row()
            .start_main()
            .expand_w()
            .gap(DISCLOSURE_GAP)
            .expanded(expanded);
        let text_color = header.element.text_color;
        self.container(Style::new().expand_w(), |ui| {
            ui.container(header, |ui| {
                let icon = Style::new().font_size(ICON_FONT_SIZE).text_color(text_color);
                ui.text(icon, icon_text(chevron));
                let text = Style::new().font_size(BUTTON_FONT_SIZE).text_color(text_color);
                ui.emit_label(text, label);
            });
            if expanded {
                let content = Style::new()
                    .expand_w()
                    .pad_xy(DISCLOSURE_BODY_PADDING_X, DISCLOSURE_BODY_PADDING_Y)
                    .gap(DISCLOSURE_BODY_GAP);
                ui.container(content, body);
            }
        });
    }

    /// Emits `label` as a link that clicks `id`, underlined over `style`. A style without a text color takes
    /// `palette.accent`, using `palette.accent_hover` on hover and press. Inside a `paragraph`, it flows as an
    /// inline run.
    pub fn link(&mut self, id: u64, style: impl IntoStyle, label: impl TextSource) {
        let style = self.merge_link_style(id, style);
        self.text(style, label);
    }

    /// Emits `label` as `link` does, as a link that opens `target` the way `with_link` describes. Two links to one
    /// target take two ids, so each is a Tab stop with its own hover.
    pub fn link_to(&mut self, id: u64, style: impl IntoStyle, label: impl TextSource, target: impl TextSource) {
        let style = self.merge_link_style(id, style);
        let style = self.with_link(id, style, target);
        self.text(style, label);
    }

    /// Emits a bar 8 pixels tall filled in the color of `tone`.
    /// The track fills the width its parent gives it, and the fill takes `permille` thousandths of the track. A
    /// `permille` above 1000 fills the whole track.
    // @PERF Flat track and fill emissions avoid a container closure in tight guest loops
    #[inline]
    pub fn progress_bar(&mut self, permille: u16, tone: Tone) {
        let palette = self.palette;
        let track = Style::new()
            .expand_w()
            .h(PROGRESS_BAR_HEIGHT)
            .radius(PROGRESS_BAR_RADIUS)
            .bg(palette.surface_hover)
            .with_role(ROLE_PROGRESS);
        let fill = Style::new()
            .w_permille(permille)
            .h(PROGRESS_BAR_HEIGHT)
            .radius(PROGRESS_BAR_RADIUS)
            .bg(palette.tone_color(tone));
        let index = self.count;
        self.element(track);
        let parent = self.current_parent;
        self.current_parent = index;
        self.element(fill);
        self.current_parent = parent;
    }

    /// Returns a `ResizeHandle` that emits a `14 px` wide vertical strip with the `ColResize` cursor and pointer drag
    /// capture once it is dropped, so `.no_grip()` and `.grip(icon)` follow on the same line. The handle lights in
    /// `palette.accent` while it is hovered and while it is pressed, a drag outside it included. Its icon is
    /// `icon::RESIZE_X`.
    pub fn resize_edge_x(&mut self, id: u64) -> ResizeHandle<'_, 'p, S> {
        ResizeHandle::new(self, id, ResizeSide::EdgeX)
    }

    /// Returns a `ResizeHandle` that emits a `14 px` tall horizontal strip with the `RowResize` cursor and pointer drag
    /// capture once it is dropped, lit as `resize_edge_x` is. Its icon is `icon::RESIZE_Y`.
    pub fn resize_edge_y(&mut self, id: u64) -> ResizeHandle<'_, 'p, S> {
        ResizeHandle::new(self, id, ResizeSide::EdgeY)
    }

    /// Returns a `ResizeHandle` that emits a `20x20` overlay on the bottom right corner of its parent with the
    /// `NwseResize` cursor and pointer drag capture once it is dropped, lit as `resize_edge_x` is. Its icon is
    /// `icon::RESIZE_CORNER`.
    pub fn resize_corner(&mut self, id: u64) -> ResizeHandle<'_, 'p, S> {
        ResizeHandle::new(self, id, ResizeSide::Corner)
    }

    /// The `Style` of `button`, `BUTTON_HEIGHT` pixels tall with its text at `BUTTON_FONT_SIZE` pixels.
    /// For a button of another size, `let style = ui.style_button(id, variant).h(24).pad_xy(8, 0).font_size(12)` and
    /// then `ui.text(style, label)`.
    /// The Host paints the hover and the pressed `bg` of the variant, and `.hover(Paint::NONE)` and `.active(Paint::NONE)`
    /// remove them from a button with another `bg`.
    /// Passing `DISABLED_ID` gives a disabled button of the same size in the colors of its variant at `DISABLED_ALPHA`, with
    /// `Variant::Primary` in the colors of `Variant::Secondary`, since its label would not read on a faded fill. The Host
    /// shows the `NotAllowed` cursor over it without a hover or a pressed paint, and a press on it clicks nothing, the card
    /// around it included.
    pub fn style_button(&mut self, id: u64, variant: Variant) -> Style {
        let palette = self.palette;
        if id == DISABLED_ID {
            return style_disabled_button(palette, variant).ext(self.declare_disabled_cursor());
        }
        let [rest_bg, hover_bg, active_bg] = match variant {
            Variant::Primary => [palette.primary, palette.primary_hover, palette.primary_active],
            Variant::Secondary => [palette.surface, palette.surface_hover, palette.surface_active],
            Variant::Ghost => [TRANSPARENT, palette.surface_hover, palette.surface_active],
        };
        let slot = match variant {
            Variant::Primary => PRIMARY_PAINT,
            Variant::Secondary | Variant::Ghost => SURFACE_PAINT,
        };
        let hover = Paint::new().bg(hover_bg);
        let ext_index = self.declare_component_paint(slot, hover, Paint::new().bg(active_bg));
        let style = BUTTON_STYLE.control_id(id).bg(rest_bg).ext(ext_index);
        match variant {
            Variant::Primary => style.text_color(palette.on_primary),
            Variant::Secondary => style.text_color(palette.text).border(palette.border, 1),
            Variant::Ghost => style.text_color(palette.text),
        }
    }

    /// The `Style` of `icon_button`, a button in the colors of `variant` as wide as it is tall with the font of an icon.
    pub fn style_icon_button(&mut self, id: u64, variant: Variant) -> Style {
        to_icon_button(self.style_button(id, variant))
    }

    /// The `Style` of `badge` in the color of `tone`.
    pub fn style_badge(&self, tone: Tone) -> Style {
        let color = self.palette.tone_color(tone);
        Style::new()
            .center_main()
            .center_cross()
            .no_select()
            .h(BADGE_HEIGHT)
            .pad_xy(BADGE_PADDING_X, 0)
            .radius(BADGE_HEIGHT / 2)
            .font_size(BADGE_FONT_SIZE)
            .bg(with_alpha(color, TONE_FILL_ALPHA))
            .border(color, 1)
            .text_color(color)
    }

    /// A rounded box in `Palette::card` with a border in `Palette::border`, for a card or a panel.
    pub fn style_panel(&self) -> Style {
        Style::new()
            .radius(PANEL_RADIUS)
            .bg(self.palette.card)
            .border(self.palette.border, 1)
    }

    /// The root container of a page, a vertically scrolling column filled with `Palette::bg`.
    pub fn style_page(&self) -> Style {
        Style::new().scroll_y().bg(self.palette.bg)
    }

    /// Muted text style (`Palette::text_muted`) for labels, hints, and captions.
    pub fn style_text_muted(&self) -> Style {
        Style::new().text_color(self.palette.text_muted)
    }

    /// Container `Style` for a group of `choice` buttons (`ROLE_RADIO_GROUP`), defaulting to a wrapping row.
    /// Pass it to `Ui::row` (or call `.row()`) to keep choices on a single line, or call `.row_or_col()` to stack one
    /// choice per line when the row overflows. Inside the group, `Tab` stops once on the selected choice and arrow keys
    /// move and activate choices. Uses `CHOICE_GROUP_SPACING` padding and gap, a 1 px border, and `CHOICE_GROUP_RADIUS`
    /// corners.
    pub fn style_choice_group(&self) -> Style {
        let mut style = Style::new()
            .center_cross()
            .gap(CHOICE_GROUP_SPACING)
            .pad(CHOICE_GROUP_SPACING)
            .radius(CHOICE_GROUP_RADIUS)
            .bg(self.palette.bg)
            .border(self.palette.border, 1)
            .radio_group();
        // Set the container mode directly without LAYOUT_TEXT_WRAP so `.row()` switches cleanly to a single row.
        style.element.layout_flags = with_container_mode(style.element.layout_flags, CONTAINER_WRAP_GREEDY);
        style
    }

    /// The `Style` of `choice` (`ROLE_RADIO`, with `A11Y_TOGGLED` when `selected`).
    #[inline]
    pub fn style_choice(&mut self, id: u64, selected: bool) -> Style {
        let (variant, a11y_flags) = if selected {
            (Variant::Primary, A11Y_TOGGLED)
        } else {
            (Variant::Ghost, 0)
        };
        self.style_button(id, variant)
            .pad_xy(CHOICE_PADDING_X, 0)
            .radius(CHOICE_RADIUS)
            .with_role(ROLE_RADIO)
            .a11y(a11y_flags)
    }

    /// Returns the `Style` of `link`, underlined in `palette.accent` (`palette.accent_hover` on hover and press),
    /// `ROLE_LINK`, and a pointer cursor. Text selection across the link includes its text.
    pub fn style_link(&mut self, id: u64) -> Style {
        self.merge_link_style(id, Style::new())
    }

    /// Gives `style` the ID, `ROLE_LINK`, and pointer cursor of a link that opens `target`, for a card, row, or image.
    /// It preserves the rest of the style (use `link_to` for styled text links). `target` accepts any `TextSource` and
    /// is copied, so it may live on the stack. A target starting with `/`, `?`, or `#` navigates within this app,
    /// `nak:/path` targets another app on the same server, and `nak://host/path` targets another server. A press and
    /// release over the element open `target` directly on the Host without setting `clicked_id`. On `DISABLED_ID`, the
    /// style carries neither a target nor a pointer cursor.
    ///
    /// ```
    /// # use nak_ui::{ElementSink, Style, Ui, item_id};
    /// # fn render<S: ElementSink>(ui: &mut Ui<S>, tag: &str) {
    /// let row = ui.with_link(item_id("tag", 0), Style::new().expand_w(), ("?tag=", tag));
    /// ui.row(row, |ui| ui.text_copy(Style::new(), tag));
    /// # }
    /// ```
    pub fn with_link(&mut self, id: u64, style: impl IntoStyle, target: impl TextSource) -> Style {
        let style = style.into_style(self).control_id(id).with_role(ROLE_LINK);
        if id == DISABLED_ID {
            return style;
        }
        let target = self.copy_text(target);
        // A length past 16 bits fails the frame, while the Host refuses one past `MAX_ROUTE_BYTES` for that link
        self.write_link_record(style, [target.offset, target.len.min(MAX_ROUTE_BYTES as u32 + 1)])
    }

    /// A field fills the width of its row and takes no width from its text, and its text sits on one line centered in its height.
    pub fn style_text_field(&self, id: u64) -> Style {
        self.style_text_input(id)
            .row()
            .center_cross()
            .h(BUTTON_HEIGHT)
            .pad_xy(TEXT_FIELD_PADDING, 0)
    }

    /// A text area fills the width of its row, wraps its lines at that width and grows with them unless the style sets a height.
    pub fn style_text_area(&self, id: u64) -> Style {
        self.style_text_input(id)
            .wrap()
            .pad_xy(TEXT_FIELD_PADDING, TEXT_AREA_PADDING_Y)
    }

    /// Whether the pointer is over an element `id` that takes the pointer or over a descendant
    /// inside it. An `id` of 0, `DISABLED_ID`, or an element that does not take the pointer reads
    /// false.
    /// Reading it asks the Host to call `render()` again whenever the pointer target changes, so
    /// a hover that only changes how an element looks goes into `Style::hover` without a
    /// `render()` call.
    /// The Host sends the target `id` under the pointer and the `id`s of up to
    /// `FRAME_HOVER_IDS - 1` ancestor targets, so an element with more named targets between it
    /// and the pointer reads false.
    /// The walk ends at a top layer, so the button a menu opened from reads false while the
    /// pointer is on the menu, and a guest that keeps a menu open on hover checks both `id`s.
    #[inline]
    pub fn is_hovered(&mut self, id: u64) -> bool {
        self.hover_wake_requested = true;
        id != 0 && self.hover_ids.contains(&id)
    }

    /// The width of the viewport in logical pixels, for a frame whose elements depend on it. Comparing it tells the Host at
    /// which widths this frame stays valid, so a branch on it runs `render()` again only when the width crosses a value it
    /// was compared with. A frame whose output depends on the width reads it in every frame, since a copy kept in the
    /// `App` from an earlier frame records no range.
    #[inline]
    pub fn viewport_width(&mut self) -> ViewportSize<'_> {
        ViewportSize {
            size: self.viewport[0],
            range: &mut self.valid_ranges[0],
        }
    }

    /// Like `viewport_width`, the height.
    #[inline]
    pub fn viewport_height(&mut self) -> ViewportSize<'_> {
        ViewportSize {
            size: self.viewport[1],
            range: &mut self.valid_ranges[1],
        }
    }

    /// Whether this frame called `is_hovered`. `nak_sdk` reads it when `render` returns.
    #[doc(hidden)]
    pub fn has_requested_hover_wake(&self) -> bool {
        self.hover_wake_requested
    }

    /// The elements written so far in this frame.
    #[doc(hidden)]
    pub fn element_count(&self) -> u32 {
        self.count
    }

    /// Whether a write found the Frame Arena full. The elements and the text written after that are dropped, and the
    /// Host draws the elements that fit with no error.
    /// A guest that writes more elements and text than `frame_arena_size` holds raises it in `nak_main!`.
    pub fn has_overflowed(&self) -> bool {
        self.overflow
    }

    /// Asks the Host to call `render()` again for the next frame the display shows. An animation asks in every frame
    /// it wants one more.
    pub fn request_redraw(&mut self) {
        self.redraw_requested = true;
    }

    /// Whether this frame called `request_redraw`.
    #[doc(hidden)]
    pub fn has_requested_redraw(&self) -> bool {
        self.redraw_requested
    }

    /// Asks the Host to call `render()` again once `nak_sdk::Frame::timestamp_us` has reached `timestamp_us`. The
    /// earliest time asked in a frame wins, and 0 asks for nothing.
    pub fn request_redraw_at(&mut self, timestamp_us: u64) {
        self.redraw_at_us = keep_earliest(self.redraw_at_us, timestamp_us);
    }

    /// The earliest time this frame passed to `request_redraw_at`, or 0.
    #[doc(hidden)]
    pub fn requested_redraw_at(&self) -> u64 {
        self.redraw_at_us
    }

    /// Asks the Host to call `render()` again once `nak_sdk::Frame::timestamp_us` has reached `timestamp_us`, also
    /// while the View is hidden, as `FrameContext::wake_at_us` describes. A clock in a title asks for the next second.
    /// The earliest time asked in a frame wins, and 0 asks for nothing.
    pub fn request_wake_at(&mut self, timestamp_us: u64) {
        self.wake_at_us = keep_earliest(self.wake_at_us, timestamp_us);
    }

    /// The earliest time this frame passed to `request_wake_at`, or 0.
    #[doc(hidden)]
    pub fn requested_wake_at(&self) -> u64 {
        self.wake_at_us
    }

    /// A guest asks in every frame it wants the keys and the mouse, and a click inside its View, or an Enter while its View
    /// is active and no control or text field in it has the focus, then sends them to it. That click or Enter never reaches
    /// the guest.
    /// The Host then locks and hides the pointer and sends every key, the text and the mouse motion as events, until
    /// Escape is held for 600 ms or the window loses the focus.
    pub fn request_capture(&mut self) {
        self.capture_requested = true;
    }

    /// Whether this frame called `request_capture`.
    #[doc(hidden)]
    pub fn has_requested_capture(&self) -> bool {
        self.capture_requested
    }

    /// The Host moves the focus to the text input `id` of this frame in the active View, when neither the address bar
    /// nor the capture holds the keys. An id that names no text input of the frame moves nothing.
    /// The caret goes after the last character with nothing selected, so typing adds to the text. Tab into a field
    /// selects all of its text.
    pub fn request_focus(&mut self, id: u64) {
        self.requested_focus = id;
    }

    /// Scrolls the element `id` emitted in this frame into view across its ancestor scroll containers (stopping at an
    /// enclosing top layer), aligned to the start edge with [`ScrollAlign::Start`] or the nearest edge with
    /// [`ScrollAlign::Nearest`].
    ///
    /// Takes effect during this frame's layout solve (gliding when smooth scrolling is enabled, while preserving any
    /// active glide or `stick_to_bottom` state that already lands the element in view). Passing `0`, `DISABLED_ID`, or an
    /// id absent from this frame is ignored. The last call in a frame wins, and a `#fragment` navigation in the same frame
    /// takes precedence. To jump to an unrendered row in a [`VirtualList`], call [`VirtualRows::scroll_to_row`].
    pub fn scroll_into_view(&mut self, id: u64, align: ScrollAlign) {
        if id == 0 || id == DISABLED_ID {
            return;
        }
        let flags = match align {
            ScrollAlign::Nearest => 0,
            ScrollAlign::Start => SQE_SCROLL_START,
        };
        self.sink.write_sqe(Sqe {
            user_data: id,
            op: OP_SCROLL_INTO_VIEW,
            flags,
            ..Sqe::default()
        });
    }

    /// The id this frame passed to `request_focus`, or 0.
    #[doc(hidden)]
    pub fn requested_focus(&self) -> u64 {
        self.requested_focus
    }

    /// Names the View in the tab and the window. A frame names it every time, the last call wins, and with no call the View
    /// shows the title of the manifest. `text` is copied, so it may live on the stack, and the Host shows the first 128
    /// bytes. A borrowed `&str` past 4096 bytes counts as no title.
    pub fn title(&mut self, text: impl TextSource) {
        self.title = self.copy_text(text);
    }

    /// The guest address and the bytes of the title of this frame, or `[0, 0]`.
    #[doc(hidden)]
    pub fn requested_title(&self) -> [u32; 2] {
        match self.title {
            WrittenText { offset: 0, .. } | WrittenText { len: 0, .. } => [0, 0],
            WrittenText { offset, len } => [offset, len],
        }
    }

    /// The widths and then the heights at which this frame stays valid, each `[min, end]` as `FrameContext::valid_w_min`
    /// and `valid_w_end` take them, with an end of 0 for no upper bound. `nak_sdk` reads them when `render` returns.
    pub fn valid_ranges(&self) -> [[u16; 2]; 2] {
        self.valid_ranges.map(|range| [range.min, range.end as u16])
    }

    /// Mutable access to the frame sink so `nak_sdk::net` can write request slices into the Frame Arena. Only the crate
    /// that defines the sink can build its `S::Key`.
    #[doc(hidden)]
    pub fn sink_mut(&mut self, _key: S::Key) -> &mut S {
        &mut self.sink
    }

    /// Ends the frame, marks element 0 as root when non-empty, and hands the sink back.
    #[doc(hidden)]
    pub fn into_sink(mut self) -> S {
        if self.count > 0 {
            self.sink.mark_root(self.count);
        }
        self.sink
    }

    // The panel of a menu with the id `id` in the top layer, a column that scrolls when the View cuts it
    fn style_menu(&self, id: u64) -> Style {
        self.style_panel()
            .top_layer()
            .scroll_y()
            .pad(POPUP_PADDING)
            .gap(MENU_GAP)
            .shadow(POPUP_SHADOW)
            .id(id)
            .with_role(ROLE_MENU)
    }

    // Writes `style` as a child of the anchor `find_layer_anchor` finds and `children` inside it
    fn emit_layer(&mut self, style: impl IntoStyle, children: impl FnOnce(&mut Self)) {
        let anchor = self.find_layer_anchor();
        let parent = mem::replace(&mut self.current_parent, anchor);
        self.container(style, children);
        self.current_parent = parent;
    }

    // The last element written at the level of the call, the child of the current parent with the highest index that is no
    // top layer, or the current parent when it has no such child yet. The climb goes up the parents of the last element, so
    // it takes a few steps of the depth whatever the size of that child, and a frame without layers pays nothing
    fn find_layer_anchor(&self) -> u32 {
        let parent = self.current_parent;
        let count = self.count;
        let mut index = count.saturating_sub(1);
        while index > parent {
            let mut child = index;
            let (mut up, mut flags) = self.sink.read_element_link(child, count);
            while up > parent && up < child {
                child = up;
                (up, flags) = self.sink.read_element_link(child, count);
            }
            if up == parent && !is_top_layer(flags) {
                return child;
            }
            index = child - 1;
        }
        parent
    }

    fn pick_handle_color(&self, id: u64, rest: u32) -> u32 {
        if id != 0 && self.pressed_id == id {
            self.palette.accent
        } else {
            rest
        }
    }

    // @PERF Components write their label first and pass its offset and length (two words) to the body, because passing a
    // 64-byte `Style` to the body cost 66 extra instructions per toggle in `showcase`.
    fn write_label(&mut self, label: impl TextSource) -> WrittenText {
        let mut element = Style::new().element;
        if !self.overflow && !label.write_into(&mut self.sink, &mut element) {
            self.overflow = true;
        }
        WrittenText {
            offset: element.text_offset,
            len: element.text_len,
        }
    }

    fn copy_text(&mut self, text: impl TextSource) -> WrittenText {
        let mut element = UiElement::default();
        if !self.overflow && !text.write_copy(&mut self.sink, &mut element) {
            self.overflow = true;
        }
        WrittenText {
            offset: element.text_offset,
            len: element.text_len,
        }
    }

    fn emit_label(&mut self, style: Style, label: WrittenText) {
        let mut element = self.build_element(style);
        element.text_offset = label.offset;
        element.text_len = label.len;
        self.emit(element);
    }

    fn emit_banner(&mut self, tone: Tone, message: WrittenText, actions: impl FnOnce(&mut Self)) {
        let palette = self.palette;
        let color = palette.tone_color(tone);
        let banner = Style::new()
            .row()
            .center_cross()
            .expand_w()
            .pad_xy(12, 8)
            .gap(10)
            .radius(PANEL_RADIUS)
            .bg(blend_opaque(palette.surface, color, TONE_FILL_ALPHA))
            .border(color, 1)
            .shadow(8)
            .id(BANNER_PANEL)
            .takes_pointer()
            .with_role(ROLE_BANNER);
        self.container(banner, |ui| {
            if matches!(tone, Tone::Warning | Tone::Danger) {
                let icon_style = Style::new().font_size(ICON_FONT_SIZE).text_color(color);
                ui.text(icon_style, icon_text(icon::WARNING));
            }
            let message_style = Style::new().expand_w().wrap().text_color(palette.text);
            ui.emit_label(message_style, message);
            actions(ui);
        });
    }

    fn emit_toggle(&mut self, id: u64, label: WrittenText, on: bool) {
        let paint = self.declare_switch_paint(id, on, true);
        self.container(paint.row.with_role(ROLE_SWITCH), |ui| {
            let track = Style::new()
                .w(TOGGLE_WIDTH)
                .h(TOGGLE_HEIGHT)
                .pad((TOGGLE_HEIGHT - TOGGLE_KNOB_SIZE) / 2)
                .radius(TOGGLE_HEIGHT / 2)
                .bg(paint.fill)
                .ext(paint.ext_index);
            ui.container(track, |ui| {
                let knob = Style::new()
                    .overlay()
                    .anchor_center_y()
                    .w(TOGGLE_KNOB_SIZE)
                    .h(TOGGLE_KNOB_SIZE)
                    .radius(TOGGLE_KNOB_SIZE / 2)
                    .bg(paint.mark);
                ui.element(if on { knob.anchor_right() } else { knob });
            });
            if label.len > 0 {
                ui.emit_label(Style::new().text_color(paint.label), label);
            }
        });
    }

    fn emit_checkbox(&mut self, id: u64, label: WrittenText, checked: bool) {
        let paint = self.declare_switch_paint(id, checked, false);
        self.container(paint.row.with_role(ROLE_CHECKBOX), |ui| {
            let check_box = Style::new()
                .row()
                .center_main()
                .center_cross()
                .w(CHECKBOX_SIZE)
                .h(CHECKBOX_SIZE)
                .radius(CHECKBOX_RADIUS)
                .bg(paint.fill)
                .border(paint.mark, paint.border_px)
                .ext(paint.ext_index);
            ui.container(check_box, |ui| {
                if checked {
                    let mark = Style::new().font_size(CHECK_MARK_FONT_SIZE).text_color(paint.mark);
                    ui.text(mark, icon_text(icon::CHECK));
                }
            });
            if label.len > 0 {
                ui.emit_label(Style::new().text_color(paint.label), label);
            }
        });
    }

    #[inline(always)]
    fn declare_switch_paint(&mut self, id: u64, on: bool, is_track: bool) -> SwitchPaint {
        let palette = self.palette;
        let (row_id, row_ext_index, ext_index, [fill, mark, label]) = if id == DISABLED_ID {
            let cursor_ext_index = self.declare_disabled_cursor();
            (
                DISABLED_ID,
                cursor_ext_index,
                0,
                pick_disabled_toggle_colors(palette, on, is_track),
            )
        } else {
            let [fill, mark, hover_bg, active_bg] = pick_toggle_colors(palette, on, is_track);
            let slot = match (on, is_track) {
                (true, _) => TOGGLE_ON_PAINT,
                (false, true) => TOGGLE_OFF_PAINT,
                (false, false) => BOX_OFF_PAINT,
            };
            let hover = Paint::new().bg(hover_bg);
            let ext_index = self.declare_component_paint(slot, hover, Paint::new().bg(active_bg));
            (id, 0, ext_index, [fill, mark, palette.text])
        };
        let toggled = if on { A11Y_TOGGLED } else { 0 };
        let row = Style::new()
            .row()
            .center_cross()
            .gap(8)
            .no_select()
            .control_id(row_id)
            .ext(row_ext_index)
            .a11y(toggled);
        SwitchPaint {
            row,
            ext_index,
            fill,
            mark,
            label,
            border_px: (!on && !is_track) as u8,
        }
    }

    fn emit_radio(&mut self, id: u64, label: WrittenText, selected: bool) {
        let paint = self.declare_switch_paint(id, selected, false);
        self.container(paint.row.with_role(ROLE_RADIO), |ui| {
            let circle = Style::new()
                .row()
                .center_main()
                .center_cross()
                .w(RADIO_SIZE)
                .h(RADIO_SIZE)
                .radius(RADIO_SIZE / 2)
                .bg(paint.fill)
                .border(paint.mark, paint.border_px)
                .ext(paint.ext_index);
            ui.container(circle, |ui| {
                if selected {
                    let dot = Style::new()
                        .w(RADIO_DOT_SIZE)
                        .h(RADIO_DOT_SIZE)
                        .radius(RADIO_DOT_SIZE / 2)
                        .bg(paint.mark);
                    ui.element(dot);
                }
            });
            if label.len > 0 {
                ui.emit_label(Style::new().text_color(paint.label), label);
            }
        });
    }

    // The ready label stays in the flow drawn transparent, so the button keeps the size of the ready one
    fn emit_state_button(&mut self, base: Style, label: WrittenText, variant: Variant, state: ButtonState) {
        let palette = self.palette;
        let font_size = base.element.font_size;
        let button = base.id(DISABLED_ID);
        let (button, mark_color) = if state == ButtonState::Busy {
            let busy = |rgba| with_alpha(rgba, BUSY_ALPHA);
            let button = button.a11y(A11Y_BUSY);
            match variant {
                Variant::Primary => (button.bg(busy(palette.primary)), palette.on_primary),
                Variant::Secondary => {
                    let button = button.bg(busy(palette.surface)).border(busy(palette.border), 1);
                    (button, palette.text)
                }
                Variant::Ghost => (button.bg(TRANSPARENT), palette.text),
            }
        } else {
            let fill = with_alpha(palette.success, TONE_FILL_ALPHA);
            (button.bg(fill).border(palette.success, 1), palette.success)
        };
        self.container(button, |ui| {
            let ready_label = Style::new().font_size(font_size).text_color(TRANSPARENT);
            ui.emit_label(ready_label, label);
            let mark = Style::new().overlay().anchor_center();
            if state == ButtonState::Busy {
                ui.container(mark.row().center_cross().gap(BUSY_DOT_GAP), |ui| {
                    for alpha in BUSY_DOT_ALPHAS {
                        let dot = Style::new()
                            .w(BUSY_DOT_SIZE)
                            .h(BUSY_DOT_SIZE)
                            .radius(BUSY_DOT_SIZE.div_ceil(2))
                            .bg(with_alpha(mark_color, alpha));
                        ui.element(dot);
                    }
                });
            } else {
                let check = mark.font_size(ICON_FONT_SIZE).text_color(mark_color);
                ui.text(check, icon_text(icon::CHECK));
            }
        });
    }

    // Each of `marks` is the place of a step in thousandths of the track, drawn over the track and under the fill and the
    // thumb, so the fill is an overlay written after them
    fn emit_slider(&mut self, id: u64, permille: u16, keys: [u16; 4], marks: impl Iterator<Item = u16>) {
        let palette = self.palette;
        let base = Style::new()
            .row()
            .center_cross()
            .expand_w()
            .h(SLIDER_HEIGHT)
            .pad_xy(SLIDER_THUMB_SIZE / 2, 0)
            .no_select()
            .id(id)
            .with_role(ROLE_SLIDER);
        let colors = [palette.surface_hover, palette.primary, palette.text, palette.text_muted];
        let (slider, [track_bg, fill_bg, thumb_bg, mark_bg]) = if id == DISABLED_ID {
            let [track_bg, fill_bg, _, mark_bg] = colors.map(|rgba| with_alpha(rgba, DISABLED_ALPHA));
            // An opaque thumb, since the bar under it would show through a faded one
            let thumb_bg = blend_opaque(palette.surface, palette.text, DISABLED_ALPHA);
            let colors = [track_bg, fill_bg, thumb_bg, mark_bg];
            (base.ext(self.declare_disabled_cursor()), colors)
        } else if id == 0 {
            (base, colors)
        } else {
            let [before, after, page_before, page_after] = keys.map(u32::from);
            let block = [before | after << 16, page_before | page_after << 16];
            let ext_index = self.write_more_block(EXT_SLIDER, block);
            (base.takes_pointer().ext(ext_index), colors)
        };
        self.container(slider, |ui| {
            let bar = Style::new().h(SLIDER_TRACK_HEIGHT).radius(SLIDER_TRACK_HEIGHT / 2);
            ui.element(bar.expand_w().bg(track_bg));
            for mark in marks {
                let mark = Style::new()
                    .overlay()
                    .anchor_center()
                    .w(SLIDER_MARK_WIDTH)
                    .h(SLIDER_MARK_HEIGHT)
                    .radius(SLIDER_MARK_WIDTH / 2)
                    .bg(mark_bg)
                    .offset_permille(to_share_offset(mark), 0);
                ui.element(mark);
            }
            let fill = bar.overlay().anchor_center_y().w_permille(permille);
            ui.element(fill.bg(fill_bg));
            let thumb = Style::new()
                .overlay()
                .anchor_center()
                .w(SLIDER_THUMB_SIZE)
                .h(SLIDER_THUMB_SIZE)
                .radius(SLIDER_THUMB_SIZE / 2)
                .bg(thumb_bg)
                .offset_permille(to_share_offset(permille), 0);
            ui.element(thumb);
        });
    }

    fn write_more_block(&mut self, component: u32, block: [u32; 2]) -> u32 {
        let record = [EXT_MORE, component, block[0], block[1]];
        let ext_index = if self.overflow { 0 } else { self.sink.write_ext(&record) };
        self.overflow |= ext_index == 0;
        ext_index
    }

    fn emit_color_part(&mut self, id: u64, rgba: u32, part: u32) {
        let (height, pad_y) = if part == COLOR_FIELD_SQUARE {
            (COLOR_SQUARE_HEIGHT, COLOR_HANDLE_SIZE / 2)
        } else {
            (COLOR_STRIP_HEIGHT, COLOR_STRIP_PADDING_Y)
        };
        let ext_index = self.write_more_block(EXT_COLOR_FIELD, [rgba, part]);
        let style = Style::new()
            .expand_w()
            .h(height + 2 * pad_y)
            .pad_xy(COLOR_HANDLE_SIZE / 2, pad_y)
            .radius(COLOR_PART_RADIUS)
            .no_select()
            .takes_pointer()
            .id(id.wrapping_add(part.into()))
            .with_role(ROLE_SLIDER)
            .ext(ext_index);
        let mut element = self.build_element(style);
        element.layout_flags = with_leaf_kind(element.layout_flags, LEAF_PIXELS);
        self.emit(element);
    }

    // Kept outside `component_paints`, which a palette switch empties, since this record does not hold a color
    fn declare_disabled_cursor(&mut self) -> u32 {
        if self.disabled_cursor_ext == 0 && !self.overflow {
            core::hint::cold_path();
            let record = [u32::from(CURSOR_NOT_ALLOWED) << EXT_CURSOR_SHIFT];
            self.disabled_cursor_ext = self.sink.write_ext(&record);
        }
        self.disabled_cursor_ext
    }

    // Every tooltip of a frame takes the one record of its bound, so a frame of many tooltips searches the ext table once
    fn declare_tooltip_bounds(&mut self) -> u32 {
        if self.tooltip_ext == 0 && !self.overflow {
            core::hint::cold_path();
            self.tooltip_ext = self.bake(Style::new().max_w(TOOLTIP_MAX_WIDTH)).element.ext_index;
        }
        self.tooltip_ext
    }

    fn style_text_input(&self, id: u64) -> Style {
        let palette = self.palette;
        let [bg, border, text] = match id {
            DISABLED_ID => [palette.surface, palette.border, palette.text].map(|rgba| with_alpha(rgba, DISABLED_ALPHA)),
            _ => [palette.surface, palette.border, palette.text],
        };
        Style::new()
            .expand_w()
            .id(id)
            .radius(6)
            .font_size(TEXT_FIELD_FONT_SIZE)
            .bg(bg)
            .border(border, 1)
            .text_color(text)
    }

    // @PERF Read the splice lazily when a text input renders on an edit frame so guests without text inputs omit
    // `TEXT_SPLICE_OFFSET` at link time even after `run_frame` checks `FINISH_FRAME`
    fn apply_text_splice(&self, id: u64, buffer: &mut impl TextInputBuffer) -> bool {
        if !self.has_text_edit || id == 0 {
            return false;
        }
        let edit = self.sink.read_text_splice().filter(|input| input.splice.field_id == id);
        if let Some(input) = &edit {
            buffer.apply_splice(&input.splice, input.inserted);
        }
        edit.is_some()
    }

    fn emit_field_box(&mut self, mut style: Style, is_empty: bool, placeholder: &str) {
        let shows_placeholder = is_empty && style.element.id != self.focused_id;
        let mut hint_color = self.palette.text_muted;
        if style.element.id == DISABLED_ID {
            core::hint::cold_path();
            style = self.bake(style.cursor(Cursor::NotAllowed));
            hint_color = with_alpha(hint_color, DISABLED_ALPHA);
        }
        let mut hint = Style::new()
            .overlay()
            .font_size(TEXT_FIELD_FONT_SIZE)
            .text_color(hint_color);
        if style.element.layout_flags & LAYOUT_TEXT_WRAP == 0 {
            hint = hint.anchor_center_y();
        }
        self.container(style, |ui| {
            if shows_placeholder {
                ui.text(hint, placeholder);
            }
        });
    }

    #[inline]
    fn build_element(&mut self, style: impl IntoStyle) -> UiElement {
        let style = style.into_style(self);
        // @PERF Every element takes `current_parent` directly and `into_sink` marks element 0 as root once at frame end
        UiElement {
            parent_index: self.current_parent,
            ..style.element
        }
    }

    #[inline(always)]
    fn build_picture_element(&mut self, style: impl IntoStyle) -> UiElement {
        let style = style.into_style(self).with_page_role(ROLE_IMAGE);
        let mut element = self.build_element(style);
        element.layout_flags = with_leaf_kind(element.layout_flags, LEAF_PIXELS);
        element
    }

    #[inline]
    fn build_text_element(&mut self, style: impl IntoStyle) -> UiElement {
        let mut style = style.into_style(self);
        style.element.text_color = self.pick_text_color(style.has_text_color(), style.element.text_color);
        self.build_element(style)
    }

    #[inline]
    fn pick_text_color(&self, has_color: bool, rgba: u32) -> u32 {
        let palette_color = self.palette.text;
        if has_color { rgba } else { palette_color }
    }

    // @PERF The paint of a component is written at the first element of a frame that needs it and every later one takes
    // it with one load, so a frame with no button and no toggle keeps an empty ext table
    // @INVARIANT A guest that sets another palette between two components gets the paints of that palette, because the
    // kept indices belong to the palette they were written for
    #[inline(always)]
    #[expect(
        clippy::indexing_slicing,
        reason = "every caller passes a slot constant below COMPONENT_PAINTS"
    )]
    fn declare_component_paint(&mut self, slot: usize, hover: Paint, active: Paint) -> u32 {
        let has_palette = core::ptr::eq(self.palette, self.painted_palette);
        let ext_index = self.component_paints[slot];
        if has_palette && ext_index != 0 {
            return ext_index;
        }
        // @PERF The reset for another palette sits in this cold branch, because ahead of the hit test it cost 12
        // instructions on every button of the dashboard
        core::hint::cold_path();
        if !has_palette {
            self.painted_palette = self.palette;
            self.component_paints = [0; COMPONENT_PAINTS];
        }
        let ext_index = self.write_paint(hover, active, false);
        self.component_paints[slot] = ext_index;
        ext_index
    }

    // @PERF Joins its caller and reaches the sink with no call that takes the Ui, because a call with the Ui inside a
    // loop of the guest keeps the fields of the Ui in memory for every element of that loop
    // @PERF A paint the guest writes on a Style that names no record and sets no bound finds its record with no call
    // for every element of a loop, and a component leaves the search to the call that writes its paint once per frame,
    // because the search at every site of a component took a frame with two kinds of button per card from 4.66 M to
    // 7.81 M instructions
    #[inline(always)]
    fn write_paint(&mut self, hover: Paint, active: Paint, finds_inline: bool) -> u32 {
        if (hover.fields | active.fields) == 0 {
            return 0;
        }
        let hover_mask = EXT_HOVER_PAINT | hover.fields << EXT_HOVER_FIELDS_SHIFT;
        let active_mask = EXT_ACTIVE_PAINT | active.fields << EXT_ACTIVE_FIELDS_SHIFT;
        let [h0, h1, h2, h3] = hover.block;
        let [a0, a1, a2, a3] = active.block;
        let (record, len) = match (hover.fields != 0, active.fields != 0) {
            (true, true) => ([hover_mask | active_mask, h0, h1, h2, h3, a0, a1, a2, a3], 9),
            (true, false) => ([hover_mask, h0, h1, h2, h3, 0, 0, 0, 0], 5),
            _ => ([active_mask, a0, a1, a2, a3, 0, 0, 0, 0], 5),
        };
        #[expect(clippy::indexing_slicing, reason = "len is 5 or 9, within the nine words of record")]
        let record = &record[..len];
        if finds_inline {
            let ext_index = self.sink.find_ext_index(record);
            if ext_index != 0 {
                return ext_index;
            }
            core::hint::cold_path();
        }
        if self.overflow { 0 } else { self.sink.write_ext(record) }
    }

    fn bake_with_alt(&mut self, mut style: Style<Ext>, alt: WrittenText) -> Style {
        style.ext.image_alt = [alt.offset, alt.len];
        let style = self.bake(style);
        self.overflow |= style.element.ext_index == 0;
        style
    }

    fn merge_link_style(&mut self, id: u64, style: impl IntoStyle) -> Style {
        let palette = self.palette;
        let style = style.into_style(self).underline().control_id(id).with_role(ROLE_LINK);
        let has_color = style.has_text_color();
        let color = if has_color {
            style.element.text_color
        } else {
            palette.accent
        };
        if id == DISABLED_ID {
            let disabled = style.text_color(with_alpha(color, DISABLED_ALPHA));
            return self.bake(disabled.cursor(Cursor::NotAllowed));
        }
        if has_color {
            return self.bake(style.cursor(Cursor::Pointer));
        }
        let style = style.text_color(color);
        let lit = Paint::new().text_color(palette.accent_hover);
        if style.element.ext_index != 0 {
            return self.bake(style.hover(lit).active(lit));
        }
        let ext_index = self.declare_component_paint(LINK_PAINT, lit, lit);
        style.ext(ext_index)
    }

    // @PERF The record of the style is copied whole up to its `mask2` and the link goes after it, since a merge of
    // every component cost about 500 instructions more for each link of the showcase
    fn write_link_record(&mut self, style: Style, link: [u32; 2]) -> Style {
        let mut words = [0; STYLE_RECORD_WORDS];
        let base = read_ext_record(self.sink.ext_table(), style).unwrap_or_default();
        let len = base.first().map_or(1, |&mask| count_first_mask_words(mask));
        if let (Some(copied), Some(blocks)) = (words.get_mut(..len), base.get(..len)) {
            copied.copy_from_slice(blocks);
        }
        let pointer = u32::from(CURSOR_POINTER) << EXT_CURSOR_SHIFT;
        words[0] = (words[0] & !EXT_CURSOR_MASK) | pointer;
        let len = append_more_blocks(&mut words, len, read_mask2(base), Some(link));
        #[expect(clippy::indexing_slicing, reason = "len counts the words of the record inside words")]
        let record = &words[..len];
        let ext_index = if self.overflow { 0 } else { self.sink.write_ext(record) };
        self.overflow |= ext_index == 0;
        style.ext(ext_index)
    }

    // @PERF The source merges into the record of a `Style` once per frame and style. Merged on every call, a list of 500
    // pictures by path ran 361,883 instructions a render against 13,227 through `image_bytes`. It joins its caller as
    // `bake` does, since out of line it took the Ui and kept the fields of the Ui in memory for every picture of the loop
    #[inline(always)]
    fn write_path_record(&mut self, style: Style) -> u32 {
        core::hint::cold_path();
        let source = IMAGE_SOURCE_PATH << IMAGE_SOURCE_SHIFT;
        let merged = style.to_ext().with_image_mode(source, IMAGE_SOURCE_MASK);
        let ext_index = self.bake(merged).element.ext_index;
        self.path_record = PathRecord {
            style_ext_index: style.element.ext_index,
            ext_index,
        };
        ext_index
    }

    // @PERF The record of the path is copied whole and only its size word changes, and a size equal to the last one takes
    // its record again. 500 pictures in 13 sizes ran 366,137 instructions a render with a bake for each and 216,372 with
    // the copy, and 500 at one size ran 15,012 against 14,070 through `image_path`
    fn find_sized_path_record(&mut self, style: Style, size_word: u32) -> Style {
        let path_ext_index = style.element.ext_index;
        let last = self.sized_path_record;
        if last.path_ext_index == path_ext_index && last.size_word == size_word {
            return style.ext(last.ext_index);
        }
        let mut words = [0; STYLE_RECORD_WORDS];
        let record =
            read_ext_record(self.sink.ext_table(), style).and_then(|table| table.get(..count_ext_record_words(table)?));
        let ext_index = match record {
            Some(record @ &[mask, ..]) if !self.overflow && record.len() <= STYLE_RECORD_WORDS => {
                #[expect(
                    clippy::indexing_slicing,
                    reason = "the record holds at most STYLE_RECORD_WORDS words"
                )]
                let words = &mut words[..record.len()];
                words.copy_from_slice(record);
                if let Some(size) = words.get_mut(count_ext_words_before(mask, EXT_IMAGE)) {
                    *size = size_word;
                }
                self.sink.write_ext(words)
            }
            _ => 0,
        };
        self.overflow |= ext_index == 0;
        self.sized_path_record = SizedPathRecord {
            path_ext_index,
            size_word,
            ext_index,
        };
        style.ext(ext_index)
    }

    #[inline(always)]
    fn emit_path_picture(&mut self, style: Style, path: impl TextSource) {
        let mut element = self.build_picture_element(style);
        // A leaf whose record did not find room reads as an encoded file made of the bytes of its path, so it ends the frame
        self.overflow |= element.ext_index == 0;
        if !self.overflow && !path.write_into(&mut self.sink, &mut element) {
            self.overflow = true;
        }
        self.emit(element);
    }

    #[inline]
    fn emit(&mut self, element: UiElement) {
        if !self.overflow && self.sink.write_element(element) {
            self.count += 1;
        } else {
            self.overflow = true;
        }
    }
}

/// Where a `TextSource` writes its text. `nak_sdk` writes a route through one that holds no elements.
pub trait TextSink {
    /// Points `element` at `text` where it lies.
    fn borrow_text(&mut self, element: &mut UiElement, text: &str) -> bool;

    /// Points `element` at a copy of `text` that lasts until the frame ends.
    fn write_text_copy(&mut self, element: &mut UiElement, text: &str) -> bool {
        self.borrow_text(element, text)
    }

    /// Points `element` at the text of `args`, formatted into the sink.
    fn write_text_fmt(&mut self, element: &mut UiElement, args: fmt::Arguments<'_>) -> bool;

    /// Points `element` at a copy of `parts` joined in order.
    fn write_text_parts(&mut self, element: &mut UiElement, parts: &[TextPart<'_>]) -> bool;

    /// Points `element` at a copy of `character`.
    fn write_text_char(&mut self, element: &mut UiElement, character: char) -> bool {
        self.write_text_parts(element, &[TextPart::Char(character)])
    }

    /// Points `element` at `value` in decimal.
    fn write_text_u32(&mut self, element: &mut UiElement, value: u32) -> bool {
        self.write_text_parts(element, &[TextPart::U32(value)])
    }
}

/// Where `Ui` writes the elements, the text, the pixels and the ext records of a frame. `nak_sdk::ArenaSink` writes
/// into the Frame Arena of a guest and the Host shell has a sink of the Host, so a guest never implements it.
/// Every write returns false when the sink has no room, and `Ui` then drops the rest of the frame.
pub trait ElementSink: TextSink {
    /// The token `Ui::sink_mut` takes. The sink of a guest names a type that only its own crate can build, so app code
    /// cannot reach the sink through a `Ui`.
    type Key;

    /// Writes `element` after the elements written before it.
    fn write_element(&mut self, element: UiElement) -> bool;

    /// Returns `(parent_index, layout_flags)` for element `index` among the `count` elements emitted so far.
    fn read_element_link(&self, index: u32, count: u32) -> (u32, u32);

    /// Points `element` at the bytes of a picture where they lie, its pixels or the file of an encoded image.
    fn borrow_picture(&mut self, element: &mut UiElement, bytes: &[u8]) -> bool;

    /// The words of the ext table of the frame, whole records one after another.
    fn ext_table(&self) -> &[u32];

    /// Returns the `ext_index` of an existing ext-table record equal to `record`, or `0` if none matches.
    fn find_ext_index(&self, record: &[u32]) -> u32;

    /// Writes an ext record into the ext table, or finds an equal one there, and returns its `ext_index`, or 0 when the
    /// record found no room.
    fn write_ext(&mut self, record: &[u32]) -> u32;

    /// The `TextSplice` of the input region of this frame with its inserted text, or `None` when the frame has none.
    fn read_text_splice(&self) -> Option<TextSpliceInput<'_>> {
        None
    }

    /// The value of the `EVENT_VALUE_CHANGED` of this frame for the control `id`, or `None` when the frame has none.
    fn find_changed_value(&self, _id: u64) -> Option<u32> {
        None
    }

    /// Appends `sqe` to the frame's submission queue and returns `true` if queued. Sinks without a guest request queue
    /// (such as built-in Host pages) ignore the request and return `false`.
    fn write_sqe(&mut self, _sqe: Sqe) -> bool {
        false
    }

    /// Marks the first element of a non-empty frame as the root.
    fn mark_root(&mut self, element_count: u32);
}

/// A `TextSplice` and the text it inserts, as `ElementSink::read_text_splice` reads it.
#[doc(hidden)]
pub struct TextSpliceInput<'a> {
    /// The field, the length the edit starts from and the bytes it replaces.
    pub splice: TextSplice,
    /// The `inserted_len` bytes of the splice.
    pub inserted: &'a str,
}

/// Mutable UTF-8 backing buffer for `Ui::text_input` (implemented by `nak_sdk::TextBuffer` in guests).
pub trait TextInputBuffer {
    /// The guest address of the `u32` length in front of the bytes.
    fn address(&self) -> u32;

    /// The bytes the buffer holds at most.
    fn capacity(&self) -> u32;

    /// Whether the buffer holds no text.
    fn is_empty(&self) -> bool;

    /// Replaces the `removed` bytes from `start` with `inserted` once per frame, while the buffer holds `splice.base_len` bytes
    /// and the guest wrote it nowhere else in this frame.
    fn apply_splice(&mut self, splice: &TextSplice, inserted: &str);

    /// The text the buffer holds.
    fn as_str(&self) -> &str;

    /// Replaces the text of the buffer with `text`.
    fn set(&mut self, text: &str);
}

/// Color and hex-field buffer kept by an app for `Ui::color_picker`.
pub trait ColorInput {
    /// The buffer of the hex field.
    type Hex: TextInputBuffer;

    /// The color as `0xRRGGBBAA`.
    fn rgba_mut(&mut self) -> &mut u32;

    /// The text of the hex field.
    fn hex_mut(&mut self) -> &mut Self::Hex;
}

/// Implemented by the Host's own sink, whose text inputs hold their text in the frame and whose boxes can take their
/// lengths from a box the Host solved in device pixels.
pub trait HostSink: ElementSink {
    /// Takes the element `index`, written last, as a box whose lengths, offset and paint are device pixels.
    fn mark_device_px_element(&mut self, index: u32);

    /// Takes the element `index`, written with its children, as a text input of the frame that holds at most `capacity`
    /// bytes.
    fn record_text_input(&mut self, index: u32, capacity: u32);
}

/// Text input accepted by `Ui::text`: any `&T` where `T: AsRef<str>` (such as `&str` or `&TextBuffer`), `char`,
/// integers (`u8`..`u32`, `i8`..`i32`), `fmt::Arguments` (from `format_args!`), or 2-to-4 element tuples of those
/// types (excluding `fmt::Arguments`). The trait is sealed, so only `nak_ui` implements it.
pub trait TextSource: sealed::TextSource {
    /// Writes the text into `sink` for `element`, and returns false when the sink has no room.
    fn write_into<S: TextSink>(self, sink: &mut S, element: &mut UiElement) -> bool;

    /// Like `write_into`, with a copy of a borrowed text. A borrowed text past `MAX_ROUTE_BYTES` is not copied and leaves
    /// its length in `element`, which makes a dead link and no title.
    #[doc(hidden)]
    fn write_copy<S: TextSink>(self, sink: &mut S, element: &mut UiElement) -> bool
    where
        Self: Sized,
    {
        self.write_into(sink, element)
    }
}

impl<T: AsRef<str> + ?Sized> TextSource for &T {
    fn write_into<S: TextSink>(self, sink: &mut S, element: &mut UiElement) -> bool {
        sink.borrow_text(element, self.as_ref())
    }

    fn write_copy<S: TextSink>(self, sink: &mut S, element: &mut UiElement) -> bool {
        let text = self.as_ref();
        if text.len() > MAX_ROUTE_BYTES {
            element.text_len = text.len() as u32;
            return true;
        }
        text.is_empty() || sink.write_text_copy(element, text)
    }
}

impl TextSource for char {
    fn write_into<S: TextSink>(self, sink: &mut S, element: &mut UiElement) -> bool {
        sink.write_text_char(element, self)
    }
}

impl TextSource for u32 {
    fn write_into<S: TextSink>(self, sink: &mut S, element: &mut UiElement) -> bool {
        sink.write_text_u32(element, self)
    }
}

impl TextSource for i32 {
    fn write_into<S: TextSink>(self, sink: &mut S, element: &mut UiElement) -> bool {
        sink.write_text_parts(element, &[TextPart::I32(self)])
    }
}

impl TextSource for u8 {
    fn write_into<S: TextSink>(self, sink: &mut S, element: &mut UiElement) -> bool {
        sink.write_text_u32(element, self.into())
    }
}

impl TextSource for u16 {
    fn write_into<S: TextSink>(self, sink: &mut S, element: &mut UiElement) -> bool {
        sink.write_text_u32(element, self.into())
    }
}

impl TextSource for i8 {
    fn write_into<S: TextSink>(self, sink: &mut S, element: &mut UiElement) -> bool {
        sink.write_text_parts(element, &[TextPart::I32(self.into())])
    }
}

impl TextSource for i16 {
    fn write_into<S: TextSink>(self, sink: &mut S, element: &mut UiElement) -> bool {
        sink.write_text_parts(element, &[TextPart::I32(self.into())])
    }
}

impl TextSource for fmt::Arguments<'_> {
    fn write_into<S: TextSink>(self, sink: &mut S, element: &mut UiElement) -> bool {
        sink.write_text_fmt(element, self)
    }
}

impl<'a, A: Into<TextPart<'a>>, B: Into<TextPart<'a>>> TextSource for (A, B) {
    fn write_into<S: TextSink>(self, sink: &mut S, element: &mut UiElement) -> bool {
        sink.write_text_parts(element, &[self.0.into(), self.1.into()])
    }
}

impl<'a, A: Into<TextPart<'a>>, B: Into<TextPart<'a>>, C: Into<TextPart<'a>>> TextSource for (A, B, C) {
    fn write_into<S: TextSink>(self, sink: &mut S, element: &mut UiElement) -> bool {
        sink.write_text_parts(element, &[self.0.into(), self.1.into(), self.2.into()])
    }
}

impl<'a, A: Into<TextPart<'a>>, B: Into<TextPart<'a>>, C: Into<TextPart<'a>>, D: Into<TextPart<'a>>> TextSource
    for (A, B, C, D)
{
    fn write_into<S: TextSink>(self, sink: &mut S, element: &mut UiElement) -> bool {
        let parts = [self.0.into(), self.1.into(), self.2.into(), self.3.into()];
        sink.write_text_parts(element, &parts)
    }
}

/// One part of a tuple passed to `Ui::text`.
#[derive(Copy, Clone)]
pub enum TextPart<'a> {
    /// A string, copied into the frame.
    Str(&'a str),
    /// A character, copied into the frame.
    Char(char),
    /// A number, written in decimal.
    U32(u32),
    /// A number, written in decimal with a `-` when it is negative.
    I32(i32),
}

impl<'a, T: AsRef<str> + ?Sized> From<&'a T> for TextPart<'a> {
    fn from(text: &'a T) -> Self {
        Self::Str(text.as_ref())
    }
}

impl From<char> for TextPart<'_> {
    fn from(character: char) -> Self {
        Self::Char(character)
    }
}

impl From<u32> for TextPart<'_> {
    fn from(value: u32) -> Self {
        Self::U32(value)
    }
}

impl From<i32> for TextPart<'_> {
    fn from(value: i32) -> Self {
        Self::I32(value)
    }
}

impl From<u8> for TextPart<'_> {
    fn from(value: u8) -> Self {
        Self::U32(value.into())
    }
}

impl From<u16> for TextPart<'_> {
    fn from(value: u16) -> Self {
        Self::U32(value.into())
    }
}

impl From<i8> for TextPart<'_> {
    fn from(value: i8) -> Self {
        Self::I32(value.into())
    }
}

impl From<i16> for TextPart<'_> {
    fn from(value: i16) -> Self {
        Self::I32(value.into())
    }
}

/// The layout and the look of one element, built with `const` methods that each return the changed `Style`, so a
/// `const` can hold a whole style. A `Style<Ext>` also carries a hover or a pressed `Paint` or a size bound. The
/// builders of `Ui` write that part into the ext table of the frame before the element, and `Ui::bake` writes it
/// once for the elements of a loop.
#[derive(Copy, Clone)]
pub struct Style<E = ()> {
    element: UiElement,
    ext: E,
}

impl Style {
    /// A style with every field 0, which lays its children out in a column, takes the size of its content and does not
    /// draw a fill or a border. Its text draws in `palette.text`.
    pub const fn new() -> Self {
        Self {
            element: UiElement {
                id: 0,
                parent_index: 0,
                layout_flags: 0,
                text_offset: 0,
                text_len: 0,
                width: 0,
                height: 0,
                padding: [0; 4],
                font_size: 0,
                gap: 0,
                bg_color: 0,
                border_color: 0,
                text_color: 0,
                corner_radius: 0,
                border_width: 0,
                shadow_blur: 0,
                ext_index: 0,
                role: 0,
                dir_level_side: 0,
                a11y_flags: 0,
            },
            ext: (),
        }
    }
}

impl<E: Copy> Style<E> {
    /// Lays the children out left to right, the main axis of a row. After `wrap` the row breaks into lines.
    pub const fn row(mut self) -> Self {
        let mode = if (self.element.layout_flags & LAYOUT_TEXT_WRAP) != 0 {
            CONTAINER_WRAP_GREEDY
        } else {
            CONTAINER_ROW
        };
        self.element.layout_flags = with_container_mode(self.element.layout_flags, mode);
        self
    }

    /// Lays the children out top to bottom, the main axis of a column. An element with neither `row` nor `col` is a column.
    pub const fn col(mut self) -> Self {
        self.element.layout_flags = with_container_mode(self.element.layout_flags, CONTAINER_COL);
        self
    }

    /// Breaks a row or a text into lines at the width of the element. Without `expand_w` the element is as wide as its
    /// content on one line, up to the width of the parent.
    /// In text, spaces at a break and those that do not fit at the end of a line do not take up width.
    /// The lines of a row start at its top. In a row taller than its lines they stay there, so a row with a `min_h`
    /// that wants its lines in the middle sits inside a parent that centers it.
    pub const fn wrap(mut self) -> Self {
        let flags = self.element.layout_flags | LAYOUT_TEXT_WRAP;
        self.element.layout_flags = if (flags & CONTAINER_MODE_MASK) == CONTAINER_ROW {
            with_container_mode(flags, CONTAINER_WRAP_GREEDY)
        } else {
            flags
        };
        self
    }

    /// Lays the children out left to right on one line when their widths and gaps fit the inner width, and one child on each
    /// line, top to bottom, when they do not.
    /// The `expand_w` children share the width left on the one line, and each one takes a whole line, up to its `max_w`, when the
    /// children stack.
    /// A text field or a wrapping text with `expand_w` and no `w` starts at its padding, so its `min_w` is the width below which
    /// the group stacks.
    pub const fn row_or_col(mut self) -> Self {
        self.element.layout_flags = with_container_mode(self.element.layout_flags, CONTAINER_WRAP_STACK);
        self
    }

    /// Places the children in columns as wide as the first child, as many as the width holds, each child in the
    /// shortest column. A child with `expand_w` and a `w` or a `min_w` takes it as the narrowest column, and the
    /// columns share the whole width, also past the `max_w` of a child.
    pub const fn masonry(mut self) -> Self {
        self.element.layout_flags = with_container_mode(self.element.layout_flags, CONTAINER_WRAP_MASONRY);
        self
    }

    /// Breaks children into horizontal lines like `wrap`, while sizing each `expand_w` child that has a `w` or `min_w`
    /// to an equal column width (as in `masonry`, overriding `max_w` so every card in the grid shares one width). A
    /// short last line keeps that column width, `expand_h` stretches each child to its line's height, and each line
    /// aligns independently like `wrap`. An `expand_w` child with neither `w` nor `min_w` spans a full line up to its
    /// `max_w`. `grow_w` weights are ignored in this mode.
    pub const fn wrap_columns(mut self) -> Self {
        self.element.layout_flags = with_container_mode(self.element.layout_flags, CONTAINER_WRAP_COLUMNS);
        self
    }

    /// Marks the element as a heading of `level` 1 to 6 for assistive technology (like HTML `h1` through `h6`),
    /// clamping `0` to `1` and values above `6` to `6`. Does not change font or size. Use `Ui::heading` for a single
    /// text heading.
    ///
    /// Interactive controls such as links and buttons keep their own role while recording the level regardless of call
    /// order. For a linked heading, place the link inside `ui.paragraph(style.heading(2), ...)`.
    pub const fn heading(self, level: u8) -> Self {
        let level = match level {
            0 => 1,
            MAX_HEADING_LEVEL.. => MAX_HEADING_LEVEL,
            level => level,
        };
        let mut style = self.with_page_role(ROLE_HEADING);
        style.element.dir_level_side =
            (style.element.dir_level_side & !HEADING_LEVEL_MASK) | level << HEADING_LEVEL_SHIFT;
        style
    }

    /// Sets a structural role (table, list, quote, or code) for assistive technology, replacing any earlier `role` or
    /// `heading`. Interactive controls such as links and buttons keep their own role, so this call changes
    /// neither their look nor their behavior.
    pub const fn role(mut self, role: Role) -> Self {
        self.element.dir_level_side &= !HEADING_LEVEL_MASK;
        self.with_page_role(role as u8)
    }

    /// Keeps the text of the element and of everything inside it out of a selection made with the pointer.
    pub const fn no_select(mut self) -> Self {
        self.element.layout_flags |= LAYOUT_NO_SELECT;
        self
    }

    /// Allows a row or `row_or_col` container that overflows at preferred widths to hide this element and its subtree
    /// (together with every other optional element that frees row width) before shrinking remaining items or stacking,
    /// such as labels in an adaptive toolbar. An optional element inside a column whose width is set by a wider sibling
    /// hides only when the row still overflows at minimum widths.
    ///
    /// Hiding and restoring happen on the Host with zero guest `render()` calls. While hidden, the element cannot receive
    /// focus, hover, or selection, and any watch reports a `0x0` off-screen box. Pass 0 rejects `optional` on the root,
    /// on out-of-flow or sticky elements, on virtual lists, or alongside `expand_w` or `w_permille`
    /// (`UnsupportedLayoutFlags`).
    pub const fn optional(mut self) -> Self {
        self.element.layout_flags |= LAYOUT_OPTIONAL;
        self
    }

    /// Scrolls the content of the element vertically inside its box, with the wheel, the keys, the overlay scrollbar and the
    /// focus. A container other than the root needs an `id` that is unique in the frame and neither 0 nor `DISABLED_ID`.
    /// Without a height it is as tall as its content inside `min_h` and `max_h`, and with `expand_h` in a column it takes
    /// the height left. A text input or a pixels leaf with it fails the frame.
    pub const fn scroll_y(mut self) -> Self {
        self.element.layout_flags |= LAYOUT_SCROLL_Y;
        self
    }

    /// Scrolls the content of the element vertically as `scroll_y` does, and keeps it at the bottom of its content while
    /// the content grows, for a chat or a log. It opens at the bottom. A scroll up lets it go, and a scroll back to the
    /// bottom, End or the thumb dragged to the bottom keeps it there again.
    pub const fn stick_to_bottom(mut self) -> Self {
        self.element.layout_flags |= LAYOUT_SCROLL_Y | LAYOUT_STICK_TO_BOTTOM;
        self
    }

    /// Scrolls the content of the element horizontally inside its box, with the wheel, Shift with the wheel, the arrow keys,
    /// the overlay scrollbar and the focus, under the `id` rule of `scroll_y`. In a container that is no row, a child of no
    /// width takes its content width up to the inner width, and at least its minimum width. A row of fixed cells keeps its
    /// width and scrolls, and a wrapping text wraps at the inner width. A direct paragraph child (including in a row) keeps
    /// the width of its longest line without wrapping unless it sets `w`, `w_permille`, `max_w`, or `expand_w`. With no `w`
    /// the container shrinks to its `min_w` in a row that does not fit. A text input or a pixels leaf with it fails the
    /// frame.
    pub const fn scroll_x(mut self) -> Self {
        self.element.layout_flags |= LAYOUT_SCROLL_X;
        self
    }

    /// Leaves the overlay scrollbars of a scroll container undrawn, and the container still scrolls.
    pub const fn hide_scrollbar(mut self) -> Self {
        self.element.layout_flags |= LAYOUT_HIDE_SCROLLBAR;
        self
    }

    /// Splits remaining row width among `expand_w` siblings equally (or proportionally when `grow_w` weights are set).
    /// Fills the parent's width in a column or overlay, and matches the anchor's width on a top layer. Any explicit `w`
    /// acts as the minimum starting width.
    ///
    /// Wrapping text with `expand_w` adds zero intrinsic width to its parent and wraps to the parent's width. In a
    /// wrapping row, lines break at each child's `w`, `min_w`, or content width (wrapping text and text fields without
    /// `w` or `min_w` span a full line up to `max_w`), and leftover line width is split across that line's `expand_w`
    /// children. In `masonry` and `wrap_columns`, an `expand_w` child with `w` or `min_w` expands to the column width.
    pub const fn expand_w(mut self) -> Self {
        self.element.layout_flags |= LAYOUT_EXPAND_W;
        self
    }

    /// Splits remaining column height among `expand_h` siblings equally (or proportionally when `grow_h` weights are set).
    /// Fills the parent's height in a row or overlay, matches the anchor's height on a top layer, and stretches to line
    /// height in wrapping rows (`wrap` and `wrap_columns`). Ignored on rows using `baseline_cross`.
    pub const fn expand_h(mut self) -> Self {
        self.element.layout_flags |= LAYOUT_EXPAND_H;
        self
    }

    /// Puts the children at the start of the main axis, taking back the `center_main` of a style such as `Ui::style_button`.
    pub const fn start_main(mut self) -> Self {
        let flags = self.element.layout_flags & !MAIN_ALIGN_MASK;
        self.element.layout_flags = flags | ALIGN_START << MAIN_ALIGN_SHIFT;
        self
    }

    /// Centers the children along the main axis. A wrapping row centers each line, and a masonry centers its block of columns.
    pub const fn center_main(mut self) -> Self {
        let flags = self.element.layout_flags & !MAIN_ALIGN_MASK;
        self.element.layout_flags = flags | ALIGN_CENTER << MAIN_ALIGN_SHIFT;
        self
    }

    /// Puts the children against the end of the main axis, the right edge of a row and the bottom of a column. A wrapping row
    /// puts each line against the end, and a masonry its block of columns.
    pub const fn end_main(mut self) -> Self {
        let flags = self.element.layout_flags & !MAIN_ALIGN_MASK;
        self.element.layout_flags = flags | ALIGN_END << MAIN_ALIGN_SHIFT;
        self
    }

    /// Puts the first child at the start of the main axis and the last at its end, with the room left shared out between the
    /// children, on each line of a wrapping row.
    /// One child, a row with no room left, a masonry and a text stay at the start.
    pub const fn space_between(mut self) -> Self {
        let flags = self.element.layout_flags & !MAIN_ALIGN_MASK;
        self.element.layout_flags = flags | ALIGN_SPACE_BETWEEN << MAIN_ALIGN_SHIFT;
        self
    }

    /// Aligns children to the start of the cross axis, overriding `center_cross` on styles such as `Ui::style_button`.
    pub const fn start_cross(mut self) -> Self {
        let flags = self.element.layout_flags & !CROSS_ALIGN_MASK;
        self.element.layout_flags = flags | ALIGN_START << CROSS_ALIGN_SHIFT;
        self
    }

    /// Centers each child across the main axis. In a wrapping row the child is centered in the height of its line.
    pub const fn center_cross(mut self) -> Self {
        let flags = self.element.layout_flags & !CROSS_ALIGN_MASK;
        self.element.layout_flags = flags | ALIGN_CENTER << CROSS_ALIGN_SHIFT;
        self
    }

    /// Puts each child against the end of the cross axis, the bottom of a row and the right edge of a column. In a wrapping row
    /// the child sits at the bottom of its line.
    pub const fn end_cross(mut self) -> Self {
        let flags = self.element.layout_flags & !CROSS_ALIGN_MASK;
        self.element.layout_flags = flags | ALIGN_END << CROSS_ALIGN_SHIFT;
        self
    }

    /// Aligns children on their first text baseline across a row or across each line of `wrap`, `wrap_columns`, or
    /// `row_or_col` (like CSS flexbox baseline alignment). Text uses its first line's baseline, containers inherit their
    /// first child's baseline, and non-text elements align on their bottom edge. `expand_h` children keep their intrinsic
    /// height. Columns ignore it and align at the start.
    pub const fn baseline_cross(mut self) -> Self {
        let flags = self.element.layout_flags & !CROSS_ALIGN_MASK;
        self.element.layout_flags = flags | ALIGN_BASELINE << CROSS_ALIGN_SHIFT;
        self
    }

    /// Aligns the element's children and text lines to the physical left in every container mode and writing direction.
    /// Overrides horizontal alignment (`start_main`, `center_main`, `end_main`, and `space_between` in rows and
    /// paragraphs, or `center_cross` and `end_cross` in columns) regardless of call order, leaving vertical alignment
    /// unchanged. Among `align_left`, `align_center` and `align_right`, the last call wins. Pass 0 still rejects
    /// `space_between` on a paragraph even when a side is set.
    pub const fn align_left(self) -> Self {
        self.with_side(ALIGN_SIDE_LEFT)
    }

    /// Centers the element's children and text lines horizontally, following the same rules as `align_left`.
    pub const fn align_center(self) -> Self {
        self.with_side(ALIGN_SIDE_CENTER)
    }

    /// Aligns the element's children and text lines to the physical right, following the same rules as `align_left`.
    pub const fn align_right(self) -> Self {
        self.with_side(ALIGN_SIDE_RIGHT)
    }

    /// Takes the element out of the flow of its parent without taking room from its siblings, lying over the inner box
    /// of the parent at its top left or where an `anchor_*` puts it. An overlay written after its siblings is drawn above
    /// them. Add `takes_pointer` on an opaque overlay that covers controls so presses do not pass through to them.
    pub const fn overlay(mut self) -> Self {
        let flags = self.element.layout_flags & !PLACEMENT_MASK;
        self.element.layout_flags = flags | PLACEMENT_OVERLAY << PLACEMENT_SHIFT;
        self
    }

    /// Keeps the element in the flow of its parent and holds it at the top of the content box of the nearest scroll container
    /// above it that scrolls on y, or of the page, while the scroll would carry it out of view, like sticky positioning at
    /// the top in CSS. It stays within the inner box of its parent, so a section header gives way to the next section, and a
    /// header that is a child of the scroll container stays through all of its content. `anchor_bottom` holds it at the
    /// bottom, and `offset` sets the distance from the edge. The element with its children is drawn after the flow siblings
    /// written before the next overlay sibling, and after all of them when none follows it. Add `takes_pointer` on an opaque
    /// sticky bar over controls so presses do not reach them. Tab moves the focus clear of it. It drops `overlay` and keeps
    /// `sticky_x`, so `sticky_y().sticky_x()` is `sticky_xy()`.
    pub const fn sticky_y(mut self) -> Self {
        let flags = self.element.layout_flags & !(PLACEMENT_OVERLAY << PLACEMENT_SHIFT);
        self.element.layout_flags = flags | PLACEMENT_STICKY_Y << PLACEMENT_SHIFT;
        self
    }

    /// Like `sticky_y` on x, at the left edge of the content box of the nearest scroll container above it that scrolls on x,
    /// or of the page, and at the right edge with `anchor_right`. The first column of a table that scrolls sideways stays in
    /// view this way, and an opaque cell over controls adds `takes_pointer`. It drops `overlay` and keeps `sticky_y`.
    pub const fn sticky_x(mut self) -> Self {
        let flags = self.element.layout_flags & !(PLACEMENT_OVERLAY << PLACEMENT_SHIFT);
        self.element.layout_flags = flags | PLACEMENT_STICKY_X << PLACEMENT_SHIFT;
        self
    }

    /// `sticky_y` and `sticky_x` together, each axis to the nearest scroll container above it that scrolls on that axis, as
    /// the corner cell of a table that scrolls both ways does. Add `takes_pointer` when an opaque cell covers controls.
    pub const fn sticky_xy(mut self) -> Self {
        let flags = self.element.layout_flags & !(PLACEMENT_OVERLAY << PLACEMENT_SHIFT);
        self.element.layout_flags = flags | PLACEMENT_STICKY_XY << PLACEMENT_SHIFT;
        self
    }

    /// Puts an overlay against the right edge of the inner box of its parent, and holds an element with `sticky_x` at the
    /// right edge of its scroll container.
    pub const fn anchor_right(mut self) -> Self {
        self.element.layout_flags |= ANCHOR_INLINE_END;
        self
    }

    /// Puts an overlay against the bottom edge of the inner box of its parent, and holds an element with `sticky_y` at the
    /// bottom edge of its scroll container, as a row of totals under a list does.
    pub const fn anchor_bottom(mut self) -> Self {
        self.element.layout_flags |= ANCHOR_BLOCK_END;
        self
    }

    /// Centers an overlay across the width of the inner box of its parent.
    pub const fn anchor_center_x(mut self) -> Self {
        self.element.layout_flags |= ANCHOR_CENTER_INLINE;
        self
    }

    /// Centers an overlay across the height of the inner box of its parent.
    pub const fn anchor_center_y(mut self) -> Self {
        self.element.layout_flags |= ANCHOR_CENTER_BLOCK;
        self
    }

    /// Centers an overlay in the inner box of its parent.
    pub const fn anchor_center(mut self) -> Self {
        self.element.layout_flags |= ANCHOR_CENTER_INLINE | ANCHOR_CENTER_BLOCK;
        self
    }

    /// Places the element in the top layer (`PLACEMENT_TOP_LAYER`), anchored outside its parent's border box (defaulting
    /// to below, start-aligned, unless `side_*` or `layer_align_*` overrides it). The Host flips or clamps it inside the
    /// View and paints it above all non-top-layer elements. Without an explicit width it shrinks to content width up to
    /// the View width, and `expand_w` matches its anchor's width. It takes the pointer by its placement and requires a
    /// non-zero `id` other than `DISABLED_ID` (reported in `EVENT_DISMISSED` on an outside press or `Esc`).
    pub const fn top_layer(mut self) -> Self {
        let flags = self.element.layout_flags & !PLACEMENT_MASK;
        self.element.layout_flags = flags | PLACEMENT_TOP_LAYER << PLACEMENT_SHIFT;
        self
    }

    /// Places a Host-managed tooltip in the top layer (`PLACEMENT_TOP_LAYER_HOVER`), 4 logical pixels from its anchor,
    /// shown automatically on hover or keyboard focus. It does not need an `id`, and presses pass through its parts that
    /// do not take the pointer.
    pub const fn hover_layer(mut self) -> Self {
        let flags = self.element.layout_flags & !PLACEMENT_MASK;
        self.element.layout_flags = flags | PLACEMENT_TOP_LAYER_HOVER << PLACEMENT_SHIFT;
        self
    }

    /// Anchors a top layer below its anchor (the default side).
    pub const fn side_below(self) -> Self {
        self.with_layer_side(LAYER_SIDE_BLOCK_END)
    }

    /// Anchors a top layer above its anchor.
    pub const fn side_above(self) -> Self {
        self.with_layer_side(LAYER_SIDE_BLOCK_START)
    }

    /// Anchors a top layer after its anchor along the inline axis (to its right in LTR text, e.g. for submenus).
    pub const fn side_after(self) -> Self {
        self.with_layer_side(LAYER_SIDE_INLINE_END)
    }

    /// Anchors a top layer before its anchor along the inline axis (to its left in LTR text).
    pub const fn side_before(self) -> Self {
        self.with_layer_side(LAYER_SIDE_INLINE_START)
    }

    /// Aligns the top layer's start edge with its anchor's start edge (the default alignment).
    pub const fn layer_align_start(self) -> Self {
        self.with_layer_align(LAYER_ALIGN_START)
    }

    /// Centers a top layer on its anchor along its anchor side.
    pub const fn layer_align_center(self) -> Self {
        self.with_layer_align(LAYER_ALIGN_CENTER)
    }

    /// Aligns the top layer's end edge with its anchor's end edge.
    pub const fn layer_align_end(self) -> Self {
        self.with_layer_align(LAYER_ALIGN_END)
    }

    /// Places a top layer directly over its anchor's border box from the start corner (used by `Ui::modal` backdrops
    /// over the root). Clears any `side_*` setting.
    pub const fn layer_inside(mut self) -> Self {
        let flags = self.element.layout_flags & !(LAYER_SIDE_MASK | LAYER_ALIGN_MASK);
        self.element.layout_flags = flags | LAYER_ALIGN_INSIDE;
        self
    }

    /// Sets the width in pixels, padding and border included, and clears `w_permille`. A width of 0 lets the content set it.
    /// The element keeps this width also in a parent narrower than it, and the part past the parent is cut off. A width above 0
    /// takes the place of a `w_view_permille`.
    pub const fn w(mut self, px: u16) -> Self {
        self.element.width = px;
        self.element.layout_flags &= !LAYOUT_WIDTH_PERMILLE;
        self
    }

    /// Sets the width in thousandths of the inner width of the parent, and a value above 1000 counts as 1000. In a
    /// parent with no width and no `expand_w`, it is a share of the width the other children give that parent. The
    /// element keeps that share with `expand_w` too, which gives it none of the width left in a row. It takes the
    /// place of a `w_view_permille`.
    pub const fn w_permille(mut self, permille: u16) -> Self {
        self.element.width = permille;
        self.element.layout_flags |= LAYOUT_WIDTH_PERMILLE;
        self
    }

    /// Sets the height in pixels, padding and border included. A height of 0 lets the content set it. A height above 0 takes
    /// the place of an `h_view_permille`.
    pub const fn h(mut self, px: u16) -> Self {
        self.element.height = px;
        self
    }

    /// Sets the padding of all four sides in pixels, the room between the edge of the element and its content.
    pub const fn pad(mut self, px: u16) -> Self {
        self.element.padding = [px; 4];
        self
    }

    /// Sets the left and the right padding to `x` pixels and the top and the bottom padding to `y` pixels.
    pub const fn pad_xy(mut self, x: u16, y: u16) -> Self {
        self.element.padding = [y, x, y, x];
        self
    }

    /// Sets the top padding to `px` pixels and keeps the other sides.
    pub const fn pad_top(mut self, px: u16) -> Self {
        self.element.padding[0] = px;
        self
    }

    /// Sets the right padding to `px` pixels and keeps the other sides.
    pub const fn pad_right(mut self, px: u16) -> Self {
        self.element.padding[1] = px;
        self
    }

    /// Sets the bottom padding to `px` pixels and keeps the other sides.
    pub const fn pad_bottom(mut self, px: u16) -> Self {
        self.element.padding[2] = px;
        self
    }

    /// Sets the left padding to `px` pixels and keeps the other sides.
    pub const fn pad_left(mut self, px: u16) -> Self {
        self.element.padding[3] = px;
        self
    }

    /// Sets spacing in logical pixels between siblings along the main axis, and also between lines (in `wrap`,
    /// `wrap_columns`, and `row_or_col`) or columns (in `masonry`) unless overridden with `line_gap`.
    pub const fn gap(mut self, px: u16) -> Self {
        self.element.gap = px;
        self
    }

    /// Sets the font size of the text in pixels, from 1 to 1023, and keeps its style. A size of 0 draws at 14 and a size above
    /// 1023 counts as 1023. A line of text is 15, 17, 19, 24 and 29 pixels tall at 12, 14, 16, 20 and 24.
    pub const fn font_size(mut self, px: u16) -> Self {
        let px = if px > FONT_PX_MASK { FONT_PX_MASK } else { px };
        self.element.font_size = (self.element.font_size & !FONT_PX_MASK) | px;
        self
    }

    /// Draws the text bold.
    pub const fn bold(mut self) -> Self {
        self.element.font_size |= FONT_BOLD;
        self
    }

    /// Draws the text italic.
    pub const fn italic(mut self) -> Self {
        self.element.font_size |= FONT_ITALIC;
        self
    }

    /// Draws the text in the monospace font, Cascadia Mono, where every character has the same advance. A tab has four of
    /// them and a `\r` none. With `bold` and `italic` it takes the bold and the italic of that font.
    pub const fn mono(mut self) -> Self {
        self.element.font_size |= FONT_MONO;
        self
    }

    /// Draws a line under each line of the text, in the color of the text.
    pub const fn underline(mut self) -> Self {
        self.element.font_size |= FONT_UNDERLINE;
        self
    }

    /// Draws a line through each line of the text, in the color of the text.
    pub const fn strikethrough(mut self) -> Self {
        self.element.font_size |= FONT_STRIKETHROUGH;
        self
    }

    /// Keeps the text inside the box. A line wider than the box ends with `…`, and when the lines outnumber what the height
    /// holds, the last line that fits ends with `…`. A wrapped text grows to all its lines, so `max_h` of N lines clamps it
    /// to N, about 1.4 times the font size per line. The element keeps its whole text for a selection and a copy.
    pub const fn ellipsis(mut self) -> Self {
        self.element.font_size |= FONT_ELLIPSIS;
        self
    }

    /// Enables `ellipsis` and shows the full text in a Host tooltip whenever `…` truncates it
    /// (`A11Y_TOOLTIP_WHEN_CUT`). Shows nothing while the text fits, with zero guest `render()` calls.
    pub const fn tooltip_when_cut(mut self) -> Self {
        self.element.font_size |= FONT_ELLIPSIS;
        self.element.a11y_flags |= A11Y_TOOLTIP_WHEN_CUT;
        self
    }

    /// Sets the fill color, `0xRRGGBBAA` with straight alpha. An alpha of 0 draws no fill.
    pub const fn bg(mut self, rgba: u32) -> Self {
        self.element.bg_color = rgba;
        self
    }

    /// Sets the color and the width in pixels of a border drawn inside the edge of the element, on all four sides or on the
    /// sides that `border_top`, `border_right`, `border_bottom` and `border_left` picked.
    /// The border takes no room. It is drawn over the outer pixels of the padding, so `pad(8)` with a border of 1
    /// pixel leaves 7 pixels between the border and the content.
    pub const fn border(mut self, rgba: u32, px: u8) -> Self {
        self.element.border_color = rgba;
        self.element.border_width = px;
        self
    }

    /// Sets the color of the text, `0xRRGGBBAA`. Without a call to `text_color`, text draws in `palette.text` of the
    /// `Ui`. Text in a color with alpha 0 is not drawn.
    pub const fn text_color(mut self, rgba: u32) -> Self {
        self.element.text_color = rgba;
        self.element.parent_index = TEXT_COLOR_SET;
        self
    }

    /// Sets the radius of the corners in pixels.
    pub const fn radius(mut self, px: u16) -> Self {
        self.element.corner_radius = px;
        self
    }

    /// Draws a black shadow at 40 % alpha around the element, blurred over `px` pixels. 0 draws none.
    /// The shadow passes the containers that hold the whole element, up to the nearest scroll container or the edge of the
    /// View. A container that cuts the element cuts its shadow too.
    pub const fn shadow(mut self, px: u8) -> Self {
        self.element.shadow_blur = px;
        self
    }

    /// Sets the id that `nak_sdk::Frame::clicked_id`, `nak_sdk::Frame::pressed_id`, `nak_sdk::Frame::focused_id`,
    /// `nak_sdk::Frame::submitted_id`, `nak_sdk::Frame::find_watch`, scroll state, scroll anchoring, `#fragment` routes,
    /// and `Ui::is_hovered` know the element by. An `id` other than `DISABLED_ID` does not take the pointer without
    /// `Style::takes_pointer`. `DISABLED_ID` stops hover and presses at itself without reporting either to the guest or to
    /// its ancestors.
    pub const fn id(mut self, id: u64) -> Self {
        self.element.id = id;
        self
    }

    /// Declares the element as a target of the pointer (`A11Y_TAKES_POINTER`) for a control built by hand, a box with its
    /// own `Style::hover` paint, or an opaque bar over controls. Built-in controls set it when given an `id` other than 0,
    /// and text inputs and `Style::top_layer` elements take the pointer by their kind without it. A target with an `id` of
    /// 0 stops hover and presses and lights its `Style::hover` paint, while `Style::active` paint and the `Pointer` cursor
    /// require an `id` other than 0.
    pub const fn takes_pointer(mut self) -> Self {
        self.element.a11y_flags |= A11Y_TAKES_POINTER;
        self
    }

    /// Declares the element as the target of a right press, of the `Menu` key and of `Shift+F10` on it or inside it
    /// (`A11Y_TAKES_RIGHT_CLICK`), read with `nak_sdk::Frame::right_clicked_id`, `nak_sdk::Frame::right_pressed_id` and
    /// `nak_sdk::Frame::is_context_menu_open`. Left presses, hover and drags stay with `takes_pointer` and `draggable`. A
    /// text input inside it keeps the editing menu of the Host unless it declares the bit too, and an element with an
    /// `id` of 0 and this bit keeps the right press from its declared ancestors.
    pub const fn takes_right_click(mut self) -> Self {
        self.element.a11y_flags |= A11Y_TAKES_RIGHT_CLICK;
        self
    }

    /// Hands the guest the box of the element in every frame, read with `nak_sdk::Frame::find_watch`, and runs `render()`
    /// when its size or its visibility changes (`WATCH_SIZE_AND_VISIBILITY`).
    pub const fn watch_size_and_visibility(mut self) -> Self {
        let flags = self.element.layout_flags & !WATCH_MASK;
        self.element.layout_flags = flags | WATCH_SIZE_AND_VISIBILITY << WATCH_SHIFT;
        self
    }

    /// Like `watch_size_and_visibility`, with `WATCH_SCROLL`.
    pub const fn watch_scroll(mut self) -> Self {
        let flags = self.element.layout_flags & !WATCH_MASK;
        self.element.layout_flags = flags | WATCH_SCROLL << WATCH_SHIFT;
        self
    }

    /// Marks the container as a radio group (`ROLE_RADIO_GROUP`). Inside it, `Tab` stops once on the selected radio and the
    /// arrow keys move the focus between radios and activate them.
    pub const fn radio_group(mut self) -> Self {
        self.element.role = ROLE_RADIO_GROUP;
        self
    }

    /// Marks a text input of one line as a password (`A11Y_PASSWORD`), as `<input type="password">` does. The Host draws one
    /// `•` for each character and keeps the text out of a copy, a cut and the IME, and refuses a password with `wrap`.
    pub const fn password(mut self) -> Self {
        self.element.a11y_flags |= A11Y_PASSWORD;
        self
    }

    /// Selects the whole text of a text input on the press that focuses it (`A11Y_SELECTS_ON_FOCUS`), so typing
    /// replaces a short value such as a hex color. The next press places the caret.
    pub const fn selects_on_focus(mut self) -> Self {
        self.element.a11y_flags |= A11Y_SELECTS_ON_FOCUS;
        self
    }

    /// Tells assistive technology that the control shows and hides another part of the page (`A11Y_EXPANDABLE`), with
    /// `is_open` for whether that part is on the page now. `Ui::select` and `Ui::disclosure` set it.
    pub const fn expanded(mut self, is_open: bool) -> Self {
        self.element.a11y_flags &= !A11Y_EXPANDED;
        self.element.a11y_flags |= A11Y_EXPANDABLE | (A11Y_EXPANDED * is_open as u16);
        self
    }

    /// Marks the chosen element of a group for assistive technology (`A11Y_SELECTED`), such as the link to the current
    /// page in a menu. Pass `false` to clear it. `Ui::select` sets it on the active option.
    pub const fn selected(mut self, is_selected: bool) -> Self {
        self.element.a11y_flags &= !A11Y_SELECTED;
        self.element.a11y_flags |= A11Y_SELECTED * is_selected as u16;
        self
    }

    /// Applies `f` to `self` when `cond` is `true`, otherwise returns `self` unchanged, letting conditional modifiers
    /// stay inline in a builder chain. If `f` upgrades a `Style` to `Style<Ext>`, both branches return `Style<Ext>`.
    #[inline]
    pub fn when<R: From<Self>>(self, cond: bool, f: impl FnOnce(Self) -> R) -> R {
        if cond { f(self) } else { R::from(self) }
    }

    const fn table(mut self) -> Self {
        self.element.layout_flags = with_container_mode(self.element.layout_flags, CONTAINER_TABLE);
        self
    }

    const fn paragraph(mut self) -> Self {
        self.element.layout_flags = with_container_mode(self.element.layout_flags, CONTAINER_PARAGRAPH);
        self
    }

    const fn with_role(mut self, role: u8) -> Self {
        self.element.role = role;
        self
    }

    // @INVARIANT The Host derives click handling and Tab stops from control roles, so page roles only replace other
    // page roles or `ROLE_NONE`
    const fn with_page_role(self, role: u8) -> Self {
        match self.element.role {
            ROLE_NONE | ROLE_HEADING | ROLE_TABLE..=ROLE_CODE => self.with_role(role),
            _ => self,
        }
    }

    const fn with_side(mut self, side: u8) -> Self {
        self.element.dir_level_side = (self.element.dir_level_side & !ALIGN_SIDE_MASK) | side;
        self
    }

    // A side drops `layer_inside`, which holds no side, so the last call wins
    const fn with_layer_side(mut self, side: u32) -> Self {
        let mut flags = self.element.layout_flags & !LAYER_SIDE_MASK;
        if (flags & LAYER_ALIGN_MASK) == LAYER_ALIGN_INSIDE {
            flags &= !LAYER_ALIGN_MASK;
        }
        self.element.layout_flags = flags | side;
        self
    }

    const fn with_layer_align(mut self, align: u32) -> Self {
        let flags = self.element.layout_flags & !LAYER_ALIGN_MASK;
        self.element.layout_flags = flags | align;
        self
    }
}

impl Style {
    /// The Host paints `paint` while the element under the pointer that takes it is this element or lies inside it without
    /// `DISABLED_ID` in between. An element that does not take the pointer follows its nearest ancestor that takes it.
    /// Each call sets its own part of the record, the last call for a part wins, what the `Style` already names (from
    /// `style_button` or `bake`) stays, and `Paint::NONE` removes the hover.
    pub const fn hover(self, paint: Paint) -> Style<Ext> {
        self.to_ext().hover(paint)
    }

    /// The Host paints `paint` over the hover paint while the hovered pointer target has an `id` other than 0 and is the
    /// pressed element, and shows the `Pointer` cursor over that target. An element that does not take the pointer follows
    /// its nearest ancestor that takes it. What the `Style` already names stays, and `Paint::NONE` removes the pressed
    /// paint and the `Pointer` cursor with it.
    pub const fn active(self, paint: Paint) -> Style<Ext> {
        self.to_ext().active(paint)
    }

    /// The Host makes the element at least `px` wide, also where its parent is narrower or its `max_w` is smaller. A
    /// bound of 0 keeps the bound the `Style` already names. A style with bounds for the elements of a loop is baked
    /// once before the loop with `Ui::bake`.
    pub const fn min_w(self, px: u16) -> Style<Ext> {
        self.to_ext().min_w(px)
    }

    /// The Host makes the element at most `px` wide, also when it expands or its content is wider, and its `min_w` wins
    /// where it is larger. In a row, and on each line of a wrapping row, the width a capped child leaves goes to the
    /// other expanding children. `center_main` centers what none of them takes. A bound of 0 keeps the bound the
    /// `Style` already names. A style with bounds for the elements of a loop is baked once before the loop
    /// with `Ui::bake`.
    pub const fn max_w(self, px: u16) -> Style<Ext> {
        self.to_ext().max_w(px)
    }

    /// The Host makes the element at least `px` tall, also where its parent is shorter or its `max_h` is smaller. A
    /// bound of 0 keeps the bound the `Style` already names. A style with bounds for the elements of a loop is baked
    /// once before the loop with `Ui::bake`.
    pub const fn min_h(self, px: u16) -> Style<Ext> {
        self.to_ext().min_h(px)
    }

    /// The Host makes the element at most `px` tall, also when it expands or its content is taller, and its `min_h`
    /// wins where it is larger. In a column the height a capped child leaves goes to the other expanding children, and
    /// `center_main` centers what none of them takes. A bound of 0 keeps the bound the `Style` already names. A style
    /// with bounds for the elements of a loop is baked once before the loop with `Ui::bake`.
    pub const fn max_h(self, px: u16) -> Style<Ext> {
        self.to_ext().max_h(px)
    }

    /// Sets width in thousandths of the viewport width (like CSS `vw`, clamped at 1000), including padding and border.
    /// Updates on resize without waking the guest, bounded by `min_w` and `max_w`. An explicit `w` or `w_permille`
    /// overrides it, and `0` leaves any existing value unchanged. Bake once with `Ui::bake` before reusing in a loop.
    pub const fn w_view_permille(self, permille: u16) -> Style<Ext> {
        self.to_ext().w_view_permille(permille)
    }

    /// Sets height in thousandths of the viewport height (like CSS `dvh`, clamped at 1000), including padding and border.
    /// Updates on resize without waking the guest, bounded by `min_h` and `max_h` (so
    /// `h_view_permille(700).min_h(320).max_h(800)` matches CSS `clamp(320px, 70dvh, 800px)`). An explicit `h` overrides
    /// it, and `0` leaves any existing value unchanged. Bake once with `Ui::bake` before reusing in a loop.
    pub const fn h_view_permille(self, permille: u16) -> Style<Ext> {
        self.to_ext().h_view_permille(permille)
    }

    /// Sets vertical spacing in logical pixels between lines (in `wrap`, `wrap_columns`, and `row_or_col`) or between
    /// stacked cards in each `masonry` column, leaving `gap` to control horizontal spacing only. In a paragraph it is
    /// the space between the lines, so a long text with room between its lines is
    /// `ui.paragraph(body.line_gap(4), |ui| ui.text(body, text))`. Bake once with `Ui::bake` before reusing in a loop.
    pub const fn line_gap(self, px: u16) -> Style<Ext> {
        self.to_ext().line_gap(px)
    }

    /// Enables `expand_w` with a proportional grow weight. Free width in a row, wrapping line, or stack is split by
    /// weight (`expand_w` alone has weight 1, and `0` is treated as 1). `max_w` still caps the element, and `w_permille`
    /// takes precedence over `grow_w`. Bake once with `Ui::bake` before reusing in a loop.
    pub const fn grow_w(self, weight: u8) -> Style<Ext> {
        self.to_ext().grow_w(weight)
    }

    /// Enables `expand_h` with a proportional grow weight. Free height in a column is split by weight (`expand_h` alone
    /// has weight 1, and `0` is treated as 1). `max_h` still caps the element. Bake once with `Ui::bake` before reusing
    /// in a loop.
    pub const fn grow_h(self, weight: u8) -> Style<Ext> {
        self.to_ext().grow_h(weight)
    }

    /// Offsets an element by `x` logical pixels right and `y` pixels down (negative values move left or up). On an
    /// overlay or top layer, the offset is relative to its anchor position (flipping a top layer negates the flipped
    /// axis). On a sticky element, `x` and `y` inset it from the edges it sticks to (so `offset(0, 12)` with
    /// `anchor_bottom` pins it 12 pixels above the bottom). On a normal-flow child, the offset shifts the placed box
    /// and its subtree without moving siblings or scroll bounds.
    ///
    /// Pass 0 rejects offsets on the root element or values outside `±(1 << 29)` pixels (`InvalidElementExt`).
    pub const fn offset(self, x: i32, y: i32) -> Style<Ext> {
        self.to_ext().offset(x, y)
    }

    /// Offsets an element by `x` and `y` thousandths (`-10_000..=10_000`). On an overlay or top layer, thousandths are
    /// relative to the parent's inner size. On a sticky element, thousandths are relative to the sticky scroll
    /// container's content box. On a normal-flow child, thousandths are relative to the element's own solved width and
    /// height (like CSS `transform: translate(%)`), shifting its placed box and subtree without moving siblings.
    pub const fn offset_permille(self, x: i32, y: i32) -> Style<Ext> {
        self.to_ext().offset_permille(x, y)
    }

    /// Makes the element a track for the `cq_*` lengths of the elements inside it. The progress of the track is 0 up to an
    /// inner width of `floor` logical pixels, 1 from `ceil` on, and goes from 0 to 1 between the two. A track with no width
    /// keeps the width of its content at full size, so a track that follows the room it gets has `expand_w`, a width or a
    /// share. A guest frame with `floor >= ceil` fails with `InvalidElementExt`, and with both at 0 the element is no track.
    pub const fn cq_track(self, floor: u16, ceil: u16) -> Style<Ext> {
        self.to_ext().cq_track(floor, ceil)
    }

    /// Makes the element a column that fills the width of its parent and holds only the rows near the view, with
    /// `WATCH_SCROLL`, so a list of 100,000 rows writes about three view heights of them. A narrower list sets `max_w`.
    /// `above_h` is the estimated height of the rows above the first written row and `below_h` of the rows below the last
    /// one, in logical pixels, each 0 where that end of the list is written. The view is the scrollport of the nearest
    /// ancestor that scrolls on y. The Host makes the column `above_h + rows + below_h` tall and places the written rows
    /// `above_h` below its top, so the thumb, End and the keys of that ancestor see every row. It runs `render()` only when
    /// the view comes within half a view height of an end of the written rows that is no end of the list. A list in a box
    /// sits in a `col().h(300).scroll_y()`, and a list in the page sits in a root that scrolls.
    ///
    /// The `WatchEntry` of the list reads as the entry of a list that scrolls itself, with `h` the height of the view and
    /// `scroll_y` the top of the view below the top of the list. The guest writes its rows around the row of its
    /// `anchor_id`, read with `item_index`, from `(h + anchor_offset).max(0)` of height above it down to
    /// `(2 * h - anchor_offset).max(h)` below its top. It counts the rows that fill a height by
    /// `(rendered_h / rows_written).max(1)` of its last frame, and by its estimate only before its first entry. With an
    /// `anchor_id` of 0 or of no row it starts at the row its estimate puts at `scroll_y.max(0)`, at most the last row. It
    /// ends the range at the count of rows, and counts by its estimate when its last frame wrote no row. `above_h` is the
    /// first written row times the estimate of a row and its gap, and `below_h` the rows after the last written one times
    /// the same, so the first row gives 0 above and the last row 0 below. The Host keeps the anchor in place when an
    /// estimate is off.
    ///
    /// A guest frame fails with `InvalidElementExt` when the block sits on the root, on an element that scrolls, is a leaf
    /// or has text, or on a main alignment other than start. It fails the same way with a height the guest sets, as `h`,
    /// `expand_h` or `max_h`, and with a word past `1 << 29` pixels.
    pub const fn virtual_list(self, above_h: u32, below_h: u32) -> Style<Ext> {
        self.to_ext().virtual_list(above_h, below_h)
    }

    /// Names the track of the element with `name` for `cq_of`, and 0 is no name. An element with no `cq_track` takes no name.
    pub const fn cq_name(self, name: u8) -> Style<Ext> {
        self.to_ext().cq_name(name)
    }

    /// Sets the padding of all four sides to `px` pixels, as `pad` does, and to `floor` pixels at the floor of the nearest
    /// track above the element. The padding goes from `floor` at the floor of the track to `px` at its ceil, and with no
    /// track above the element it stays at `px`. A `floor` above `px` makes it grow as the track narrows.
    pub const fn cq_pad(self, floor: u16, px: u16) -> Style<Ext> {
        self.to_ext().cq_pad(floor, px)
    }

    /// Like `cq_pad`, with the left and the right padding from `x[0]` pixels at the floor to `x[1]` at the ceil, and the top
    /// and the bottom padding from `y[0]` to `y[1]`.
    pub const fn cq_pad_xy(self, x: [u16; 2], y: [u16; 2]) -> Style<Ext> {
        self.to_ext().cq_pad_xy(x, y)
    }

    /// Sets the gap to `px` pixels, as `gap` does, and to `floor` pixels at the floor of the track, as `cq_pad` sets the
    /// padding.
    pub const fn cq_gap(self, floor: u16, px: u16) -> Style<Ext> {
        self.to_ext().cq_gap(floor, px)
    }

    /// Sets the font size to `px` pixels, as `font_size` does, and to `floor` pixels at the floor of the track, as `cq_pad`
    /// sets the padding. A size of 0 counts as 14 and a size above 1023 as 1023.
    pub const fn cq_font_size(self, floor: u16, px: u16) -> Style<Ext> {
        self.to_ext().cq_font_size(floor, px)
    }

    /// Sets the corner radius to `px` pixels, as `radius` does, and to `floor` pixels at the floor of the track, as `cq_pad`
    /// sets the padding.
    pub const fn cq_radius(self, floor: u16, px: u16) -> Style<Ext> {
        self.to_ext().cq_radius(floor, px)
    }

    /// Sets the shadow blur to `px` pixels, as `shadow` does, and to `floor` pixels at the floor of the track, as `cq_pad`
    /// sets the padding.
    pub const fn cq_shadow(self, floor: u8, px: u8) -> Style<Ext> {
        self.to_ext().cq_shadow(floor, px)
    }

    /// Sets the width to `px` pixels, as `w` does, and to `floor` pixels at the floor of the track, as `cq_pad` sets the
    /// padding. A `floor` of 0 counts as 1. With a `px` of 0 the content sets the width at every width of the track.
    pub const fn cq_w(self, floor: u16, px: u16) -> Style<Ext> {
        self.to_ext().cq_w(floor, px)
    }

    /// Sets the height to `px` pixels, as `h` does, and to `floor` pixels at the floor of the track, as `cq_pad` sets the
    /// padding. A `floor` of 0 counts as 1. With a `px` of 0 the content sets the height at every width of the track.
    pub const fn cq_h(self, floor: u16, px: u16) -> Style<Ext> {
        self.to_ext().cq_h(floor, px)
    }

    /// Takes the `cq_*` lengths of the element from the nearest track named `name` above it, past the tracks with other
    /// names. A name of 0 keeps the name the `Style` already holds, and with no name they follow the nearest track.
    pub const fn cq_of(self, name: u8) -> Style<Ext> {
        self.to_ext().cq_of(name)
    }

    /// Moves the `cq_*` lengths of the element along a straight line between the floor and the ceil of the track. With no
    /// call they follow a smoothstep.
    pub const fn cq_linear(self) -> Style<Ext> {
        self.to_ext().cq_linear()
    }

    /// Sets the pointer cursor shown by the Host when the pointer hovers over the element or its descendants. A
    /// descendant that sets a hint shows the hint it set. A descendant with `DISABLED_ID` never shows this hint.
    pub const fn cursor(self, cursor: Cursor) -> Style<Ext> {
        self.to_ext().cursor(cursor)
    }

    /// Marks the element as a drag handle that takes the pointer, so a left press starts a Host pointer drag, keeps page
    /// text selection off, locks the element cursor icon until release, and wakes the guest on pointer move, release and
    /// cancel. Give a handle an `id` when the app reads which handle was pressed from `clicked_id`.
    pub const fn draggable(self) -> Style<Ext> {
        self.to_ext().draggable()
    }

    /// Preserves a scroll container's offset across route changes in the same app, such as a sidebar menu. Other
    /// containers reset to the top on a new path. The container stays in place while it remains on screen, and Back
    /// restores it if a route omitted it or switched apps. Keep the same `id` across pages and keep the container in
    /// the frame while the next page loads. `#fragment` links and `Ui::scroll_into_view` targeting an element inside
    /// still scroll it. Pass 0 rejects this on the root and on elements without `scroll_y` or `scroll_x`.
    pub const fn keeps_scroll(self) -> Style<Ext> {
        self.to_ext().keeps_scroll()
    }

    /// Sets the color and the width of the border as `border` does, and draws it on the top side and on the sides that
    /// `border_right`, `border_bottom` or `border_left` pick. The sides share one color and one width, which the last call
    /// sets. A style with sides for the elements of a loop is baked once before the loop with `Ui::bake`.
    pub const fn border_top(self, rgba: u32, px: u8) -> Style<Ext> {
        self.to_ext().border_top(rgba, px)
    }

    /// Like `border_top`, on the right side.
    pub const fn border_right(self, rgba: u32, px: u8) -> Style<Ext> {
        self.to_ext().border_right(rgba, px)
    }

    /// Like `border_top`, on the bottom side.
    pub const fn border_bottom(self, rgba: u32, px: u8) -> Style<Ext> {
        self.to_ext().border_bottom(rgba, px)
    }

    /// Like `border_top`, on the left side.
    pub const fn border_left(self, rgba: u32, px: u8) -> Style<Ext> {
        self.to_ext().border_left(rgba, px)
    }

    /// Draws a picture of `Ui::pixels` at the largest size of its aspect inside the content box, as `contain` in CSS
    /// `object-fit`. A picture with no fit draws this way.
    pub const fn fit_contain(self) -> Style<Ext> {
        self.to_ext().fit_contain()
    }

    /// Draws a picture of `Ui::pixels` at the smallest size of its aspect that covers the content box and cuts what passes
    /// the box, as `cover` in CSS `object-fit`.
    pub const fn fit_cover(self) -> Style<Ext> {
        self.to_ext().fit_cover()
    }

    /// Stretches a picture of `Ui::pixels` over the content box, as `fill` in CSS `object-fit`.
    pub const fn fit_fill(self) -> Style<Ext> {
        self.to_ext().fit_fill()
    }

    /// Draws a picture of `Ui::pixels` at its own size, or at the largest size of its aspect inside the content box when
    /// its own size passes the box, as the scale down of CSS `object-fit`.
    pub const fn fit_scale_down(self) -> Style<Ext> {
        self.to_ext().fit_scale_down()
    }

    /// Draws a picture of `Ui::pixels` at its own size, centered in the content box and cut by the box, as `none` in CSS
    /// `object-fit`.
    pub const fn fit_none(self) -> Style<Ext> {
        self.to_ext().fit_none()
    }

    /// Draws each pixel of the screen from the nearest pixel of a picture of `Ui::pixels`, for pixel art and a canvas. A
    /// picture without it blends the pixels around each point it draws.
    pub const fn pixelated(self) -> Style<Ext> {
        self.to_ext().pixelated()
    }

    /// Draws a picture of `Ui::pixels` with its background, its border and its shadow at `opacity` out of 255, as CSS
    /// `opacity` does. A picture without it is opaque. On an element that is no picture it fails the frame with
    /// `InvalidElementExt`.
    pub const fn opacity(self, opacity: u8) -> Style<Ext> {
        self.to_ext().opacity(opacity)
    }

    /// This style as a `Style<Ext>` with no paint and no bound, so the two arms of an `if` that sets `min_w` in one
    /// arm have one type. A guest that holds a `&mut Ui` turns a `Style<Ext>` into a `Style` with `Ui::bake`.
    pub const fn to_ext(self) -> Style<Ext> {
        Style {
            element: self.element,
            ext: Ext {
                hover: None,
                active: None,
                min_w: 0,
                max_w: 0,
                min_h: 0,
                max_h: 0,
                view: [0; 2],
                line_gap_plus_one: 0,
                grow: 0,
                cq_track: 0,
                cq_name: 0,
                cq_lengths: [0; 5],
                cq_of: 0,
                offset_mask: 0,
                offset: [0; 2],
                cursor: CURSOR_AUTO,
                drag_capture: false,
                keeps_scroll: false,
                border_sides: 0,
                has_virtual_list: false,
                virtual_list: [0; 2],
                image_size: 0,
                image_mode: 0,
                image_alt: [0; 2],
            },
        }
    }

    const fn ext(mut self, ext_index: u32) -> Self {
        self.element.ext_index = ext_index;
        self
    }

    const fn a11y(mut self, flags: u16) -> Self {
        self.element.a11y_flags |= flags;
        self
    }

    const fn invalid_when(mut self, is_invalid: bool, danger: u32) -> Self {
        self.element.a11y_flags |= A11Y_INVALID * is_invalid as u16;
        if is_invalid && self.element.id != DISABLED_ID {
            self.element.border_color = danger;
        }
        self
    }

    const fn text_input_leaf(mut self) -> Self {
        self.element.layout_flags = with_leaf_kind(self.element.layout_flags, LEAF_TEXT_INPUT);
        self.element.role = ROLE_TEXT_INPUT;
        self
    }

    // A control with the id 0 stays a box, so a press on it reaches the card around it
    const fn control_id(mut self, id: u64) -> Self {
        self.element.id = id;
        self.element.a11y_flags |= A11Y_TAKES_POINTER * (id != 0) as u16;
        self
    }

    const fn has_text_color(&self) -> bool {
        self.element.parent_index == TEXT_COLOR_SET
    }
}

// Stable Rust has no const trait methods (`const_trait_impl`), so a const fn cannot call a method of `E`, and the
// builders of the record are written for `Style<Ext>` and again for `Style`
impl Style<Ext> {
    /// Like the `hover` of `Style` above, on a style that already carries a record.
    pub const fn hover(mut self, paint: Paint) -> Self {
        self.ext.hover = Some(paint);
        self
    }

    /// Like the `active` of `Style` above, on a style that already carries a record.
    pub const fn active(mut self, paint: Paint) -> Self {
        self.ext.active = Some(paint);
        self
    }

    /// Like the `min_w` of `Style` above, on a style that already carries a record.
    pub const fn min_w(mut self, px: u16) -> Self {
        self.ext.min_w = px;
        self
    }

    /// Like the `max_w` of `Style` above, on a style that already carries a record.
    pub const fn max_w(mut self, px: u16) -> Self {
        self.ext.max_w = px;
        self
    }

    /// Like the `min_h` of `Style` above, on a style that already carries a record.
    pub const fn min_h(mut self, px: u16) -> Self {
        self.ext.min_h = px;
        self
    }

    /// Like the `max_h` of `Style` above, on a style that already carries a record.
    pub const fn max_h(mut self, px: u16) -> Self {
        self.ext.max_h = px;
        self
    }

    /// Like the `w_view_permille` of `Style` above, on a style that already carries a record.
    pub const fn w_view_permille(mut self, permille: u16) -> Self {
        if permille == 0 {
            return self;
        }
        self.ext.view[0] = cut_view_permille(permille);
        self.element.width = 0;
        self.element.layout_flags &= !LAYOUT_WIDTH_PERMILLE;
        self.ext.cq_lengths[3] &= !((CQ_LERP_WIDTH as u32) << CQ_LERP_FLAGS_SHIFT);
        self
    }

    /// Like the `h_view_permille` of `Style` above, on a style that already carries a record.
    pub const fn h_view_permille(mut self, permille: u16) -> Self {
        if permille == 0 {
            return self;
        }
        self.ext.view[1] = cut_view_permille(permille);
        self.element.height = 0;
        self.ext.cq_lengths[3] &= !((CQ_LERP_HEIGHT as u32) << CQ_LERP_FLAGS_SHIFT);
        self
    }

    /// Same as [`Style::line_gap`], preserving existing extension fields.
    pub const fn line_gap(mut self, px: u16) -> Self {
        let px = if px > u16::MAX - 1 { u16::MAX - 1 } else { px };
        self.ext.line_gap_plus_one = px + 1;
        self
    }

    /// Same as [`Style::grow_w`], preserving existing extension fields.
    pub const fn grow_w(mut self, weight: u8) -> Self {
        self.element.layout_flags |= LAYOUT_EXPAND_W;
        let weight = if weight == 0 { 1 } else { weight as u16 };
        self.ext.grow = (self.ext.grow & 0xFF00) | weight;
        self
    }

    /// Same as [`Style::grow_h`], preserving existing extension fields.
    pub const fn grow_h(mut self, weight: u8) -> Self {
        self.element.layout_flags |= LAYOUT_EXPAND_H;
        let weight = if weight == 0 { 1 } else { weight as u16 };
        self.ext.grow = (self.ext.grow & 0x00FF) | weight << 8;
        self
    }

    /// Same as [`Style::offset`], preserving existing extension fields.
    pub const fn offset(mut self, x: i32, y: i32) -> Self {
        self.ext.offset_mask = EXT_OFFSET;
        self.ext.offset = [x as u32, y as u32];
        self
    }

    /// Same as [`Style::offset_permille`], preserving existing extension fields.
    pub const fn offset_permille(mut self, x: i32, y: i32) -> Self {
        self.ext.offset_mask = EXT_OFFSET | EXT_OFFSET_X_PERMILLE | EXT_OFFSET_Y_PERMILLE;
        self.ext.offset = [x as u32, y as u32];
        self
    }

    /// Like the `cq_track` of `Style` above, on a style that already carries a record.
    pub const fn cq_track(mut self, floor: u16, ceil: u16) -> Self {
        self.ext.cq_track = floor as u32 | (ceil as u32) << 16;
        self
    }

    /// Like the `virtual_list` of `Style` above, on a style that already carries a record.
    pub const fn virtual_list(self, above_h: u32, below_h: u32) -> Self {
        let mut style = self.col().expand_w().watch_scroll();
        style.ext.has_virtual_list = true;
        style.ext.virtual_list = [above_h, below_h];
        style
    }

    /// Like the `cq_name` of `Style` above, on a style that already carries a record.
    pub const fn cq_name(mut self, name: u8) -> Self {
        self.ext.cq_name = name;
        self
    }

    /// Like the `cq_pad` of `Style` above, on a style that already carries a record.
    pub const fn cq_pad(self, floor: u16, px: u16) -> Self {
        self.cq_pad_xy([floor, px], [floor, px])
    }

    /// Like the `cq_pad_xy` of `Style` above, on a style that already carries a record.
    pub const fn cq_pad_xy(self, x: [u16; 2], y: [u16; 2]) -> Self {
        let mut style = self.pad_xy(x[1], y[1]);
        let sides = y[0] as u32 | (x[0] as u32) << 16;
        style.ext.cq_lengths[0] = sides;
        style.ext.cq_lengths[1] = sides;
        style.with_cq_flag(CQ_LERP_PADDING)
    }

    /// Like the `cq_gap` of `Style` above, on a style that already carries a record.
    pub const fn cq_gap(self, floor: u16, px: u16) -> Self {
        let mut style = self.gap(px);
        style.ext.cq_lengths[2] = (style.ext.cq_lengths[2] & 0xFFFF_0000) | floor as u32;
        style.with_cq_flag(CQ_LERP_GAP)
    }

    /// Like the `cq_font_size` of `Style` above, on a style that already carries a record.
    pub const fn cq_font_size(self, floor: u16, px: u16) -> Self {
        let mut style = self.font_size(px);
        let floor = match floor {
            0 => DEFAULT_FONT_PX,
            floor if floor > FONT_PX_MASK => FONT_PX_MASK,
            floor => floor,
        };
        style.ext.cq_lengths[2] = (style.ext.cq_lengths[2] & 0xFFFF) | (floor as u32) << 16;
        style.with_cq_flag(CQ_LERP_FONT_SIZE)
    }

    /// Like the `cq_radius` of `Style` above, on a style that already carries a record.
    pub const fn cq_radius(self, floor: u16, px: u16) -> Self {
        let mut style = self.radius(px);
        style.ext.cq_lengths[3] = (style.ext.cq_lengths[3] & 0xFFFF_0000) | floor as u32;
        style.with_cq_flag(CQ_LERP_RADIUS)
    }

    /// Like the `cq_shadow` of `Style` above, on a style that already carries a record.
    pub const fn cq_shadow(self, floor: u8, px: u8) -> Self {
        let mut style = self.shadow(px);
        style.ext.cq_lengths[3] = (style.ext.cq_lengths[3] & !CQ_BLUR_BITS) | (floor as u32) << 16;
        style.with_cq_flag(CQ_LERP_SHADOW)
    }

    /// Like the `cq_w` of `Style` above, on a style that already carries a record.
    pub const fn cq_w(self, floor: u16, px: u16) -> Self {
        let mut style = self.w(px);
        let floor = if floor == 0 { 1 } else { floor };
        style.ext.cq_lengths[4] = (style.ext.cq_lengths[4] & 0xFFFF_0000) | floor as u32;
        style.with_cq_flag(CQ_LERP_WIDTH)
    }

    /// Like the `cq_h` of `Style` above, on a style that already carries a record.
    pub const fn cq_h(self, floor: u16, px: u16) -> Self {
        let mut style = self.h(px);
        let floor = if floor == 0 { 1 } else { floor };
        style.ext.cq_lengths[4] = (style.ext.cq_lengths[4] & 0xFFFF) | (floor as u32) << 16;
        style.with_cq_flag(CQ_LERP_HEIGHT)
    }

    /// Like the `cq_of` of `Style` above, on a style that already carries a record.
    pub const fn cq_of(mut self, name: u8) -> Self {
        self.ext.cq_of = name;
        self
    }

    /// Like the `cq_linear` of `Style` above, on a style that already carries a record.
    pub const fn cq_linear(self) -> Self {
        self.with_cq_flag(CQ_LERP_LINEAR)
    }

    /// Like the `cursor` of `Style` above, on a style that already carries a record.
    pub const fn cursor(mut self, cursor: Cursor) -> Self {
        self.ext.cursor = cursor as u8;
        self
    }

    /// Like the `draggable` of `Style` above, on a style that already carries a record.
    pub const fn draggable(mut self) -> Self {
        self.ext.drag_capture = true;
        self.element.a11y_flags |= A11Y_TAKES_POINTER;
        self
    }

    /// Like the `keeps_scroll` of `Style` above, on a style that already carries a record.
    pub const fn keeps_scroll(mut self) -> Self {
        self.ext.keeps_scroll = true;
        self
    }

    /// Like the `border_top` of `Style` above, on a style that already carries a record.
    pub const fn border_top(self, rgba: u32, px: u8) -> Self {
        self.border(rgba, px).with_border_side(BORDER_TOP)
    }

    /// Like the `border_right` of `Style` above, on a style that already carries a record.
    pub const fn border_right(self, rgba: u32, px: u8) -> Self {
        self.border(rgba, px).with_border_side(BORDER_RIGHT)
    }

    /// Like the `border_bottom` of `Style` above, on a style that already carries a record.
    pub const fn border_bottom(self, rgba: u32, px: u8) -> Self {
        self.border(rgba, px).with_border_side(BORDER_BOTTOM)
    }

    /// Like the `border_left` of `Style` above, on a style that already carries a record.
    pub const fn border_left(self, rgba: u32, px: u8) -> Self {
        self.border(rgba, px).with_border_side(BORDER_LEFT)
    }

    /// Like the `fit_contain` of `Style` above, on a style that already carries a record.
    pub const fn fit_contain(self) -> Self {
        self.with_image_mode(IMAGE_FIT_CONTAIN, IMAGE_FIT_MASK)
    }

    /// Like the `fit_cover` of `Style` above, on a style that already carries a record.
    pub const fn fit_cover(self) -> Self {
        self.with_image_mode(IMAGE_FIT_COVER, IMAGE_FIT_MASK)
    }

    /// Like the `fit_fill` of `Style` above, on a style that already carries a record.
    pub const fn fit_fill(self) -> Self {
        self.with_image_mode(IMAGE_FIT_FILL, IMAGE_FIT_MASK)
    }

    /// Like the `fit_scale_down` of `Style` above, on a style that already carries a record.
    pub const fn fit_scale_down(self) -> Self {
        self.with_image_mode(IMAGE_FIT_SCALE_DOWN, IMAGE_FIT_MASK)
    }

    /// Like the `fit_none` of `Style` above, on a style that already carries a record.
    pub const fn fit_none(self) -> Self {
        self.with_image_mode(IMAGE_FIT_NONE, IMAGE_FIT_MASK)
    }

    /// Like the `pixelated` of `Style` above, on a style that already carries a record.
    pub const fn pixelated(self) -> Self {
        self.with_image_mode(IMAGE_PIXELATED, IMAGE_PIXELATED)
    }

    /// Like the `opacity` of `Style` above, on a style that already carries a record.
    pub const fn opacity(self, opacity: u8) -> Self {
        let transparency = (u8::MAX - opacity) as u32;
        self.with_image_mode(
            transparency << IMAGE_TRANSPARENCY_SHIFT,
            (u8::MAX as u32) << IMAGE_TRANSPARENCY_SHIFT,
        )
    }

    const fn with_cq_flag(mut self, flag: u8) -> Self {
        self.ext.cq_lengths[3] |= (flag as u32) << CQ_LERP_FLAGS_SHIFT;
        self
    }

    const fn with_border_side(mut self, side: u8) -> Self {
        self.ext.border_sides |= side;
        self
    }

    // The bits of a field a style set win over the record it extends, so a fit added to a pixelated record keeps it pixelated
    const fn with_image_mode(mut self, value: u32, bits: u32) -> Self {
        let mode = self.ext.image_mode;
        let mode_word = (mode & IMAGE_MODE_BITS & !bits) | value;
        let set_bits = (mode >> IMAGE_SET_BITS_SHIFT) | bits;
        self.ext.image_mode = mode_word | set_bits << IMAGE_SET_BITS_SHIFT;
        self
    }
}

impl From<Style> for Style<Ext> {
    fn from(style: Style) -> Self {
        style.to_ext()
    }
}

impl Default for Style {
    fn default() -> Self {
        Self::new()
    }
}

/// Structural role of an element for assistive technology, passed to `Style::role`. Built-in widgets such as
/// `Ui::button` and `Ui::heading` set their own roles.
#[repr(u8)]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Role {
    /// Table holding header and data rows (`ROLE_HEADER_ROW` and `Role::Row`). `Ui::table` sets this automatically.
    Table = ROLE_TABLE,
    /// Table row. Each child is a cell.
    Row = ROLE_ROW,
    /// List that holds `ListItem` elements.
    List = ROLE_LIST,
    /// Item of a `List`.
    ListItem = ROLE_LIST_ITEM,
    /// Quoted block.
    Quote = ROLE_QUOTE,
    /// Code block or inline code.
    Code = ROLE_CODE,
}

/// Pointer cursor hint shown by the Host when hovering over an element or dragging a `draggable` handle.
#[repr(u8)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum Cursor {
    /// Defers to an ancestor cursor hint or to the Host default for the element.
    #[default]
    Auto = CURSOR_AUTO,
    /// Standard arrow cursor.
    Default = CURSOR_DEFAULT,
    /// Pointing hand cursor.
    Pointer = CURSOR_POINTER,
    /// Text I-beam cursor.
    Text = CURSOR_TEXT,
    /// Horizontal resize cursor for vertical splitters and sidebars.
    ColResize = CURSOR_COL_RESIZE,
    /// Vertical resize cursor for horizontal splitters and bottom panes.
    RowResize = CURSOR_ROW_RESIZE,
    /// Top-left to bottom-right diagonal resize cursor for bottom-right corner grips.
    NwseResize = CURSOR_NWSE_RESIZE,
    /// Top-right to bottom-left diagonal resize cursor.
    NeswResize = CURSOR_NESW_RESIZE,
    /// Four-way move cursor.
    Move = CURSOR_MOVE,
    /// Open hand cursor for grabbable controls.
    Grab = CURSOR_GRAB,
    /// Closed hand cursor while dragging a grabbed control.
    Grabbing = CURSOR_GRABBING,
    /// Precision crosshair cursor.
    Crosshair = CURSOR_CROSSHAIR,
    /// Action not allowed cursor.
    NotAllowed = CURSOR_NOT_ALLOWED,
}

/// Optional extra properties attached to a `Style`, such as hover and pressed `Paint` states,
/// min and max size bounds, line gap, offsets of overlays and sticky elements, cursor hints, drag capture, border sides,
/// `cq_*` lengths, the window of a virtual list and how a picture fits its box.
/// When layered on an existing `Style`, `None` or `0` keeps the base value while an empty `Paint`
/// clears the hover or pressed override.
#[rustfmt::skip]
#[derive(Copy, Clone)]
pub struct Ext {
    hover             : Option<Paint>,
    active            : Option<Paint>,
    min_w             : u16,
    max_w             : u16,
    min_h             : u16,
    max_h             : u16,
    view              : [u16; 2],
    line_gap_plus_one : u16,
    grow              : u16,
    cq_track          : u32,
    cq_lengths        : [u32; 5],
    cq_name           : u8,
    cq_of             : u8,
    offset_mask       : u32,
    offset            : [u32; 2],
    cursor            : u8,
    drag_capture      : bool,
    keeps_scroll      : bool,
    border_sides      : u8,
    has_virtual_list  : bool,
    virtual_list      : [u32; 2],
    image_size        : u32,
    image_mode        : u32,
    image_alt         : [u32; 2],
}

/// Visual overrides applied during hover or active states. Any field left unset inherits from the element's `Style`.
#[derive(Copy, Clone, Default)]
pub struct Paint {
    fields: u32,
    block: [u32; 4],
}

impl Paint {
    /// An empty paint. Passed to `Style::hover` or `Style::active`, it removes that paint from the `Style`.
    pub const NONE: Self = Self::new();

    /// An empty paint with no overrides.
    pub const fn new() -> Self {
        Self {
            fields: 0,
            block: [0; 4],
        }
    }

    /// Replaces the fill color while the state lasts. A picture keeps its pixels.
    pub const fn bg(mut self, rgba: u32) -> Self {
        self.block[0] = rgba;
        self.fields |= EXT_PAINT_BG;
        self
    }

    /// Replaces the border color and width while the state lasts, on the sides of the `Style`.
    pub const fn border(mut self, rgba: u32, px: u8) -> Self {
        let [radius_low, radius_high, _, shadow] = self.block[3].to_le_bytes();
        self.block[1] = rgba;
        self.block[3] = u32::from_le_bytes([radius_low, radius_high, px, shadow]);
        self.fields |= EXT_PAINT_BORDER_COLOR | EXT_PAINT_BORDER_WIDTH;
        self
    }

    /// Replaces the text color while the state lasts.
    pub const fn text_color(mut self, rgba: u32) -> Self {
        self.block[2] = rgba;
        self.fields |= EXT_PAINT_TEXT_COLOR;
        self
    }

    /// Replaces the corner radius while the state lasts.
    pub const fn radius(mut self, px: u16) -> Self {
        let [_, _, border_width, shadow] = self.block[3].to_le_bytes();
        let [radius_low, radius_high] = px.to_le_bytes();
        self.block[3] = u32::from_le_bytes([radius_low, radius_high, border_width, shadow]);
        self.fields |= EXT_PAINT_RADIUS;
        self
    }

    /// Replaces the shadow blur while the state lasts.
    pub const fn shadow(mut self, px: u8) -> Self {
        let [radius_low, radius_high, border_width, _] = self.block[3].to_le_bytes();
        self.block[3] = u32::from_le_bytes([radius_low, radius_high, border_width, px]);
        self.fields |= EXT_PAINT_SHADOW;
        self
    }
}

/// What the builders of `Ui` build an element from, a `Style` as it is or a `Style<Ext>` whose record is written first.
/// The trait is sealed, so only `nak_ui` implements it.
pub trait IntoStyle: sealed::IntoStyle + Into<Style<Ext>> {
    /// Turns `self` into a `Style`, after writing its ext record into the frame of `ui`.
    fn into_style<S: ElementSink>(self, ui: &mut Ui<S>) -> Style;
}

impl IntoStyle for Style {
    #[inline(always)]
    fn into_style<S: ElementSink>(self, _ui: &mut Ui<S>) -> Style {
        self
    }
}

impl IntoStyle for Style<Ext> {
    #[inline(always)]
    fn into_style<S: ElementSink>(self, ui: &mut Ui<S>) -> Style {
        ui.bake(self)
    }
}

/// One size of the viewport as `Ui::viewport_width` or `Ui::viewport_height` returns it. Each comparison narrows the
/// range of sizes at which the frame stays valid, and the Host runs `render()` again once the viewport leaves that
/// range.
pub struct ViewportSize<'a> {
    size: u16,
    range: &'a mut ValidRange,
}

impl ViewportSize<'_> {
    /// Whether the size is below `n` logical pixels.
    #[inline]
    pub fn below(self, n: u16) -> bool {
        let is_below = self.size < n;
        if is_below {
            self.range.end = self.range.end.min(u32::from(n));
        } else {
            self.range.min = self.range.min.max(n);
        }
        is_below
    }

    /// Whether the size is `n` logical pixels or more.
    #[inline]
    pub fn at_least(self, n: u16) -> bool {
        !self.below(n)
    }

    /// The size in logical pixels. The frame stays valid at this one size, so a window drag runs `render()` on every pixel.
    /// A canvas drawn at the size of the viewport needs that.
    #[inline]
    pub fn every_px(self) -> u16 {
        self.range.min = self.size;
        self.range.end = u32::from(self.size) + 1;
        self.size
    }
}

/// Builder returned by `Ui::slider_steps`, emitted into the frame on drop. Drop writes the step nearest the Host's
/// computed position into `index` before drawing so the slider shows it in the same frame.
#[rustfmt::skip]
pub struct SliderSteps<'a, 'p, S: ElementSink, T: Copy + Into<i32>> {
    ui          : &'a mut Ui<'p, S>,
    id          : u64,
    index       : &'a mut usize,
    values      : &'a [T],
    labels      : &'a [T],
    suffix      : &'a str,
    evenly      : bool,
    shows_value : bool,
}

impl<'a, 'p, S: ElementSink, T: Copy + Into<i32>> SliderSteps<'a, 'p, S, T> {
    /// Puts the steps at equal distances, for a list whose values would crowd one end of the track.
    pub fn evenly(mut self) -> Self {
        self.evenly = true;
        self
    }

    /// Writes `suffix` after each number of the slider, such as `%`.
    pub fn suffix(mut self, suffix: &'a str) -> Self {
        self.suffix = suffix;
        self
    }

    /// Writes each of `labels` that is a value of the list under the mark of its step. A label at either end of the track
    /// ends where the track ends, and every other label is centered on its mark.
    pub fn labels(mut self, labels: &'a [T]) -> Self {
        self.labels = labels;
        self
    }

    /// Leaves out the chosen value right of the track, for a guest that writes its own.
    pub fn no_label(mut self) -> Self {
        self.shows_value = false;
        self
    }

    // The labels of every value lie in one box under the chosen one, in a clear color, so the box keeps the width of the
    // widest label at every value. A label centered on the mark at either end would be cut at the edge of its box.
    fn write(&mut self) {
        let (id, values, labels, suffix, evenly) = (self.id, self.values, self.labels, self.suffix, self.evenly);
        let shows_value = self.shows_value;
        let ui = &mut *self.ui;
        let &[first, ..] = values else {
            ui.emit_slider(id, 0, [SLIDER_KEY_NONE; 4], iter::empty());
            return;
        };
        if let Some(value) = ui.sink.find_changed_value(id) {
            *self.index = slider_step_from_permille(value as u16, values, evenly);
        }
        let index = (*self.index).min(values.len() - 1);
        let mut near = calculate_step_places(values, evenly).skip(index.saturating_sub(1));
        let before = near.next().unwrap_or(0);
        let permille = if index == 0 {
            before
        } else {
            near.next().unwrap_or(before)
        };
        let keys = [
            before,
            near.next().unwrap_or(permille),
            SLIDER_KEY_NONE,
            SLIDER_KEY_NONE,
        ];
        let marks = calculate_step_places(values, evenly);
        if labels.is_empty() && !shows_value {
            ui.emit_slider(id, permille, keys, marks);
            return;
        }
        let text_color = if id == DISABLED_ID {
            with_alpha(ui.palette.text, DISABLED_ALPHA)
        } else {
            ui.palette.text
        };
        let row = Style::new().row().expand_w().gap(SLIDER_LABEL_GAP);
        let row = row.when(labels.is_empty(), Style::center_cross);
        ui.container(row, |ui| {
            ui.container(Style::new().expand_w(), |ui| {
                ui.emit_slider(id, permille, keys, marks);
                if labels.is_empty() {
                    return;
                }
                let scale = Style::new().expand_w().pad_xy(SLIDER_THUMB_SIZE / 2, 0).no_select();
                ui.container(scale, |ui| {
                    let first: i32 = first.into();
                    ui.text(Style::new().text_color(TRANSPARENT), (first, suffix));
                    for (place, &value) in calculate_step_places(values, evenly).zip(values) {
                        let value: i32 = value.into();
                        if !labels.iter().any(|&label| Into::<i32>::into(label) == value) {
                            continue;
                        }
                        let label = Style::new().overlay().text_color(text_color);
                        let label = match place {
                            0 => label.to_ext(),
                            PERMILLE_MAX => label.anchor_right().to_ext(),
                            _ => label.anchor_center_x().offset_permille(to_share_offset(place), 0),
                        };
                        ui.text(label, (value, suffix));
                    }
                });
            });
            if !shows_value {
                return;
            }
            ui.container(Style::new().h(SLIDER_HEIGHT).no_select(), |ui| {
                let width_label = Style::new().text_color(TRANSPARENT);
                for &value in values {
                    let value: i32 = value.into();
                    ui.text(width_label, (value, suffix));
                }
                let chosen = Style::new()
                    .overlay()
                    .anchor_right()
                    .anchor_center_y()
                    .text_color(text_color);
                let Some(&value) = values.get(index) else {
                    return;
                };
                let value: i32 = value.into();
                ui.text(chosen, (value, suffix));
            });
        });
    }
}

impl<S: ElementSink, T: Copy + Into<i32>> Drop for SliderSteps<'_, '_, S, T> {
    fn drop(&mut self) {
        self.write();
    }
}

/// Builder returned by `Ui::color_picker`, emitted into the frame on drop.
pub struct ColorPicker<'a, 'p, S: ElementSink, C: ColorInput> {
    ui: &'a mut Ui<'p, S>,
    id: u64,
    color: &'a mut C,
    has_alpha: bool,
}

impl<S: ElementSink, C: ColorInput> ColorPicker<'_, '_, S, C> {
    /// Adds the alpha strip under the hue strip.
    pub fn alpha(mut self) -> Self {
        self.has_alpha = true;
        self
    }

    // @INVARIANT The color and its text have no flag for which is newer. The text sets the color in the frame that
    // brings an edit of the field, so a color the app sets while the field has the focus stays, and the text is
    // the one written from the color after a value of the Host and while the field is without the focus
    fn write(&mut self) {
        let Self {
            ui,
            id,
            color,
            has_alpha,
        } = self;
        let hex_id = id.wrapping_add(COLOR_HEX_ID_OFFSET);
        let changed = ui.sink.find_changed_value(*id);
        let is_edited = ui.apply_text_splice(hex_id, color.hex_mut()) && changed.is_none();
        let mut rgba = changed.unwrap_or(*color.rgba_mut());
        let typed = parse_hex_color(color.hex_mut().as_str(), rgba, *has_alpha);
        let is_typing = changed.is_none() && ui.focused_id == hex_id;
        if is_edited && let Some(typed) = typed {
            rgba = typed;
        } else if !is_typing {
            let hex = &mut [0; HEX_COLOR_BYTES];
            let hex = write_hex_color(rgba, *has_alpha, hex);
            if color.hex_mut().as_str() != hex {
                color.hex_mut().set(hex);
            }
        }
        *color.rgba_mut() = rgba;
        ui.container(Style::new().expand_w().gap(COLOR_PART_GAP), |ui| {
            ui.emit_color_part(*id, rgba, COLOR_FIELD_SQUARE);
            ui.emit_color_part(*id, rgba, COLOR_FIELD_HUE);
            if *has_alpha {
                ui.emit_color_part(*id, rgba, COLOR_FIELD_ALPHA);
            }
            ui.row(Style::new().center_cross().gap(COLOR_PART_GAP * 2), |ui| {
                let swatch = Style::new()
                    .w(COLOR_SWATCH_SIZE)
                    .h(COLOR_SWATCH_SIZE)
                    .radius(COLOR_PART_RADIUS)
                    .bg(rgba)
                    .border(ui.palette.border, 1);
                ui.element(swatch);
                let field = ui.style_text_field(hex_id).w(COLOR_HEX_WIDTH).mono().selects_on_focus();
                ui.text_input(field, color.hex_mut(), "")
                    .invalid(is_typing && typed.is_none());
            });
        });
    }
}

impl<S: ElementSink, C: ColorInput> Drop for ColorPicker<'_, '_, S, C> {
    fn drop(&mut self) {
        self.write();
    }
}

/// A text input of `text_field`, `text_area` or `text_input`, written into the frame once it is dropped.
#[rustfmt::skip]
pub struct TextInput<'a, 'p, S: ElementSink> {
    ui          : &'a mut Ui<'p, S>,
    style       : Style,
    is_empty    : bool,
    is_invalid  : bool,
    placeholder : &'a str,
}

impl<S: ElementSink> TextInput<'_, '_, S> {
    /// Marks the value as wrong with `A11Y_INVALID` when `is_invalid`, with the border in `palette.danger` unless the
    /// field is disabled.
    pub fn invalid(mut self, is_invalid: bool) -> Self {
        self.is_invalid = is_invalid;
        self
    }

    /// Makes the field read only with `A11Y_READ_ONLY`. It takes the focus, the selection and the copy, and Enter
    /// submits it, while typing, paste, cut, delete, undo and the IME leave its text as it is. The field drops its fill
    /// and its border and keeps its size, so its text reads as a value on the background of its parent.
    pub fn read_only(mut self) -> Self {
        self.style = self.style.a11y(A11Y_READ_ONLY).bg(TRANSPARENT).border(TRANSPARENT, 1);
        self
    }
}

impl<S: ElementSink> Drop for TextInput<'_, '_, S> {
    fn drop(&mut self) {
        let style = self.style.invalid_when(self.is_invalid, self.ui.palette.danger);
        self.ui.emit_field_box(style, self.is_empty, self.placeholder);
    }
}

/// A select of `select`, written into the frame once it is dropped.
#[rustfmt::skip]
pub struct Select<'a, 'p, S: ElementSink> {
    ui         : &'a mut Ui<'p, S>,
    id         : u64,
    labels     : &'a [&'a str],
    selected   : usize,
    is_open    : bool,
    is_invalid : bool,
}

impl<S: ElementSink> Select<'_, '_, S> {
    /// Marks the value as wrong with `A11Y_INVALID` when `is_invalid`, with the border in `palette.danger` unless the
    /// select is disabled.
    pub fn invalid(mut self, is_invalid: bool) -> Self {
        self.is_invalid = is_invalid;
        self
    }

    fn write(&mut self) {
        let Self {
            id,
            labels,
            selected,
            is_open,
            is_invalid,
            ..
        } = *self;
        let ui = &mut *self.ui;
        let palette = ui.palette;
        let label = labels.get(selected).copied().unwrap_or("");
        let is_open = is_open && id != DISABLED_ID;
        let color = if id == DISABLED_ID {
            with_alpha(palette.text, DISABLED_ALPHA)
        } else {
            palette.text
        };
        let trigger = ui
            .style_button(id, Variant::Secondary)
            .row()
            .gap(SELECT_GAP)
            .expanded(is_open)
            .invalid_when(is_invalid, palette.danger);
        ui.container(trigger, |ui| {
            // Every label lies in the box in a clear color under the chosen one, so the select keeps the width of its
            // widest label at every choice, as a select of a browser does
            let labels_box = Style::new().h(BUTTON_HEIGHT - 2).no_select();
            ui.container(labels_box, |ui| {
                let width_label = Style::new()
                    .ellipsis()
                    .font_size(BUTTON_FONT_SIZE)
                    .text_color(TRANSPARENT);
                for &option in labels {
                    ui.text(width_label, option);
                }
                let chosen = Style::new()
                    .overlay()
                    .anchor_center_y()
                    .tooltip_when_cut()
                    .font_size(BUTTON_FONT_SIZE)
                    .text_color(color);
                ui.text(chosen, label);
            });
            let chevron = Style::new().font_size(ICON_FONT_SIZE).text_color(color);
            ui.text(chevron, icon_text(icon::CHEVRON_DOWN));
            if !is_open {
                return;
            }
            let list = ui
                .style_menu(select_list_id(id))
                .with_role(ROLE_LISTBOX)
                .expand_w()
                .offset(0, POPUP_GAP);
            ui.container(list, |ui| {
                for (index, &option) in labels.iter().enumerate() {
                    let is_selected = index == selected;
                    let style = ui
                        .style_menu_item(option_id(id, index as u32))
                        .with_role(ROLE_OPTION)
                        .tooltip_when_cut()
                        .when(is_selected, |style| style.bg(palette.surface_active).selected(true));
                    ui.text(style, option);
                }
            });
        });
    }
}

impl<S: ElementSink> Drop for Select<'_, '_, S> {
    fn drop(&mut self) {
        self.write();
    }
}

/// A resize handle of `resize_edge_x`, `resize_edge_y` or `resize_corner`, written into the frame once it is dropped.
pub struct ResizeHandle<'a, 'p, S: ElementSink> {
    ui: &'a mut Ui<'p, S>,
    id: u64,
    side: ResizeSide,
    grip: Option<char>,
}

impl<'a, 'p, S: ElementSink> ResizeHandle<'a, 'p, S> {
    /// Leaves out the icon. A `2 px` line in the middle of an edge, or a small L inside the corner, lights in its place.
    pub fn no_grip(mut self) -> Self {
        self.grip = None;
        self
    }

    /// Draws `icon` in place of the default icon, one of `icon::*` or any other character.
    pub fn grip(mut self, icon: char) -> Self {
        self.grip = Some(icon);
        self
    }

    fn new(ui: &'a mut Ui<'p, S>, id: u64, side: ResizeSide) -> Self {
        let grip = match side {
            ResizeSide::EdgeX => icon::RESIZE_X,
            ResizeSide::EdgeY => icon::RESIZE_Y,
            ResizeSide::Corner => icon::RESIZE_CORNER,
        };
        Self {
            ui,
            id,
            side,
            grip: Some(grip),
        }
    }

    // A line without an id follows the strip for its hover paint, so the hover goes out once the pointer leaves the
    // strip, and the pressed id of the frame keeps the line lit while a drag goes on outside it
    fn write(&mut self) {
        let (id, side) = (self.id, self.side);
        let ui = &mut *self.ui;
        let accent = ui.palette.accent;
        let edge = Style::new().center_main().center_cross();
        let (strip, cursor) = match side {
            ResizeSide::EdgeX => (edge.w(RESIZE_EDGE_SIZE).expand_h(), Cursor::ColResize),
            ResizeSide::EdgeY => (edge.row().h(RESIZE_EDGE_SIZE).expand_w(), Cursor::RowResize),
            ResizeSide::Corner => (
                Style::new()
                    .overlay()
                    .anchor_right()
                    .anchor_bottom()
                    .w(RESIZE_CORNER_SIZE)
                    .h(RESIZE_CORNER_SIZE),
                Cursor::NwseResize,
            ),
        };
        let strip = strip.id(id).draggable().cursor(cursor);
        if let Some(grip) = self.grip {
            let (font_size, strip) = match side {
                ResizeSide::Corner => (RESIZE_CORNER_FONT_SIZE, strip.center_main().center_cross()),
                ResizeSide::EdgeX | ResizeSide::EdgeY => (RESIZE_EDGE_FONT_SIZE, strip),
            };
            let color = ui.pick_handle_color(id, ui.palette.text_muted);
            let lit = Paint::new().text_color(accent);
            ui.text(strip.font_size(font_size).text_color(color).hover(lit), grip);
            return;
        }
        let line = Style::new()
            .bg(ui.pick_handle_color(id, TRANSPARENT))
            .hover(Paint::new().bg(accent));
        match side {
            ResizeSide::EdgeX => ui.container(strip, |ui| ui.element(line.w(RESIZE_LINE_WIDTH).expand_h())),
            ResizeSide::EdgeY => ui.container(strip, |ui| ui.element(line.h(RESIZE_LINE_WIDTH).expand_w())),
            ResizeSide::Corner => {
                let corner = strip.pad(RESIZE_CORNER_PADDING).end_main().end_cross();
                ui.container(corner, |ui| {
                    let arm = RESIZE_CORNER_ARM;
                    ui.element(line.w(RESIZE_LINE_WIDTH).h(arm - RESIZE_LINE_WIDTH));
                    ui.element(line.w(arm).h(RESIZE_LINE_WIDTH));
                });
            }
        }
    }
}

impl<S: ElementSink> Drop for ResizeHandle<'_, '_, S> {
    fn drop(&mut self) {
        self.write();
    }
}

/// Static configuration for a virtualized list rendered with `Style::virtual_list` and `VirtualRows::update`.
#[derive(Copy, Clone)]
pub struct VirtualList {
    /// Total number of rows in the list.
    pub total: u32,
    /// Estimated height of one row plus its gap, in logical pixels (`0` is treated as `1`).
    pub row_height: u32,
    /// Initial viewport height (in logical pixels) used to size the first frame before a `WatchEntry` arrives.
    pub view_height: u32,
    /// Prefix passed to `item_id` for each row, allowing `VirtualRows::update` to map `WatchEntry::anchor_id` back to a
    /// row index.
    pub row_id_name: &'static str,
}

impl VirtualList {
    /// Returns the item id for row `index` (`item_id(row_id_name, index)`).
    #[inline]
    pub const fn row_id(&self, index: u32) -> u64 {
        item_id(self.row_id_name, index)
    }

    /// Maps `id` back to its row index, or `None` if it does not belong to this list.
    #[inline]
    pub const fn row_index(&self, id: u64) -> Option<u32> {
        match item_index(id, self.row_id_name) {
            Some(index) if index < self.total => Some(index),
            _ => None,
        }
    }
}

/// Active row window (`first..end`) and estimated spacer heights (`above_h`, `below_h`) for a `VirtualList`, passed to
/// `Style::virtual_list`. Store in `App`, initialized with `VirtualRows::new()`.
#[rustfmt::skip]
#[derive(Copy, Clone, Default)]
pub struct VirtualRows {
    /// First row index emitted on this frame.
    pub first        : u32,
    /// Exclusive end row index emitted on this frame.
    pub end          : u32,
    /// Estimated logical height of unrendered rows above `first`.
    pub above_height : u32,
    /// Estimated logical height of unrendered rows from `end` onward.
    pub below_height : u32,
    view_h : u32,
}

impl VirtualRows {
    /// Creates an empty initial state before the first frame.
    pub const fn new() -> Self {
        Self {
            first: 0,
            end: 0,
            above_height: 0,
            below_height: 0,
            view_h: 0,
        }
    }

    /// Recomputes the visible row window from the list's `WatchEntry` and the previous frame's window.
    ///
    /// Before the first watch arrives, fills `list.view_h` from row `0`. Afterward, expands a window around
    /// `anchor_id` (one viewport above plus `anchor_offset`, two viewports below) using the previous frame's average
    /// rendered row height. If `anchor_id` does not match a row, estimates the starting row from `scroll_y`.
    pub fn update(&mut self, watch: Option<&WatchEntry>, list: &VirtualList) {
        let row_h = list.row_height.max(1);
        let total = list.total;
        let view_h = watch.map_or(list.view_height, |entry| entry.height);
        let [first, end] = match watch {
            None => [0, list.view_height.div_ceil(row_h).min(total)],
            Some(entry) => {
                let written = self.end.saturating_sub(self.first);
                let rendered_row_h = match entry.rendered_height.checked_div(written) {
                    Some(h) if h > 0 => h,
                    _ => row_h,
                };
                let (anchor, anchor_offset) = match list.row_index(entry.anchor_id) {
                    Some(row) => (row, i64::from(entry.anchor_offset)),
                    None => {
                        let scroll_y = entry.scroll_y.max(0) as u32;
                        let row = (scroll_y / row_h).min(total.saturating_sub(1));
                        let top = i64::from(row) * i64::from(row_h);
                        (row, top - i64::from(scroll_y))
                    }
                };
                let h = i64::from(entry.height);
                let most = i64::from(u32::MAX);
                let above = (h + anchor_offset).clamp(0, most) as u32;
                let below = (2 * h - anchor_offset).clamp(h, most) as u32;
                let first = anchor.saturating_sub(above.div_ceil(rendered_row_h));
                let end = anchor.saturating_add(below.div_ceil(rendered_row_h).max(1));
                [first, end.min(total)]
            }
        };
        self.write_window(list, first, end, view_h);
    }

    /// Positions the emitted row window around `row` and calls [`Ui::scroll_into_view`] on its row id with `align`.
    /// Because off-screen rows in a [`VirtualList`] are omitted from the frame, `Ui::scroll_into_view` cannot reach them
    /// unless the window moves first. Emits four viewport heights above and below `row` so smooth-scroll glides stay over
    /// rendered rows. Call after [`Self::update`] during `render()`. Indices `>= list.total` are ignored.
    pub fn scroll_to_row<S: ElementSink>(&mut self, ui: &mut Ui<S>, list: &VirtualList, row: u32, align: ScrollAlign) {
        if row >= list.total {
            return;
        }
        let row_h = list.row_height.max(1);
        let view_h = if self.view_h == 0 {
            list.view_height
        } else {
            self.view_h
        };
        let above = (view_h.saturating_mul(4)).div_ceil(row_h);
        let below = (view_h.saturating_mul(4)).div_ceil(row_h).max(1);
        let end = row.saturating_add(below).min(list.total);
        self.write_window(list, row.saturating_sub(above), end, view_h);
        ui.scroll_into_view(list.row_id(row), align);
    }

    /// The rows this frame writes, `first..end`.
    #[inline]
    pub fn range(&self) -> Range<u32> {
        self.first..self.end
    }

    fn write_window(&mut self, list: &VirtualList, first: u32, end: u32, view_h: u32) {
        let row_h = list.row_height.max(1);
        *self = Self {
            first,
            end,
            above_height: first.saturating_mul(row_h),
            below_height: (list.total - end).saturating_mul(row_h),
            view_h,
        };
    }
}

/// The colors of the components, each `0xRRGGBBAA`.
///
/// A `&'static Palette` set on [`Ui::palette`] colors the components emitted after it. An app writes a variation of
/// a built-in palette with struct update syntax.
///
/// ```
/// # use nak_ui::{ElementSink, Palette, Ui, hex};
/// const CUSTOM: Palette = Palette {
///     accent: hex("#E0A458"),
///     accent_hover: hex("#EDB872"),
///     ..Palette::GRAY
/// };
/// # fn render<S: ElementSink>(ui: &mut Ui<S>) {
/// ui.palette = &CUSTOM;
/// # }
/// ```
// @INVARIANT The fields keep the order of `UserPaletteInput::colors`, which `nak-sdk` reads as a `Palette`
#[rustfmt::skip]
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Palette {
    /// The page behind everything.
    pub bg             : u32,
    /// The fill of a card or a panel.
    pub card           : u32,
    /// A button or a text input at rest.
    pub surface        : u32,
    /// A surface under the pointer.
    pub surface_hover  : u32,
    /// A surface pressed.
    pub surface_active : u32,
    /// Borders and separators.
    pub border         : u32,
    /// The main text.
    pub text           : u32,
    /// Labels, hints and placeholders.
    pub text_muted     : u32,
    /// The fill of a primary button, of a toggle that is on and of the bar of a slider.
    pub primary        : u32,
    /// The primary color under the pointer.
    pub primary_hover  : u32,
    /// The primary color pressed.
    pub primary_active : u32,
    /// Text over the primary color.
    pub on_primary     : u32,
    /// A link, `Tone::Info` and other emphasis drawn as text or as a line.
    pub accent         : u32,
    /// The accent color under the pointer or pressed.
    pub accent_hover   : u32,
    /// `Tone::Success`.
    pub success        : u32,
    /// `Tone::Warning`.
    pub warning        : u32,
    /// `Tone::Danger`.
    pub danger         : u32,
}

impl Palette {
    /// The dark colors of Catppuccin Mocha, with blue buttons and blue links.
    pub const MOCHA: Self = Self {
        bg: MOCHA_CRUST,
        card: MOCHA_MANTLE,
        surface: MOCHA_BASE,
        surface_hover: MOCHA_SURFACE0,
        surface_active: MOCHA_SURFACE1,
        border: MOCHA_SURFACE2,
        text: MOCHA_TEXT,
        text_muted: MOCHA_SUBTEXT0,
        primary: MOCHA_BLUE,
        primary_hover: MOCHA_LAVENDER,
        primary_active: MOCHA_SAPPHIRE,
        on_primary: MOCHA_CRUST,
        accent: MOCHA_BLUE,
        accent_hover: MOCHA_LAVENDER,
        success: MOCHA_GREEN,
        warning: MOCHA_YELLOW,
        danger: MOCHA_RED,
    };

    /// A dark gray palette with white buttons and blue links, the start palette of a frame in dark mode.
    pub const GRAY: Self = Self {
        bg: 0x1616_16FF,
        card: 0x2C2C_2CFF,
        surface: 0x2121_21FF,
        surface_hover: 0x4040_40FF,
        surface_active: 0x5050_50FF,
        border: 0x5E5E_5EFF,
        text: 0xE6E6_E6FF,
        text_muted: 0xA3A3_A3FF,
        primary: 0xEDED_EDFF,
        primary_hover: 0xFFFF_FFFF,
        primary_active: 0xCFCF_CFFF,
        on_primary: 0x1616_16FF,
        accent: 0x81A1_C1FF,
        accent_hover: 0xA9C1_DCFF,
        success: 0x3FB9_50FF,
        warning: 0xD299_22FF,
        danger: 0xF851_49FF,
    };

    /// The gray palette with steel blue buttons and blue links.
    pub const GRAY_STEEL: Self = Self {
        primary: 0x5879_9FFF,
        primary_hover: 0x81A1_C1FF,
        primary_active: 0x4C6A_91FF,
        on_primary: 0xFFFF_FFFF,
        ..Self::GRAY
    };

    /// The gray palette with teal buttons and teal links.
    pub const GRAY_TEAL: Self = Self {
        primary: 0x2AA1_98FF,
        primary_hover: 0x35C4_B9FF,
        primary_active: 0x1F7F_78FF,
        on_primary: 0x0E14_13FF,
        accent: 0x35C4_B9FF,
        accent_hover: 0x6FDA_D1FF,
        ..Self::GRAY
    };

    /// The gray palette with amber buttons and amber links.
    pub const GRAY_AMBER: Self = Self {
        primary: 0xE0A4_58FF,
        primary_hover: 0xEDB8_72FF,
        primary_active: 0xC98B_3EFF,
        accent: 0xE0A4_58FF,
        accent_hover: 0xEDB8_72FF,
        ..Self::GRAY
    };

    /// A dark palette on slate blue fills with the blues of Mocha.
    pub const SLATE: Self = Self {
        bg: 0x0D11_17FF,
        card: 0x161B_22FF,
        surface: 0x2126_2DFF,
        surface_hover: 0x3036_3DFF,
        surface_active: 0x424A_53FF,
        border: 0x5760_6AFF,
        text: 0xE6ED_F3FF,
        text_muted: 0x8B94_9EFF,
        ..Self::MOCHA
    };

    /// A light palette on a white page with blue buttons and blue links, the start palette of a frame in light mode.
    pub const LIGHT: Self = Self {
        bg: 0xFFFF_FFFF,
        card: 0xF6F8_FAFF,
        surface: 0xEAEE_F2FF,
        surface_hover: 0xD8DE_E4FF,
        surface_active: 0xCED5_DCFF,
        border: 0xD0D7_DEFF,
        text: 0x1F23_28FF,
        text_muted: 0x5963_6EFF,
        primary: 0x0969_DAFF,
        primary_hover: 0x0550_AEFF,
        primary_active: 0x033D_8BFF,
        on_primary: 0xFFFF_FFFF,
        accent: 0x0969_DAFF,
        accent_hover: 0x0550_AEFF,
        success: 0x1A7F_37FF,
        warning: 0x9A67_00FF,
        danger: 0xCF22_2EFF,
    };

    /// A dark palette on warm brown fills with amber buttons and amber links.
    pub const EMBER: Self = Self {
        bg: 0x1C12_12FF,
        card: 0x3428_26FF,
        surface: 0x1F15_13FF,
        surface_hover: 0x5F3F_3FFF,
        surface_active: 0x774D_49FF,
        border: 0x7269_67FF,
        text: 0xE6E6_E6FF,
        text_muted: 0xA096_96FF,
        primary: 0xD8A3_60FF,
        primary_hover: 0xE6B7_79FF,
        primary_active: 0xC18A_46FF,
        on_primary: 0x1616_16FF,
        accent: 0xD8A3_60FF,
        accent_hover: 0xE6B7_79FF,
        success: 0x5AB2_46FF,
        warning: 0xDFC6_53FF,
        danger: 0xDF63_63FF,
    };

    /// The color of `tone` in this palette, `text_muted` for `Tone::Neutral`.
    pub fn tone_color(&self, tone: Tone) -> u32 {
        match tone {
            Tone::Neutral => self.text_muted,
            Tone::Info => self.accent,
            Tone::Success => self.success,
            Tone::Warning => self.warning,
            Tone::Danger => self.danger,
        }
    }

    /// Mixes `percent` (clamped to 100) of `text` into `color`, returning an opaque color.
    /// Stepping toward `text` separates a fill from `bg`, `card`, and `surface` on both dark and light palettes,
    /// for example `palette.toward_text(palette.card, 10)` for a box inside a card.
    pub fn toward_text(&self, color: u32, percent: u8) -> u32 {
        blend_opaque(color, self.text, (percent.min(100) as u32 * 255 / 100) as u8)
    }

    /// Returns `color` unchanged if its contrast against `fill` is at least 3:1, or blends it toward `text` just far
    /// enough to reach 3:1 (stopping at `text`). Use this for lines, dots, icons, and chart marks outside the palette,
    /// and [`Palette::readable_text_on`] for small text. Alpha bytes are ignored for contrast, and blended results are opaque.
    ///
    /// ```
    /// # use nak_ui::{Palette, hex};
    /// const YELLOW: u32 = hex("#FACC15");
    /// assert_eq!(Palette::MOCHA.readable_on(YELLOW, Palette::MOCHA.card), YELLOW);
    /// assert_eq!(Palette::LIGHT.readable_on(YELLOW, Palette::LIGHT.card), hex("#A98E1C"));
    /// ```
    pub fn readable_on(&self, color: u32, fill: u32) -> u32 {
        move_to_contrast(color, self.text, fill, MARK_CONTRAST)
    }

    /// Same as [`Palette::readable_on`], with a minimum contrast of 4.5:1 for small text.
    pub fn readable_text_on(&self, color: u32, fill: u32) -> u32 {
        move_to_contrast(color, self.text, fill, TEXT_CONTRAST)
    }
}

/// Alignment within each ancestor scroll container for [`Ui::scroll_into_view`] and [`VirtualRows::scroll_to_row`].
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ScrollAlign {
    /// Scrolls the minimum distance needed to bring the element inside the visible box (matching keyboard focus).
    /// Elements already fully visible do not move the container.
    Nearest,
    /// Aligns the element to the container's start edge, clear of any stuck sticky headers.
    Start,
}

/// The look of a button.
#[derive(Copy, Clone)]
pub enum Variant {
    /// Filled with `Palette::primary`, for the main action.
    Primary,
    /// Filled with `Palette::surface` with a border.
    Secondary,
    /// No fill until the pointer is over it.
    Ghost,
}

/// What an action button of `Ui::button_with_state` and `Ui::icon_button_with_state` shows.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ButtonState {
    /// Waiting for a press, as `Ui::button` draws it.
    Ready,
    /// Working on the press, with three dots over the label in the colors of the variant.
    Busy,
    /// Done, with a check mark over the label in the colors of a success badge.
    Success,
}

/// The color of a badge, a banner or a progress bar, picked by `Palette::tone_color`.
#[derive(Copy, Clone, PartialEq, Eq)]
pub enum Tone {
    /// `Palette::text_muted`.
    Neutral,
    /// `Palette::accent`.
    Info,
    /// `Palette::success`.
    Success,
    /// `Palette::warning`.
    Warning,
    /// `Palette::danger`.
    Danger,
}

/// FNV-1a 64 of `name` within `ID_PLAIN_MASK`, with 0 mapped to 1 because 0 leaves an element without a name.
/// Ids are global within a frame. Two pointer targets with the same id share the click, `is_hovered` and the pressed
/// state, and the Host paints a declared hover on the one under the pointer. A route whose fragment is `#name` scrolls
/// to the first shown element with `id(name)`.
pub const fn id(name: &str) -> u64 {
    nak_abi::id::id(name.as_bytes())
}

/// The id of item `index` of the list `name`, with the tag of `name` in the upper 32 bits and `index` in the lower 32
/// bits. The tag is the XOR of the two halves of FNV-1a 64 of `name` with bit 31 set, and `0xFFFF_FFFF` becomes
/// `0xFFFF_FFFE` so that an item does not equal `DISABLED_ID`. Two names with the same tag share their ids, about one
/// pair in two billion. Ids are global within a frame. Two pointer targets with the same id share the click,
/// `is_hovered` and the pressed state, and the Host paints a declared hover on the one under the pointer. A route whose
/// fragment is `#name-42` scrolls to the first shown element with `item_id(name, 42)`.
#[inline]
pub const fn item_id(name: &str, index: u32) -> u64 {
    nak_abi::id::item_id(name.as_bytes(), index)
}

/// The `index` of `item_id(name, index)` when `id` is that id, and `None` for any other id, 0 and `DISABLED_ID`
/// included. It reads the item of a `clicked_id` and the row of the `anchor_id` a virtual list keeps in place.
#[inline]
pub const fn item_index(id: u64, name: &str) -> Option<u32> {
    nak_abi::id::item_index(id, name.as_bytes())
}

/// Returns the top-layer listbox id for `Ui::select(select_id, ...)` (reported in `EVENT_DISMISSED` on close).
#[doc(hidden)]
pub const fn select_list_id(select_id: u64) -> u64 {
    child_id(select_id, SELECT_LIST)
}

/// Returns the `ROLE_OPTION` id for option `index` inside `Ui::select(select_id, ...)`.
#[doc(hidden)]
pub const fn option_id(select_id: u64, index: u32) -> u64 {
    child_id(select_list_id(select_id), index as u64 + 1)
}

/// `rgba` with its alpha byte replaced by `alpha`.
pub const fn with_alpha(rgba: u32, alpha: u8) -> u32 {
    (rgba & 0xFFFF_FF00) | alpha as u32
}

/// The opaque color that `tint` drawn at `alpha` out of 255 over `base` gives. The alpha bytes of `base` and `tint` are ignored.
pub const fn blend_opaque(base: u32, tint: u32, alpha: u8) -> u32 {
    let alpha = alpha as u32;
    let mut blended = 0xFF;
    let mut shift = 8;
    while shift < 32 {
        let tint_channel = (tint >> shift) & 0xFF;
        let base_channel = (base >> shift) & 0xFF;
        let channel = (tint_channel * alpha + base_channel * (255 - alpha) + 127) / 255;
        blended |= channel << shift;
        shift += 8;
    }
    blended
}

/// Returns `color` unchanged if its contrast against `fill` is at least `least` hundredths, or blends it toward `end`
/// with the smallest block-scanned strength that reaches it (falling back to `end` if none does).
// Independent channel rounding in `blend_opaque` can dip luminance right after crossing `least`, so binary search can
// miss a valid mix. Probe every 16th strength, then scan the first passing block. `limit` avoids dividing per step.
#[doc(hidden)]
pub fn move_to_contrast(color: u32, end: u32, fill: u32, least: u32) -> u32 {
    if calculate_contrast(color, fill) >= least {
        return color;
    }
    let fill = calculate_luminance(fill);
    let is_end_lighter = calculate_luminance(end) > fill;
    let limit = if is_end_lighter {
        fill / 100 * least
    } else {
        (fill / least + 1) * 100
    };
    let reaches = |&strength: &u8| (calculate_luminance(blend_opaque(color, end, strength)) >= limit) == is_end_lighter;
    let last = (15..=u8::MAX).step_by(16).find(reaches);
    last.and_then(|last| (last - 15..=last).find(reaches))
        .map_or(end, |strength| blend_opaque(color, end, strength))
}

/// `rgba` with straight alpha, such as a color of `Palette`, with each color channel multiplied by the alpha and
/// rounded.
pub const fn premultiply(rgba: u32) -> u32 {
    let alpha = rgba & 0xFF;
    let mut premultiplied = alpha;
    let mut shift = 8;
    while shift < 32 {
        let channel = (rgba >> shift) & 0xFF;
        premultiplied |= ((channel * alpha + 127) / 255) << shift;
        shift += 8;
    }
    premultiplied
}

/// `rgba` with straight alpha, such as a color of `Palette`, as the premultiplied `[R, G, B, A]` pixel `Ui::pixels`
/// takes.
pub const fn to_pixel(rgba: u32) -> [u8; 4] {
    premultiply(rgba).to_be_bytes()
}

/// The width in pixels that `tab` on `Ui` leaves for its label at `width` pixels wide. Subtracts the padding, and also the close
/// button when `active` is `true` or `width` reaches 80. When `has_dots` is `true` and at least 1 pixel remains past the dots and
/// their gap, subtracts them too.
#[doc(hidden)]
pub const fn calculate_tab_label_width(width: u16, active: bool, has_dots: bool) -> u16 {
    let room = calculate_tab_room(width, active);
    if has_dots && has_tab_dots(width, active) {
        return room.saturating_sub(TAB_DOTS_WIDTH + TAB_GAP);
    }
    room
}

/// The single-character string that `Ui::text` draws as `ch`, or `""` if `ch` is not an `icon::*` constant.
#[doc(hidden)]
#[expect(
    clippy::indexing_slicing,
    reason = "ICON_TEXTS holds icon::COUNT texts and index is below icon::COUNT"
)]
pub const fn icon_text(ch: char) -> &'static str {
    let index = (ch as u32).wrapping_sub(icon::CLOSE as u32);
    if index < icon::COUNT {
        ICON_TEXTS[index as usize]
    } else {
        ""
    }
}

/// The step of a `slider_steps` nearest `permille` thousandths, the first of two steps at the same distance.
#[doc(hidden)]
pub fn slider_step_from_permille<T: Copy + Into<i32>>(permille: u16, values: &[T], evenly: bool) -> usize {
    (calculate_step_places(values, evenly).enumerate())
        .min_by_key(|&(_, place)| place.abs_diff(permille))
        .map_or(0, |(index, _)| index)
}

/// The records of the ext table of one frame by a hash of their words, so the search for an equal record compares only
/// the records whose hash lands on the same slots, at any size of the table. A sink keeps one and calls `clear` when a
/// frame starts. A record with `EXT_OFFSET` moves one element or holds one sticky element, a record with
/// `EXT_VIRTUAL_LIST` holds a window that changes every frame it moves, and a record with `EXT_MORE` holds per-element
/// data such as a link target, label target, or slider key targets, so the index skips them and a sink writes each again.
#[doc(hidden)]
pub struct ExtIndex {
    slots: [AtomicU32; EXT_INDEX_SLOTS],
    previous_frame: AtomicU32,
    records: AtomicU32,
    free_slot: AtomicU32,
}

impl ExtIndex {
    /// An empty index.
    pub const fn new() -> Self {
        Self {
            slots: [const { AtomicU32::new(0) }; EXT_INDEX_SLOTS],
            previous_frame: AtomicU32::new(0),
            records: AtomicU32::new(0),
            free_slot: AtomicU32::new(0),
        }
    }

    /// Forgets every record, for a new frame.
    #[inline(always)]
    pub fn clear(&self) {
        self.records.store(0, Ordering::Relaxed);
        let frame = self.previous_frame.load(Ordering::Relaxed) + 1;
        if frame == EXT_INDEX_LAST_FRAME {
            self.clear_slots();
        } else {
            self.previous_frame.store(frame, Ordering::Relaxed);
        }
    }

    /// The `ext_index` of the record of `table` equal to `record`, or 0 when the index holds none. A search that finds
    /// none keeps the slot where it stopped for the `insert` that follows it.
    #[inline(always)]
    pub fn find(&self, table: &[u32], record: &[u32]) -> u32 {
        if is_unique_ext_record(record) {
            return 0;
        }
        let frame = self.previous_frame.load(Ordering::Relaxed) + 1;
        let mut slot = calculate_ext_hash(record) >> EXT_INDEX_SHIFT;
        loop {
            #[expect(
                clippy::indexing_slicing,
                reason = "the shift and the mask keep slot below EXT_INDEX_SLOTS"
            )]
            let entry = self.slots[slot as usize].load(Ordering::Relaxed);
            if entry >> EXT_INDEX_IDX_BITS != frame {
                self.free_slot.store(slot, Ordering::Relaxed);
                return 0;
            }
            let ext_index = entry & EXT_INDEX_IDX_MASK;
            if is_ext_record_at(table, ext_index, record) {
                return ext_index;
            }
            slot = (slot + 1) & (EXT_INDEX_SLOTS as u32 - 1);
        }
    }

    /// Adds `record`, written at `ext_index` right after `find` did not find an equal one, into the slot where that
    /// search stopped, while the frame holds fewer than `MAX_EXT_INDEX_RECORDS`.
    // @PERF Takes the slot of the search, because a hash of the record here as well cost a frame of the dashboard with a
    // few records about 200 instructions
    #[inline]
    pub fn insert(&self, record: &[u32], ext_index: u32) {
        let records = self.records.load(Ordering::Relaxed);
        if is_unique_ext_record(record) || records as usize == MAX_EXT_INDEX_RECORDS || ext_index > EXT_INDEX_IDX_MASK {
            return;
        }
        let frame = self.previous_frame.load(Ordering::Relaxed) + 1;
        let slot = self.free_slot.load(Ordering::Relaxed) as usize & (EXT_INDEX_SLOTS - 1);
        #[expect(clippy::indexing_slicing, reason = "the mask keeps slot below EXT_INDEX_SLOTS")]
        self.slots[slot].store(frame << EXT_INDEX_IDX_BITS | ext_index, Ordering::Relaxed);
        self.records.store(records + 1, Ordering::Relaxed);
    }

    // @PERF Out of line and cold, because a loop or a call inside `clear` changed the registers of the whole frame of
    // the guest and the dashboard ran 1.5 % more instructions
    #[cold]
    #[inline(never)]
    fn clear_slots(&self) {
        for slot in &self.slots {
            slot.store(0, Ordering::Relaxed);
        }
        self.previous_frame.store(0, Ordering::Relaxed);
    }

    #[cfg(test)]
    fn is_full(&self) -> bool {
        self.records.load(Ordering::Relaxed) as usize == MAX_EXT_INDEX_RECORDS
    }
}

impl Default for ExtIndex {
    fn default() -> Self {
        Self::new()
    }
}

#[inline(always)]
fn is_unique_ext_record(record: &[u32]) -> bool {
    record.first().is_none_or(|&mask| (mask & EXT_UNIQUE_RECORD) != 0)
}

// @PERF Compares word by word, because the equality of two slices of u32 can become a memcmp call on rv32im
#[inline(always)]
fn is_ext_record_at(table: &[u32], ext_index: u32, record: &[u32]) -> bool {
    let Some(start) = (ext_index as usize).checked_sub(1) else {
        return false;
    };
    table
        .get(start..start + record.len())
        .is_some_and(|candidate| candidate.iter().zip(record).all(|(word, wanted)| word == wanted))
}

#[inline(always)]
fn calculate_ext_hash(record: &[u32]) -> u32 {
    record.iter().fold(FNV32_OFFSET_BASIS, |hash, &word| {
        (hash ^ word).wrapping_mul(FNV32_PRIME)
    })
}

#[derive(Copy, Clone)]
struct WrittenText {
    offset: u32,
    len: u32,
}

/// The sizes of one axis of the viewport at which the frame stays valid, from `min` up to `end` with `end` left out, the
/// end in `u32` so 65536 needs no special case.
#[derive(Copy, Clone)]
struct ValidRange {
    min: u16,
    end: u32,
}

/// The row, the colors and the hover record of a toggle, a checkbox or a radio in one state, `fill` for the track or the
/// box and `mark` for the knob, the check mark or the dot. A box that is off draws a border of `border_px` in `mark`.
#[rustfmt::skip]
#[derive(Copy, Clone)]
struct SwitchPaint {
    row       : Style,
    ext_index : u32,
    fill      : u32,
    mark      : u32,
    label     : u32,
    border_px : u8,
}

/// The record of the last style a picture by path took in a frame, as the `ext_index` of the style and of its record
/// with the source. A `style_ext_index` of `u32::MAX` matches no style, and an `ext_index` of 0 is a record that found
/// no room.
#[derive(Copy, Clone)]
struct PathRecord {
    style_ext_index: u32,
    ext_index: u32,
}

/// The record of the last `image_path_sized`, the record of its path with its size word.
#[derive(Copy, Clone)]
struct SizedPathRecord {
    path_ext_index: u32,
    size_word: u32,
    ext_index: u32,
}

/// The record a `Style<Ext>` names once merged with the record of its base, with a `len` of 0 when no component is left.
struct MergedRecord {
    words: [u32; STYLE_RECORD_WORDS],
    len: usize,
}

#[derive(Copy, Clone)]
enum ResizeSide {
    EdgeX,
    EdgeY,
    Corner,
}

// @PERF Takes the table and returns the record by value, because a call that takes the address of the Ui or of its
// sink inside a loop of the guest keeps their fields in memory for every element of that loop
#[cold]
#[inline(never)]
#[expect(
    clippy::indexing_slicing,
    reason = "each block goes in once, so len stays within STYLE_RECORD_WORDS, and pick reads words 0 to 4 of cq_lengths"
)]
fn merge_ext_record(table: &[u32], base_ext_index: u32, ext: Ext) -> MergedRecord {
    let base: &[u32] = match base_ext_index {
        0 => &[],
        ext_index => table.get(ext_index as usize - 1..).unwrap_or_default(),
    };
    let base_mask = base.first().copied().unwrap_or(0);
    // The blocks of a record follow the order of their bits, so each one starts after the blocks of the bits below it
    let read_base = |component: u32, word: usize| match base_mask & component {
        0 => 0,
        _ => base
            .get(count_ext_words_before(base_mask, component) + word)
            .copied()
            .unwrap_or(0),
    };
    let mut words = [0; STYLE_RECORD_WORDS];
    let mut len = 1;
    let mut merge_paint = |paint: Option<Paint>, component: u32, fields_shift: u32| {
        let base_paint = match base_mask & component {
            0 => Paint::NONE,
            _ => Paint {
                fields: (base_mask >> fields_shift) & PAINT_FIELDS,
                block: [0, 1, 2, 3].map(|word| read_base(component, word)),
            },
        };
        let paint = paint.unwrap_or(base_paint);
        if paint.fields != 0 {
            words[0] |= component | paint.fields << fields_shift;
            words[len..len + EXT_PAINT_BLOCK_WORDS].copy_from_slice(&paint.block);
            len += EXT_PAINT_BLOCK_WORDS;
        }
    };
    merge_paint(ext.hover, EXT_HOVER_PAINT, EXT_HOVER_FIELDS_SHIFT);
    merge_paint(ext.active, EXT_ACTIVE_PAINT, EXT_ACTIVE_FIELDS_SHIFT);
    let width = merge_bounds(read_base(EXT_SIZING, 0), ext.min_w, ext.max_w);
    let height = merge_bounds(read_base(EXT_SIZING, 1), ext.min_h, ext.max_h);
    let line_gap = match ext.line_gap_plus_one {
        0 => read_base(EXT_SIZING, 2) & 0xFFFF,
        plus_one => u32::from(plus_one),
    };
    let weights = if ext.grow == 0 {
        read_base(EXT_SIZING, 2) & 0xFFFF_0000
    } else {
        merge_weights(read_base(EXT_SIZING, 2), ext.grow)
    };
    let view = merge_bounds(read_base(EXT_SIZING, 3), ext.view[0], ext.view[1]);
    if (width | height | line_gap | weights | view) != 0 {
        words[0] |= EXT_SIZING;
        words[len] = width;
        words[len + 1] = height;
        words[len + 2] = line_gap | weights;
        words[len + 3] = view;
        len += EXT_SIZING_BLOCK_WORDS;
    }
    let ext_flags = ext.cq_lengths[3] >> CQ_LERP_FLAGS_SHIFT;
    let flags = ext_flags | read_base(EXT_CQ_LERP, 3) >> CQ_LERP_FLAGS_SHIFT;
    if (flags & CQ_LERP_LENGTH_FLAGS as u32) != 0 {
        let pick = |flag: u8, word: usize, bits: u32| {
            let lengths = if (ext_flags & u32::from(flag)) != 0 {
                ext.cq_lengths[word]
            } else {
                read_base(EXT_CQ_LERP, word)
            };
            lengths & bits
        };
        words[0] |= EXT_CQ_LERP;
        words[len] = pick(CQ_LERP_PADDING, 0, u32::MAX);
        words[len + 1] = pick(CQ_LERP_PADDING, 1, u32::MAX);
        words[len + 2] = pick(CQ_LERP_GAP, 2, 0xFFFF) | pick(CQ_LERP_FONT_SIZE, 2, 0xFFFF_0000);
        words[len + 3] =
            pick(CQ_LERP_RADIUS, 3, 0xFFFF) | pick(CQ_LERP_SHADOW, 3, CQ_BLUR_BITS) | flags << CQ_LERP_FLAGS_SHIFT;
        words[len + 4] = pick(CQ_LERP_WIDTH, 4, 0xFFFF) | pick(CQ_LERP_HEIGHT, 4, 0xFFFF_0000);
        words[len + 5] = match ext.cq_of {
            0 => read_base(EXT_CQ_LERP, 5),
            name => name.into(),
        };
        len += EXT_CQ_LERP_BLOCK_WORDS;
    }
    let (offset_mask, offset) = match ext.offset_mask {
        0 => (
            base_mask & (EXT_OFFSET | EXT_OFFSET_X_PERMILLE | EXT_OFFSET_Y_PERMILLE),
            [read_base(EXT_OFFSET, 0), read_base(EXT_OFFSET, 1)],
        ),
        mask => (mask, ext.offset),
    };
    if (offset_mask & EXT_OFFSET) != 0 {
        words[0] |= offset_mask;
        words[len..len + EXT_OFFSET_BLOCK_WORDS].copy_from_slice(&offset);
        len += EXT_OFFSET_BLOCK_WORDS;
    }
    let track = match ext.cq_track {
        0 => read_base(EXT_CQ_TRACK, 0),
        track => track,
    };
    if track != 0 {
        words[0] |= EXT_CQ_TRACK;
        words[len] = track;
        words[len + 1] = match ext.cq_name {
            0 => read_base(EXT_CQ_TRACK, 1),
            name => name.into(),
        };
        len += EXT_CQ_TRACK_BLOCK_WORDS;
    }
    let window = if ext.has_virtual_list {
        Some(ext.virtual_list)
    } else if (base_mask & EXT_VIRTUAL_LIST) != 0 {
        Some([read_base(EXT_VIRTUAL_LIST, 0), read_base(EXT_VIRTUAL_LIST, 1)])
    } else {
        None
    };
    if let Some(window) = window {
        words[0] |= EXT_VIRTUAL_LIST;
        words[len..len + EXT_VIRTUAL_LIST_BLOCK_WORDS].copy_from_slice(&window);
        len += EXT_VIRTUAL_LIST_BLOCK_WORDS;
    }
    if (base_mask & EXT_IMAGE) != 0 || (ext.image_size | ext.image_mode | ext.image_alt[1]) != 0 {
        let set_bits = ext.image_mode >> IMAGE_SET_BITS_SHIFT;
        words[0] |= EXT_IMAGE;
        words[len] = match ext.image_size {
            0 => read_base(EXT_IMAGE, 0),
            size => size,
        };
        words[len + 1] = (read_base(EXT_IMAGE, 1) & !set_bits) | (ext.image_mode & set_bits);
        words[len + 2..len + EXT_IMAGE_BLOCK_WORDS].copy_from_slice(&ext.image_alt);
        len += EXT_IMAGE_BLOCK_WORDS;
    }
    let cursor = if ext.cursor != 0 {
        u32::from(ext.cursor) << EXT_CURSOR_SHIFT
    } else {
        base_mask & EXT_CURSOR_MASK
    };
    words[0] |= cursor;
    if ext.drag_capture || (base_mask & EXT_DRAG_CAPTURE) != 0 {
        words[0] |= EXT_DRAG_CAPTURE;
    }
    words[0] |= if ext.border_sides != 0 {
        u32::from(ext.border_sides) << EXT_BORDER_SIDES_SHIFT
    } else {
        base_mask & EXT_BORDER_SIDES_MASK
    };
    let mask2 = read_mask2(base) | (EXT_KEEPS_SCROLL * u32::from(ext.keeps_scroll));
    len = append_more_blocks(&mut words, len, mask2, read_link_block(base));

    if words[0] == 0 {
        len = 0;
    }
    MergedRecord { words, len }
}

// Returns the tail of `table` starting at the ext record of `style`
fn read_ext_record(table: &[u32], style: Style) -> Option<&[u32]> {
    let start = (style.element.ext_index as usize).checked_sub(1)?;
    table.get(start..)
}

#[expect(
    clippy::indexing_slicing,
    reason = "len ends the first mask words, which leave room for mask2 and the link block"
)]
fn append_more_blocks(words: &mut [u32; STYLE_RECORD_WORDS], len: usize, mask2: u32, link: Option<[u32; 2]>) -> usize {
    let mask2 = mask2 | (EXT_LINK * u32::from(link.is_some()));
    if mask2 == 0 {
        return len;
    }
    words[0] |= EXT_MORE;
    words[len] = mask2;
    let Some(link) = link else {
        return len + 1;
    };
    words[len + 1..len + 1 + EXT_LINK_BLOCK_WORDS].copy_from_slice(&link);
    len + 1 + EXT_LINK_BLOCK_WORDS
}

const fn cut_view_permille(permille: u16) -> u16 {
    if permille > MAX_VIEW_PERMILLE {
        MAX_VIEW_PERMILLE
    } else {
        permille
    }
}

fn merge_bounds(base: u32, min: u16, max: u16) -> u32 {
    let min = if min != 0 { u32::from(min) } else { base & 0xFFFF };
    let max = if max != 0 {
        u32::from(max) << 16
    } else {
        base & 0xFFFF_0000
    };
    min | max
}

// The weight bytes of word 2 of a sizing block, each from `grow` (the width weight in its low byte, the height weight in
// its high byte) when the style sets it and from the base record when it does not, with the byte 0 for a weight of 1
fn merge_weights(base_word: u32, grow: u16) -> u32 {
    let shifts = [EXT_SIZING_W_WEIGHT_SHIFT, EXT_SIZING_H_WEIGHT_SHIFT];
    let mut word = 0;
    for (weight, shift) in grow.to_le_bytes().into_iter().zip(shifts) {
        let byte = match weight {
            0 => (base_word >> shift) & 0xFF,
            1 => 0,
            weight => u32::from(weight),
        };
        word |= byte << shift;
    }
    word
}

const fn style_disabled_button(palette: &Palette, variant: Variant) -> Style {
    let style = BUTTON_STYLE.id(DISABLED_ID);
    match variant {
        Variant::Primary | Variant::Secondary => style
            .bg(with_alpha(palette.surface, DISABLED_ALPHA))
            .text_color(with_alpha(palette.text, DISABLED_ALPHA))
            .border(with_alpha(palette.border, DISABLED_ALPHA), 1),
        Variant::Ghost => style
            .bg(TRANSPARENT)
            .text_color(with_alpha(palette.text, DISABLED_ALPHA)),
    }
}

const fn to_icon_button(style: Style) -> Style {
    style.w(BUTTON_HEIGHT).pad(0).font_size(ICON_FONT_SIZE)
}

// The inner box of a slider starts half a thumb in, so an overlay centered on it and moved by this share lands at `place`
const fn to_share_offset(place: u16) -> i32 {
    place as i32 - (PERMILLE_MAX / 2) as i32
}

const fn calculate_permille(offset: u32, span: u32) -> u16 {
    if span == 0 {
        return 0;
    }
    if offset >= span {
        return PERMILLE_MAX;
    }
    let [mut offset, mut span] = [offset, span];
    // @PERF A division of 64 bits is a call into compiler-builtins on rv32im, so the math stays in 32 bits
    if span > u32::MAX / (PERMILLE_MAX as u32 + 1) {
        offset >>= 10;
        span >>= 10;
    }
    ((offset * PERMILLE_MAX as u32 + span / 2) / span) as u16
}

fn calculate_step_places<T: Copy + Into<i32>>(values: &[T], evenly: bool) -> impl Iterator<Item = u16> + '_ {
    let last = values.len().saturating_sub(1) as u32;
    let [min, max] = values.iter().fold([i32::MAX, i32::MIN], |[min, max], &value| {
        let value: i32 = value.into();
        [min.min(value), max.max(value)]
    });
    let span = max.wrapping_sub(min) as u32;
    (0..).zip(values).map(move |(index, &value)| {
        if evenly {
            return calculate_permille(index, last);
        }
        let value: i32 = value.into();
        calculate_permille(value.wrapping_sub(min) as u32, span)
    })
}

const fn add_permille(current: u16, step: u16) -> u16 {
    if current + step > PERMILLE_MAX {
        PERMILLE_MAX
    } else {
        current + step
    }
}

// @PERF Stays out of line. Inlined, another choice of colors here moved the frame of the dashboard with 10,000 cards
// from 4.07 M to 4.44 M instructions
#[inline(never)]
const fn pick_toggle_colors(palette: &Palette, on: bool, is_track: bool) -> [u32; 4] {
    let off = blend_opaque(palette.bg, palette.text_muted, SWITCH_OFF_ALPHA);
    if on {
        [
            palette.primary,
            palette.on_primary,
            palette.primary_hover,
            palette.primary_active,
        ]
    } else if is_track {
        let hover = blend_opaque(palette.bg, palette.text_muted, SWITCH_OFF_HOVER_ALPHA);
        [off, palette.on_primary, hover, palette.text_muted]
    } else {
        [palette.bg, off, palette.surface_hover, palette.surface_active]
    }
}

const fn pick_disabled_toggle_colors(palette: &Palette, on: bool, is_track: bool) -> [u32; 3] {
    let [track_bg, knob_bg, _, _] = pick_toggle_colors(palette, on, is_track);
    [
        with_alpha(track_bg, DISABLED_ALPHA),
        with_alpha(knob_bg, DISABLED_ALPHA),
        with_alpha(palette.text_muted, DISABLED_ALPHA),
    ]
}

// The earlier of two times a frame asked for, with 0 for no time
const fn keep_earliest(kept_us: u64, asked_us: u64) -> u64 {
    if asked_us != 0 && (kept_us == 0 || asked_us < kept_us) {
        asked_us
    } else {
        kept_us
    }
}

const fn with_container_mode(flags: u32, mode: u32) -> u32 {
    (flags & !CONTAINER_MODE_MASK) | mode
}

const fn with_leaf_kind(flags: u32, kind: u32) -> u32 {
    (flags & !LEAF_KIND_MASK) | kind << LEAF_KIND_SHIFT
}

const fn calculate_tab_room(width: u16, active: bool) -> u16 {
    let mut taken = 2 * TAB_PADDING;
    if active || width >= CLOSABLE_TAB_MIN_WIDTH {
        taken += TAB_GAP + TAB_CLOSE_SIZE;
    }
    width.saturating_sub(taken)
}

const fn has_tab_dots(width: u16, active: bool) -> bool {
    calculate_tab_room(width, active) > TAB_DOTS_WIDTH + TAB_GAP
}

// The two placement bits that `PLACEMENT_TOP_LAYER` and `PLACEMENT_TOP_LAYER_HOVER` set together
const fn is_top_layer(flags: u32) -> bool {
    let bits = (PLACEMENT_OVERLAY | PLACEMENT_STICKY_X) << PLACEMENT_SHIFT;
    (flags & bits) == bits
}

// The supertraits of `TextSource` and `IntoStyle`, so app code cannot implement either and reach the sink of a frame.
// Each one keeps the bounds of the public impls. `&T` is fundamental, so an app crate may implement a trait of this crate
// for `&Local`, and a seal for every `&T` would let `impl TextSource for &Local` and `impl IntoStyle for &Local` compile.
mod sealed {
    use core::fmt;

    use super::{
        ElementSink, Ext, IMAGE_SOURCE_MASK, IMAGE_SOURCE_PATH, IMAGE_SOURCE_SHIFT, PathRecord, Style, TextPart, Ui,
    };

    pub trait TextSource {}

    impl<T: AsRef<str> + ?Sized> TextSource for &T {}
    impl TextSource for char {}
    impl TextSource for u32 {}
    impl TextSource for i32 {}
    impl TextSource for u8 {}
    impl TextSource for u16 {}
    impl TextSource for i8 {}
    impl TextSource for i16 {}
    impl TextSource for fmt::Arguments<'_> {}
    impl<'a, A: Into<TextPart<'a>>, B: Into<TextPart<'a>>> TextSource for (A, B) {}
    impl<'a, A, B, C> TextSource for (A, B, C)
    where
        A: Into<TextPart<'a>>,
        B: Into<TextPart<'a>>,
        C: Into<TextPart<'a>>,
    {
    }
    impl<'a, A, B, C, D> TextSource for (A, B, C, D)
    where
        A: Into<TextPart<'a>>,
        B: Into<TextPart<'a>>,
        C: Into<TextPart<'a>>,
        D: Into<TextPart<'a>>,
    {
    }

    pub trait IntoStyle {
        fn into_path_style<S: ElementSink>(self, ui: &mut Ui<S>) -> Style;
    }

    impl IntoStyle for Style {
        #[inline(always)]
        fn into_path_style<S: ElementSink>(self, ui: &mut Ui<S>) -> Style {
            let PathRecord {
                style_ext_index,
                ext_index,
            } = ui.path_record;
            let ext_index = if style_ext_index == self.element.ext_index {
                ext_index
            } else {
                ui.write_path_record(self)
            };
            self.ext(ext_index)
        }
    }

    impl IntoStyle for Style<Ext> {
        #[inline(always)]
        fn into_path_style<S: ElementSink>(self, ui: &mut Ui<S>) -> Style {
            let source = IMAGE_SOURCE_PATH << IMAGE_SOURCE_SHIFT;
            ui.bake(self.with_image_mode(source, IMAGE_SOURCE_MASK))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nak_abi::element::read_slider_block;

    const PATH_RECORD_WORDS: usize = 1 + EXT_IMAGE_BLOCK_WORDS;
    const LINK: u64 = id("link");

    struct NullSink;

    impl TextSink for NullSink {
        fn borrow_text(&mut self, _: &mut UiElement, _: &str) -> bool {
            true
        }

        fn write_text_fmt(&mut self, _: &mut UiElement, _: fmt::Arguments<'_>) -> bool {
            true
        }

        fn write_text_parts(&mut self, _: &mut UiElement, _: &[TextPart<'_>]) -> bool {
            true
        }
    }

    impl ElementSink for NullSink {
        type Key = ();

        fn write_element(&mut self, _: UiElement) -> bool {
            true
        }

        fn read_element_link(&self, _: u32, _: u32) -> (u32, u32) {
            (u32::MAX, 0)
        }

        fn borrow_picture(&mut self, _: &mut UiElement, _: &[u8]) -> bool {
            true
        }

        fn ext_table(&self) -> &[u32] {
            &[]
        }

        fn find_ext_index(&self, _: &[u32]) -> u32 {
            0
        }

        fn write_ext(&mut self, _: &[u32]) -> u32 {
            0
        }

        fn mark_root(&mut self, _: u32) {}
    }

    #[rustfmt::skip]
    struct TableSink {
        table         : [u32; 21],
        len           : usize,
        requests      : u32,
        last_request  : Sqe,
        elements      : [UiElement; 8],
        element_count : usize,
        refuses_text  : bool,
    }

    impl TableSink {
        fn new() -> Self {
            Self {
                table: [0; 21],
                len: 0,
                requests: 0,
                last_request: Sqe::default(),
                elements: [UiElement::default(); 8],
                element_count: 0,
                refuses_text: false,
            }
        }
    }

    impl TextSink for TableSink {
        fn borrow_text(&mut self, element: &mut UiElement, text: &str) -> bool {
            element.text_len = text.len() as u32;
            !self.refuses_text
        }

        fn write_text_fmt(&mut self, _: &mut UiElement, _: fmt::Arguments<'_>) -> bool {
            true
        }

        fn write_text_parts(&mut self, _: &mut UiElement, _: &[TextPart<'_>]) -> bool {
            true
        }
    }

    impl ElementSink for TableSink {
        type Key = ();

        fn write_element(&mut self, element: UiElement) -> bool {
            if self.element_count < self.elements.len() {
                self.elements[self.element_count] = element;
            }
            self.element_count += 1;
            true
        }

        fn read_element_link(&self, index: u32, _: u32) -> (u32, u32) {
            self.elements
                .get(index as usize)
                .filter(|_| (index as usize) < self.element_count)
                .map_or((u32::MAX, 0), |element| (element.parent_index, element.layout_flags))
        }

        fn borrow_picture(&mut self, _: &mut UiElement, _: &[u8]) -> bool {
            true
        }

        fn ext_table(&self) -> &[u32] {
            &self.table[..self.len]
        }

        fn find_ext_index(&self, _: &[u32]) -> u32 {
            0
        }

        fn write_ext(&mut self, record: &[u32]) -> u32 {
            let Some(room) = self.table.get_mut(self.len..self.len + record.len()) else {
                return 0;
            };
            room.copy_from_slice(record);
            self.len += record.len();
            (self.len - record.len()) as u32 + 1
        }

        fn write_sqe(&mut self, sqe: Sqe) -> bool {
            self.requests += 1;
            self.last_request = sqe;
            true
        }

        fn mark_root(&mut self, _: u32) {}
    }

    fn read_slider_keys(ui: &Ui<TableSink>, id: u64) -> [u32; 4] {
        let mut written = ui.sink.elements.iter().take(ui.sink.element_count);
        let slider = written.find(|element| element.id == id && element.role == ROLE_SLIDER);
        let ext_index = slider.expect("the frame holds the slider").ext_index as usize;
        let [arrows, pages] = read_slider_block(&ui.sink.table[ext_index - 1..]).expect("the slider has its block");
        [arrows & 0xFFFF, arrows >> 16, pages & 0xFFFF, pages >> 16]
    }

    #[rustfmt::skip]
    struct ViewportRow {
        name         : &'static str,
        viewport     : [u16; 2],
        ask          : fn(&mut Ui<NullSink>) -> bool,
        answer       : bool,
        valid_ranges : [[u16; 2]; 2],
    }

    // Catches a row of columns that sets another mode, and a `wrap` after it that turns it into a wrapping row
    #[test]
    fn wrap_columns_keeps_its_mode_through_wrap() {
        let grid = Style::new().wrap_columns();
        assert_eq!(grid.element.layout_flags & CONTAINER_MODE_MASK, CONTAINER_WRAP_COLUMNS);
        let wrapped = grid.wrap().element.layout_flags;
        assert_eq!(wrapped & CONTAINER_MODE_MASK, CONTAINER_WRAP_COLUMNS);
    }

    // Catches a table call that sets another mode or role, clears what the style set, or takes the role of a link.
    #[test]
    fn table_calls_set_their_mode_and_role_and_keep_the_style() {
        let frame = FrameContext::default();
        let mut ui = Ui::new(TableSink::new(), &frame);
        let style = Style::new().expand_w().scroll_x();
        ui.table(style, |ui| {
            ui.header_row(Style::new().expand_w(), |_| {});
            let link = ui.with_link(1, Style::new(), "/a");
            ui.row(link, |_| {});
        });
        ui.aligned_rows(style, |_| {});
        let read = |index: usize| (ui.sink.elements[index].layout_flags, ui.sink.elements[index].role);
        let table = CONTAINER_TABLE | LAYOUT_EXPAND_W | LAYOUT_SCROLL_X;
        assert_eq!(read(0), (table, ROLE_TABLE));
        assert_eq!(read(1), (CONTAINER_ROW | LAYOUT_EXPAND_W, ROLE_HEADER_ROW));
        assert_eq!(read(2), (CONTAINER_ROW, ROLE_LINK));
        assert_eq!(read(3), (table, ROLE_NONE));
    }

    // Catches a side cleared by a later alignment, mode, or heading call, and a heading clearing an earlier side.
    #[test]
    fn sides_and_headings_hold_in_every_order_of_the_calls() {
        let calls: [fn(Style) -> Style; 4] = [Style::row, Style::center_cross, Style::align_right, |style| {
            style.heading(3)
        }];
        let expected = ALIGN_SIDE_RIGHT | 3 << HEADING_LEVEL_SHIFT;
        let center = ALIGN_CENTER << CROSS_ALIGN_SHIFT;
        for order in 0..calls.len().pow(4) {
            let order: [usize; 4] = core::array::from_fn(|at| order / calls.len().pow(at as u32) % calls.len());
            if (0..calls.len()).any(|call| !order.contains(&call)) {
                continue;
            }
            let UiElement {
                layout_flags,
                role,
                dir_level_side,
                ..
            } = order.iter().fold(Style::new(), |style, &at| calls[at](style)).element;
            assert_eq!(
                (layout_flags, role, dir_level_side),
                (CONTAINER_ROW | center, ROLE_HEADING, expected)
            );
        }
        let last = Style::new().align_right().align_left().align_center();
        assert_eq!(last.element.dir_level_side, ALIGN_SIDE_CENTER);
        for (level, kept) in [(0, 1), (1, 1), (6, 6), (9, 6), (u8::MAX, 6)] {
            let element = Style::new().heading(5).heading(level).element;
            assert_eq!(element.dir_level_side, kept << HEADING_LEVEL_SHIFT);
        }
        assert_eq!(Style::new().role(Role::Row).element.role, ROLE_ROW);
    }

    // Catches a weight that leaves its expand bit off, a weight of 1 written as a byte the Host reads as a weight, and a
    // record that loses the weight of its base or keeps it when the style sets a weight of 1
    #[test]
    fn grow_weights_turn_their_expand_bit_on_and_merge_with_their_base() {
        let weighted = Style::new().grow_w(2).grow_h(0);
        let expands = LAYOUT_EXPAND_W | LAYOUT_EXPAND_H;
        assert_eq!(weighted.element.layout_flags & expands, expands);
        let record = merge_ext_record(&[], 0, weighted.ext);
        assert_eq!(
            record.words[..record.len],
            [EXT_SIZING, 0, 0, 2 << EXT_SIZING_W_WEIGHT_SHIFT, 0]
        );
        let base = [EXT_SIZING, 0, 0, 3 << EXT_SIZING_W_WEIGHT_SHIFT, 0];
        assert_eq!(merge_ext_record(&base, 1, Style::new().grow_w(1).ext).len, 0);
        let record = merge_ext_record(&base, 1, Style::new().line_gap(4).ext);
        assert_eq!(
            record.words[..record.len],
            [EXT_SIZING, 0, 0, 5 | 3 << EXT_SIZING_W_WEIGHT_SHIFT, 0]
        );
        let record = merge_ext_record(&base, 1, Style::new().grow_h(2).ext);
        let both = 3 << EXT_SIZING_W_WEIGHT_SHIFT | 2 << EXT_SIZING_H_WEIGHT_SHIFT;
        assert_eq!(record.words[..record.len], [EXT_SIZING, 0, 0, both, 0]);
        let bounded = [EXT_SIZING, 100, 0, 3 << EXT_SIZING_W_WEIGHT_SHIFT, 0];
        let record = merge_ext_record(&bounded, 1, Style::new().grow_w(1).ext);
        assert_eq!(record.words[..record.len], [EXT_SIZING, 100, 0, 0, 0]);
    }

    // Catches a length of the View past 1000, a length of 0 that clears the length the `Style` names, a length of the View
    // that leaves a track moving the length it replaces, and a record that loses the half of its base
    #[test]
    fn lengths_of_the_view_cut_at_1000_replace_the_length_before_and_merge_with_their_base() {
        let wide = Style::new().w(40).w_view_permille(1500);
        assert_eq!([wide.ext.view[0], wide.element.width], [MAX_VIEW_PERMILLE, 0]);
        let share = Style::new().w_permille(300).w_view_permille(400);
        assert_eq!(share.element.layout_flags & LAYOUT_WIDTH_PERMILLE, 0);
        let kept = Style::new().h(30).h_view_permille(0);
        assert_eq!([kept.ext.view[1], kept.element.height], [0, 30]);
        let tracked = Style::new().cq_w(10, 40).cq_h(10, 40).w_view_permille(500);
        assert_eq!(tracked.h_view_permille(500).ext.cq_lengths[3] >> CQ_LERP_FLAGS_SHIFT, 0);
        let both = Style::new().w_view_permille(250).h_view_permille(700);
        let record = merge_ext_record(&[], 0, both.ext);
        assert_eq!(record.words[..record.len], [EXT_SIZING, 0, 0, 0, 250 | 700 << 16]);
        let base = [EXT_SIZING, 0, 0, 0, 250 | 700 << 16];
        let record = merge_ext_record(&base, 1, Style::new().h_view_permille(500).ext);
        assert_eq!(record.words[..record.len], [EXT_SIZING, 0, 0, 0, 250 | 500 << 16]);
    }

    // Catches an end kept in u16, a false branch of below that leaves the range open, and at_least narrowing the wrong end
    #[test]
    fn viewport_queries_give_the_range_the_frame_stays_valid_in() {
        fn is_compact(ui: &mut Ui<NullSink>, was_compact: bool) -> bool {
            let cut = if was_compact { 650 } else { 600 };
            ui.viewport_width().below(cut)
        }
        let rows = [
            ViewportRow {
                name: "no query",
                viewport: [700, 500],
                ask: |_| false,
                answer: false,
                valid_ranges: [[0, 0], [0, 0]],
            },
            ViewportRow {
                name: "below 600 at 500",
                viewport: [500, 500],
                ask: |ui| ui.viewport_width().below(600),
                answer: true,
                valid_ranges: [[0, 600], [0, 0]],
            },
            ViewportRow {
                name: "below 600 at 700",
                viewport: [700, 500],
                ask: |ui| ui.viewport_width().below(600),
                answer: false,
                valid_ranges: [[600, 0], [0, 0]],
            },
            ViewportRow {
                name: "below 600 and below 900 at 700",
                viewport: [700, 500],
                ask: |ui| ui.viewport_width().below(600) | ui.viewport_width().below(900),
                answer: true,
                valid_ranges: [[600, 900], [0, 0]],
            },
            ViewportRow {
                name: "at least 600 at 700",
                viewport: [700, 500],
                ask: |ui| ui.viewport_width().at_least(600),
                answer: true,
                valid_ranges: [[600, 0], [0, 0]],
            },
            ViewportRow {
                name: "every px at 700",
                viewport: [700, 500],
                ask: |ui| ui.viewport_width().every_px() == 700,
                answer: true,
                valid_ranges: [[700, 701], [0, 0]],
            },
            ViewportRow {
                name: "every px at 65535",
                viewport: [u16::MAX, 500],
                ask: |ui| ui.viewport_width().every_px() == u16::MAX,
                answer: true,
                valid_ranges: [[u16::MAX, 0], [0, 0]],
            },
            ViewportRow {
                name: "below 0",
                viewport: [0, 0],
                ask: |ui| ui.viewport_width().below(0),
                answer: false,
                valid_ranges: [[0, 0], [0, 0]],
            },
            ViewportRow {
                name: "both axes",
                viewport: [700, 500],
                ask: |ui| ui.viewport_width().below(800) & ui.viewport_height().at_least(400),
                answer: true,
                valid_ranges: [[0, 800], [400, 0]],
            },
            ViewportRow {
                name: "compact at 620",
                viewport: [620, 500],
                ask: |ui| is_compact(ui, true),
                answer: true,
                valid_ranges: [[0, 650], [0, 0]],
            },
            ViewportRow {
                name: "wide at 650",
                viewport: [650, 500],
                ask: |ui| is_compact(ui, true),
                answer: false,
                valid_ranges: [[650, 0], [0, 0]],
            },
            ViewportRow {
                name: "still wide back at 620",
                viewport: [620, 500],
                ask: |ui| is_compact(ui, false),
                answer: false,
                valid_ranges: [[600, 0], [0, 0]],
            },
        ];
        for row in rows {
            let frame = FrameContext {
                viewport_width: row.viewport[0],
                viewport_height: row.viewport[1],
                ..FrameContext::default()
            };
            let mut ui = Ui::new(NullSink, &frame);
            assert_eq!((row.ask)(&mut ui), row.answer, "{}", row.name);
            assert_eq!(ui.valid_ranges(), row.valid_ranges, "{}", row.name);
        }
    }

    // Catches a picture whose record finds no room and that goes into the frame with no record, which Pass 0 refuses, and a
    // paint with no room that ends the frame where it should leave its element unpainted
    #[test]
    fn a_picture_with_no_room_for_its_record_ends_the_frame_and_a_paint_leaves_its_element() {
        let frame = FrameContext::default();
        let mut ui = Ui::new(NullSink, &frame);
        ui.element(Style::new());
        ui.pixels(Style::new(), &[[0; 4]; 2], 2, 1, "");
        assert_eq!((ui.has_overflowed(), ui.element_count()), (true, 1));
        let mut ui = Ui::new(NullSink, &frame);
        ui.element(Style::new());
        ui.element(Style::new().hover(Paint::new().bg(1)));
        assert_eq!((ui.has_overflowed(), ui.element_count()), (false, 2));
    }

    // Catches the arena position of an empty formatted title published with the frame, which Pass 0 refuses
    #[test]
    fn an_empty_title_is_requested_at_offset_0_and_a_title_at_its_address() {
        let frame = FrameContext::default();
        let mut ui = Ui::new(NullSink, &frame);
        ui.title = WrittenText {
            offset: 0x2_0000,
            len: 0,
        };
        assert_eq!(ui.requested_title(), [0, 0]);
        ui.title.len = 5;
        assert_eq!(ui.requested_title(), [0x2_0000, 5]);
    }

    // Catches a range of a virtual list that leaves `0..total`, heights around it that make the list grow or shrink as its
    // range moves, a first row with a height above it, a last row with a height below it, a last frame of rows 0 pixels
    // tall that counts rows by 1 pixel, and an empty list that writes rows
    #[test]
    fn virtual_rows_stay_inside_the_list_and_keep_its_height() {
        const LIST: VirtualList = VirtualList {
            total: 100_000,
            row_height: 40,
            view_height: 600,
            row_id_name: "row",
        };
        let entry = |anchor_row: Option<u32>, scroll_y: i32| WatchEntry {
            anchor_id: anchor_row.map_or(0, |row| LIST.row_id(row)),
            height: 300,
            scroll_y,
            rendered_height: 15 * 40,
            ..WatchEntry::default()
        };
        let mut rows = VirtualRows::new();
        rows.update(None, &LIST);
        assert_eq!(rows.range(), 0..15);
        for (watch, first_or_last) in [
            (entry(Some(50_000), 0), None),
            (entry(Some(0), 0), Some(0)),
            (entry(Some(LIST.total - 1), 0), Some(LIST.total)),
            (entry(None, 2_000_000), None),
            (entry(Some(LIST.total), 0), Some(0)),
        ] {
            rows.update(Some(&watch), &LIST);
            assert!(rows.first < rows.end && rows.end <= LIST.total);
            let written_h = (rows.end - rows.first) * LIST.row_height;
            assert_eq!(
                rows.above_height + written_h + rows.below_height,
                LIST.total * LIST.row_height
            );
            match first_or_last {
                Some(0) => assert_eq!(rows.above_height, 0),
                Some(_) => assert_eq!(rows.below_height, 0),
                None => assert!(rows.above_height > 0 && rows.below_height > 0),
            }
        }
        let collapsed = WatchEntry {
            rendered_height: 0,
            ..entry(Some(50_000), 0)
        };
        rows.update(Some(&collapsed), &LIST);
        assert!(rows.end - rows.first <= (3 * 300u32).div_ceil(LIST.row_height) + 1);
        let unsized_rows = VirtualList { row_height: 0, ..LIST };
        rows.update(Some(&entry(Some(50_000), 0)), &unsized_rows);
        assert!(rows.first < rows.end && rows.end <= LIST.total);
        let empty = VirtualList { total: 0, ..LIST };
        rows.update(Some(&entry(None, 500)), &empty);
        assert_eq!([rows.first, rows.end, rows.above_height, rows.below_height], [0; 4]);
    }

    // Catches a scroll request sent for an id the Host refuses, a request that loses its id or its alignment, a row past the
    // end that moves the window, a window that leaves out the row or holds fewer rows above it than the glide of a `Nearest`
    // jump down to it crosses, and a window that loses the height of the list
    #[test]
    fn scroll_to_row_writes_the_rows_around_a_far_row_and_asks_to_scroll_to_it() {
        const LIST: VirtualList = VirtualList {
            total: 100_000,
            row_height: 40,
            view_height: 600,
            row_id_name: "row",
        };
        let mut ui = Ui::new(TableSink::new(), &FrameContext::default());
        ui.scroll_into_view(0, ScrollAlign::Start);
        ui.scroll_into_view(DISABLED_ID, ScrollAlign::Start);
        assert_eq!(ui.sink.requests, 0);
        let mut rows = VirtualRows::new();
        let watch = WatchEntry {
            height: 300,
            ..WatchEntry::default()
        };
        rows.update(Some(&watch), &LIST);
        let before = rows.range();
        rows.scroll_to_row(&mut ui, &LIST, LIST.total, ScrollAlign::Start);
        assert_eq!((rows.range(), ui.sink.requests), (before, 0));
        for (row, align, flags) in [
            (80_000, ScrollAlign::Start, SQE_SCROLL_START),
            (5, ScrollAlign::Nearest, 0),
        ] {
            rows.scroll_to_row(&mut ui, &LIST, row, align);
            assert!(rows.range().contains(&row));
            let h = 300;
            assert!(rows.first == 0 || (row - rows.first) * LIST.row_height >= 3 * h - LIST.row_height + h / 2);
            let written_h = (rows.end - rows.first) * LIST.row_height;
            assert_eq!(
                rows.above_height + written_h + rows.below_height,
                LIST.total * LIST.row_height
            );
            let request = ui.sink.last_request;
            assert_eq!(
                (request.op, request.user_data, request.flags),
                (OP_SCROLL_INTO_VIEW, LIST.row_id(row), flags)
            );
        }
        assert_eq!(ui.sink.requests, 2);
    }

    // Catches a sticky axis that drops the other one, and an overlay that keeps a sticky bit, which Pass 0 refuses
    #[test]
    fn sticky_axes_combine_and_an_overlay_replaces_them() {
        let placement = |style: Style| style.element.layout_flags & PLACEMENT_MASK;
        let both = placement(Style::new().sticky_xy());
        assert_eq!(placement(Style::new().sticky_y().sticky_x()), both);
        assert_eq!(placement(Style::new().overlay().sticky_x().sticky_y()), both);
        let overlay = PLACEMENT_OVERLAY << PLACEMENT_SHIFT;
        assert_eq!(placement(Style::new().sticky_xy().overlay()), overlay);
    }

    // Catches the places of the keys written in another order, a step or a page step of another size, and a place
    // past either end of the track
    #[test]
    fn a_slider_writes_the_places_its_keys_move_it_to_inside_0_to_1000() {
        let read = |permille: u16| {
            let mut ui = Ui::new(TableSink::new(), &FrameContext::default());
            let mut permille = permille;
            ui.label_for(7, "Level");
            ui.slider(7, &mut permille);
            read_slider_keys(&ui, 7)
        };
        assert_eq!(read(500), [490, 510, 400, 600]);
        assert_eq!(read(5), [0, 15, 0, 105]);
        assert_eq!(read(0), [0, 10, 0, 100]);
        assert_eq!(read(1000), [990, 1000, 900, 1000]);
        assert_eq!(read(4000), read(1000));
    }

    // Catches steps placed by their index where their values set the place, or by their values under `evenly`, a place
    // that picks a step other than the nearest or a far one on a tie, a key place past either end or out of a list
    // shorter than its index, and a page key taken as a step
    #[test]
    fn a_slider_with_steps_places_them_by_value_or_evenly_and_moves_to_the_nearest_or_the_next() {
        const ZOOM: [u16; 6] = [50, 75, 100, 150, 200, 300];
        const NONE: u32 = SLIDER_KEY_NONE as u32;
        fn collect_places<T: Copy + Into<i32>, const N: usize>(values: &[T; N], evenly: bool) -> [u16; N] {
            let mut places = [u16::MAX; N];
            for (slot, place) in places.iter_mut().zip(calculate_step_places(values, evenly)) {
                *slot = place;
            }
            places
        }
        assert_eq!(collect_places(&ZOOM, false), [0, 100, 200, 400, 600, 1000]);
        assert_eq!(collect_places(&ZOOM, true), [0, 200, 400, 600, 800, 1000]);
        assert_eq!(collect_places(&[-10, 0, 30], false), [0, 250, 1000]);
        assert_eq!(collect_places(&[i32::MIN, 0, i32::MAX], false), [0, 500, 1000]);
        assert_eq!(collect_places(&[7], false), [0]);

        let pick = |permille: u16, evenly: bool| slider_step_from_permille(permille, &ZOOM, evenly);
        assert_eq!([pick(0, false), pick(49, false), pick(50, false)], [0, 0, 0]);
        assert_eq!([pick(51, false), pick(299, false), pick(301, false)], [1, 2, 3]);
        assert_eq!(pick(1000, false), 5);
        assert_eq!([pick(299, true), pick(999, true)], [1, 5]);
        assert_eq!(slider_step_from_permille::<u16>(500, &[], true), 0);

        let read = |index: usize, evenly: bool| {
            let mut ui = Ui::new(TableSink::new(), &FrameContext::default());
            let mut index = index;
            let slider = ui.slider_steps(7, &mut index, &ZOOM).no_label();
            drop(if evenly { slider.evenly() } else { slider });
            let [before, after, pages @ ..] = read_slider_keys(&ui, 7);
            assert_eq!(pages, [NONE; 2]);
            [before, after]
        };
        assert_eq!([read(2, false), read(2, true)], [[100, 400], [200, 600]]);
        assert_eq!([read(0, false), read(5, false)], [[0, 100], [600, 1000]]);
        assert_eq!(read(9, false), read(5, false));
    }

    // Catches an index that loses a record written after hundreds of others, finds a record of an earlier frame, takes
    // a link record that must stay unique, or goes past its limit of records
    #[test]
    fn the_ext_index_finds_each_record_of_its_frame_until_it_is_full() {
        const COLORS: usize = MAX_EXT_INDEX_RECORDS + 2;
        let write = |index: &ExtIndex, table: &mut [u32; 4096], len: &mut usize, record: &[u32]| {
            let found = index.find(&table[..*len], record);
            if found != 0 {
                return found;
            }
            table[*len..*len + record.len()].copy_from_slice(record);
            let ext_index = *len as u32 + 1;
            *len += record.len();
            index.insert(record, ext_index);
            ext_index
        };
        let paint = |color: usize| {
            [
                EXT_HOVER_PAINT | EXT_PAINT_BG << EXT_HOVER_FIELDS_SHIFT,
                color as u32,
                0,
                0,
                0,
            ]
        };
        let index = ExtIndex::new();
        let mut table = [0; 4096];
        let mut len = 0;
        let mut written = [0; COLORS];
        for (color, ext_index) in written.iter_mut().enumerate() {
            *ext_index = write(&index, &mut table, &mut len, &paint(color));
        }
        assert!(index.is_full());
        for (color, &ext_index) in written.iter().enumerate() {
            let expected = if color < MAX_EXT_INDEX_RECORDS { ext_index } else { 0 };
            assert_eq!(index.find(&table[..len], &paint(color)), expected);
        }
        let link = [EXT_MORE, EXT_LINK, 8, 4];
        let first_link = write(&index, &mut table, &mut len, &link);
        assert_ne!(first_link, write(&index, &mut table, &mut len, &link));
        for _ in 0..=EXT_INDEX_LAST_FRAME {
            index.clear();
            assert_eq!(index.find(&table[..len], &paint(0)), 0);
        }
        len = 0;
        let first = write(&index, &mut table, &mut len, &paint(7));
        let again = write(&index, &mut table, &mut len, &paint(7));
        assert_eq!([index.find(&table[..len], &paint(7)), again], [first; 2]);
    }

    // Catches `keeps_scroll` being dropped by a later style or link, or dropping an existing link.
    #[test]
    fn a_kept_scroll_stays_under_a_later_style_and_a_link() {
        let frame = FrameContext::default();
        let mut ui = Ui::new(TableSink::new(), &frame);
        let read = |ui: &Ui<TableSink>, style: Style| {
            let record = &ui.sink.table[style.element.ext_index as usize - 1..];
            (read_mask2(record), read_link_block(record).is_some())
        };
        let menu = ui.bake(Style::new().scroll_y().keeps_scroll());
        assert_eq!(read(&ui, menu), (EXT_KEEPS_SCROLL, false));
        let bounded = ui.bake(menu.max_w(40));
        assert_eq!(read(&ui, bounded), (EXT_KEEPS_SCROLL, false));
        let linked = ui.with_link(LINK, menu, "/a");
        assert_eq!(read(&ui, linked), (EXT_KEEPS_SCROLL | EXT_LINK, true));

        let mut ui = Ui::new(TableSink::new(), &frame);
        let linked = ui.with_link(LINK, Style::new().scroll_y(), "/a");
        let kept = ui.bake(linked.keeps_scroll());
        assert_eq!(read(&ui, kept), (EXT_KEEPS_SCROLL | EXT_LINK, true));
    }

    // Catches a link whose target or record does not find room that the frame keeps as a link of the guest without an
    // overflow, and a style laid over a link that loses its record the same way
    #[test]
    fn a_link_without_room_for_its_record_ends_the_frame() {
        let frame = FrameContext::default();
        let mut ui = Ui::new(NullSink, &frame);
        ui.link_to(id("null"), Style::new(), "Null", "/null");
        assert!(ui.has_overflowed());
        let mut ui = Ui::new(TableSink::new(), &frame);
        let link = ui.style_link(id("table"));
        let link = ui.with_link(id("table"), link, "/table");
        ui.element(link);
        assert!(!ui.has_overflowed());
        ui.element(link.hover(Paint::new().bg(2)));
        assert!(ui.has_overflowed());
    }

    // Catches a link that takes the fill of a button for its text, at rest or under the pointer, which reads as plain
    // text in a palette with white buttons, and a primary button filled with the color of a link
    #[test]
    fn a_link_with_no_color_set_takes_the_accent_and_a_primary_button_the_primary_of_its_palette() {
        const TWO_HUES: Palette = Palette {
            primary: 1,
            primary_hover: 0x1111_1111,
            accent: 2,
            accent_hover: 0x2222_2222,
            ..Palette::GRAY
        };
        let mut ui = Ui::new(TableSink::new(), &FrameContext::default());
        ui.palette = &TWO_HUES;
        ui.link(id("link"), Style::new(), "Link");
        let paints = ui.sink.table;
        assert!(paints.contains(&TWO_HUES.accent_hover) && !paints.contains(&TWO_HUES.primary_hover));
        ui.button(id("button"), "Button", Variant::Primary);
        let [link, button, ..] = ui.sink.elements;
        assert_eq!([link.text_color, button.bg_color], [TWO_HUES.accent, TWO_HUES.primary]);
    }

    // Catches colors left below target contrast, moved farther toward `text` than needed, altered when already readable,
    // swapped mark/text thresholds, or `toward_text` endpoints that miss `color` or `text`.
    #[test]
    fn a_color_moves_toward_the_text_only_as_far_as_its_contrast_on_the_fill_needs() {
        let colors = [
            "#FACC15", "#8B5CF6", "#5B21B6", "#FF0000", "#0000FF", "#777777", "#000000", "#FFFFFF",
        ]
        .map(hex);
        for palette in [
            Palette::SLATE,
            Palette::MOCHA,
            Palette::GRAY,
            Palette::EMBER,
            Palette::LIGHT,
        ] {
            for color in colors {
                assert_eq!(palette.toward_text(color, 0), color);
                assert_eq!(palette.toward_text(color, 100), palette.text);
                for fill in [palette.bg, palette.card, palette.surface] {
                    let marks = (palette.readable_on(color, fill), 300);
                    let texts = (palette.readable_text_on(color, fill), 450);
                    for (readable, least) in [marks, texts] {
                        let is_short = |mix: &u32| calculate_contrast(*mix, fill) < least;
                        let mut mixes = (0..=u8::MAX).map(|strength| blend_opaque(color, palette.text, strength));
                        let expected = if is_short(&color) {
                            mixes.find(|mix| !is_short(mix))
                        } else {
                            Some(color)
                        };
                        assert_eq!(Some(readable), expected, "{color:08X} on {fill:08X}");
                    }
                }
            }
        }
    }

    // Catches a frame that takes only a palette that lives as long as the program, which leaves a page of nak unable to
    // lend the palette of a theme under edit
    #[test]
    fn a_frame_draws_with_a_palette_that_lives_on_the_stack() {
        let draft = Palette {
            primary: 1,
            ..Palette::GRAY
        };
        let mut ui = Ui::new(TableSink::new(), &FrameContext::default());
        ui.palette = &draft;
        ui.button(id("button"), "Button", Variant::Primary);
        assert_eq!(ui.sink.elements[0].bg_color, draft.primary);
    }

    // Catches a picture by path whose record does not find room, which Pass 0 would read as an encoded file made of the
    // bytes of its path, and a covered picture without room that takes the record of a plain picture before it
    #[test]
    fn a_picture_by_path_without_room_for_its_record_ends_the_frame() {
        let frame = FrameContext::default();
        let mut sink = TableSink::new();
        sink.len = sink.table.len() - PATH_RECORD_WORDS;
        let mut ui = Ui::new(sink, &frame);
        ui.image_path(Style::new(), "/a.png", "");
        assert!(!ui.has_overflowed());
        ui.image_path(Style::new().fit_cover().opacity(128), "/b.png", "");
        assert!(ui.has_overflowed());
        let mut ui = Ui::new(NullSink, &frame);
        ui.image_path(Style::new(), "/a.png", "");
        assert!(ui.has_overflowed());
    }

    // Catches an `alt` text that runs out of text or ext-table room without marking frame overflow, which would emit
    // the image without its description.
    #[test]
    fn an_alt_text_without_room_ends_the_frame() {
        let frame = FrameContext::default();
        let mut ui = Ui::new(TableSink::new(), &frame);
        ui.image_bytes(Style::new(), &[], "A lighthouse");
        assert!(!ui.has_overflowed());
        ui.sink.refuses_text = true;
        ui.image_bytes(Style::new(), &[], "A lighthouse");
        assert!(ui.has_overflowed());
        let mut sink = TableSink::new();
        sink.len = sink.table.len();
        let mut ui = Ui::new(sink, &frame);
        ui.image_bytes(Style::new(), &[], "A lighthouse");
        assert!(ui.has_overflowed());
    }

    // Catches an `alt` text that drops the fit, the bound or the hover paint of the style it goes on, and a described
    // picture that writes more than one record or loses its size or its source.
    #[test]
    fn an_alt_text_joins_the_one_record_of_its_picture() {
        const ALT: &str = "A lighthouse";
        type WritePicture = fn(&mut Ui<TableSink>);
        let frame = FrameContext::default();
        let read_record = |sink: &TableSink, ext_index: u32| {
            let record = &sink.table[ext_index as usize - 1..];
            record[..count_ext_record_words(record).unwrap()].to_vec()
        };
        for (style, has_image_block) in [
            (Style::new().max_w(40), false),
            (Style::new().hover(Paint::new().bg(2)), false),
            (Style::new().fit_cover().opacity(128), true),
        ] {
            let mut ui = Ui::new(TableSink::new(), &frame);
            let baked = ui.bake(style);
            ui.image_bytes(baked, &[], ALT);
            assert!(!ui.has_overflowed());
            let mut expected = read_record(&ui.sink, baked.element.ext_index);
            let described = read_record(&ui.sink, ui.sink.elements[0].ext_index);
            if !has_image_block {
                expected[0] |= EXT_IMAGE;
                expected.extend([0; EXT_IMAGE_BLOCK_WORDS]);
            }
            *expected.last_mut().unwrap() = ALT.len() as u32;
            assert_eq!(described, expected);
        }
        let path = IMAGE_SOURCE_PATH << IMAGE_SOURCE_SHIFT;
        let alt = ALT.len() as u32;
        let pictures: [(WritePicture, [u32; PATH_RECORD_WORDS]); 3] = [
            (
                |ui| ui.image_path(Style::new(), "/a.png", ALT),
                [EXT_IMAGE, 0, path, 0, alt],
            ),
            (
                |ui| ui.image_path_sized(Style::new().pixelated(), "/a.png", 120, 80, ALT),
                [EXT_IMAGE, 120 | 80 << 16, path | IMAGE_PIXELATED, 0, alt],
            ),
            (
                |ui| ui.pixels(Style::new().fit_cover(), &[], 4, 2, ALT),
                [EXT_IMAGE, 4 | 2 << 16, IMAGE_FIT_COVER, 0, alt],
            ),
        ];
        for (write, record) in pictures {
            let mut ui = Ui::new(TableSink::new(), &frame);
            write(&mut ui);
            assert_eq!(ui.sink.table[..ui.sink.len], record);
        }
    }

    // Catches a heading or page role overwriting a link or button role (breaking clicks and Tab stops), call-order
    // mismatches, and a role keeping a replaced heading's level.
    #[test]
    fn a_component_keeps_its_role_under_a_heading_and_a_page_role_in_both_orders() {
        let frame = FrameContext::default();
        let mut ui = Ui::new(TableSink::new(), &frame);
        let level = 2 << HEADING_LEVEL_SHIFT;
        let read = |style: Style| (style.element.role, style.element.dir_level_side);
        let marks: [fn(Style) -> Style; 3] = [
            |style| style.heading(2),
            |style| style.role(Role::Code),
            |style| style.heading(2).role(Role::Code),
        ];
        for (mark, level) in marks.into_iter().zip([level, 0, 0]) {
            let link = ui.with_link(LINK, Style::new(), "/a");
            assert_eq!(read(mark(link)), (ROLE_LINK, level));
            let linked = ui.with_link(LINK, mark(Style::new()), "/a");
            assert_eq!(read(linked), (ROLE_LINK, level));
            let button = ui.style_button(LINK, Variant::Primary);
            assert_eq!(read(mark(button)), (ROLE_BUTTON, level));
        }
        let linked = ui.with_link(LINK, Style::new().heading(2), "/a");
        assert_eq!(read(linked.role(Role::Code)), (ROLE_LINK, 0));
        let quote = Style::new().heading(2).align_right().role(Role::Quote);
        assert_eq!(read(quote), (ROLE_QUOTE, ALIGN_SIDE_RIGHT));
        assert_eq!(read(quote.role(Role::Table)), (ROLE_TABLE, ALIGN_SIDE_RIGHT));
        assert_eq!(read(quote.heading(2)), (ROLE_HEADING, level | ALIGN_SIDE_RIGHT));
    }

    // Catches pictures of one plain style that write a record each, and an unbaked style that writes its own record and
    // then the record with the source
    #[test]
    fn pictures_by_path_write_one_record_per_style() {
        let frame = FrameContext::default();
        let mut ui = Ui::new(TableSink::new(), &frame);
        ui.image_path(Style::new(), "/a.png", "");
        ui.image_path(Style::new(), "/b.png", "");
        assert_eq!(ui.sink.len, PATH_RECORD_WORDS);
        ui.image_path(Style::new().fit_cover(), "/c.png", "");
        assert_eq!(ui.sink.len, 2 * PATH_RECORD_WORDS);
        assert!(!ui.has_overflowed());
    }

    // Catches sized pictures that write a record each at one size, and a record that differs from the one a bake writes
    #[test]
    fn sized_pictures_by_path_write_one_record_per_size_in_a_row() {
        let frame = FrameContext::default();
        let mut ui = Ui::new(TableSink::new(), &frame);
        let style = ui.bake(Style::new().fit_cover());
        ui.image_path_sized(style, "/a.png", 120, 80, "");
        ui.image_path_sized(style, "/b.png", 120, 80, "");
        assert_eq!(ui.sink.len, 3 * PATH_RECORD_WORDS);
        ui.image_path_sized(style, "/c.png", 120, 81, "");
        assert_eq!(ui.sink.len, 4 * PATH_RECORD_WORDS);
        assert!(!ui.has_overflowed());
        let mut baked = Ui::new(TableSink::new(), &frame);
        let mut with_size = Style::new().fit_cover();
        with_size.ext.image_size = 120 | 81 << 16;
        baked.image_path(with_size, "/c.png", "");
        let read_record = |sink: &TableSink| {
            let start = sink.elements[sink.element_count - 1].ext_index as usize - 1;
            sink.table[start..start + PATH_RECORD_WORDS].to_vec()
        };
        assert_eq!(read_record(&ui.sink), read_record(&baked.sink));
    }

    #[test]
    fn every_icon_text_is_the_codepoint_of_its_icon() {
        for index in 0..icon::COUNT {
            let ch = char::from_u32(icon::CLOSE as u32 + index).unwrap();
            let mut chars = icon_text(ch).chars();
            assert_eq!([chars.next(), chars.next()], [Some(ch), None]);
        }
        assert_eq!(icon_text('a'), "");
    }

    // Catches an index that a guest keeps in `.data`, which happens once a field of the `new` of `ExtIndex` is other than 0
    #[test]
    fn a_new_ext_index_is_all_zero() {
        let index = ExtIndex::new();
        let fields = [&index.previous_frame, &index.records, &index.free_slot];
        assert!(
            index
                .slots
                .iter()
                .chain(fields)
                .all(|word| word.load(Ordering::Relaxed) == 0)
        );
    }
}
