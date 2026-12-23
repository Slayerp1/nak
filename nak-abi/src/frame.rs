//! The [`FrameContext`] at the start of the Frame Arena and the host input region written for each `render()`.
//!
//! Start at [`FrameContext`] for the 256-byte frame header, [`WatchEntry`] for watched box reports, [`TextSplice`] for
//! text edit and submit payloads, and [`crate::queue`] for `Sqe` requests and `Cqe` completions.

use bytemuck::{Pod, Zeroable};

use crate::CPU_CACHE_LINE_BYTES;
use crate::event::InputEvent;
use crate::nak_file::MIN_FRAME_ARENA_BYTES;

/// Size in bytes of the `FrameContext` header placed at the start of the Ephemeral Frame Arena
/// (`[frame_arena_offset .. frame_arena_offset + 256]`, passed in `a0` to `render()`).
pub const FRAME_CONTEXT_BYTES: u32 = 256;

/// Byte offset relative to `frame_arena_offset` where `UiElement[0]` starts, right after
/// the four cache lines of `FrameContext`.
pub const FRAME_ELEMENTS_OFFSET: u32 = 256;

/// The ids `FrameContext::hover_ids` holds.
pub const FRAME_HOVER_IDS: usize = 6;

/// The bytes of the input region at the top of the Frame Arena are at most `frame_arena_size / MAX_HOST_INPUT_DIVISOR`.
pub const MAX_HOST_INPUT_DIVISOR: u32 = 4;
/// `FrameContext::host_input_bytes` and every block of the input region start on a multiple of these bytes.
pub const HOST_INPUT_ALIGN: u32 = 8;
/// The `FrameContext::scale_permille` of a display at 100 %, one device pixel per logical pixel.
pub const DEFAULT_SCALE_PERMILLE: u16 = 1000;

/// Set while a part of the box is inside the View after the clips of its ancestors.
pub const WATCH_FLAG_VISIBLE: u32 = 1 << 0;

/// Set by the Host in `FrameContext::input_flags` while the View has the keys and the mouse, with or without a button
/// held. The pointer is locked and hidden then, `FrameContext::pointer_x` and `pointer_y` hold the point where it was
/// locked, and its motion arrives in the `delta_x_subpx` and `delta_y_subpx` of `EVENT_POINTER`.
pub const FRAME_INPUT_HAS_CAPTURE: u32 = 1 << 0;
/// Set by the Host in `FrameContext::input_flags` when the user edited the text of the field `TextSplice::field_id` since the
/// previous `render()`. The `TextSplice` of the edit starts the input region, and `FRAME_INPUT_TEXT_SUBMITTED` is never set
/// in the same frame.
pub const FRAME_INPUT_TEXT_EDITED: u32 = 1 << 1;
/// Set by the Host in `FrameContext::input_flags` when Enter was pressed in the field `TextSplice::field_id`, or Ctrl+Enter
/// in a field with `LAYOUT_TEXT_WRAP`, since the previous `render()`. A `TextSplice` starts the input region, and any edit
/// before the Enter already went out in an earlier frame with `FRAME_INPUT_TEXT_EDITED`.
pub const FRAME_INPUT_TEXT_SUBMITTED: u32 = 1 << 2;
/// Set by the Host in `FrameContext::input_flags` on every frame of a hidden View (a background tab, a minimized
/// window, or a window without a surface). Hidden frames run only on the first transition to hidden, on scheduled
/// `FrameContext::wake_at_us` timers, and when request completions wait. The Host skips layout and drawing for the
/// frame, sets the pointer to `-1`, and holds pending text edits until the View becomes visible again.
pub const FRAME_INPUT_HIDDEN: u32 = 1 << 3;
/// Set by the Host in the `input_flags` of `FrameContext` in the first frame after a View that was hidden shows again.
pub const FRAME_INPUT_SHOWN: u32 = 1 << 4;
/// Set by the Host in the `input_flags` of `FrameContext` in the first frame after the route of the View changed, a change of
/// only the fragment included, and after a link to the address on screen, which keeps the route. Frame 0 holds 0.
pub const FRAME_INPUT_ROUTE_CHANGED: u32 = 1 << 5;
/// Reserved for the last frame before the View closes.
pub const FRAME_INPUT_CLOSING: u32 = 1 << 6;
/// Set by the Host in `FrameContext::input_flags` on the first visible frame after a file the app read from an opened
/// folder changed on disk. Apps that cache query responses re-fetch them.
pub const FRAME_INPUT_FILES_CHANGED: u32 = 1 << 7;
/// Set by the Host in `FrameContext::input_flags` when a `RightClickInput` ends the input region, in the frames where
/// one of its ids is other than 0.
pub const FRAME_INPUT_RIGHT_CLICK: u32 = 1 << 8;
/// Set by the Host in `FrameContext::input_flags` when the input region holds a `UserPaletteInput`, in every frame of an
/// app that uses **Theme for apps**.
pub const FRAME_INPUT_USER_PALETTE: u32 = 1 << 9;

