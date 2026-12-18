//! Handle slot table, heap receive-buffer management, the request counts derived from the slots, and top-of-frame
//! completion drain.

use nak_abi::frame::{FRAME_INPUT_FILES_CHANGED, FrameContext, MAX_HOLD_US};
use nak_abi::queue::{
    CQE_MORE, CQE_OUTCOME_APP_ERROR, CQE_OUTCOME_OK, CQE_OUTCOME_TRANSPORT_ERROR, CQE_UTF8, Cqe, MAX_IN_FLIGHT_OPS,
    MAX_OPEN_STREAMS, MAX_SQES, OP_CANCEL, Sqe,
};
use nak_abi::wire::{
    MAX_HELD_SEND_BYTES, MAX_ROUTE_BYTES, MAX_SQE_RECV_BYTES, MAX_SQE_SEND_BYTES_PER_FRAME, TRANSPORT_ERR_OVERSIZED,
};

use super::blocks::{Bins, Links, calculate_class_size, find_class};
use super::payload::{NetError, Payload, TransportError};
use super::payload_state::{HOLDS_DATA, HOLDS_EMPTY, HOLDS_ERROR_BODY, PayloadState};
use super::{FINISH_FRAME, FRAME_US, SQE_LEN, START_FRAME, submit, write_sqe_list};
use crate::log::MAX_LOG_BYTES_PER_FRAME;
use crate::{Ui, find_address, heap_alloc, locate, read_input_slice};

pub(super) const KIND_QUERY: u8 = 1;
pub(super) const KIND_ACTION: u8 = 2;
pub(super) const KIND_STREAM: u8 = 4;
pub(super) const STATE_IDLE: u8 = 0;
pub(super) const STATE_WAITING: u8 = 1;
pub(super) const STATE_IN_FLIGHT: u8 = 2;
pub(super) const STATE_ENDED: u8 = 3;
pub(super) const MARK_KEEPS_DATA: u8 = 1 << 0;
pub(super) const MARK_RESEND: u8 = 1 << 1;
pub(super) const MARK_SECOND_SEND: u8 = 1 << 2;
pub(super) const MARK_TAKEN: u8 = 1 << 3;
pub(super) const MARK_STALE: u8 = 1 << 4;
pub(super) const MARK_CANCEL_PENDING: u8 = 1 << 5;
pub(super) const MARK_NEEDS_COMPACT: u8 = 1 << 6;
pub(super) const MARK_DRAINING: u8 = 1 << 7;
pub(super) const OPTION_CLASS: u16 = 0xFF;
pub(super) const OPTION_RESIZE: u16 = 1 << 12;
pub(super) const OPTION_NO_BLOCK: u16 = 1 << 13;
pub(super) const OPTION_NO_SLOT_TAKEN: u16 = 1 << 14;
pub(super) const OPTION_NO_SLOT: u16 = 1 << 15;
pub(super) const SUCCESS_US: u64 = 1_500_000;
/// Per-frame outgoing byte cap for calls, reserving `MAX_ROUTE_BYTES` and the text of the log lines, so a `navigate`
/// and the lines of the same frame always fit.
pub(super) const MAX_FRAME_SEND_BYTES: u32 =
    MAX_SQE_SEND_BYTES_PER_FRAME - MAX_ROUTE_BYTES as u32 - MAX_LOG_BYTES_PER_FRAME;
pub(super) const SLOT_COUNT: usize = 256;
/// `SQE_BUF` entries reserved for the deduplicated `navigate` and `scroll_into_view` submissions of the View.
pub(super) const RESERVED_VIEW_SQES: u32 = 2;
const KIND_FREE: u8 = 0;
const KIND_DROPPED: u8 = 3;
/// The marks the slot pass of `start_frame` reads.
const PASS_MARKS: u8 = MARK_CANCEL_PENDING | MARK_NEEDS_COMPACT | MARK_DRAINING;
const SLOT_INDEX_BITS: u32 = 16;
const SLOT_INDEX_MASK: u64 = (1 << SLOT_INDEX_BITS) - 1;
const KIB: u32 = 1024;
/// Maximum blocks deferred between two `start_frame` calls (at most 256 slot blocks plus 254 newly submitted calls).
const MAX_DEFERRED_BLOCKS: usize = 512;
const _: () = assert!(size_of::<Slot>() == 64);

