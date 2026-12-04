//! Pass 0 snapshot and validation of a guest frame's `Sqe` submission list for both visible and hidden renders.
//! Copies the table and any navigation paths once before checking per-opcode invariants so the View reads trusted memory.

use core::hint::cold_path;

use super::LayoutError;
use crate::sandbox::GuestArena;
use nak_abi::element::DISABLED_ID;
use nak_abi::frame::FrameContext;
use nak_abi::queue::{
    OP_ACTION, OP_CANCEL, OP_NAVIGATE_ROUTE, OP_QUERY, OP_SCROLL_INTO_VIEW, OP_STREAM_OPEN,
    OP_STREAM_READ, SQE_DROP_ERROR_BODY, SQE_NO_0RTT, SQE_QUIC_ONLY, SQE_REPLACE_ROUTE,
    SQE_SCROLL_START, Sqe,
};
use nak_abi::wire::{
    MAX_ROUTE_LEN, MAX_SQE_META_LEN, MAX_SQE_RECV_LEN, MAX_SQE_SEND_BYTES_PER_FRAME,
};

const REFUSED_ROUTE_LENS: [u32; 2] = [0, MAX_ROUTE_LEN as u32 + 1];

/// Validated `Sqe` submissions for one frame in submission order, with `OP_NAVIGATE_ROUTE` paths packed contiguously in
/// `bytes`.
#[derive(Default)]
pub struct SqeList {
    sqes: Vec<Sqe>,
    bytes: Vec<u8>,
}