/// Set in `FrameContext::output_flags` when the guest exhausts `frame_arena_size` during `render()`.
pub const FRAME_OUTPUT_ARENA_OVERFLOW: u32 = 1 << 0;
/// Set in `FrameContext::output_flags` when the guest has another frame to show and asks the Host to call `render()` again.
pub const FRAME_OUTPUT_REQUEST_REDRAW: u32 = 1 << 1;
/// Set in `FrameContext::output_flags` when a click inside the View, or an Enter while the View is active and no control
/// or text field in it has the focus, gives the keys and the mouse to the guest.
pub const FRAME_OUTPUT_REQUEST_CAPTURE: u32 = 1 << 2;
/// Set in `FrameContext::output_flags` when the guest read the hover of an element in this frame, so the Host
/// calls `render()` again when the element under the pointer changes. A guest that leaves it clear runs no code
/// when the hover changes, and the Host paints its declared hover and pressed states by itself.
pub const FRAME_OUTPUT_HOVER_WAKE: u32 = 1 << 3;
/// Set in `FrameContext::output_flags` while a frame awaits an origin response (set automatically by `Query::fetch` in
/// `nak-sdk`). The Host keeps the previous frame on screen and runs `render()` again when a response arrives, when key
/// or IME text input reaches the View, or once `clamp(rtt + 40 ms, 100 ms, MAX_HOLD_US)` elapses from the first held
/// frame. A hold starts on a frame with a click, a key, a pointer button or `FRAME_INPUT_ROUTE_CHANGED`, on the frame
/// right after it, and on the frame after a `navigate` of the guest that is not a replace. Holding is bypassed on the
/// opening frame, while the View is hidden, when `FRAME_INPUT_TEXT_EDITED`, `FRAME_INPUT_TEXT_SUBMITTED`, or
/// `FRAME_INPUT_SHOWN` is set, when the frame scrolls an element into view, or when the viewport leaves the on-screen
/// frame's valid ranges. After a hold expires (or is bypassed on a frame that sets this flag), subsequent frames reach
/// the screen immediately until an on-screen frame omits it.
pub const FRAME_OUTPUT_HOLD: u32 = 1 << 4;
/// Maximum duration a View holds its previous frame on screen for `FRAME_OUTPUT_HOLD`, in microseconds (250 ms).
pub const MAX_HOLD_US: u64 = 250_000;
/// Reserved for a View that asks before it closes with work the user has not saved.
pub const FRAME_OUTPUT_UNSAVED_WORK: u32 = 1 << 5;
/// Set in `FrameContext::output_flags` when the guest painted this frame with `UserPaletteInput` colors, telling the
/// Host to draw the frame as written. Guests must set it only when `FRAME_INPUT_USER_PALETTE` is set, because `nak` 0.2
/// rejects frames that set it without the input flag.
pub const FRAME_OUTPUT_USER_PALETTE: u32 = 1 << 6;
/// The bits of `FrameContext::output_flags` this Host reads. Pass 0 refuses a frame that sets any other bit.
pub const FRAME_OUTPUT_ACTIVE_BITS: u32 = FRAME_OUTPUT_ARENA_OVERFLOW
    | FRAME_OUTPUT_REQUEST_REDRAW
    | FRAME_OUTPUT_REQUEST_CAPTURE
    | FRAME_OUTPUT_HOVER_WAKE
    | FRAME_OUTPUT_HOLD
    | FRAME_OUTPUT_USER_PALETTE;

