//! Origin server requests (`Query`, `Action`, and `Stream`) and in-app View navigation (`navigate` and
//! `replace_route`).
//!
//! [`Query`] reads data from the server the app was loaded from and [`Action`] sends state-changing requests. Both are
//! 8-byte handles stored in the `App` state of `nak_main!` so responses persist across frames. Requests are built from
//! a path (a `&str` or a tuple such as `("/live/", photo)`) or with [`req`] (returning a [`Request`] builder for query
//! parameters, metadata, `content_type`, `timeout_ms`, `no_0rtt`, and `quic_only`). Responses arrive as borrowed
//! [`Payload`] values, and failures report [`NetError`] (including [`TransportError::NoNetworkOrigin`] when an app is
//! opened from a local `.nak` file without `nakd`). Call [`Query::fetch`] in every `render` that displays the data,
//! inspect [`Query::data`], [`Query::is_loading`], [`Query::error`], and [`Query::error_body`] in the same frame, and
//! the Host runs `render` again once the response arrives. While [`Query::fetch`] has no `Ok` data on screen, it sets
//! `FRAME_OUTPUT_HOLD` for up to `clamp(rtt + 40 ms, 100 ms, 250 ms)`, so fast responses skip a loading flash. On an
//! app load after the opening frame of the window, the Host keeps the loading page or the previous View on screen until
//! the first frame that does not hold. Inside a running app, it holds the previous frame when a click, key, pointer
//! button, or navigation triggered it, and the frame right after it. A load ready before the opening frame of the
//! window shows at once, and refreshes triggered by [`Query::invalidate`] keep existing `Ok` data visible without
//! holding. Set `prefetch_route = true` in `nak_main!` to let `nakd` send the initial route's `Query` reply alongside
//! the app image.
//!
//! Reach for [`Query::fetch_swr`] on search boxes, filters, and controls whose request changes frequently. It holds
//! like [`Query::fetch`] while it has no `Ok` data, then keeps previous `Ok` data interactive on screen without holding
//! while updated responses load. For fields that save while the user types, keep one [`Action`] per field alongside a
//! dirty flag in `App`, poll [`Action::take_completed`] ahead of [`Action::send`], and clear the dirty flag once `send`
//! returns `true`.
//!
//! Each active handle allocates a 32 KiB receive buffer from the persistent heap on its first request (or the size set
//! by `set_buffer_bytes`), and up to 256 handles can hold slots at once. Because `nak_main!` defaults `heap_size` to 1
//! MB (enough for roughly 30 default 32 KiB buffers), apps keeping more handles raise `heap_size` in `nak_main!`.
//! Answers exceeding a `Query`'s buffer succeed automatically on a second round trip at the server's reported size,
//! which [`Query::set_buffer_bytes`] avoids.
//!
//! [`Stream`] subscribes to a server-pushed stream from a `nakd` `Router` handler or an `--upstream` backend. Call
//! [`Stream::open`] in every `render` that displays the stream and read incoming data with [`Stream::next_message`] (or
//! [`Stream::next_chunk`] for raw byte chunks), and the Host runs `render` again as new data arrives. Each `Stream`
//! allocates a 64 KiB buffer, which [`Stream::set_buffer_bytes`] raises for larger messages.
//!
//! Guests that omit `Query`, `Action`, `Stream`, `navigate` and the lines of [`crate::log`] drop all request tables and
//! frame hooks at link time.

use core::mem;
use core::ptr;

use nak_abi::element::UiElement;
use nak_abi::frame::{FRAME_OUTPUT_HOLD, FRAME_OUTPUT_REQUEST_REDRAW, FrameContext};
use nak_abi::queue::{MAX_SQES, OP_NAVIGATE_ROUTE, OP_SCROLL_INTO_VIEW, SQE_REPLACE_ROUTE, Sqe};
use nak_abi::wire::MAX_ROUTE_BYTES;
use nak_ui::TextSource;

pub use nak_abi::wire::{CONTENT_BYTES, CONTENT_JSON, CONTENT_POD, CONTENT_POSTCARD, CONTENT_UTF8};

pub use action::Action;
pub use payload::{NetError, Payload, TransportError};
pub use query::Query;
pub use request::{IntoRequest, PathSource, Request, encode_percent, req};
pub use stream::Stream;

use crate::log::LineWriter;

mod action;
mod blocks;
mod payload;
mod payload_state;
mod query;
mod request;
mod slots;
mod stream;

/// Adds the lines of a panic to the list of the frame and returns the address and the count of the list.
pub(crate) type SubmitPanicLines = unsafe fn(&[Sqe]) -> [u32; 2];

