//! Handle slot table, heap receive-buffer management, in-flight request counters, and top-of-frame completion drain.

use nak_abi::frame::{FrameContext, MAX_HOLD_US};
use nak_abi::queue::{
    CQE_DEGRADED, CQE_MORE, CQE_OUTCOME_APP_ERROR, CQE_OUTCOME_OK, CQE_OUTCOME_TRANSPORT_ERROR,
    CQE_UTF8, Cqe, MAX_IN_FLIGHT_OPS, MAX_SQES, OP_CANCEL, Sqe,
};
use nak_abi::wire::{
    MAX_HELD_SEND_BYTES, MAX_ROUTE_LEN, MAX_SQE_RECV_LEN, MAX_SQE_SEND_BYTES_PER_FRAME,
    TRANSPORT_ERR_OVERSIZED,
};

use super::blocks::{Bins, Links, calculate_class_size, find_class};
use super::payload::{NetError, Payload, TransportError};
use super::{FINISH_FRAME, FRAME_US, SQE_LEN, START_FRAME, submit, write_sqe_list};
use crate::{Ui, find_address, heap_alloc, locate, read_input_slice};

pub(super) const KIND_QUERY: u8 = 1;
pub(super) const KIND_ACTION: u8 = 2;
pub(super) const KIND_STREAM: u8 = 4;
pub(super) const STATE_IDLE: u8 = 0;
pub(super) const STATE_WAITING: u8 = 1;
pub(super) const STATE_IN_FLIGHT: u8 = 2;
pub(super) const STATE_ENDED: u8 = 3;
pub(super) const HOLDS_EMPTY: u8 = 0;
pub(super) const HOLDS_DATA: u8 = 1;
pub(super) const HOLDS_ERROR_BODY: u8 = 2;
pub(super) const MARK_KEEPS_DATA: u8 = 1 << 0;
pub(super) const MARK_RESEND: u8 = 1 << 1;
pub(super) const MARK_SECOND_SEND: u8 = 1 << 2;
pub(super) const MARK_TAKEN: u8 = 1 << 3;
pub(super) const MARK_STALE: u8 = 1 << 4;
pub(super) const MARK_CANCEL_PENDING: u8 = 1 << 5;
pub(super) const MARK_UTF8: u8 = 1 << 6;
pub(super) const MARK_DRAINING: u8 = 1 << 7;
pub(super) const OPTION_CLASS: u16 = 0xFF;
pub(super) const OPTION_RESIZE: u16 = 1 << 12;
pub(super) const OPTION_NO_BLOCK: u16 = 1 << 13;
pub(super) const OPTION_NO_SLOT_TAKEN: u16 = 1 << 14;
pub(super) const OPTION_NO_SLOT: u16 = 1 << 15;
pub(super) const SUCCESS_US: u64 = 1_500_000;
/// Per-frame outgoing byte cap for calls, reserving `MAX_ROUTE_LEN` so a `navigate` in the same frame always fits.
pub(super) const MAX_FRAME_SEND_BYTES: u32 = MAX_SQE_SEND_BYTES_PER_FRAME - MAX_ROUTE_LEN as u32;
pub(super) const SLOT_COUNT: usize = 256;
const KIND_FREE: u8 = 0;
const KIND_DROPPED: u8 = 3;
const SLOT_INDEX_BITS: u32 = 16;
const SLOT_INDEX_MASK: u64 = (1 << SLOT_INDEX_BITS) - 1;
/// `SQE_BUF` entries reserved for the deduplicated `navigate` and `scroll_into_view` submissions of the View.
const RESERVED_VIEW_SQES: u32 = 2;
/// Maximum blocks deferred between two `start_frame` calls (at most 256 slot blocks plus 254 newly submitted calls).
const MAX_DEFERRED_BLOCKS: usize = 512;
const _: () = assert!(size_of::<Slot>() == 64);

