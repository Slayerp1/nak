//! Lines an app writes to the `Console` tab of DevTools, where they sit beside the lines of the Host.
//!
//! [`info`], [`warn`] and [`error`] take any `TextSource`, such as `("loaded ", count)`, and the
//! [`info!`](crate::info), [`warn!`](crate::warn) and [`error!`](crate::error) macros take the arguments of `format!`.
//! Each call copies its text, so the text may live on the stack. A frame holds up to 32 lines and 8 KB of text, a line
//! holds up to `MAX_LOG_BYTES` bytes and is cut at a character boundary past that, and an empty line is skipped. Lines
//! past those limits are dropped, a log call made while the arguments of another one are formatted is dropped too, and
//! the frame ends with a warning that counts them. The Host turns control, BiDi, separator, private-use, and invisible
//! formatting characters into spaces.
//!
//! `nak --log-stderr <app>` also writes the lines to the terminal. When the app panics, the lines its last frame wrote
//! reach the `Console` too, followed by the error line `the app panicked`.

use core::fmt;
use core::mem;
use core::ptr;

use nak_abi::element::UiElement;
use nak_abi::frame::FrameContext;
use nak_abi::queue::{MAX_LOG_BYTES, OP_LOG_ERROR, OP_LOG_INFO, OP_LOG_WARNING, Sqe};
use nak_abi::wire::MAX_ROUTE_BYTES;
use nak_ui::{TextPart, TextSink, TextSource};

use crate::{SIGNED_DIGITS, format_number, net, write_parts};

pub(crate) const MAX_LOG_BYTES_PER_FRAME: u32 = (LOG_TEXT_BYTES + DROPPED_NOTE_BYTES) as u32;
const MAX_LOG_LINES: u32 = 32;
const LOG_TEXT_BYTES: usize = 8 * 1024;
const DROPPED_NOTE_BYTES: usize = 64;
const PANIC_LINE: &str = "the app panicked";

// @SAFETY A guest runs on one thread, and every access goes through a raw pointer without a reference to the static
static mut LOG_TEXT: [u8; LOG_TEXT_BYTES] = [0; LOG_TEXT_BYTES];
static mut LOG_TEXT_USED: u32 = 0;
static mut LOG_LINES: u32 = 0;
static mut LOG_DROPPED: u32 = 0;
static mut IS_WRITING: bool = false;
static mut DROPPED_NOTE: [u8; DROPPED_NOTE_BYTES] = [0; DROPPED_NOTE_BYTES];
// @SAFETY Any bytes make a valid `Sqe`, zeros included
static mut PANIC_SQE: Sqe = unsafe { mem::zeroed() };
pub(crate) static mut FRAME_CONTEXT: *mut FrameContext = ptr::null_mut();

/// Writes `text` to the `Console` as information.
pub fn info(text: impl TextSource) {
    write_text(OP_LOG_INFO, text);
}

/// Writes `text` to the `Console` as a warning.
pub fn warn(text: impl TextSource) {
    write_text(OP_LOG_WARNING, text);
}

/// Writes `text` to the `Console` as an error.
pub fn error(text: impl TextSource) {
    write_text(OP_LOG_ERROR, text);
}

/// Adds the warning that counts dropped lines and an error line after the lines of the frame, and points the
/// `FrameContext` of the frame at the list, for the panic handler of `nak_main!`. The handler leaves the `PanicInfo`
/// unread, since a read of it keeps the location and the message of every panic in the image, absolute source paths
/// included.
#[doc(hidden)]
pub fn write_panic() {
    // @SAFETY A guest runs on one thread, and the panic handler stops the frame after this returns
    let context = unsafe { (&raw const FRAME_CONTEXT).read() };
    if context.is_null() {
        return;
    }
    let panic_line = Sqe {
        op: OP_LOG_ERROR,
        path_offset: PANIC_LINE.as_ptr().addr() as u32,
        path_len: PANIC_LINE.len() as u32,
        ..Sqe::default()
    };
    // @SAFETY A guest runs on one thread, `context` is the FrameContext `run_frame` stored for this frame, which
    // `render` does not borrow, and the hook of `net` writes inside `SQE_BUF`
    unsafe {
        let [sqe_offset, sqe_count] = match (&raw const net::PANIC_SUBMIT).read() {
            Some(submit_panic_lines) => match take_dropped_note() {
                Some(note) => submit_panic_lines(&[note, panic_line]),
                None => submit_panic_lines(&[panic_line]),
            },
            None => {
                (&raw mut PANIC_SQE).write(panic_line);
                [(&raw const PANIC_SQE).addr() as u32, 1]
            }
        };
        (*context).sqe_offset = sqe_offset;
        (*context).sqe_count = sqe_count as u16;
    }
}

pub(crate) fn finish_frame() {
    if let Some(note) = take_dropped_note() {
        net::submit(note);
    }
    // @SAFETY A guest runs on one thread
    unsafe {
        (&raw mut LOG_TEXT_USED).write(0);
        (&raw mut LOG_LINES).write(0);
    }
}

// The line writer keeps `core::fmt` out of guests that navigate.
pub(crate) fn warn_refused_route() {
    write_line(OP_LOG_WARNING, |line| {
        line.push("skipped a route outside 1 to ");
        line.push_u32(MAX_ROUTE_BYTES as u32);
        line.push(" bytes");
    });
}

#[cfg(any(test, feature = "host-sim"))]
pub(crate) fn reset_statics() {
    // @SAFETY A guest runs on one thread, and a test of the Host holds its own lock over the statics of the SDK
    unsafe {
        (&raw mut LOG_TEXT_USED).write(0);
        (&raw mut LOG_LINES).write(0);
        (&raw mut LOG_DROPPED).write(0);
        (&raw mut IS_WRITING).write(false);
        (&raw mut FRAME_CONTEXT).write(ptr::null_mut());
    }
}

