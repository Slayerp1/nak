//! The `#![no_std]` SDK for writing NAK guest apps in Rust.
//! Provides the `nak_main!` entry point, frame memory and heap allocation without the `alloc`
//! crate, and re-exports the `nak_ui` and `nak_abi` APIs.
//!
//! # Quick start
//!
//! A guest is a `#![no_std]` and `#![no_main]` binary targeting `riscv32im-unknown-none-elf`.
//! Pass a `render` function to `nak_main!`.
//! Whenever the page needs a new frame, the Host calls `render` with the `Frame` that holds the
//! frame's `FrameContext` and a fresh `Ui` builder, and `render` emits the whole page from scratch.
//! Persistent app state lives in a struct held by `nak_main!` and passed to `render` as `&mut App`,
//! the `TextBuffer` of every text input included.
//!
//! See `nak_ui` for the layout model, the three levels of a responsive page, styles, element ids, and built-in
//! components, [`net`] for origin server requests (`Query`, `Action`, `Stream`) and in-app navigation (`navigate`,
//! `replace_route`), [`log`] for lines in the `Console` tab of DevTools, `nak_main!` for `prefetch_route` and memory
//! limits, and [`guests/README.md`](https://github.com/nak-labs/nak/blob/main/guests/README.md) for building, signing,
//! serving, and running the `guests/hello` example below.
//!
//! ```rust,ignore
//! #![no_std]
//! #![no_main]
//!
//! use nak_sdk::{Frame, Style, Ui, hex, id, nak_main};
//!
//! const GREETING: &str = "hello from nak";
//! const BUTTON: u64 = id("button");
//! const PAGE_COLOR: u32 = hex("#1E1E2E");
//! const TITLE_COLOR: u32 = hex("#FFFFFF");
//! const BUTTON_COLOR: u32 = hex("#89B4FA");
//! const LABEL_COLOR: u32 = hex("#CDD6F4");
//!
//! struct App {
//!     clicks: u32,
//! }
//!
//! fn render(frame: &Frame, ui: &mut Ui, app: &mut App) {
//!     // === Step 1. Read frame input and update app state ===
//!     if frame.clicked_id() == BUTTON {
//!         app.clicks += 1;
//!     }
//!
//!     // === Step 2. Emit the UI tree ===
//!     ui.container(Style::new().pad(16).gap(8).bg(PAGE_COLOR), |ui| {
//!         ui.text(Style::new().font_size(20).text_color(TITLE_COLOR), GREETING);
//!         let button = Style::new()
//!             .id(BUTTON)
//!             .takes_pointer()
//!             .w(120)
//!             .h(32)
//!             .bg(BUTTON_COLOR)
//!             .radius(6);
//!         ui.element(button);
//!         let label = Style::new().text_color(LABEL_COLOR);
//!         ui.text(label, ("clicks: ", app.clicks));
//!         // Cycle A through Z to demonstrate single-character text updates
//!         ui.text(label, char::from(b'A' + (app.clicks % 26) as u8));
//!     });
//! }
//!
//! // Register render as the entry point, initialize persistent App state, and set the tab title
//! nak_main!(render, state: App = App { clicks: 0 }, title = "Hello");
//! ```
#![no_std]
#![deny(missing_docs)]
#![warn(clippy::indexing_slicing)]

use core::fmt;
use core::mem::{self, MaybeUninit, offset_of};
use core::ptr;
use core::sync::atomic::{AtomicU32, Ordering};

use nak_abi::element::{
    MAX_EXT_RECORD_WORDS, MAX_EXT_WORDS, TEXT_INPUT_HEADER_BYTES, UiElement, count_ext_record_words,
};
use nak_abi::frame::{
    FRAME_ELEMENTS_OFFSET, FRAME_INPUT_RIGHT_CLICK, FRAME_INPUT_USER_PALETTE, FRAME_OUTPUT_ARENA_OVERFLOW,
    FRAME_OUTPUT_HOVER_WAKE, FRAME_OUTPUT_REQUEST_CAPTURE, FRAME_OUTPUT_REQUEST_REDRAW, FRAME_OUTPUT_USER_PALETTE,
    RightClickInput, UserPaletteInput,
};
use nak_abi::queue::Sqe;
use nak_abi::route::{split_query_params, split_route};
use nak_ui::{ElementSink, ExtIndex, TextPart, TextSink, TextSpliceInput, U32_DIGITS, option_id, select_list_id};

pub use nak_abi::element::DISABLED_ID;
pub use nak_abi::event::{
    DismissedEvent, ENV_DARK, ENV_HIGH_CONTRAST, ENV_REDUCED_MOTION, EVENT_DISMISSED, EVENT_ENVIRONMENT,
    EVENT_KEY_DOWN, EVENT_KEY_UP, EVENT_POINTER, EVENT_TEXT_COMMITTED, EVENT_VALUE_CHANGED, EVENT_WHEEL,
    EnvironmentEvent, InputEvent, KeyEvent, POINTER_ACTION_CANCEL, POINTER_ACTION_DOWN, POINTER_ACTION_ENTER,
    POINTER_ACTION_LEAVE, POINTER_ACTION_MOVE, POINTER_ACTION_UP, POINTER_BUTTON_BACK, POINTER_BUTTON_FORWARD,
    POINTER_BUTTON_MIDDLE, POINTER_BUTTON_PRIMARY, POINTER_BUTTON_SECONDARY, POINTER_KIND_MOUSE, POINTER_KIND_PEN,
    POINTER_KIND_TOUCH, PointerEvent, SUBPX_PER_UNIT, TextCommittedEvent, ValueEvent, WHEEL_UNIT_LINE, WHEEL_UNIT_PAGE,
    WHEEL_UNIT_PIXEL, WheelEvent,
};
pub use nak_abi::frame::{
    FRAME_HOVER_IDS, FRAME_INPUT_FILES_CHANGED, FRAME_INPUT_HAS_CAPTURE, FRAME_INPUT_HIDDEN, FRAME_INPUT_ROUTE_CHANGED,
    FRAME_INPUT_SHOWN, FRAME_INPUT_TEXT_EDITED, FRAME_INPUT_TEXT_SUBMITTED, FrameContext, TextSplice,
    WATCH_FLAG_VISIBLE, WatchEntry,
};
pub use nak_abi::nak_file::{
    DEFAULT_FRAME_ARENA_BYTES, DEFAULT_HEAP_BYTES, DEFAULT_STACK_BYTES, MAX_FRAME_ARENA_BYTES, MAX_HEAP_BYTES,
    MAX_STACK_BYTES,
};
pub use nak_abi::route::decode_percent;
pub use nak_abi::{icon, key};
pub use nak_ui::{
    BADGE_FONT_SIZE, BADGE_PADDING_X, BUTTON_FONT_SIZE, BUTTON_HEIGHT, ButtonState, CHECKBOX_SIZE,
    CHOICE_GROUP_SPACING, ColorInput, ColorPicker, Cursor, DISABLED_ALPHA, Ext, HEX_COLOR_BYTES, ICON_FONT_SIZE,
    IntoStyle, Paint, Palette, ResizeHandle, Role, SLIDER_HEIGHT, SLIDER_THUMB_SIZE, ScrollAlign, Select, SliderSteps,
    Style, TOGGLE_HEIGHT, TOGGLE_WIDTH, TextInput, TextInputBuffer, TextSource, Tone, Variant, VirtualList,
    VirtualRows, blend_opaque, child_id, hex, id, item_id, item_index, oklch, oklcha, premultiply, rgb, rgba, to_pixel,
    with_alpha,
};
pub use net::{navigate, replace_route};

#[doc(hidden)]
pub use nak_abi::nak_file::{NakManifestSection, calculate_app_id};

pub mod log;
pub mod net;

#[cfg(any(test, feature = "host-sim"))]
#[doc(hidden)]
pub mod host_sim;

/// One mebibyte in bytes (`1024 * 1024`), for sizing regions in `nak_main!` such as `frame_arena_size = 4 * MIB`.
pub const MIB: u32 = 1024 * 1024;
const ELEMENT_BYTES: u32 = size_of::<UiElement>() as u32;
const EXT_WORD_BYTES: u32 = size_of::<u32>() as u32;
const SIGNED_DIGITS: usize = U32_DIGITS + 1;
const FIRST_EXT_WORDS: u32 = MAX_EXT_RECORD_WORDS as u32;
const FIRST_USER_PALETTES: usize = 16;
const EXT_GROWTH: u32 = 4;
const STYLE_TAIL_WORD: usize = offset_of!(UiElement, corner_radius) / 4;
const A11Y_TAIL_WORD: usize = offset_of!(UiElement, role) / 4;
const _: () = assert!(
    offset_of!(UiElement, corner_radius) == 52
        && offset_of!(UiElement, border_width) == 54
        && offset_of!(UiElement, shadow_blur) == 55
        && offset_of!(UserPaletteInput, count) == size_of::<Palette>()
        && align_of::<UserPaletteInput>() == align_of::<Palette>()
);

static HEAP_OFFSET: AtomicU32 = AtomicU32::new(0);
static HEAP_SIZE: AtomicU32 = AtomicU32::new(0);
static HEAP_USED: AtomicU32 = AtomicU32::new(0);
static FRAME_GEN: AtomicU32 = AtomicU32::new(0);
static TEXT_SPLICE_OFFSET: AtomicU32 = AtomicU32::new(0);
static EVENTS_OFFSET: AtomicU32 = AtomicU32::new(0);
static EVENTS_COUNT: AtomicU32 = AtomicU32::new(0);
static EXT_INDEX: ExtIndex = ExtIndex::new();
static mut USER_PALETTES: Option<&'static KeptPalette> = None;
static mut FIRST_PALETTE_PLACES: MaybeUninit<[KeptPalette; FIRST_USER_PALETTES]> = MaybeUninit::uninit();