// @SAFETY A guest runs on one thread, and every access goes through a raw pointer without forming a reference to a static
static mut SLOTS: [Slot; SLOT_COUNT] = [Slot::FREE; SLOT_COUNT];
static mut BINS: Bins = Bins::new();
static mut DEFERRED: [DeferredBlock; MAX_DEFERRED_BLOCKS] =
    [DeferredBlock { block: 0, class: 0 }; MAX_DEFERRED_BLOCKS];
static mut DEFERRED_LEN: u32 = 0;
static mut IN_FLIGHT: u32 = 0;
static mut HELD_SEND: u32 = 0;
static mut CANCELS_PENDING: u32 = 0;
static mut NEXT_OP: u64 = 1;
static mut FRAME_SEND_BYTES: u32 = 0;
static mut HOLD_REQUESTED: bool = false;
static mut LEFTOVER_MOVE_REQUESTED: bool = false;
static mut DRAINING_STREAMS: u32 = 0;

/// Per-handle state, active `user_data`, heap receive block, and held payload metadata (`time_us` stores send time
/// while in flight and completion time once ended, and for a stream the read position of `Stream::next_msg` in `block`).
#[rustfmt::skip]
#[derive(Clone, Copy)]
pub(super) struct Slot {
    pub(super) user_data    : u64,
    pub(super) hash         : u64,
    pub(super) time_us      : u64,
    pub(super) generation   : u32,
    pub(super) block        : u32,
    pub(super) len          : u32,
    pub(super) code         : u32,
    pub(super) error_code   : u32,
    pub(super) sent_bytes   : u32,
    pub(super) handle       : u32,
    pub(super) content_type : u16,
    pub(super) kind         : u8,
    pub(super) state        : u8,
    pub(super) class        : u8,
    pub(super) resend_class : u8,
    pub(super) holds        : u8,
    pub(super) outcome      : u8,
    pub(super) is_degraded  : bool,
    pub(super) marks        : u8,
}

