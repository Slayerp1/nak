//! Declarative [`Stream`] handle for opening a server stream and reading raw chunks or length-prefixed messages.

use nak_abi::queue::{CQE_OUTCOME_OK, CQE_OUTCOME_TRANSPORT_ERROR, OP_STREAM_OPEN, OP_STREAM_READ, SQE_QUIC_ONLY, Sqe};
use nak_abi::wire::{
    MAX_SQE_RECV_BYTES, MAX_STREAM_CHUNK_BYTES, TRANSPORT_ERR_OUT_OF_MEMORY, TRANSPORT_ERR_OVERSIZED,
    TRANSPORT_ERR_RESET_OR_TRUNCATED,
};

use super::blocks::{calculate_class_size, find_class, fits_class};
use super::payload::{NetError, Payload, TransportError};
use super::payload_state::HOLDS_ERROR_BODY;
use super::request::{FULL_ARENA_HASH, INVALID_REQUEST_HASH, IntoRequest, Request, WriteError};
use super::slots::{
    KIND_STREAM, MARK_CANCEL_PENDING, MARK_DRAINING, MARK_NEEDS_COMPACT, MARK_STALE, MARK_TAKEN, OPTION_CLASS,
    OPTION_NO_SLOT, OPTION_NO_SLOT_TAKEN, OPTION_RESIZE, Room, STATE_ENDED, STATE_IDLE, STATE_IN_FLIGHT, STATE_WAITING,
    Slot, cancel_op, check_room, claim_slot, find_slot, has_deferred_blocks, mark_for_slot_pass, move_block,
    read_error, read_frame_us, read_payload, read_slot, release_slot, request_next_frame, submit_op, write_slot,
};
use crate::{SinkKey, Ui};

const DEFAULT_STREAM_BYTES: u32 = 64 * 1024;
const MIN_STREAM_BYTES: u32 = 1024;
const MESSAGE_PREFIX_BYTES: u32 = size_of::<u32>() as u32;

/// Declarative server stream handle stored in the `App` state of `nak_main!`. Call [`Stream::open`] in every `render`
/// that displays the stream, and read incoming data with [`Stream::next_chunk`] for raw byte chunks or
/// [`Stream::next_message`] for length-prefixed messages sent via `nakd`'s `StreamWriter::try_send_message`. At most
/// one read stays in flight at a time and the next read is queued once buffered data is consumed, so a stream pauses on
/// the server while the app stops reading it. A path without a `.stream` route streams the file that `nakd` serves
/// there, up to 512 MiB, and refuses a path as a [`super::Query`] of that path does.
///
/// Once a stream ends or fails, it opens again only when the request changes or after [`Stream::reconnect`] or
/// [`Stream::close`] is called ahead of `open`. Each `Stream` allocates a 64 KiB heap buffer on first open (or the size
/// configured with [`Stream::set_buffer_bytes`]). When all 256 handle slots are taken or the heap has no room for that
/// buffer, [`Stream::error`] gives [`TransportError::OutOfMemory`] until [`Stream::reconnect`] or [`Stream::close`].
pub struct Stream {
    slot: u16,
    options: u16,
    generation: u32,
}

impl Stream {
    /// Creates an idle `Stream` (all zero bytes, so `App` stays in `.bss`) that claims its slot and buffer on the first
    /// [`Stream::open`].
    pub const fn new() -> Self {
        Self {
            slot: 0,
            options: 0,
            generation: 0,
        }
    }

