//! Declarative [`Query`] handle that fetches and caches origin server responses across frames.

use nak_abi::queue::{OP_QUERY, SQE_DROP_ERROR_BODY, SQE_NO_0RTT, SQE_QUIC_ONLY, Sqe};
use nak_abi::wire::{MAX_SQE_RECV_BYTES, TRANSPORT_ERR_OUT_OF_MEMORY};

use super::blocks::{calculate_class_size, find_class, fits_class};
use super::payload::{NetError, Payload, TransportError};
use super::payload_state::{HOLDS_DATA, HOLDS_EMPTY, HOLDS_ERROR_BODY};
use super::request::{FULL_ARENA_HASH, INVALID_REQUEST_HASH, IntoRequest, Request, WriteError};
use super::slots::{
    KIND_QUERY, MARK_CANCEL_PENDING, MARK_KEEPS_DATA, MARK_RESEND, MARK_SECOND_SEND, MARK_STALE, OPTION_CLASS,
    OPTION_NO_SLOT, OPTION_RESIZE, Room, STATE_ENDED, STATE_IN_FLIGHT, STATE_WAITING, Slot, cancel_op, check_room,
    claim_slot, fail_with_transport, find_slot, has_deferred_blocks, move_block, read_error, read_frame_us,
    read_payload, read_slot, release_slot, request_hold, request_next_frame, submit_op, write_slot,
};
use crate::{SinkKey, Ui};

const DEFAULT_QUERY_BYTES: u32 = 32 * 1024;
const MIN_QUERY_BYTES: u32 = 1024;

/// Declarative read handle stored in the `App` state of `nak_main!`. Call [`Query::fetch`] or [`Query::fetch_swr`] in
/// every `render` that displays the data (deferred sends waiting on room and automatic `Oversized` resends both go out
/// from the next `fetch` or `fetch_swr`). The first call dispatches the request and keeps the response in a persistent
/// heap buffer across frames, repeating an identical request leaves it untouched, and changing the request cancels any
/// in-flight request before dispatching the new one.
///
/// Once a `Query` holds data or an error, it dispatches again only when the request changes or after
/// [`Query::invalidate`] is called ahead of `fetch`. When all 256 handle slots are taken or the heap has no room for its
/// buffer, [`Query::error`] gives [`TransportError::OutOfMemory`] until [`Query::invalidate`].
pub struct Query {
    slot: u16,
    options: u16,
    generation: u32,
}

impl Query {
    /// Creates an idle `Query` (all zero bytes, so `App` stays in `.bss`) that claims its slot and buffer on the first
    /// [`Query::fetch`] or [`Query::fetch_swr`].
    pub const fn new() -> Self {
        Self {
            slot: 0,
            options: 0,
            generation: 0,
        }
    }

