//! Flat 64-byte [`UiElement`] nodes emitted into the Frame Arena, their layout and font bitfields, and ext records.
//!
//! Start at [`UiElement`] for the node layout, followed by [`count_ext_record_words`] and
//! [`count_ext_words_before`] for decoding the trailing ext word table.

use core::hint::cold_path;

use bytemuck::{Pod, Zeroable};

use crate::CPU_CACHE_LINE_BYTES;
use crate::nak_file::MAX_FRAME_ARENA_BYTES;

/// The `CONTAINER_*` values are numbered in the order Hosts implement them, so the modes one Host lays out run from 0 to
/// its highest.
pub const CONTAINER_MODE_MASK: u32 = 0xF;
/// Stacks flow children vertically along the block axis (top to bottom).
pub const CONTAINER_COL: u32 = 0;
/// Arranges flow children horizontally along the inline axis on one line.
pub const CONTAINER_ROW: u32 = 1;
/// Wraps flow children across horizontal lines, packing each line greedily before starting the next.
pub const CONTAINER_WRAP_GREEDY: u32 = 2;
/// Places flow children into equal-width columns, assigning each child to the shortest column.
pub const CONTAINER_WRAP_MASONRY: u32 = 3;
/// Lays all the children out on one line when they fit, and one child on each line when they do not.
pub const CONTAINER_WRAP_STACK: u32 = 4;
/// Breaks children into horizontal lines like `CONTAINER_WRAP_GREEDY`, while sizing each `LAYOUT_EXPAND_W` child
/// that has a `width` or `min_w` to an equal column width (as in `CONTAINER_WRAP_MASONRY`). Lines do not distribute
/// leftover width, so a short last line keeps the same column width.
pub const CONTAINER_WRAP_COLUMNS: u32 = 5;
/// Flows the element's text followed by its children as one paragraph wrapping at the inner width.
///
/// Flow children with `CONTAINER_PARAGRAPH` join the same inline layout as text runs or inline groups, and may carry
/// both text and children. A flow child in `CONTAINER_COL` that carries text (including empty text) also joins as a
/// text run unless it sets scroll flags, `FONT_ELLIPSIS`, `EXT_OFFSET`, or explicit sizing. Any other flow child
/// (another container mode, a picture, a text input, or a child with `width`, `height`, `LAYOUT_WIDTH_PERMILLE`, or a
/// bound or View length of `EXT_SIZING`) becomes an inline box aligned on the line baseline by its first text baseline,
/// or by its bottom edge when it has no text. The line gap and the weights of `EXT_SIZING` leave a run in its line.
/// Inline pictures clamp to the parent's inner width. `LAYOUT_EXPAND_W` has no effect on runs or inline groups.
///
/// Without `width` or `LAYOUT_EXPAND_W`, a paragraph shrinks to its widest segment between `\n` breaks, clamped to its
/// parent width. Inside a fluid track, that intrinsic width uses the full unscaled child sizes like any other
/// container.
///
/// A flow paragraph directly inside a `LAYOUT_SCROLL_X` container (such as a code block) keeps its widest line's width
/// past the container's inner edge so the container scrolls and lines break only at `\n`. Setting `width`,
/// `LAYOUT_WIDTH_PERMILLE`, `LAYOUT_EXPAND_W`, or `max_w` wraps it at that width instead. With an intermediate container
/// (such as a table cell), it wraps to that container. Inline boxes with `LAYOUT_WIDTH_PERMILLE` or `LAYOUT_EXPAND_W`
/// take a share of the paragraph's width, so lines containing them can still wrap.
///
/// Lines break at spaces and `\n`, and run boundaries do not introduce breaks. Spaces at a break, and those that do not
/// fit at the end of a line, do not take up width. Each line box is as tall as its tallest font or inline box. A
/// paragraph's own font contributes to every line when its font size is nonzero, and an inline group's font contributes
/// to the lines it spans. Main alignment aligns each line, `gap` sets the vertical spacing between lines, and cross
/// alignment has no effect. Horizontal padding on a run or group reserves space before its start and after its end.
/// Vertical padding expands its painted background box without increasing line height.
///
/// A run or group receives pointer input on its painted line boxes, and a group also over any runs and inline boxes it
/// contains (such as an image taller than its font). Keyboard focus draws one focus ring per visible line around the run
/// or group and its contents. Tooltips anchor to the hovered line, while other top layers anchor to the first visible
/// line. Text selection, double-click, triple-click, and copy flow continuously across the runs and inline boxes of a
/// paragraph.
///
/// A frame holds up to 1,048,576 inline fragments across its paragraphs. Longer text belongs in an element with
/// `LAYOUT_TEXT_WRAP`.
///
/// A run or group appears on a line only when it draws a character there or closes a blank line. A run contributing
/// only trimmed spaces or a `\n` on a non-empty line starts on the following line along with its left padding.
///
/// Pass 0 rejects `CONTAINER_PARAGRAPH` on a leaf element, and rejects scroll flags, `ALIGN_SPACE_BETWEEN`, or
/// `FONT_ELLIPSIS` on a paragraph or inline group. It also rejects `LAYOUT_OPTIONAL`, sticky placement, or
/// `LAYOUT_EXPAND_H` on flow children, `EXT_OFFSET` on runs or groups, and inline group nesting deeper than 16 levels.
pub const CONTAINER_PARAGRAPH: u32 = 6;
/// Stacks flow children vertically like `CONTAINER_COL`, while flow children with `CONTAINER_ROW` and no text share
/// column widths.
///
/// Flow child `k` of each row occupies column `k`, and shorter rows end early. Non-row flow children stay outside the
/// columns, as do rows carrying a widget role (`ROLE_BUTTON`, `ROLE_CHECKBOX`, `ROLE_SWITCH`, `ROLE_RADIO`,
/// `ROLE_SLIDER`, or `ROLE_BANNER`). Every row uses the maximum `gap`, left padding, and right padding across all rows.
///
/// Cells of the first row set column `width`, `LAYOUT_WIDTH_PERMILLE`, `min_w`, and `max_w`. All other columns fit
/// their widest cell, and any column with `LAYOUT_EXPAND_W` on any cell also takes a share of remaining width using the
/// width weight of the first such cell. Expanding text inside a cell asks for its content width, while text inputs ask
/// for none.
///
/// When columns overflow, expanding columns shrink down to their widest word and fitting columns shrink in proportion
/// to the slack between their widest cell and widest word. A table without `width` or `max_w` does not shrink below
/// that minimum (except as an expanding child of a row), causing an enclosing `LAYOUT_SCROLL_X` container to scroll.
///
/// Each row is as wide as the table or its columns, whichever is wider, and each cell fills its column. Columns use
/// full-size font widths when a cell follows a fluid track.
///
/// Pass 0 rejects `CONTAINER_TABLE` on a leaf element and `EXT_VIRTUAL_LIST` on a table. It also rejects `EXT_CQ_LERP`
/// on a table or row, and `CQ_LERP_WIDTH` or `LAYOUT_OPTIONAL` on a cell.
pub const CONTAINER_TABLE: u32 = 7;
/// Bit shift of the 2-bit main-axis alignment field in `layout_flags` of `UiElement`.
pub const MAIN_ALIGN_SHIFT: u32 = 4;
/// Bit mask covering the 2-bit main-axis alignment field in `layout_flags` of `UiElement`.
pub const MAIN_ALIGN_MASK: u32 = 3 << MAIN_ALIGN_SHIFT;
/// Scrolls the children of the container vertically inside its box, the root included, with the wheel, the keys, the
/// overlay scrollbar and the focus. A container other than the root needs an `id` other than 0 and `DISABLED_ID` that no
/// other scroll container of the frame has, and a leaf with it fails Pass 0.
pub const LAYOUT_SCROLL_Y: u32 = 1 << 6;
/// Scrolls the children of the container horizontally inside its box, the root included, with the wheel, Shift with the
/// wheel, the arrow keys, the overlay scrollbar and the focus. A container other than the root needs an `id` other than 0
/// and `DISABLED_ID` that no other scroll container of the frame has, and a leaf with it fails Pass 0. A direct flow
/// paragraph child keeps its longest line width without wrapping (see `CONTAINER_PARAGRAPH`).
pub const LAYOUT_SCROLL_X: u32 = 1 << 7;
// @PERF The cross alignment shares its byte with the placement. Pass 0 checks one field with a highest value per byte
// with one `vpmaxub`, and a second one per byte made Pass 0 of the dashboard 6 % slower. The cross alignment is that
// field, and Pass 0 reads from its highest value whether a row of the frame aligns on the baseline. The placement is
// numbered by bits with no order between its values, so it needs no highest value. Bit 10 takes an element out of the
// flow and bits 11 and 12 are the sticky axes, and no sticky value sets bit 10, so the Host tells an overlay by one bit.
// `ALIGN_CENTER` and `PLACEMENT_OVERLAY` both sit below bit 11, so a guest sets them with one `ori`, and at bit 11 the
// dashboard ran one instruction more for each card
/// Bit shift of the 2-bit cross-axis alignment field in `layout_flags` of `UiElement`.
pub const CROSS_ALIGN_SHIFT: u32 = 8;
/// Bit mask covering the 2-bit cross-axis alignment field in `layout_flags` of `UiElement`.
pub const CROSS_ALIGN_MASK: u32 = 3 << CROSS_ALIGN_SHIFT;
/// Aligns children to the start edge of the axis (value `0` for main or cross alignment).
pub const ALIGN_START: u32 = 0;
/// Centers children along the axis (value `1` for main or cross alignment).
pub const ALIGN_CENTER: u32 = 1;
/// Aligns children to the end edge of the axis (value `2` for main or cross alignment).
pub const ALIGN_END: u32 = 2;
/// Distributes leftover main-axis space evenly between children (value `3` for main alignment).
pub const ALIGN_SPACE_BETWEEN: u32 = 3;
/// Aligns children on their first text baseline across a row or across each line of a wrapping row, column grid
/// (`CONTAINER_WRAP_COLUMNS`), or stack (`CONTAINER_WRAP_STACK`). Columns ignore it and align at the start.
pub const ALIGN_BASELINE: u32 = 3;
/// Bit shift of the 3-bit placement field in `layout_flags` of `UiElement`.
pub const PLACEMENT_SHIFT: u32 = 10;
/// Element placement mode. Bit 0 takes the element out of flow, and bits 1 and 2 mark sticky positioning on y and x.
/// Value 3 is invalid, and Pass 0 rejects it as well as any sticky element combined with `ANCHOR_CENTER_*`.
/// `PLACEMENT_TOP_LAYER` (5) and `PLACEMENT_TOP_LAYER_HOVER` (7) combine bit 0 with the sticky-x bit, so Hosts must
/// check sticky bits together with bit 0.
pub const PLACEMENT_MASK: u32 = 7 << PLACEMENT_SHIFT;
/// Participates in normal parent container flow (placement value `0`).
pub const PLACEMENT_FLOW: u32 = 0;
/// Positions the element out of flow relative to its parent inner box using `ANCHOR_*` bits and `EXT_OFFSET`.
pub const PLACEMENT_OVERLAY: u32 = 1;
/// Keeps the element in the flow and holds it against the top edge of the content box of the nearest ancestor that
/// scrolls on y, the root when none does, as sticky positioning does in CSS. It stays inside the content box of its
/// parent, which is the whole scrolled content when the parent is that ancestor. With `ANCHOR_BLOCK_END` it holds against
/// the bottom edge. The `y` of an `EXT_OFFSET` block sets its distance from that edge, in pixels or in thousandths of the
/// height of that content box. The element with its children draws after the flow siblings written before the next
/// overlay sibling, and after all of them when no overlay sibling follows it.
pub const PLACEMENT_STICKY_Y: u32 = 2;
/// Keeps the element in the flow and holds it against the left edge of the content box of the nearest ancestor that
/// scrolls on x, the root when none does, as sticky positioning does in CSS. It stays inside the content box of its
/// parent, which is the whole scrolled content when the parent is that ancestor. With `ANCHOR_INLINE_END` it holds against
/// the right edge. The `x` of an `EXT_OFFSET` block sets its distance from that edge, in pixels or in thousandths of the
/// width of that content box. The element with its children draws after the flow siblings written before the next
/// overlay sibling, and after all of them when no overlay sibling follows it.
pub const PLACEMENT_STICKY_X: u32 = 4;
/// Sticks on both axes, each to the nearest ancestor that scrolls on it, as `PLACEMENT_STICKY_Y` and `PLACEMENT_STICKY_X`
/// do.
pub const PLACEMENT_STICKY_XY: u32 = 6;
/// Places the element in the top layer, anchored outside its parent's border box on the `LAYER_SIDE_MASK` side with
/// `LAYER_ALIGN_MASK` alignment. The Host clips top layers only to the View and paints and hit-tests them (with their
/// subtrees) after all non-top-layer elements, in frame order.
///
/// If the requested side overflows the View (inset by a 4 logical pixel margin), it flips to the opposite side if that
/// side fits, or picks whichever side has more room. The box then shifts along the anchor edge to stay inside the View
/// and clamps to the remaining space if still too large (scrollable top layers scroll the overflow). Without an explicit
/// width, it shrinks to content width up to the inset View width. `LAYOUT_EXPAND_W` and `LAYOUT_EXPAND_H` match the
/// anchor's border box size, except on an inline run or group inside a paragraph where `LAYOUT_EXPAND_W` matches the
/// paragraph's content box width. `EXT_OFFSET` shifts the box in `x` and `y`, negating the axis perpendicular to the anchor
/// edge when flipped. Top layers hide automatically when their anchor scrolls out of view.
///
/// Requires an `id` other than 0 and `DISABLED_ID`, reported in `EVENT_DISMISSED` on an outside press or `Esc`. It takes
/// the pointer by its placement, with or without `A11Y_TAKES_POINTER`, hiding elements painted beneath it from the pointer.
/// Pass 0 rejects `PLACEMENT_TOP_LAYER` on the root.
pub const PLACEMENT_TOP_LAYER: u32 = 5;
/// Places a tooltip in the top layer 4 logical pixels from its anchor, matching `PLACEMENT_TOP_LAYER` positioning. The
/// Host displays it automatically after hovering or keyboard-focusing the anchor, with zero guest `render()` calls. It
/// does not need an `id`, and presses pass through its parts that do not take the pointer.
pub const PLACEMENT_TOP_LAYER_HOVER: u32 = 7;
/// Keeps a container with `LAYOUT_SCROLL_Y` at the bottom of its content while the content grows, as a chat does. The
/// container opens at its bottom. A user scroll up lets it go, and a scroll back to the bottom, End or the thumb dragged to
/// the bottom keeps it there again. An element with it and no `LAYOUT_SCROLL_Y` fails Pass 0.
pub const LAYOUT_STICK_TO_BOTTOM: u32 = 1 << 13;
/// Grows the element width to consume free horizontal space in its parent container.
pub const LAYOUT_EXPAND_W: u32 = 1 << 14;
/// Grows the element height to consume free vertical space in its parent container.
pub const LAYOUT_EXPAND_H: u32 = 1 << 15;
/// Reads `width` as thousandths (`0..=1000`) of the inner width of the parent, and a value above 1000 counts as 1000.
pub const LAYOUT_WIDTH_PERMILLE: u32 = 1 << 16;
/// Held for `height` in thousandths (`0..=1000`) of the parent inner height. Pass 0 of this version refuses it.
pub const LAYOUT_HEIGHT_PERMILLE: u32 = 1 << 17;
/// Anchors an overlay to its parent's inline-end inner edge (right edge in LTR text).
/// The four `ANCHOR_*` bits position overlays and sticky elements, while `LAYER_*` shares these bits for top layers.
pub const ANCHOR_INLINE_END: u32 = 1 << 18;
/// Anchors an overlay to its parent's block-end inner edge (bottom edge).
pub const ANCHOR_BLOCK_END: u32 = 1 << 19;
/// Centers an overlay along its parent inline axis.
pub const ANCHOR_CENTER_INLINE: u32 = 1 << 20;
/// Centers an overlay along its parent block axis.
pub const ANCHOR_CENTER_BLOCK: u32 = 1 << 21;
/// Anchor side for a top layer. Flipping the low bit (`^ (1 << 18)`) produces the opposite side.
pub const LAYER_SIDE_MASK: u32 = 3 << 18;
/// Below the anchor.
pub const LAYER_SIDE_BLOCK_END: u32 = 0;
/// Above the anchor.
pub const LAYER_SIDE_BLOCK_START: u32 = 1 << 18;
/// After the anchor along the inline axis (right in LTR text).
pub const LAYER_SIDE_INLINE_END: u32 = 2 << 18;
/// Before the anchor along the inline axis (left in LTR text).
pub const LAYER_SIDE_INLINE_START: u32 = 3 << 18;
/// Alignment of a top layer along its anchor edge.
pub const LAYER_ALIGN_MASK: u32 = 3 << 20;
/// Aligns the top layer's start edge with the anchor's start edge.
pub const LAYER_ALIGN_START: u32 = 0;
/// Centers the top layer along its anchor edge.
pub const LAYER_ALIGN_CENTER: u32 = 1 << 20;
/// Aligns the top layer's end edge with the anchor's end edge.
pub const LAYER_ALIGN_END: u32 = 2 << 20;
/// Places the top layer over the anchor's border box from its start corner with no View margin (used for modal
/// backdrops over the root). Pass 0 rejects it when combined with any side other than `LAYER_SIDE_BLOCK_END`, apart
/// from `LAYER_AT_CONTEXT_POINT`.
pub const LAYER_ALIGN_INSIDE: u32 = 3 << 20;
/// Places a `PLACEMENT_TOP_LAYER` at the point where the Host opened the context menu of the View, below and after that
/// point, flipped and clamped inside the View under any parent. The Host hides the layer while the View has no open
/// context menu. Pass 0 rejects it on `PLACEMENT_TOP_LAYER_HOVER`.
pub const LAYER_AT_CONTEXT_POINT: u32 = LAYER_ALIGN_INSIDE | LAYER_SIDE_BLOCK_START;
/// Bit shift of the 2-bit layout watch mode in `layout_flags` of `UiElement`.
pub const WATCH_SHIFT: u32 = 22;
/// Bit mask covering the 2-bit layout watch mode in `layout_flags` of `UiElement`.
pub const WATCH_MASK: u32 = 3 << WATCH_SHIFT;
/// Disables `WatchEntry` reporting for this element (watch value `0`).
pub const WATCH_NONE: u32 = 0;
/// Hands the guest the `WatchEntry` of the element in every frame, and runs `render()` when its `width`, `height`,
/// `dev_inner_width`, `dev_inner_height` or `WATCH_FLAG_VISIBLE` changes or the element first gets one. The id of the
/// element is unique in the frame and neither 0 nor `DISABLED_ID`.
pub const WATCH_SIZE_AND_VISIBILITY: u32 = 1;
/// Like `WATCH_SIZE_AND_VISIBILITY`, and also runs `render()` when the scroll, the content size, the anchor or
/// `rendered_height` changes.
pub const WATCH_SCROLL: u32 = 2;
/// Bit shift of the 2-bit leaf kind field in `layout_flags` of `UiElement`.
pub const LEAF_KIND_SHIFT: u32 = 24;
/// Bit mask covering the 2-bit leaf kind field in `layout_flags` of `UiElement`.
pub const LEAF_KIND_MASK: u32 = 3 << LEAF_KIND_SHIFT;
/// Ordinary container or text leaf element (leaf kind value `0`).
pub const LEAF_BOX: u32 = 0;
/// Marks a text input. In a guest frame `text_offset` points at a 4-byte aligned `u32` length followed by
/// `text_len` bytes in `.data + .bss` or the heap, so `text_len` is the capacity.
/// Pass 0 copies the first `len` bytes and drops `\n` and `\r` from a field without `LAYOUT_TEXT_WRAP`, and `text_len`
/// becomes the length it kept. A text input takes the pointer by its leaf kind, with or without `A11Y_TAKES_POINTER`,
/// and the Host draws the caret and the selection of the field with focus. Its id is other than 0 and unique in the
/// frame, apart from `DISABLED_ID`, which any number of disabled text inputs share.
pub const LEAF_TEXT_INPUT: u32 = 1;
/// Marks a picture. With source 0 and a non-zero width and height in word 0 of its `EXT_IMAGE` block, `text_offset`
/// and `text_len` reference a buffer of premultiplied `[R, G, B, A]` pixels in guest memory, as `Ui::pixels` writes
/// it (a word 0 with only one side 0 fails Pass 0). Without an `EXT_IMAGE` block, or with source 0 and word 0 at 0,
/// they point at the bytes of a PNG, JPEG, or WebP file, as `Ui::image_bytes` writes it, and the Host reads the
/// picture size from the file header. With source `IMAGE_SOURCE_PATH`, they point at the UTF-8 path of such a file on
/// the View's origin, as `Ui::image_path` and `Ui::image_path_sized` write it, and the Host fetches the file. A file
/// the Host cannot read or fetch draws the broken image (`bg_color` in the box with a natural size of 0 by 0). The
/// `EXT_IMAGE` block also holds the fit mode, sampler, source, and opacity. The Host draws the picture over `bg_color`
/// with SDF rounded corners and border.
pub const LEAF_PIXELS: u32 = 2;
/// Wraps element text across multiple lines at its content width (and enables multiline editing in `LEAF_TEXT_INPUT`).
/// Spaces at a break, and those that do not fit at the end of a line, do not take up width.
pub const LAYOUT_TEXT_WRAP: u32 = 1 << 26;
/// Excludes the element text from user pointer text selection and copy.
pub const LAYOUT_NO_SELECT: u32 = 1 << 27;
/// Allows a `CONTAINER_ROW` or `CONTAINER_WRAP_STACK` that overflows at preferred widths to hide this element and its
/// subtree, together with every other optional element that frees row width, before shrinking remaining children or
/// stacking. An optional element nested inside a column whose width is determined by a wider sibling hides only when the
/// row still overflows at minimum widths. Pass 0 rejects this flag on the root, on out-of-flow or sticky elements, with
/// `LAYOUT_EXPAND_W` or `LAYOUT_WIDTH_PERMILLE`, and on virtual lists.
pub const LAYOUT_OPTIONAL: u32 = 1 << 28;
/// Hides the overlay scrollbars on a scroll container (useful for tab strips, carousels, or custom scrollbars). The
/// container remains scrollable via wheel, keyboard, and focus.
pub const LAYOUT_HIDE_SCROLLBAR: u32 = 1 << 29;
/// Host-internal flag set on elements whose ext record includes `EXT_VIRTUAL_LIST`. Pass 0 rejects guest frames with
/// this bit set.
pub const LAYOUT_HOST_VIRTUAL: u32 = 1 << 30;
/// Host-internal flag set on `LEAF_PIXELS` elements, elements with an `EXT_SIZING` block, and top layers. Pass 0 rejects
/// guest frames with this bit set.
pub const LAYOUT_HOST_SIZED: u32 = 1 << 31;
/// The low 10 bits of `UiElement::font_size`, the size of the font in pixels from 1 to 1023.
pub const FONT_PX_MASK: u16 = 0x03FF;
/// Default font size in logical pixels used when the low 10 bits of `UiElement::font_size` are 0.
pub const DEFAULT_FONT_PX: u16 = 14;
/// Draws the text of an element bold.
pub const FONT_BOLD: u16 = 1 << 10;
/// Draws the text of an element italic.
pub const FONT_ITALIC: u16 = 1 << 11;
/// Draws the text of an element in the monospace font, where every character has the same advance. A tab has four of them
/// and a `\r` none.
pub const FONT_MONO: u16 = 1 << 12;
/// Draws a line under every line of the text of an element, in its `text_color`.
pub const FONT_UNDERLINE: u16 = 1 << 13;
/// Draws a line through every line of the text of an element, in its `text_color`.
pub const FONT_STRIKETHROUGH: u16 = 1 << 14;
/// Keeps the text of an element inside its inner box. A line wider than the box ends with `…` after the last character
/// that leaves room for it. When the lines outnumber what the inner height holds, the Host draws the lines that fit, and
/// the last of them ends with `…` when more text follows. A wrapped text grows to all its lines unless `height` or a
/// `max_h` bounds it. A text input draws `…` only while it lacks the focus.
pub const FONT_ELLIPSIS: u16 = 1 << 15;
/// Default semantic role for generic containers and plain text (`0`).
pub const ROLE_NONE: u8 = 0;
/// Clickable action button role (`1`), eligible for keyboard focus and activation.
pub const ROLE_BUTTON: u8 = 1;
/// Navigational hyperlink role (`2`), eligible for keyboard focus and activation.
pub const ROLE_LINK: u8 = 2;
/// Editable text field role (`3`), paired with `LEAF_TEXT_INPUT`.
pub const ROLE_TEXT_INPUT: u8 = 3;
/// Checkable boolean control role (`4`), reporting checked state via `A11Y_TOGGLED`.
pub const ROLE_CHECKBOX: u8 = 4;
/// On/off toggle switch role (`5`), reporting active state via `A11Y_TOGGLED`.
pub const ROLE_SWITCH: u8 = 5;
/// Tab selector role (`6`), reporting active tab via `A11Y_SELECTED`.
pub const ROLE_TAB: u8 = 6;
/// Section heading role (`7`), paired with a heading level `1..=6` in `dir_level_side`.
pub const ROLE_HEADING: u8 = 7;
/// Dialog container role (`8`), optionally marked modal via `A11Y_MODAL`.
pub const ROLE_DIALOG: u8 = 8;
/// Top-level banner or status strip role (`9`).
pub const ROLE_BANNER: u8 = 9;
/// Progress indicator role (`10`).
pub const ROLE_PROGRESS: u8 = 10;
/// Graphic or picture role (`11`).
pub const ROLE_IMAGE: u8 = 11;
/// Mutually exclusive radio option role (`12`), reporting its selected state via `A11Y_TOGGLED`.
pub const ROLE_RADIO: u8 = 12;
/// Container grouping related `ROLE_RADIO` options (`13`).
pub const ROLE_RADIO_GROUP: u8 = 13;
/// Continuous or stepped range slider role (`14`).
pub const ROLE_SLIDER: u8 = 14;
/// A list of commands in a top layer. `ArrowUp`, `ArrowDown`, `Home`, and `End` move focus across its `ROLE_MENU_ITEM`
/// elements.
pub const ROLE_MENU: u8 = 15;
/// Command item inside a `ROLE_MENU` top layer (`16`).
pub const ROLE_MENU_ITEM: u8 = 16;
/// A list of choices in a top layer. `ArrowUp`, `ArrowDown`, `Home`, and `End` move focus across its `ROLE_OPTION`
/// elements.
pub const ROLE_LISTBOX: u8 = 17;
/// An option inside a `ROLE_LISTBOX`, marked with `A11Y_SELECTED` when active.
pub const ROLE_OPTION: u8 = 18;
/// Advisory tooltip role (`19`), paired with `PLACEMENT_TOP_LAYER_HOVER`.
pub const ROLE_TOOLTIP: u8 = 19;
/// Table role (`20`), holding `ROLE_HEADER_ROW` and `ROLE_ROW` elements.
pub const ROLE_TABLE: u8 = 20;
/// Table row role (`21`). Each child is a cell.
pub const ROLE_ROW: u8 = 21;
/// Row role (`22`) whose children name the columns of a table.
pub const ROLE_HEADER_ROW: u8 = 22;
/// List role (`23`), holding `ROLE_LIST_ITEM` elements.
pub const ROLE_LIST: u8 = 23;
/// Item of a `ROLE_LIST` (`24`).
pub const ROLE_LIST_ITEM: u8 = 24;
/// Quoted block role (`25`).
pub const ROLE_QUOTE: u8 = 25;
/// Code block or inline code role (`26`).
pub const ROLE_CODE: u8 = 26;
/// Highest valid `ROLE_*` value accepted by Pass 0.
pub const MAX_ROLE: u8 = ROLE_CODE;
/// Low 2-bit mask extracting text direction (`DIR_*`) from `dir_level_side` of `UiElement`.
pub const DIR_MASK: u8 = 0b11;
/// Inherits writing direction from the parent element (`0`).
pub const DIR_INHERIT: u8 = 0;
/// Forces left-to-right writing direction (`1`).
pub const DIR_LTR: u8 = 1;
/// Forces right-to-left writing direction (`2`). Pass 0 of this version refuses it.
pub const DIR_RTL: u8 = 2;
/// Derives writing direction from the element text content (`3`). This version lays it out left to right.
pub const DIR_AUTO: u8 = 3;
/// Shift of the three bits of the heading level in `UiElement::dir_level_side`, 0 for none and 1 to 6 for the levels.
pub const HEADING_LEVEL_SHIFT: u8 = 2;
/// Bit mask covering the 3-bit heading level (`0..=6`) in `dir_level_side` of `UiElement`.
pub const HEADING_LEVEL_MASK: u8 = 0b111 << HEADING_LEVEL_SHIFT;
/// Highest heading level allowed in `dir_level_side` (matches HTML `h1` through `h6`).
pub const MAX_HEADING_LEVEL: u8 = 6;
/// Bit mask covering the 2-bit physical side (`ALIGN_SIDE_*`) in `UiElement::dir_level_side`. When set, it overrides
/// horizontal alignment (the main axis of every container mode except `CONTAINER_COL` and `CONTAINER_TABLE`) for the
/// element's children and text lines in every writing direction, leaving vertical alignment unchanged.
pub const ALIGN_SIDE_MASK: u8 = 0b11 << 5;
/// Aligns to the left (`1` in the side field).
pub const ALIGN_SIDE_LEFT: u8 = 1 << 5;
/// Aligns to the right (`2` in the side field).
pub const ALIGN_SIDE_RIGHT: u8 = 2 << 5;
/// Centers horizontally (`3` in the side field).
pub const ALIGN_SIDE_CENTER: u8 = 3 << 5;
/// Reserved bit 7 of `UiElement::dir_level_side`, which must be `0` in every element.
pub const DIR_LEVEL_SIDE_RESERVED_BITS: u8 = 1 << 7;
/// Marks the control as disabled in accessibility metadata (`1 << 0`).
pub const A11Y_DISABLED: u16 = 1 << 0;
/// Marks a checkbox, switch, radio button, or toggle button as checked, selected, or pressed (`1 << 1`).
pub const A11Y_TOGGLED: u16 = 1 << 1;
/// Marks a tab or listbox option as selected, or a link as the current page like `aria-current="page"` (`1 << 2`).
pub const A11Y_SELECTED: u16 = 1 << 2;
/// Marks a disclosure, dropdown trigger, or collapsible section with `A11Y_EXPANDABLE` as expanded (`1 << 3`).
pub const A11Y_EXPANDED: u16 = 1 << 3;
/// Marks an input or form control as failing validation (`1 << 4`).
pub const A11Y_INVALID: u16 = 1 << 4;
/// Makes a text input read only (`1 << 5`). It takes the focus, the selection and the copy, while typing, paste, cut,
/// delete, undo and the IME leave its text as it is, and Enter submits it. Other elements ignore it.
pub const A11Y_READ_ONLY: u16 = 1 << 5;
/// Masks a single-line text input as a password: renders `•` per character, blocks copy, cut, and IME access, and moves
/// or selects across the value as one word. Pass 0 rejects this flag on a `LAYOUT_TEXT_WRAP` text input. Other elements
/// ignore it.
pub const A11Y_PASSWORD: u16 = 1 << 6;
/// Marks a top-layer dialog as modal, trapping keyboard focus and blocking underlying interaction (`1 << 7`). The
/// element takes the pointer without `A11Y_TAKES_POINTER`, and a press on the top layer around it dismisses that layer.
pub const A11Y_MODAL: u16 = 1 << 7;
/// Marks a region whose text updates announce dynamically to assistive technology (`1 << 8`). The Host of this version
/// exposes no accessibility tree.
pub const A11Y_LIVE: u16 = 1 << 8;
/// Marks a container or control as busy loading or updating (`1 << 9`).
pub const A11Y_BUSY: u16 = 1 << 9;
/// Shows the full text in a Host tooltip whenever `FONT_ELLIPSIS` truncates it with `…`, and shows nothing while the
/// text fits.
pub const A11Y_TOOLTIP_WHEN_CUT: u16 = 1 << 10;
/// Marks the element as a target of the pointer (`1 << 11`). It takes hover and presses and hides the elements painted
/// beneath it from the pointer, with or without an `id`. `LEAF_TEXT_INPUT`, `PLACEMENT_TOP_LAYER` and
/// `A11Y_MODAL` take the pointer without this bit.
pub const A11Y_TAKES_POINTER: u16 = 1 << 11;
/// Marks a control that shows and hides another part of the page (`1 << 12`), open with `A11Y_EXPANDED` and closed
/// without it.
pub const A11Y_EXPANDABLE: u16 = 1 << 12;
/// Marks the element as the target of a right press, of the `Menu` key and of `Shift+F10` on it or on an element inside
/// it (`1 << 13`). The Host hands its `id` to the guest and opens its context menu. With an `id` of 0 the element keeps
/// the right press from a declared ancestor. A text input without this bit stops the walk.
pub const A11Y_TAKES_RIGHT_CLICK: u16 = 1 << 13;
/// Keeps the whole text of a text input selected at the press that gives it the focus (`1 << 14`), as a focus by
/// `Tab` does. That press places no caret and starts no drag, and the next press places the caret.
pub const A11Y_SELECTS_ON_FOCUS: u16 = 1 << 14;
/// The `A11Y_*` bits, and every other bit of `UiElement::a11y_flags` is 0.
pub const A11Y_KNOWN_BITS: u16 = (1 << 15) - 1;
/// The most `u32` words an ext table at `FrameContext::ext_offset` holds, which is also the largest
/// `UiElement::ext_index`.
pub const MAX_EXT_WORDS: u32 = MAX_FRAME_ARENA_BYTES / 4;
/// Set in the mask word of an ext record when a 4-word hover paint block follows the mask. The paint lights when the
/// element takes the pointer and is hovered, or when the nearest ancestor that takes the pointer is hovered.
pub const EXT_HOVER_PAINT: u32 = 1 << 0;
/// Set in the mask word of an ext record when a 4-word pressed paint block follows, after the hover block when both are
/// present. It lights over the hover paint while its hovered pointer target has an `id` other than 0 and is pressed.
pub const EXT_ACTIVE_PAINT: u32 = 1 << 1;
/// Shift of the six field bits of the hover block in the mask word.
pub const EXT_HOVER_FIELDS_SHIFT: u32 = 2;
/// Shift of the six field bits of the active block in the mask word.
pub const EXT_ACTIVE_FIELDS_SHIFT: u32 = 8;
/// Field bit of a paint block whose word 0 replaces `bg_color`.
pub const EXT_PAINT_BG: u32 = 1 << 0;
/// Field bit of a paint block whose word 1 replaces `border_color`.
pub const EXT_PAINT_BORDER_COLOR: u32 = 1 << 1;
/// Field bit of a paint block whose word 2 replaces `text_color`.
pub const EXT_PAINT_TEXT_COLOR: u32 = 1 << 2;
/// Field bit of a paint block whose bits 0 to 15 of word 3 replace `corner_radius`. Word 3 holds bytes 52 to 56 of
/// `UiElement` as a little endian `u32`.
pub const EXT_PAINT_RADIUS: u32 = 1 << 3;
/// Field bit of a paint block whose bits 16 to 23 of word 3 replace `border_width`.
pub const EXT_PAINT_BORDER_WIDTH: u32 = 1 << 4;
/// Field bit of a paint block whose bits 24 to 31 of word 3 replace `shadow_blur`.
pub const EXT_PAINT_SHADOW: u32 = 1 << 5;
/// Marks a 4-word sizing block after any paint blocks:
/// - word 0: `min_w | (max_w << 16)`
/// - word 1: `min_h | (max_h << 16)`
/// - word 2: `(line_gap + 1)` in bits 0..16, width grow weight at `EXT_SIZING_W_WEIGHT_SHIFT`, and height grow weight at
///   `EXT_SIZING_H_WEIGHT_SHIFT`
/// - word 3: `view_w | (view_h << 16)`
///
/// A bound of 0 means unset, and a low half of 0 in word 2 leaves line gap equal to `UiElement::gap`. Bounds and line
/// gap are in logical pixels, capped at 65,535 device pixels by the Host.
///
/// Grow weights determine how expanding children split free width (in a row, wrapping row, or stack) or free height (in
/// a column), with a weight byte of 0 treated as 1. Pass 0 rejects a non-zero width weight without `LAYOUT_EXPAND_W` and
/// a non-zero height weight without `LAYOUT_EXPAND_H`. When `LAYOUT_WIDTH_PERMILLE` is also set, the percentage width
/// wins and the width weight is ignored.
///
/// `view_w` and `view_h` size the element in thousandths of the View's width and height (up to `MAX_VIEW_PERMILLE`,
/// 0 = unset), at least 1 device pixel, updating on View resize without waking the guest. An explicit `width` (pixels or
/// `LAYOUT_WIDTH_PERMILLE`) overrides `view_w`, and an explicit `height` overrides `view_h`. Values above
/// `MAX_VIEW_PERMILLE`, or `view_h` on an `EXT_VIRTUAL_LIST`, fail Pass 0.
pub const EXT_SIZING: u32 = 1 << 14;
/// Set in the mask word of an ext record when a block of 6 words with the lengths of the element at the floor of a track
/// follows the sizing block. Word 0 is `padding[0] | padding[1] << 16`, word 1 `padding[2] | padding[3] << 16`, word 2
/// `gap | font_px << 16`, word 3 `radius | blur << 16 | flags << 24`, word 4 `width | height << 16`, and word 5 the name of
/// the track in its low 8 bits with the high 24 bits zero. The lengths are logical pixels.
///
/// The Host gives each length whose `CQ_LERP_*` flag is set `floor + (written - floor) * t`, with `t` the progress of the
/// nearest `EXT_CQ_TRACK` above the element whose name is the name of the block, and any track for the name 0. An element
/// with no such track keeps the lengths it wrote, and so does a width or a height the element does not set in pixels. A
/// block with no flag of a length, with a high bit in word 5, with `CQ_LERP_FONT_SIZE` and a font of 0 or past
/// `FONT_PX_MASK`, or with `CQ_LERP_WIDTH` or `CQ_LERP_HEIGHT` and a size of 0 fails Pass 0.
pub const EXT_CQ_LERP: u32 = 1 << 15;
/// The flag of an `EXT_CQ_LERP` block that takes `t` along a straight line between the floor and the ceil of its track,
/// where without it `t` follows a smoothstep.
pub const CQ_LERP_LINEAR: u8 = 1;
/// The flag of an `EXT_CQ_LERP` block whose four paddings follow the track.
pub const CQ_LERP_PADDING: u8 = 1 << 1;
/// The flag of an `EXT_CQ_LERP` block whose gap follows the track.
pub const CQ_LERP_GAP: u8 = 1 << 2;
/// The flag of an `EXT_CQ_LERP` block whose font size in pixels follows the track.
pub const CQ_LERP_FONT_SIZE: u8 = 1 << 3;
/// The flag of an `EXT_CQ_LERP` block whose corner radius follows the track.
pub const CQ_LERP_RADIUS: u8 = 1 << 4;
/// The flag of an `EXT_CQ_LERP` block whose shadow blur follows the track.
pub const CQ_LERP_SHADOW: u8 = 1 << 5;
/// The flag of an `EXT_CQ_LERP` block whose width in pixels follows the track.
pub const CQ_LERP_WIDTH: u8 = 1 << 6;
/// The flag of an `EXT_CQ_LERP` block whose height in pixels follows the track.
pub const CQ_LERP_HEIGHT: u8 = 1 << 7;
/// The flags of an `EXT_CQ_LERP` block that name a length.
pub const CQ_LERP_LENGTH_FLAGS: u8 = CQ_LERP_PADDING
    | CQ_LERP_GAP
    | CQ_LERP_FONT_SIZE
    | CQ_LERP_RADIUS
    | CQ_LERP_SHADOW
    | CQ_LERP_WIDTH
    | CQ_LERP_HEIGHT;