/// Shared 256-byte header at the start of the Ephemeral Frame Arena (`frame_arena_offset`, passed in `a0`), in four
/// cache lines. The Host writes lines 0, 1 and 3 before `render()` and the guest writes line 2. Pass 0 refuses a frame
/// that sets a reserved output bit, and the reserved input fields reach the guest as 0.
/// A guest on `nak-sdk` reads the input through the methods of the `nak_sdk::Frame` its `render` gets, and the viewport
/// and the hover through `Ui`, and `Ui` writes the output fields when `render` returns.
///
/// The Host calls `render()` on the first frame, clicks, redraw requests, focus changes, text edits or Enter presses,
/// keys or text sent to the active View, hover changes when the last frame set `FRAME_OUTPUT_HOVER_WAKE`, watched box
/// changes, scheduled `wake_at_us` deadlines, visibility changes, completions of its requests, and `Environment`
/// updates. When a View captures input, `render()` also runs on capture start/end, pointer moves, and wheel events (and
/// outside capture, on wheel events over an element without a scroll container around it that overflows on the axis of
/// the wheel). Viewport changes (window resize, zoom, or pane divider drag) run `render()` in the same frame when the
/// viewport leaves the `valid_w_*` or `valid_h_*` range of the on-screen frame, presenting that frame immediately
/// without holding. Watched elements (including the root) run `render()` after the solve that changed their box.
/// Scrolling, in-range resizes, and pointer moves outside capture skip guest execution. Guests emit their full UI each
/// frame and leave layout sizing to the Host. The crate doc of `nak-ui` names the three levels of a responsive page.
///
/// The input region is the last `host_input_bytes` bytes of the Frame Arena, `input_base = frame_arena_offset +
/// frame_arena_size - host_input_bytes`. It holds, each block 8-byte aligned, the `TextSplice` and its inserted bytes
/// when `FRAME_INPUT_TEXT_EDITED` or `FRAME_INPUT_TEXT_SUBMITTED` is set (always at `input_base`), the `WatchEntry`
/// array at `watch_offset`, the route of the View at `route_offset`, the `queue::Cqe` array at `cqe_offset`, the
/// `InputEvent` array at `events_offset`, the texts the events point at, the `UserPaletteInput` when
/// `FRAME_INPUT_USER_PALETTE` is set, and the `RightClickInput` in its last 24 bytes when `FRAME_INPUT_RIGHT_CLICK` is set.
/// Every `*_offset` of the input region is a guest address, 0 when its length or count is 0.
// @PERF align(64) puts each line on one L1 cache line, so every line has one writer (the Host writes lines 0, 1 and 3,
// the guest line 2), and align(256) would also realign the Host stack where run_render takes the struct by value
// @INVARIANT Integer-only fields so rv32im guests never require hardware FPU instructions or soft-float routines
#[rustfmt::skip]
#[repr(C, align(64))]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
pub struct FrameContext {
    /// Page area width in logical pixels when this frame was built, the widest box whose device pixels fit the View. A
    /// guest reads it through `Ui::viewport_width`, which records the range, so a frame that branches on it renders
    /// again only when the width crosses a value it was compared with.
    pub viewport_width     : u16,
    /// Like `viewport_width`, the height.
    pub viewport_height    : u16,
    /// The device pixels per logical pixel, in thousandths, 1250 on a display at 125 %. A guest writes the lengths of a
    /// `UiElement` and reads sizes and positions in logical pixels, apart from `WatchEntry::dev_inner_width` and
    /// `dev_inner_height`.
    pub scale_permille     : u16,
    /// The `key::MOD_*` keys held when the Host built this frame.
    pub modifiers          : u16,
    /// The logical pixel of the pointer relative to the View, rounded down, or -1 outside it. During the drag of an
    /// `EXT_DRAG_CAPTURE` element it follows the pointer past the edges of the View, where it can be negative. With
    /// `FRAME_INPUT_HAS_CAPTURE` set, the point where the pointer was locked.
    pub pointer_x          : i16,
    /// Like `pointer_x`, on the vertical axis.
    pub pointer_y          : i16,
    /// The `FRAME_INPUT_*` bits.
    pub input_flags        : u32,
    /// The `id` of the pointer target held down by the primary button when the Host built this frame, or 0 when that
    /// target has an `id` of 0 or `DISABLED_ID`, or when the button is up. Already 0 on the frame whose events deliver
    /// the button release.
    pub pressed_id         : u64,
    /// The `id` of the pointer target the left button pressed since the previous `render()`, or 0. The target is the
    /// element under the pointer drawn last among those that take the pointer, and reads 0 when its `id` is 0 or
    /// `DISABLED_ID`, so a press on a child target leaves its parent unclicked. The Host sets it on the press.
    pub clicked_id         : u64,
    /// The id of the text input or the other control with the focus, or 0.
    pub focused_id         : u64,
    /// Microseconds since `nak` started, in whole milliseconds. It never goes back, and `Ui::request_redraw_at`
    /// takes a time on the same clock.
    // @SECURITY Rounded to the millisecond while several origins share the process, and to the microsecond in
    // Process-per-Origin mode.
    pub timestamp_us       : u64,
    /// The guest address of this `FrameContext` and the start of the Frame Arena.
    pub frame_arena_offset : u32,
    /// The bytes of the Frame Arena, the `frame_arena_size` of `nak_main!` rounded up to a 16 KB page, at least
    /// `MIN_FRAME_ARENA_BYTES`.
    pub frame_arena_size   : u32,
    /// The guest address of the Persistent App Heap.
    pub heap_offset        : u32,
    /// The bytes of the Persistent App Heap, the `heap_size` of `nak_main!` rounded up to a 16 KB page.
    pub heap_size          : u32,
    /// The `id` of the element under the pointer that takes it, followed by the `id`s of its ancestors that take the
    /// pointer and have an `id` (nearest first), padded with `0`. A target with an `id` of 0 is skipped without taking a
    /// slot. The walk stops at `DISABLED_ID`, leaving this array zeroed when a disabled element is under the pointer and
    /// omitting a disabled ancestor and everything past it. It also stops at a top layer after taking its `id`, so the
    /// anchor a menu or a popover opened from is absent while the pointer is on the layer. Deeper trees drop the outermost
    /// ancestors.
    pub hover_ids          : [u64; FRAME_HOVER_IDS],
    /// The guest address of the route of the View in the input region, after the `WatchEntry` array. The route is the
    /// UTF-8 path of the app after its slug, with its `?query` and `#fragment`, and starts with `/`.
    pub route_offset       : u32,
    /// The bytes of the route at `route_offset`, 1 to `MAX_ROUTE_BYTES`.
    pub route_len          : u32,
    /// The guest address of the `InputEvent` array in the input region, oldest first.
    pub events_offset      : u32,
    /// The events at `events_offset`. Events that do not fit the input region wait for the next `render()` in their order.
    pub events_count       : u32,
    /// The `FRAME_OUTPUT_*` bits.
    pub output_flags       : u32,
    /// The elements written from `FRAME_ELEMENTS_OFFSET` up.
    pub element_count      : u32,
    /// Counts the text and the ext table written down from the bottom of the input region.
    pub frame_bytes_used   : u32,
    /// The guest address of the ext table, `ext_count` words of `u32` 4-byte aligned in `.rodata`, `.data + .bss`, the
    /// heap, the last `frame_bytes_used` bytes below the input region or the input region, or 0 with no table. A table the
    /// Host cannot read fails the frame.
    pub ext_offset         : u32,
    /// The words of the ext table, at most `MAX_EXT_WORDS`.
    pub ext_count          : u32,
    /// Guest address of the `queue::Sqe` submission array, 8-byte aligned in `.rodata`, `.data + .bss`, the heap, or the
    /// readable tail of the Frame Arena, or `0` when `sqe_count` is `0`.
    pub sqe_offset         : u32,
    /// The smallest viewport width in logical px at which this frame stays valid. The frame is valid for the widths from
    /// `valid_w_min` up to `valid_w_end`, the end left out, and both 0 mean a frame that read no width. The Host runs
    /// `render()` before its next solve once the width leaves the range, and Pass 0 refuses a frame whose range leaves
    /// out the width it was built at. `nak-sdk` fills the range from `Ui::viewport_width`.
    pub valid_w_min        : u16,
    /// The end of the range of `valid_w_min`, left out of it, or 0 for no upper bound.
    pub valid_w_end        : u16,
    /// Like `valid_w_min`, the heights, filled from `Ui::viewport_height`.
    pub valid_h_min        : u16,
    /// Like `valid_w_end`, the heights.
    pub valid_h_end        : u16,
    /// 0 asks for no timed redraw. Any other value asks the Host to call `render()` again once `timestamp_us` has reached it.
    /// `FRAME_OUTPUT_REQUEST_REDRAW` asks for the next frame and wins when both are set. Any input event listed on
    /// `FrameContext` still runs `render()` earlier, and the time written in that frame replaces this one. A hidden View
    /// never wakes for it.
    pub redraw_at_us       : u64,
    /// `0` disables the timer. Any non-zero value asks the Host to call `render()` again once `timestamp_us` reaches it,
    /// including while the View is hidden. A visible View wakes at the earlier of `wake_at_us` and `redraw_at_us`. A hidden
    /// View wakes at the first whole second of the Host clock at or after `wake_at_us` (at most once per second), delayed if
    /// hidden frames from guests signed with the same publisher key have exceeded their background CPU budget. Network
    /// completions wake a hidden View immediately under the same budget. System clock changes and resume from sleep wake
    /// every View with a pending timer. The value written in the next frame replaces this one.
    pub wake_at_us         : u64,
    /// The id of an element of this frame that takes the focus and asks for it, or 0. The Host moves the focus to it in
    /// the active View when neither the address bar nor the capture holds the keys, and refuses an element behind an
    /// open `A11Y_MODAL`.
    pub requested_focus_id : u64,
    /// Guest address of the UTF-8 View title (must reside in a valid text section, same as `UiElement::text_offset`),
    /// or `0` when `title_len` is `0` (Pass 0 rejects a non-zero offset with a zero length). The Host truncates to
    /// `MAX_TITLE_BYTES` bytes on a UTF-8 boundary and strips `is_forbidden_metadata_char` codepoints.
    pub title_offset       : u32,
    /// The bytes of the title. 0 drops the title of the frame, and the View shows the title of its manifest.
    pub title_len          : u16,
    /// Number of requests at `sqe_offset`, at most `queue::MAX_SQES`.
    pub sqe_count          : u16,
    /// One bit for each `key::*` scancode held while this View receives the keys, scancode `n` at bit `n % 64` of
    /// word `n / 64`.
    pub scancodes_down     : [u64; 4],
    /// Guest address of the `queue::Cqe` completion array in the input region (oldest first), or `0` when `cqe_count` is `0`.
    pub cqe_offset         : u32,
    /// Number of completions at `cqe_offset`. Remaining queued completions wait in order for the next `render()`.
    pub cqe_count          : u32,
    /// The guest address of the `WatchEntry` array in the input region, in the order of the elements.
    pub watch_offset       : u32,
    /// The entries at `watch_offset`, at most `calculate_max_watch_entries(frame_arena_size)`, and 0 in the first
    /// frame.
    pub watch_count        : u32,
    /// Milliseconds since 1970-01-01 UTC when the Host built this frame. It can go back when the clock of the computer is set.
    pub wall_clock_ms      : u64,
    /// The bytes of the input region at the top of the Frame Arena, a multiple of `HOST_INPUT_ALIGN` and at most
    /// `frame_arena_size / MAX_HOST_INPUT_DIVISOR`. The guest writes no byte there and none above it.
    pub host_input_bytes   : u32,
    /// The current `ENV_*` bits of the person for this frame. The field can be ahead of a queued `EnvironmentEvent` when a
    /// guest is throttled.
    pub env_flags          : u16,
    /// Reserved, 0.
    pub reserved_in        : u16,
}