// @SAFETY A guest runs on one thread, and every access goes through a raw pointer without forming a reference to a static
static mut SLOTS: [Slot; SLOT_COUNT] = [Slot::FREE; SLOT_COUNT];
static mut BINS: Bins = Bins::new();
static mut DEFERRED: [DeferredBlock; MAX_DEFERRED_BLOCKS] = [DeferredBlock { block: 0, class: 0 }; MAX_DEFERRED_BLOCKS];
static mut DEFERRED_LEN: u32 = 0;
static mut NEXT_OP: u64 = 1;
static mut FRAME_SEND_BYTES: u32 = 0;
static mut HOLD_REQUESTED: bool = false;
/// One past the highest slot index ever claimed, which bounds every scan of `SLOTS`.
static mut SLOT_HIGH_WATER: u16 = 0;
/// Whether a slot may carry one of `PASS_MARKS`, so a frame without them skips every scan of `SLOTS`.
static mut NEEDS_SLOT_PASS: bool = false;

/// Per-handle state, active `user_data`, heap receive block, and held answer (`time_us` stores send time while in
/// flight and completion time once ended, and `read_pos` the read position of `Stream::next_message` in `block`).
#[rustfmt::skip]
#[derive(Clone, Copy)]
pub(super) struct Slot {
    pub(super) user_data    : u64,
    pub(super) hash         : u64,
    pub(super) time_us      : u64,
    pub(super) generation   : u32,
    pub(super) block        : u32,
    pub(super) error_code   : u32,
    pub(super) handle       : u32,
    pub(super) read_pos     : u32,
    pub(super) payload      : PayloadState,
    /// Send bytes of the open request in KiB rounded up, held until it ends or a stream closes.
    pub(super) sent_kib     : u16,
    pub(super) kind         : u8,
    pub(super) state        : u8,
    pub(super) class        : u8,
    pub(super) resend_class : u8,
    pub(super) outcome      : u8,
    pub(super) marks        : u8,
}

impl Slot {
    pub(super) const FREE: Self = Self {
        user_data: 0,
        hash: 0,
        time_us: 0,
        generation: 0,
        block: 0,
        error_code: 0,
        handle: 0,
        read_pos: 0,
        payload: PayloadState::EMPTY,
        sent_kib: 0,
        kind: KIND_FREE,
        state: STATE_IDLE,
        class: 0,
        resend_class: 0,
        outcome: 0,
        marks: 0,
    };
}

/// Submission capacity status for the current frame.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Room {
    Ready,
    AfterCompletion,
    NextFrame,
}

/// Ops in flight, open streams and held send KiB of the slots, which `GuestNet` counts the same way for this instance.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ActiveUsage {
    pub(super) ops: u32,
    pub(super) streams: u32,
    pub(super) send_kib: u32,
}

/// Resolves `(slot, generation)` to a live `SLOTS` index, returning `None` when unclaimed or reclaimed.
pub(super) fn find_slot(slot: u16, generation: u32) -> Option<usize> {
    let index = usize::from(slot).checked_sub(1)?;
    (index < SLOT_COUNT && read_slot(index).generation == generation).then_some(index)
}