/// The bit of word 3 of an `EXT_CQ_LERP` block where its flags start.
pub const CQ_LERP_FLAGS_SHIFT: u32 = 24;
/// Marks a 2-word `i32` offset block (`x`, `y`) after any `EXT_CQ_LERP` block. Offsets shift overlays from their
/// anchor, shift top layers from their anchor side, inset sticky elements from the edge they stick to, and shift
/// normal-flow children (and their subtrees) without moving siblings or scroll bounds. Pass 0 rejects `EXT_OFFSET` on
/// the root element. Values are in logical pixels (up to `±MAX_OFFSET_PX`), or in thousandths (up to
/// `±MAX_OFFSET_PERMILLE`) when `EXT_OFFSET_X_PERMILLE` or `EXT_OFFSET_Y_PERMILLE` is set. Ext-record deduplication
/// skips records that contain an offset block.
pub const EXT_OFFSET: u32 = 1 << 16;
/// Set in the mask word of an ext record when a track block of 2 words follows the offset block, word 0
/// `floor | ceil << 16` in logical pixels and word 1 the name of the track in its low 8 bits with the high 24 bits zero,
/// where 0 is no name. The progress `t` of the track is 0 up to an inner width of `floor`, 1 from `ceil` on, and goes from
/// 0 to 1 between the two. A block with `floor >= ceil` or a high bit in word 1 fails Pass 0.
pub const EXT_CQ_TRACK: u32 = 1 << 17;
/// Set in the mask word of the ext record of a column inside a scroll container that holds only the rows near the view,
/// when a block of 2 `u32` words follows the track block. Word 0 `above_h` is the estimated height of the rows above the
/// first written row and word 1 `below_h` the estimated height of the rows below the last written row, in logical pixels up
/// to `MAX_VIRTUAL_PX` each, and 0 where that end of the list is written. The view of the list is the scrollport of its
/// nearest ancestor with `LAYOUT_SCROLL_Y`. The Host makes the column `above_h + written + below_h` tall, places the
/// written rows `above_h` below its top inside its padding, and with `WATCH_SCROLL` wakes the guest only when the view
/// comes within half a view height of an end of the written rows that is no end of the list. The block fails Pass 0 on the
/// root, on an element that is no column, scrolls, is a leaf or has text, and on a main alignment other than start. It
/// fails as well with a height the guest sets, as `height`, `LAYOUT_EXPAND_H`, `LAYOUT_HEIGHT_PERMILLE`, or `min_h`, `max_h`
/// or `view_h` of a sizing block.
pub const EXT_VIRTUAL_LIST: u32 = 1 << 18;
/// Set in the mask word of the ext record of a `LEAF_PIXELS` element when an image block of 4 words follows the virtual
/// block. Word 0 is `src_w | src_h << 16`, the width and the height of the pixels, which are the logical size of the
/// picture, and 0 for the bytes of an encoded file. For a path, word 0 holds an optional initial logical size used
/// while the file is loading, or 0 when omitted. Word 1 holds an `IMAGE_FIT_*` value in bits 0 to 2, `IMAGE_PIXELATED`,
/// the source in `IMAGE_SOURCE_MASK` and the transparency `255 - opacity` from `IMAGE_TRANSPARENCY_SHIFT`, with every
/// other bit 0. A source of 0 reads the slice of the element as pixels or as the bytes of a file, and
/// `IMAGE_SOURCE_PATH` reads it as a path. Word 2 is the guest address and word 3 is the byte length of the `alt`
/// description for assistive technology (`0` means none). Pass 0 checks that it lies in readable memory and is valid
/// UTF-8, though this version does not expose it yet. With one of `width` and `height` set and the other 0, the other
/// follows the aspect of the picture. A fit past `IMAGE_FIT_NONE`, a source of 2 or 3, a word 0 with one side 0 and
/// the other non-zero, another bit in word 1, and the block on an element that is not a `LEAF_PIXELS` fail Pass 0.
pub const EXT_IMAGE: u32 = 1 << 19;
/// Scales the picture to the largest size of its aspect inside the content box, as the `contain` of CSS `object-fit`
/// does. A word 1 of 0 draws it this way, linear and opaque.
pub const IMAGE_FIT_CONTAIN: u32 = 0;
/// Scales the picture to the smallest size of its aspect that covers the content box and cuts what passes the box, as
/// the `cover` of CSS `object-fit` does.
pub const IMAGE_FIT_COVER: u32 = 1;
/// Stretches the picture over the content box, as the `fill` of CSS `object-fit` does.
pub const IMAGE_FIT_FILL: u32 = 2;
/// Draws the picture at the smaller of `IMAGE_FIT_NONE` and `IMAGE_FIT_CONTAIN`, as the scale down of CSS `object-fit`
/// does.
pub const IMAGE_FIT_SCALE_DOWN: u32 = 3;
/// Draws the picture at its logical size, centered and cut by the box, as the `none` of CSS `object-fit` does.
pub const IMAGE_FIT_NONE: u32 = 4;
/// Low 3-bit mask extracting an `IMAGE_FIT_*` mode from word 1 of an `EXT_IMAGE` block.
pub const IMAGE_FIT_MASK: u32 = 7;
/// Draws each pixel of the screen from the nearest pixel of the picture, where without it the Host filters between them.
pub const IMAGE_PIXELATED: u32 = 1 << 3;
/// Bit shift of the 2-bit source field in word 1 of an `EXT_IMAGE` block.
pub const IMAGE_SOURCE_SHIFT: u32 = 4;
/// Two-bit mask of the source field in word 1 of an `EXT_IMAGE` block.
pub const IMAGE_SOURCE_MASK: u32 = 3 << IMAGE_SOURCE_SHIFT;
/// Image source whose `text_offset` and `text_len` name a UTF-8 path on the View's origin starting with `/`. The Host
/// fetches the file at that path. A path that is empty, exceeds `MAX_ROUTE_BYTES` (4096 bytes), or is not valid UTF-8
/// draws the broken image, while a slice on the call stack or outside the guest's readable sections fails Pass 0.
pub const IMAGE_SOURCE_PATH: u32 = 1;
/// Bit shift of the 8-bit `255 - opacity` byte in word 1 of an `EXT_IMAGE` block.
pub const IMAGE_TRANSPARENCY_SHIFT: u32 = 8;
/// The bits of word 1 of an image block that set how the picture draws, its fit, its sampler and its transparency.
pub const IMAGE_MODE_BITS: u32 = IMAGE_FIT_MASK | IMAGE_PIXELATED | 0xFF << IMAGE_TRANSPARENCY_SHIFT;
/// Set in the mask word of an ext record for a draggable element that takes the pointer. A left press on it starts a guest
/// pointer drag in the Host, keeps page text selection off, locks the element cursor icon until release, and wakes the
/// guest on pointer move, release and cancel.
pub const EXT_DRAG_CAPTURE: u32 = 1 << 20;
/// Shift of the four-bit `CURSOR_*` hint in the mask word of an ext record.
pub const EXT_CURSOR_SHIFT: u32 = 21;
/// Four-bit `CURSOR_*` hint field in the mask word of an ext record.
pub const EXT_CURSOR_MASK: u32 = 0xF << EXT_CURSOR_SHIFT;
/// Defers the cursor shape to an ancestor or to the Host default for the element.
pub const CURSOR_AUTO: u8 = 0;
/// Standard arrow cursor.
pub const CURSOR_DEFAULT: u8 = 1;
/// Pointing hand cursor for interactive controls.
pub const CURSOR_POINTER: u8 = 2;
/// Text I-beam cursor.
pub const CURSOR_TEXT: u8 = 3;
/// Horizontal column resize cursor.
pub const CURSOR_COL_RESIZE: u8 = 4;
/// Vertical row resize cursor.
pub const CURSOR_ROW_RESIZE: u8 = 5;
/// Top-left to bottom-right diagonal resize cursor.
pub const CURSOR_NWSE_RESIZE: u8 = 6;
/// Top-right to bottom-left diagonal resize cursor.
pub const CURSOR_NESW_RESIZE: u8 = 7;
/// Four-way move cursor.
pub const CURSOR_MOVE: u8 = 8;
/// Open hand cursor for grabbable items.
pub const CURSOR_GRAB: u8 = 9;
/// Closed hand cursor while dragging a grabbed item.
pub const CURSOR_GRABBING: u8 = 10;
/// Precision crosshair cursor.
pub const CURSOR_CROSSHAIR: u8 = 11;
/// Action not allowed cursor.
pub const CURSOR_NOT_ALLOWED: u8 = 12;
/// Largest valid `CURSOR_*` value. Higher values fail Pass 0.
pub const MAX_CURSOR: u8 = CURSOR_NOT_ALLOWED;
/// Shift of the `BORDER_*` sides that draw the border of an element in the mask word of an ext record. With no side set the
/// border draws all four.
pub const EXT_BORDER_SIDES_SHIFT: u32 = 25;
/// Four-bit mask selecting drawn `BORDER_*` sides in an ext record mask word.
pub const EXT_BORDER_SIDES_MASK: u32 = 0xF << EXT_BORDER_SIDES_SHIFT;
/// Interprets the `x` offset in thousandths of the parent's inner width (overlays and top layers), the sticky scroll
/// ancestor's content-box width (sticky elements), or the element's own solved width (normal-flow children).
pub const EXT_OFFSET_X_PERMILLE: u32 = 1 << 29;
/// Interprets the `y` offset in thousandths of the parent's inner height (overlays and top layers), the sticky scroll
/// ancestor's content-box height (sticky elements), or the element's own solved height (normal-flow children).
pub const EXT_OFFSET_Y_PERMILLE: u32 = 1 << 30;
/// Set in the mask word of an ext record when a second mask word, `mask2`, follows the blocks the mask word names, and
/// the blocks `mask2` names follow it in the order of their bits. A `mask2` of 0 or with a bit outside `EXT_MORE_BITS`
/// fails Pass 0.
pub const EXT_MORE: u32 = 1 << 31;
/// Set in `mask2` of an ext record when a link block of 2 words follows `mask2`. Word 0 is the guest address of the
/// UTF-8 target, and word 1 holds its length in bytes in bits 0 to 15, with bits 16 to 31 reserved for link flags at 0.
/// An element with the block, `ROLE_LINK`, `A11Y_TAKES_POINTER`, and an `id` other than 0 and `DISABLED_ID` is a link
/// the Host follows. A target outside guest memory or a reserved bit fails Pass 0, and a target that is empty, past
/// `MAX_ROUTE_BYTES` or invalid UTF-8 keeps the View and marks the link invalid.
pub const EXT_LINK: u32 = 1 << 0;
/// Set in `mask2` of an ext record on a scroll container whose offset persists across route changes in the same app,
/// such as a sidebar menu. Carries no block words. Pass 0 rejects it on the root and on elements without
/// `LAYOUT_SCROLL_X` or `LAYOUT_SCROLL_Y`.
pub const EXT_KEEPS_SCROLL: u32 = 1 << 1;
/// Set in `mask2` of an ext record on the label of a control, with a block of 2 words, the low and the high word of the
/// id of the control. A press on the label gives a text input or a slider the focus and presses any other control, as
/// `<label for>` does. A target of 0 fails Pass 0, a target of `DISABLED_ID` does not act, and a target outside the frame
/// leaves the press on the label.
pub const EXT_LABEL_FOR: u32 = 1 << 2;
/// Set in `mask2` of an ext record on a focusable slider with `A11Y_TAKES_POINTER`, with a 2-word block. The Host turns
/// presses, drags, and keys into `EVENT_VALUE_CHANGED`. Presses and drags report the pointer position across the box
/// inside its padding, in thousandths (`0..=1000`). Each 16-bit half holds the target value a key moves to, or
/// `SLIDER_KEY_NONE` (any value above 1000 behaves the same). Word 0 holds `ArrowLeft`/`ArrowDown` in bits 0 to 15 and
/// `ArrowRight`/`ArrowUp` in bits 16 to 31. Word 1 holds `PageDown` in bits 0 to 15 and `PageUp` in bits 16 to 31.
/// `Home` sends `0` and `End` sends `1000`.
pub const EXT_SLIDER: u32 = 1 << 3;
/// Sentinel half-word in an `EXT_SLIDER` block for keys that the slider leaves to the page.
pub const SLIDER_KEY_NONE: u16 = 0xFFFF;
/// Set in `mask2` of an ext record on a focusable `LEAF_PIXELS` element with `A11Y_TAKES_POINTER`, with a 2-word block
/// holding the picker's `0xRRGGBBAA` color and a `COLOR_FIELD_*` part. The Host paints the part inside its padding
/// with a handle twice the left padding wide, and emits `EVENT_VALUE_CHANGED` with the new `0xRRGGBBAA` color under the
/// picker's id (element id minus the part). Pass 0 refuses any other leaf kind, `EXT_IMAGE`, nonzero `text_len`, or an
/// unknown part.
pub const EXT_COLOR_FIELD: u32 = 1 << 4;
/// Saturation-value square part of an `EXT_COLOR_FIELD` (saturation across, value down).
pub const COLOR_FIELD_SQUARE: u32 = 0;
/// Hue strip part of an `EXT_COLOR_FIELD`.
pub const COLOR_FIELD_HUE: u32 = 1;
/// Alpha strip part of an `EXT_COLOR_FIELD`.
pub const COLOR_FIELD_ALPHA: u32 = 2;
/// The bits of `mask2` the Host knows.
pub const EXT_MORE_BITS: u32 = EXT_LINK | EXT_KEEPS_SCROLL | EXT_LABEL_FOR | EXT_SLIDER | EXT_COLOR_FIELD;
/// Draws the top border edge (block start, `1 << 0`), matching `padding` order in `UiElement`.
pub const BORDER_TOP: u8 = 1;
/// Draws the right border edge (inline end in LTR, `1 << 1`).
pub const BORDER_RIGHT: u8 = 1 << 1;
/// Draws the bottom border edge (block end, `1 << 2`).
pub const BORDER_BOTTOM: u8 = 1 << 2;
/// Draws the left border edge (inline start in LTR, `1 << 3`).
pub const BORDER_LEFT: u8 = 1 << 3;
/// Maximum absolute pixel offset allowed in an `EXT_OFFSET` block.
pub const MAX_OFFSET_PX: i32 = 1 << 29;
/// Maximum absolute permille offset allowed in an `EXT_OFFSET` block (10x the reference dimension: parent inner box for
/// overlays and top layers, sticky scroll ancestor content box for sticky elements, or own solved size for flow children).
pub const MAX_OFFSET_PERMILLE: i32 = 10_000;
/// The largest `view_w` and `view_h` of an `EXT_SIZING` block, the whole width or height of the View.
pub const MAX_VIEW_PERMILLE: u16 = 1000;
/// The largest `above_h` and `below_h` of an `EXT_VIRTUAL_LIST` block in logical pixels.
pub const MAX_VIRTUAL_PX: u32 = 1 << 29;
/// The bits of an ext mask word the Host knows, all 32 bits of the word since `EXT_MORE` took bit 31.
pub const EXT_MASK_BITS: u32 = ((1 << 15) - 1)
    | EXT_CQ_LERP
    | EXT_OFFSET
    | EXT_CQ_TRACK
    | EXT_VIRTUAL_LIST
    | EXT_IMAGE
    | EXT_DRAG_CAPTURE
    | EXT_CURSOR_MASK
    | EXT_BORDER_SIDES_MASK
    | EXT_OFFSET_X_PERMILLE
    | EXT_OFFSET_Y_PERMILLE
    | EXT_MORE;