impl FrameContext {
    /// Whether the window does not show this View, `FRAME_INPUT_HIDDEN`.
    #[inline]
    pub const fn is_hidden(&self) -> bool {
        self.input_flags & FRAME_INPUT_HIDDEN != 0
    }

    /// Whether the key at `scancode`, a `key::*` HID usage, is held.
    #[inline]
    #[expect(
        clippy::indexing_slicing,
        reason = "scancode / 64 is at most 3 for a u8, within the four words"
    )]
    pub const fn is_scancode_down(&self, scancode: u8) -> bool {
        (self.scancodes_down[(scancode / 64) as usize] >> (scancode % 64)) & 1 != 0
    }

    /// The guest address where the input region starts.
    #[inline]
    pub const fn calculate_input_base(&self) -> u32 {
        self.frame_arena_offset + self.frame_arena_size - self.host_input_bytes
    }
}

/// The edit of a text input since the previous `render()`, at the start of the input region with its `inserted_len` bytes of
/// UTF-8 after it. The guest replaces the `removed` bytes from `start` with them only while its buffer holds `base_len` bytes,
/// and `start` and `start + removed` fall on character boundaries.
#[rustfmt::skip]
#[repr(C, align(8))]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
pub struct TextSplice {
    /// The id of the text input the edit and the Enter belong to, also after the focus left it.
    pub field_id     : u64,
    /// Expected byte length of the guest text buffer before applying this splice.
    pub base_len     : u32,
    /// UTF-8 character-boundary byte offset where replacement begins.
    pub start        : u32,
    /// Byte count removed starting at `start` (ending on a character boundary).
    pub removed      : u32,
    /// Byte length of the UTF-8 replacement slice immediately following this struct.
    pub inserted_len : u32,
}