/// The UI builder passed to `render()` on each frame (`nak_ui::Ui<'static, ArenaSink>`).
/// Because the Host reads `text` slices after `render()` returns, pass temporary or stack strings
/// through `text_copy`, `format_args!`, or a tuple `TextSource`.
/// Passing the same mutable buffer in `App` or the heap to `text` twice in one frame shows its
/// final contents in both elements.
pub type Ui = nak_ui::Ui<'static, ArenaSink>;

/// The key `Ui::sink_mut` takes for an `ArenaSink`. Only `nak_sdk` can build one.
#[doc(hidden)]
pub struct SinkKey(());

/// Internal sink that writes a guest's frame output into the Host's shared Frame Arena.
/// Guest apps use `Ui` directly and cannot construct, copy or reach an `ArenaSink`. Each of the eight examples below
/// fails to compile.
#[doc = concat!("```compile_fail,E0507\n", include_str!("../compile_fail/copy_sink.rs"), "```")]
#[doc = concat!("```compile_fail,E0061\n", include_str!("../compile_fail/sink_without_key.rs"), "```")]
#[doc = concat!("```compile_fail,E0423\n", include_str!("../compile_fail/build_sink_key.rs"), "```")]
#[doc = concat!("```compile_fail,E0277\n", include_str!("../compile_fail/own_text_source.rs"), "```")]
#[doc = concat!("```compile_fail,E0277\n", include_str!("../compile_fail/own_text_source_by_ref.rs"), "```")]
#[doc = concat!("```compile_fail,E0119\n", include_str!("../compile_fail/own_text_source_by_ref_as_str.rs"), "```")]
#[doc = concat!("```compile_fail,E0277\n", include_str!("../compile_fail/own_into_style.rs"), "```")]
#[doc = concat!("```compile_fail,E0277\n", include_str!("../compile_fail/own_into_style_by_ref.rs"), "```")]
// Elements grow upward from the base and text plus ext records grow downward from the top until
// the two cursors meet.
#[doc(hidden)]
#[rustfmt::skip]
pub struct ArenaSink {
    low          : u32,
    high         : u32,
    ext_start    : u32,
    ext_len      : u32,
    ext_capacity : u32,
}

impl TextSink for ArenaSink {
    #[inline]
    fn borrow_text(&mut self, element: &mut UiElement, text: &str) -> bool {
        element.text_offset = text.as_ptr().addr() as u32;
        element.text_len = text.len() as u32;
        true
    }

    #[inline]
    fn write_text_copy(&mut self, element: &mut UiElement, text: &str) -> bool {
        let end = self.high;
        if !self.write_bytes_down(text) {
            return false;
        }
        element.text_offset = self.high;
        element.text_len = end - self.high;
        true
    }

    #[inline]
    fn write_text_fmt(&mut self, element: &mut UiElement, args: fmt::Arguments<'_>) -> bool {
        if self.high - self.low < ELEMENT_BYTES {
            return false;
        }
        let mut writer = ArenaWriter {
            start: self.low,
            end: self.high - ELEMENT_BYTES,
            written: 0,
        };
        if fmt::write(&mut writer, args).is_err() {
            return false;
        }
        let len = writer.written;
        self.high -= len;
        // @SAFETY ArenaWriter kept both ranges inside the free part of the committed Frame Arena
        // and copy tolerates overlap
        unsafe { ptr::copy(locate(self.low), locate(self.high), len as usize) };
        element.text_offset = self.high;
        element.text_len = len;
        true
    }

    // @PERF Inlined because with four TextPart variants LLVM otherwise left the loop as a call,
    // costing 43 extra instructions for a single-site tuple in dashboard
    #[inline(always)]
    fn write_text_parts(&mut self, element: &mut UiElement, parts: &[TextPart<'_>]) -> bool {
        let end = self.high;
        for part in parts.iter().rev() {
            let pushed = match *part {
                TextPart::Str(text) => self.write_bytes_down(text),
                TextPart::U32(value) => self.write_digits_down(value),
                TextPart::Char(character) => {
                    let mut sink = self.duplicate();
                    let pushed = sink.write_char_part_down(character);
                    *self = sink;
                    pushed
                }
                TextPart::I32(value) => {
                    let mut sink = self.duplicate();
                    let pushed = sink.write_i32_down(value);
                    *self = sink;
                    pushed
                }
            };
            if !pushed {
                self.high = end;
                return false;
            }
        }
        element.text_offset = self.high;
        element.text_len = end - self.high;
        true
    }

    #[inline]
    fn write_text_char(&mut self, element: &mut UiElement, character: char) -> bool {
        let end = self.high;
        if !self.write_char_down(character) {
            return false;
        }
        element.text_offset = self.high;
        element.text_len = end - self.high;
        true
    }

    #[inline]
    fn write_text_u32(&mut self, element: &mut UiElement, value: u32) -> bool {
        let end = self.high;
        if !self.write_digits_down(value) {
            return false;
        }
        element.text_offset = self.high;
        element.text_len = end - self.high;
        true
    }
}

impl ElementSink for ArenaSink {
    type Key = SinkKey;

    #[inline]
    fn write_element(&mut self, element: UiElement) -> bool {
        if self.high - self.low < ELEMENT_BYTES {
            return false;
        }
        let slot = locate(self.low).cast::<UiElement>();
        let tail_style = u32::from(element.corner_radius)
            | u32::from(element.border_width) << 16
            | u32::from(element.shadow_blur) << 24;
        let tail_a11y =
            u32::from(element.role) | u32::from(element.dir_level_side) << 8 | u32::from(element.a11y_flags) << 16;
        // @SAFETY low plus 64 is at most high inside the committed Frame Arena, and low stays
        // 8-byte aligned from frame_arena_offset plus FRAME_ELEMENTS_OFFSET
        // @PERF Packed 32-bit tail writes let LLVM emit word stores with no byte-store tail
        // alongside the guest `-max-store-memset=16` flag
        unsafe {
            (&raw mut (*slot).id).write(element.id);
            (&raw mut (*slot).parent_index).write(element.parent_index);
            (&raw mut (*slot).layout_flags).write(element.layout_flags);
            (&raw mut (*slot).text_offset).write(element.text_offset);
            (&raw mut (*slot).text_len).write(element.text_len);
            (&raw mut (*slot).width).write(element.width);
            (&raw mut (*slot).height).write(element.height);
            (&raw mut (*slot).padding).write(element.padding);
            (&raw mut (*slot).font_size).write(element.font_size);
            (&raw mut (*slot).gap).write(element.gap);
            (&raw mut (*slot).bg_color).write(element.bg_color);
            (&raw mut (*slot).border_color).write(element.border_color);
            (&raw mut (*slot).text_color).write(element.text_color);
            slot.cast::<u32>().add(STYLE_TAIL_WORD).write(tail_style);
            (&raw mut (*slot).ext_index).write(element.ext_index);
            slot.cast::<u32>().add(A11Y_TAIL_WORD).write(tail_a11y);
        }
        self.low += ELEMENT_BYTES;
        true
    }

    #[inline]
    fn read_element_link(&self, index: u32, count: u32) -> (u32, u32) {
        debug_assert!(index < count);
        let slot = locate(self.low - (count - index) * ELEMENT_BYTES).cast::<UiElement>();
        // @SAFETY The slot of an element written in this frame lies below `low` inside the committed Frame Arena
        unsafe {
            (
                (&raw const (*slot).parent_index).read(),
                (&raw const (*slot).layout_flags).read(),
            )
        }
    }

    #[inline]
    fn borrow_picture(&mut self, element: &mut UiElement, bytes: &[u8]) -> bool {
        element.text_offset = bytes.as_ptr().addr() as u32;
        element.text_len = bytes.len() as u32;
        true
    }

    #[inline(always)]
    fn ext_table(&self) -> &[u32] {
        if self.ext_len == 0 {
            return &[];
        }
        // @SAFETY ext_start is 4-byte aligned inside the committed Frame Arena with ext_len
        // initialized words, and nothing mutates the table while this slice lives
        unsafe { core::slice::from_raw_parts(locate(self.ext_start).cast(), self.ext_len as usize) }
    }

    // @PERF Inlined so per-element paint lookups inside guest loops check ext_len in registers
    #[inline(always)]
    fn find_ext_index(&self, record: &[u32]) -> u32 {
        if self.ext_len == 0 {
            return 0;
        }
        EXT_INDEX.find(self.ext_table(), record)
    }

    // @PERF Operates on a local copy of ArenaSink so guest loops do not spill Ui fields to the
    // stack across an out-of-line call
    #[inline(always)]
    fn write_ext(&mut self, record: &[u32]) -> u32 {
        let mut sink = self.duplicate();
        let ext_index = sink.write_ext_record(record);
        *self = sink;
        ext_index
    }

    fn read_text_splice(&self) -> Option<TextSpliceInput<'_>> {
        // @SAFETY ArenaSink lives only during run_frame while the input region written by the Host stays immutable
        unsafe { read_frame_splice() }
    }