impl Slot {
    pub(super) const FREE: Self = Self {
        user_data: 0,
        hash: 0,
        time_us: 0,
        generation: 0,
        block: 0,
        len: 0,
        code: 0,
        error_code: 0,
        sent_bytes: 0,
        handle: 0,
        content_type: 0,
        kind: KIND_FREE,
        state: STATE_IDLE,
        class: 0,
        resend_class: 0,
        holds: HOLDS_EMPTY,
        outcome: 0,
        is_degraded: false,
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

/// Resolves `(slot, generation)` to a live `SLOTS` index, returning `None` when unclaimed or reclaimed.
pub(super) fn find_slot(slot: u16, generation: u32) -> Option<usize> {
    let index = usize::from(slot).checked_sub(1)?;
    (index < SLOT_COUNT && read_slot(index).generation == generation).then_some(index)
}

/// Claims a free slot for `kind` (or reclaims an idle `Action` or `Ok` `Action` older than 1.5 s), returning its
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
    // @SAFETY A guest runs on one thread, and `run_frame` reads `START_FRAME` only before `render` begins
    unsafe { (&raw mut START_FRAME).write(Some(start_frame)) };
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

pub(super) fn clear_payload(slot: &mut Slot) {
    slot.holds = HOLDS_EMPTY;
    slot.is_degraded = false;
}

/// Requests `FRAME_OUTPUT_HOLD` when `slot` is waiting or in flight without existing `Ok` data on screen and within
/// `MAX_HOLD_US` of when the request started.
pub(super) fn request_hold(slot: &Slot, now: u64) {
    let is_open = matches!(slot.state, STATE_WAITING | STATE_IN_FLIGHT);
    let shows_data = slot.holds == HOLDS_DATA || slot.marks & MARK_KEEPS_DATA != 0;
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

/// Marks `slot` as draining when its latest [`super::Stream::next_msg`] call in this frame yielded a message, requesting
/// a follow-up frame so one-message-per-frame readers advance through the buffer and issue the next read.
pub(super) fn mark_draining(slot: &mut Slot, is_draining: bool) {
    if (slot.marks & MARK_DRAINING != 0) == is_draining {
        return;
    }
    slot.marks ^= MARK_DRAINING;
    if is_draining {
        add_count(&raw mut DRAINING_STREAMS, 1);
        // @SAFETY A guest runs on one thread, and `run_frame` reads `FINISH_FRAME` only after `render` returns
        unsafe { (&raw mut FINISH_FRAME).write(Some(write_sqe_list)) };
    } else {
        sub_count(&raw mut DRAINING_STREAMS, 1);
    }
}

pub(super) fn has_draining_streams() -> bool {
    read_count(&raw const DRAINING_STREAMS) != 0
}

pub(super) fn has_pending_cancels() -> bool {
    read_count(&raw const CANCELS_PENDING) != 0
}

pub(super) fn has_deferred_blocks() -> bool {
    read_count(&raw const DEFERRED_LEN) != 0
}

/// Schedules a leftover shift on the next `start_frame` for full stream buffers, waiting until `render` finishes so
/// frame text slices pointing into `slot.block` stay valid through Pass 0.
pub(super) fn request_leftover_move() {
    // @SAFETY A guest runs on one thread, and only this module and `start_frame` touch `LEFTOVER_MOVE_REQUESTED`
    unsafe { (&raw mut LEFTOVER_MOVE_REQUESTED).write(true) };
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

/// Checks whether a call carrying `bytes` of `path + meta + body` and needing `places` `SQE_BUF` entries can submit
/// now on `slot` (crediting any in-flight op being cancelled and replaced on `slot`).
pub(super) fn check_room(slot: &Slot, places: u32, bytes: u32) -> Room {
    let has_op = slot.user_data != 0;
    let held = read_count(&raw const HELD_SEND) - slot.sent_bytes;
    let is_full = !has_op && read_count(&raw const IN_FLIGHT) as usize >= MAX_IN_FLIGHT_OPS;
    let free_places =
        (MAX_SQES - RESERVED_VIEW_SQES).saturating_sub(read_count(&raw const SQE_LEN));
    let sent = read_count(&raw const FRAME_SEND_BYTES);
    if is_full || held + bytes > MAX_HELD_SEND_BYTES {
        Room::AfterCompletion
    } else if free_places < places || sent + bytes > MAX_FRAME_SEND_BYTES {
        Room::NextFrame
    } else {
        Room::Ready
    }
}

/// Assigns a fresh `user_data` token, appends `sqe`, and updates in-flight and per-frame byte counters. A stream read adds
/// `0` bytes to the send bytes its open holds until the stream ends, and leaves `time_us` to the read position.
pub(super) fn submit_op(index: usize, slot: &mut Slot, sqe: Sqe, bytes: u32, now: u64) {
    // @SAFETY A guest runs on one thread, and only this module mutates `NEXT_OP`
    let op = unsafe {
        let op = (&raw const NEXT_OP).read();
        (&raw mut NEXT_OP).write(op + 1);
        op
    };
    let user_data = op << SLOT_INDEX_BITS | (index as u64 + 1);
    submit(Sqe { user_data, ..sqe });
    add_count(&raw mut IN_FLIGHT, 1);
    add_count(&raw mut HELD_SEND, bytes);
    add_count(&raw mut FRAME_SEND_BYTES, bytes);
    slot.user_data = user_data;
    slot.sent_bytes += bytes;
    if slot.kind == KIND_ACTION || slot.kind == KIND_QUERY && slot.state != STATE_WAITING {
        slot.time_us = now;
    }
    slot.state = STATE_IN_FLIGHT;
}

/// Emits `OP_CANCEL` for the op of `slot`, or for its open stream by handle, immediately when `SQE_BUF` has call room,
/// or queues `MARK_CANCEL_PENDING` for the next `start_frame`.
pub(super) fn cancel_op(slot: &mut Slot) {
    let is_idle = slot.user_data == 0 && slot.handle == 0;
    if is_idle || slot.marks & MARK_CANCEL_PENDING != 0 {
        return;
    }
    if read_count(&raw const SQE_LEN) < MAX_SQES - RESERVED_VIEW_SQES {
        write_cancel(slot);
    } else {
        slot.marks |= MARK_CANCEL_PENDING;
        add_count(&raw mut CANCELS_PENDING, 1);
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
    if slot.block != 0 && slot.holds != HOLDS_EMPTY {
        // @SAFETY both blocks reside in the guest heap, the old block holds `len` bytes, and the caller verified
        // the destination block capacity
        unsafe {
            core::ptr::copy_nonoverlapping(locate(slot.block), locate(block), slot.len as usize)
        };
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
    if slot.holds == HOLDS_ERROR_BODY {
        clear_payload(slot);
    }
    slot.marks &= !(MARK_TAKEN | MARK_RESEND | MARK_SECOND_SEND | MARK_STALE);
}

pub(super) fn read_payload<'a>(slot: &Slot, holds: u8) -> Option<Payload<'a>> {
    if slot.holds != holds {
        return None;
    }
    let bytes = if slot.len == 0 {
        &[]
    } else {
        // @SAFETY the Host wrote `len` bytes into `slot.block`, which remains untouched through the end of the frame
        unsafe { core::slice::from_raw_parts(locate(slot.block), slot.len as usize) }
    };
    Some(Payload {
        bytes,
        content_type: slot.content_type,
        code: slot.code,
        is_utf8: slot.marks & MARK_UTF8 != 0,
    })
}

pub(super) fn read_error(slot: &Slot) -> Option<NetError> {
    if slot.state != STATE_ENDED {
        return None;
    }
    match slot.outcome {
        CQE_OUTCOME_OK => None,
        CQE_OUTCOME_APP_ERROR => Some(NetError::App(slot.error_code)),
        CQE_OUTCOME_TRANSPORT_ERROR => Some(NetError::Transport(TransportError::from_code(
            slot.error_code,
        ))),
        _ => Some(NetError::Cancelled),
    }
}

/// Releases `SLOTS[index]` when its handle drops, cancelling any in-flight request first.
pub(super) fn release_slot(index: usize) {
    let mut slot = read_slot(index);
    mark_draining(&mut slot, false);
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
        end_op(&mut slot, !has_more);
        if slot.marks & MARK_CANCEL_PENDING == 0 {
            end_flight(&mut slot, cqe, now);
            write_slot(index, slot);
            continue;
        }
        if cqe.bytes_written > 0 {
            clear_payload(&mut slot);
        }
        // A stream that stays open keeps its waiting cancel, which `write_pending_cancels` sends by handle
        slot.handle = if has_more { cqe.handle } else { 0 };
        if has_more {
            write_slot(index, slot);
            continue;
        }
        settle_cancel(index, slot);
    }
}

// Runs ahead of `render`, returning deferred blocks to `BINS`, clearing draining marks from the previous frame,
// draining `Cqe`s first so completed ops skip dead cancels, flushing remaining pending cancels into the fresh `SQE_BUF`,
// and shifting leftover message bytes to the start of full stream blocks requested by `Stream::next_msg`
unsafe fn start_frame(ctx: *mut FrameContext) {
    // @SAFETY `run_frame` passes this frame's `FrameContext`, whose `Cqe` slice lies in the Host input region
    let (cqes, now) = unsafe {
        (
            read_input_slice::<Cqe>((*ctx).cqe_offset, (*ctx).cqe_count),
            (*ctx).timestamp_us,
        )
    };
    free_deferred_blocks();
    write_count(&raw mut FRAME_SEND_BYTES, 0);
    if has_draining_streams() {
        clear_draining_marks();
    }
    drain(cqes, now);
    if read_count(&raw const CANCELS_PENDING) != 0 {
        write_pending_cancels();
    }
    // @SAFETY A guest runs on one thread, and only this module touches `LEFTOVER_MOVE_REQUESTED`
    if unsafe { (&raw mut LEFTOVER_MOVE_REQUESTED).replace(false) } {
        move_stream_leftovers();
    }
}

#[derive(Clone, Copy)]
struct DeferredBlock {
    block: u32,
    class: u8,
}

fn end_flight(slot: &mut Slot, cqe: &Cqe, now: u64) {
    if slot.kind == KIND_STREAM {
        end_stream_flight(slot, cqe);
        return;
    }
    let sent_us = slot.time_us;
    slot.state = STATE_ENDED;
    slot.outcome = cqe.outcome;
    slot.error_code = cqe.code;
    slot.time_us = now;
    slot.is_degraded = cqe.flags & CQE_DEGRADED != 0;
    let is_ok = cqe.outcome == CQE_OUTCOME_OK;
    let keeps_data = slot.marks & MARK_KEEPS_DATA != 0;
    if is_ok || cqe.outcome == CQE_OUTCOME_APP_ERROR && !keeps_data {
        slot.holds = if is_ok { HOLDS_DATA } else { HOLDS_ERROR_BODY };
        slot.len = cqe.bytes_written;
        slot.content_type = cqe.content_type;
        slot.code = cqe.code;
        slot.marks &= !MARK_UTF8;
        if cqe.flags & CQE_UTF8 != 0 {
            slot.marks |= MARK_UTF8;
        }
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
    let fits_hint =
        hint > calculate_class_size(usize::from(slot.class)) && hint <= MAX_SQE_RECV_LEN;
    let is_oversized =
        cqe.outcome == CQE_OUTCOME_TRANSPORT_ERROR && cqe.code == TRANSPORT_ERR_OVERSIZED;
    if is_oversized && fits_hint && !second_send {
        slot.resend_class = find_class(hint).unwrap_or(0) as u8;
        slot.marks |= MARK_RESEND;
        slot.state = STATE_WAITING;
        slot.time_us = sent_us;
    }
}

// Appends incoming open or read bytes after any unread prefix in `slot.block`, records the open header metadata, and
// transitions to `STATE_ENDED` when `CQE_MORE` is clear
fn end_stream_flight(slot: &mut Slot, cqe: &Cqe) {
    let has_more = cqe.flags & CQE_MORE != 0;
    let is_head = slot.handle == 0;
    if is_head {
        slot.content_type = cqe.content_type;
        slot.code = cqe.code;
        slot.is_degraded = cqe.flags & CQE_DEGRADED != 0;
    }
    slot.handle = if has_more { cqe.handle } else { 0 };
    let is_error_body = is_head && cqe.outcome == CQE_OUTCOME_APP_ERROR;
    // Clear `MARK_UTF8` unconditionally so a zero-byte completion cannot leave an earlier chunk's mark on shifted bytes
    slot.marks &= !MARK_UTF8;
    if cqe.outcome == CQE_OUTCOME_OK || is_error_body {
        // `MARK_UTF8` applies to the whole block only when unread leftover bytes are absent ahead of the incoming chunk
        let is_alone = slot.len == slot.time_us as u32;
        slot.len += cqe.bytes_written;
        if cqe.flags & CQE_UTF8 != 0 && is_alone {
            slot.marks |= MARK_UTF8;
        }
    }
    if is_error_body {
        slot.holds = HOLDS_ERROR_BODY;
    }
    move_stream_leftover(slot);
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
    end_op(slot, true);
    slot.handle = 0;
}

// Decrements `IN_FLIGHT` when a `Cqe` arrives or `OP_CANCEL` is queued for an op in flight, and `HELD_SEND` when its
// request ends (a stream at its end or close), matching `GuestNet` accounting
fn end_op(slot: &mut Slot, ends_request: bool) {
    if slot.user_data != 0 {
        sub_count(&raw mut IN_FLIGHT, 1);
    }
    slot.user_data = 0;
    if ends_request {
        sub_count(&raw mut HELD_SEND, slot.sent_bytes);
        slot.sent_bytes = 0;
    }
}

// `SQE_BUF` is empty at the start of the frame and holds up to 254 cancels, one for each op in flight and each open
// stream (`CANCELS_PENDING <= MAX_IN_FLIGHT_OPS + MAX_OPEN_STREAMS`)
fn write_pending_cancels() {
    for index in 0..SLOT_COUNT {
        let mut slot = read_slot(index);
        if slot.marks & MARK_CANCEL_PENDING != 0 {
            write_cancel(&mut slot);
            settle_cancel(index, slot);
        }
    }
}

// Finalizes a deferred cancel once written or superseded by a `Cqe`, returning blocks for dropped handles and reset Actions
fn settle_cancel(index: usize, mut slot: Slot) {
    slot.marks &= !MARK_CANCEL_PENDING;
    sub_count(&raw mut CANCELS_PENDING, 1);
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

fn find_reclaimable_action(now: u64) -> Option<usize> {
    (0..SLOT_COUNT)
        .map(|index| (index, read_slot(index)))
        .filter(|(_, slot)| {
            let is_ok = slot.state == STATE_ENDED && slot.outcome == CQE_OUTCOME_OK;
            let is_spent = is_ok && now.saturating_sub(slot.time_us) > SUCCESS_US;
            let is_settled = slot.marks & MARK_CANCEL_PENDING == 0;
            slot.kind == KIND_ACTION && is_settled && (is_spent || slot.state == STATE_IDLE)
        })
        .min_by_key(|(_, slot)| slot.time_us)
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

fn move_stream_leftovers() {
    for index in 0..SLOT_COUNT {
        let mut slot = read_slot(index);
        if slot.kind == KIND_STREAM && slot.user_data == 0 && slot.time_us != 0 {
            move_stream_leftover(&mut slot);
            // The rest of a message may start inside a code point of the chunk it came from
            slot.marks &= !MARK_UTF8;
            write_slot(index, slot);
        }
    }
}

// A mark asks for one frame, so a stream whose app stops calling `Stream::next_msg` stops asking
fn clear_draining_marks() {
    for index in 0..SLOT_COUNT {
        let mut slot = read_slot(index);
        if slot.marks & MARK_DRAINING != 0 {
            slot.marks &= !MARK_DRAINING;
            write_slot(index, slot);
        }
    }
    write_count(&raw mut DRAINING_STREAMS, 0);
}

// Moves the bytes past the read position of `Stream::next_msg` to the start of the block, so the next read writes after
// them. Runs only inside `start_frame`, before `render` can point a text into the block
fn move_stream_leftover(slot: &mut Slot) {
    let at = slot.time_us as u32;
    if at == 0 {
        return;
    }
    // @SAFETY both ranges lie inside `slot.block`, whose `len` bytes the Host wrote, and copy tolerates the overlap
    unsafe {
        core::ptr::copy(
            locate(slot.block + at),
            locate(slot.block),
            (slot.len - at) as usize,
        )
    };
    slot.len -= at;
    slot.time_us = 0;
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

fn sub_count(count: *mut u32, value: u32) {
    write_count(count, read_count(count) - value);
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
        IN_FLIGHT = 0;
        HELD_SEND = 0;
        CANCELS_PENDING = 0;
        NEXT_OP = 1;
        FRAME_SEND_BYTES = 0;
        HOLD_REQUESTED = false;
        LEFTOVER_MOVE_REQUESTED = false;
        DRAINING_STREAMS = 0;
    }
}

#[cfg(test)]
pub(super) fn read_held_send() -> u32 {
    read_count(&raw const HELD_SEND)
}

#[cfg(test)]
pub(super) fn read_in_flight() -> u32 {
    read_count(&raw const IN_FLIGHT)
}