/// The right click of the View, in the last 24 bytes of the input region at `frame_arena_offset + frame_arena_size - 24`,
/// written in the frames with `FRAME_INPUT_RIGHT_CLICK`. Each id is that of an element with `A11Y_TAKES_RIGHT_CLICK`.
#[repr(C, align(8))]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
pub struct RightClickInput {
    /// The element a right press, the `Menu` key or `Shift+F10` reached since the previous `render()`, or 0.
    pub right_clicked_id: u64,
    /// The element the right button pressed and still holds down, or 0. Already 0 on the frame whose events deliver the
    /// button release.
    pub right_pressed_id: u64,
    /// The element whose context menu is open, from its right click until the Host closes the menu, or 0. The Host
    /// also closes it on the first frame that writes no `LAYER_AT_CONTEXT_POINT` layer.
    pub context_menu_id: u64,
}

/// Palette for **Theme for apps**, written when `FRAME_INPUT_USER_PALETTE` is set, immediately before `RightClickInput`
/// or at the end of the input region otherwise. A later Host may append colors after the first 17 and place padding at
/// the front of the block, so read `count` from the last 4 bytes and locate the first color `4 * (count + 1)` bytes
/// before the end of the block.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
pub struct UserPaletteInput {
    /// `0xRRGGBBAA` colors in the order `bg`, `card`, `surface`, `surface_hover`, `surface_active`, `border`, `text`,
    /// `text_muted`, `primary`, `primary_hover`, `primary_active`, `on_primary`, `accent`, `accent_hover`, `success`,
    /// `warning`, `danger`.
    pub colors: [u32; 17],
    /// Number of color entries preceding this field.
    pub count: u32,
}

