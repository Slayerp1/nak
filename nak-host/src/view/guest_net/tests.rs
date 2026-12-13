use nak_abi::queue::{
    CQE_DEGRADED, CQE_OUTCOME_APP_ERROR, CQE_OUTCOME_OK, CQE_OUTCOME_TRANSPORT_ERROR, OP_ACTION, OP_CANCEL, OP_QUERY,
    SQE_DROP_ERROR_BODY, SQE_NO_0RTT, SQE_QUIC_ONLY, Sqe,
};
use nak_abi::wire::{
    TRANSPORT_ERR_BUSY, TRANSPORT_ERR_INVALID_ARG, TRANSPORT_ERR_NO_NETWORK_ORIGIN, TRANSPORT_ERR_NOT_FOUND,
    TRANSPORT_ERR_TOO_MANY_OPS,
};

use super::*;
use crate::net::RemoteAddress;
use crate::net::test_support::{SentCommands, SentRead, build_recording_client};
use nak_pack::asset_index::{AssetEntry, encode_asset_index};

const MB: u32 = 1024 * 1024;
const PATH: &[u8] = b"/a";
const LOAD_TICKET: u64 = 77;
const INDEXED_BYTES: [u8; 10] = [7; 10];

// Catches a path the network thread would send with whitespace, a dot segment, an empty segment or bytes that are not
// UTF-8, a path checked only before its fragment, a meta pair the server would refuse or a `nak-` key that passes,
// `NoNetworkOrigin` answered ahead of `InvalidArg`, and a fragment that reaches the wire
#[test]
fn a_call_answers_invalid_arg_for_a_refused_path_or_meta_ahead_of_no_network_origin() {
    let plain_meta = [&3u16.to_le_bytes()[..], &0u16.to_le_bytes(), b"nak"].concat();
    let reserved_meta = [&7u16.to_le_bytes()[..], &0u16.to_le_bytes(), b"nak-key"].concat();
    let refused: [(&[u8], &[u8]); 8] = [
        (b"/\xFF", b""),
        (b"a", b""),
        (b"/a b", b""),
        (b"/./a", b""),
        (b"/a//b", b""),
        (b"/a#x y", b""),
        (PATH, &[1, 0]),
        (PATH, &reserved_meta),
    ];
    let (mut net, sent) = build_net();
    for (index, (path, meta)) in refused.iter().enumerate() {
        let user_data = index as u64 + 1;
        submit(&mut net, build_call(OP_QUERY, user_data, 0), path, meta, Vec::new()).unwrap();
        let completion = net.completions().back().unwrap().cqe;
        assert_eq!(
            (completion.user_data, completion.code),
            (user_data, TRANSPORT_ERR_INVALID_ARG),
            "{path:?} {meta:?}"
        );
    }
    submit(
        &mut net,
        build_call(OP_QUERY, 20, 0),
        b"/a?b=c#top",
        &plain_meta,
        Vec::new(),
    )
    .unwrap();
    net.start_waiting();
    let calls = sent.collect().calls;
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].1.path, "/a?b=c");
    assert_eq!(calls[0].1.instance, net.instance());

    let mut local = GuestNet::new(None);
    submit(&mut local, build_call(OP_QUERY, 1, 0), b"/a b", b"", Vec::new()).unwrap();
    submit(&mut local, build_call(OP_QUERY, 2, 64), PATH, b"", Vec::new()).unwrap();
    let codes: Vec<_> = (local.completions().iter())
        .map(|completion| completion.cqe.code)
        .collect();
    assert_eq!(codes, [TRANSPORT_ERR_INVALID_ARG, TRANSPORT_ERR_NO_NETWORK_ORIGIN]);
}

// Catches a 129th open call that goes out, bodies past the send budget of an instance that go out, a `recv` buffer two open
// calls share, a buffer of 0 bytes that counts as an overlap, and an open `user_data` taken twice
#[test]
fn the_table_answers_too_many_ops_and_busy_and_stops_on_an_overlap_or_a_duplicate() {
    let (mut net, _sent) = build_net();
    for user_data in 1..=MAX_IN_FLIGHT_OPS as u64 {
        let sqe = Sqe {
            recv_offset: user_data as u32,
            ..build_call(OP_QUERY, user_data, 1)
        };
        submit(&mut net, sqe, PATH, b"", Vec::new()).unwrap();
    }
    assert!(net.completions().is_empty());
    let past = MAX_IN_FLIGHT_OPS as u64 + 1;
    submit(&mut net, build_call(OP_QUERY, past, 1), PATH, b"", Vec::new()).unwrap();
    let completion = net.completions().back().unwrap().cqe;
    assert_eq!(
        (completion.user_data, completion.code),
        (past, TRANSPORT_ERR_TOO_MANY_OPS)
    );

    let (mut net, _sent) = build_net();
    let large = vec![0; 16 * MB as usize];
    let first = Sqe {
        recv_offset: 0,
        recv_len: 0,
        ..build_call(OP_ACTION, 1, 0)
    };
    submit(&mut net, first, PATH, b"", large.clone()).unwrap();
    submit(&mut net, Sqe { user_data: 2, ..first }, PATH, b"", large).unwrap();
    let completion = net.completions().back().unwrap().cqe;
    assert_eq!((completion.user_data, completion.code), (2, TRANSPORT_ERR_BUSY));

    let (mut net, _sent) = build_net();
    submit(&mut net, build_call(OP_QUERY, 1, 64), PATH, b"", Vec::new()).unwrap();
    let inside = Sqe {
        recv_offset: 1000 + 63,
        ..build_call(OP_QUERY, 2, 64)
    };
    assert_eq!(
        submit(&mut net, inside, PATH, b"", Vec::new()),
        Err(RequestError::OverlappingRecv {
            recv_offset: 1063,
            recv_len: 64
        })
    );
    let after = Sqe {
        recv_offset: 1000 + 64,
        ..build_call(OP_QUERY, 3, 64)
    };
    submit(&mut net, after, PATH, b"", Vec::new()).unwrap();
    let empty = Sqe {
        recv_offset: 0,
        recv_len: 0,
        ..build_call(OP_ACTION, 4, 0)
    };
    submit(&mut net, empty, PATH, b"", Vec::new()).unwrap();
    assert_eq!(
        submit(&mut net, build_call(OP_QUERY, 3, 0), PATH, b"", Vec::new()),
        Err(RequestError::DuplicateUserData(3))
    );
}

// Catches a cancel that leaves two completions or none for one request, a result that lands after a cancel, a call that
// waits in the FIFO and still reaches the network thread after its cancel, and bytes a cancel leaves counted
#[test]
fn completions_handed_in_by_ticket_in_each_order_against_a_cancel_give_one_cancelled() {
    let cancel = Sqe {
        user_data: 1,
        op: OP_CANCEL,
        ..Sqe::default()
    };
    let (mut net, sent) = build_net();
    submit(&mut net, build_call(OP_QUERY, 1, 64), PATH, b"", Vec::new()).unwrap();
    net.start_waiting();
    let ticket = sent.collect().calls[0].0;
    submit(&mut net, cancel, b"", b"", Vec::new()).unwrap();
    assert_eq!(sent.collect().cancels, [ticket]);
    assert!(!net.complete(
        ticket,
        build_answer(8),
        &mut RequestLog::default(),
        &mut ConsoleLog::default()
    ));
    assert_eq!(collect_outcomes(&net), [CQE_OUTCOME_CANCELLED]);
    assert_eq!(net.held_bytes(), [0, 0]);

    let (mut net, sent) = build_net();
    submit(&mut net, build_call(OP_QUERY, 1, 64), PATH, b"", Vec::new()).unwrap();
    net.start_waiting();
    let ticket = sent.collect().calls[0].0;
    assert!(net.complete(
        ticket,
        build_answer(8),
        &mut RequestLog::default(),
        &mut ConsoleLog::default()
    ));
    submit(&mut net, cancel, b"", b"", Vec::new()).unwrap();
    assert_eq!(collect_outcomes(&net), [CQE_OUTCOME_CANCELLED]);
    assert!(net.completions()[0].body.is_empty());
    assert!(sent.collect().cancels.is_empty());
    assert_eq!(net.held_bytes(), [0, 0]);

    let (mut net, sent) = build_net();
    submit(&mut net, build_call(OP_QUERY, 1, 64), PATH, b"", Vec::new()).unwrap();
    submit(&mut net, cancel, b"", b"", Vec::new()).unwrap();
    net.start_waiting();
    let sent = sent.collect();
    assert!(sent.calls.is_empty() && sent.cancels.is_empty());
    assert_eq!(collect_outcomes(&net), [CQE_OUTCOME_CANCELLED]);
    assert_eq!(net.held_bytes(), [0, 0]);
}