    fn find_changed_value(&self, id: u64) -> Option<u32> {
        let [offset, count] = [&EVENTS_OFFSET, &EVENTS_COUNT].map(|stored| stored.load(Ordering::Relaxed));
        // @SAFETY ArenaSink lives only during run_frame, which stored the place of the events the Host wrote for this
        // frame, and the guest does not write the input region
        find_value(unsafe { read_input_slice(offset, count) }, id)
    }

    fn write_sqe(&mut self, sqe: Sqe) -> bool {
        net::submit(sqe)
    }

    #[inline]
    fn mark_root(&mut self, element_count: u32) {
        let first = locate(self.low - element_count * ELEMENT_BYTES).cast::<UiElement>();
        // @SAFETY into_sink calls mark_root only when element_count is at least 1, so element 0 was
        // already written at low minus element_count times ELEMENT_BYTES inside the Frame Arena
        unsafe { (&raw mut (*first).parent_index).write(u32::MAX) };
    }
}

impl ArenaSink {
    // @PERF A bitwise copy, as a Copy type gets. Field by field the copy kept `write_virtual_grid` of dashboard
    // out of `nak_render` and grew its code by 1380 bytes.
    #[inline(always)]
    fn duplicate(&self) -> ArenaSink {
        // @SAFETY ArenaSink holds five u32 cursors and does not implement Drop, so a second copy does not free memory
        unsafe { ptr::read(self) }
    }

    #[inline(never)]
    fn write_ext_record(&mut self, record: &[u32]) -> u32 {
        if count_ext_record_words(record) != Some(record.len()) {
            return 0;
        }
        let ext_index = EXT_INDEX.find(self.ext_table(), record);
        if ext_index != 0 {
            return ext_index;
        }
        let len = self.ext_len + record.len() as u32;
        if len > self.ext_capacity && !self.grow_ext_table() {
            return 0;
        }
        // @SAFETY ext_start is 4-byte aligned inside the committed Frame Arena and grow_ext_table
        // guarantees ext_capacity >= len (record.len() <= MAX_EXT_RECORD_WORDS <= FIRST_EXT_WORDS)
        unsafe {
            let end = locate(self.ext_start).cast::<u32>().add(self.ext_len as usize);
            ptr::copy_nonoverlapping(record.as_ptr(), end, record.len());
        }
        let ext_index = self.ext_len + 1;
        EXT_INDEX.insert(record, ext_index);
        self.ext_len = len;
        ext_index
    }

    #[inline]
    fn write_bytes_down(&mut self, text: &str) -> bool {
        if text.len() > self.calculate_free_text_bytes() as usize {
            return false;
        }
        self.high -= text.len() as u32;
        // @SAFETY the len bytes below the old high lie inside the free part of the committed Frame
        // Arena and copy tolerates any overlap
        unsafe { ptr::copy(text.as_ptr(), locate(self.high), text.len()) };
        true
    }

    fn write_raw_down(&mut self, bytes: &[u8]) -> Option<u32> {
        if bytes.len() > self.calculate_free_text_bytes() as usize {
            return None;
        }
        self.high -= bytes.len() as u32;
        // @SAFETY the len bytes below the old high lie inside the free part of the committed Frame Arena, and a body
        // borrowed from the arena is copied with an overlap that copy tolerates
        unsafe { ptr::copy(bytes.as_ptr(), locate(self.high), bytes.len()) };
        Some(self.high)
    }

    fn rewind(&mut self, high: u32) {
        self.high = high;
    }

    // @PERF Out-of-line like write_i32_down so mixed number and string tuples in write_text_parts
    // fold cleanly at call sites (115 instructions fewer per frame in showcase)
    #[inline(never)]
    fn write_char_part_down(&mut self, character: char) -> bool {
        self.write_char_down(character)
    }

    // @PERF Encodes UTF-8 by hand because copying a runtime length links memmove into the guest
    #[inline]
    fn write_char_down(&mut self, character: char) -> bool {
        let code = u32::from(character);
        let len = character.len_utf8() as u32;
        if self.calculate_free_text_bytes() < len {
            return false;
        }
        self.high -= len;
        let lead = match len {
            1 => code,
            2 => 0xC0 | code >> 6,
            3 => 0xE0 | code >> 12,
            _ => 0xF0 | code >> 18,
        };
        // @SAFETY the check above keeps len free bytes below the old high in the Frame Arena
        unsafe { locate(self.high).write(lead as u8) };
        for index in 1..len {
            let continuation = 0x80 | (code >> (6 * (len - 1 - index))) & 0x3F;
            // @SAFETY index is below len, inside the bytes verified above
            unsafe { locate(self.high + index).write(continuation as u8) };
        }
        true
    }

    #[inline(never)]
    fn write_i32_down(&mut self, value: i32) -> bool {
        self.write_digits_down(value.unsigned_abs()) && (value >= 0 || self.write_bytes_down("-"))
    }

    #[inline]
    fn write_digits_down(&mut self, mut value: u32) -> bool {
        if self.calculate_free_text_bytes() < U32_DIGITS as u32 {
            return false;
        }
        loop {
            self.high -= 1;
            // @SAFETY ten free bytes were verified above inside the committed Frame Arena, and a
            // u32 has at most ten decimal digits
            unsafe { locate(self.high).write(b'0' + (value % 10) as u8) };
            value /= 10;
            if value == 0 {
                return true;
            }
        }
    }

    #[inline]
    fn calculate_free_text_bytes(&self) -> u32 {
        (self.high - self.low).saturating_sub(ELEMENT_BYTES)
    }

    // @INVARIANT ext_index is 1-based from ext_start, so copying into a larger downward block keeps
    // every previously issued index valid while leaving the old block inside frame_bytes_used
    fn grow_ext_table(&mut self) -> bool {
        let capacity = match self.ext_capacity {
            0 => FIRST_EXT_WORDS,
            MAX_EXT_WORDS => return false,
            capacity => (capacity * EXT_GROWTH).min(MAX_EXT_WORDS),
        };
        let bytes = capacity * EXT_WORD_BYTES + (self.high & (EXT_WORD_BYTES - 1));
        if bytes > self.calculate_free_text_bytes() {
            return false;
        }
        self.high -= bytes;
        if self.ext_len > 0 {
            // @SAFETY the new block lies below the old high inside the free part of the committed
            // Frame Arena and does not overlap the old table at or above the old high
            unsafe {
                ptr::copy_nonoverlapping(
                    locate(self.ext_start).cast::<u32>(),
                    locate(self.high).cast::<u32>(),
                    self.ext_len as usize,
                );
            }
        }
        self.ext_start = self.high;
        self.ext_capacity = capacity;
        true
    }
}

/// Fixed-capacity UTF-8 text buffer for a text input, stored in your `App` struct.
/// Pass `&mut app.buffer` to `Ui::text_field`, `Ui::text_area`, or `Ui::text_input` to receive
/// user edits, and read its contents with `as_str`. Calling `set` or `clear` in the same frame
/// overrides the user's edit.
/// Keep `App` zero-initialized when it holds a large buffer, otherwise the entire `App` struct is
/// embedded into the `.nak` file.
#[repr(C, align(4))]
pub struct TextBuffer<const N: usize> {
    len: u32,
    bytes: [u8; N],
    wrote_gen: u32,
}

impl<const N: usize> TextBuffer<N> {
    /// Creates an empty `N`-byte buffer (`N == 0` fails to compile), usable in a `const` initializer of the `App`.
    pub const fn new() -> Self {
        const {
            assert!(N > 0 && N <= u32::MAX as usize);
            assert!(offset_of!(Self, bytes) == TEXT_INPUT_HEADER_BYTES);
        }
        Self {
            len: 0,
            bytes: [0; N],
            wrote_gen: 0,
        }
    }

    /// Creates an `N`-byte buffer holding `text` (`text.len() > N` fails to compile), which puts the `App` into `.data`.
    #[expect(clippy::indexing_slicing, reason = "the assert holds source.len() at most N")]
    pub const fn from_text(text: &str) -> Self {
        let source = text.as_bytes();
        assert!(source.len() <= N, "the text of a TextBuffer is longer than N bytes");
        let mut buffer = Self::new();
        let mut index = 0;
        while index < source.len() {
            buffer.bytes[index] = source[index];
            index += 1;
        }
        buffer.len = source.len() as u32;
        buffer
    }

    /// Current UTF-8 byte length of the buffer.
    pub fn len(&self) -> usize {
        (self.len as usize).min(N)
    }

    /// Returns `true` when the buffer is empty.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The text of the buffer. `Ui::text` writes its address and length with no copy, so a change of the buffer later in the
    /// same frame shows in that element too, and `Ui::text_copy` keeps the text of the moment.
    pub fn as_str(&self) -> &str {
        // @SAFETY set and apply_splice keep the first len bytes valid UTF-8 cut on a character boundary, and nothing else
        // writes them
        unsafe { core::str::from_utf8_unchecked(&self.bytes[..self.len()]) }
    }

    /// Clears the buffer.
    pub fn clear(&mut self) {
        self.set("");
    }