/// The box inside the padding of an element with a `WATCH` after the last layout of the Host, in the logical pixels of
/// the View where `PointerEvent::x_subpx / 16` lies, after the scrolls of every scroll container around the element. A
/// container with `LAYOUT_SCROLL_Y` has the height of its content in `content_height` and its scroll in `scroll_y`, and
/// a container with `LAYOUT_SCROLL_X` has the width of its content in `content_width` and its scroll in `scroll_x`. On
/// an axis without its bit an element has the content equal to its box and a scroll of 0. In a container with
/// `LAYOUT_SCROLL_Y`, `anchor_id` names the element the Host keeps in place when the content above it changes, chosen
/// as CSS Scroll Anchoring chooses it. `anchor_offset` is the distance of that element below the top of the box inside
/// the padding. Both are 0 at a scroll of 0 and when no element with an id meets the scrollport. `rendered_height` is 0
/// on an element without an `EXT_VIRTUAL_LIST` block.
///
/// The entry of an element with an `EXT_VIRTUAL_LIST` block reads as the entry of a list that scrolls itself.
/// `scroll_y` is the top of the view below the top of the list inside its padding, negative while the list starts below
/// the top of the view. `height` is the height of the view and `dev_inner_height` its device pixels. `content_height`
/// is the inner height of the list, `above_h + rows + below_h`, and `rendered_height` the height of the written rows.
/// `anchor_id` and `anchor_offset` are the anchor of the scroll container of the view when it lies inside the list, its
/// offset measured from the top of the view, and 0 otherwise. `x`, `y` and `width` stay the box. The list fills the
/// width of its parent, or its `max_w`, so a new range of rows leaves `width` as it was.
///
/// Such a guest writes its rows around the row of `anchor_id`, `(height + anchor_offset).max(0)` of height above it and
/// `(2 * height - anchor_offset).max(height)` from it down, counted by `rendered_height` over the rows of its last
/// frame. With an `anchor_id` of 0 or of no row it starts at the row its estimate puts at `scroll_y.max(0)`, at most
/// the last row. It ends the range at the count of rows, and counts by its estimate when its last frame wrote no row.
/// Its `above_h` and `below_h` are the rows it leaves out at each end times the estimate of a row and its gap.
///
/// `w` and `h` are the largest logical sizes whose device pixels fit the box, so a child of that size never overflows it.
/// `x`, `y` and the scrolls round up, and `content_w` and `content_h` are `w` and `h` plus the overflow of the content
/// rounded up, so `scroll_y + h` reaches `content_h` at the end of the content, and `scroll_x + w` reaches `content_w`. A
/// box that fills the window sets `expand_w` and `expand_h`.
///
/// `dev_inner_w, dev_inner_h` are the device pixels of the box, the size of a `Ui::pixels` buffer drawn one pixel of the
/// buffer per pixel of the screen.
#[rustfmt::skip]
#[repr(C, align(8))]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
pub struct WatchEntry {
    /// Unique watched element `id` from `UiElement`.
    pub id               : u64,
    /// Scroll-anchoring target element `id` in a `LAYOUT_SCROLL_Y` container, or `0`.
    pub anchor_id        : u64,
    /// Content-box left coordinate in View logical pixels after ancestor scroll offsets.
    pub x                : i32,
    /// Content-box top coordinate in View logical pixels after ancestor scroll offsets.
    pub y                : i32,
    /// Content-box width in logical pixels that fits inside its device-pixel box.
    pub width            : u32,
    /// Content-box height in logical pixels (or scrollport height for `EXT_VIRTUAL_LIST`).
    pub height           : u32,
    /// Total scrollable content width in logical pixels (equals `w` without `LAYOUT_SCROLL_X`).
    pub content_width    : u32,
    /// Total scrollable content height in logical pixels (equals `h` without `LAYOUT_SCROLL_Y`).
    pub content_height   : u32,
    /// Current horizontal scroll offset in logical pixels (`0` without `LAYOUT_SCROLL_X`).
    pub scroll_x         : i32,
    /// Current vertical scroll offset in logical pixels (or list offset for `EXT_VIRTUAL_LIST`).
    pub scroll_y         : i32,
    /// Distance in logical pixels of `anchor_id` below the scrollport content top (`0` when unanchored).
    pub anchor_offset    : i32,
    /// Height in logical pixels of written virtual-list rows (`0` without `EXT_VIRTUAL_LIST`).
    pub rendered_height  : u32,
    /// Content-box width in physical device pixels.
    pub dev_inner_width  : u16,
    /// Content-box height in physical device pixels.
    pub dev_inner_height : u16,
    /// Watch status bitmask (`WATCH_FLAG_VISIBLE`).
    pub flags            : u32,
}