// Catches a head of the FIFO that starts past the 48 MB of an instance, and a head that waits after a completion or the
// return of a job freed its room
#[test]
fn the_fifo_starts_its_head_at_an_admission_a_completion_and_a_return_and_holds_it_past_48_mb() {
    let (mut net, sent) = build_net();
    for user_data in 1..=3 {
        let sqe = Sqe {
            recv_offset: user_data as u32 * 16 * MB,
            ..build_call(OP_QUERY, user_data, 16 * MB)
        };
        submit(&mut net, sqe, PATH, b"", Vec::new()).unwrap();
    }
    net.start_waiting();
    let started: Vec<_> = sent.collect().calls.iter().map(|call| call.0).collect();
    assert_eq!(started.len(), 2);
    assert!(net.complete(
        started[0],
        build_answer(16 * MB as usize),
        &mut RequestLog::default(),
        &mut ConsoleLog::default()
    ));
    assert!(sent.collect().calls.is_empty());
    net.drain_completions(1, drop);
    net.return_written();
    assert!(sent.collect().calls.is_empty());
    net.start_waiting();
    assert_eq!(sent.collect().calls.len(), 1);
    assert!(net.complete(
        started[1],
        build_answer(MB as usize),
        &mut RequestLog::default(),
        &mut ConsoleLog::default()
    ));
    assert_eq!(net.held_bytes()[1], 16 * u64::from(MB) + u64::from(MB));
}

// Catches a cancel that keeps the interval or the `user_data` of its call until a later frame, and a completion whose body
// waits for the guest that lets another call land in its buffer
#[test]
fn a_cancel_frees_the_interval_and_the_user_data_and_a_waiting_body_holds_its_interval() {
    let (mut net, sent) = build_net();
    submit(&mut net, build_call(OP_QUERY, 1, 64), PATH, b"", Vec::new()).unwrap();
    let cancel = Sqe {
        user_data: 1,
        op: OP_CANCEL,
        ..Sqe::default()
    };
    submit(&mut net, cancel, b"", b"", Vec::new()).unwrap();
    submit(&mut net, build_call(OP_QUERY, 1, 64), PATH, b"", Vec::new()).unwrap();
    net.start_waiting();
    let ticket = sent.collect().calls[0].0;
    assert!(net.complete(
        ticket,
        build_answer(8),
        &mut RequestLog::default(),
        &mut ConsoleLog::default()
    ));
    let overlap = Sqe {
        recv_offset: 1000 + 4,
        ..build_call(OP_QUERY, 2, 64)
    };
    assert!(submit(&mut net, overlap, PATH, b"", Vec::new()).is_err());
    net.completions_mut().clear();
    submit(&mut net, overlap, PATH, b"", Vec::new()).unwrap();
}

// Catches cancelling an undelivered completion leaving its `RequestLog` row in `CQE_OUTCOME_OK`
#[test]
fn a_cancel_of_a_waiting_completion_marks_the_row_of_its_call_as_cancelled() {
    let (mut net, sent) = build_net();
    let mut log = RequestLog::default();
    submit_to(&mut net, build_call(OP_QUERY, 1, 8), &mut log, Instant::now()).unwrap();
    net.start_waiting();
    let ticket = sent.collect().calls[0].0;
    assert!(net.complete(ticket, build_answer(4), &mut log, &mut ConsoleLog::default()));
    assert_eq!(log.rows()[0].outcome, CQE_OUTCOME_OK);
    submit_to(&mut net, build_call(OP_CANCEL, 1, 0), &mut log, Instant::now()).unwrap();
    assert_eq!(log.rows()[0].outcome, CQE_OUTCOME_CANCELLED);
}

// Catches FIFO calls counting their timeout from network dispatch and lingering past their submission deadline
#[test]
fn a_call_that_waits_in_the_fifo_ends_with_timeout_at_the_deadline_of_its_submit() {
    let (mut net, _sent) = build_net();
    let mut log = RequestLog::default();
    let submitted = Instant::now();
    submit_to(&mut net, build_call(OP_QUERY, 1, 8), &mut log, submitted).unwrap();
    let deadline = submitted + Duration::from_millis(u64::from(DEFAULT_CALL_TIMEOUT_MS));
    assert_eq!(net.find_waiting_deadline(), Some(deadline));
    assert!(!net.expire_waiting(deadline - Duration::from_millis(1), &mut log));
    assert!(net.expire_waiting(deadline, &mut log));
    let ended = &net.completions()[0].cqe;
    assert_eq!(
        (ended.outcome, ended.code),
        (CQE_OUTCOME_TRANSPORT_ERROR, TRANSPORT_ERR_TIMEOUT)
    );
    assert_eq!(net.held_bytes(), [0, 0]);
    assert_eq!(net.find_waiting_deadline(), None);
}

// Catches an expired FIFO head failing to dispatch unblocked calls behind it until the next frame
#[test]
fn the_call_behind_an_expired_head_of_the_fifo_starts_in_the_same_expiry() {
    let (mut net, sent) = build_net();
    let mut log = RequestLog::default();
    let submitted = Instant::now();
    for user_data in 1..=3 {
        let sqe = Sqe {
            recv_offset: user_data as u32 * 16 * MB,
            ..build_call(OP_QUERY, user_data, 16 * MB)
        };
        submit_to(&mut net, sqe, &mut log, submitted).unwrap();
    }
    let later = submitted + Duration::from_secs(1);
    submit_to(&mut net, build_call(OP_QUERY, 4, 8), &mut log, later).unwrap();
    net.start_waiting();
    assert_eq!(sent.collect().calls.len(), 2);
    let deadline = submitted + Duration::from_millis(u64::from(DEFAULT_CALL_TIMEOUT_MS));
    assert!(net.expire_waiting(deadline, &mut log));
    assert_eq!(sent.collect().calls.len(), 1);
}

// Catches logging a Console hint on unknown-length or `ACTION` `Oversized` errors, or logging more than once per instance
#[test]
fn the_first_oversized_query_of_known_length_writes_one_console_line() {
    let (mut net, sent) = build_net();
    let mut log = RequestLog::default();
    let mut console = ConsoleLog::default();
    let calls = [
        (OP_QUERY, u32::MAX),
        (OP_ACTION, 9000),
        (OP_QUERY, 9000),
        (OP_QUERY, 12_000),
    ];
    for (user_data, (op, hint)) in (1..).zip(calls) {
        let sqe = Sqe {
            recv_offset: user_data as u32 * 8192,
            ..build_call(op, user_data, 4096)
        };
        submit_to(&mut net, sqe, &mut log, Instant::now()).unwrap();
        net.start_waiting();
        let ticket = sent.collect().calls[0].0;
        let oversized = CallResult {
            body_len_hint: hint,
            ..CallResult::fail(TRANSPORT_ERR_OVERSIZED)
        };
        assert!(net.complete(ticket, oversized, &mut log, &mut console));
    }
    let lines: Vec<&str> = (console.lines().iter()).map(|line| line.text.as_str()).collect();
    assert_eq!(lines.len(), 1);
    let names = ["/a", "9000", "Query::set_buffer_bytes(9000)"];
    assert!(names.iter().all(|name| lines[0].contains(name)), "{lines:?}");
}