    /// Replaces the text of the buffer with `text`, cut to the last UTF-8 character boundary within `N` bytes.
    pub fn set(&mut self, text: &str) {
        let len = text.floor_char_boundary(N);
        #[expect(
            clippy::indexing_slicing,
            reason = "floor_char_boundary keeps len within N and text.len()"
        )]
        self.bytes[..len].copy_from_slice(&text.as_bytes()[..len]);
        self.len = len as u32;
        self.wrote_gen = FRAME_GEN.load(Ordering::Relaxed);
    }

    fn apply_splice_in_frame(&mut self, splice: &nak_abi::frame::TextSplice, inserted: &str, frame_gen: u32) {
        if self.wrote_gen == frame_gen || self.len != splice.base_len {
            return;
        }
        let len = self.len();
        let text = self.as_str();
        let start = splice.start as usize;
        let end = start.saturating_add(splice.removed as usize);
        let fits = end <= len
            && text.is_char_boundary(start)
            && text.is_char_boundary(end)
            && len - (end - start) + inserted.len() <= N;
        if !fits {
            return;
        }
        let inserted_end = start + inserted.len();
        self.bytes.copy_within(end..len, inserted_end);
        self.bytes[start..inserted_end].copy_from_slice(inserted.as_bytes());
        self.len = (len - (end - start) + inserted.len()) as u32;
        self.wrote_gen = frame_gen;
    }
}

impl<const N: usize> TextInputBuffer for TextBuffer<N> {
    fn address(&self) -> u32 {
        ptr::from_ref(self).addr() as u32
    }

    fn capacity(&self) -> u32 {
        N as u32
    }

    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn apply_splice(&mut self, splice: &nak_abi::frame::TextSplice, inserted: &str) {
        self.apply_splice_in_frame(splice, inserted, FRAME_GEN.load(Ordering::Relaxed));
    }

    fn as_str(&self) -> &str {
        TextBuffer::as_str(self)
    }

    fn set(&mut self, text: &str) {
        TextBuffer::set(self, text);
    }
}

/// Color (`0xRRGGBBAA`) and hex-field buffer for `Ui::color_picker`, stored in `App`.
pub struct PickedColor {
    rgba: u32,
    hex: TextBuffer<HEX_COLOR_BYTES>,
}

impl PickedColor {
    /// Creates the color `rgba`, a `0xRRGGBBAA`, usable in a `const` initializer of the `App`.
    pub const fn from_rgba(rgba: u32) -> Self {
        Self {
            rgba,
            hex: TextBuffer::new(),
        }
    }

    /// The color as `0xRRGGBBAA`.
    pub const fn rgba(&self) -> u32 {
        self.rgba
    }

    /// Replaces the color with `rgba`. The hex field follows at the next `Ui::color_picker` unless it has the focus.
    pub const fn set_rgba(&mut self, rgba: u32) {
        self.rgba = rgba;
    }
}

impl ColorInput for PickedColor {
    type Hex = TextBuffer<HEX_COLOR_BYTES>;

    fn rgba_mut(&mut self) -> &mut u32 {
        &mut self.rgba
    }

    fn hex_mut(&mut self) -> &mut Self::Hex {
        &mut self.hex
    }
}

impl<const N: usize> AsRef<str> for TextBuffer<N> {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl<const N: usize> Default for TextBuffer<N> {
    fn default() -> Self {
        Self::new()
    }
}

/// What happened since the previous `render()`, as the Host wrote it for this frame. Reading `Frame` costs no extra
/// wake. Viewport size and hover queries live on `Ui` (`Ui::viewport_width`, `Ui::viewport_height`, `Ui::is_hovered`)
/// because asking them tells the Host when to run `render()` again. A pixel canvas takes its size in device pixels from
/// `WatchEntry::dev_inner_width` and `dev_inner_height`.
///
/// Only `nak_main!` hands one out, borrowed for one call of `render`, so `events`, `watches`, `find_watch`,
/// `committed_text`, `locale`, `submitted_id`, and `sync_text` read the input region the Host wrote for that frame.
#[repr(transparent)]
pub struct Frame(FrameContext);

impl Frame {
    /// Returns `true` during the first call of `render` for this guest instance, and `false` on every later frame.
    #[inline]
    pub fn is_first_frame(&self) -> bool {
        FRAME_GEN.load(Ordering::Relaxed) == 1
    }

    /// Whether dark mode is active (`ENV_DARK`). Follows **Theme for apps** in `about:settings` while that theme
    /// applies to this app, and the `nak` theme otherwise.
    #[inline]
    pub fn uses_dark_mode(&self) -> bool {
        self.0.env_flags & ENV_DARK != 0
    }

    /// Returns the palette picked under **Theme for apps** in `about:settings`, or `None` when that setting is off or
    /// the user chose to keep this app's colors.
    ///
    /// ```
    /// # use nak_sdk::{Frame, Ui};
    /// fn render(frame: &Frame, ui: &mut Ui) {
    ///     if let Some(palette) = frame.user_palette() {
    ///         ui.palette = palette;
    ///     }
    ///     // Emit the page with ui.palette.
    /// }
    /// ```
    ///
    /// `nak` draws a frame that calls `user_palette()` as written and translates every other frame. Call it from the
    /// app's `render` function, because a library calling it disables translation for the entire app.
    ///
    /// The colors behind a returned reference stay the same when the user picks a different theme, and the next call
    /// returns a new reference. The first 16 distinct palettes live in static storage and use no Persistent App Heap
    /// space. Each later one takes 72 bytes of the heap. When the heap is full, the call returns `None` and `nak`
    /// translates the frame.
    pub fn user_palette(&self) -> Option<&'static Palette> {
        if self.0.input_flags & FRAME_INPUT_USER_PALETTE == 0 {
            return None;
        }
        let right_click_bytes = if self.0.input_flags & FRAME_INPUT_RIGHT_CLICK == 0 {
            0
        } else {
            size_of::<RightClickInput>() as u32
        };
        let end = self.0.frame_arena_offset + self.0.frame_arena_size - right_click_bytes;
        // @SAFETY Only `run_frame` builds a `Frame`, for a Host-written frame with `FRAME_INPUT_USER_PALETTE` and a
        // 4-byte-aligned block of at least 17 palette colors ending at `end`, with the count in its last word.
        let palette = unsafe {
            let count = locate(end - 4).cast::<u32>().read();
            locate(end - 4 * (count + 1)).cast::<Palette>().read()
        };
        let palette = keep_palette(palette)?;
        // @SAFETY A guest runs on one thread, and run_frame stored the FrameContext of this frame, which `render` does not
        // borrow
        unsafe { (*(&raw const log::FRAME_CONTEXT).read()).output_flags |= FRAME_OUTPUT_USER_PALETTE };
        Some(palette)
    }

    /// Whether high contrast is requested, `ENV_HIGH_CONTRAST` of this frame.
    #[inline]
    pub fn uses_high_contrast(&self) -> bool {
        self.0.env_flags & ENV_HIGH_CONTRAST != 0
    }

    /// Whether reduced motion is requested, `ENV_REDUCED_MOTION` of this frame.
    #[inline]
    pub fn uses_reduced_motion(&self) -> bool {
        self.0.env_flags & ENV_REDUCED_MOTION != 0
    }

    /// The `id` of the pointer target the left button pressed since the previous `render()`, or `0`. The target is the
    /// element under the pointer drawn last among those that take the pointer, and reads `0` when its `id` is `0` or
    /// `DISABLED_ID`, so a press on a child target leaves its parent unclicked.
    #[inline]
    pub fn clicked_id(&self) -> u64 {
        self.0.clicked_id
    }

    /// Returns `true` if the Host dismissed top layer `id` since the previous `render()` (via an outside click or `Esc`).
    /// Guests that track open popovers, menus, or modals in `App` should clear that state when this returns `true`.
    pub fn is_dismissed(&self, id: u64) -> bool {
        (self.events().iter())
            .filter_map(InputEvent::dismissed)
            .any(|event| event.id() == id)
    }

    /// Id of the currently focused text input or control, or `0` if none has focus.
    #[inline]
    pub fn focused_id(&self) -> u64 {
        self.0.focused_id
    }

    /// The `id` of the pointer target held down by the primary button when the Host built this frame, or `0` when that
    /// target has an `id` of `0` or `DISABLED_ID`, or when the button is up. Already `0` on the frame whose `events`
    /// deliver the button release.
    #[inline]
    pub fn pressed_id(&self) -> u64 {
        self.0.pressed_id
    }

    /// The `id` of the element with `Style::takes_right_click` that a right press, the `Menu` key or `Shift+F10` reached
    /// since the previous `render()`, or `0`. The Host sets it on the press or key, as it sets `clicked_id`.
    #[inline]
    pub fn right_clicked_id(&self) -> u64 {
        self.read_right_click().right_clicked_id
    }

    /// The `id` of the element with `Style::takes_right_click` that the right button holds down, or `0`. Already `0` on
    /// the frame whose `events` deliver the release.
    #[inline]
    pub fn right_pressed_id(&self) -> u64 {
        self.read_right_click().right_pressed_id
    }

    /// Whether the context menu of the element `id` is open, from its right click until the Host closes it. Write the menu
    /// with `Ui::context_menu` while this returns `true`. The Host closes it on a press outside it, on `Esc`, on
    /// activating one of its items, on a new right click, and on the first frame that does not write it.
    #[inline]
    pub fn is_context_menu_open(&self, id: u64) -> bool {
        id != 0 && self.read_right_click().context_menu_id == id
    }

    /// Updates `selected` and `is_open` for the `Ui::select` with `id` over `count` labels, returning `true` when the
    /// selection changes. Clicking the trigger toggles the dropdown, clicking an option selects it and closes the
    /// dropdown, and an outside press or `Esc` closes it. Call this at the top of `render()`. Returns `false` for `0`
    /// or `DISABLED_ID`.
    pub fn update_select(&self, id: u64, count: usize, selected: &mut usize, is_open: &mut bool) -> bool {
        let clicked_id = self.clicked_id();
        if id == 0 || id == DISABLED_ID {
            return false;
        }
        if self.is_dismissed(select_list_id(id)) {
            *is_open = false;
        }
        if clicked_id == id {
            *is_open = !*is_open;
            return false;
        }
        if clicked_id == 0 || !*is_open {
            return false;
        }
        let Some(index) = (0..count).find(|&index| clicked_id == option_id(id, index as u32)) else {
            return false;
        };
        *is_open = false;
        mem::replace(selected, index) != index
    }