/// The words of one paint block of an ext record.
pub const EXT_PAINT_BLOCK_WORDS: usize = 4;
/// Word count (`u32`) of an `EXT_SIZING` block in an ext record.
pub const EXT_SIZING_BLOCK_WORDS: usize = 4;
/// Bit shift of the 8-bit width grow weight in word 2 of an `EXT_SIZING` block.
pub const EXT_SIZING_W_WEIGHT_SHIFT: u32 = 16;
/// Bit shift of the 8-bit height grow weight in word 2 of an `EXT_SIZING` block.
pub const EXT_SIZING_H_WEIGHT_SHIFT: u32 = 24;
/// Word count (`u32`) of an `EXT_CQ_LERP` block in an ext record.
pub const EXT_CQ_LERP_BLOCK_WORDS: usize = 6;
/// Word count (`u32`) of an `EXT_OFFSET` block in an ext record.
pub const EXT_OFFSET_BLOCK_WORDS: usize = 2;
/// Word count (`u32`) of an `EXT_CQ_TRACK` block in an ext record.
pub const EXT_CQ_TRACK_BLOCK_WORDS: usize = 2;
/// Word count (`u32`) of an `EXT_VIRTUAL_LIST` block in an ext record.
pub const EXT_VIRTUAL_LIST_BLOCK_WORDS: usize = 2;
/// Word count (`u32`) of an `EXT_IMAGE` block in an ext record.
pub const EXT_IMAGE_BLOCK_WORDS: usize = 4;
/// Word count (`u32`) of an `EXT_LINK` block in an ext record.
pub const EXT_LINK_BLOCK_WORDS: usize = 2;
/// Word count (`u32`) of an `EXT_LABEL_FOR` block in an ext record.
pub const EXT_LABEL_FOR_BLOCK_WORDS: usize = 2;
/// Word count (`u32`) of an `EXT_SLIDER` block in an ext record.
pub const EXT_SLIDER_BLOCK_WORDS: usize = 2;
/// Word count (`u32`) of an `EXT_COLOR_FIELD` block in an ext record.
pub const EXT_COLOR_FIELD_BLOCK_WORDS: usize = 2;
/// Maximum word count (`u32`) of a single ext record when every ext block is present.
pub const MAX_EXT_RECORD_WORDS: usize = count_first_mask_words(EXT_MASK_BITS)
    + 1
    + EXT_LINK_BLOCK_WORDS
    + EXT_LABEL_FOR_BLOCK_WORDS
    + EXT_SLIDER_BLOCK_WORDS
    + EXT_COLOR_FIELD_BLOCK_WORDS;
