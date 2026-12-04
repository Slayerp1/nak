//! The properties of `SimWorld` that hold after every step. Each one reads only what an app or the network sees, the
//! state of a handle, the completions of a guest and the frames it hands out, so a later commit that rewrites the code
//! under them keeps the same checks.

use nak_abi::frame::FRAME_OUTPUT_REQUEST_REDRAW;
use nak_sdk::net::{Action, Payload, Query};

use super::guest::FrameOutput;
use crate::view::GuestNet;

const MAX_HELD_BYTES: u64 = 48 * 1024 * 1024;
const MAX_VIEW_BYTES: u64 = 80 * 1024 * 1024;

pub(super) const HELD_PAST_BUDGET: &str = "GuestNet holds more bytes than its budget";
pub(super) const VIEW_PAST_CEILING: &str = "GuestNet holds more than the 80 MiB of a View";
pub(super) const TEXT_OF_OTHER_BYTES: &str = "a Payload gave text that its bytes do not hold";
pub(super) const ANSWER_CHANGED_ALONE: &str =
    "a handle changed its answer without a completion that carries one";
pub(super) const REFUSED_WHILE_IDLE: &str = "an Action refused a send while is_pending was false";
pub(super) const WORK_WITHOUT_WAKE: &str = "a guest with work for the next frame asked no wake";
pub(super) const UNREAD_RESULT_RECLAIMED: &str = "an unread Action result was reclaimed";
pub(super) const RAISED_STREAM_STAYED_SHUT: &str =
    "a Stream raised by reserve after Oversized did not open again";
pub(super) const CANCEL_BY_TIMING: &str = "a cancelled read kept or dropped its result by timing";
pub(super) const STREAM_OPEN_REFUSED: &str = "an honest Stream::open was refused with TooManyOps";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct HeldAnswer {
    pub(super) bytes: Option<Vec<u8>>,
    pub(super) is_degraded: bool,
}

impl HeldAnswer {
    pub(super) fn read(query: &Query) -> Self {
        let bytes = query.data().map(|payload| {
            check_text(&payload);
            payload.bytes().to_vec()
        });
        Self {
            bytes,
            is_degraded: query.is_degraded(),
        }
    }
}

#[track_caller]
pub(super) fn check_text(payload: &Payload<'_>) {
    if let Some(text) = payload.text() {
        assert!(
            core::str::from_utf8(payload.bytes()) == Ok(text),
            "{TEXT_OF_OTHER_BYTES}, bytes {:?}",
            payload.bytes()
        );
    }
}

pub(super) fn check_held_answer(before: &HeldAnswer, after: &HeldAnswer, has_landed_answer: bool) {
    assert!(
        has_landed_answer || before == after,
        "{ANSWER_CHANGED_ALONE}, {before:?} then {after:?}"
    );
}

pub(super) fn check_held_bytes(net: &GuestNet) {
    let [held_send, held_recv] = net.held_bytes();
    assert!(
        held_send + held_recv <= MAX_HELD_BYTES,
        "{HELD_PAST_BUDGET}, {held_send} + {held_recv}"
    );
    let stream_bytes = net.count_stream_bytes();
    assert!(
        held_send + held_recv + stream_bytes <= MAX_VIEW_BYTES,
        "{VIEW_PAST_CEILING}, {held_send} + {held_recv} + {stream_bytes}"
    );
}

pub(super) fn check_send_refusal(action: &Action, was_pending: bool, has_sent: bool) {
    assert!(
        has_sent || was_pending || action.is_pending(),
        "{REFUSED_WHILE_IDLE}"
    );
}

pub(super) fn check_wake(output: &FrameOutput) {
    let asks_redraw = output.output_flags & FRAME_OUTPUT_REQUEST_REDRAW != 0;
    assert!(
        asks_redraw && output.wake_at_us != 0,
        "{WORK_WITHOUT_WAKE}, {output:?}"
    );
}