    /// Declares `request` for this frame, cancelling any different in-flight request and clearing previous [`Query::data`]
    /// when the request changes. While waiting for room or in flight without existing `Ok` data on screen, it requests
    /// `FRAME_OUTPUT_HOLD` for up to `clamp(rtt + 40 ms, 100 ms, 250 ms)`, so fast responses skip the loading state. On
    /// an app load after the opening frame of the window, the Host keeps the loading page or the previous View on screen
    /// until the first frame that does not hold. Inside a running app, it holds the previous frame when a click, a key, a
    /// pointer button, or a navigation triggered it, and the frame right after it. A load ready before the opening frame
    /// of the window shows at once. Refreshes after [`Query::invalidate`] keep existing `Ok` data visible without
    /// holding, and frames woken by a timer or another response show their loading state at once.
    pub fn fetch<'a>(&mut self, ui: &mut Ui, request: impl IntoRequest<'a>) {
        self.fetch_with(ui, request.into_request(), false);
        self.request_hold_without_data();
    }

    /// Declares `request` while keeping previous `Ok` [`Query::data`] visible across request changes and errors until a
    /// new `Ok` response arrives. While it holds no `Ok` data, as at its first load, it requests `FRAME_OUTPUT_HOLD` like
    /// [`Query::fetch`]. Once `Ok` data is on screen, request changes and refreshes do not hold. Suited to live search
    /// boxes, filters, and controls where stale results stay interactive while updated data loads.
    pub fn fetch_swr<'a>(&mut self, ui: &mut Ui, request: impl IntoRequest<'a>) {
        self.fetch_with(ui, request.into_request(), true);
        self.request_hold_without_data();
    }

    /// Marks the current request stale so the next [`Query::fetch`] or [`Query::fetch_swr`] dispatches it again while
    /// keeping existing `Ok` [`Query::data`] visible without holding until the new response lands, and clears slot-cap
    /// `OutOfMemory`.
    pub fn invalidate(&mut self) {
        self.options &= !OPTION_NO_SLOT;
        if let Some(index) = self.find() {
            let mut slot = read_slot(index);
            slot.marks |= MARK_STALE;
            write_slot(index, slot);
        }
    }

    /// Sets the target receive buffer size between 1 KiB and 16 MiB (default 32 KiB). Answers exceeding the current
    /// buffer automatically resend once at the server's reported size (up to 16 MiB), and the grown buffer stays across
    /// request changes until another `set_buffer_bytes` call resizes it on an idle fetch whose held data fits.
    pub fn set_buffer_bytes(&mut self, bytes: u32) {
        let class = find_class(bytes.clamp(MIN_QUERY_BYTES, MAX_SQE_RECV_BYTES)).unwrap_or(0);
        self.options = self.options & !OPTION_CLASS | OPTION_RESIZE | (class as u16 + 1);
    }

    /// Returns `true` while waiting for submission room or awaiting a server response.
    pub fn is_loading(&self) -> bool {
        self.find()
            .is_some_and(|index| matches!(read_slot(index).state, STATE_WAITING | STATE_IN_FLIGHT))
    }

    /// Returns the [`Payload`] of the most recent `Ok` response, when held.
    pub fn data(&self) -> Option<Payload<'_>> {
        read_payload(&read_slot(self.find()?), HOLDS_DATA)
    }

    /// Returns `true` once after new `Ok` data arrives or held data is cleared, for apps that parse [`Query::data`]
    /// into state. Returns `false` before the first reply and after a failed refresh that retains prior data. Changes
    /// arriving while the View is hidden persist until the next call, so this can follow an early `frame.is_hidden()`
    /// return.
    pub fn take_changed(&mut self) -> bool {
        let Some(index) = self.find() else {
            return false;
        };
        let mut slot = read_slot(index);
        let is_changed = slot.payload.take_changed();
        write_slot(index, slot);
        is_changed
    }

    /// Returns the [`NetError`] of the last completed attempt, or `None` while loading. When all 256 handle slots are
    /// occupied, returns [`TransportError::OutOfMemory`] until [`Query::invalidate`] is called.
    pub fn error(&self) -> Option<NetError> {
        if self.options & OPTION_NO_SLOT != 0 {
            return Some(NetError::Transport(TransportError::OutOfMemory));
        }
        read_error(&read_slot(self.find()?))
    }

    /// Returns the [`Payload`] sent with the last [`NetError::App`] under [`Query::fetch`] (`None` while loading or
    /// under [`Query::fetch_swr`], where the Host drops error bodies so [`Query::data`] stays intact).
    pub fn error_body(&self) -> Option<Payload<'_>> {
        let slot = read_slot(self.find()?);
        (slot.state == STATE_ENDED).then(|| read_payload(&slot, HOLDS_ERROR_BODY))?
    }

    /// Returns `true` when the held answer arrived over the TCP fallback because QUIC could not reach the server. A
    /// refresh that fails keeps the mark of the answer that stays on screen.
    pub fn is_degraded(&self) -> bool {
        self.find().is_some_and(|index| read_slot(index).payload.is_degraded())
    }

    fn find(&self) -> Option<usize> {
        find_slot(self.slot, self.generation)
    }

    fn fetch_with(&mut self, ui: &mut Ui, request: Request<'_>, keeps_data: bool) {
        if self.options & OPTION_NO_SLOT != 0 {
            return;
        }
        let now = read_frame_us();
        let Some(index) = self.find().or_else(|| self.claim(now)) else {
            self.options |= OPTION_NO_SLOT;
            return;
        };
        let mut slot = read_slot(index);
        let sink = ui.sink_mut(SinkKey(()));
        let high = sink.high;
        let written = request.write(sink);
        let hash = match &written {
            Ok(written) => written.hash,
            Err(WriteError::Invalid) => INVALID_REQUEST_HASH,
            Err(WriteError::Full) => FULL_ARENA_HASH,
        };
        let is_change = hash != slot.hash;
        let is_stale = slot.marks & MARK_STALE != 0;
        let sends = is_change || is_stale || slot.state == STATE_WAITING;
        if !sends || slot.marks & MARK_CANCEL_PENDING != 0 {
            sink.rewind(high);
            if sends {
                request_next_frame(ui);
                wait_for_room(index, &mut slot, hash, is_change, is_stale, keeps_data, now);
            }
            return;
        }
        let written = match written {
            Ok(written) => written,
            Err(error) => {
                cancel_op(&mut slot);
                start_request(&mut slot, is_change, keeps_data);
                slot.hash = hash;
                fail_with_transport(&mut slot, error.code(), now);
                write_slot(index, slot);
                return;
            }
        };
        let has_op = slot.user_data != 0;
        let bytes = written.path_len + written.meta_len;
        let room = check_room(index, if has_op { 2 } else { 1 }, bytes);
        if room != Room::Ready {
            sink.rewind(high);
            if room == Room::NextFrame {
                request_next_frame(ui);
            }
            if !has_op {
                wait_for_room(index, &mut slot, hash, is_change, is_stale, keeps_data, now);
            }
            return;
        }
        start_request(&mut slot, is_change, keeps_data);
        let resends = slot.marks & MARK_RESEND != 0;
        let wanted = self.find_class();
        let class = if resends {
            usize::from(slot.resend_class)
        } else if slot.block != 0 && (has_op || self.options & OPTION_RESIZE == 0) {
            usize::from(slot.class)
        } else {
            wanted
        };
        let fits_data = slot.payload.holds() == HOLDS_EMPTY || slot.payload.len() <= calculate_class_size(class);
        let moves = !has_op && !fits_class(usize::from(slot.class), class) && fits_data;
        if (slot.block == 0 || moves) && !move_block(&mut slot, class) {
            sink.rewind(high);
            if has_deferred_blocks() {
                request_next_frame(ui);
                wait_for_room(index, &mut slot, hash, is_change, is_stale, keeps_data, now);
            } else {
                slot.hash = hash;
                fail_with_transport(&mut slot, TRANSPORT_ERR_OUT_OF_MEMORY, now);
                write_slot(index, slot);
            }
            return;
        }
        if fits_class(usize::from(slot.class), wanted) {
            self.options &= !OPTION_RESIZE;
        }
        cancel_op(&mut slot);
        let mut flags = request.flags & (SQE_NO_0RTT | SQE_QUIC_ONLY);
        if keeps_data {
            flags |= SQE_DROP_ERROR_BODY;
        }
        let sqe = Sqe {
            op: OP_QUERY,
            flags,
            timeout_ms: request.timeout_ms,
            path_offset: written.path_offset,
            path_len: written.path_len,
            meta_offset: written.meta_offset,
            meta_len: written.meta_len,
            recv_offset: slot.block,
            recv_len: calculate_class_size(usize::from(slot.class)),
            ..Sqe::default()
        };
        if is_change || is_stale {
            slot.time_us = now;
        }
        submit_op(index, &mut slot, sqe, bytes, now);
        slot.hash = hash;
        slot.marks &= !(MARK_KEEPS_DATA | MARK_RESEND | MARK_SECOND_SEND | MARK_STALE);
        if keeps_data {
            slot.marks |= MARK_KEEPS_DATA;
        }
        if resends {
            slot.marks |= MARK_SECOND_SEND;
        }
        write_slot(index, slot);
    }

    fn claim(&mut self, now: u64) -> Option<usize> {
        let (slot, generation) = claim_slot(KIND_QUERY, now)?;
        self.slot = slot;
        self.generation = generation;
        Some(usize::from(slot) - 1)
    }

    fn find_class(&self) -> usize {
        match self.options & OPTION_CLASS {
            0 => find_class(DEFAULT_QUERY_BYTES).unwrap_or(0),
            class => usize::from(class) - 1,
        }
    }

    fn request_hold_without_data(&self) {
        if let Some(index) = self.find() {
            request_hold(&read_slot(index), read_frame_us());
        }
    }
}

impl Default for Query {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for Query {
    fn drop(&mut self) {
        if let Some(index) = self.find() {
            release_slot(index);
        }
    }
}

fn start_request(slot: &mut Slot, is_change: bool, keeps_data: bool) {
    if is_change {
        slot.marks &= !(MARK_RESEND | MARK_SECOND_SEND | MARK_STALE);
        if !keeps_data {
            slot.payload.clear_payload();
        }
    }
    if slot.payload.holds() == HOLDS_ERROR_BODY {
        slot.payload.clear_payload();
    }
}

fn wait_for_room(
    index: usize,
    slot: &mut Slot,
    hash: u64,
    is_change: bool,
    is_stale: bool,
    keeps_data: bool,
    now: u64,
) {
    start_request(slot, is_change, keeps_data);
    if slot.state != STATE_WAITING || is_change || is_stale {
        slot.time_us = now;
    }
    slot.state = STATE_WAITING;
    slot.hash = hash;
    slot.marks &= !(MARK_STALE | MARK_KEEPS_DATA);
    if keeps_data {
        slot.marks |= MARK_KEEPS_DATA;
    }
    write_slot(index, *slot);
}