/// Byte length of the leading `u32` current-length header preceding a `LEAF_TEXT_INPUT` buffer.
pub const TEXT_INPUT_HEADER_BYTES: usize = size_of::<u32>();

/// Sentinel id for a disabled control or container. Passing `DISABLED_ID` to `button`, `icon_button`, `choice`,
/// `toggle`, `checkbox`, `radio`, `slider`, `disclosure`, `link`, `select`, `text_field`, or `text_area` renders it
/// disabled, and a disabled text input does not take the focus. It takes the pointer by its id,
/// suppresses hover and active paints, and reports neither hover nor a press in `FrameContext::hover_ids`, `clicked_id`,
/// or `pressed_id`.
pub const DISABLED_ID: u64 = u64::MAX;

// Byte boundary separating Hot layout fields (`0..40B`) from Cold paint fields (`40..56B`) and the extension (`56..64B`)
const UI_ELEMENT_HOT_BYTES: usize = 40;

const EXT_LAYOUT_COMPONENTS: u32 = EXT_SIZING | EXT_CQ_LERP | EXT_OFFSET | EXT_CQ_TRACK | EXT_VIRTUAL_LIST | EXT_IMAGE;
const EXT_LAYOUT_SHIFT: u32 = EXT_LAYOUT_COMPONENTS.trailing_zeros();
const EXT_LAYOUT_SETS: usize = 1 << EXT_LAYOUT_COMPONENTS.count_ones();
// The words of the layout blocks of every set of layout components, at the bits of the set from `EXT_LAYOUT_SHIFT` up
#[expect(
    clippy::indexing_slicing,
    reason = "const evaluation checks every index when it builds the crate"
)]
static EXT_LAYOUT_WORDS: [u8; EXT_LAYOUT_SETS] = {
    let mut words = [0; EXT_LAYOUT_SETS];
    let mut set = 0;
    while set < EXT_LAYOUT_SETS {
        let mask = (set as u32) << EXT_LAYOUT_SHIFT;
        words[set] = (EXT_SIZING_BLOCK_WORDS * (mask & EXT_SIZING != 0) as usize
            + EXT_CQ_LERP_BLOCK_WORDS * (mask & EXT_CQ_LERP != 0) as usize
            + EXT_OFFSET_BLOCK_WORDS * (mask & EXT_OFFSET != 0) as usize
            + EXT_CQ_TRACK_BLOCK_WORDS * (mask & EXT_CQ_TRACK != 0) as usize
            + EXT_VIRTUAL_LIST_BLOCK_WORDS * (mask & EXT_VIRTUAL_LIST != 0) as usize
            + EXT_IMAGE_BLOCK_WORDS * (mask & EXT_IMAGE != 0) as usize) as u8;
        set += 1;
    }
    words
};

