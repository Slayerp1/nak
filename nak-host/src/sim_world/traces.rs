//! The scripted regression traces of the guest half, one per bug class of the whole review of `13-4`. Each trace runs
//! the real SDK or `GuestNet` and checks a property of `oracles`. A trace whose bug is still open expects the panic of
//! its property, and the commit that fixes the bug takes that expectation away.

use std::time::{Duration, Instant};

use nak_abi::queue::{
    CQE_DEGRADED, CQE_MORE, CQE_UTF8, MAX_OPEN_STREAMS, OP_CANCEL, OP_QUERY, OP_STREAM_OPEN, OP_STREAM_READ, Sqe,
};
use nak_abi::wire::{TRANSPORT_ERR_RESET_OR_TRUNCATED, TRANSPORT_ERR_TIMEOUT};
use nak_sdk::net::{Action, NetError, Query, Stream, TransportError};

use super::boundary::{BoundaryNet, answer_text, stream_chunk, stream_head};
use super::guest::{RawGuest, SdkGuest};
use super::lock_sdk_statics;
use super::oracles::{
    CANCEL_BY_TIMING, HeldAnswer, RAISED_STREAM_STAYED_SHUT, STREAM_OPEN_REFUSED, UNREAD_RESULT_RECLAIMED,
    check_held_answer, check_held_bytes, check_send_refusal, check_wake,
};
use crate::net::CallResult;
use crate::view::RoutePayload;

const PATH: &[u8] = b"/feed";
const READ_BYTES: u32 = 4096;
const OPEN_RECV_AT: u32 = 0x1000;
const READ_RECV_AT: u32 = 0x2000;
const FRAME_US: u64 = 16_000;
const SLOT_COUNT: usize = 256;

#[rustfmt::skip]
#[derive(Clone, Debug, PartialEq, Eq)]
struct SeenCompletion {
    user_data : u64,
    outcome   : u8,
    code      : u32,
    is_more   : bool,
    body      : Vec<u8>,
}

// L2. Catches a read cancelled by its `user_data` that drops a result waiting in the completion queue, while a result
// that arrives after the cancel waits for the next read. Both orders run for a chunk, a clean end and an end with an error
#[test]
fn a_cancelled_read_hands_the_guest_the_same_results_in_both_orders_of_arrival() {
    let ends = [
        stream_chunk(b"ab", true),
        stream_chunk(b"", false),
        CallResult::fail(TRANSPORT_ERR_RESET_OR_TRUNCATED),
    ];
    for last in ends {
        let chunk_first = run_cancelled_read(true, last.clone());
        let cancel_first = run_cancelled_read(false, last);
        assert_eq!(chunk_first, cancel_first, "{CANCEL_BY_TIMING}");
    }
}

// C8. Catches a refresh of `fetch_swr` that fails over QUIC and clears the degraded mark of the data that came over TCP
// and stays on screen
#[test]
fn a_failed_refresh_of_fetch_swr_keeps_the_answer_and_its_degraded_mark() {
    let _statics = lock_sdk_statics();
    let net = BoundaryNet::new();
    let mut guest = SdkGuest::new(Some(net.origin()));
    let mut query = Query::new();
    let now = Instant::now();
    guest.run_frame(now, FRAME_US, |ui| query.fetch_swr(ui, "/feed"));
    let first = net.take_call_tickets();
    guest.complete_call(first[0], answer_text(b"old", CQE_DEGRADED | CQE_UTF8));
    guest.run_frame(now, 2 * FRAME_US, |ui| query.fetch_swr(ui, "/feed"));
    let shown = HeldAnswer::read(&query);
    assert_eq!(shown.bytes.as_deref(), Some(&b"old"[..]));
    query.invalidate();
    guest.run_frame(now, 3 * FRAME_US, |ui| query.fetch_swr(ui, "/feed"));
    let refresh = net.take_call_tickets();
    guest.complete_call(refresh[0], CallResult::fail(TRANSPORT_ERR_TIMEOUT));
    guest.run_frame(now, 4 * FRAME_US, |ui| query.fetch_swr(ui, "/feed"));
    check_held_answer(&shown, &HeldAnswer::read(&query), false);
}

// C6. Catches `is_pending` reading false while the cancel of `Action::reset` waits for a full list of `Sqe`s and
// `send` refuses
#[test]
fn an_action_that_refuses_a_send_reads_as_pending() {
    let _statics = lock_sdk_statics();
    let net = BoundaryNet::new();
    let mut guest = SdkGuest::new(Some(net.origin()));
    let mut queries: Vec<Query> = (0..127).map(|_| Query::new()).collect();
    let mut action = Action::new();
    let now = Instant::now();
    guest.run_frame(now, FRAME_US, |ui| {
        for (at, query) in queries.iter_mut().enumerate() {
            query.fetch(ui, format_args!("/a/{at}"));
        }
        assert!(action.send(ui, "/save", b""));
    });
    let mut was_pending = true;
    let mut has_sent = true;
    guest.run_frame(now, 2 * FRAME_US, |ui| {
        for (at, query) in queries.iter_mut().enumerate() {
            query.fetch(ui, format_args!("/b/{at}"));
        }
        action.reset();
        was_pending = action.is_pending();
        has_sent = action.send(ui, "/save", b"");
    });
    check_send_refusal(&action, was_pending, has_sent);
}

