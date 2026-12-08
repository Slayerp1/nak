//! Pass 0 snapshot and validation of a guest frame's `Sqe` submission list for both visible and hidden renders.
//! Copies the table, navigation paths, and request payloads once so `View` and the network thread read Host memory.

use core::fmt;
use core::hint::cold_path;
use core::ops::Range;

use super::LayoutError;
use crate::sandbox::GuestArena;
use nak_abi::element::DISABLED_ID;
use nak_abi::frame::FrameContext;
use nak_abi::queue::{
    MAX_LOG_BYTES, OP_ACTION, OP_CANCEL, OP_LOG_ERROR, OP_LOG_INFO, OP_LOG_WARNING, OP_NAVIGATE_ROUTE, OP_QUERY,
    OP_SCROLL_INTO_VIEW, OP_STREAM_OPEN, OP_STREAM_READ, SQE_DROP_ERROR_BODY, SQE_NO_0RTT, SQE_QUIC_ONLY,
    SQE_REPLACE_ROUTE, SQE_SCROLL_START, Sqe,
};
use nak_abi::wire::{MAX_ROUTE_BYTES, MAX_SQE_META_BYTES, MAX_SQE_RECV_BYTES, MAX_SQE_SEND_BYTES_PER_FRAME};

/// Validated `Sqe` submissions for one frame in submission order. `bytes` packs `OP_NAVIGATE_ROUTE` paths along with
/// `OP_QUERY`, `OP_ACTION`, and `OP_STREAM_OPEN` paths and metadata, while `bodies` stores each request body in a
/// dedicated `Vec<u8>` moved to the network thread without copying.
#[derive(Default)]
pub struct SqeList {
    sqes: Vec<Sqe>,
    bytes: Vec<u8>,
    bodies: Vec<Vec<u8>>,
}

impl SqeList {
    pub fn is_empty(&self) -> bool {
        self.sqes.is_empty()
    }

    pub fn has_scroll_into_view(&self) -> bool {
        self.sqes.iter().any(|sqe| sqe.op == OP_SCROLL_INTO_VIEW)
    }

    /// Clears all submissions and payload slices while retaining allocated capacity.
    pub fn clear(&mut self) {
        self.sqes.clear();
        self.bytes.clear();
        self.bodies.clear();
    }

    pub fn iter_mut(&mut self) -> impl Iterator<Item = SqeEntry<'_>> {
        let Self { sqes, bytes, bodies } = self;
        let mut start = 0;
        let bytes = &bytes[..];
        (sqes.iter().zip(bodies.iter_mut())).map(move |(sqe, body)| {
            let [path_len, meta_len] = calculate_copied_lens(sqe);
            let path = &bytes[start..start + path_len];
            let meta = &bytes[start + path_len..start + path_len + meta_len];
            start += path_len + meta_len;
            SqeEntry {
                sqe: *sqe,
                path,
                meta,
                body,
            }
        })
    }
}

/// One validated submission paired with the slices Pass 0 copied from guest memory.
pub struct SqeEntry<'a> {
    pub sqe: Sqe,
    pub path: &'a [u8],
    pub meta: &'a [u8],
    pub body: &'a mut Vec<u8>,
}

/// Why Pass 0 refuses one request of the list, with the value that broke the rule and the name of its field. `Unnamed` is
/// the cause of a request that passes every rule, which a refused request does not reach.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum SqeRefusal {
    AddressWithoutLength { slice: SqeField, offset: u32 },
    ReservedSet(SqeField),
    FieldSet(SqeField),
    ContentTypeWithoutBody(u16),
    OutsideMemory { slice: SqeField, offset: u32, len: u32 },
    RecvOutsideHeap { offset: u32, len: u32 },
    UnknownOp,
    UserDataZero,
    HandleZero,
    CancelTarget { names_both: bool },
    DisabledTarget,
    PathLength { len: u32, max: u32 },
    MetaLength(u32),
    RecvLength { len: u32, min: u32 },
    LengthSet { slice: SqeField, len: u32 },
    Flags(u16),
    Unnamed,
}