// @PERF Plain `static mut`s let LLVM fold an unwritten hook to `None`. `arm_frame_hooks` writes `FINISH_FRAME`, while only
// `Query`, `Action`, and `Stream` write `START_FRAME`, so a guest that only calls `navigate` omits the CQE drain at link
// time. An atomic load would survive dead-code elimination in `run_frame`
pub(crate) static mut START_FRAME: Option<unsafe fn(*mut FrameContext)> = None;
pub(crate) static mut FINISH_FRAME: Option<unsafe fn(*mut FrameContext)> = None;
/// Written by `arm_frame_hooks`, so the panic handler adds its line to the list of the frame only in a guest that has one.
pub(crate) static mut PANIC_SUBMIT: Option<SubmitPanicLines> = None;
/// Current frame timestamp in microseconds, written by `run_frame` and read by `Query`, `Action`, and `Stream`.
pub(crate) static mut FRAME_US: u64 = 0;
// @SAFETY Any bytes make a valid `Sqe`, zeros included. A guest runs on one thread, and every access goes through a raw
// pointer without a reference to the static
static mut SQE_BUF: [Sqe; MAX_SQES as usize] = unsafe { mem::zeroed() };
static mut SQE_LEN: u32 = 0;
static mut ROUTE_BUF: [u8; MAX_ROUTE_BYTES] = [0; MAX_ROUTE_BYTES];

/// Navigates the View to `route` (an in-app `/path`, `?query`, or `#fragment` such as `"/gallery"`, `"?tab=2"`, or
/// `"#top"`), resolved relative to the current route like `Ui::link_to`. Pushes a new history entry when user input (a
/// click, key press, or field submit) reached the guest since its last push, and replaces the active entry otherwise so
/// programmatic redirects do not flood Back history.
///
/// Because `render()` emits the destination UI in the same frame, path changes reset scroll offsets to the top and
/// `#fragment` targets scroll on this frame's solve, while the next `render()` observes the updated `Frame::route()` with
/// `Frame::is_route_changed()` set. Navigating to the route already on screen leaves the View unchanged and preserves any
/// pending push activation. If called multiple times in one frame, the last call wins. `route` takes any `TextSource`,
/// such as `("?tag=", tag)`, and is copied immediately, so it may live on the stack. Empty, overlong (`> 4096` bytes),
/// or invalid routes leave the current route unchanged and log a warning to the DevTools Console.
pub fn navigate(route: impl TextSource) {
    write_route(route, 0);
}

/// Updates the current route to `route` (resolved like [`navigate`]) and replaces the active history entry without
/// pushing. Existing scroll offsets stay untouched, even when the path or `#fragment` changes.
pub fn replace_route(route: impl TextSource) {
    write_route(route, SQE_REPLACE_ROUTE);
}

/// Appends `sqe` to this frame's submission list and returns `true` if queued. A route or scroll submission overwrites
/// any earlier submission with the same opcode in this frame.
pub(crate) fn submit(sqe: Sqe) -> bool {
    let replaces = sqe.op == OP_NAVIGATE_ROUTE || sqe.op == OP_SCROLL_INTO_VIEW;
    // @SAFETY A guest runs on one thread, `len` stays at most `MAX_SQES`, and every slot read or written lies below it
    // inside `SQE_BUF`
    unsafe {
        arm_frame_hooks();
        let buf = (&raw mut SQE_BUF).cast::<Sqe>();
        let len = (&raw const SQE_LEN).read();
        let same_op = if replaces {
            (0..len).find(|&at| (*buf.add(at as usize)).op == sqe.op)
        } else {
            None
        };
        let at = same_op.unwrap_or(len);
        if at == MAX_SQES {
            return false;
        }
        buf.add(at as usize).write(sqe);
        if at == len {
            (&raw mut SQE_LEN).write(len + 1);
        }
    }
    true
}

/// Makes `run_frame` close the list of every later frame and gives the panic handler a list to write into.
pub(crate) fn arm_frame_hooks() {
    // @SAFETY A guest runs on one thread, and `run_frame` reads `FINISH_FRAME` only after `render` returns
    unsafe {
        (&raw mut FINISH_FRAME).write(Some(write_sqe_list));
        (&raw mut PANIC_SUBMIT).write(Some(submit_panic_lines));
    }
}

pub(crate) fn count_log_places() -> u32 {
    // @SAFETY A guest runs on one thread
    let len = unsafe { (&raw const SQE_LEN).read() };
    (MAX_SQES - slots::RESERVED_VIEW_SQES).saturating_sub(len)
}

