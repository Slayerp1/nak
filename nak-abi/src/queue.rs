//! Submission (`Sqe`) and completion (`Cqe`) records for guest requests across `render()` frames.
//!
//! Start at [`Sqe`] for a request, its `OP_*` opcodes, and `SQE_*` flags, and at [`Cqe`] for a completion and its outcome.

use bytemuck::{Pod, Zeroable};

/// Maximum number of requests a guest can submit in one frame at `FrameContext::sqe_offset`.
pub const MAX_SQES: u32 = 256;
/// Maximum unread completions queued for a View. Submitting another request at this limit stops the View.
pub const MAX_WAITING_CQES: usize = 1024;
/// Maximum concurrent in-flight ops per guest instance, counting every op that holds a `user_data` from submission until
/// its `Cqe` or `OP_CANCEL` (`OP_QUERY`, `OP_ACTION`, `OP_STREAM_OPEN` until its response header arrives, and each active
/// `OP_STREAM_READ`). Submitting past this limit completes with `wire::TRANSPORT_ERR_TOO_MANY_OPS`.
pub const MAX_IN_FLIGHT_OPS: usize = 128;
/// Maximum concurrent streams per guest instance, counted from `OP_STREAM_OPEN` until the stream ends or closes. Submitting
/// an `OP_STREAM_OPEN` at this limit completes with `wire::TRANSPORT_ERR_TOO_MANY_OPS`.
pub const MAX_OPEN_STREAMS: usize = 32;
/// Maximum request timeout in milliseconds. Larger `Sqe::timeout_ms` values clamp to this limit.
pub const MAX_TIMEOUT_MS: u32 = 120_000;

/// Idempotent read request to the app's origin server (safe to retry).
pub const OP_QUERY: u16 = 1;
/// State-changing request to the app's origin server, sent at most once without automatic retry.
pub const OP_ACTION: u16 = 2;
/// Opens a server-to-guest stream and completes once at its response header (returning at most `wire::MAX_STREAM_CHUNK_LEN`
/// initial or error payload bytes).
pub const OP_STREAM_OPEN: u16 = 3;
/// Reads the next chunk (up to `wire::MAX_STREAM_CHUNK_LEN` bytes) from the open stream in `Sqe::handle`.
pub const OP_STREAM_READ: u16 = 4;
/// Cancels the in-flight request matching `Sqe::user_data`, or closes the stream in `Sqe::handle`.
pub const OP_CANCEL: u16 = 5;
/// Navigates the View to the in-app route (path, query, or fragment) at `Sqe::path_ptr`.
pub const OP_NAVIGATE_ROUTE: u16 = 6;
/// Scrolls the element with id `Sqe::user_data` into view.
pub const OP_SCROLL_INTO_VIEW: u16 = 7;
/// Writes the UTF-8 line at `Sqe::path_ptr` to the `Console` tab of DevTools as information.
pub const OP_LOG_INFO: u16 = 8;
/// Like `OP_LOG_INFO`, as a warning.
pub const OP_LOG_WARNING: u16 = 9;
/// Like `OP_LOG_INFO`, as an error.
pub const OP_LOG_ERROR: u16 = 10;
/// The bytes of one line of `OP_LOG_INFO`, `OP_LOG_WARNING` or `OP_LOG_ERROR`.
pub const MAX_LOG_LEN: usize = 1024;

/// Holds an `OP_QUERY` until the handshake finishes so it is excluded from `0-RTT` early data.
pub const SQE_NO_0RTT: u16 = 1 << 0;
/// Replaces the active history entry on `OP_NAVIGATE_ROUTE` without pushing a new one.
pub const SQE_REPLACE_ROUTE: u16 = 1 << 1;
/// Discards the response body when an `OP_QUERY` fails so the `recv` buffer keeps the previous response.
pub const SQE_DROP_ERROR_BODY: u16 = 1 << 2;
/// Requires QUIC transport. When the origin is on the TCP fallback, waits up to 5 s for an in-progress or newly
/// retried QUIC handshake (at most once every 10 s after a lost QUIC attempt), failing with
/// `wire::TRANSPORT_ERR_QUIC_UNAVAILABLE` during the retry pause or if QUIC is unavailable.
pub const SQE_QUIC_ONLY: u16 = 1 << 3;
/// Aligns the target of `OP_SCROLL_INTO_VIEW` to the start edge of each ancestor scroll container. Without this flag, each
/// container scrolls to the nearest edge.
pub const SQE_SCROLL_START: u16 = 1 << 4;