impl SqeRefusal {
    #[cold]
    pub(super) fn write_text(self, f: &mut fmt::Formatter<'_>, index: usize, op: u16) -> fmt::Result {
        match find_op_name(op) {
            Some(op_name) => write!(f, "request {index}, {op_name}, ")?,
            None => write!(f, "request {index}, op {op}, ")?,
        }
        match self {
            Self::AddressWithoutLength { slice, offset } => {
                write!(f, "sets {slice}_offset to {offset:#010x} with a {slice}_len of 0")
            }
            Self::ReservedSet(field) => write!(f, "sets the reserved field {field}, which stays 0"),
            Self::FieldSet(field) => write!(f, "sets {field}, which this op keeps at 0"),
            Self::ContentTypeWithoutBody(content_type) => {
                write!(f, "sets content_type {content_type} with a send_len of 0")
            }
            Self::OutsideMemory { slice, offset, len } => write!(
                f,
                "has {slice}_offset {offset:#010x} and {slice}_len {len}, outside the readable memory of the guest"
            ),
            Self::RecvOutsideHeap { offset, len } => write!(
                f,
                "has recv_offset {offset:#010x} and recv_len {len}, outside the heap of the guest"
            ),
            Self::UnknownOp => write!(f, "names an op this Host does not know"),
            Self::UserDataZero if op == OP_SCROLL_INTO_VIEW => write!(f, "names the element with the id 0"),
            Self::UserDataZero => write!(f, "has user_data 0, and a completion finds its request by user_data"),
            Self::HandleZero => write!(f, "has handle 0, and a read takes the handle of an open stream"),
            Self::CancelTarget { names_both: true } => {
                write!(f, "sets both user_data and handle, and a cancel names one of the two")
            }
            Self::CancelTarget { names_both: false } => {
                write!(
                    f,
                    "sets neither user_data nor handle, and a cancel names one of the two"
                )
            }
            Self::DisabledTarget => write!(f, "names the element with the id DISABLED_ID"),
            Self::PathLength { len, max } => write!(f, "has path_len {len}, outside 1..={max}"),
            Self::MetaLength(len) => write!(f, "has meta_len {len}, past the limit of {MAX_SQE_META_BYTES}"),
            Self::RecvLength { len, min } => {
                write!(f, "has recv_len {len}, outside {min}..={MAX_SQE_RECV_BYTES}")
            }
            Self::LengthSet { slice, len } => write!(f, "sets {slice}_len to {len}, which this op keeps at 0"),
            Self::Flags(flags) => write!(f, "has the flags {flags:#06x}, with a bit this op does not take"),
            Self::Unnamed => write!(f, "fails a check of this Host"),
        }
    }
}

/// A field of a `Sqe` that a `SqeRefusal` names, where `Path`, `Meta`, `Send` and `Recv` stand for the offset and the
/// length of that slice.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum SqeField {
    UserData,
    Handle,
    TimeoutMs,
    Path,
    Meta,
    Send,
    Recv,
    Reserved0,
    Reserved1,
}

impl fmt::Display for SqeField {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::UserData => "user_data",
            Self::Handle => "handle",
            Self::TimeoutMs => "timeout_ms",
            Self::Path => "path",
            Self::Meta => "meta",
            Self::Send => "send",
            Self::Recv => "recv",
            Self::Reserved0 => "reserved0",
            Self::Reserved1 => "reserved1",
        })
    }
}

/// Captures and validates the frame's `Sqe` submissions from `context` into `list`. Requires `sqe_offset == 0` when
/// empty.
// @PERF Keep the zero-SQE fast path to a single inline check while outlining table copy and validation
#[inline]
pub(crate) fn capture_sqes(
    arena: &GuestArena,
    context: &FrameContext,
    readable_tail: u32,
    list: &mut SqeList,
) -> Result<(), LayoutError> {
    list.clear();
    if context.sqe_count == 0 && context.sqe_offset == 0 {
        return Ok(());
    }
    read_sqe_list(arena, context, readable_tail, list).inspect_err(|_| list.clear())
}