/// Claims a free slot for `kind`, or reclaims an `Action` by the order of `find_reclaimable_action`, returning its
/// 1-based slot number and incremented generation.
pub(super) fn claim_slot(kind: u8, now: u64) -> Option<(u16, u32)> {
    let index = (0..SLOT_COUNT)
        .find(|&index| read_slot(index).kind == KIND_FREE)
        .or_else(|| find_reclaimable_action(now))?;
    let mut old = read_slot(index);
    defer_block(&mut old);
    let generation = old.generation.wrapping_add(1);
    write_slot(
        index,
        Slot {
            generation,
            kind,
            ..Slot::FREE
        },
    );
    // @SAFETY A guest runs on one thread, `run_frame` reads `START_FRAME` only before `render` begins, and only this
    // module writes `SLOT_HIGH_WATER`
    unsafe {
        (&raw mut START_FRAME).write(Some(start_frame));
        if index >= read_high_water() {
            (&raw mut SLOT_HIGH_WATER).write(index as u16 + 1);
        }
    }
    Some((index as u16 + 1, generation))
}

pub(super) fn read_slot(index: usize) -> Slot {
    assert!(index < SLOT_COUNT);
    // @SAFETY A guest runs on one thread, and the assertion bounds `index` within `SLOTS`
    unsafe { (&raw const SLOTS).cast::<Slot>().add(index).read() }
}

pub(super) fn write_slot(index: usize, slot: Slot) {
    assert!(index < SLOT_COUNT);
    // @SAFETY A guest runs on one thread, and the assertion bounds `index` within `SLOTS`
    unsafe { (&raw mut SLOTS).cast::<Slot>().add(index).write(slot) };
}

/// Requests `FRAME_OUTPUT_HOLD` when `slot` is waiting or in flight without existing `Ok` data on screen and within
/// `MAX_HOLD_US` of when the request started.
pub(super) fn request_hold(slot: &Slot, now: u64) {
    let is_open = matches!(slot.state, STATE_WAITING | STATE_IN_FLIGHT);
    let shows_data = slot.payload.holds() == HOLDS_DATA;
    if is_open && !shows_data && now.saturating_sub(slot.time_us) < MAX_HOLD_US {
        // @SAFETY A guest runs on one thread, and `run_frame` reads `FINISH_FRAME` only after `render` returns
        unsafe {
            (&raw mut HOLD_REQUESTED).write(true);
            (&raw mut FINISH_FRAME).write(Some(write_sqe_list));
        }
    }
}

pub(super) fn take_hold_request() -> bool {
    // @SAFETY A guest runs on one thread, and only this module touches `HOLD_REQUESTED`
    unsafe { (&raw mut HOLD_REQUESTED).replace(false) }
}

/// Sets `mark`, one of `PASS_MARKS`, on `slot` and opens the slot pass of the next `start_frame`.
pub(super) fn mark_for_slot_pass(slot: &mut Slot, mark: u8) {
    slot.marks |= mark;
    // @SAFETY A guest runs on one thread, and `run_frame` reads `FINISH_FRAME` only after `render` returns
    unsafe {
        (&raw mut NEEDS_SLOT_PASS).write(true);
        (&raw mut FINISH_FRAME).write(Some(write_sqe_list));
    }
}

/// Returns whether a pending cancel or a stream that yielded a message in this frame asks the next frame. A scan that
/// finds none of `PASS_MARKS` closes the slot pass, so the frames after it skip the scan.
pub(super) fn check_followup_frame() -> bool {
    if !is_slot_pass_open() {
        return false;
    }
    let marks = (0..read_high_water()).fold(0, |marks, index| marks | read_slot(index).marks);
    if marks & PASS_MARKS == 0 {
        // @SAFETY A guest runs on one thread, and only this module touches `NEEDS_SLOT_PASS`
        unsafe { (&raw mut NEEDS_SLOT_PASS).write(false) };
    }
    marks & (MARK_CANCEL_PENDING | MARK_DRAINING) != 0
}

pub(super) fn has_deferred_blocks() -> bool {
    read_count(&raw const DEFERRED_LEN) != 0
}

pub(super) fn read_frame_us() -> u64 {
    // @SAFETY A guest runs on one thread, and `run_frame` writes `FRAME_US` before `render` runs
    unsafe { (&raw const FRAME_US).read() }
}