    /// Declares `request` for this frame. The first call opens the stream, repeating an identical request keeps it open,
    /// and changing the request closes the previous stream before opening the new one. Stream opens omit request bodies
    /// and `0-RTT` early data, so `content_type` and `no_0rtt` on `request` are ignored, and `timeout_ms` applies until
    /// the server response header arrives.
    pub fn open<'a>(&mut self, ui: &mut Ui, request: impl IntoRequest<'a>) {
        self.open_with(ui, request.into_request());
    }

    /// Closes any active stream and discards buffered bytes so a later [`Stream::open`] opens a fresh stream, clearing
    /// slot-cap `OutOfMemory`.
    pub fn close(&mut self) {
        self.options &= !(OPTION_NO_SLOT | OPTION_NO_SLOT_TAKEN);
        let Some(index) = self.find() else {
            return;
        };
        let mut slot = read_slot(index);
        cancel_op(&mut slot);
        clear_stream(&mut slot);
        slot.state = STATE_IDLE;
        slot.hash = 0;
        write_slot(index, slot);
    }

    /// Marks the stream to reopen on the next [`Stream::open`], closing any active stream first and clearing slot-cap
    /// `OutOfMemory`.
    pub fn reconnect(&mut self) {
        self.options &= !(OPTION_NO_SLOT | OPTION_NO_SLOT_TAKEN);
        if let Some(index) = self.find() {
            let mut slot = read_slot(index);
            slot.marks |= MARK_STALE;
            write_slot(index, slot);
        }
    }

    /// Sets the target buffer size between 1 KiB and 16 MiB (default 64 KiB), applied when the next stream opens. Each
    /// [`Stream::next_chunk`] call yields up to the buffer size (capped at 512 KiB), and [`Stream::next_message`]
    /// accepts messages up to the buffer size minus their 4-byte length prefix. A stream that ended with
    /// [`TransportError::Oversized`] opens again on the next [`Stream::open`] when the new size is larger.
    pub fn set_buffer_bytes(&mut self, bytes: u32) {
        let class = find_class(bytes.clamp(MIN_STREAM_BYTES, MAX_SQE_RECV_BYTES)).unwrap_or(0);
        self.options = self.options & !OPTION_CLASS | OPTION_RESIZE | (class as u16 + 1);
        let Some(index) = self.find() else {
            return;
        };
        let mut slot = read_slot(index);
        let is_oversized = slot.state == STATE_ENDED
            && slot.outcome == CQE_OUTCOME_TRANSPORT_ERROR
            && slot.error_code == TRANSPORT_ERR_OVERSIZED;
        if is_oversized && class > usize::from(slot.class) {
            slot.marks |= MARK_STALE;
            write_slot(index, slot);
        }
    }

    /// Yields the latest arrived byte chunk once and queues the next chunk read in the same frame, pausing the stream
    /// while chunks go unread. When called after [`Stream::next_message`], returns the remaining unread bytes with
    /// [`Payload::text`] set to `None`. The returned slice stays valid through the end of the current `render` frame.
    pub fn next_chunk(&mut self, ui: &mut Ui) -> Option<Payload<'_>> {
        let index = self.find()?;
        let mut slot = read_slot(index);
        let payload = slot.payload;
        if payload.holds() == HOLDS_ERROR_BODY {
            return None;
        }
        let at = slot.read_pos;
        let is_utf8 = at == 0 && payload.is_utf8();
        let chunk = (payload.len() > at).then(|| payload.read_bytes(slot.block, at, payload.len() - at, is_utf8));
        if slot.user_data == 0 {
            slot.payload.clear_stream_bytes();
            slot.read_pos = 0;
        } else {
            // An active read writes at the end of the held bytes and shifts the bytes past `read_pos` to offset `0` on
            // completion
            slot.read_pos = payload.len();
        }
        slot.marks &= !MARK_DRAINING;
        read_more(ui, index, &mut slot);
        write_slot(index, slot);
        chunk
    }

    /// Yields the next length-prefixed message once (reassembled across chunks) and queues another read once buffered
    /// messages are consumed. Returns `Some(Err(error))` once when the stream fails, ends mid-message
    /// ([`TransportError::ResetOrTruncated`]), or declares a message larger than the buffer allows
    /// ([`TransportError::Oversized`], which closes the stream until [`Stream::set_buffer_bytes`] raises the buffer).
    /// Each message validates UTF-8 for [`Payload::text`] and stays valid through the end of the current `render`
    /// frame. Visible Views may take one message per frame because each message schedules a follow-up frame until
    /// `next_message` returns `None`. A hidden View wakes immediately for completions while its background CPU budget
    /// allows, so draining fast feeds in a `while let` loop avoids burning one wake per message.
    pub fn next_message(&mut self, ui: &mut Ui) -> Option<Result<Payload<'_>, NetError>> {
        if self.options & (OPTION_NO_SLOT | OPTION_NO_SLOT_TAKEN) == OPTION_NO_SLOT {
            self.options |= OPTION_NO_SLOT_TAKEN;
            return Some(Err(NetError::Transport(TransportError::OutOfMemory)));
        }
        let index = self.find()?;
        let mut slot = read_slot(index);
        take_message(ui, index, &mut slot)
    }

    /// Returns `true` from [`Stream::open`] until the server response header arrives, including while waiting for frame
    /// capacity.
    pub fn is_connecting(&self) -> bool {
        self.find().is_some_and(|index| {
            let slot = read_slot(index);
            slot.state == STATE_WAITING || (slot.state == STATE_IN_FLIGHT && slot.handle == 0)
        })
    }

    /// Returns `true` once the stream has failed or has ended cleanly with all buffered bytes read. Inspect
    /// [`Stream::error`] to distinguish an error from a clean end. Returns `false` while connecting, while open, while
    /// unread bytes from a clean end remain buffered, and after [`Stream::close`].
    pub fn is_ended(&self) -> bool {
        self.options & OPTION_NO_SLOT != 0
            || self.find().is_some_and(|index| {
                let slot = read_slot(index);
                let holds_unread = slot.outcome == CQE_OUTCOME_OK
                    && slot.marks & MARK_TAKEN == 0
                    && slot.payload.len() > slot.read_pos;
                slot.state == STATE_ENDED && !holds_unread
            })
    }

    /// Returns the [`NetError`] that ended the stream, or `None` while connecting, open, or cleanly ended. A stream
    /// that ends mid-message reports [`TransportError::ResetOrTruncated`] once [`Stream::next_message`] reaches the
    /// truncated tail ([`Stream::is_ended`] stays `false` until then). When all 256 handle slots are occupied, returns
    /// [`TransportError::OutOfMemory`] until [`Stream::reconnect`] or [`Stream::close`] is called.
    pub fn error(&self) -> Option<NetError> {
        if self.options & OPTION_NO_SLOT != 0 {
            return Some(NetError::Transport(TransportError::OutOfMemory));
        }
        read_error(&read_slot(self.find()?))
    }

    /// Returns the [`Payload`] sent with a [`NetError::App`] response to [`Stream::open`], matching [`super::Query`].
    /// [`Stream::next_chunk`] and [`Stream::next_message`] omit error payloads from stream data.
    pub fn error_body(&self) -> Option<Payload<'_>> {
        let slot = read_slot(self.find()?);
        (slot.state == STATE_ENDED).then(|| read_payload(&slot, HOLDS_ERROR_BODY))?
    }

    /// Returns `true` when the stream runs over the TCP fallback because QUIC could not reach the server.
    pub fn is_degraded(&self) -> bool {
        self.find().is_some_and(|index| read_slot(index).payload.is_degraded())
    }

    fn find(&self) -> Option<usize> {
        find_slot(self.slot, self.generation)
    }

    fn open_with(&mut self, ui: &mut Ui, request: Request<'_>) {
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
        let sends = is_change || slot.marks & MARK_STALE != 0 || slot.state == STATE_WAITING;
        if !sends || slot.marks & MARK_CANCEL_PENDING != 0 {
            sink.rewind(high);
            if sends {
                request_next_frame(ui);
                wait_for_room(index, &mut slot, hash);
            }
            return;
        }
        let written = match written {
            Ok(written) => written,
            Err(error) => {
                cancel_op(&mut slot);
                slot.hash = hash;
                end_locally(&mut slot, error.code());
                write_slot(index, slot);
                return;
            }
        };
        let is_open = slot.user_data != 0 || slot.handle != 0;
        let bytes = written.path_len + written.meta_len;
        let room = check_room(index, if is_open { 2 } else { 1 }, bytes);
        if room != Room::Ready {
            sink.rewind(high);
            if room == Room::NextFrame {
                request_next_frame(ui);
            }
            // Close the previous stream immediately so reads in this frame do not observe data from the superseded request
            cancel_op(&mut slot);
            wait_for_room(index, &mut slot, hash);
            return;
        }
        let wanted = self.find_class();
        let class = if slot.block != 0 && self.options & OPTION_RESIZE == 0 {
            usize::from(slot.class)
        } else {
            wanted
        };
        let moves = slot.block == 0 || !fits_class(usize::from(slot.class), class);
        // Cancel the previous stream before reallocating `slot.block` so the Host frees its receive interval first
        cancel_op(&mut slot);
        clear_stream(&mut slot);
        if moves && !move_block(&mut slot, class) {
            sink.rewind(high);
            if has_deferred_blocks() {
                request_next_frame(ui);
                wait_for_room(index, &mut slot, hash);
            } else {
                slot.hash = hash;
                end_locally(&mut slot, TRANSPORT_ERR_OUT_OF_MEMORY);
                write_slot(index, slot);
            }
            return;
        }
        if fits_class(usize::from(slot.class), wanted) {
            self.options &= !OPTION_RESIZE;
        }
        let sqe = Sqe {
            op: OP_STREAM_OPEN,
            flags: request.flags & SQE_QUIC_ONLY,
            timeout_ms: request.timeout_ms,
            path_offset: written.path_offset,
            path_len: written.path_len,
            meta_offset: written.meta_offset,
            meta_len: written.meta_len,
            recv_offset: slot.block,
            recv_len: calculate_class_size(usize::from(slot.class)).min(MAX_STREAM_CHUNK_BYTES),
            ..Sqe::default()
        };
        submit_op(index, &mut slot, sqe, bytes, now);
        slot.hash = hash;
        write_slot(index, slot);
    }

    fn claim(&mut self, now: u64) -> Option<usize> {
        let (slot, generation) = claim_slot(KIND_STREAM, now)?;
        self.slot = slot;
        self.generation = generation;
        Some(usize::from(slot) - 1)
    }

    fn find_class(&self) -> usize {
        match self.options & OPTION_CLASS {
            0 => find_class(DEFAULT_STREAM_BYTES).unwrap_or(0),
            class => usize::from(class) - 1,
        }
    }
}