    /// The id of the text input where Enter was pressed, or Ctrl+Enter in a text area, since the previous `render()`, or 0.
    /// The Host always sends pending edits in an earlier frame before Enter, so the field's `TextBuffer` already holds the
    /// submitted text when this returns its id.
    #[inline]
    pub fn submitted_id(&self) -> u64 {
        if self.0.input_flags & FRAME_INPUT_TEXT_SUBMITTED == 0 {
            return 0;
        }
        // @SAFETY Only run_frame constructs Frame for the active render call, so the input region lives for self
        unsafe { read_frame_splice() }.map_or(0, |input| input.splice.field_id)
    }

    /// Applies the user's edit in field `id` since the previous `render()` into `buffer`.
    /// Call this at the top of `render()` only when you read `buffer` before emitting its `Ui::text_field` or
    /// `Ui::text_area` (such as a live search filter or a header button checking `buffer.is_empty()`). Fields read only on
    /// `submitted_id()` or clicks need no call, because `Ui::text_field` syncs automatically and edits arrive before submit.
    #[inline]
    pub fn sync_text(&self, id: u64, buffer: &mut impl TextInputBuffer) {
        if self.0.input_flags & FRAME_INPUT_TEXT_EDITED == 0 {
            return;
        }
        // @SAFETY Only run_frame constructs Frame for the active render call, so the input region lives for self
        if let Some(input) = unsafe { read_frame_splice() }
            && input.splice.field_id == id
        {
            buffer.apply_splice(&input.splice, input.inserted);
        }
    }

    /// The route of the app, the path after its `/<slug>` with the query and the fragment, such as `/level?x=1#top`. It
    /// starts with `/` and stays valid until `render` returns.
    #[inline]
    pub fn route(&self) -> &str {
        self.read_input_text(self.0.route_offset, self.0.route_len)
    }

    /// The path of `route`, the text before its first `?` or `#`.
    #[inline]
    pub fn route_path(&self) -> &str {
        split_route(self.route()).path
    }

    /// The fragment of `route` after its first `#`, still percent-encoded, or `None` when the route does not hold a `#`.
    #[inline]
    pub fn route_fragment(&self) -> Option<&str> {
        split_route(self.route()).fragment
    }

    /// The `key=value` pairs of the query of `route`, split on `&`, with both halves still percent-encoded for
    /// `decode_percent`. A pair without `=` has an empty value.
    #[inline]
    pub fn query_params(&self) -> impl Iterator<Item = (&str, &str)> {
        split_query_params(split_route(self.route()).query.unwrap_or_default())
    }

    /// Whether the route changed since the previous `render()`, a change of only the fragment included, or a link to the
    /// address on screen asks the app to go back to its first state, `FRAME_INPUT_ROUTE_CHANGED`.
    #[inline]
    pub fn is_route_changed(&self) -> bool {
        self.0.input_flags & FRAME_INPUT_ROUTE_CHANGED != 0
    }

    /// The events of the input region of this frame, oldest first.
    #[inline]
    pub fn events(&self) -> &[InputEvent] {
        // @SAFETY Only run_frame makes a Frame, for the frame the Host wrote with events_count aligned events at
        // events_offset inside the input region, and the slice lives no longer than that call of render
        unsafe { read_input_slice(self.0.events_offset, self.0.events_count) }
    }

    /// Returns the new value the Host computed for control `id` in this frame (thousandths `0..=1000` for a slider), or
    /// `None` if it did not change. `Ui::slider` and `Ui::slider_steps` write it into the guest's variable before
    /// drawing, so call this only when you need the value earlier in `render`.
    #[inline]
    pub fn find_changed_value(&self, id: u64) -> Option<u32> {
        find_value(self.events(), id)
    }

    /// The boxes of the watched elements after the last layout of the Host, in the order of the elements.
    #[inline]
    pub fn watches(&self) -> &[WatchEntry] {
        // @SAFETY Only run_frame makes a Frame, for the frame the Host wrote with watch_count aligned entries at
        // watch_offset inside the input region, and the slice lives no longer than that call of render
        unsafe { read_input_slice(self.0.watch_offset, self.0.watch_count) }
    }

    /// Finds the `WatchEntry` of element `id` from the last Host layout, or `None` in the first frame and in the frame that
    /// first watches `id`.
    #[inline]
    pub fn find_watch(&self, id: u64) -> Option<&WatchEntry> {
        self.watches().iter().find(|entry| entry.id == id)
    }

    /// The text of `event` when it is an `EVENT_TEXT_COMMITTED`, valid until `render` returns.
    #[inline]
    pub fn committed_text(&self, event: &InputEvent) -> Option<&str> {
        let text = event.text_committed()?;
        Some(self.read_input_text(text.text_offset, text.text_len))
    }

    /// The BCP 47 tag of the language of the computer, such as `en-US`, or `""` when the Host does not know it. It stays
    /// valid until `render` returns.
    #[inline]
    pub fn locale(&self, environment: &EnvironmentEvent) -> &str {
        self.read_input_text(environment.locale_offset, environment.locale_len)
    }

    /// Reads a UTF-8 slice from the frame's input region.
    /// Returns an empty string if the range falls outside the input region or holds no whole characters of UTF-8. The slice
    /// stays valid until `render` returns, so `Ui::text` can reference it with no copy.
    // @PERF Out of line, because the check of the UTF-8 inlined into the event loop of DOOM left its Timedemo 0.5 to 7 %
    // slower
    #[doc(hidden)]
    #[inline(never)]
    pub fn read_input_text(&self, offset: u32, len: u32) -> &str {
        let input_base = self.0.calculate_input_base();
        let arena_end = self.0.frame_arena_offset + self.0.frame_arena_size;
        if len == 0 || offset < input_base || offset > arena_end || len > arena_end - offset {
            return "";
        }
        // @SAFETY Only run_frame makes a Frame, so the range lies inside the input region the Host wrote, and the slice
        // lives no longer than that call of render
        let bytes = unsafe { core::slice::from_raw_parts(locate(offset), len as usize) };
        core::str::from_utf8(bytes).unwrap_or("")
    }

    /// Microseconds since `nak` started, in whole milliseconds. It never goes back, and `Ui::request_redraw_at` takes a
    /// time on the same clock.
    #[inline]
    pub fn timestamp_us(&self) -> u64 {
        self.0.timestamp_us
    }

    /// Milliseconds since 1970-01-01 UTC when the Host built this frame. It can go back when the clock of the computer
    /// is set.
    #[inline]
    pub fn wall_clock_ms(&self) -> u64 {
        self.0.wall_clock_ms
    }

    /// The `FRAME_INPUT_*` bits.
    #[inline]
    pub fn input_flags(&self) -> u32 {
        self.0.input_flags
    }

    /// Whether the window does not show this View, `FRAME_INPUT_HIDDEN`.
    #[inline]
    pub fn is_hidden(&self) -> bool {
        self.0.is_hidden()
    }

    /// The `key::MOD_*` keys held when the Host built this frame.
    #[inline]
    pub fn modifiers(&self) -> u16 {
        self.0.modifiers
    }

    /// Whether the key at `scancode`, a `key::*` HID usage, is held while this View receives the keys.
    #[inline]
    pub fn is_scancode_down(&self, scancode: u8) -> bool {
        self.0.is_scancode_down(scancode)
    }

    /// One bit for each `key::*` scancode held while this View receives the keys, scancode `n` at bit `n % 64` of
    /// word `n / 64`.
    #[inline]
    pub fn scancodes_down(&self) -> [u64; 4] {
        self.0.scancodes_down
    }

    /// The logical pixel of the pointer relative to the View when the Host built the frame, rounded down, or -1 outside
    /// it. During the drag of a `Style::draggable` element it follows the pointer past the edges of the View, where it
    /// can be negative. Under `FRAME_INPUT_HAS_CAPTURE` it is the point where the pointer was locked, and the motion
    /// arrives in `PointerEvent`.
    #[inline]
    pub fn pointer_x(&self) -> i16 {
        self.0.pointer_x
    }

    /// Like `pointer_x`, on the vertical axis.
    #[inline]
    pub fn pointer_y(&self) -> i16 {
        self.0.pointer_y
    }

    fn read_right_click(&self) -> RightClickInput {
        let bytes = size_of::<RightClickInput>() as u32;
        if self.0.input_flags & FRAME_INPUT_RIGHT_CLICK == 0 || self.0.host_input_bytes < bytes {
            return RightClickInput::default();
        }
        let arena_end = self.0.frame_arena_offset + self.0.frame_arena_size;
        // @SAFETY Only run_frame makes a Frame, for the frame the Host wrote with FRAME_INPUT_RIGHT_CLICK and an aligned
        // RightClickInput in the last bytes of the input region, which the guest does not write
        unsafe { locate(arena_end - bytes).cast::<RightClickInput>().read() }
    }
}