/// Requests both an immediate redraw and a hidden-tab wake for the next frame.
pub(super) fn request_next_frame(ui: &mut Ui) {
    ui.request_redraw();
    ui.request_wake_at(read_frame_us() + 1);
}

/// Counts the ops in flight, the open streams and the held send KiB of every slot apart from `excluded`.
pub(super) fn count_active_usage(excluded: Option<usize>) -> ActiveUsage {
    let mut usage = ActiveUsage {
        ops: 0,
        streams: 0,
        send_kib: 0,
    };
    for index in (0..read_high_water()).filter(|&index| Some(index) != excluded) {
        let slot = read_slot(index);
        let has_op = slot.user_data != 0;
        let is_open_stream = slot.handle != 0 || slot.kind == KIND_STREAM && has_op;
        usage.ops += u32::from(has_op);
        usage.streams += u32::from(is_open_stream);
        usage.send_kib += u32::from(slot.sent_kib);
    }
    usage
}

/// Checks whether a call carrying `bytes` of `path + meta + body` and needing `places` `SQE_BUF` entries can submit
/// now from `SLOTS[index]`, whose own op or stream the call replaces. A stream waits while 32 others are open.
pub(super) fn check_room(index: usize, places: u32, bytes: u32) -> Room {
    let usage = count_active_usage(Some(index));
    let has_all_streams = read_slot(index).kind == KIND_STREAM && usage.streams as usize >= MAX_OPEN_STREAMS;
    let is_full = usage.ops as usize >= MAX_IN_FLIGHT_OPS || has_all_streams;
    let send_kib = usage.send_kib + bytes.div_ceil(KIB);
    let free_places = (MAX_SQES - RESERVED_VIEW_SQES).saturating_sub(read_count(&raw const SQE_LEN));
    let sent = read_count(&raw const FRAME_SEND_BYTES);
    if is_full || send_kib > MAX_HELD_SEND_BYTES / KIB {
        Room::AfterCompletion
    } else if free_places < places || sent + bytes > MAX_FRAME_SEND_BYTES {
        Room::NextFrame
    } else {
        Room::Ready
    }
}

/// Assigns a fresh `user_data` token, appends `sqe`, and adds `bytes` to the send bytes of the frame and of `slot`. A
/// stream read adds `0` bytes to the send bytes its open holds until the stream ends.
pub(super) fn submit_op(index: usize, slot: &mut Slot, sqe: Sqe, bytes: u32, now: u64) {
    // @SAFETY A guest runs on one thread, and only this module mutates `NEXT_OP`
    let op = unsafe {
        let op = (&raw const NEXT_OP).read();
        (&raw mut NEXT_OP).write(op + 1);
        op
    };
    let user_data = op << SLOT_INDEX_BITS | (index as u64 + 1);
    submit(Sqe { user_data, ..sqe });
    add_count(&raw mut FRAME_SEND_BYTES, bytes);
    slot.user_data = user_data;
    slot.sent_kib += bytes.div_ceil(KIB) as u16;
    if slot.kind == KIND_ACTION || slot.kind == KIND_QUERY && slot.state != STATE_WAITING {
        slot.time_us = now;
    }
    slot.state = STATE_IN_FLIGHT;
}

/// Emits `OP_CANCEL` for the op of `slot`, or for its open stream by handle, immediately when `SQE_BUF` has call room,
/// or leaves `MARK_CANCEL_PENDING` for the slot pass of the next `start_frame`.
pub(super) fn cancel_op(slot: &mut Slot) {
    let is_idle = slot.user_data == 0 && slot.handle == 0;
    if is_idle || slot.marks & MARK_CANCEL_PENDING != 0 {
        return;
    }
    if read_count(&raw const SQE_LEN) < MAX_SQES - RESERVED_VIEW_SQES {
        write_cancel(slot);
    } else {
        mark_for_slot_pass(slot, MARK_CANCEL_PENDING);
    }
}