// Catches an open that waits in the FIFO, a head with `CQE_MORE` that omits its handle or initial bytes, a head that
// counts its bytes in `held_recv`, and an `AppError`, a `NotFound`, a transport error, or an end at the head that keeps a
// stream or its send bytes
#[test]
fn an_open_gives_a_handle_at_its_head_and_any_other_head_a_unary_answer() {
    let (mut net, sent) = build_net();
    submit(&mut net, build_open(1, 100, 64), PATH, b"", vec![5; 3]).unwrap();
    let calls = sent.collect().calls;
    assert_eq!(calls.len(), 1);
    let (ticket, request) = &calls[0];
    assert_eq!((request.wire_op, request.body.len()), (WIRE_OP_STREAM, 3));
    assert_eq!(net.held_bytes(), [5, 0]);
    assert!(net.complete(
        *ticket,
        build_chunk(3, true),
        &mut RequestLog::default(),
        &mut ConsoleLog::default()
    ));
    let head = &net.completions()[0];
    assert_eq!(
        (head.cqe.flags & CQE_MORE, head.cqe.handle, head.cqe.bytes_written),
        (CQE_MORE, 1, 3)
    );
    assert!(head.from_stream && net.holds_ticket(*ticket));
    assert_eq!(net.held_bytes(), [5, 0]);

    let app_error = CallResult {
        outcome: CQE_OUTCOME_APP_ERROR,
        code: 409,
        body: vec![1; 4],
        ..CallResult::default()
    };
    let not_found = CallResult::fail(TRANSPORT_ERR_NOT_FOUND);
    let ended = build_chunk(2, false);
    for (user_data, result) in [(2, app_error), (3, not_found), (4, ended)] {
        let (mut net, sent) = build_net();
        submit(&mut net, build_open(user_data, 100, 64), PATH, b"", Vec::new()).unwrap();
        let ticket = sent.collect().calls[0].0;
        let body_len = result.body.len() as u32;
        assert!(net.complete(ticket, result, &mut RequestLog::default(), &mut ConsoleLog::default()));
        let head = net.completions()[0].cqe;
        assert_eq!(
            (head.flags & CQE_MORE, head.handle, head.bytes_written),
            (0, 0, body_len)
        );
        assert!(!net.holds_ticket(ticket));
        assert_eq!(net.held_bytes(), [0, 0]);
    }
}

// Catches a stream limit that counts the records only or the opens only, a read that skips `MAX_IN_FLIGHT_OPS`, and a
// refused read that ends its stream
#[test]
fn opens_answer_too_many_ops_at_32_streams_and_reads_at_128_ops() {
    let (mut net, sent) = build_net();
    for user_data in 1..=16 {
        let recv_offset = user_data as u32 * 100;
        submit(&mut net, build_open(user_data, recv_offset, 64), PATH, b"", Vec::new()).unwrap();
    }
    for (ticket, _) in sent.collect().calls {
        assert!(net.complete(
            ticket,
            build_chunk(0, true),
            &mut RequestLog::default(),
            &mut ConsoleLog::default()
        ));
    }
    for user_data in 17..=33 {
        let recv_offset = user_data as u32 * 100;
        submit(&mut net, build_open(user_data, recv_offset, 64), PATH, b"", Vec::new()).unwrap();
    }
    let last = net.completions().back().unwrap().cqe;
    assert_eq!((last.user_data, last.code), (33, TRANSPORT_ERR_TOO_MANY_OPS));
    assert_eq!(net.completions().len(), 17);

    let (mut net, sent) = build_net();
    let ticket = open_stream(&mut net, &sent, 1);
    for user_data in 2..=129 {
        let query = Sqe {
            recv_offset: 10_000 + user_data as u32 * 100,
            ..build_call(OP_QUERY, user_data, 64)
        };
        submit(&mut net, query, PATH, b"", Vec::new()).unwrap();
    }
    submit(&mut net, build_read(500, 1, 200, 64), b"", b"", Vec::new()).unwrap();
    let refused = net.completions().back().unwrap().cqe;
    assert_eq!((refused.user_data, refused.code), (500, TRANSPORT_ERR_TOO_MANY_OPS));
    assert_eq!((refused.flags & CQE_MORE, refused.handle), (CQE_MORE, 1));
    assert!(net.holds_ticket(ticket));
}

// Catches a read of an unknown handle that stops the View or omits its completion, and a second read that completes or
// replaces the first
#[test]
fn a_second_read_stops_the_view_and_a_read_of_an_unknown_handle_answers_invalid_arg() {
    let (mut net, sent) = build_net();
    submit(&mut net, build_read(7, 9, 200, 64), b"", b"", Vec::new()).unwrap();
    let unknown = net.completions()[0].cqe;
    assert_eq!((unknown.code, unknown.handle), (TRANSPORT_ERR_INVALID_ARG, 0));
    open_stream(&mut net, &sent, 1);
    submit(&mut net, build_read(2, 1, 200, 64), b"", b"", Vec::new()).unwrap();
    let ticket = sent.collect().reads[0].ticket;
    assert_eq!(
        submit(&mut net, build_read(3, 1, 400, 64), b"", b"", Vec::new()),
        Err(RequestError::SecondRead(1))
    );
    assert_eq!(sent.collect().reads, []);
    assert!(net.complete(
        ticket,
        build_chunk(5, true),
        &mut RequestLog::default(),
        &mut ConsoleLog::default()
    ));
    let chunk = net.completions().back().unwrap().cqe;
    assert_eq!((chunk.user_data, chunk.bytes_written, chunk.handle), (2, 5, 1));
}

// Catches a close that leaves the read out open or completes a paused stream, a close that keeps a waiting chunk with
// its bytes, and a cancel of a read that ends its stream or keeps its demand
#[test]
fn a_close_ends_the_read_out_and_a_cancel_of_a_read_keeps_its_stream() {
    let (mut net, sent) = build_net();
    let ticket = open_stream(&mut net, &sent, 1);
    submit(&mut net, build_read(2, 1, 200, 64), b"", b"", Vec::new()).unwrap();
    submit(&mut net, build_cancel(2, 0), b"", b"", Vec::new()).unwrap();
    let cancelled = net.completions().back().unwrap().cqe;
    assert_eq!(
        (cancelled.outcome, cancelled.flags & CQE_MORE, cancelled.handle),
        (CQE_OUTCOME_CANCELLED, CQE_MORE, 1)
    );
    let sent_now = sent.collect();
    assert_eq!(
        sent_now.reads,
        [SentRead { ticket, max_len: 64 }, SentRead { ticket, max_len: 0 }]
    );
    assert!(sent_now.cancels.is_empty() && net.holds_ticket(ticket));

    submit(&mut net, build_read(3, 1, 200, 64), b"", b"", Vec::new()).unwrap();
    let count = net.completions().len();
    submit(&mut net, build_cancel(0, 1), b"", b"", Vec::new()).unwrap();
    let closed = net.completions().back().unwrap().cqe;
    assert_eq!(
        (closed.user_data, closed.outcome, closed.handle),
        (3, CQE_OUTCOME_CANCELLED, 0)
    );
    assert_eq!(net.completions().len(), count + 1);
    assert_eq!(sent.collect().cancels, [ticket]);
    assert!(!net.holds_ticket(ticket));
    assert_eq!(net.held_bytes(), [0, 0]);

    let (mut net, sent) = build_net();
    let ticket = open_stream(&mut net, &sent, 1);
    let count = net.completions().len();
    submit(&mut net, build_cancel(0, 1), b"", b"", Vec::new()).unwrap();
    assert_eq!(net.completions().len(), count);
    assert_eq!(sent.collect().cancels, [ticket]);

    let (mut net, sent) = build_net();
    let ticket = open_stream(&mut net, &sent, 1);
    submit(&mut net, build_read(2, 1, 200, 64), b"", b"", Vec::new()).unwrap();
    assert!(net.complete(
        ticket,
        build_chunk(6, true),
        &mut RequestLog::default(),
        &mut ConsoleLog::default()
    ));
    submit(&mut net, build_cancel(0, 1), b"", b"", Vec::new()).unwrap();
    let dropped = net.completions().back().unwrap();
    assert_eq!(
        (dropped.cqe.outcome, dropped.cqe.handle, dropped.body.len()),
        (CQE_OUTCOME_CANCELLED, 0, 0)
    );
}