/// Captures the valid log lines of a frame that stopped with `GuestPanic` into `list` and skips every other entry, since
/// the panic may have cut any of them short. The list and its lines may lie in the sections a frame reads, the tail of
/// the Frame Arena the guest named in `frame_bytes_used` included.
#[cold]
pub(crate) fn capture_panic_lines(arena: &GuestArena, context: &FrameContext, list: &mut SqeList) {
    list.clear();
    let readable_tail = arena.calculate_readable_tail(context.frame_bytes_used);
    let count = u32::from(context.sqe_count);
    if count == 0 || !arena.read_sqes(context.sqe_offset, count, readable_tail, &mut list.sqes) {
        list.clear();
        return;
    }
    list.sqes
        .retain(|sqe| is_log_op(sqe.op) && check_sqe(sqe, arena, readable_tail).is_some());
    for sqe in &list.sqes {
        if arena
            .append_slice(
                sqe.path_offset,
                sqe.path_len,
                readable_tail,
                usize::MAX,
                &mut list.bytes,
            )
            .is_err()
        {
            list.clear();
            return;
        }
        list.bodies.push(Vec::new());
    }
}

fn is_log_op(op: u16) -> bool {
    matches!(op, OP_LOG_INFO | OP_LOG_WARNING | OP_LOG_ERROR)
}

// @SECURITY Copy the `Sqe` array and outgoing slices into Host memory once and validate against that snapshot so a
// shared-memory guest cannot mutate them before `View::apply_sqes`. Validate every entry and the per-frame byte total
// before copying so repeated references to one large buffer cannot allocate past `MAX_SQE_SEND_BYTES_PER_FRAME`
#[cold]
#[inline(never)]
fn read_sqe_list(
    arena: &GuestArena,
    context: &FrameContext,
    readable_tail: u32,
    list: &mut SqeList,
) -> Result<(), LayoutError> {
    let [sqe_offset, sqe_count] = [context.sqe_offset, u32::from(context.sqe_count)];
    if sqe_count == 0 || !arena.read_sqes(sqe_offset, sqe_count, readable_tail, &mut list.sqes) {
        cold_path();
        return Err(LayoutError::InvalidSqeList { sqe_offset, sqe_count });
    }
    let mut sent_bytes = 0u64;
    for (index, sqe) in list.sqes.iter().enumerate() {
        let Some(len) = check_sqe(sqe, arena, readable_tail) else {
            return Err(refuse_sqe(index, sqe, arena, readable_tail));
        };
        sent_bytes += len;
    }
    if sent_bytes > u64::from(MAX_SQE_SEND_BYTES_PER_FRAME) {
        return Err(LayoutError::SqeBytesOverflow);
    }
    for (index, sqe) in list.sqes.iter().enumerate() {
        let [path_len, meta_len] = calculate_copied_lens(sqe);
        let send_len = if sends_request(sqe) { sqe.send_len } else { 0 };
        let mut body = Vec::new();
        let copies = [
            (sqe.path_offset, path_len as u32, false),
            (sqe.meta_offset, meta_len as u32, false),
            (sqe.send_offset, send_len, true),
        ];
        for (ptr, len, is_body) in copies {
            let out = if is_body { &mut body } else { &mut list.bytes };
            if len > 0 {
                (arena.append_slice(ptr, len, readable_tail, usize::MAX, out))
                    .map_err(|_| refuse_sqe(index, sqe, arena, readable_tail))?;
            }
        }
        list.bodies.push(body);
    }
    Ok(())
}

fn sends_request(sqe: &Sqe) -> bool {
    matches!(sqe.op, OP_QUERY | OP_ACTION | OP_STREAM_OPEN)
}

fn calculate_copied_lens(sqe: &Sqe) -> [usize; 2] {
    if sends_request(sqe) {
        [sqe.path_len as usize, sqe.meta_len as usize]
    } else if sqe.op == OP_NAVIGATE_ROUTE || is_log_op(sqe.op) {
        [sqe.path_len as usize, 0]
    } else {
        [0, 0]
    }
}