/// Allocates a block of `class` (or up to two classes above), copies any held payload bytes over, and defers freeing
/// the previous block until the next `start_frame`.
pub(super) fn move_block(slot: &mut Slot, class: usize) -> bool {
    let bins = &raw mut BINS;
    // @SAFETY A guest runs on one thread, and only this module accesses `BINS`
    let Some((block, class)) = (unsafe { (*bins).take(&mut HeapLinks, class) }) else {
        return false;
    };
    if slot.block != 0 && slot.payload.holds() != HOLDS_EMPTY {
        // @SAFETY both blocks reside in the guest heap, the old block holds `len` bytes, and the caller verified
        // the destination block capacity
        unsafe { core::ptr::copy_nonoverlapping(locate(slot.block), locate(block), slot.payload.len() as usize) };
    }
    defer_block(slot);
    slot.block = block;
    slot.class = class as u8;
    true
}

/// Defers returning `slot.block` to `BINS` until the next `start_frame` so non-copy `Ui::text` slices emitted earlier
/// in `render` remain valid through Pass 0 without having their first 4 bytes overwritten by a freelist link.
pub(super) fn defer_block(slot: &mut Slot) {
    if slot.block == 0 {
        return;
    }
    let at = read_count(&raw const DEFERRED_LEN);
    let deferred = DeferredBlock {
        block: slot.block,
        class: slot.class,
    };
    assert!((at as usize) < MAX_DEFERRED_BLOCKS);
    // @SAFETY A guest runs on one thread, and `at` is bounded below `MAX_DEFERRED_BLOCKS`
    unsafe {
        (&raw mut DEFERRED)
            .cast::<DeferredBlock>()
            .add(at as usize)
            .write(deferred)
    };
    add_count(&raw mut DEFERRED_LEN, 1);
    slot.block = 0;
}

/// Completes `slot` locally with transport error `code` without submitting an `Sqe`.
pub(super) fn fail_with_transport(slot: &mut Slot, code: u32, now: u64) {
    slot.state = STATE_ENDED;
    slot.outcome = CQE_OUTCOME_TRANSPORT_ERROR;
    slot.error_code = code;
    slot.time_us = now;
    if slot.payload.holds() == HOLDS_ERROR_BODY {
        slot.payload.clear_payload();
    }
    slot.marks &= !(MARK_TAKEN | MARK_RESEND | MARK_SECOND_SEND | MARK_STALE);
}

pub(super) fn read_payload<'a>(slot: &Slot, holds: u8) -> Option<Payload<'a>> {
    let payload = &slot.payload;
    (payload.holds() == holds).then(|| payload.read_bytes(slot.block, 0, payload.len(), payload.is_utf8()))
}

pub(super) fn read_error(slot: &Slot) -> Option<NetError> {
    if slot.state != STATE_ENDED {
        return None;
    }
    match slot.outcome {
        CQE_OUTCOME_OK => None,
        CQE_OUTCOME_APP_ERROR => Some(NetError::App(slot.error_code)),
        CQE_OUTCOME_TRANSPORT_ERROR => Some(NetError::Transport(TransportError::from_code(slot.error_code))),
        _ => Some(NetError::Cancelled),
    }
}

/// Releases `SLOTS[index]` when its handle drops, cancelling any in-flight request first.
pub(super) fn release_slot(index: usize) {
    let mut slot = read_slot(index);
    slot.marks &= !(MARK_NEEDS_COMPACT | MARK_DRAINING);
    cancel_op(&mut slot);
    if slot.marks & MARK_CANCEL_PENDING != 0 {
        slot.kind = KIND_DROPPED;
        write_slot(index, slot);
        return;
    }
    defer_block(&mut slot);
    free_slot(index, &slot);
}

