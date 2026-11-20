//! Guest runtime and `ArenaSink` over the Frame Arena and bump `.heap` without `alloc`.
//! Provides the `nak_main!` entry point and re-exports the `nak_abi` and `nak_ui` items an
//! `rv32im` guest uses.
//!
//! # Quick start
//!
//! A guest is a `#![no_std]` and `#![no_main]` binary targeting `riscv32im-unknown-none-elf`.
//! Pass a `render` function to `nak_main!`.
//! Whenever the page needs a new frame, the Host calls `render` with a fresh `Ui` builder and the
//! frame's `FrameContext`, and `render` emits the whole page from scratch.
//! Persistent app state lives in a struct held by `nak_main!` and passed to `render` as `&mut App`,
//! while `TextBuffer` values for text inputs live in `static` items.
//!
//! See `nak_ui` for the layout model, styles, element ids, and built-in components, and
//! `guests/README.md` for building, signing, serving, and running the `guests/hello` example below.
//!
#![doc = concat!("```rust,ignore\n", include_str!("../../guests/hello/src/main.rs"), "```")]
#![no_std]
#![deny(missing_docs)]

use core::cell::{Cell, UnsafeCell};
use core::fmt;
use core::mem::offset_of;
use core::ptr;
use core::sync::atomic::{AtomicU32, Ordering};

use nak_abi::{
    FRAME_ELEMENTS_OFFSET, FRAME_OUTPUT_ARENA_OVERFLOW, FRAME_OUTPUT_HOVER_WAKE,
    FRAME_OUTPUT_REQUEST_REDRAW, FRAME_OUTPUT_WANTS_CAPTURE, MAX_EXT_RECORD_WORDS, MAX_EXT_WORDS,
    TEXT_INPUT_HEADER_SIZE, UiElement, count_ext_record_words,
};
use nak_ui::{ElementSink, TextPart, U32_DIGITS, find_ext_idx};

pub use nak_abi::{
    DEFAULT_FRAME_ARENA_SIZE, DEFAULT_HEAP_SIZE, DEFAULT_STACK_SIZE, DISABLED_ID,
    FRAME_BUTTON_BACKWARD, FRAME_BUTTON_ENTER, FRAME_BUTTON_FIRE, FRAME_BUTTON_FORWARD,
    FRAME_BUTTON_MAP, FRAME_BUTTON_MENU, FRAME_BUTTON_MENU_BACK, FRAME_BUTTON_NEXT_WEAPON,
    FRAME_BUTTON_PREVIOUS_WEAPON, FRAME_BUTTON_RUN, FRAME_BUTTON_STRAFE_LEFT,
    FRAME_BUTTON_STRAFE_RIGHT, FRAME_BUTTON_TURN_LEFT, FRAME_BUTTON_TURN_RIGHT, FRAME_BUTTON_USE,
    FRAME_BUTTON_YES, FRAME_HOVER_IDS, FRAME_INPUT_HAS_CAPTURE, FRAME_INPUT_TEXT_EDITED,
    FRAME_INPUT_TEXT_SUBMITTED, FRAME_TYPED_SIZE, FrameContext, ICON_CHECK, ICON_CLOSE,
    ICON_DEVTOOLS, ICON_LICENSES, ICON_MENU, ICON_MINUS, ICON_NEW_VIEW, ICON_PLUS, ICON_RELOAD,
    ICON_SETTINGS, ICON_SPLIT, ICON_WARNING, MAX_FRAME_ARENA_SIZE, MAX_HEAP_SIZE, MAX_STACK_SIZE,
    TextBufferRef,
};
pub use nak_ui::{
    BADGE_FONT_SIZE, BADGE_PADDING_X, BUTTON_FONT_SIZE, BUTTON_HEIGHT, CHECKBOX_SIZE,
    CHOICE_GROUP_SPACING, DISABLED_ALPHA, Ext, ICON_FONT_SIZE, IntoStyle, PILL_FONT_SIZE, Paint,
    Response, Style, TOGGLE_HEIGHT, TOGGLE_WIDTH, TextSource, Theme, Tone, Variant, blend_opaque,
    child_id, clicked_item, id, item_id, pick_icon_text, premultiply, with_alpha,
};