/// `context` points at the `FrameContext` at `frame_arena_offset`, called once per frame by the Host.
#[doc(hidden)]
pub unsafe fn run_frame(context: *mut FrameContext, render: impl FnOnce(&Frame, &mut Ui)) {
    EXT_INDEX.clear();
    // @SAFETY the caller guarantees context points at the FrameContext inside the committed Frame Arena. `render`
    // borrows a copy, since the panic handler writes the list of the frame through context while `render` still runs
    let frame = &Frame(unsafe { context.read() });
    HEAP_OFFSET.store(frame.0.heap_offset, Ordering::Relaxed);
    HEAP_SIZE.store(frame.0.heap_size, Ordering::Relaxed);
    let frame_gen = next_frame_gen(FRAME_GEN.load(Ordering::Relaxed));
    FRAME_GEN.store(frame_gen, Ordering::Relaxed);
    let usable_end = frame.0.calculate_input_base();
    let has_splice = frame.0.input_flags & (FRAME_INPUT_TEXT_EDITED | FRAME_INPUT_TEXT_SUBMITTED) != 0
        && frame.0.host_input_bytes as usize >= size_of::<nak_abi::frame::TextSplice>();
    TEXT_SPLICE_OFFSET.store(if has_splice { usable_end } else { 0 }, Ordering::Relaxed);
    EVENTS_OFFSET.store(frame.0.events_offset, Ordering::Relaxed);
    EVENTS_COUNT.store(frame.0.events_count, Ordering::Relaxed);
    let sink = ArenaSink {
        low: frame.0.frame_arena_offset + FRAME_ELEMENTS_OFFSET,
        high: usable_end,
        ext_start: 0,
        ext_len: 0,
        ext_capacity: 0,
    };
    // @SAFETY A guest runs on one thread, and only the handles of `net` read the time and write the hook
    unsafe {
        // The ABI gives this line to the guest, so a Host can hand it over with the bits of an earlier frame
        (*context).output_flags = 0;
        (&raw mut log::FRAME_CONTEXT).write(context);
        (&raw mut net::FRAME_US).write(frame.0.timestamp_us);
        if let Some(start_frame) = (&raw const net::START_FRAME).read() {
            // @SAFETY context is the FrameContext of this frame, and `render` borrows a copy of it
            start_frame(context);
        }
    }
    let mut ui = Ui::new(sink, &frame.0);
    render(frame, &mut ui);
    let element_count = ui.element_count();
    let overflow = if ui.has_overflowed() {
        FRAME_OUTPUT_ARENA_OVERFLOW
    } else {
        0
    };
    let redraw = if ui.has_requested_redraw() {
        FRAME_OUTPUT_REQUEST_REDRAW
    } else {
        0
    };
    let capture = if ui.has_requested_capture() {
        FRAME_OUTPUT_REQUEST_CAPTURE
    } else {
        0
    };
    let hover_wake = if ui.has_requested_hover_wake() {
        FRAME_OUTPUT_HOVER_WAKE
    } else {
        0
    };
    let output_flags = overflow | redraw | capture | hover_wake;
    let redraw_at_us = ui.requested_redraw_at();
    let wake_at_us = ui.requested_wake_at();
    let requested_focus = ui.requested_focus();
    let [title_offset, title_len] = ui.requested_title();
    let [[valid_w_min, valid_w_end], [valid_h_min, valid_h_end]] = ui.valid_ranges();
    let sink = ui.into_sink();
    // @SAFETY context is the FrameContext of this frame, and `render` borrowed a copy of it
    unsafe {
        (*context).output_flags |= output_flags;
        (*context).element_count = element_count;
        (*context).frame_bytes_used = usable_end - sink.high;
        (*context).redraw_at_us = redraw_at_us;
        (*context).wake_at_us = wake_at_us;
        (*context).ext_offset = sink.ext_start;
        (*context).ext_count = sink.ext_len;
        (*context).requested_focus_id = requested_focus;
        (*context).title_offset = title_offset;
        (*context).title_len = title_len.min(u32::from(u16::MAX)) as u16;
        (*context).valid_w_min = valid_w_min;
        (*context).valid_w_end = valid_w_end;
        (*context).valid_h_min = valid_h_min;
        (*context).valid_h_end = valid_h_end;
    }
    // @SAFETY A guest runs on one thread, and only `net::submit` writes the hook
    if let Some(finish_frame) = unsafe { (&raw const net::FINISH_FRAME).read() } {
        // @SAFETY context is the FrameContext of this frame, and `render` borrowed a copy of it
        unsafe { finish_frame(context) };
    }
}

/// Allocates `size` bytes with alignment `align` from the Persistent App Heap, returning `None`
/// if `align` is non-power-of-two or the heap is full.
/// Heap allocations persist across frames for the lifetime of the guest instance and are never
/// freed. Prefer `heap_alloc_slice` for safe typed slices.
pub fn heap_alloc(size: u32, align: u32) -> Option<*mut u8> {
    if !align.is_power_of_two() {
        return None;
    }
    let base = HEAP_OFFSET.load(Ordering::Relaxed);
    let start = (base + HEAP_USED.load(Ordering::Relaxed)).checked_next_multiple_of(align)?;
    let end = start.checked_add(size)?;
    if end > base + HEAP_SIZE.load(Ordering::Relaxed) {
        return None;
    }
    HEAP_USED.store(end - base, Ordering::Relaxed);
    Some(locate(start))
}

/// Allocates and initializes a slice of `len` copies of `fill` in the Persistent App Heap,
/// returning `None` if the heap is full.
/// Store the returned `&'static mut [T]` in `App` (starting from `&mut []`) so the guest
/// allocates it once.
pub fn heap_alloc_slice<T: Copy>(len: usize, fill: T) -> Option<&'static mut [T]> {
    let size = u32::try_from(size_of::<T>().checked_mul(len)?).ok()?;
    let start = heap_alloc(size, align_of::<T>() as u32)?.cast::<T>();
    for index in 0..len {
        // @SAFETY heap_alloc handed out size bytes aligned for T, which hold len values of T
        unsafe { start.add(index).write(fill) };
    }
    // @SAFETY all len values were initialized above and heap_alloc never hands these bytes out
    // again, making this the sole reference to them
    Some(unsafe { core::slice::from_raw_parts_mut(start, len) })
}

/// Declares the guest entry point (`nak_render`), panic handler (`GuestPanic`), and
/// `.nak_manifest` section. Call once per guest binary.
/// `nak_main!(render)` registers `fn(&Frame, &mut Ui)`. Passing a state type and constant
/// initializer after `render` holds one instance across frames and passes `&mut App` as the third
/// argument to `render` (see `guests/README.md` for examples).
/// Non-zero initializers place the entire `App` symbol into `.data` in the `.nak` image, so zero-initialize any `App`
/// holding a large `TextBuffer` or array and set non-zero defaults when `frame.is_first_frame()` is `true`.
/// Optional trailing region overrides accept `stack_size` (default 256 KB, max 4 MB),
/// `frame_arena_size` (default 1 MB, at least 64 KB, max 16 MB), `heap_size` (default 1 MB, max 64 MB), and
/// `app_version` (default 1), with memory sizes rounded up to 16 KB pages by `nak-pack`.
/// `title` (1 to 128 bytes) and `description` (1 to 512 bytes) name the app, and an empty literal
/// or one containing a control, BiDi, line or paragraph separator, private-use, or invisible
/// formatting character fails the build. `Ui::title` names the View frame by frame over the `title`
/// of the manifest.
/// `prefetch_route = true` lets a server that answers the route of the app from a `Router` route or an upstream send that
/// reply together with the app. The first frame takes it when it calls `Query::fetch` with `frame.route()`, without meta
/// or a body, so its data comes one round trip sooner.
/// `prefers_app_mode = true` states that the app reads best as a program in a window without the bars of nak. A `.nak`
/// file or a local app folder opened from the disk then opens in app mode. A link to the app still opens in a tab.
/// `app_id` is derived as the 128-bit FNV-1a hash of `CARGO_BIN_NAME` (falling back to
/// `CARGO_PKG_NAME` outside binary targets), so each binary in a crate gets its own id. The macro
/// does not take an `app_id` override. Clients track the `app_version` floor per publisher and
/// `app_id`, so two apps with the same id would block each other after an update. `nakd` refuses a
/// folder where two apps share an `app_id`, so give separate apps under one publisher distinct
/// package or binary names.
/// Panicking traps the guest with `GuestPanic` and keeps the last rendered frame under the error
/// banner, and the `Console` of DevTools shows the lines the last frame wrote before the panic.
#[macro_export]
macro_rules! nak_main {
    (@runtime $($field:ident = $value:expr),*) => {
        #[allow(unsafe_code)]
        #[panic_handler]
        fn nak_panic(_: &core::panic::PanicInfo) -> ! {
            $crate::log::write_panic();
            // @SAFETY unimp raises an illegal instruction trap that the Host reports as GuestPanic
            unsafe { core::arch::asm!("unimp", options(noreturn)) }
        }

        #[allow(unsafe_code)]
        const _: () = {
            #[used]
            #[unsafe(link_section = ".nak_manifest")]
            static NAK_MANIFEST: $crate::NakManifestSection =
                $crate::NakManifestSection::new($crate::calculate_app_id(
                    match option_env!("CARGO_BIN_NAME") {
                        Some(name) => name,
                        None => env!("CARGO_PKG_NAME"),
                    },
                ))
                    $(.$field($value))*;
        };
    };
    ($render:path, state: $state:ty = $init:expr $(, $field:ident = $value:expr)* $(,)?) => {
        #[allow(unsafe_code)]
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn nak_render(context: *mut $crate::FrameContext) {
            static mut NAK_STATE: $state = $init;
            // @SAFETY the guest runs single-threaded and safe code cannot call the unsafe
            // nak_render, making this the sole reference to NAK_STATE while render executes
            let state = unsafe { &mut *(&raw mut NAK_STATE) };
            // @SAFETY the Host calls nak_render once per frame with a0 pointing at the
            // FrameContext at frame_arena_offset
            unsafe { $crate::run_frame(context, |frame, ui| $render(frame, ui, state)) }
        }

        $crate::nak_main!(@runtime $($field = $value),*);
    };
    ($render:path $(, $field:ident = $value:expr)* $(,)?) => {
        #[allow(unsafe_code)]
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn nak_render(context: *mut $crate::FrameContext) {
            // @SAFETY the Host calls nak_render once per frame with a0 pointing at the
            // FrameContext at frame_arena_offset
            unsafe { $crate::run_frame(context, $render) }
        }

        $crate::nak_main!(@runtime $($field = $value),*);
    };
}