// Catches an end or an error that reaches a paused stream and is lost, a read that waits on the network thread while a
// result waits, and a waiting chunk longer than the next read that overflows its buffer or loses its rest
#[test]
fn a_result_that_reaches_a_paused_stream_waits_for_the_next_read() {
    let (mut net, sent) = build_net();
    let ticket = open_stream(&mut net, &sent, 1);
    let mut text = build_chunk(0, true);
    text.body = "aé".repeat(5).into_bytes();
    text.flags |= CQE_UTF8;
    assert!(net.complete(ticket, text, &mut RequestLog::default(), &mut ConsoleLog::default()));
    assert!(net.complete(
        ticket,
        build_chunk(0, false),
        &mut RequestLog::default(),
        &mut ConsoleLog::default()
    ));
    net.completions_mut().clear();
    let mut taken = Vec::new();
    for (at, recv_len) in [2, 2, 64, 64].into_iter().enumerate() {
        let user_data = at as u64 + 10;
        submit(&mut net, build_read(user_data, 1, 200, recv_len), b"", b"", Vec::new()).unwrap();
        let completion = net.completions_mut().pop_front().unwrap();
        taken.push((completion.body, completion.cqe.flags & (CQE_MORE | CQE_UTF8)));
    }
    let expected: [(&[u8], u16); 3] = [
        (b"a\xC3", CQE_MORE),
        (b"\xA9a", CQE_MORE),
        ("éaéaéaé".as_bytes(), CQE_MORE | CQE_UTF8),
    ];
    for (taken, (body, flags)) in taken.iter().zip(expected) {
        assert_eq!((taken.0.as_slice(), taken.1), (body, flags));
    }
    assert_eq!((taken[3].0.len(), taken[3].1), (0, 0));
    assert!(sent.collect().reads.is_empty());
    assert!(!net.holds_ticket(ticket));
    assert_eq!(net.held_bytes(), [0, 0]);
}

// Catches a cancel by the `user_data` of an open whose head waits that leaves its stream open on the network thread
#[test]
fn a_cancel_of_an_open_whose_head_waits_closes_its_stream() {
    let (mut net, sent) = build_net();
    submit(&mut net, build_open(1, 100, 64), PATH, b"", Vec::new()).unwrap();
    let ticket = sent.collect().calls[0].0;
    let head = build_chunk(0, true);
    assert!(net.complete(ticket, head, &mut RequestLog::default(), &mut ConsoleLog::default()));
    submit(&mut net, build_cancel(1, 0), b"", b"", Vec::new()).unwrap();
    let head = net.completions()[0].cqe;
    assert_eq!(
        (head.outcome, head.handle, head.flags & CQE_MORE),
        (CQE_OUTCOME_CANCELLED, 0, 0)
    );
    assert_eq!(sent.collect().cancels, [ticket]);
    assert!(!net.holds_ticket(ticket));
    assert_eq!(net.held_bytes(), [0, 0]);
}

// Catches a chunk counted in `held_recv`, which `return_written` could not return, and a row of a stream that ends at its
// head, keeps the bytes of its last chunk only, or stays open past its end
#[test]
fn chunks_stay_out_of_held_recv_and_the_row_of_a_stream_sums_its_chunks() {
    let (mut net, sent) = build_net();
    let mut log = RequestLog::default();
    submit_to(&mut net, build_open(1, 100, 64), &mut log, Instant::now()).unwrap();
    let ticket = sent.collect().calls[0].0;
    assert!(net.complete(ticket, build_chunk(4, true), &mut log, &mut ConsoleLog::default()));
    let row = log.rows().back().unwrap();
    assert_eq!(
        (row.op, row.is_streaming, row.bytes, row.elapsed),
        (OP_STREAM_OPEN, true, 4, None)
    );
    net.completions_mut().clear();
    for (user_data, len) in [(2, 10), (3, 20)] {
        submit_to(&mut net, build_read(user_data, 1, 200, 64), &mut log, Instant::now()).unwrap();
        assert!(net.complete(ticket, build_chunk(len, true), &mut log, &mut ConsoleLog::default()));
        net.completions_mut().clear();
    }
    assert_eq!(net.held_bytes(), [2, 0]);
    let row = log.rows().back().unwrap();
    assert_eq!((row.is_streaming, row.bytes), (true, 34));
    submit_to(&mut net, build_read(4, 1, 200, 64), &mut log, Instant::now()).unwrap();
    assert!(net.complete(ticket, build_chunk(0, false), &mut log, &mut ConsoleLog::default()));
    let row = log.rows().back().unwrap();
    assert_eq!((row.is_streaming, row.bytes, row.outcome), (false, 34, CQE_OUTCOME_OK));
    assert!(row.elapsed.is_some());
    assert_eq!(log.rows().len(), 1);
    assert_eq!(net.held_bytes(), [0, 0]);
}

// Catches an answer of an open past one chunk, which 32 opens of a View could hold as 512 MiB outside `held_recv`
#[test]
fn the_answer_of_an_open_is_capped_at_one_chunk_whatever_its_outcome() {
    let (mut net, sent) = build_net();
    submit(&mut net, build_open(1, 100, 2 * MB), PATH, b"", Vec::new()).unwrap();
    let ticket = sent.collect().calls[0].0;
    let app_error = CallResult {
        outcome: CQE_OUTCOME_APP_ERROR,
        code: 409,
        body: vec![1; MAX_STREAM_CHUNK_BYTES as usize + 1],
        ..CallResult::default()
    };
    assert!(net.complete(
        ticket,
        app_error,
        &mut RequestLog::default(),
        &mut ConsoleLog::default()
    ));
    let answer = net.completions()[0].cqe;
    assert_eq!((answer.code, answer.bytes_written), (TRANSPORT_ERR_PROTOCOL_ERROR, 0));
}

// Catches a read that passes while a chunk of its stream waits for the guest, which lets a guest with disjoint buffers
// pile up chunks
#[test]
fn a_read_while_a_chunk_of_its_stream_waits_stops_the_view() {
    let (mut net, sent) = build_net();
    let ticket = open_stream(&mut net, &sent, 1);
    submit(&mut net, build_read(2, 1, 200, 64), b"", b"", Vec::new()).unwrap();
    assert!(net.complete(
        ticket,
        build_chunk(8, true),
        &mut RequestLog::default(),
        &mut ConsoleLog::default()
    ));
    assert_eq!(
        submit(&mut net, build_read(3, 1, 400, 64), b"", b"", Vec::new()),
        Err(RequestError::SecondRead(1))
    );
    net.completions_mut().clear();
    submit(&mut net, build_read(3, 1, 400, 64), b"", b"", Vec::new()).unwrap();
}