/// Flat 64-byte UI node emitted by `.nak` guests into the Ephemeral Frame Arena from `FRAME_ELEMENTS_OFFSET`, after the
/// `FrameContext`.
///
/// Its lengths are logical pixels, which the Host converts at `FrameContext::scale_permille` and caps at 65,535 device
/// pixels, 52,428 logical pixels at 125 %. A width, a height, a border or a shadow that is not 0 stays at least 1 device
/// pixel.
///
/// A C or Zig SDK writes an element as three copies of 28, 28 and 8 bytes, with the pointer of each copy passed
/// through an empty `asm` that takes and returns it in one register. Clang and Zig at `-O3` on `riscv32` then store
/// 16 words with no `memset` or `memcpy` call, where a plain `*slot = element` calls `memset`.
// @PERF `align(8)` keeps every target at the 8-byte alignment of the `u64` id, and Pass 0 loads each element once into the
// registers of the CPU and stores it from there into a snapshot whose elements each start a cache line. Split into Hot
// (`0..40B`, Passes 0..3), Cold (`40..56B`, Pass 4) and the extension (`56..64B`, Pass 0, the sizing and placing of
// Passes 1 to 3, the paints of Pass 4 and the focus walk).
// @INVARIANT For every element at index `i > 0`, `parent_index < i` (topological DAG order).
// The root element (`i == 0`) uses `parent_index == u32::MAX`.
#[rustfmt::skip]
#[repr(C, align(8))]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
pub struct UiElement {
    /// Element name for events, focus, scroll state, watches, and `#fragment` targets (`0` unnamed, `DISABLED_ID` disabled).
    /// An `id` other than `DISABLED_ID` does not take the pointer without `A11Y_TAKES_POINTER`.
    pub id             : u64,
    /// Index of the parent `UiElement` (`< self_index`), or `0xFFFF_FFFF` on the root element `0`.
    pub parent_index   : u32,
    /// Packed container mode, alignments, placement, scroll, watch, leaf kind, and layout bit flags.
    pub layout_flags   : u32,
    /// Guest address of UTF-8 text, `LEAF_TEXT_INPUT` header+buffer, or `LEAF_PIXELS` image bytes. Empty text keeps a
    /// nonzero address, while `0` in both `text_offset` and `text_len` marks an element without text.
    pub text_offset    : u32,
    /// Byte length of text or image payload, or buffer capacity in bytes for `LEAF_TEXT_INPUT`.
    pub text_len       : u32,
    /// Explicit width in logical pixels (or permille with `LAYOUT_WIDTH_PERMILLE`), `0` for auto sizing.
    pub width          : u16,
    /// Explicit height in logical pixels (`0` for auto sizing). `LAYOUT_HEIGHT_PERMILLE` is reserved and refused by Pass 0
    /// of this version.
    pub height         : u16,
    /// `[top, right, bottom, left]` in LTR (block start, inline end, block end, inline start).
    pub padding        : [u16; 4],
    /// Packed font pixel size in bits `0..10` (`0` uses `DEFAULT_FONT_PX`) and `FONT_*` style bits in `10..16`.
    pub font_size      : u16,
    /// Spacing in logical pixels between consecutive flow children (and default line gap for wrapping containers).
    pub gap            : u16,
    /// Straight-alpha `0xRRGGBBAA` background color.
    pub bg_color       : u32,
    /// Straight-alpha `0xRRGGBBAA` inner border color.
    pub border_color   : u32,
    /// Straight-alpha `0xRRGGBBAA` text and icon tint color.
    pub text_color     : u32,
    /// Uniform corner radius in logical pixels.
    pub corner_radius  : u16,
    /// Uniform inner border thickness in logical pixels.
    pub border_width   : u8,
    /// Drop shadow blur radius in logical pixels (`0` disables the shadow).
    pub shadow_blur    : u8,
    /// 0 names no ext record, and `1..=MAX_EXT_WORDS` names the record that starts at word `ext_index - 1` of the ext
    /// table.
    pub ext_index      : u32,
    /// Semantic accessibility role (`ROLE_NONE..=MAX_ROLE`).
    pub role           : u8,
    /// Packed `DIR_*` direction (bits `0..2`), heading level (`HEADING_LEVEL_SHIFT`), and `ALIGN_SIDE_*` side.
    pub dir_level_side : u8,
    /// Packed accessibility state bitmask (`A11Y_*`, restricted to `A11Y_KNOWN_BITS`).
    pub a11y_flags     : u16,
}