/// Set on an `OP_STREAM_OPEN` or `OP_STREAM_READ` completion whose stream stays open (including a read rejected with
/// `wire::TRANSPORT_ERR_TOO_MANY_OPS` or cancelled by `user_data`), carrying the live handle in `Cqe::handle`. Clear once
/// the stream has ended (clean `FIN` at open or read, terminal error, or non-`OK` open response) and on all other ops.
pub const CQE_MORE: u16 = 1 << 0;
/// Indicates that the request was sent in `0-RTT` early data.
pub const CQE_0RTT_USED: u16 = 1 << 1;
/// The `bytes_written` bytes at `recv_ptr` are valid UTF-8.
pub const CQE_UTF8: u16 = 1 << 2;
/// The request ran over the TCP fallback.
pub const CQE_DEGRADED: u16 = 1 << 3;

/// The server responded with an OK status, stored in `Cqe::code`.
pub const CQE_OUTCOME_OK: u8 = 0;
/// The server responded with an application error status, stored in `Cqe::code`.
pub const CQE_OUTCOME_APP_ERROR: u8 = 1;
/// The request failed at the transport layer before an application response arrived. `Cqe::code` holds a
/// `wire::TRANSPORT_ERR_*` code.
pub const CQE_OUTCOME_TRANSPORT_ERROR: u8 = 2;
/// The guest cancelled the request (`Cqe::code` is `0`). For `OP_ACTION`, the server may already have executed it.
pub const CQE_OUTCOME_CANCELLED: u8 = 3;

/// One guest submission entry in the array at `FrameContext::sqe_offset`. Readable slices (`path`, `meta`, `send`) must lie
/// in `.rodata`, `.data + .bss`, the heap, or the readable tail of the Frame Arena, and `recv_ptr` must lie in the heap.
/// Any slice with length `0` requires a pointer of `0`, and a non-zero `content_type` requires `send_len > 0`. Pass 0
/// rejects unknown ops or flags, non-zero unused or reserved fields, and out-of-bounds slices.
///
/// `OP_QUERY`, `OP_ACTION`, and `OP_STREAM_OPEN` take a non-zero `user_data` and a non-empty `path`. `OP_QUERY` and
/// `OP_STREAM_OPEN` also require a non-empty `recv` buffer, while `OP_ACTION` allows `recv_ptr == 0` with `recv_len == 0`.
/// `OP_STREAM_READ` takes a non-zero `user_data`, an open stream `handle`, a non-empty `recv` buffer, and a `timeout_ms` of
/// `0`. Each of those four ops completes once with a `Cqe` carrying its `user_data`. `OP_CANCEL` takes either `user_data`
/// or `handle` (not both). `OP_NAVIGATE_ROUTE` takes a `path` and optional `SQE_REPLACE_ROUTE`, plus the sentinel
/// `path_ptr == 0` with `path_len` of `0` or `MAX_ROUTE_LEN + 1` for routes rejected by the SDK as empty or overlong.
/// `OP_SCROLL_INTO_VIEW` takes an element id (other than `0` and `DISABLED_ID`) in `user_data` and optional
/// `SQE_SCROLL_START`. The three log ops take a `path` of 1 to `MAX_LOG_LEN` bytes and leave every other field at 0.
/// `OP_CANCEL`, `OP_NAVIGATE_ROUTE`, `OP_SCROLL_INTO_VIEW` and the log ops do not emit their own `Cqe`.
///
/// After a `GuestPanic` the Host reads the log ops of the list at `FrameContext::sqe_offset` from the same sections as
/// a frame that returned, and skips every other entry, so a panic handler can leave its message in the `Console`.
// @INVARIANT Integer-only fields without padding, so a guest writes the array with plain stores and the Host copies it whole
#[rustfmt::skip]
#[repr(C, align(8))]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
pub struct Sqe {
    /// Non-zero caller token echoed in `Cqe` (unique across open network requests), target element id for
    /// `OP_SCROLL_INTO_VIEW`, or `0` when unused.
    pub user_data    : u64,
    /// Request opcode (`OP_*`).
    pub op           : u16,
    /// Bitmask of `SQE_*` flags valid for `op`.
    pub flags        : u16,
    /// Target stream handle for `OP_STREAM_READ` or stream `OP_CANCEL`, or `0`.
    pub handle       : u32,
    /// Timeout in milliseconds (`0` uses the Host default, clamped to `MAX_TIMEOUT_MS`), or `0` for ops without a timeout.
    pub timeout_ms   : u32,
    /// Guest address of the UTF-8 request path, route or log line, or `0`.
    pub path_ptr     : u32,
    /// Byte length of the path at `path_ptr`, at most `MAX_ROUTE_LEN` (or `MAX_ROUTE_LEN + 1` with `path_ptr == 0`), and
    /// at most `MAX_LOG_LEN` for a log line.
    pub path_len     : u32,
    /// Guest address of the encoded metadata pairs, or `0`.
    pub meta_ptr     : u32,
    /// Byte length of the metadata at `meta_ptr`, at most `MAX_SQE_META_LEN`.
    pub meta_len     : u32,
    /// Guest address of the request body, or `0`.
    pub send_ptr     : u32,
    /// Byte length of the request body. Across one frame, `path_len + meta_len + send_len` sums to at most
    /// `MAX_SQE_SEND_BYTES_PER_FRAME`.
    pub send_len     : u32,
    /// Guest heap address where the Host writes the response payload, or `0` when `recv_len` is `0`.
    pub recv_ptr     : u32,
    /// Capacity in bytes at `recv_ptr`, at most `MAX_SQE_RECV_LEN`.
    pub recv_len     : u32,
    /// Request body `wire::CONTENT_*` tag up to `255` or a tag of the app from `256` when `send_len > 0`, or `0`.
    pub content_type : u16,
    /// Reserved, must be `0`.
    pub reserved0    : u16,
    /// Reserved, must be `0`.
    pub reserved1    : u64,
}