impl Default for Stream {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        if let Some(index) = self.find() {
            release_slot(index);
        }
    }
}

fn take_message<'a>(ui: &mut Ui, index: usize, slot: &mut Slot) -> Option<Result<Payload<'a>, NetError>> {
    let at = slot.read_pos;
    let ready = if slot.payload.holds() == HOLDS_ERROR_BODY {
        0
    } else {
        slot.payload.len() - at
    };
    if ready >= MESSAGE_PREFIX_BYTES {
        let prefix = slot
            .payload
            .read_bytes(slot.block, at, MESSAGE_PREFIX_BYTES, false)
            .bytes;
        #[expect(clippy::indexing_slicing, reason = "read_bytes returns MESSAGE_PREFIX_BYTES bytes")]
        let len = u32::from_le_bytes([prefix[0], prefix[1], prefix[2], prefix[3]]);
        if len > calculate_class_size(usize::from(slot.class)) - MESSAGE_PREFIX_BYTES {
            cancel_op(slot);
            end_locally(slot, TRANSPORT_ERR_OVERSIZED);
            slot.marks |= MARK_TAKEN;
            write_slot(index, *slot);
            return Some(Err(NetError::Transport(TransportError::Oversized)));
        }
        if len <= ready - MESSAGE_PREFIX_BYTES {
            slot.read_pos = at + MESSAGE_PREFIX_BYTES + len;
            mark_for_slot_pass(slot, MARK_DRAINING);
            write_slot(index, *slot);
            let message = slot
                .payload
                .read_bytes(slot.block, at + MESSAGE_PREFIX_BYTES, len, false);
            let is_utf8 = core::str::from_utf8(message.bytes).is_ok();
            return Some(Ok(Payload { is_utf8, ..message }));
        }
    }
    slot.marks &= !MARK_DRAINING;
    if slot.state == STATE_ENDED {
        if slot.marks & MARK_TAKEN != 0 {
            write_slot(index, *slot);
            return None;
        }
        slot.marks |= MARK_TAKEN;
        if ready > 0 && slot.outcome == CQE_OUTCOME_OK {
            slot.outcome = CQE_OUTCOME_TRANSPORT_ERROR;
            slot.error_code = TRANSPORT_ERR_RESET_OR_TRUNCATED;
        }
        write_slot(index, *slot);
        return read_error(slot).map(Err);
    }
    read_more(ui, index, slot);
    write_slot(index, *slot);
    None
}

