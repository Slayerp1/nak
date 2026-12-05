//! Imperative [`Action`] handle that sends state-changing requests and delivers each completion once.

use nak_abi::queue::{CQE_OUTCOME_OK, OP_ACTION, SQE_QUIC_ONLY, Sqe};
use nak_abi::wire::{MAX_SQE_RECV_LEN, TRANSPORT_ERR_INVALID_ARG, TRANSPORT_ERR_OUT_OF_MEMORY};
use nak_ui::ButtonState;

use super::blocks::{calculate_class_size, find_class, fits_class};
use super::payload::{NetError, Payload, TransportError};
use super::payload_state::{HOLDS_DATA, HOLDS_ERROR_BODY};
use super::request::{IntoRequest, Request};
use super::slots::{
    KIND_ACTION, MARK_CANCEL_PENDING, MARK_TAKEN, MAX_FRAME_SEND_BYTES, OPTION_CLASS,
    OPTION_NO_BLOCK, OPTION_NO_SLOT, OPTION_NO_SLOT_TAKEN, Room, STATE_ENDED, STATE_IDLE,
    STATE_IN_FLIGHT, SUCCESS_US, Slot, cancel_op, check_room, claim_slot, defer_block,
    fail_with_transport, find_slot, has_deferred_blocks, move_block, read_error, read_frame_us,
    read_payload, read_slot, release_slot, request_next_frame, submit_op, write_slot,
};
use crate::{SinkKey, Ui, find_address};

const DEFAULT_ACTION_BYTES: u32 = 32 * 1024;
const BUSY_AFTER_US: u64 = 150_000;

/// State-changing request handle stored in the `App` state of `nak_main!`. Each `Action` keeps at most one request in
/// flight, so a field that saves while the user types keeps a dirty flag for the latest value in `App`, polls
/// [`Action::take_completed`] ahead of [`Action::send`], and clears the dirty flag once `send` returns `true`.
///
/// Outgoing `path + meta + body` bytes across one frame fit up to `16 MiB` minus `4096` bytes (reserved so `navigate`
/// can always fit in the same frame). Cancelling an `Action` after submission leaves whether it ran on the server
/// unknown until the app reads server state again.
pub struct Action {
    slot: u16,
    options: u16,
    generation: u32,
}

impl Action {
    /// Creates an idle `Action` (all zero bytes, so `App` stays in `.bss`) that claims its slot on the first
    /// [`Action::send`] or [`Action::send_borrowed`].
    pub const fn new() -> Self {
        Self {
            slot: 0,
            options: 0,
            generation: 0,
        }
    }