/// The words of the ext record at the start of `record`, the mask word, the blocks it names and with `EXT_MORE` the
/// `mask2` word and its blocks, or `None` when `record` ends before a word the count reads.
// @PERF A record with paints only, the most common one, adds its two paint bits after one test of its mask word and
// does not read a table, because rv32im does not have an instruction for count_ones and a guest runs this for every
// record its search steps over. A record with a layout block takes the words of its layout blocks with one load, so a
// new layout component does not add work to any record. As a sum with one term for each component, the two `cq` blocks
// made the render of the dashboard guest 3 % slower, and with the short path it measured 7 % faster than before them
#[cfg_attr(not(target_arch = "riscv32"), inline(always))]
#[expect(
    clippy::indexing_slicing,
    reason = "the test of first against record.len() comes before its index"
)]
pub const fn count_ext_record_words(record: &[u32]) -> Option<usize> {
    let Some(&mask) = record.first() else {
        return None;
    };
    if mask & (EXT_LAYOUT_COMPONENTS | EXT_MORE) == 0 {
        return Some(count_paint_words(mask));
    }
    cold_path();
    let first = count_first_mask_words(mask);
    if mask & EXT_MORE == 0 {
        return Some(first);
    }
    if first >= record.len() {
        return None;
    }
    Some(first + count_more_words(record[first]))
}