/// Delivers incoming `Cqe`s to matching active slots and discards completions for replaced or cancelled requests.
pub(super) fn drain(cqes: &[Cqe], now: u64) {
    for cqe in cqes {
        let Some(index) = ((cqe.user_data & SLOT_INDEX_MASK) as usize).checked_sub(1) else {
            continue;
        };
        if index >= SLOT_COUNT || read_slot(index).user_data != cqe.user_data {
            continue;
        }
        let mut slot = read_slot(index);
        let has_more = cqe.flags & CQE_MORE != 0;
        slot.user_data = 0;
        if !has_more {
            slot.sent_kib = 0;
        }
        if slot.marks & MARK_CANCEL_PENDING == 0 {
            end_flight(&mut slot, cqe, now);
            write_slot(index, slot);
            continue;
        }
        if cqe.bytes_written > 0 {
            slot.payload.clear_payload();
        }
        // A stream that stays open keeps its waiting cancel, which the slot pass sends by handle
        slot.handle = if has_more { cqe.handle } else { 0 };
        if has_more {
            write_slot(index, slot);
            continue;
        }
        settle_cancel(index, slot);
    }
}

// Runs ahead of `render`, returning deferred blocks to `BINS`, draining `Cqe`s first so completed ops skip dead cancels,
// and running the slot pass when a slot asked for it in the frame before
unsafe fn start_frame(context: *mut FrameContext) {
    // @SAFETY `run_frame` passes this frame's `FrameContext`, whose `Cqe` slice lies in the Host input region
    let (cqes, now, input_flags) = unsafe {
        (
            read_input_slice::<Cqe>((*context).cqe_offset, (*context).cqe_count),
            (*context).timestamp_us,
            (*context).input_flags,
        )
    };
    free_deferred_blocks();
    write_count(&raw mut FRAME_SEND_BYTES, 0);
    drain(cqes, now);
    if input_flags & FRAME_INPUT_FILES_CHANGED != 0 {
        mark_queries_stale();
    }
    if is_slot_pass_open() {
        run_slot_pass();
    }
}

#[derive(Clone, Copy)]
struct DeferredBlock {
    block: u32,
    class: u8,
}

#[cold]
fn mark_queries_stale() {
    for index in 0..read_high_water() {
        let mut slot = read_slot(index);
        if slot.kind == KIND_QUERY {
            slot.marks |= MARK_STALE;
            write_slot(index, slot);
        }
    }
}

fn end_flight(slot: &mut Slot, cqe: &Cqe, now: u64) {
    if slot.kind == KIND_STREAM {
        end_stream_flight(slot, cqe);
        return;
    }
    let sent_at_us = slot.time_us;
    slot.state = STATE_ENDED;
    slot.outcome = cqe.outcome;
    slot.error_code = cqe.code;
    slot.time_us = now;
    let is_ok = cqe.outcome == CQE_OUTCOME_OK;
    let keeps_data = slot.marks & MARK_KEEPS_DATA != 0;
    if is_ok || cqe.outcome == CQE_OUTCOME_APP_ERROR && !keeps_data {
        let holds = if is_ok { HOLDS_DATA } else { HOLDS_ERROR_BODY };
        slot.payload.set_payload(holds, cqe);
    }
    let second_send = slot.marks & MARK_SECOND_SEND != 0;
    slot.marks &= !(MARK_TAKEN | MARK_SECOND_SEND);
    if slot.kind == KIND_ACTION {
        if cqe.bytes_written == 0 {
            free_block(slot);
        }
        return;
    }
    let hint = cqe.body_len_hint;
    let fits_hint = hint > calculate_class_size(usize::from(slot.class)) && hint <= MAX_SQE_RECV_BYTES;
    let is_oversized = cqe.outcome == CQE_OUTCOME_TRANSPORT_ERROR && cqe.code == TRANSPORT_ERR_OVERSIZED;
    if is_oversized && fits_hint && !second_send {
        slot.resend_class = find_class(hint).unwrap_or(0) as u8;
        slot.marks |= MARK_RESEND;
        slot.state = STATE_WAITING;
        slot.time_us = sent_at_us;
    }
}