// Validates per-opcode fields and returns the request's outgoing byte count (`path + meta + send`). Unused and reserved
// fields must be `0`, non-zero pointers require a non-zero length, `content_type` requires a body, `path`/`meta`/`send`
// slices must lie in readable sections, and `recv` must lie in the heap
fn check_sqe(sqe: &Sqe, arena: &GuestArena, readable_tail: u32) -> Option<u64> {
    let ranges = [
        (sqe.path_offset, sqe.path_len),
        (sqe.meta_offset, sqe.meta_len),
        (sqe.send_offset, sqe.send_len),
        (sqe.recv_offset, sqe.recv_len),
    ];
    let has_dangling_ptr = ranges.iter().any(|&(ptr, len)| len == 0 && ptr != 0);
    let is_reserved_set = sqe.reserved0 != 0 || sqe.reserved1 != 0;
    if has_dangling_ptr || is_reserved_set || (sqe.content_type != 0 && sqe.send_len == 0) {
        return None;
    }
    let are_readable = (ranges[..3].iter()).all(|&(ptr, len)| len == 0 || arena.is_readable(ptr, len, readable_tail));
    let (recv_offset, recv_len) = ranges[3];
    if !are_readable || (recv_len != 0 && !arena.is_heap(recv_offset, recv_len)) {
        return None;
    }
    let has_path = (1..=MAX_ROUTE_BYTES as u32).contains(&sqe.path_len);
    let has_recv = (1..=MAX_SQE_RECV_BYTES).contains(&sqe.recv_len);
    let fits_meta = sqe.meta_len as usize <= MAX_SQE_META_BYTES;
    let is_open = sqe.user_data != 0 && sqe.handle == 0;
    let lens = [sqe.path_len, sqe.meta_len, sqe.send_len, sqe.recv_len];
    let moves_no_bytes = lens == [0; 4];
    let fits_op = match sqe.op {
        OP_QUERY => {
            let flags = SQE_NO_0RTT | SQE_DROP_ERROR_BODY | SQE_QUIC_ONLY;
            is_open && has_path && fits_meta && has_recv && sqe.flags & !flags == 0
        }
        OP_ACTION => {
            let fits_recv = sqe.recv_len <= MAX_SQE_RECV_BYTES;
            is_open && has_path && fits_meta && fits_recv && sqe.flags & !SQE_QUIC_ONLY == 0
        }
        OP_STREAM_OPEN => is_open && has_path && fits_meta && has_recv && sqe.flags & !SQE_QUIC_ONLY == 0,
        OP_STREAM_READ => {
            let reads_only = [sqe.path_len, sqe.meta_len, sqe.send_len] == [0; 3];
            let is_plain = sqe.flags == 0 && sqe.timeout_ms == 0;
            sqe.user_data != 0 && sqe.handle != 0 && is_plain && reads_only && has_recv
        }
        OP_CANCEL => {
            let names_one = (sqe.handle != 0) != (sqe.user_data != 0);
            names_one && sqe.flags == 0 && sqe.timeout_ms == 0 && moves_no_bytes
        }
        OP_NAVIGATE_ROUTE => {
            let only_path = [sqe.meta_len, sqe.send_len, sqe.recv_len] == [0; 3];
            let is_plain = sqe.user_data == 0 && sqe.handle == 0 && sqe.timeout_ms == 0;
            is_plain && has_path && only_path && sqe.flags & !SQE_REPLACE_ROUTE == 0
        }
        OP_SCROLL_INTO_VIEW => {
            let names_element = sqe.user_data != 0 && sqe.user_data != DISABLED_ID;
            let is_plain = sqe.handle == 0 && sqe.timeout_ms == 0 && moves_no_bytes;
            names_element && is_plain && sqe.flags & !SQE_SCROLL_START == 0
        }
        OP_LOG_INFO | OP_LOG_WARNING | OP_LOG_ERROR => {
            let has_line = sqe.path_offset != 0 && (1..=MAX_LOG_BYTES as u32).contains(&sqe.path_len);
            let only_path = [sqe.meta_len, sqe.send_len, sqe.recv_len] == [0; 3];
            let is_plain = sqe.user_data == 0 && sqe.handle == 0 && sqe.timeout_ms == 0 && sqe.flags == 0;
            has_line && only_path && is_plain
        }
        _ => false,
    };
    fits_op.then(|| [sqe.path_len, sqe.meta_len, sqe.send_len].map(u64::from).iter().sum())
}

struct SqeSlice {
    name: SqeField,
    offset: u32,
    len: u32,
}

