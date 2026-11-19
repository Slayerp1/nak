//! Guest runtime and `ArenaSink` over the Frame Arena and bump `.heap` without `alloc`.
//! Provides the `nak_main!` entry point and re-exports the parts of `nak_abi` and `nak_ui` an `rv32im` guest uses.
//!
//! # Quick start
//!
//! A guest is a `#![no_std]` and `#![no_main]` binary for `riscv32im-unknown-none-elf` that depends on `nak-sdk`.
//! It defines a `render` function and hands it to `nak_main!`.
//! The Host calls `render` when the page needs a new frame, and `render` writes the whole page into its `Ui` every time, with the input of that frame in its `FrameContext`.
//! State that lives from one frame to the next sits in a struct that `nak_main!` keeps and hands `render` as `&mut`, and the `TextBuffer` of a text field sits in a `static`.
//! The guest below is `guests/hello` of the repository, and `guests/README.md` builds, signs, serves and runs it.
//!
//! The parts of a page are the builders of `Ui` in `nak_ui`, where the frame, the styles, the ids and the components are explained.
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
    DISABLED_ALPHA, Ext, ICON_FONT_SIZE, IntoStyle, PILL_FONT_SIZE, PILL_GROUP_SPACING, Paint,
    Response, Style, TOGGLE_HEIGHT, TOGGLE_WIDTH, TextSource, Theme, Tone, Variant, blend_opaque,
    child_id, id, item_id, pick_icon_text, premultiply, with_alpha,
};

#[doc(hidden)]
pub use nak_abi::NakManifestSection;

/// One mebibyte, for the sizes of `nak_main!`, as in `frame_arena_size = 4 * MB`.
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

/// The builder a guest writes its frame with, `nak_ui::Ui` over the Frame Arena.
/// The Host reads the bytes of `text` after `render()` returns, so text built on the stack goes through `text_copy`.
/// A mutable buffer in `.data`, `.bss` or the heap passed to two `text` calls in one frame shows its last contents in both elements, because the Host reads the bytes after `render()` returns.
pub type Ui = nak_ui::Ui<ArenaSink>;