// C6. Catches a send that waits for room in the next frame and asks a redraw without a wake, which a hidden View does not
// get
#[test]
fn an_action_that_waits_for_the_next_frame_asks_a_wake() {
    let _statics = lock_sdk_statics();
    let net = BoundaryNet::new();
    let mut guest = SdkGuest::new(Some(net.origin()));
    let mut queries: Vec<Query> = (0..127).map(|_| Query::new()).collect();
    let mut action = Action::new();
    let now = Instant::now();
    guest.run_frame(now, FRAME_US, |ui| {
        for (at, query) in queries.iter_mut().enumerate() {
            query.fetch(ui, format_args!("/a/{at}"));
        }
    });
    let mut has_sent = true;
    let output = guest.run_frame(now, 2 * FRAME_US, |ui| {
        for (at, query) in queries.iter_mut().enumerate() {
            query.fetch(ui, format_args!("/b/{at}"));
        }
        has_sent = action.send(ui, "/save", b"");
    });
    assert!(!has_sent && !action.is_pending());
    check_wake(&output);
}

// C7. Catches a new handle that takes the slot of an Ok Action whose result the app has not taken while an idle Action
// holds a slot too
#[test]
fn a_new_handle_takes_an_idle_action_ahead_of_an_untaken_result() {
    let _statics = lock_sdk_statics();
    let net = BoundaryNet::new();
    let mut guest = SdkGuest::new(Some(net.origin()));
    let mut unread = Action::new();
    let mut idle = Action::new();
    let now = Instant::now();
    let mut at_us = FRAME_US;
    guest.run_frame(now, at_us, |ui| assert!(unread.send(ui, "/save", b"")));
    let sent = net.take_call_tickets();
    guest.complete_call(sent[0], answer_text(b"saved", CQE_UTF8));
    at_us += FRAME_US;
    guest.run_frame(now, at_us, |_| {});
    at_us += 500_000;
    guest.run_frame(now, at_us, |ui| {
        assert!(idle.send(ui, "/other", b""));
        idle.reset();
    });
    let mut queries: Vec<Query> = (0..SLOT_COUNT - 2).map(|_| Query::new()).collect();
    for batch in queries.chunks_mut(100) {
        at_us += FRAME_US;
        guest.run_frame(now, at_us, |ui| {
            for (at, query) in batch.iter_mut().enumerate() {
                query.fetch(ui, format_args!("/q/{at}"));
            }
        });
        for ticket in net.take_call_tickets() {
            guest.complete_call(ticket, answer_text(b"x", CQE_UTF8));
        }
    }
    at_us += 2_000_000;
    let mut late = Query::new();
    guest.run_frame(now, at_us, |ui| late.fetch(ui, "/late"));
    let result = unread
        .take_completed()
        .map(|result| result.map(|payload| payload.bytes().to_vec()));
    assert!(
        result == Some(Ok(b"saved".to_vec())),
        "{UNREAD_RESULT_RECLAIMED}, {result:?}"
    );
}

// C10. Catches a stream that ended with `Oversized` and stays ended after `set_buffer_bytes` raised its buffer, which
// the rustdoc of `next_message` promises opens it again
#[test]
fn a_stream_raised_by_set_buffer_bytes_after_oversized_opens_again() {
    let _statics = lock_sdk_statics();
    let net = BoundaryNet::new();
    let mut guest = SdkGuest::new(Some(net.origin()));
    let mut stream = Stream::new();
    let now = Instant::now();
    guest.run_frame(now, FRAME_US, |ui| stream.open(ui, "/feed"));
    let open = net.take_call_tickets();
    guest.complete_call(open[0], stream_head());
    guest.run_frame(now, 2 * FRAME_US, |ui| {
        stream.open(ui, "/feed");
        assert!(stream.next_message(ui).is_none());
    });
    let mut message = 100_000u32.to_le_bytes().to_vec();
    message.extend_from_slice(b"head of a long message");
    guest.complete_call(open[0], stream_chunk(&message, true));
    let mut ended = None;
    guest.run_frame(now, 3 * FRAME_US, |ui| {
        stream.open(ui, "/feed");
        ended = stream.next_message(ui).map(|message| message.map(|_| ()));
    });
    assert_eq!(ended, Some(Err(NetError::Transport(TransportError::Oversized))));
    net.take_sent();
    stream.set_buffer_bytes(256 * 1024);
    guest.run_frame(now, 4 * FRAME_US, |ui| stream.open(ui, "/feed"));
    let opens = net.take_call_tickets();
    assert!(!opens.is_empty(), "{RAISED_STREAM_STAYED_SHUT}");
}