// Catches the end of a stream, at its head or at a read, that frees its send bytes and leaves a query waiting in the FIFO
// that now fits
#[test]
fn the_end_of_a_stream_starts_a_query_that_waits_behind_its_send_bytes() {
    for ends_at_head in [true, false] {
        let (mut net, sent) = build_net();
        let first = Sqe {
            recv_offset: 16 * MB,
            ..build_call(OP_QUERY, 1, 16 * MB)
        };
        submit(&mut net, first, PATH, b"", Vec::new()).unwrap();
        net.start_waiting();
        let first_ticket = sent.collect().calls[0].0;
        let answer = build_answer(16 * MB as usize);
        assert!(net.complete(
            first_ticket,
            answer,
            &mut RequestLog::default(),
            &mut ConsoleLog::default()
        ));
        submit(&mut net, build_open(2, 100, 64), PATH, b"", vec![0; 16 * MB as usize]).unwrap();
        let open_ticket = sent.collect().calls[0].0;
        let waiting = Sqe {
            recv_offset: 32 * MB,
            ..build_call(OP_QUERY, 3, 16 * MB)
        };
        submit(&mut net, waiting, PATH, b"", Vec::new()).unwrap();
        net.start_waiting();
        assert!(sent.collect().calls.is_empty());
        let mut log = RequestLog::default();
        let mut console = ConsoleLog::default();
        if ends_at_head {
            assert!(net.complete(open_ticket, build_chunk(0, false), &mut log, &mut console));
        } else {
            assert!(net.complete(open_ticket, build_chunk(0, true), &mut log, &mut console));
            net.completions_mut().clear();
            submit(&mut net, build_read(4, 1, 200, 64), b"", b"", Vec::new()).unwrap();
            assert!(net.complete(open_ticket, build_chunk(0, false), &mut log, &mut console));
        }
        assert_eq!(sent.collect().calls.len(), 1, "{ends_at_head}");
    }
}

// Catches a read that takes the waiting end of its stream and starts the FIFO in the middle of the requests of a frame,
// ahead of a cancel or a fault later in the same list
#[test]
fn a_read_that_takes_the_end_of_its_stream_leaves_the_fifo_to_the_end_of_the_frame() {
    let (mut net, sent) = build_net();
    let first = Sqe {
        recv_offset: 16 * MB,
        ..build_call(OP_QUERY, 1, 16 * MB)
    };
    submit(&mut net, first, PATH, b"", Vec::new()).unwrap();
    net.start_waiting();
    let first_ticket = sent.collect().calls[0].0;
    let mut log = RequestLog::default();
    let mut console = ConsoleLog::default();
    assert!(net.complete(first_ticket, build_answer(16 * MB as usize), &mut log, &mut console));
    submit(&mut net, build_open(2, 100, 64), PATH, b"", vec![0; 16 * MB as usize]).unwrap();
    let open_ticket = sent.collect().calls[0].0;
    assert!(net.complete(open_ticket, build_chunk(0, true), &mut log, &mut console));
    net.completions_mut().clear();
    assert!(net.complete(open_ticket, build_chunk(0, false), &mut log, &mut console));
    let waiting = Sqe {
        recv_offset: 32 * MB,
        ..build_call(OP_QUERY, 3, 16 * MB)
    };
    submit(&mut net, waiting, PATH, b"", Vec::new()).unwrap();
    submit(&mut net, build_read(4, 1, 200, 64), b"", b"", Vec::new()).unwrap();
    assert!(sent.collect().calls.is_empty());
    net.start_waiting();
    assert_eq!(sent.collect().calls.len(), 1);
}

// Catches a read on a handle the guest guessed while the completion of its open waits, which holds an open chunk and a
// read chunk for one stream
#[test]
fn a_read_while_the_head_of_its_stream_waits_stops_the_view() {
    let (mut net, sent) = build_net();
    submit(&mut net, build_open(1, 100, 64), PATH, b"", Vec::new()).unwrap();
    let ticket = sent.collect().calls[0].0;
    let head = build_chunk(8, true);
    assert!(net.complete(ticket, head, &mut RequestLog::default(), &mut ConsoleLog::default()));
    assert_eq!(
        submit(&mut net, build_read(2, 1, 200, 64), b"", b"", Vec::new()),
        Err(RequestError::SecondRead(1))
    );
}

// Catches an open whose send bytes go out past the 48 MiB that the unary answers already hold
#[test]
fn an_open_past_the_bytes_the_view_holds_answers_busy() {
    let (mut net, sent) = build_net();
    for user_data in 1..=3 {
        let query = Sqe {
            recv_offset: user_data as u32 * 16 * MB,
            ..build_call(OP_QUERY, user_data, 16 * MB - 4096)
        };
        submit(&mut net, query, PATH, b"", Vec::new()).unwrap();
    }
    net.start_waiting();
    assert_eq!(sent.collect().calls.len(), 3);
    submit(&mut net, build_open(4, 100, 64), PATH, b"", vec![0; 16 * 1024]).unwrap();
    let answer = net.completions().back().unwrap().cqe;
    assert_eq!((answer.user_data, answer.code), (4, TRANSPORT_ERR_BUSY));
    assert!(sent.collect().calls.is_empty());
}

// Catches a cancel of the last completion of a stream that ended, which writes `Cancelled` over the row of the stream
#[test]
fn a_cancel_of_the_last_read_of_an_ended_stream_keeps_the_row_of_the_stream() {
    let (mut net, sent) = build_net();
    let mut log = RequestLog::default();
    let mut console = ConsoleLog::default();
    submit_to(&mut net, build_open(1, 100, 64), &mut log, Instant::now()).unwrap();
    let ticket = sent.collect().calls[0].0;
    let mut head = build_chunk(0, true);
    head.code = 200;
    assert!(net.complete(ticket, head, &mut log, &mut console));
    net.completions_mut().clear();
    submit_to(&mut net, build_read(2, 1, 200, 64), &mut log, Instant::now()).unwrap();
    let mut end = build_chunk(0, false);
    end.code = 200;
    assert!(net.complete(ticket, end, &mut log, &mut console));
    submit_to(&mut net, build_cancel(2, 0), &mut log, Instant::now()).unwrap();
    let row = log.rows().back().unwrap();
    assert_eq!((row.outcome, row.code, row.is_streaming), (CQE_OUTCOME_OK, 200, false));
}

// Catches a waiting chunk of text that a short read cuts inside a code point
#[test]
fn a_read_of_a_waiting_chunk_of_text_ends_at_a_whole_code_point() {
    let (mut net, sent) = build_net();
    let ticket = open_stream(&mut net, &sent, 1);
    let text = CallResult {
        content_type: CONTENT_UTF8,
        body: "abc\u{e9}".as_bytes().to_vec(),
        ..build_chunk(0, true)
    };
    assert!(net.complete(ticket, text, &mut RequestLog::default(), &mut ConsoleLog::default()));
    let mut lens = Vec::new();
    for (user_data, recv_offset) in [(2, 200), (3, 300)] {
        net.completions_mut().clear();
        submit(&mut net, build_read(user_data, 1, recv_offset, 4), b"", b"", Vec::new()).unwrap();
        let read = net.completions()[0].cqe;
        lens.push((read.bytes_written, read.flags & CQE_UTF8 != 0));
    }
    assert_eq!(lens, [(3, true), (2, true)]);
}

// Catches a read out whose buffer, `user_data` or place in the count of ops the table does not see
#[test]
fn a_read_out_holds_its_buffer_its_user_data_and_a_place_among_the_ops() {
    let (mut net, sent) = build_net();
    open_stream(&mut net, &sent, 1);
    submit(&mut net, build_read(2, 1, 200, 64), b"", b"", Vec::new()).unwrap();
    let overlapping = Sqe {
        recv_offset: 230,
        ..build_call(OP_QUERY, 3, 64)
    };
    assert_eq!(
        submit(&mut net, overlapping, PATH, b"", Vec::new()),
        Err(RequestError::OverlappingRecv {
            recv_offset: 230,
            recv_len: 64
        })
    );
    let duplicate = Sqe {
        recv_offset: 10_000,
        ..build_call(OP_QUERY, 2, 64)
    };
    assert_eq!(
        submit(&mut net, duplicate, PATH, b"", Vec::new()),
        Err(RequestError::DuplicateUserData(2))
    );
    for user_data in 10..=137 {
        let query = Sqe {
            recv_offset: 10_000 + user_data as u32 * 100,
            ..build_call(OP_QUERY, user_data, 64)
        };
        submit(&mut net, query, PATH, b"", Vec::new()).unwrap();
    }
    let codes: Vec<u32> = (net.completions().iter())
        .map(|completion| completion.cqe.code)
        .collect();
    assert_eq!(codes, [TRANSPORT_ERR_TOO_MANY_OPS]);
}