/// Writes a line built from the arguments of `format!` to the `Console` of DevTools as information, like [`log::info`].
#[macro_export]
macro_rules! info {
    ($($arg:tt)*) => {
        $crate::log::info(format_args!($($arg)*))
    };
}

/// Like [`info!`], as a warning.
#[macro_export]
macro_rules! warn {
    ($($arg:tt)*) => {
        $crate::log::warn(format_args!($($arg)*))
    };
}

/// Like [`info!`], as an error.
#[macro_export]
macro_rules! error {
    ($($arg:tt)*) => {
        $crate::log::error(format_args!($($arg)*))
    };
}

struct ArenaWriter {
    start: u32,
    end: u32,
    written: u32,
}

// Writes `parts` in order without the number formatting of `core::fmt`. One `write_str` takes every kind of part and
// the digits stay out of line, since the viewer was 0.9 KB larger with a write for each kind
fn write_parts(out: &mut impl fmt::Write, parts: &[TextPart<'_>]) -> fmt::Result {
    for part in parts {
        let mut bytes = [0; SIGNED_DIGITS];
        out.write_str(match *part {
            TextPart::Str(text) => text,
            TextPart::Char(character) => character.encode_utf8(&mut bytes),
            TextPart::U32(value) => format_number(value, false, &mut bytes),
            TextPart::I32(value) => format_number(value.unsigned_abs(), value < 0, &mut bytes),
        })?;
    }
    Ok(())
}

#[inline(never)]
#[expect(
    clippy::indexing_slicing,
    reason = "SIGNED_DIGITS holds the ten digits of any u32 and a sign"
)]
fn format_number(mut value: u32, is_negative: bool, bytes: &mut [u8; SIGNED_DIGITS]) -> &str {
    let mut at = SIGNED_DIGITS;
    loop {
        at -= 1;
        bytes[at] = b'0' + (value % 10) as u8;
        value /= 10;
        if value == 0 {
            break;
        }
    }
    if is_negative {
        at -= 1;
        bytes[at] = b'-';
    }
    // @SAFETY the loop and the sign wrote only ASCII from `at` to the end
    unsafe { core::str::from_utf8_unchecked(&bytes[at..]) }
}

impl fmt::Write for ArenaWriter {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        if s.len() > (self.end - self.start - self.written) as usize {
            return Err(fmt::Error);
        }
        // @SAFETY the check above keeps the destination inside the free part of the committed
        // Frame Arena and copy tolerates any overlap
        unsafe { ptr::copy(s.as_ptr(), locate(self.start + self.written), s.len()) };
        self.written += s.len() as u32;
        Ok(())
    }
}

/// # Safety
///
/// The caller guarantees the active `render()` frame is still running, so the `TextSplice` and its UTF-8 bytes stored at
/// `TEXT_SPLICE_OFFSET` by `run_frame` stay valid and immutable for `'a`.
unsafe fn read_frame_splice<'a>() -> Option<TextSpliceInput<'a>> {
    let offset = TEXT_SPLICE_OFFSET.load(Ordering::Relaxed);
    if offset == 0 {
        return None;
    }
    // @SAFETY run_frame stores the address of the TextSplice at the 8-byte aligned start of the input region, which the
    // Host wrote before render() and the guest never writes
    let splice = unsafe { locate(offset).cast::<nak_abi::frame::TextSplice>().read() };
    let bytes_offset = offset + size_of::<nak_abi::frame::TextSplice>() as u32;
    // @SAFETY the inserted_len bytes after the TextSplice lie inside the input region and hold valid UTF-8 from the Host
    let inserted = unsafe {
        core::str::from_utf8_unchecked(core::slice::from_raw_parts(
            locate(bytes_offset),
            splice.inserted_len as usize,
        ))
    };
    Some(TextSpliceInput { splice, inserted })
}

/// # Safety
///
/// The Host wrote `count` aligned values of `T` at `offset` inside the input region, which the guest never writes and which
/// lives until render() returns.
unsafe fn read_input_slice<'a, T>(offset: u32, count: u32) -> &'a [T] {
    if count == 0 {
        return &[];
    }
    // @SAFETY the caller proved the values
    unsafe { core::slice::from_raw_parts(locate(offset).cast::<T>(), count as usize) }
}

// The Host queues one value for an id at most, so the first match is the only one
fn find_value(events: &[InputEvent], id: u64) -> Option<u32> {
    let mut changes = events.iter().filter_map(InputEvent::value_changed);
    changes.find(|change| change.id() == id).map(|change| change.value)
}

fn locate(addr: u32) -> *mut u8 {
    #[cfg(not(any(test, feature = "host-sim")))]
    let base = 0;
    #[cfg(any(test, feature = "host-sim"))]
    let base = host_sim::GUEST_MEMORY.load(Ordering::Relaxed);
    ptr::with_exposed_provenance_mut(base + addr as usize)
}

fn find_address(pointer: *const u8) -> u32 {
    #[cfg(not(any(test, feature = "host-sim")))]
    let base = 0;
    #[cfg(any(test, feature = "host-sim"))]
    let base = host_sim::GUEST_MEMORY.load(Ordering::Relaxed);
    (pointer.expose_provenance() - base) as u32
}

// Reuses an earlier entry for identical palettes. The first palettes stay off the heap so an app with an exact-sized
// heap does not run out only because a user picked a theme.
fn keep_palette(palette: Palette) -> Option<&'static Palette> {
    // @SAFETY A guest runs on one thread, and only this function and test resets write these statics.
    let newest = unsafe { (&raw const USER_PALETTES).read() };
    let mut kept = newest;
    let mut count = 0;
    while let Some(entry) = kept {
        if entry.palette == palette {
            return Some(&entry.palette);
        }
        kept = entry.next;
        count += 1;
    }
    let added = KeptPalette { palette, next: newest };
    let entry = if count < FIRST_USER_PALETTES {
        // @SAFETY The list holds `count` entries in slots `0..count`, so no reference aliases slot `count`.
        unsafe {
            let place = (&raw mut FIRST_PALETTE_PLACES).cast::<KeptPalette>().add(count);
            place.write(added);
            &*place
        }
    } else {
        heap_alloc_slice(1, added)?.first()?
    };
    // @SAFETY As above
    unsafe { (&raw mut USER_PALETTES).write(Some(entry)) };
    Some(&entry.palette)
}

#[derive(Clone, Copy)]
struct KeptPalette {
    palette: Palette,
    next: Option<&'static KeptPalette>,
}