#[cold]
#[inline(never)]
fn refuse_sqe(index: usize, sqe: &Sqe, arena: &GuestArena, readable_tail: u32) -> LayoutError {
    LayoutError::InvalidSqe {
        index,
        op: sqe.op,
        reason: find_sqe_refusal(sqe, arena, readable_tail),
    }
}

// Names the first rule of `check_sqe` that the request breaks, the rules of every op first and then those of its op
fn find_sqe_refusal(sqe: &Sqe, arena: &GuestArena, readable_tail: u32) -> SqeRefusal {
    let slice = |name, offset, len| SqeSlice { name, offset, len };
    let slices = [
        slice(SqeField::Path, sqe.path_offset, sqe.path_len),
        slice(SqeField::Meta, sqe.meta_offset, sqe.meta_len),
        slice(SqeField::Send, sqe.send_offset, sqe.send_len),
        slice(SqeField::Recv, sqe.recv_offset, sqe.recv_len),
    ];
    if let Some(dangling) = slices.iter().find(|slice| slice.len == 0 && slice.offset != 0) {
        return SqeRefusal::AddressWithoutLength {
            slice: dangling.name,
            offset: dangling.offset,
        };
    }
    if sqe.reserved0 != 0 {
        return SqeRefusal::ReservedSet(SqeField::Reserved0);
    }
    if sqe.reserved1 != 0 {
        return SqeRefusal::ReservedSet(SqeField::Reserved1);
    }
    if sqe.content_type != 0 && sqe.send_len == 0 {
        return SqeRefusal::ContentTypeWithoutBody(sqe.content_type);
    }
    let is_outside = |slice: &&SqeSlice| slice.len != 0 && !arena.is_readable(slice.offset, slice.len, readable_tail);
    if let Some(outside) = slices[..3].iter().find(is_outside) {
        return SqeRefusal::OutsideMemory {
            slice: outside.name,
            offset: outside.offset,
            len: outside.len,
        };
    }
    if sqe.recv_len != 0 && !arena.is_heap(sqe.recv_offset, sqe.recv_len) {
        return SqeRefusal::RecvOutsideHeap {
            offset: sqe.recv_offset,
            len: sqe.recv_len,
        };
    }
    find_op_refusal(sqe, &slices)
}