// Catches a cancel of a read that writes `Cancelled` over the open row of its stream, a dropped chunk whose bytes the row
// keeps, and a stop of the guest that leaves the row of a stream open
#[test]
fn the_row_of_a_stream_keeps_its_status_across_a_cancel_of_a_read_and_drops_the_bytes_of_a_dropped_chunk() {
    let (mut net, sent) = build_net();
    let mut log = RequestLog::default();
    let mut console = ConsoleLog::default();
    submit_to(&mut net, build_open(1, 100, 64), &mut log, Instant::now()).unwrap();
    let ticket = sent.collect().calls[0].0;
    let mut head = build_chunk(4, true);
    head.code = 200;
    assert!(net.complete(ticket, head, &mut log, &mut console));
    net.completions_mut().clear();
    submit_to(&mut net, build_read(2, 1, 200, 64), &mut log, Instant::now()).unwrap();
    submit_to(&mut net, build_cancel(2, 0), &mut log, Instant::now()).unwrap();
    let row = log.rows().back().unwrap();
    assert_eq!(
        (row.outcome, row.code, row.is_streaming, row.bytes),
        (CQE_OUTCOME_OK, 200, true, 4)
    );
    submit_to(&mut net, build_read(3, 1, 300, 64), &mut log, Instant::now()).unwrap();
    let mut chunk = build_chunk(10, true);
    chunk.code = 200;
    assert!(net.complete(ticket, chunk.clone(), &mut log, &mut console));
    assert_eq!(log.rows().back().unwrap().bytes, 14);
    submit_to(&mut net, build_cancel(3, 0), &mut log, Instant::now()).unwrap();
    let row = log.rows().back().unwrap();
    assert_eq!(
        (row.outcome, row.code, row.is_streaming, row.bytes),
        (CQE_OUTCOME_OK, 200, true, 4)
    );
    submit_to(&mut net, build_read(4, 1, 400, 64), &mut log, Instant::now()).unwrap();
    assert!(net.complete(ticket, chunk, &mut log, &mut console));
    assert_eq!(log.rows().back().unwrap().bytes, 14);
    submit_to(&mut net, build_cancel(0, 1), &mut log, Instant::now()).unwrap();
    let row = log.rows().back().unwrap();
    assert_eq!(
        (row.outcome, row.is_streaming, row.bytes),
        (CQE_OUTCOME_CANCELLED, false, 4)
    );

    let (mut net, sent) = build_net();
    let mut log = RequestLog::default();
    submit_to(&mut net, build_open(1, 100, 64), &mut log, Instant::now()).unwrap();
    let ticket = sent.collect().calls[0].0;
    assert!(net.complete(ticket, build_chunk(4, true), &mut log, &mut console));
    log.cancel_open_rows();
    let row = log.rows().back().unwrap();
    assert_eq!((row.outcome, row.is_streaming), (CQE_OUTCOME_CANCELLED, false));
    assert!(row.elapsed.is_some());
}

// Catches a first frame whose query of its route does not take the reply that came with the app, a claim that leaves
// as a fresh call, and a reply left running on the network thread by a frame that asks for something else, with a meta,
// with a body or for another route
#[test]
fn the_first_frame_told_of_the_route_claims_its_reply_and_a_frame_without_a_match_stops_it() {
    let (mut net, sent) = build_route_net(false, false);
    let mut console = ConsoleLog::default();
    submit_route_query(&mut net, b"/items#top", b"", Vec::new(), &mut console, true).unwrap();
    net.end_route_frame(&mut console);
    let requests = sent.collect();
    assert_eq!(requests.claims[0].0, LOAD_TICKET);
    assert_eq!(requests.claims[0].1.recv_len, 64);
    assert!(requests.calls.is_empty() && requests.cancels.is_empty());
    assert!(console.lines().is_empty());
    let page = CallResult {
        outcome: CQE_OUTCOME_OK,
        body: b"page".to_vec(),
        ..CallResult::default()
    };
    assert!(net.complete(LOAD_TICKET, page, &mut RequestLog::default(), &mut console));
    assert_eq!(net.completions()[0].body, b"page");

    let meta = [&3u16.to_le_bytes()[..], &0u16.to_le_bytes(), b"nak"].concat();
    let rows = [
        ("a frame without a query", Frame0Query::default()),
        ("a query with a meta", Frame0Query::new(b"/items", &meta, b"")),
        ("a query with a body", Frame0Query::new(b"/items", b"", &[1])),
        ("a query of another route", Frame0Query::new(b"/other#items", b"", b"")),
    ];
    for (name, query) in rows {
        let (mut net, sent) = build_route_net(false, false);
        let mut console = ConsoleLog::default();
        if !query.path.is_empty() {
            let body = query.body.to_vec();
            submit_route_query(&mut net, query.path, query.meta, body, &mut console, true).unwrap();
        }
        net.end_route_frame(&mut console);
        let requests = sent.collect();
        assert_eq!(requests.cancels, [LOAD_TICKET], "{name}");
        assert!(requests.claims.is_empty(), "{name}");
        assert_eq!(console.lines().len(), 1, "{name}");
    }
}

// Catches the frame of an old route that takes the reply of the new one, a plain call of the same frame that turns the
// claim into a second run of the handler, and a claim whose path and receive bytes go past the bytes the calls waiting
// ahead of it leave
#[test]
fn a_stale_frame_keeps_the_reply_for_the_next_one_and_a_claim_behind_a_plain_call_takes_it() {
    let (mut net, sent) = build_route_net(false, false);
    let mut console = ConsoleLog::default();
    submit_route_query(&mut net, b"/items", b"", Vec::new(), &mut console, false).unwrap();
    net.start_waiting();
    assert!(sent.collect().claims.is_empty());
    submit_route_query(&mut net, b"/items", b"", Vec::new(), &mut console, true).unwrap();
    assert_eq!(sent.collect().claims[0].0, LOAD_TICKET);

    let (mut net, sent) = build_route_net(false, false);
    submit_route_query(&mut net, b"/a", b"", Vec::new(), &mut console, true).unwrap();
    submit_route_query(&mut net, b"/items", b"", Vec::new(), &mut console, true).unwrap();
    let requests = sent.collect();
    assert!(requests.cancels.is_empty());
    assert_eq!(requests.claims[0].0, LOAD_TICKET);
    net.start_waiting();
    assert_eq!(sent.collect().calls.len(), 1);

    let (mut net, sent) = build_route_net(false, false);
    for user_data in 1..=3 {
        let recv_len = match user_data {
            3 => MAX_SQE_RECV_BYTES - 72,
            _ => MAX_SQE_RECV_BYTES,
        };
        let sqe = Sqe {
            recv_offset: user_data as u32 * MAX_SQE_RECV_BYTES,
            ..build_call(OP_QUERY, user_data, recv_len)
        };
        submit(&mut net, sqe, b"/a", b"", Vec::new()).unwrap();
    }
    submit_route_query(&mut net, b"/items", b"", Vec::new(), &mut console, true).unwrap();
    let requests = sent.collect();
    assert_eq!(requests.cancels, [LOAD_TICKET]);
    assert!(requests.claims.is_empty());
}