// Appends incoming open or read bytes after any unread rest in `slot.block`, records the head of the stream, and
// transitions to `STATE_ENDED` when `CQE_MORE` is clear
fn end_stream_flight(slot: &mut Slot, cqe: &Cqe) {
    let has_more = cqe.flags & CQE_MORE != 0;
    let is_head = slot.handle == 0;
    if is_head {
        slot.payload.set_stream_head(cqe);
    }
    slot.handle = if has_more { cqe.handle } else { 0 };
    let is_error_body = is_head && cqe.outcome == CQE_OUTCOME_APP_ERROR;
    let written = if cqe.outcome == CQE_OUTCOME_OK || is_error_body {
        cqe.bytes_written
    } else {
        0
    };
    let is_utf8 = cqe.flags & CQE_UTF8 != 0;
    slot.payload
        .append_stream_bytes(slot.block, slot.read_pos, written, is_utf8);
    slot.read_pos = 0;
    if !has_more {
        slot.state = STATE_ENDED;
        slot.outcome = cqe.outcome;
        slot.error_code = cqe.code;
        slot.marks &= !MARK_TAKEN;
    }
}

fn write_cancel(slot: &mut Slot) {
    let user_data = if slot.handle == 0 { slot.user_data } else { 0 };
    submit(Sqe {
        user_data,
        op: OP_CANCEL,
        handle: slot.handle,
        ..Sqe::default()
    });
    slot.user_data = 0;
    slot.handle = 0;
    slot.sent_kib = 0;
}

// Writes every pending cancel into `SQE_BUF`, which is empty at the start of the frame and holds one cancel for each op
// in flight and each open stream, shifts the rest of each full stream block to its start, and drops the draining marks
// of the frame before. Runs before `render` can point a text into a block
fn run_slot_pass() {
    for index in 0..read_high_water() {
        let mut slot = read_slot(index);
        let marks = slot.marks;
        if marks & PASS_MARKS == 0 {
            continue;
        }
        slot.marks &= !(MARK_NEEDS_COMPACT | MARK_DRAINING);
        let has_rest = slot.user_data == 0 && slot.read_pos != 0;
        if marks & MARK_NEEDS_COMPACT != 0 && has_rest {
            slot.payload.shift_stream_bytes(slot.block, slot.read_pos);
            slot.read_pos = 0;
        }
        if marks & MARK_CANCEL_PENDING != 0 {
            write_cancel(&mut slot);
            settle_cancel(index, slot);
        } else {
            write_slot(index, slot);
        }
    }
    // @SAFETY A guest runs on one thread, and only this module touches `NEEDS_SLOT_PASS`
    unsafe { (&raw mut NEEDS_SLOT_PASS).write(false) };
}

// Finalizes a deferred cancel once written or superseded by a `Cqe`, returning blocks for dropped handles and reset Actions
fn settle_cancel(index: usize, mut slot: Slot) {
    slot.marks &= !MARK_CANCEL_PENDING;
    let is_idle_action = slot.kind == KIND_ACTION && slot.state == STATE_IDLE;
    if slot.kind == KIND_DROPPED || is_idle_action {
        free_block(&mut slot);
    }
    if slot.kind == KIND_DROPPED {
        free_slot(index, &slot);
    } else {
        write_slot(index, slot);
    }
}

fn free_slot(index: usize, slot: &Slot) {
    let generation = slot.generation;
    write_slot(
        index,
        Slot {
            generation,
            ..Slot::FREE
        },
    );
}