const fn next_frame_gen(prev: u32) -> u32 {
    match prev.wrapping_add(1) {
        0 => 2,
        next => next,
    }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use std::sync::{Mutex, MutexGuard, PoisonError};

    use super::*;

    const EARLIEST_REDRAW_US: u64 = 5_000;
    const LATER_REDRAW_US: u64 = 9_000;
    const WRITTEN_FRAME: u32 = 5;
    const NEXT_FRAME: u32 = 6;

    static STATICS: Mutex<()> = Mutex::new(());

    /// Serializes host unit tests that mutate shared guest memory, heap state, or `net` statics.
    pub(crate) fn lock_statics() -> MutexGuard<'static, ()> {
        STATICS.lock().unwrap_or_else(PoisonError::into_inner)
    }

    // Catches a redraw time that loses to a later one or to a 0 asked in the same frame, or that
    // never reaches the FrameContext the Host reads.
    #[test]
    fn a_frame_hands_the_host_the_earliest_nonzero_redraw_time_it_asked_for() {
        let mut context = FrameContext::default();
        let _statics = lock_statics();
        // @SAFETY context is a live FrameContext and the frame writes no element and no text, so the
        // sink never touches an address of the Frame Arena
        unsafe {
            run_frame(&mut context, |_, ui| {
                ui.request_redraw_at(LATER_REDRAW_US);
                ui.request_redraw_at(EARLIEST_REDRAW_US);
                ui.request_redraw_at(0);
                ui.request_redraw_at(LATER_REDRAW_US);
            });
        }
        assert_eq!(context.redraw_at_us, EARLIEST_REDRAW_US);
    }

    // Catches ranges written to the wrong axis or never reaching the FrameContext the Host reads.
    #[test]
    fn a_frame_hands_the_host_the_viewport_widths_it_stays_valid_at() {
        let mut context = FrameContext {
            viewport_width: 700,
            viewport_height: 500,
            ..FrameContext::default()
        };
        let _statics = lock_statics();
        // @SAFETY context is a live FrameContext and the frame writes no element and no text, so the
        // sink never touches an address of the Frame Arena
        unsafe {
            run_frame(&mut context, |_, ui| {
                ui.viewport_width().below(600);
                ui.viewport_width().below(900);
            });
        }
        let ranges = [
            context.valid_w_min,
            context.valid_w_end,
            context.valid_h_min,
            context.valid_h_end,
        ];
        assert_eq!(ranges, [600, 900, 0, 0]);
    }

    // Catches a wake time that loses to a later one or to a 0 asked in the same frame, one that lands in the redraw time,
    // and one that never reaches the FrameContext the Host reads.
    #[test]
    fn a_frame_hands_the_host_the_earliest_nonzero_wake_time_apart_from_its_redraw_time() {
        let mut context = FrameContext::default();
        let _statics = lock_statics();
        // @SAFETY context is a live FrameContext and the frame writes no element and no text, so the
        // sink never touches an address of the Frame Arena
        unsafe {
            run_frame(&mut context, |_, ui| {
                ui.request_wake_at(LATER_REDRAW_US);
                ui.request_wake_at(EARLIEST_REDRAW_US);
                ui.request_wake_at(0);
            });
        }
        assert_eq!([context.wake_at_us, context.redraw_at_us], [EARLIEST_REDRAW_US, 0]);
    }

    // Catches a splice applied to a buffer that changed under it, one cut inside a character or past the capacity, one applied
    // twice in a frame, and one that wins over a write of the guest earlier in the same frame.
    #[test]
    fn a_splice_goes_into_the_buffer_it_was_made_for_once_per_frame() {
        let splice = |base_len, start, removed, inserted: &str| nak_abi::frame::TextSplice {
            field_id: 1,
            base_len,
            start,
            removed,
            inserted_len: inserted.len() as u32,
        };
        let mut buffer = TextBuffer::<8>::from_text("aβc");
        buffer.apply_splice_in_frame(&splice(3, 1, 2, "x"), "x", NEXT_FRAME);
        buffer.apply_splice_in_frame(&splice(4, 2, 1, "x"), "x", NEXT_FRAME);
        buffer.apply_splice_in_frame(&splice(4, 1, 2, "1234567"), "1234567", NEXT_FRAME);
        assert_eq!(buffer.as_str(), "aβc");
        buffer.wrote_gen = WRITTEN_FRAME;
        buffer.apply_splice_in_frame(&splice(4, 1, 2, "x"), "x", WRITTEN_FRAME);
        assert_eq!(buffer.as_str(), "aβc");
        buffer.apply_splice_in_frame(&splice(4, 1, 2, "xy"), "xy", NEXT_FRAME);
        assert_eq!(buffer.as_str(), "axyc");
        buffer.apply_splice_in_frame(&splice(4, 4, 0, "z"), "z", NEXT_FRAME);
        assert_eq!(buffer.as_str(), "axyc");
    }

    // Catches a frame generation wrap that lands on 0 or 1, which would collide with an unwritten
    // TextBuffer or replay first frame initialization
    #[test]
    fn frame_generation_reaches_one_on_the_first_frame_and_wraps_to_two() {
        assert_eq!(next_frame_gen(0), 1);
        assert_eq!(next_frame_gen(1), 2);
        assert_eq!(next_frame_gen(2), 3);
        assert_eq!(next_frame_gen(u32::MAX - 1), u32::MAX);
        assert_eq!(next_frame_gen(u32::MAX), 2);
    }

    // Catches an output flag set without the input flag (rejected by `nak` 0.2), reading past `RightClickInput` or from
    // the wrong end of a longer block, references mutating on theme change, early palettes consuming App Heap space, a
    // full heap that still sets the flag, and a flag that stays from an earlier frame.
    #[test]
    fn a_kept_palette_holds_its_colors_after_a_change_of_theme_and_only_a_frame_with_a_palette_gets_the_output_flag() {
        const ARENA_BYTES: u32 = 1024;
        const HEAP_BYTES: u32 = size_of::<KeptPalette>() as u32;
        let _statics = lock_statics();
        let mut memory = std::vec![0u64; 256];
        host_sim::reset_statics();
        host_sim::set_guest_memory(memory.as_mut_ptr().expose_provenance());
        let run = |input_flags: u32, theme: &Palette, added_colors: u32, end: u32| {
            let count = size_of::<Palette>() as u32 / 4 + added_colors;
            // @SAFETY The block lies inside the Frame Arena at the start of `memory`, which outlives the frames
            unsafe {
                locate(end - 4).cast::<u32>().write(count);
                locate(end - 4 * (count + 1)).cast::<Palette>().write(*theme);
            }
            let mut context = FrameContext {
                input_flags,
                frame_arena_size: ARENA_BYTES,
                heap_offset: ARENA_BYTES,
                heap_size: HEAP_BYTES,
                output_flags: u32::MAX,
                ..FrameContext::default()
            };
            let mut palette = None;
            // @SAFETY context is a live FrameContext, and its arena and heap lie in `memory`
            unsafe { run_frame(&mut context, |frame, _| palette = frame.user_palette()) };
            (palette, context.output_flags)
        };
        let right_click = size_of::<RightClickInput>() as u32;
        let both = FRAME_INPUT_USER_PALETTE | FRAME_INPUT_RIGHT_CLICK;
        let (mocha, output_flags) = run(both, &Palette::MOCHA, 1, ARENA_BYTES - right_click);
        assert_eq!(output_flags, FRAME_OUTPUT_USER_PALETTE);
        let (light, _) = run(FRAME_INPUT_USER_PALETTE, &Palette::LIGHT, 0, ARENA_BYTES);
        assert!(mocha == Some(&Palette::MOCHA) && light == Some(&Palette::LIGHT));
        let (mocha_again, _) = run(FRAME_INPUT_USER_PALETTE, &Palette::MOCHA, 0, ARENA_BYTES);
        assert!(ptr::eq(mocha.unwrap(), mocha_again.unwrap()));
        assert!(run(0, &Palette::MOCHA, 0, ARENA_BYTES) == (None, 0));
        let keep = |bg| {
            let palette = Palette { bg, ..Palette::MOCHA };
            let (kept, output_flags) = run(FRAME_INPUT_USER_PALETTE, &palette, 0, ARENA_BYTES);
            assert!(kept.is_none_or(|kept| *kept == palette));
            (kept.is_some(), output_flags, HEAP_USED.load(Ordering::Relaxed))
        };
        for place in 3..=FIRST_USER_PALETTES as u32 {
            assert_eq!(keep(place), (true, FRAME_OUTPUT_USER_PALETTE, 0));
        }
        assert_eq!(keep(17), (true, FRAME_OUTPUT_USER_PALETTE, HEAP_BYTES));
        assert_eq!(keep(18), (false, 0, HEAP_BYTES));
        host_sim::reset_statics();
        host_sim::set_guest_memory(0);
    }

    // Catches an offset past the end of the Frame Arena that underflows the bound check and reads outside the input region.
    #[test]
    fn a_text_offset_past_the_arena_reads_an_empty_text() {
        let frame = Frame(FrameContext {
            frame_arena_offset: 0x1000,
            frame_arena_size: 0x1000,
            host_input_bytes: 0x100,
            ..FrameContext::default()
        });
        assert_eq!(frame.read_input_text(0x3000, 4), "");
    }

    // Catches a call that reads the bit of another setting, and one that keeps the answer of an earlier frame
    #[test]
    fn each_setting_of_the_person_reads_its_own_bit_of_the_frame() {
        let read_settings = |env_flags: u16| {
            let frame = Frame(FrameContext {
                env_flags,
                ..FrameContext::default()
            });
            [
                frame.uses_dark_mode(),
                frame.uses_reduced_motion(),
                frame.uses_high_contrast(),
            ]
        };
        assert_eq!(read_settings(ENV_DARK), [true, false, false]);
        assert_eq!(read_settings(ENV_REDUCED_MOTION), [false, true, false]);
        assert_eq!(read_settings(ENV_HIGH_CONTRAST), [false, false, true]);
        assert_eq!(read_settings(0), [false; 3]);
    }

    // Catches an option click leaving the list open, selecting the wrong option, or reporting no-op changes, a trigger
    // click failing to toggle, an out-of-range option click, and `id == 0` matching a frame with no click.
    #[test]
    fn update_select_picks_clicked_option_and_reports_only_changes() {
        const SELECT: u64 = 7;
        let update = |id: u64, clicked_id: u64, selected: &mut usize, is_open: &mut bool| {
            let frame = Frame(FrameContext {
                clicked_id,
                ..FrameContext::default()
            });
            frame.update_select(id, 3, selected, is_open)
        };
        let (mut selected, mut is_open) = (0, false);
        assert!(!update(SELECT, SELECT, &mut selected, &mut is_open) && is_open);
        assert!(update(SELECT, option_id(SELECT, 2), &mut selected, &mut is_open));
        assert_eq!((selected, is_open), (2, false));
        update(SELECT, SELECT, &mut selected, &mut is_open);
        assert!(!update(SELECT, option_id(SELECT, 2), &mut selected, &mut is_open));
        assert_eq!((selected, is_open), (2, false));
        update(SELECT, SELECT, &mut selected, &mut is_open);
        assert!(!update(SELECT, option_id(SELECT, 3), &mut selected, &mut is_open));
        assert!(!update(SELECT, 0, &mut selected, &mut is_open) && is_open);
        assert!(!update(0, 0, &mut selected, &mut is_open) && is_open);
        update(SELECT, SELECT, &mut selected, &mut is_open);
        assert_eq!((selected, is_open), (2, false));
    }
}