// Catches a result that came before the claim and does not settle the op at once, a stored reply past the buffer of the
// guest that reaches it, and an error body that a guest that drops it receives, or that ends `Oversized` past its buffer
#[test]
fn a_reply_that_came_before_the_frame_settles_its_claim_under_the_limits_of_the_op() {
    let big = CallResult {
        outcome: CQE_OUTCOME_OK,
        body: vec![7; 100],
        ..CallResult::default()
    };
    let refused = CallResult {
        outcome: CQE_OUTCOME_APP_ERROR,
        body: b"no".to_vec(),
        ..CallResult::default()
    };
    let not_found = CallResult {
        outcome: CQE_OUTCOME_APP_ERROR,
        code: 404,
        body: vec![b'n'; 500],
        ..CallResult::default()
    };
    let rows = [
        (big, 0, CQE_OUTCOME_TRANSPORT_ERROR, 0),
        (refused, SQE_DROP_ERROR_BODY, CQE_OUTCOME_APP_ERROR, 0),
        (not_found, SQE_DROP_ERROR_BODY, CQE_OUTCOME_APP_ERROR, 0),
    ];
    for (result, flags, outcome, body_len) in rows {
        let (mut net, sent) = build_route_net(false, false);
        let mut console = ConsoleLog::default();
        assert!(net.complete(LOAD_TICKET, result, &mut RequestLog::default(), &mut console));
        submit_claim(&mut net, flags, &mut console);
        let requests = sent.collect();
        assert!(requests.claims.is_empty() && requests.calls.is_empty() && requests.cancels.is_empty());
        let completion = &net.completions()[0];
        assert_eq!((completion.cqe.outcome, completion.body.len()), (outcome, body_len));
    }
    let completion = {
        let (mut net, _sent) = build_route_net(false, false);
        let mut console = ConsoleLog::default();
        let big = CallResult {
            outcome: CQE_OUTCOME_OK,
            body: vec![7; 100],
            ..CallResult::default()
        };
        net.complete(LOAD_TICKET, big, &mut RequestLog::default(), &mut console);
        submit_claim(&mut net, 0, &mut console);
        net.completions()[0].cqe
    };
    assert_eq!(completion.body_len_hint, 100);
}

// Catches a claim of a reply that came over TCP for an op that runs on QUIC only, or in 0-RTT for an op that refuses it,
// and a claimed reply whose result breaks the flags of the op, where each needs a fresh call of the op
#[test]
fn a_reply_against_the_flags_of_the_op_sends_the_op_as_a_fresh_call() {
    let rows = [("TCP", true, false, SQE_QUIC_ONLY), ("0-RTT", false, true, SQE_NO_0RTT)];
    for (name, was_tcp, sent_early, flags) in rows {
        let (mut net, sent) = build_route_net(was_tcp, sent_early);
        let mut console = ConsoleLog::default();
        submit_claim(&mut net, flags, &mut console);
        net.start_waiting();
        let requests = sent.collect();
        assert_eq!(requests.cancels, [LOAD_TICKET], "{name}");
        assert!(requests.claims.is_empty(), "{name}");
        assert!(
            requests.calls[0].0 != LOAD_TICKET && requests.calls[0].1.flags == flags,
            "{name}"
        );
    }
    let (mut net, sent) = build_route_net(false, false);
    let mut console = ConsoleLog::default();
    submit_claim(&mut net, SQE_QUIC_ONLY, &mut console);
    assert_eq!(sent.collect().claims[0].0, LOAD_TICKET);
    let degraded = CallResult {
        outcome: CQE_OUTCOME_OK,
        flags: CQE_DEGRADED,
        ..CallResult::default()
    };
    assert!(net.complete(LOAD_TICKET, degraded, &mut RequestLog::default(), &mut console));
    assert!(net.completions().is_empty());
    net.start_waiting();
    let calls = sent.collect().calls;
    assert!(calls.len() == 1 && calls[0].0 != LOAD_TICKET);
    assert!(net.holds_ticket(calls[0].0));
}

// Catches a hint that a frame of a stale route writes, and a hint written for each frame that asks for the route
#[test]
fn an_app_without_the_record_gets_one_console_line_when_its_first_told_frame_asks_for_its_route() {
    let (mut net, _sent) = build_net();
    net.hint_route("/items#top");
    let mut console = ConsoleLog::default();
    submit_route_query(&mut net, b"/items", b"", Vec::new(), &mut console, false).unwrap();
    assert!(console.lines().is_empty());
    submit_route_query(&mut net, b"/items", b"", Vec::new(), &mut console, true).unwrap();
    submit_route_query(&mut net, b"/items", b"", Vec::new(), &mut console, true).unwrap();
    assert_eq!(console.lines().len(), 1);
    assert!(console.lines()[0].text.contains("prefetch_route = true"));
}

/// The `OP_QUERY` a first frame sends, none for an empty path.
#[derive(Default)]
struct Frame0Query<'a> {
    path: &'a [u8],
    meta: &'a [u8],
    body: &'a [u8],
}

impl<'a> Frame0Query<'a> {
    fn new(path: &'a [u8], meta: &'a [u8], body: &'a [u8]) -> Self {
        Self { path, meta, body }
    }
}

fn build_route_net(was_tcp: bool, sent_early: bool) -> (GuestNet, SentCommands) {
    let (mut net, sent) = build_net();
    let client = net.origin.as_ref().unwrap().net.clone();
    let payload = RoutePayload::new(LOAD_TICKET, client, sent_early, was_tcp);
    net.keep_route_payload(payload, "/items#top");
    (net, sent)
}

fn submit_claim(net: &mut GuestNet, flags: u16, console: &mut ConsoleLog) {
    let path = b"/items";
    let sqe = Sqe {
        flags,
        path_len: path.len() as u32,
        ..build_call(OP_QUERY, 1, 64)
    };
    let entry = SqeEntry {
        sqe,
        path,
        meta: b"",
        body: &mut Vec::new(),
    };
    let log = &mut RequestLog::default();
    net.submit(entry, log, console, true, Instant::now()).unwrap();
}

// A fresh `user_data` for each call, so the calls of one frame stay apart
fn submit_route_query(
    net: &mut GuestNet,
    path: &[u8],
    meta: &[u8],
    body: Vec<u8>,
    console: &mut ConsoleLog,
    may_claim: bool,
) -> Result<(), RequestError> {
    let user_data = net.ops.len() as u64 + 100;
    let sqe = Sqe {
        path_len: path.len() as u32,
        meta_len: meta.len() as u32,
        send_len: body.len() as u32,
        recv_offset: 1000 + 100 * user_data as u32,
        ..build_call(OP_QUERY, user_data, 64)
    };
    let mut body = body;
    let entry = SqeEntry {
        sqe,
        path,
        meta,
        body: &mut body,
    };
    net.submit(entry, &mut RequestLog::default(), console, may_claim, Instant::now())
}

/// A View whose image signs an index of the file `/a` of `INDEXED_BYTES`, verified or with its query out.
fn build_indexed_net(is_verified: bool) -> (GuestNet, SentCommands) {
    let (mut net, sent) = build_net();
    match is_verified {
        true => net.keep_verified_asset_index(build_verified_index()),
        false => {
            let (_, record) = build_index_record();
            net.fetch_asset_index(record, &mut RequestLog::default(), Instant::now());
            sent.collect();
        }
    }
    (net, sent)
}

fn build_verified_index() -> VerifiedAssetIndex {
    let (index, record) = build_index_record();
    VerifiedAssetIndex::verify(&record, index).unwrap()
}

fn build_index_record() -> (Vec<u8>, AssetIndexRecord) {
    let entry = AssetEntry {
        path: "/a",
        len: INDEXED_BYTES.len() as u64,
        sha256: Sha256::digest(INDEXED_BYTES).into(),
        size: [0; 2],
    };
    let index = encode_asset_index(&[entry]).unwrap();
    let record = AssetIndexRecord {
        tlv_total_bytes: 0,
        index_bytes: index.len() as u32,
        assets_total_bytes: entry.len,
        index_sha256: Sha256::digest(&index).into(),
    };
    (index, record)
}

fn build_net() -> (GuestNet, SentCommands) {
    let (client, sent) = build_recording_client();
    let remote = RemoteAddress::parse("nak://127.0.0.1:9/").unwrap();
    let origin = CallOrigin::remote(client, remote, None, String::new());
    (GuestNet::new(Some(origin)), sent)
}

fn build_call(op: u16, user_data: u64, recv_len: u32) -> Sqe {
    Sqe {
        user_data,
        op,
        path_offset: 1,
        path_len: PATH.len() as u32,
        recv_offset: 1000,
        recv_len,
        ..Sqe::default()
    }
}