fn write_text(op: u16, text: impl TextSource) {
    write_line(op, |line| {
        text.write_into(line, &mut UiElement::default());
    });
}

// Once the frame is full, a line runs its writer with a room of 0 bytes, so an empty line stays uncounted and any other
// line counts as dropped. A call made while the arguments of another call are formatted gets a room of 0 bytes too,
// since both would write at the same place of `LOG_TEXT`
fn write_line(op: u16, write: impl FnOnce(&mut LineWriter)) {
    // @SAFETY A guest runs on one thread, and the writer stays inside the free part of `LOG_TEXT`
    unsafe {
        let used = (&raw const LOG_TEXT_USED).read() as usize;
        let lines = (&raw const LOG_LINES).read();
        let is_nested = (&raw const IS_WRITING).read();
        let has_place = !is_nested && lines < MAX_LOG_LINES && net::count_log_places() > 0;
        let cap = if has_place {
            MAX_LOG_BYTES.min(LOG_TEXT_BYTES - used)
        } else {
            0
        };
        let mut line = LineWriter::new((&raw mut LOG_TEXT).cast::<u8>().add(used), cap);
        if has_place {
            (&raw mut IS_WRITING).write(true);
        }
        write(&mut line);
        if has_place {
            (&raw mut IS_WRITING).write(false);
        }
        if line.is_cut && cap < MAX_LOG_BYTES {
            (&raw mut LOG_DROPPED).write((&raw const LOG_DROPPED).read().saturating_add(1));
            net::arm_frame_hooks();
            return;
        }
        if line.len == 0 {
            return;
        }
        net::submit(Sqe {
            op,
            path_offset: line.start.addr() as u32,
            path_len: line.len as u32,
            ..Sqe::default()
        });
        (&raw mut LOG_TEXT_USED).write((used + line.len) as u32);
        (&raw mut LOG_LINES).write(lines + 1);
    }
}

fn take_dropped_note() -> Option<Sqe> {
    // @SAFETY A guest runs on one thread, and the note stays inside `DROPPED_NOTE`
    unsafe {
        let dropped = (&raw const LOG_DROPPED).read();
        if dropped == 0 {
            return None;
        }
        (&raw mut LOG_DROPPED).write(0);
        let mut note = LineWriter::new((&raw mut DROPPED_NOTE).cast::<u8>(), DROPPED_NOTE_BYTES);
        note.push_u32(dropped);
        note.push(" more log line");
        if dropped > 1 {
            note.push("s");
        }
        note.push(" did not fit in this frame");
        Some(Sqe {
            op: OP_LOG_WARNING,
            path_offset: note.start.addr() as u32,
            path_len: note.len as u32,
            ..Sqe::default()
        })
    }
}

pub(crate) struct LineWriter {
    start: *mut u8,
    len: usize,
    cap: usize,
    is_cut: bool,
}

impl LineWriter {
    /// # Safety
    ///
    /// The `cap` bytes at `start` lie in a static, and only this writer reaches them while it lives.
    pub(crate) unsafe fn new(start: *mut u8, cap: usize) -> Self {
        Self {
            start,
            len: 0,
            cap,
            is_cut: false,
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.len
    }

    fn push(&mut self, text: &str) -> bool {
        let room = self.cap - self.len;
        let mut cut = text.len().min(room);
        while !text.is_char_boundary(cut) {
            cut -= 1;
        }
        // @SAFETY `cut` bytes fit the `cap - len` free bytes after `start + len`, and `text` lies outside the statics a
        // writer fills
        unsafe { ptr::copy_nonoverlapping(text.as_ptr(), self.start.add(self.len), cut) };
        self.len += cut;
        self.is_cut |= cut < text.len();
        cut == text.len()
    }

    fn push_u32(&mut self, value: u32) {
        self.push(format_number(value, false, &mut [0; SIGNED_DIGITS]));
    }
}

impl TextSink for LineWriter {
    fn borrow_text(&mut self, _element: &mut UiElement, text: &str) -> bool {
        self.push(text)
    }

    fn write_text_fmt(&mut self, _element: &mut UiElement, args: fmt::Arguments<'_>) -> bool {
        fmt::write(self, args).is_ok()
    }

    fn write_text_parts(&mut self, _element: &mut UiElement, parts: &[TextPart<'_>]) -> bool {
        write_parts(self, parts).is_ok()
    }
}

impl fmt::Write for LineWriter {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        if self.push(text) { Ok(()) } else { Err(fmt::Error) }
    }
}

#[cfg(test)]
pub(crate) fn read_line(sqe: &Sqe) -> &'static str {
    let statics = [
        ((&raw const LOG_TEXT).cast::<u8>(), LOG_TEXT_BYTES),
        ((&raw const DROPPED_NOTE).cast::<u8>(), DROPPED_NOTE_BYTES),
        (PANIC_LINE.as_ptr(), PANIC_LINE.len()),
    ];
    let (start, len) = (statics.into_iter())
        .find(|&(start, len)| sqe.path_offset.wrapping_sub(start.addr() as u32) < len as u32)
        .expect("the line lies in a static of the log");
    let at = sqe.path_offset.wrapping_sub(start.addr() as u32) as usize;
    assert!(at + sqe.path_len as usize <= len);
    // @SAFETY The test holds the lock of the statics, and the line lies inside the static found above
    let bytes = unsafe { core::slice::from_raw_parts(start.add(at), sqe.path_len as usize) };
    core::str::from_utf8(bytes).expect("a log line is UTF-8")
}