/// The most elements a frame watches in a Frame Arena of `frame_arena_size` bytes, so their entries take at most half of the
/// input region. The smallest arena of 64 KB watches 128 elements, and the 16 MB of the largest arena 32,768.
pub const fn calculate_max_watch_entries(frame_arena_size: u32) -> u32 {
    frame_arena_size / (MAX_HOST_INPUT_DIVISOR * 2 * size_of::<WatchEntry>() as u32)
}

/// Whether a viewport size lies in the range `min..end` of `FrameContext::valid_w_min` and `valid_w_end` (or the heights),
/// with an end of 0 for no upper bound.
pub const fn is_in_valid_range(size: u16, min: u16, end: u16) -> bool {
    size >= min && (end == 0 || size < end)
}

const _: () = {
    use core::mem::{align_of, offset_of, size_of};

    // FrameContext is four L1 cache lines at frame_arena_offset (passed in a0), input in lines 0, 1 and 3 and output
    // in line 2, every offset inside the 12-bit lw immediate
    assert!(size_of::<FrameContext>() == 4 * CPU_CACHE_LINE_BYTES);
    assert!(align_of::<FrameContext>() == CPU_CACHE_LINE_BYTES);
    assert!(FRAME_CONTEXT_BYTES as usize == size_of::<FrameContext>());
    assert!(FRAME_ELEMENTS_OFFSET == FRAME_CONTEXT_BYTES);
    assert!(offset_of!(FrameContext, viewport_width) == 0);
    assert!(offset_of!(FrameContext, viewport_height) == 2);
    assert!(offset_of!(FrameContext, scale_permille) == 4);
    assert!(offset_of!(FrameContext, modifiers) == 6);
    assert!(offset_of!(FrameContext, pointer_x) == 8);
    assert!(offset_of!(FrameContext, pointer_y) == 10);
    assert!(offset_of!(FrameContext, input_flags) == 12);
    assert!(offset_of!(FrameContext, pressed_id) == 16);
    assert!(offset_of!(FrameContext, clicked_id) == 24);
    assert!(offset_of!(FrameContext, focused_id) == 32);
    assert!(offset_of!(FrameContext, timestamp_us) == 40);
    assert!(offset_of!(FrameContext, frame_arena_offset) == 48);
    assert!(offset_of!(FrameContext, frame_arena_size) == 52);
    assert!(offset_of!(FrameContext, heap_offset) == 56);
    assert!(offset_of!(FrameContext, heap_size) == 60);
    assert!(offset_of!(FrameContext, hover_ids) == 64);
    assert!(offset_of!(FrameContext, route_offset) == 112);
    assert!(offset_of!(FrameContext, route_len) == 116);
    assert!(offset_of!(FrameContext, events_offset) == 120);
    assert!(offset_of!(FrameContext, events_count) == 124);
    assert!(offset_of!(FrameContext, output_flags) == 128);
    assert!(offset_of!(FrameContext, element_count) == 132);
    assert!(offset_of!(FrameContext, frame_bytes_used) == 136);
    assert!(offset_of!(FrameContext, ext_offset) == 140);
    assert!(offset_of!(FrameContext, ext_count) == 144);
    assert!(offset_of!(FrameContext, sqe_offset) == 148);
    assert!(offset_of!(FrameContext, valid_w_min) == 152);
    assert!(offset_of!(FrameContext, valid_w_end) == 154);
    assert!(offset_of!(FrameContext, valid_h_min) == 156);
    assert!(offset_of!(FrameContext, valid_h_end) == 158);
    assert!(offset_of!(FrameContext, redraw_at_us) == 160);
    assert!(offset_of!(FrameContext, wake_at_us) == 168);
    assert!(offset_of!(FrameContext, requested_focus_id) == 176);
    assert!(offset_of!(FrameContext, title_offset) == 184);
    assert!(offset_of!(FrameContext, title_len) == 188);
    assert!(offset_of!(FrameContext, sqe_count) == 190);
    assert!(offset_of!(FrameContext, scancodes_down) == 192);
    assert!(offset_of!(FrameContext, cqe_offset) == 224);
    assert!(offset_of!(FrameContext, cqe_count) == 228);
    assert!(offset_of!(FrameContext, watch_offset) == 232);
    assert!(offset_of!(FrameContext, watch_count) == 236);
    assert!(offset_of!(FrameContext, wall_clock_ms) == 240);
    assert!(offset_of!(FrameContext, host_input_bytes) == 248);
    assert!(offset_of!(FrameContext, env_flags) == 252);
    assert!(offset_of!(FrameContext, reserved_in) == 254);
    assert!(size_of::<TextSplice>() == 24 && align_of::<TextSplice>() == 8);
    assert!(offset_of!(TextSplice, field_id) == 0);
    assert!(offset_of!(TextSplice, base_len) == 8);
    assert!(offset_of!(TextSplice, start) == 12);
    assert!(offset_of!(TextSplice, removed) == 16);
    assert!(offset_of!(TextSplice, inserted_len) == 20);
    assert!(size_of::<RightClickInput>() == 24 && align_of::<RightClickInput>() == 8);
    assert!(offset_of!(RightClickInput, right_clicked_id) == 0);
    assert!(offset_of!(RightClickInput, right_pressed_id) == 8);
    assert!(offset_of!(RightClickInput, context_menu_id) == 16);
    assert!(size_of::<UserPaletteInput>() == 72 && align_of::<UserPaletteInput>() == 4);
    assert!(offset_of!(UserPaletteInput, colors) == 0);
    assert!(offset_of!(UserPaletteInput, count) == 68);
    assert!(size_of::<WatchEntry>() == 64 && align_of::<WatchEntry>() == 8);
    assert!(offset_of!(WatchEntry, id) == 0);
    assert!(offset_of!(WatchEntry, anchor_id) == 8);
    assert!(offset_of!(WatchEntry, x) == 16 && offset_of!(WatchEntry, y) == 20);
    assert!(offset_of!(WatchEntry, width) == 24 && offset_of!(WatchEntry, height) == 28);
    assert!(offset_of!(WatchEntry, content_width) == 32 && offset_of!(WatchEntry, content_height) == 36);
    assert!(offset_of!(WatchEntry, scroll_x) == 40 && offset_of!(WatchEntry, scroll_y) == 44);
    assert!(offset_of!(WatchEntry, anchor_offset) == 48);
    assert!(offset_of!(WatchEntry, rendered_height) == 52);
    assert!(offset_of!(WatchEntry, dev_inner_width) == 56 && offset_of!(WatchEntry, dev_inner_height) == 58);
    assert!(offset_of!(WatchEntry, flags) == 60);
    assert!(calculate_max_watch_entries(MIN_FRAME_ARENA_BYTES) == 128);

    assert!(
        (size_of::<TextSplice>() as u32).is_multiple_of(HOST_INPUT_ALIGN)
            && (size_of::<InputEvent>() as u32).is_multiple_of(HOST_INPUT_ALIGN)
            && (size_of::<RightClickInput>() as u32).is_multiple_of(HOST_INPUT_ALIGN)
            && (size_of::<UserPaletteInput>() as u32).is_multiple_of(HOST_INPUT_ALIGN)
    );
};