#[doc(hidden)]
pub use nak_abi::NakManifestSection;

/// One mebibyte in bytes (`1024 * 1024`), for sizing regions in `nak_main!` such as `frame_arena_size = 4 * MB`.
pub const MB: u32 = 1024 * 1024;
const ELEMENT_BYTES: u32 = size_of::<UiElement>() as u32;
const EXT_WORD_BYTES: u32 = size_of::<u32>() as u32;
const FIRST_EXT_WORDS: u32 = 16;
const EXT_GROWTH: u32 = 4;
const _: () = assert!(MAX_EXT_RECORD_WORDS as u32 <= FIRST_EXT_WORDS);
const FNV128_OFFSET_BASIS: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
const FNV128_PRIME: u128 = 0x0000_0000_0100_0000_0000_0000_0000_013b;

static HEAP_OFFSET: AtomicU32 = AtomicU32::new(0);
static HEAP_SIZE: AtomicU32 = AtomicU32::new(0);
static HEAP_USED: AtomicU32 = AtomicU32::new(0);

/// Guest UI builder backed by the Frame Arena (`nak_ui::Ui<ArenaSink>`).
/// Because the Host reads `text` slices after `render()` returns, build stack or temporary strings
/// with `text_copy`, `format_args!`, or tuple `TextSource` values.
/// Passing the same mutable buffer in `.data`, `.bss`, or the heap to `text` twice in one frame
/// displays its final contents in both elements.
pub type Ui = nak_ui::Ui<ArenaSink>;

/// Guest `ElementSink` over the Frame Arena, growing elements upward from the base and text plus
/// ext records downward from the top until the two cursors meet.
#[rustfmt::skip]
#[derive(Clone, Copy)]
pub struct ArenaSink {
    low          : u32,
    high         : u32,
    ext_start    : u32,
    ext_len      : u32,
    ext_capacity : u32,
}

impl ElementSink for ArenaSink {
    #[inline]
    fn write_element(&mut self, element: UiElement) -> bool {
        if self.high - self.low < ELEMENT_BYTES {
            return false;
        }
        let slot = locate(self.low).cast::<UiElement>();
        // @SAFETY low plus 64 is at most high inside the committed Frame Arena, and low stays
        // 8-byte aligned from frame_arena_offset plus FRAME_ELEMENTS_OFFSET
        // @PERF One write per field with compiler barriers at bytes 28 and 56 stores every word with no `memset` call,
        // where a write of the whole element calls `memset` for its zero bytes from byte 28 on. The barrier at byte 28
        // took the dashboard 20,000 instructions below one barrier at byte 56
        unsafe {
            (&raw mut (*slot).id).write(element.id);
            (&raw mut (*slot).parent_idx).write(element.parent_idx);
            (&raw mut (*slot).layout_flags).write(element.layout_flags);
            (&raw mut (*slot).text_offset).write(element.text_offset);
            (&raw mut (*slot).text_len).write(element.text_len);
            (&raw mut (*slot).width).write(element.width);
            (&raw mut (*slot).height).write(element.height);
            core::arch::asm!("", options(nostack, preserves_flags));
            (&raw mut (*slot).padding).write(element.padding);
            (&raw mut (*slot).font_size).write(element.font_size);
            (&raw mut (*slot).gap).write(element.gap);
            (&raw mut (*slot).bg_color).write(element.bg_color);
            (&raw mut (*slot).border_color).write(element.border_color);
            (&raw mut (*slot).text_color).write(element.text_color);
            (&raw mut (*slot).corner_radius).write(element.corner_radius);
            (&raw mut (*slot).border_width).write(element.border_width);
            (&raw mut (*slot).shadow_blur).write(element.shadow_blur);
            core::arch::asm!("", options(nostack, preserves_flags));
            (&raw mut (*slot).ext_idx).write(element.ext_idx);
            (&raw mut (*slot).role).write(element.role);
            (&raw mut (*slot).dir_and_level).write(element.dir_and_level);
            (&raw mut (*slot).a11y_flags).write(element.a11y_flags);
        }
        self.low += ELEMENT_BYTES;
        true
    }