impl SqeList {
    pub fn is_empty(&self) -> bool {
        self.sqes.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = (Sqe, &[u8])> {
        let mut start = 0;
        self.sqes.iter().map(move |sqe| {
            let len = if is_path_copied(sqe) {
                sqe.path_len as usize
            } else {
                0
            };
            let bytes = &self.bytes[start..start + len];
            start += len;
            (*sqe, bytes)
        })
    }

    fn clear(&mut self) {
        self.sqes.clear();
        self.bytes.clear();
    }
}

/// Captures and validates the frame's `Sqe` submissions from `ctx` into `list`. Requires `sqe_offset == 0` when empty.
// @PERF Keep the zero-SQE fast path to a single inline check while outlining table copy and validation
#[inline]
pub(super) fn capture_sqes(
    arena: &GuestArena,
    ctx: &FrameContext,
    readable_tail: u32,
    list: &mut SqeList,
) -> Result<(), LayoutError> {
    list.clear();
    if ctx.sqe_count == 0 && ctx.sqe_offset == 0 {
        return Ok(());
    }
    read_sqe_list(arena, ctx, readable_tail, list).inspect_err(|_| list.clear())
}

// @SECURITY Copy the `Sqe` array and navigation paths into Host memory once and validate against that snapshot so a
// shared-memory guest cannot mutate fields between Pass 0 validation and `View::apply_sqes`
#[cold]
#[inline(never)]
fn read_sqe_list(
    arena: &GuestArena,
    ctx: &FrameContext,
    readable_tail: u32,
    list: &mut SqeList,
) -> Result<(), LayoutError> {
    let [sqe_offset, sqe_count] = [ctx.sqe_offset, u32::from(ctx.sqe_count)];
    if sqe_count == 0 || !arena.read_sqes(sqe_offset, sqe_count, readable_tail, &mut list.sqes) {
        cold_path();
        return Err(LayoutError::InvalidSqeList {
            sqe_offset,
            sqe_count,
        });
    }
    let mut sent_bytes = 0u64;
    for (index, sqe) in list.sqes.iter().enumerate() {
        let Some(len) = check_sqe(sqe, arena, readable_tail) else {
            return Err(LayoutError::InvalidSqe { index });
        };
        sent_bytes += len;
        if is_path_copied(sqe) {
            arena
                .append_slice(
                    sqe.path_ptr,
                    sqe.path_len,
                    readable_tail,
                    usize::MAX,
                    &mut list.bytes,
                )
                .map_err(|_| LayoutError::InvalidSqe { index })?;
        }
    }
    if sent_bytes > u64::from(MAX_SQE_SEND_BYTES_PER_FRAME) {
        return Err(LayoutError::SqeBytesOverflow);
    }
    Ok(())
}

fn is_path_copied(sqe: &Sqe) -> bool {
    sqe.op == OP_NAVIGATE_ROUTE && sqe.path_ptr != 0
}

// Validates per-opcode fields and returns the request's outgoing byte count (`path + meta + send`). Unused and reserved
// fields must be `0`, non-zero pointers require a non-zero length, `content_type` requires a body, `path`/`meta`/`send`
// slices must lie in readable sections (`append_slice` validates non-sentinel navigation paths during copy), and `recv`
// must lie in the heap. Navigation sentinels (`path_ptr == 0` with `path_len` in `REFUSED_ROUTE_LENS`) pass through so
// the View can log SDK-rejected empty or overlong routes in the Console
fn check_sqe(sqe: &Sqe, arena: &GuestArena, readable_tail: u32) -> Option<u64> {
    let ranges = [
        (sqe.path_ptr, sqe.path_len),
        (sqe.meta_ptr, sqe.meta_len),
        (sqe.send_ptr, sqe.send_len),
        (sqe.recv_ptr, sqe.recv_len),
    ];
    let has_dangling_ptr = ranges.iter().any(|&(ptr, len)| len == 0 && ptr != 0);
    let is_reserved_set = sqe.reserved0 != 0 || sqe.reserved1 != 0;
    if has_dangling_ptr || is_reserved_set || (sqe.content_type != 0 && sqe.send_len == 0) {
        return None;
    }
    let is_navigation = sqe.op == OP_NAVIGATE_ROUTE;
    let is_refused_route =
        is_navigation && sqe.path_ptr == 0 && REFUSED_ROUTE_LENS.contains(&sqe.path_len);
    let first_read = usize::from(is_navigation);
    let are_readable = (ranges[first_read..3].iter())
        .all(|&(ptr, len)| len == 0 || arena.is_readable(ptr, len, readable_tail));
    let (recv_ptr, recv_len) = ranges[3];
    if !are_readable || (recv_len != 0 && !arena.is_heap(recv_ptr, recv_len)) {
        return None;
    }
    let has_path = (1..=MAX_ROUTE_LEN as u32).contains(&sqe.path_len);
    let has_recv = (1..=MAX_SQE_RECV_LEN).contains(&sqe.recv_len);
    let fits_meta = sqe.meta_len as usize <= MAX_SQE_META_LEN;
    let is_open = sqe.user_data != 0 && sqe.handle == 0;
    let lens = [sqe.path_len, sqe.meta_len, sqe.send_len, sqe.recv_len];
    let moves_no_bytes = lens == [0; 4];
    let fits_op = match sqe.op {
        OP_QUERY => {
            let flags = SQE_NO_0RTT | SQE_DROP_ERROR_BODY | SQE_QUIC_ONLY;
            is_open && has_path && fits_meta && has_recv && sqe.flags & !flags == 0
        }
        OP_ACTION => {
            let fits_recv = sqe.recv_len <= MAX_SQE_RECV_LEN;
            is_open && has_path && fits_meta && fits_recv && sqe.flags & !SQE_QUIC_ONLY == 0
        }
        OP_STREAM_OPEN => {
            is_open && has_path && fits_meta && has_recv && sqe.flags & !SQE_QUIC_ONLY == 0
        }
        OP_STREAM_READ => {
            let reads_only = [sqe.path_len, sqe.meta_len, sqe.send_len] == [0; 3];
            sqe.user_data != 0 && sqe.handle != 0 && sqe.flags == 0 && reads_only && has_recv
        }
        OP_CANCEL => {
            let names_one = (sqe.handle != 0) != (sqe.user_data != 0);
            names_one && sqe.flags == 0 && sqe.timeout_ms == 0 && moves_no_bytes
        }
        OP_NAVIGATE_ROUTE => {
            let names_route = (has_path && sqe.path_ptr != 0) || is_refused_route;
            let only_path = [sqe.meta_len, sqe.send_len, sqe.recv_len] == [0; 3];
            let is_plain = sqe.user_data == 0 && sqe.handle == 0 && sqe.timeout_ms == 0;
            is_plain && names_route && only_path && sqe.flags & !SQE_REPLACE_ROUTE == 0
        }
        OP_SCROLL_INTO_VIEW => {
            let names_element = sqe.user_data != 0 && sqe.user_data != DISABLED_ID;
            let is_plain = sqe.handle == 0 && sqe.timeout_ms == 0 && moves_no_bytes;
            names_element && is_plain && sqe.flags & !SQE_SCROLL_START == 0
        }
        _ => false,
    };
    let path_len = if is_refused_route { 0 } else { sqe.path_len };
    fits_op.then(|| {
        [path_len, sqe.meta_len, sqe.send_len]
            .map(u64::from)
            .iter()
            .sum()
    })
}

#[cfg(test)]
impl SqeList {
    pub fn push(&mut self, sqe: Sqe, path: &[u8]) {
        if is_path_copied(&sqe) {
            assert_eq!(sqe.path_len as usize, path.len(), "the path has its length");
            self.bytes.extend_from_slice(path);
        }
        self.sqes.push(sqe);
    }
}
