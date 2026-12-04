//! The network of a trace whose bug lives on the main thread or in the SDK. `GuestNet` sends its commands into a
//! recording client, and the trace answers each ticket with the `CallResult` the network thread would hand back.

use crate::net::test_support::{SentCommands, SentRequests, build_recording_client};
use crate::net::{CallResult, RemoteAddress};
use crate::view::CallOrigin;
use nak_abi::queue::{CQE_MORE, CQE_OUTCOME_OK};
use nak_abi::wire::CONTENT_UTF8;

pub(super) struct BoundaryNet {
    origin: CallOrigin,
    sent: SentCommands,
}

impl BoundaryNet {
    pub(super) fn new() -> Self {
        let (net, sent) = build_recording_client();
        let origin = CallOrigin {
            net,
            remote: RemoteAddress::parse("nak://127.0.0.1:9/").unwrap(),
            pin: None,
            slug: String::from("app"),
        };
        Self { origin, sent }
    }

    pub(super) fn origin(&self) -> CallOrigin {
        self.origin.clone()
    }

    pub(super) fn take_sent(&self) -> SentRequests {
        self.sent.collect()
    }

    pub(super) fn take_call_tickets(&self) -> Vec<u64> {
        self.take_sent()
            .calls
            .into_iter()
            .map(|(ticket, _)| ticket)
            .collect()
    }
}

pub(super) fn answer_text(body: &[u8], flags: u16) -> CallResult {
    CallResult {
        outcome: CQE_OUTCOME_OK,
        content_type: CONTENT_UTF8,
        body_len_hint: body.len() as u32,
        flags,
        body: body.to_vec(),
        ..CallResult::default()
    }
}

pub(super) fn stream_head() -> CallResult {
    CallResult {
        outcome: CQE_OUTCOME_OK,
        flags: CQE_MORE,
        body_len_hint: u32::MAX,
        ..CallResult::default()
    }
}

pub(super) fn stream_chunk(body: &[u8], is_more: bool) -> CallResult {
    CallResult {
        outcome: CQE_OUTCOME_OK,
        flags: if is_more { CQE_MORE } else { 0 },
        body: body.to_vec(),
        ..CallResult::default()
    }
}