// Queues the next `OP_STREAM_READ` into the tail of `slot.block`, or asks the slot pass to shift the rest of a full block
fn read_more(ui: &mut Ui, index: usize, slot: &mut Slot) {
    if slot.handle == 0 || slot.user_data != 0 || slot.marks & MARK_CANCEL_PENDING != 0 {
        return;
    }
    let held = slot.payload.len();
    let room = calculate_class_size(usize::from(slot.class)) - held;
    if room == 0 {
        mark_for_slot_pass(slot, MARK_NEEDS_COMPACT);
        request_next_frame(ui);
        return;
    }
    match check_room(index, 1, 0) {
        Room::Ready => {}
        Room::NextFrame => {
            request_next_frame(ui);
            return;
        }
        Room::AfterCompletion => return,
    }
    let sqe = Sqe {
        op: OP_STREAM_READ,
        handle: slot.handle,
        recv_offset: slot.block + held,
        recv_len: room.min(MAX_STREAM_CHUNK_BYTES),
        ..Sqe::default()
    };
    submit_op(index, slot, sqe, 0, read_frame_us());
}

fn wait_for_room(index: usize, slot: &mut Slot, hash: u64) {
    clear_stream(slot);
    slot.state = STATE_WAITING;
    slot.hash = hash;
    write_slot(index, *slot);
}

fn end_locally(slot: &mut Slot, code: u32) {
    clear_stream(slot);
    slot.state = STATE_ENDED;
    slot.outcome = CQE_OUTCOME_TRANSPORT_ERROR;
    slot.error_code = code;
}

fn clear_stream(slot: &mut Slot) {
    slot.payload.clear_payload();
    slot.read_pos = 0;
    slot.outcome = CQE_OUTCOME_OK;
    slot.marks &= MARK_CANCEL_PENDING;
}