    #[inline]
    fn write_text(&mut self, element: &mut UiElement, text: &str) -> bool {
        element.text_offset = text.as_ptr().addr() as u32;
        element.text_len = text.len() as u32;
        true
    }

    #[inline]
    fn write_text_copy(&mut self, element: &mut UiElement, text: &str) -> bool {
        let end = self.high;
        if !self.push_bytes_down(text) {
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
                TextPart::Str(text) => self.push_bytes_down(text),
                TextPart::U32(value) => self.push_digits_down(value),
                TextPart::Char(character) => {
                    let mut sink = *self;
                    let pushed = sink.push_char_part_down(character);
                    *self = sink;
                    pushed
                }
                TextPart::I32(value) => {
                    let mut sink = *self;
                    let pushed = sink.push_i32_down(value);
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
        if !self.push_char_down(character) {
            return false;
        }
        element.text_offset = self.high;
        element.text_len = end - self.high;
        true
    }

    #[inline]
    fn write_text_u32(&mut self, element: &mut UiElement, value: u32) -> bool {
        let end = self.high;
        if !self.push_digits_down(value) {
            return false;
        }
        element.text_offset = self.high;
        element.text_len = end - self.high;
        true
    }

    #[inline]
    fn write_pixels(&mut self, element: &mut UiElement, pixels: &[u32]) -> bool {
        element.text_offset = pixels.as_ptr().addr() as u32;
        element.text_len = size_of_val(pixels) as u32;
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
    fn find_ext_idx(&self, record: &[u32]) -> u32 {
        if self.ext_len == 0 {
            return 0;
        }
        find_ext_idx(self.ext_table(), record)
    }

    // @PERF Operates on a local copy of ArenaSink so guest loops do not spill Ui fields to the
    // stack across an out-of-line call
    #[inline(always)]
    fn write_ext(&mut self, record: &[u32]) -> u32 {
        let mut sink = *self;
        let ext_idx = sink.write_ext_record(record);
        *self = sink;
        ext_idx
    }
}

impl ArenaSink {
    #[inline(never)]
    fn write_ext_record(&mut self, record: &[u32]) -> u32 {
        if record
            .first()
            .is_none_or(|&mask| count_ext_record_words(mask) != record.len())
        {
            return 0;
        }
        let ext_idx = self.find_ext_idx(record);
        if ext_idx != 0 {
            return ext_idx;
        }
        let len = self.ext_len + record.len() as u32;
        if len > self.ext_capacity && !self.grow_ext_table() {
            return 0;
        }
        // @SAFETY ext_start is 4-byte aligned inside the committed Frame Arena and grow_ext_table
        // guarantees ext_capacity >= len (record.len() <= MAX_EXT_RECORD_WORDS <= FIRST_EXT_WORDS)
        unsafe {
            let end = locate(self.ext_start)
                .cast::<u32>()
                .add(self.ext_len as usize);
            ptr::copy_nonoverlapping(record.as_ptr(), end, record.len());
        }
        let ext_idx = self.ext_len + 1;
        self.ext_len = len;
        ext_idx
    }

    #[inline]
    fn push_bytes_down(&mut self, text: &str) -> bool {
        if text.len() > self.calculate_free_text_bytes() as usize {
            return false;
        }
        self.high -= text.len() as u32;
        // @SAFETY the len bytes below the old high lie inside the free part of the committed Frame
        // Arena and copy tolerates any overlap
        unsafe { ptr::copy(text.as_ptr(), locate(self.high), text.len()) };
        true
    }

    // @PERF Out-of-line like push_i32_down so mixed number and string tuples in write_text_parts
    // fold cleanly at call sites (115 instructions fewer per frame in showcase)
    #[inline(never)]
    fn push_char_part_down(&mut self, character: char) -> bool {
        self.push_char_down(character)
    }

    // @PERF Encodes UTF-8 by hand because copying a runtime length links memmove into the guest
    #[inline]
    fn push_char_down(&mut self, character: char) -> bool {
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
    fn push_i32_down(&mut self, value: i32) -> bool {
        self.push_digits_down(value.unsigned_abs()) && (value >= 0 || self.push_bytes_down("-"))
    }

    #[inline]
    fn push_digits_down(&mut self, mut value: u32) -> bool {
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

    // @INVARIANT ext_idx is 1-based from ext_start, so copying into a larger downward block keeps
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

/// Fixed-capacity UTF-8 text input buffer (`u32` byte length followed by `N` bytes) edited in
/// place by the Host between `render()` calls.
/// Pass `&'static TextBuffer<N>` to `Ui::text_field`, `Ui::text_area`, or `Ui::text_input`, and
/// inspect its current text with `with_str`.
/// The Host caps user edits at `N` bytes on a UTF-8 character boundary.
#[repr(C, align(4))]
pub struct TextBuffer<const N: usize> {
    len: Cell<u32>,
    bytes: UnsafeCell<[u8; N]>,
    is_borrowed: Cell<bool>,
}

// @SAFETY a guest runs on one thread, and the Host writes the buffer only between two calls of render()
unsafe impl<const N: usize> Sync for TextBuffer<N> {}

impl<const N: usize> TextBuffer<N> {
    /// Creates an empty `N`-byte buffer (`N == 0` fails to compile), usable in `static` items and
    /// `const` array initializers.
    pub const fn new() -> Self {
        const {
            assert!(N > 0 && N <= u32::MAX as usize);
            assert!(offset_of!(Self, bytes) == TEXT_INPUT_HEADER_SIZE);
        }
        Self {
            len: Cell::new(0),
            bytes: UnsafeCell::new([0; N]),
            is_borrowed: Cell::new(false),
        }
    }

    /// Creates an `N`-byte buffer initialized with `text` (`text.len() > N` fails to compile).
    /// Non-empty `static` buffers are placed in `.data` and add `N` bytes to the `.nak` image, so
    /// large arrays that start mostly empty belong in `.bss` via `new` and `set`.
    pub const fn from_text(text: &str) -> Self {
        let source = text.as_bytes();
        assert!(
            source.len() <= N,
            "the text of a TextBuffer is longer than N bytes"
        );
        let mut bytes = [0; N];
        let mut index = 0;
        while index < source.len() {
            bytes[index] = source[index];
            index += 1;
        }
        Self {
            len: Cell::new(source.len() as u32),
            bytes: UnsafeCell::new(bytes),
            ..Self::new()
        }
    }

    /// Current UTF-8 byte length of the buffer.
    pub fn len(&self) -> usize {
        (self.len.get() as usize).min(N)
    }

    /// Returns `true` when the buffer is empty.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Borrows the buffer's UTF-8 text for the duration of `read` and returns its result.
    /// Re-entrant `set` or `clear` on this buffer panics while other buffers remain free to mutate.
    /// `Ui::text` records the current byte address and length without copying, so mutating this
    /// buffer later in the same frame overwrites the displayed bytes at the old length (and fails
    /// Pass 0 with `InvalidUtf8` if the old length splits a multi-byte character such as Greek
    /// after ASCII). Use `Ui::text_copy` when mutating the buffer later in the same frame.
    pub fn with_str<R>(&self, read: impl FnOnce(&str) -> R) -> R {
        let was_borrowed = self.is_borrowed.replace(true);
        // @SAFETY set panics while is_borrowed is set, and the Host writes only between render()
        // calls, so nothing mutates the bytes while read holds them
        let bytes: &[u8; N] = unsafe { &*self.bytes.get() };
        // @SAFETY both the Host and set truncate on a UTF-8 character boundary with len <= N
        let text = unsafe { core::str::from_utf8_unchecked(&bytes[..self.len()]) };
        let result = read(text);
        self.is_borrowed.set(was_borrowed);
        result
    }

    /// Clears the buffer, panicking if called inside `with_str` on the same buffer.
    pub fn clear(&self) {
        self.set("");
    }

    /// Replaces the buffer contents with `text`, truncated to the last UTF-8 character boundary
    /// within `N` bytes. Panics if called inside `with_str` on the same buffer.
    pub fn set(&self, text: &str) {
        assert!(
            !self.is_borrowed.get(),
            "a TextBuffer changed inside its with_str"
        );
        let len = text.floor_char_boundary(N);
        // @SAFETY with_str is not running, so no reference into the bytes is alive
        let bytes: &mut [u8; N] = unsafe { &mut *self.bytes.get() };
        bytes[..len].copy_from_slice(&text.as_bytes()[..len]);
        self.len.set(len as u32);
    }
}

impl<const N: usize> From<&'static TextBuffer<N>> for TextBufferRef {
    fn from(buffer: &'static TextBuffer<N>) -> Self {
        let address = ptr::from_ref(buffer).addr() as u32;
        // @SAFETY TextBuffer is a 4-byte aligned header of N bytes with len <= N. The 'static
        // bound is load-bearing even for .bss or .heap state because the Host writes edited UTF-8
        // bytes to this raw address before the next render(), so a shorter borrow inside an App
        // enum or Option would let safe Rust overwrite that variant later in render() and have the
        // Host clobber a function pointer or bool
        unsafe { TextBufferRef::from_raw(address, N as u32, buffer.len() as u32) }
    }
}

impl<const N: usize> TextSource for &TextBuffer<N> {
    fn write_into<S: ElementSink>(self, sink: &mut S, element: &mut UiElement) -> bool {
        self.with_str(|text| text.is_empty() || sink.write_text(element, text))
    }
}

impl<const N: usize> Default for TextBuffer<N> {
    fn default() -> Self {
        Self::new()
    }
}

/// `ctx` points at the `FrameContext` at `frame_arena_offset`, called once per frame by the Host.
#[doc(hidden)]
pub unsafe fn run_frame(ctx: *mut FrameContext, render: impl FnOnce(&mut Ui, &FrameContext)) {
    // @SAFETY the caller guarantees ctx points at the FrameContext inside the committed Frame
    // Arena, render's borrow ends before the outputs below are written, and ArenaSink only writes
    // from FRAME_ELEMENTS_OFFSET upward
    let frame = unsafe { &*ctx };
    HEAP_OFFSET.store(frame.heap_offset, Ordering::Relaxed);
    HEAP_SIZE.store(frame.heap_size, Ordering::Relaxed);
    let arena_end = frame.frame_arena_offset + frame.frame_arena_size;
    let sink = ArenaSink {
        low: frame.frame_arena_offset + FRAME_ELEMENTS_OFFSET,
        high: arena_end,
        ext_start: 0,
        ext_len: 0,
        ext_capacity: 0,
    };
    let mut ui = Ui::new(sink, frame);
    render(&mut ui, frame);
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
        FRAME_OUTPUT_WANTS_CAPTURE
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
    let requested_focus = ui.requested_focus();
    let sink = ui.into_sink();
    // @SAFETY ctx is the FrameContext borrowed above and that borrow ended when render returned
    unsafe {
        (*ctx).output_flags = output_flags;
        (*ctx).element_count = element_count;
        (*ctx).frame_bytes_used = arena_end - sink.high;
        (*ctx).redraw_at_us = redraw_at_us;
        (*ctx).ext_offset = sink.ext_start;
        (*ctx).ext_count = sink.ext_len;
        (*ctx).requested_focus_id = requested_focus;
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

/// UTF-8 text typed since the previous `render()` while the View holds input capture
/// (`FrameContext::typed`, up to `FRAME_TYPED_SIZE` bytes).
/// Empty when the View does not hold capture, where text input widgets are edited directly by the
/// Host.
pub fn typed_text(frame: &FrameContext) -> &str {
    let len = (frame.typed_len as usize).min(FRAME_TYPED_SIZE);
    // @SAFETY the Host writes whole characters of a str into typed
    unsafe { core::str::from_utf8_unchecked(&frame.typed[..len]) }
}

#[doc(hidden)]
pub const fn calculate_app_id(name: &str) -> [u8; 16] {
    let bytes = name.as_bytes();
    let mut hash = FNV128_OFFSET_BASIS;
    let mut i = 0;
    while i < bytes.len() {
        hash ^= bytes[i] as u128;
        hash = hash.wrapping_mul(FNV128_PRIME);
        i += 1;
    }
    hash.to_le_bytes()
}

/// Declares the guest entry point (`nak_render`), panic handler (`GuestPanic`), and
/// `.nak_manifest` section. Call once per guest binary.
/// `nak_main!(render)` registers `fn(&mut Ui, &FrameContext)`. Passing a state type and constant
/// initializer after `render` holds one instance across frames and passes `&mut App` as the third
/// argument to `render` (see `guests/README.md` for examples).
/// Non-zero initializers place the entire `App` symbol into `.data` in the `.nak` image, so keep
/// large zeroed arrays in a separate `static` or allocate them with `heap_alloc_slice`. Text
/// input `TextBuffer` values must live in `static` items because the Host edits them between
/// frames, whereas display-only `TextBuffer` values may live inside `App`.
/// Optional trailing region overrides accept `stack_size` (default 256 KB, max 4 MB),
/// `frame_arena_size` (default 1 MB, max 16 MB), `heap_size` (default 1 MB, max 64 MB), and
/// `app_version` (default 1), with memory sizes rounded up to 16 KB pages by `nak-pack`.
/// `title` (1 to 128 bytes) and `description` (1 to 512 bytes) name the app, and an empty literal
/// or one with a control, BiDi or line or paragraph separator character fails the build.
/// Panicking traps the guest with `GuestPanic` and keeps the last rendered frame under the error
/// banner.
#[macro_export]
macro_rules! nak_main {
    (@runtime $($field:ident = $value:expr),*) => {
        #[panic_handler]
        fn nak_panic(_: &core::panic::PanicInfo) -> ! {
            // @SAFETY unimp raises an illegal instruction trap that the Host reports as GuestPanic
            unsafe { core::arch::asm!("unimp", options(noreturn)) }
        }

        const _: () = {
            #[used]
            #[unsafe(link_section = ".nak_manifest")]
            static NAK_MANIFEST: $crate::NakManifestSection =
                $crate::NakManifestSection::new($crate::calculate_app_id(env!("CARGO_PKG_NAME")))
                    $(.$field($value))*;
        };
    };
    ($render:path, state: $state:ty = $init:expr $(, $field:ident = $value:expr)* $(,)?) => {
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn nak_render(ctx: *mut $crate::FrameContext) {
            static mut NAK_STATE: $state = $init;
            // @SAFETY the guest runs single-threaded and safe code cannot call the unsafe
            // nak_render, making this the sole reference to NAK_STATE while render executes
            let state = unsafe { &mut *(&raw mut NAK_STATE) };
            // @SAFETY the Host calls nak_render once per frame with a0 pointing at the
            // FrameContext at frame_arena_offset
            unsafe { $crate::run_frame(ctx, |ui, frame| $render(ui, frame, state)) }
        }

        $crate::nak_main!(@runtime $($field = $value),*);
    };
    ($render:path $(, $field:ident = $value:expr)* $(,)?) => {
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn nak_render(ctx: *mut $crate::FrameContext) {
            // @SAFETY the Host calls nak_render once per frame with a0 pointing at the
            // FrameContext at frame_arena_offset
            unsafe { $crate::run_frame(ctx, $render) }
        }

        $crate::nak_main!(@runtime $($field = $value),*);
    };
}

struct ArenaWriter {
    start: u32,
    end: u32,
    written: u32,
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

fn locate(addr: u32) -> *mut u8 {
    ptr::with_exposed_provenance_mut(addr as usize)
}

#[cfg(test)]
mod tests {
    use super::*;

    const EARLIEST_REDRAW_US: u64 = 5_000;
    const LATER_REDRAW_US: u64 = 9_000;

    // Catches a redraw time that loses to a later one or to a 0 asked in the same frame, or that
    // never reaches the FrameContext the Host reads.
    #[test]
    fn a_frame_hands_the_host_the_earliest_nonzero_redraw_time_it_asked_for() {
        let mut ctx = FrameContext::default();
        // @SAFETY ctx is a live FrameContext and the frame writes no element and no text, so the
        // sink never touches an address of the Frame Arena
        unsafe {
            run_frame(&mut ctx, |ui, _| {
                ui.request_redraw_at(LATER_REDRAW_US);
                ui.request_redraw_at(EARLIEST_REDRAW_US);
                ui.request_redraw_at(0);
                ui.request_redraw_at(LATER_REDRAW_US);
            });
        }
        assert_eq!(ctx.redraw_at_us, EARLIEST_REDRAW_US);
    }
}