/// One completion entry in the array at `FrameContext::cqe_offset`, ordered oldest first.
#[rustfmt::skip]
#[repr(C, align(8))]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
pub struct Cqe {
    /// Matching `Sqe::user_data` of the completed request.
    pub user_data     : u64,
    /// Matching `Sqe::op` of the completed request.
    pub op            : u16,
    /// Completion outcome (`CQE_OUTCOME_*`).
    pub outcome       : u8,
    /// Reserved, set to `0`.
    pub reserved      : u8,
    /// Bitmask of `CQE_*` flags.
    pub flags         : u16,
    /// Response `wire::CONTENT_*` tag or tag of the app reported by the server, or `0`.
    pub content_type  : u16,
    /// Stream handle for subsequent `OP_STREAM_READ` or stream `OP_CANCEL` ops, non-zero whenever `CQE_MORE` is set and
    /// `0` otherwise.
    pub handle        : u32,
    /// Number of payload bytes written to `recv_ptr`, or `0` on transport failure, cancellation, or dropped error body.
    pub bytes_written : u32,
    /// Application status on `CQE_OUTCOME_OK` and `CQE_OUTCOME_APP_ERROR`, `wire::TRANSPORT_ERR_*` on transport failure,
    /// or `0` when cancelled.
    pub code          : u32,
    /// Total response body length declared by the server, or `u32::MAX` when unknown.
    pub body_len_hint : u32,
}

const _: () = {
    use core::mem::{align_of, offset_of, size_of};

    assert!(size_of::<Sqe>() == 64 && align_of::<Sqe>() == 8);
    assert!(offset_of!(Sqe, user_data) == 0);
    assert!(offset_of!(Sqe, op) == 8);
    assert!(offset_of!(Sqe, flags) == 10);
    assert!(offset_of!(Sqe, handle) == 12);
    assert!(offset_of!(Sqe, timeout_ms) == 16);
    assert!(offset_of!(Sqe, path_ptr) == 20);
    assert!(offset_of!(Sqe, path_len) == 24);
    assert!(offset_of!(Sqe, meta_ptr) == 28);
    assert!(offset_of!(Sqe, meta_len) == 32);
    assert!(offset_of!(Sqe, send_ptr) == 36);
    assert!(offset_of!(Sqe, send_len) == 40);
    assert!(offset_of!(Sqe, recv_ptr) == 44);
    assert!(offset_of!(Sqe, recv_len) == 48);
    assert!(offset_of!(Sqe, content_type) == 52);
    assert!(offset_of!(Sqe, reserved0) == 54);
    assert!(offset_of!(Sqe, reserved1) == 56);
    assert!(size_of::<Cqe>() == 32 && align_of::<Cqe>() == 8);
    assert!(offset_of!(Cqe, user_data) == 0);
    assert!(offset_of!(Cqe, op) == 8);
    assert!(offset_of!(Cqe, outcome) == 10);
    assert!(offset_of!(Cqe, reserved) == 11);
    assert!(offset_of!(Cqe, flags) == 12);
    assert!(offset_of!(Cqe, content_type) == 14);
    assert!(offset_of!(Cqe, handle) == 16);
    assert!(offset_of!(Cqe, bytes_written) == 20);
    assert!(offset_of!(Cqe, code) == 24);
    assert!(offset_of!(Cqe, body_len_hint) == 28);
    assert!(MAX_SQES <= u16::MAX as u32);
};