// Catches a `Stream::open` past 32 open streams that the Host answers with `TooManyOps`, where it waits for a stream to
// close and opens then
#[test]
fn a_stream_past_32_open_streams_waits_and_opens_once_one_closes() {
    let _statics = lock_sdk_statics();
    let net = BoundaryNet::new();
    let mut guest = SdkGuest::new(Some(net.origin()));
    let mut streams: Vec<Stream> = (0..=MAX_OPEN_STREAMS).map(|_| Stream::new()).collect();
    let now = Instant::now();
    let open_all = |ui: &mut nak_sdk::Ui, streams: &mut [Stream], first: usize| {
        for (at, stream) in streams.iter_mut().enumerate().skip(first) {
            stream.open(ui, format_args!("/s/{at}"));
        }
    };
    guest.run_frame(now, FRAME_US, |ui| open_all(ui, &mut streams, 0));
    assert_eq!(net.take_call_tickets().len(), MAX_OPEN_STREAMS);
    guest.run_frame(now, 2 * FRAME_US, |ui| open_all(ui, &mut streams, 0));
    let last = &streams[MAX_OPEN_STREAMS];
    assert!(
        last.error().is_none() && last.is_connecting(),
        "{STREAM_OPEN_REFUSED}, {:?}",
        last.error()
    );
    streams[0].close();
    guest.run_frame(now, 3 * FRAME_US, |ui| open_all(ui, &mut streams, 1));
    assert_eq!(net.take_call_tickets().len(), 1);
}

// Catches a route claim whose own send bytes (its path length) push GuestNet past MAX_HELD_BYTES
#[test]
fn a_route_claim_counts_its_send_bytes_against_the_held_budget() {
    let net = BoundaryNet::new();
    let mut guest = RawGuest::new(Some(net.origin()));
    let route = b"/items/11";
    let payload = RoutePayload::new(999, net.origin().net().clone(), false, false);
    guest.net.keep_route_payload(payload, str::from_utf8(route).unwrap());
    let now = Instant::now();
    let half = 24 * 1024 * 1024u32;
    let first = Sqe {
        user_data: 1,
        op: OP_QUERY,
        path_len: 2,
        recv_offset: 0x100,
        recv_len: half,
        ..Sqe::default()
    };
    guest.submit(first, b"/a", &[], Vec::new(), now);
    check_held_bytes(&guest.net);
    let claim = Sqe {
        user_data: 2,
        op: OP_QUERY,
        path_len: route.len() as u32,
        recv_offset: 0x100 + half,
        recv_len: half - 5,
        ..Sqe::default()
    };
    guest.submit(claim, route, &[], Vec::new(), now);
    check_held_bytes(&guest.net);
}

fn run_cancelled_read(chunk_first: bool, last: CallResult) -> Vec<SeenCompletion> {
    let net = BoundaryNet::new();
    let mut guest = RawGuest::new(Some(net.origin()));
    let now = Instant::now();
    let mut seen = Vec::new();
    guest.submit(
        build_raw(1, OP_STREAM_OPEN, 0, OPEN_RECV_AT),
        PATH,
        &[],
        Vec::new(),
        now,
    );
    let ticket = net.take_call_tickets()[0];
    guest.complete_call(ticket, stream_head());
    let head = guest.take_completions();
    let handle = head[0].cqe.handle;
    seen.extend(head.iter().map(see));
    guest.submit(
        build_raw(2, OP_STREAM_READ, handle, READ_RECV_AT),
        &[],
        &[],
        Vec::new(),
        now,
    );
    if chunk_first {
        guest.complete_call(ticket, last.clone());
    }
    guest.submit(build_cancel(2), &[], &[], Vec::new(), now);
    if !chunk_first {
        guest.complete_call(ticket, last);
    }
    seen.extend(guest.take_completions().iter().map(see));
    guest.submit(
        build_raw(3, OP_STREAM_READ, handle, READ_RECV_AT),
        &[],
        &[],
        Vec::new(),
        now + Duration::from_millis(1),
    );
    seen.extend(guest.take_completions().iter().map(see));
    seen
}

fn build_raw(user_data: u64, op: u16, handle: u32, recv_offset: u32) -> Sqe {
    let path_len = if op == OP_STREAM_OPEN { PATH.len() as u32 } else { 0 };
    Sqe {
        user_data,
        op,
        handle,
        path_offset: if path_len == 0 { 0 } else { 1 },
        path_len,
        recv_offset,
        recv_len: READ_BYTES,
        ..Sqe::default()
    }
}

fn build_cancel(user_data: u64) -> Sqe {
    Sqe {
        user_data,
        op: OP_CANCEL,
        ..Sqe::default()
    }
}

fn see(completion: &crate::input_region::Completion) -> SeenCompletion {
    SeenCompletion {
        user_data: completion.cqe.user_data,
        outcome: completion.cqe.outcome,
        code: completion.cqe.code,
        is_more: completion.cqe.flags & CQE_MORE != 0,
        body: completion.body.clone(),
    }
}