    /// Copies `body` into the Frame Arena and queues `request`. Returns `false` when deferred because an earlier
    /// request on this handle is still in flight, 128 instance ops or 32 MiB of open request bytes are already out,
    /// the frame's 254 call slots or byte budget are full, or freed heap blocks await the next frame. Keep the pending
    /// state in `App` and call `send` again on a later frame when `false` is returned. Read the previous call's result
    /// with [`Action::take_completed`] ahead of the next `send`, which replaces it.
    #[must_use]
    pub fn send<'a>(&mut self, ui: &mut Ui, request: impl IntoRequest<'a>, body: &[u8]) -> bool {
        self.send_with(ui, request.into_request(), body, true)
    }

    /// Queues `request` reading `body` directly in place from static or persistent-heap memory without copying into
    /// the Frame Arena, with the same return and deferral behavior as [`Action::send`].
    #[must_use]
    pub fn send_borrowed<'a>(
        &mut self,
        ui: &mut Ui,
        request: impl IntoRequest<'a>,
        body: &'static [u8],
    ) -> bool {
        self.send_with(ui, request.into_request(), body, false)
    }

    /// Sets the receive buffer size up to 16 MiB (default 32 KiB), or `0` to send without a receive buffer when the
    /// response body is ignored (`Action` does not automatically resend on `Oversized`).
    pub fn reserve(&mut self, bytes: u32) {
        self.options &= !(OPTION_CLASS | OPTION_NO_BLOCK);
        self.options |= match find_class(bytes.min(MAX_SQE_RECV_LEN)) {
            _ if bytes == 0 => OPTION_NO_BLOCK,
            Some(class) => class as u16 + 1,
            None => 0,
        };
    }

    /// Returns `true` while a request is in flight or its cancel after [`Action::reset`] waits for the next frame, which
    /// is when [`Action::send`] returns `false` for an earlier request on this handle.
    pub fn is_pending(&self) -> bool {
        self.find().is_some_and(|index| {
            let slot = read_slot(index);
            slot.state == STATE_IN_FLIGHT || slot.marks & MARK_CANCEL_PENDING != 0
        })
    }

    /// Returns `Some(Ok(payload))` or `Some(Err(error))` once after a request finishes, then `None` until another
    /// request finishes. An `Ok` payload slice stays valid through the end of the current `render` frame and its heap
    /// buffer returns to the pool at the start of the next frame, so calling `take_completed` and `send` in one frame
    /// holds a second buffer for that frame. When all 256 handle slots are taken, a new handle takes the slot of an idle
    /// `Action` or of one whose result was taken first, and the slot of an `Action` whose `Ok` result waits untaken only
    /// once 1.5 s passed since it arrived.
    pub fn take_completed(&mut self) -> Option<Result<Payload<'_>, NetError>> {
        if self.options & (OPTION_NO_SLOT | OPTION_NO_SLOT_TAKEN) == OPTION_NO_SLOT {
            self.options |= OPTION_NO_SLOT_TAKEN;
            return Some(Err(NetError::Transport(TransportError::OutOfMemory)));
        }
        let index = self.find()?;
        let mut slot = read_slot(index);
        if slot.state != STATE_ENDED || slot.marks & MARK_TAKEN != 0 {
            return None;
        }
        let taken = slot;
        slot.marks |= MARK_TAKEN;
        if slot.payload.holds() == HOLDS_DATA {
            defer_block(&mut slot);
        }
        write_slot(index, slot);
        match read_error(&taken) {
            Some(error) => Some(Err(error)),
            None => read_payload(&taken, HOLDS_DATA).map(Ok),
        }
    }

    /// Returns the [`NetError`] of the last finished request until the next `send` or [`Action::reset`] (including
    /// [`TransportError::OutOfMemory`] when all 256 handle slots were occupied).
    pub fn error(&self) -> Option<NetError> {
        if self.options & OPTION_NO_SLOT != 0 {
            return Some(NetError::Transport(TransportError::OutOfMemory));
        }
        read_error(&read_slot(self.find()?))
    }

    /// Returns the [`Payload`] sent with the last [`NetError::App`] (such as a form validation refusal message) until
    /// the next `send` or [`Action::reset`].
    pub fn error_body(&self) -> Option<Payload<'_>> {
        let slot = read_slot(self.find()?);
        (slot.state == STATE_ENDED).then(|| read_payload(&slot, HOLDS_ERROR_BODY))?
    }

    /// Computes the [`ButtonState`] for `Ui::button_state` (`Busy` after 150 ms in flight, `Success` for 1.5 s after
    /// an `Ok` response, and `Ready` otherwise) and schedules each timed transition on `ui`.
    pub fn button_state(&self, ui: &mut Ui) -> ButtonState {
        let Some(index) = self.find() else {
            return ButtonState::Ready;
        };
        let slot = read_slot(index);
        let now = read_frame_us();
        if slot.state == STATE_IN_FLIGHT {
            let busy_at = slot.time_us + BUSY_AFTER_US;
            if now >= busy_at {
                return ButtonState::Busy;
            }
            ui.request_redraw_at(busy_at);
        } else if slot.state == STATE_ENDED && slot.outcome == CQE_OUTCOME_OK {
            let ready_at = slot.time_us + SUCCESS_US;
            if now < ready_at {
                ui.request_redraw_at(ready_at);
                return ButtonState::Success;
            }
        }
        ButtonState::Ready
    }

    /// Cancels any in-flight request and clears the previous result and error.
    pub fn reset(&mut self) {
        self.options &= !(OPTION_NO_SLOT | OPTION_NO_SLOT_TAKEN);
        let Some(index) = self.find() else {
            return;
        };
        let mut slot = read_slot(index);
        cancel_op(&mut slot);
        if slot.marks & MARK_CANCEL_PENDING == 0 {
            defer_block(&mut slot);
        }
        slot.state = STATE_IDLE;
        slot.payload.clear_payload();
        slot.marks &= MARK_CANCEL_PENDING;
        write_slot(index, slot);
    }

    /// Returns `true` when the last completed request arrived over the TCP fallback because QUIC could not reach the
    /// server.
    pub fn is_degraded(&self) -> bool {
        self.find()
            .is_some_and(|index| read_slot(index).payload.is_degraded())
    }

    fn find(&self) -> Option<usize> {
        find_slot(self.slot, self.generation)
    }

    fn send_with(&mut self, ui: &mut Ui, request: Request<'_>, body: &[u8], copies: bool) -> bool {
        self.options &= !(OPTION_NO_SLOT | OPTION_NO_SLOT_TAKEN);
        let now = read_frame_us();
        let Some(index) = self.find().or_else(|| self.claim(now)) else {
            self.options |= OPTION_NO_SLOT;
            request_next_frame(ui);
            return true;
        };
        let mut slot = read_slot(index);
        if slot.user_data != 0 {
            return false;
        }
        let sink = ui.sink_mut(SinkKey(()));
        let high = sink.high;
        let written = match request.write(sink) {
            Ok(written) => written,
            Err(error) => {
                fail_send(ui, index, &mut slot, error.code(), now);
                return true;
            }
        };
        let bytes = u64::from(written.path_len + written.meta_len) + body.len() as u64;
        if bytes > u64::from(MAX_FRAME_SEND_BYTES) {
            sink.rewind(high);
            fail_send(ui, index, &mut slot, TRANSPORT_ERR_INVALID_ARG, now);
            return true;
        }
        let room = check_room(index, 1, bytes as u32);
        if room != Room::Ready {
            sink.rewind(high);
            if room == Room::NextFrame {
                request_next_frame(ui);
            }
            return false;
        }
        let send_ptr = if body.is_empty() {
            0
        } else if !copies {
            find_address(body.as_ptr())
        } else if let Some(send_ptr) = sink.push_raw_down(body) {
            send_ptr
        } else {
            sink.rewind(high);
            fail_send(ui, index, &mut slot, TRANSPORT_ERR_OUT_OF_MEMORY, now);
            return true;
        };
        slot.payload.clear_payload();
        if self.options & OPTION_NO_BLOCK != 0 {
            defer_block(&mut slot);
        } else {
            let class = self.find_class();
            let keeps_block = slot.block != 0 && fits_class(usize::from(slot.class), class);
            if !keeps_block && !move_block(&mut slot, class) {
                sink.rewind(high);
                if has_deferred_blocks() {
                    request_next_frame(ui);
                    return false;
                }
                fail_send(ui, index, &mut slot, TRANSPORT_ERR_OUT_OF_MEMORY, now);
                return true;
            }
        }
        let sqe = Sqe {
            op: OP_ACTION,
            flags: request.flags & SQE_QUIC_ONLY,
            timeout_ms: request.timeout_ms,
            path_ptr: written.path_ptr,
            path_len: written.path_len,
            meta_ptr: written.meta_ptr,
            meta_len: written.meta_len,
            send_ptr,
            send_len: body.len() as u32,
            content_type: if body.is_empty() {
                0
            } else {
                request.content_type
            },
            recv_ptr: slot.block,
            recv_len: if slot.block == 0 {
                0
            } else {
                calculate_class_size(usize::from(slot.class))
            },
            ..Sqe::default()
        };
        submit_op(index, &mut slot, sqe, bytes as u32, now);
        slot.marks = 0;
        write_slot(index, slot);
        ui.request_redraw_at(now + BUSY_AFTER_US);
        true
    }

    fn claim(&mut self, now: u64) -> Option<usize> {
        let (slot, generation) = claim_slot(KIND_ACTION, now)?;
        self.slot = slot;
        self.generation = generation;
        Some(usize::from(slot) - 1)
    }

    fn find_class(&self) -> usize {
        match self.options & OPTION_CLASS {
            0 => find_class(DEFAULT_ACTION_BYTES).unwrap_or(0),
            class => usize::from(class) - 1,
        }
    }
}

impl Default for Action {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for Action {
    fn drop(&mut self) {
        if let Some(index) = self.find() {
            release_slot(index);
        }
    }
}

fn fail_send(ui: &mut Ui, index: usize, slot: &mut Slot, code: u32, now: u64) {
    fail_with_transport(slot, code, now);
    slot.payload.clear_payload();
    defer_block(slot);
    write_slot(index, *slot);
    request_next_frame(ui);
}