fn build_answer(len: usize) -> CallResult {
    CallResult {
        outcome: CQE_OUTCOME_OK,
        body: vec![7; len],
        body_len_hint: len as u32,
        ..CallResult::default()
    }
}

// Catches a stream of an indexed file that hands the guest bytes past the length of the entry, that goes on after its
// failing chunk, and a head that announces another length and opens a stream
#[test]
fn a_stream_of_an_indexed_file_ends_with_integrity_at_the_first_byte_past_its_length() {
    let (mut net, sent) = build_indexed_net(true);
    let ticket = open_stream(&mut net, &sent, 1);
    submit(&mut net, build_read(2, 1, 200, 64), b"", b"", Vec::new()).unwrap();
    sent.collect();
    let log = &mut RequestLog::default();
    let console = &mut ConsoleLog::default();
    let past_len = build_chunk(INDEXED_BYTES.len() + 1, true);
    assert!(net.complete(ticket, past_len, log, console));
    assert_eq!(sent.collect_cancels(), [ticket]);
    let end = net.completions().back().unwrap().cqe;
    assert_eq!(
        (end.outcome, end.code, end.handle, end.flags & CQE_MORE),
        (CQE_OUTCOME_TRANSPORT_ERROR, TRANSPORT_ERR_INTEGRITY, 0, 0)
    );
    assert_eq!(net.count_stream_records(), 0);
    assert!(!net.complete(ticket, build_chunk(1, true), log, console));

    let (mut net, sent) = build_indexed_net(true);
    submit(&mut net, build_open(1, 100, 64), PATH, b"", Vec::new()).unwrap();
    let ticket = sent.collect().calls[0].0;
    let other_len = CallResult {
        body_len_hint: INDEXED_BYTES.len() as u32 + 1,
        ..build_chunk(2, true)
    };
    assert!(net.complete(ticket, other_len, log, console));
    assert_eq!(sent.collect_cancels(), [ticket]);
    let head = net.completions()[0].cqe;
    assert_eq!((head.code, head.handle), (TRANSPORT_ERR_INTEGRITY, 0));
    assert_eq!(net.count_stream_records(), 0);
}

// Catches an error of a call held behind the index, which carries no bytes of a file to check, and the result of a call
// the guest cancelled or of a route reply that the first frame left, which stay held until the index arrives
#[test]
fn only_answers_with_bytes_wait_for_the_index_and_a_dropped_call_leaves_none_behind() {
    let log = &mut RequestLog::default();
    let console = &mut ConsoleLog::default();
    let (mut net, sent) = build_indexed_net(false);
    submit(&mut net, build_call(OP_QUERY, 1, 64), PATH, b"", Vec::new()).unwrap();
    let second = Sqe {
        recv_offset: 2000,
        ..build_call(OP_QUERY, 2, 64)
    };
    submit(&mut net, second, PATH, b"", Vec::new()).unwrap();
    net.start_waiting();
    let tickets: Vec<u64> = sent.collect().calls.iter().map(|(ticket, _)| *ticket).collect();
    assert!(net.complete(tickets[0], CallResult::fail(TRANSPORT_ERR_NOT_FOUND), log, console));
    assert_eq!(collect_outcomes(&net), [CQE_OUTCOME_TRANSPORT_ERROR]);
    assert!(net.complete(tickets[1], build_answer(INDEXED_BYTES.len()), log, console));
    assert_eq!((net.completions().len(), net.count_held_results()), (1, 1));
    submit(&mut net, build_cancel(2, 0), b"", b"", Vec::new()).unwrap();
    assert_eq!(net.count_held_results(), 0);

    let (mut net, _sent) = build_indexed_net(false);
    let client = net.origin.as_ref().unwrap().net.clone();
    net.keep_route_payload(RoutePayload::new(LOAD_TICKET, client, false, false), "/items");
    assert!(net.complete(LOAD_TICKET, build_answer(4), log, console));
    assert_eq!(net.count_held_results(), 1);
    net.end_route_frame(console);
    assert_eq!(net.count_held_results(), 0);
}

// Catches a picture of the index that asks for more bytes than its entry lists, or that the network thread does not hash
#[test]
fn a_picture_of_the_index_asks_for_the_length_of_its_entry_and_a_digest() {
    let (mut net, sent) = build_indexed_net(true);
    let index = build_verified_index();
    let check = AssetCheck::find(&index, "/a");
    assert!(net.send_picture_fetch("/a?v=2#top", check, Instant::now()).is_some());
    let pictures = sent.collect().pictures;
    let request = &pictures[0].1;
    assert_eq!(
        (request.recv_len, request.takes_digest),
        (INDEXED_BYTES.len() as u32, true)
    );
}

#[test]
fn a_full_log_writes_the_path_of_a_new_call_into_the_string_of_the_row_that_leaves() {
    let mut log = RequestLog::default();
    for index in 0..LOGGED_REQUESTS {
        log.push(OP_QUERY, &format!("/rows/{index:04}"));
    }
    let oldest = log.rows()[0].path.capacity();
    log.push(OP_QUERY, "/new");
    let rows = log.rows();
    assert_eq!((rows.len(), log.older_count()), (LOGGED_REQUESTS, 1));
    let newest = rows.back().expect("the log holds rows");
    assert_eq!(newest.path, "/new");
    assert_eq!(newest.path.capacity(), oldest);
}

fn submit(net: &mut GuestNet, sqe: Sqe, path: &[u8], meta: &[u8], body: Vec<u8>) -> Result<(), RequestError> {
    let mut body = body;
    let entry = SqeEntry {
        sqe,
        path,
        meta,
        body: &mut body,
    };
    net.submit(
        entry,
        &mut RequestLog::default(),
        &mut ConsoleLog::default(),
        true,
        Instant::now(),
    )
}

fn submit_to(net: &mut GuestNet, sqe: Sqe, log: &mut RequestLog, now: Instant) -> Result<(), RequestError> {
    let entry = SqeEntry {
        sqe,
        path: PATH,
        meta: b"",
        body: &mut Vec::new(),
    };
    net.submit(entry, log, &mut ConsoleLog::default(), true, now)
}

fn collect_outcomes(net: &GuestNet) -> Vec<u8> {
    (net.completions().iter())
        .map(|completion| completion.cqe.outcome)
        .collect()
}

fn build_open(user_data: u64, recv_offset: u32, recv_len: u32) -> Sqe {
    Sqe {
        recv_offset,
        ..build_call(OP_STREAM_OPEN, user_data, recv_len)
    }
}

fn build_read(user_data: u64, handle: u32, recv_offset: u32, recv_len: u32) -> Sqe {
    Sqe {
        user_data,
        op: OP_STREAM_READ,
        handle,
        recv_offset,
        recv_len,
        ..Sqe::default()
    }
}

fn build_cancel(user_data: u64, handle: u32) -> Sqe {
    Sqe {
        user_data,
        op: OP_CANCEL,
        handle,
        ..Sqe::default()
    }
}

fn build_chunk(len: usize, has_more: bool) -> CallResult {
    CallResult {
        outcome: CQE_OUTCOME_OK,
        flags: if has_more { CQE_MORE } else { 0 },
        body: vec![7; len],
        body_len_hint: u32::MAX,
        ..CallResult::default()
    }
}

// Opens a stream for `user_data` and hands in an `OK` head without bytes, which the guest takes, as a read needs
fn open_stream(net: &mut GuestNet, sent: &SentCommands, user_data: u64) -> u64 {
    submit(net, build_open(user_data, 100, 64), PATH, b"", Vec::new()).unwrap();
    let ticket = sent.collect().calls[0].0;
    assert!(net.complete(
        ticket,
        build_chunk(0, true),
        &mut RequestLog::default(),
        &mut ConsoleLog::default()
    ));
    net.completions_mut().clear();
    ticket
}