/// Returns `mask2` from the ext record at the start of `record`, or `0` if the record has none or is truncated.
#[expect(clippy::indexing_slicing, reason = "the index follows its test against record.len()")]
pub const fn read_mask2(record: &[u32]) -> u32 {
    let Some(&mask) = record.first() else {
        return 0;
    };
    if mask & EXT_MORE == 0 {
        return 0;
    }
    let mask2_at = count_first_mask_words(mask);
    if mask2_at >= record.len() {
        return 0;
    }
    record[mask2_at]
}

/// The two words of the `EXT_LINK` block of the ext record at the start of `record`, the offset and the length of its
/// target, or `None` when the record does not hold a link block or ends before it.
pub const fn read_link_block(record: &[u32]) -> Option<[u32; 2]> {
    read_more_block(record, EXT_LINK)
}

/// The two words of the `EXT_LABEL_FOR` block of the ext record at the start of `record`, the low and the high word of
/// the id of its control, or `None` when the record does not hold a label block or ends before it.
pub const fn read_label_block(record: &[u32]) -> Option<[u32; 2]> {
    read_more_block(record, EXT_LABEL_FOR)
}

/// The two words of the `EXT_SLIDER` block of the ext record at the start of `record`, as `read_label_block` reads.
pub const fn read_slider_block(record: &[u32]) -> Option<[u32; 2]> {
    read_more_block(record, EXT_SLIDER)
}

/// The two words of the `EXT_COLOR_FIELD` block of the ext record at the start of `record`, as `read_label_block` reads.
pub const fn read_color_block(record: &[u32]) -> Option<[u32; 2]> {
    read_more_block(record, EXT_COLOR_FIELD)
}