/// The sink of `Ui` in a guest. It writes the elements up from the start of the Frame Arena and the text and the ext records down from its end, and the frame is full where the two meet.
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
        // @SAFETY low plus 56 is at most high inside the committed Frame Arena and low stays 8 byte aligned from frame_arena_offset plus FRAME_ELEMENTS_OFFSET
        unsafe { locate(self.low).cast::<UiElement>().write(element) };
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
        // @SAFETY ArenaWriter kept both ranges inside the free part of the committed Frame Arena and copy tolerates the overlap
        unsafe { ptr::copy(locate(self.low), locate(self.high), len as usize) };
        element.text_offset = self.high;
        element.text_len = len;
        true
    }

    // @PERF Joins its caller, because with four kinds of part the inliner left the loop as a call and a tuple at a single site took 43 instructions more in the dashboard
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
        // @SAFETY the table holds ext_len words written by this sink at the 4-byte aligned ext_start inside the committed Frame Arena, and nothing writes them while the slice lives
        unsafe { core::slice::from_raw_parts(locate(self.ext_start).cast(), self.ext_len as usize) }
    }

    // @PERF Joins its caller and reads the two marks of the table in place, so a paint written for every element of a loop finds its record with no call
    #[inline(always)]
    fn find_ext_idx(&self, record: &[u32]) -> u32 {
        if self.ext_len == 0 {
            return 0;
        }
        find_ext_idx(self.ext_table(), record)
    }

    // @PERF Writes through a copy of the sink, because a call that takes the address of the sink inside the Ui keeps its low and high marks in memory for every element of the loop the call sits in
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
        // @SAFETY the table has room for len words at ext_start, which lies 4-byte aligned in the committed Frame Arena above high, because a record of the length its mask names holds at most MAX_EXT_RECORD_WORDS and one growth adds at least FIRST_EXT_WORDS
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
        // @SAFETY the len bytes below the old high lie inside the free part of the committed Frame Arena and copy tolerates any overlap
        unsafe { ptr::copy(text.as_ptr(), locate(self.high), text.len()) };
        true
    }

    // @PERF Sits out of line like push_i32_down, because their arms inside the loop of write_text_parts kept a tuple of numbers and strings from folding at its site, 115 instructions more per frame in showcase
    #[inline(never)]
    fn push_char_part_down(&mut self, character: char) -> bool {
        self.push_char_down(character)
    }

    // @PERF Encodes by hand, because the copy of a length known only at run time links memmove into the guest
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
        // @SAFETY the check above keeps len free bytes below the old high inside the committed Frame Arena
        unsafe { locate(self.high).write(lead as u8) };
        for index in 1..len {
            let continuation = 0x80 | (code >> (6 * (len - 1 - index))) & 0x3F;
            // @SAFETY index is below len, inside the bytes checked above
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
            // @SAFETY the check above keeps ten free bytes below the old high inside the committed Frame Arena and a u32 has at most ten digits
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

    // @INVARIANT An ext_idx counts from the start of the table, so a table that moves down into a larger block keeps every index it handed out, and its old block stays unused inside frame_bytes_used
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
            // @SAFETY the new block lies below the old high inside the free part of the committed Frame Arena and the old table lies at or above it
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

/// A text input buffer in a `static`, a `u32` length in front of `N` bytes, which the Host edits between two calls of `render()`.
/// `Ui::text_field`, `Ui::text_area` and `Ui::text_input` take a `&'static TextBuffer`, and the guest reads what the user typed with `with_str`.
/// The text is UTF-8 and the Host stops an edit at `N` bytes.
#[repr(C, align(4))]
pub struct TextBuffer<const N: usize> {
    len: Cell<u32>,
    bytes: UnsafeCell<[u8; N]>,
    is_borrowed: Cell<bool>,
}

// @SAFETY a guest runs on one thread, and the Host writes the buffer only between two calls of render()
unsafe impl<const N: usize> Sync for TextBuffer<N> {}

impl<const N: usize> TextBuffer<N> {
    /// An empty buffer of `N` bytes, for a `static`. An `N` of 0 fails to compile.
    /// A `static` list of buffers repeats `const { TextBuffer::new() }` in an array, as `guests/README.md` shows.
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

    /// A buffer of `N` bytes that holds `text`, for a `static` that starts with text. A `text` longer than `N` bytes fails to compile.
    /// A `static` buffer with text lies in `.data` and adds its `N` bytes to the `.nak`, so it suits a single field. An array of buffers that starts mostly empty goes in `.bss` with `new` and gets its text with `set`.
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

    /// The bytes of text in the buffer.
    pub fn len(&self) -> usize {
        (self.len.get() as usize).min(N)
    }

    /// Whether the buffer holds no text.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Passes the buffer's text to `read` and returns its result. A `set` or `clear` of this buffer inside `read` panics, and other buffers stay free to change.
    /// The `&str` points into the buffer, and an element that `Ui::text` writes from it keeps the length of the text at that moment. A `set` later in the same frame shows the new bytes cut to the old length, and a cut through a character of several bytes, such as Greek after ASCII, fails the whole frame with `InvalidUtf8`.
    pub fn with_str<R>(&self, read: impl FnOnce(&str) -> R) -> R {
        let was_borrowed = self.is_borrowed.replace(true);
        // @SAFETY set panics while is_borrowed is set, and the Host writes only between two calls of render(), so nothing writes the bytes while read holds them
        let bytes: &[u8; N] = unsafe { &*self.bytes.get() };
        // @SAFETY the bytes hold UTF-8, because the Host writes a str cut on a character boundary, set cuts on one too, and len stays at most N
        let text = unsafe { core::str::from_utf8_unchecked(&bytes[..self.len()]) };
        let result = read(text);
        self.is_borrowed.set(was_borrowed);
        result
    }

    /// Empties the buffer, and panics inside the `with_str` of this buffer.
    pub fn clear(&self) {
        self.set("");
    }

    /// Replaces the text of the buffer with `text`.
    /// Cuts `text` at the last character boundary that fits `N` bytes, and panics inside the `with_str` of this buffer.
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
        // @SAFETY a TextBuffer is the 4 byte aligned header of N bytes and len stays at most N. The static lifetime is load bearing even for state in bss or heap because the Host writes edited UTF 8 bytes to this raw address before the next render, so a shorter borrow of a TextBuffer inside an App enum or Option would let safe Rust replace that variant later in render and have the Host overwrite a function pointer or bool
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

/// `ctx` points at the `FrameContext` the Host wrote at `frame_arena_offset`, and the Host calls this once per frame.
#[doc(hidden)]
pub unsafe fn run_frame(ctx: *mut FrameContext, render: impl FnOnce(&mut Ui, &FrameContext)) {
    // @SAFETY the caller guarantees ctx points at the FrameContext inside the committed Frame Arena, the signature of render ends the reference before the outputs below are written, and no code inside render writes to the FrameContext because the outputs collect in Ui and ArenaSink writes from FRAME_ELEMENTS_OFFSET up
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

/// Bump allocation in the Persistent App Heap that survives across frames and is never freed.
/// Returns the address of `size` bytes aligned to `align`, or `None` when `align` is not a power of two or `heap_size` has no room left.
/// Memory once handed out stays taken for the whole run, so a guest allocates its buffers once and keeps them in its `App`. `heap_alloc_slice` hands out a typed slice with no `unsafe`.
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

/// A slice of `len` copies of `fill` in the Persistent App Heap, for a buffer whose size the guest learns as it runs, such as the pixels of a chart, or for a list that grows past the `App`.
/// Returns `None` when the heap has no room left. The slice stays taken for the whole run, so a guest keeps it in a field of its `App` that starts as `&mut []`.
pub fn heap_alloc_slice<T: Copy>(len: usize, fill: T) -> Option<&'static mut [T]> {
    let size = u32::try_from(size_of::<T>().checked_mul(len)?).ok()?;
    let start = heap_alloc(size, align_of::<T>() as u32)?.cast::<T>();
    for index in 0..len {
        // @SAFETY heap_alloc handed out size bytes aligned for T, which hold len values of T
        unsafe { start.add(index).write(fill) };
    }
    // @SAFETY every one of the len values was written above, and heap_alloc never hands these bytes out again, so this is the one reference to them
    Some(unsafe { core::slice::from_raw_parts_mut(start, len) })
}

/// The text typed since the previous `render()` in the View with the capture, from `FrameContext::typed`, at most `FRAME_TYPED_SIZE` bytes.
/// It is empty in a View without the capture, whose text inputs get the typing through the Host.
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

#[doc(hidden)]
pub const fn create_default_manifest(app_id: [u8; 16]) -> NakManifestSection {
    NakManifestSection {
        app_id,
        app_version: 1,
        permissions: 0,
        stack_size: DEFAULT_STACK_SIZE,
        frame_arena_size: DEFAULT_FRAME_ARENA_SIZE,
        heap_size: DEFAULT_HEAP_SIZE,
    }
}

/// Makes `render` the entry point of the guest. `nak_main!(render)` takes a `render` of a `&mut Ui` and a `&FrameContext`.
/// With `state`, the type of the state, `=` and its first value after `render`, it keeps one value for the whole run and passes it to `render` as a third argument `&mut App`. The first value is a constant expression, and `guests/README.md` shows both forms.
/// The `App` is one symbol, so a single field that is not zero puts the whole `App` into `.data` of the `.nak`. A large array of zeros goes in a `static` of its own or on the heap with `heap_alloc_slice`.
/// The `TextBuffer` of a text field stays in a `static`, because the Host writes into it between two frames. A `TextBuffer` that only holds text to show is a field of the `App` like any other.
/// Defines `nak_render` and the panic handler, so a guest binary calls it exactly once.
/// Takes `stack_size`, `frame_arena_size` and `heap_size` in bytes as its last arguments (defaults 256 KB, 1 MB and 1 MB), the Frame Arena holds at most 16 MB (about 299,000 elements), and `nak-pack` rounds each size up to a 4 KB page.
/// The stack holds at most 4 MB and the heap at most 64 MB. `app_version` is a `u32` written into the header of the `.nak`, 1 by default.
/// A panic stops the guest with `GuestPanic`, and the View keeps its last frame under a banner with the trap.
#[macro_export]
macro_rules! nak_main {
    (@runtime $($field:ident = $value:expr),*) => {
        #[panic_handler]
        fn nak_panic(_: &core::panic::PanicInfo) -> ! {
            // @SAFETY unimp only raises an illegal instruction trap that the Host reports as GuestPanic
            unsafe { core::arch::asm!("unimp", options(noreturn)) }
        }

        const _: () = {
            #[used]
            #[unsafe(link_section = ".nak_manifest")]
            static NAK_MANIFEST: $crate::NakManifestSection = $crate::NakManifestSection {
                $($field: $value,)*
                ..$crate::create_default_manifest($crate::calculate_app_id(env!("CARGO_PKG_NAME")))
            };
        };
    };
    ($render:path, state: $state:ty = $init:expr $(, $field:ident = $value:expr)* $(,)?) => {
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn nak_render(ctx: *mut $crate::FrameContext) {
            static mut NAK_STATE: $state = $init;
            // @SAFETY the guest runs on one thread and safe code cannot call the unsafe nak_render, so this is the one reference to NAK_STATE while render runs
            let state = unsafe { &mut *(&raw mut NAK_STATE) };
            // @SAFETY the Host calls nak_render once per frame with a0 pointing at the FrameContext it wrote at frame_arena_offset
            unsafe { $crate::run_frame(ctx, |ui, frame| $render(ui, frame, state)) }
        }

        $crate::nak_main!(@runtime $($field = $value),*);
    };
    ($render:path $(, $field:ident = $value:expr)* $(,)?) => {
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn nak_render(ctx: *mut $crate::FrameContext) {
            // @SAFETY the Host calls nak_render once per frame with a0 pointing at the FrameContext it wrote at frame_arena_offset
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
        // @SAFETY the check above keeps the destination inside the free part of the committed Frame Arena and copy tolerates any overlap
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

    // Catches a redraw time that loses to a later one or to a 0 asked in the same frame, or that never reaches the FrameContext the Host reads.
    #[test]
    fn a_frame_hands_the_host_the_earliest_nonzero_redraw_time_it_asked_for() {
        let mut ctx = FrameContext::default();
        // @SAFETY ctx is a live FrameContext and the frame writes no element and no text, so the sink never touches an address of the Frame Arena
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