// An idle Action and an Action whose result the app took go first, then an `Ok` result older than 1.5 s that the app has
// not taken, the oldest first within each
fn find_reclaimable_action(now: u64) -> Option<usize> {
    (0..read_high_water())
        .map(|index| (index, read_slot(index)))
        .filter(|(_, slot)| {
            let is_ok = slot.state == STATE_ENDED && slot.outcome == CQE_OUTCOME_OK;
            let is_spent = is_ok && now.saturating_sub(slot.time_us) > SUCCESS_US;
            let is_settled = slot.marks & MARK_CANCEL_PENDING == 0;
            slot.kind == KIND_ACTION && is_settled && (is_spent || slot.state == STATE_IDLE)
        })
        .min_by_key(|(_, slot)| {
            let holds_result = slot.state == STATE_ENDED && slot.marks & MARK_TAKEN == 0;
            (holds_result, slot.time_us)
        })
        .map(|(index, _)| index)
}

// Returns `slot.block` directly to `BINS` inside `start_frame`, before `render` can create slices into it
fn free_block(slot: &mut Slot) {
    if slot.block != 0 {
        let bins = &raw mut BINS;
        // @SAFETY A guest runs on one thread, and only this module accesses `BINS`
        unsafe { (*bins).free(&mut HeapLinks, slot.block, usize::from(slot.class)) };
        slot.block = 0;
    }
}

fn free_deferred_blocks() {
    let len = read_count(&raw const DEFERRED_LEN);
    for at in 0..len as usize {
        // @SAFETY A guest runs on one thread, and `at` stays below `DEFERRED_LEN`
        let deferred = unsafe { (&raw const DEFERRED).cast::<DeferredBlock>().add(at).read() };
        let bins = &raw mut BINS;
        // @SAFETY A guest runs on one thread, and only this module accesses `BINS`
        unsafe { (*bins).free(&mut HeapLinks, deferred.block, usize::from(deferred.class)) };
    }
    write_count(&raw mut DEFERRED_LEN, 0);
}

fn read_high_water() -> usize {
    // @SAFETY A guest runs on one thread, and only `claim_slot` and `reset_statics` write `SLOT_HIGH_WATER`
    usize::from(unsafe { (&raw const SLOT_HIGH_WATER).read() })
}

fn is_slot_pass_open() -> bool {
    // @SAFETY A guest runs on one thread, and only this module touches `NEEDS_SLOT_PASS`
    unsafe { (&raw const NEEDS_SLOT_PASS).read() }
}

fn read_count(count: *const u32) -> u32 {
    // @SAFETY every counter is a module static, and a guest runs on one thread
    unsafe { count.read() }
}

fn write_count(count: *mut u32, value: u32) {
    // @SAFETY every counter is a module static, and a guest runs on one thread
    unsafe { count.write(value) };
}

fn add_count(count: *mut u32, value: u32) {
    write_count(count, read_count(count) + value);
}

struct HeapLinks;

impl Links for HeapLinks {
    fn read_next(&self, block: u32) -> u32 {
        // @SAFETY free blocks reside in the 16-byte-aligned heap and store their next link in bytes `0..4`
        unsafe { locate(block).cast::<u32>().read() }
    }

    fn write_next(&mut self, block: u32, next: u32) {
        // @SAFETY blocks reside in the 16-byte-aligned heap and are unreferenced by active ops or frame slices when freed
        unsafe { locate(block).cast::<u32>().write(next) };
    }

    fn allocate(&mut self, size: u32, align: u32) -> Option<u32> {
        heap_alloc(size, align).map(|block| find_address(block))
    }
}

#[cfg(any(test, feature = "host-sim"))]
pub(super) fn reset_statics() {
    // @SAFETY the test holds the lock of the statics of the crate
    unsafe {
        SLOTS = [Slot::FREE; SLOT_COUNT];
        BINS = Bins::new();
        DEFERRED_LEN = 0;
        NEXT_OP = 1;
        FRAME_SEND_BYTES = 0;
        HOLD_REQUESTED = false;
        SLOT_HIGH_WATER = 0;
        NEEDS_SLOT_PASS = false;
    }
}