/// The words of the ext record that starts with `mask` up to its `mask2`, the mask word and one block for each
/// component the mask names.
// @PERF Inline on the Host, where a block lookup clears the bits from its component up and the test of the layout
// components folds away for the sizing block. Out of line, the solve of 10,000 cards with a baked `max_w` measured 3 %
// slower
#[cfg_attr(not(target_arch = "riscv32"), inline(always))]
#[expect(
    clippy::indexing_slicing,
    reason = "the const assert on EXT_LAYOUT_SETS covers every shifted set of layout components"
)]
pub const fn count_first_mask_words(mask: u32) -> usize {
    let words = count_paint_words(mask);
    if mask & EXT_LAYOUT_COMPONENTS == 0 {
        return words;
    }
    cold_path();
    words + EXT_LAYOUT_WORDS[((mask & EXT_LAYOUT_COMPONENTS) >> EXT_LAYOUT_SHIFT) as usize] as usize
}

/// The words of the ext record that starts with `mask` before the block of `component`, the mask word included, since the
/// blocks follow the order of their bits.
#[cfg_attr(not(target_arch = "riscv32"), inline(always))]
pub const fn count_ext_words_before(mask: u32, component: u32) -> usize {
    count_first_mask_words(mask & (component - 1))
}

/// The words from `mask2` up to the block of `component`, a bit of `EXT_MORE_BITS`, with `mask2` included, since the
/// blocks of `mask2` follow the order of their bits.
#[cfg_attr(not(target_arch = "riscv32"), inline(always))]
pub const fn count_more_words_before(mask2: u32, component: u32) -> usize {
    count_more_words(mask2 & (component - 1))
}

const fn count_paint_words(mask: u32) -> usize {
    let has_hover = mask & EXT_HOVER_PAINT != 0;
    let has_active = mask & EXT_ACTIVE_PAINT != 0;
    1 + EXT_PAINT_BLOCK_WORDS * (has_hover as usize + has_active as usize)
}

const fn count_more_words(mask2: u32) -> usize {
    1 + EXT_LINK_BLOCK_WORDS * (mask2 & EXT_LINK != 0) as usize
        + EXT_LABEL_FOR_BLOCK_WORDS * (mask2 & EXT_LABEL_FOR != 0) as usize
        + EXT_SLIDER_BLOCK_WORDS * (mask2 & EXT_SLIDER != 0) as usize
        + EXT_COLOR_FIELD_BLOCK_WORDS * (mask2 & EXT_COLOR_FIELD != 0) as usize
}

#[expect(
    clippy::indexing_slicing,
    reason = "each index follows its test against record.len()"
)]
const fn read_more_block(record: &[u32], component: u32) -> Option<[u32; 2]> {
    let Some(&mask) = record.first() else {
        return None;
    };
    if mask & EXT_MORE == 0 {
        return None;
    }
    let mask2_at = count_first_mask_words(mask);
    if mask2_at >= record.len() || record[mask2_at] & component == 0 {
        return None;
    }
    let block = mask2_at + count_more_words_before(record[mask2_at], component);
    if block + 2 > record.len() {
        return None;
    }
    Some([record[block], record[block + 1]])
}

#[expect(
    clippy::indexing_slicing,
    reason = "const evaluation checks every index when it builds the crate"
)]
const _: () = {
    use core::mem::{align_of, offset_of, size_of};

    // The layout components of an ext mask lie side by side, so every set of them has one entry of `EXT_LAYOUT_WORDS`
    assert!(EXT_LAYOUT_COMPONENTS >> EXT_LAYOUT_SHIFT == EXT_LAYOUT_SETS as u32 - 1);
    // The fields of the mask word do not share a bit and cover the word, and a record with every block counts its words
    let mask_fields = [
        (1 << 14) - 1,
        EXT_LAYOUT_COMPONENTS,
        EXT_DRAG_CAPTURE,
        EXT_CURSOR_MASK,
        EXT_BORDER_SIDES_MASK,
        EXT_OFFSET_X_PERMILLE,
        EXT_OFFSET_Y_PERMILLE,
        EXT_MORE,
    ];
    let mut covered = 0u32;
    let mut i = 0;
    while i < mask_fields.len() {
        assert!(covered & mask_fields[i] == 0);
        covered |= mask_fields[i];
        i += 1;
    }
    assert!(covered == EXT_MASK_BITS && covered == u32::MAX);
    let mut full = [0; MAX_EXT_RECORD_WORDS];
    full[0] = EXT_MASK_BITS;
    full[count_first_mask_words(EXT_MASK_BITS)] = EXT_MORE_BITS;
    assert!(matches!(count_ext_record_words(&full), Some(MAX_EXT_RECORD_WORDS)));
    assert!(matches!(
        read_slider_block(&[EXT_MORE, EXT_LABEL_FOR | EXT_SLIDER, 1, 2, 3, 4]),
        Some([3, 4])
    ));
    assert!(matches!(
        read_color_block(&[EXT_MORE, EXT_SLIDER | EXT_COLOR_FIELD, 1, 2, 3, 4]),
        Some([3, 4])
    ));
    // The side and the alignment of a top layer take the four bits of the anchors of an overlay
    assert!(
        LAYER_SIDE_MASK | LAYER_ALIGN_MASK
            == ANCHOR_INLINE_END | ANCHOR_BLOCK_END | ANCHOR_CENTER_INLINE | ANCHOR_CENTER_BLOCK
    );
    // The flip of a side of a top layer changes the low bit of the side
    let low_side_bit = LAYER_SIDE_MASK & !(LAYER_SIDE_MASK << 1);
    assert!(LAYER_SIDE_BLOCK_END ^ LAYER_SIDE_BLOCK_START == low_side_bit);
    assert!(LAYER_SIDE_INLINE_END ^ LAYER_SIDE_INLINE_START == low_side_bit);

    // UiElement is one cache line, 8B-aligned, with the Hot and Cold split at 40B and the extension at 56B. The named
    // fields of layout_flags cover every bit apart from the reserved ones, and no two of them share a bit
    assert!(size_of::<UiElement>() == CPU_CACHE_LINE_BYTES);
    assert!(align_of::<UiElement>() == 8);
    assert!(offset_of!(UiElement, id) == 0);
    assert!(offset_of!(UiElement, parent_index) == 8);
    assert!(offset_of!(UiElement, layout_flags) == 12);
    assert!(offset_of!(UiElement, text_offset) == 16);
    assert!(offset_of!(UiElement, text_len) == 20);
    assert!(offset_of!(UiElement, width) == 24);
    assert!(offset_of!(UiElement, height) == 26);
    assert!(offset_of!(UiElement, padding) == 28);
    assert!(offset_of!(UiElement, font_size) == 36);
    assert!(offset_of!(UiElement, gap) == 38);
    assert!(offset_of!(UiElement, bg_color) == UI_ELEMENT_HOT_BYTES);
    assert!(offset_of!(UiElement, border_color) == 44);
    assert!(offset_of!(UiElement, text_color) == 48);
    assert!(offset_of!(UiElement, corner_radius) == 52);
    assert!(offset_of!(UiElement, border_width) == 54);
    assert!(offset_of!(UiElement, shadow_blur) == 55);
    assert!(offset_of!(UiElement, ext_index) == 56);
    assert!(offset_of!(UiElement, role) == 60);
    assert!(offset_of!(UiElement, dir_level_side) == 61);
    assert!(offset_of!(UiElement, a11y_flags) == 62);
    let layout_fields = [
        CONTAINER_MODE_MASK,
        MAIN_ALIGN_MASK,
        LAYOUT_SCROLL_Y | LAYOUT_SCROLL_X,
        CROSS_ALIGN_MASK,
        PLACEMENT_MASK,
        LAYOUT_STICK_TO_BOTTOM,
        LAYOUT_EXPAND_W | LAYOUT_EXPAND_H | LAYOUT_WIDTH_PERMILLE | LAYOUT_HEIGHT_PERMILLE,
        ANCHOR_INLINE_END | ANCHOR_BLOCK_END | ANCHOR_CENTER_INLINE | ANCHOR_CENTER_BLOCK,
        WATCH_MASK,
        LEAF_KIND_MASK,
        LAYOUT_TEXT_WRAP | LAYOUT_NO_SELECT | LAYOUT_OPTIONAL,
        LAYOUT_HIDE_SCROLLBAR,
        LAYOUT_HOST_VIRTUAL,
        LAYOUT_HOST_SIZED,
    ];
    let mut covered = 0u32;
    let mut i = 0;
    while i < layout_fields.len() {
        assert!(covered & layout_fields[i] == 0);
        covered |= layout_fields[i];
        i += 1;
    }
    assert!(covered == u32::MAX);
    let font_fields = [
        FONT_PX_MASK,
        FONT_BOLD,
        FONT_ITALIC,
        FONT_MONO,
        FONT_UNDERLINE,
        FONT_STRIKETHROUGH,
        FONT_ELLIPSIS,
    ];
    let mut covered = 0u16;
    let mut i = 0;
    while i < font_fields.len() {
        assert!(covered & font_fields[i] == 0);
        covered |= font_fields[i];
        i += 1;
    }
    assert!(covered == u16::MAX);
    assert!(DIR_MASK & HEADING_LEVEL_MASK == 0 && (DIR_MASK | HEADING_LEVEL_MASK) & ALIGN_SIDE_MASK == 0);
    assert!((DIR_MASK | HEADING_LEVEL_MASK | ALIGN_SIDE_MASK) & DIR_LEVEL_SIDE_RESERVED_BITS == 0);
    assert!(DIR_MASK | HEADING_LEVEL_MASK | ALIGN_SIDE_MASK | DIR_LEVEL_SIDE_RESERVED_BITS == u8::MAX);
};