fn find_op_refusal(sqe: &Sqe, slices: &[SqeSlice; 4]) -> SqeRefusal {
    let refuse = |is_refused: bool, refusal: SqeRefusal| is_refused.then_some(refusal);
    let find_set_length = |kept: Range<usize>| {
        (slices[kept].iter())
            .find(|slice| slice.len != 0)
            .map(|slice| SqeRefusal::LengthSet {
                slice: slice.name,
                len: slice.len,
            })
    };
    let find_set_field = |kept: &[SqeField]| {
        let fields = [
            (SqeField::UserData, sqe.user_data != 0),
            (SqeField::Handle, sqe.handle != 0),
            (SqeField::TimeoutMs, sqe.timeout_ms != 0),
        ];
        (fields.into_iter())
            .find(|&(field, is_set)| is_set && kept.contains(&field))
            .map(|(field, _)| SqeRefusal::FieldSet(field))
    };
    let find_flags = |taken: u16| refuse(sqe.flags & !taken != 0, SqeRefusal::Flags(sqe.flags));
    let find_path_len = |max: usize| {
        let max = max as u32;
        let refusal = SqeRefusal::PathLength { len: sqe.path_len, max };
        refuse(!(1..=max).contains(&sqe.path_len), refusal)
    };
    let find_recv_len = |min: u32| {
        let refusal = SqeRefusal::RecvLength { len: sqe.recv_len, min };
        refuse(!(min..=MAX_SQE_RECV_BYTES).contains(&sqe.recv_len), refusal)
    };
    let user_data_zero = refuse(sqe.user_data == 0, SqeRefusal::UserDataZero);
    let refusal = match sqe.op {
        OP_QUERY | OP_ACTION | OP_STREAM_OPEN => {
            let flags = match sqe.op {
                OP_QUERY => SQE_NO_0RTT | SQE_DROP_ERROR_BODY | SQE_QUIC_ONLY,
                _ => SQE_QUIC_ONLY,
            };
            let min_recv = u32::from(sqe.op != OP_ACTION);
            let fits_meta = sqe.meta_len as usize <= MAX_SQE_META_BYTES;
            user_data_zero
                .or_else(|| find_set_field(&[SqeField::Handle]))
                .or_else(|| find_path_len(MAX_ROUTE_BYTES))
                .or_else(|| refuse(!fits_meta, SqeRefusal::MetaLength(sqe.meta_len)))
                .or_else(|| find_recv_len(min_recv))
                .or_else(|| find_flags(flags))
        }
        OP_STREAM_READ => user_data_zero
            .or_else(|| refuse(sqe.handle == 0, SqeRefusal::HandleZero))
            .or_else(|| find_flags(0))
            .or_else(|| find_set_field(&[SqeField::TimeoutMs]))
            .or_else(|| find_set_length(0..3))
            .or_else(|| find_recv_len(1)),
        OP_CANCEL => {
            let names_both = sqe.handle != 0;
            refuse(
                names_both == (sqe.user_data != 0),
                SqeRefusal::CancelTarget { names_both },
            )
            .or_else(|| find_flags(0))
            .or_else(|| find_set_field(&[SqeField::TimeoutMs]))
            .or_else(|| find_set_length(0..4))
        }
        OP_NAVIGATE_ROUTE => find_set_field(&[SqeField::UserData, SqeField::Handle, SqeField::TimeoutMs])
            .or_else(|| find_path_len(MAX_ROUTE_BYTES))
            .or_else(|| find_set_length(1..4))
            .or_else(|| find_flags(SQE_REPLACE_ROUTE)),
        OP_SCROLL_INTO_VIEW => user_data_zero
            .or_else(|| refuse(sqe.user_data == DISABLED_ID, SqeRefusal::DisabledTarget))
            .or_else(|| find_set_field(&[SqeField::Handle, SqeField::TimeoutMs]))
            .or_else(|| find_set_length(0..4))
            .or_else(|| find_flags(SQE_SCROLL_START)),
        OP_LOG_INFO | OP_LOG_WARNING | OP_LOG_ERROR => find_path_len(MAX_LOG_BYTES)
            .or_else(|| find_set_length(1..4))
            .or_else(|| find_set_field(&[SqeField::UserData, SqeField::Handle, SqeField::TimeoutMs]))
            .or_else(|| find_flags(0)),
        _ => Some(SqeRefusal::UnknownOp),
    };
    refusal.unwrap_or(SqeRefusal::Unnamed)
}

fn find_op_name(op: u16) -> Option<&'static str> {
    let name = match op {
        OP_QUERY => "OP_QUERY",
        OP_ACTION => "OP_ACTION",
        OP_STREAM_OPEN => "OP_STREAM_OPEN",
        OP_STREAM_READ => "OP_STREAM_READ",
        OP_CANCEL => "OP_CANCEL",
        OP_NAVIGATE_ROUTE => "OP_NAVIGATE_ROUTE",
        OP_SCROLL_INTO_VIEW => "OP_SCROLL_INTO_VIEW",
        OP_LOG_INFO => "OP_LOG_INFO",
        OP_LOG_WARNING => "OP_LOG_WARNING",
        OP_LOG_ERROR => "OP_LOG_ERROR",
        _ => return None,
    };
    Some(name)
}

#[cfg(test)]
impl SqeList {
    pub fn push(&mut self, sqe: Sqe, path: &[u8]) {
        self.push_call(sqe, path, &[], Vec::new());
    }

    pub fn push_call(&mut self, sqe: Sqe, path: &[u8], meta: &[u8], body: Vec<u8>) {
        let [path_len, meta_len] = calculate_copied_lens(&sqe);
        assert_eq!(
            [path_len, meta_len],
            [path.len(), meta.len()],
            "the bytes have their lengths"
        );
        self.bytes.extend_from_slice(path);
        self.bytes.extend_from_slice(meta);
        self.sqes.push(sqe);
        self.bodies.push(body);
    }
}

#[cfg(any(test, fuzzing))]
pub(crate) mod fuzz;
#[cfg(test)]
mod tests;