fn write_route(route: impl TextSource, flags: u16) {
    let buf = (&raw mut ROUTE_BUF).cast::<u8>();
    // @SAFETY `ROUTE_BUF` holds `MAX_ROUTE_BYTES` bytes, a guest runs on one thread, and no reference reaches the buffer
    let mut writer = unsafe { LineWriter::new(buf, MAX_ROUTE_BYTES) };
    let fits = route.write_into(&mut writer, &mut UiElement::default());
    submit_route(buf, if fits { writer.len() } else { 0 }, flags);
}

fn submit_route(buf: *const u8, len: usize, flags: u16) {
    if len == 0 {
        withdraw(OP_NAVIGATE_ROUTE);
        return crate::log::warn_refused_route();
    }
    submit(Sqe {
        op: OP_NAVIGATE_ROUTE,
        flags,
        path_offset: buf.addr() as u32,
        path_len: len as u32,
        ..Sqe::default()
    });
}

// Takes the submission of `op` out of this frame's list, so a refused call is the last call of the frame
fn withdraw(op: u16) {
    // @SAFETY A guest runs on one thread, `len` stays at most `MAX_SQES`, and every slot read or written lies below it
    // inside `SQE_BUF`
    unsafe {
        let buf = (&raw mut SQE_BUF).cast::<Sqe>();
        let len = (&raw const SQE_LEN).read();
        if let Some(at) = (0..len).find(|&at| (*buf.add(at as usize)).op == op) {
            let after = at as usize + 1;
            ptr::copy(buf.add(after), buf.add(at as usize), len as usize - after);
            (&raw mut SQE_LEN).write(len - 1);
        }
    }
}

// Publishes this frame's `Sqe` slice and its hold, redraw and wake requests in `FrameContext` for Host Pass 0 and resets
// `SQE_LEN` for the next frame while leaving `SQE_BUF` intact through Pass 0
unsafe fn write_sqe_list(context: *mut FrameContext) {
    crate::log::finish_frame();
    // @SAFETY `run_frame` passes the FrameContext of the frame after `render` returned, and a guest runs on one thread
    unsafe {
        if slots::take_hold_request() {
            (*context).output_flags |= FRAME_OUTPUT_HOLD;
        }
        if slots::check_followup_frame() {
            (*context).output_flags |= FRAME_OUTPUT_REQUEST_REDRAW;
            let wake_at_us = (*context).timestamp_us + 1;
            if (*context).wake_at_us == 0 || wake_at_us < (*context).wake_at_us {
                (*context).wake_at_us = wake_at_us;
            }
        }
        let len = (&raw const SQE_LEN).read();
        (*context).sqe_offset = if len == 0 {
            0
        } else {
            (&raw const SQE_BUF).addr() as u32
        };
        (*context).sqe_count = len as u16;
        (&raw mut SQE_LEN).write(0);
    }
}

// Adds the lines of a panic after the entries of the frame, over the last ones when the list is full, and returns the
// address and the count of the list. The Host reads only the log lines of a frame that panicked
unsafe fn submit_panic_lines(lines: &[Sqe]) -> [u32; 2] {
    // @SAFETY A guest runs on one thread, `lines` holds at most two entries, and `at + lines.len()` stays at most
    // `MAX_SQES` inside `SQE_BUF`
    unsafe {
        let at = (&raw const SQE_LEN).read().min(MAX_SQES - lines.len() as u32);
        let buf = (&raw mut SQE_BUF).cast::<Sqe>().add(at as usize);
        ptr::copy_nonoverlapping(lines.as_ptr(), buf, lines.len());
        [(&raw const SQE_BUF).addr() as u32, at + lines.len() as u32]
    }
}

#[cfg(any(test, feature = "host-sim"))]
pub(crate) fn reset_statics() {
    slots::reset_statics();
    // @SAFETY A guest runs on one thread, and a test of the Host holds its own lock over the statics of the SDK
    unsafe {
        (&raw mut SQE_LEN).write(0);
        (&raw mut START_FRAME).write(None);
        (&raw mut FINISH_FRAME).write(None);
        (&raw mut PANIC_SUBMIT).write(None);
        (&raw mut FRAME_US).write(0);
    }
}

#[cfg(any(test, feature = "host-sim"))]
pub(crate) fn copy_sqe_list(count: u16, out: &mut [Sqe]) -> usize {
    let count = usize::from(count).min(MAX_SQES as usize).min(out.len());
    // @SAFETY `count` stays inside `SQE_BUF` and `out`, and `write_sqe_list` left the list of the frame there
    unsafe { ptr::copy_nonoverlapping((&raw const SQE_BUF).cast::<Sqe>(), out.as_mut_ptr(), count) };
    count
}

#[cfg(test)]
mod tests;
