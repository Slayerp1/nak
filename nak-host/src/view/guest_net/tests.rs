use nak_abi::queue::{
    CQE_OUTCOME_OK, CQE_OUTCOME_TRANSPORT_ERROR, OP_ACTION, OP_CANCEL, OP_QUERY, Sqe,
};
use nak_abi::wire::{
    TRANSPORT_ERR_BUSY, TRANSPORT_ERR_INVALID_ARG, TRANSPORT_ERR_NO_NETWORK_ORIGIN,
    TRANSPORT_ERR_TOO_MANY_OPS,
};

use super::*;
use crate::net::RemoteAddress;
use crate::net::test_support::{SentCommands, build_recording_client};

const MB: u32 = 1024 * 1024;
const PATH: &[u8] = b"/a";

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
        submit(
            &mut net,
            build_call(OP_QUERY, user_data, 0),
            path,
            meta,
            Vec::new(),
        )
        .unwrap();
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
    submit(
        &mut local,
        build_call(OP_QUERY, 1, 0),
        b"/a b",
        b"",
        Vec::new(),
    )
    .unwrap();
    submit(
        &mut local,
        build_call(OP_QUERY, 2, 64),
        PATH,
        b"",
        Vec::new(),
    )
    .unwrap();
    let codes: Vec<_> = (local.completions().iter())
        .map(|completion| completion.cqe.code)
        .collect();
    assert_eq!(
        codes,
        [TRANSPORT_ERR_INVALID_ARG, TRANSPORT_ERR_NO_NETWORK_ORIGIN]
    );
}

// Catches a 129th open call that goes out, bodies past the send budget of an instance that go out, a `recv` buffer two open
// calls share, a buffer of 0 bytes that counts as an overlap, and an open `user_data` taken twice
#[test]
fn the_table_answers_too_many_ops_and_busy_and_stops_on_an_overlap_or_a_duplicate() {
    let (mut net, _sent) = build_net();
    for user_data in 1..=MAX_IN_FLIGHT_OPS as u64 {
        let sqe = Sqe {
            recv_ptr: user_data as u32,
            ..build_call(OP_QUERY, user_data, 1)
        };
        submit(&mut net, sqe, PATH, b"", Vec::new()).unwrap();
    }
    assert!(net.completions().is_empty());
    let past = MAX_IN_FLIGHT_OPS as u64 + 1;
    submit(
        &mut net,
        build_call(OP_QUERY, past, 1),
        PATH,
        b"",
        Vec::new(),
    )
    .unwrap();
    let completion = net.completions().back().unwrap().cqe;
    assert_eq!(
        (completion.user_data, completion.code),
        (past, TRANSPORT_ERR_TOO_MANY_OPS)
    );

    let (mut net, _sent) = build_net();
    let large = vec![0; 16 * MB as usize];
    let first = Sqe {
        recv_ptr: 0,
        recv_len: 0,
        ..build_call(OP_ACTION, 1, 0)
    };
    submit(&mut net, first, PATH, b"", large.clone()).unwrap();
    submit(
        &mut net,
        Sqe {
            user_data: 2,
            ..first
        },
        PATH,
        b"",
        large,
    )
    .unwrap();
    let completion = net.completions().back().unwrap().cqe;
    assert_eq!(
        (completion.user_data, completion.code),
        (2, TRANSPORT_ERR_BUSY)
    );

    let (mut net, _sent) = build_net();
    submit(&mut net, build_call(OP_QUERY, 1, 64), PATH, b"", Vec::new()).unwrap();
    let inside = Sqe {
        recv_ptr: 1000 + 63,
        ..build_call(OP_QUERY, 2, 64)
    };
    assert_eq!(
        submit(&mut net, inside, PATH, b"", Vec::new()),
        Err(RequestError::OverlappingRecv {
            recv_ptr: 1063,
            recv_len: 64
        })
    );
    let after = Sqe {
        recv_ptr: 1000 + 64,
        ..build_call(OP_QUERY, 3, 64)
    };
    submit(&mut net, after, PATH, b"", Vec::new()).unwrap();
    let empty = Sqe {
        recv_ptr: 0,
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
            recv_ptr: user_data as u32 * 16 * MB,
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
    let written = net.completions_mut().pop_front().unwrap();
    net.return_written(written.body.len() as u64);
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
        recv_ptr: 1000 + 4,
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
    submit_to(
        &mut net,
        build_call(OP_QUERY, 1, 8),
        &mut log,
        Instant::now(),
    )
    .unwrap();
    net.start_waiting();
    let ticket = sent.collect().calls[0].0;
    assert!(net.complete(
        ticket,
        build_answer(4),
        &mut log,
        &mut ConsoleLog::default()
    ));
    assert_eq!(log.rows()[0].outcome, CQE_OUTCOME_OK);
    submit_to(
        &mut net,
        build_call(OP_CANCEL, 1, 0),
        &mut log,
        Instant::now(),
    )
    .unwrap();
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
            recv_ptr: user_data as u32 * 16 * MB,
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
            recv_ptr: user_data as u32 * 8192,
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
    let lines: Vec<&str> = (console.lines().iter())
        .map(|line| line.text.as_str())
        .collect();
    assert_eq!(lines.len(), 1);
    let names = ["/a", "9000", "Query::reserve(9000)"];
    assert!(
        names.iter().all(|name| lines[0].contains(name)),
        "{lines:?}"
    );
}

fn build_net() -> (GuestNet, SentCommands) {
    let (client, sent) = build_recording_client();
    let origin = CallOrigin {
        net: client,
        remote: RemoteAddress::parse("nak://127.0.0.1:9/").unwrap(),
        pin: None,
        slug: String::new(),
    };
    (GuestNet::new(Some(origin)), sent)
}

fn build_call(op: u16, user_data: u64, recv_len: u32) -> Sqe {
    Sqe {
        user_data,
        op,
        path_ptr: 1,
        path_len: PATH.len() as u32,
        recv_ptr: 1000,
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

fn submit(
    net: &mut GuestNet,
    sqe: Sqe,
    path: &[u8],
    meta: &[u8],
    body: Vec<u8>,
) -> Result<(), RequestError> {
    let mut body = body;
    let entry = SqeEntry {
        sqe,
        path,
        meta,
        body: &mut body,
    };
    net.submit(entry, &mut RequestLog::default(), Instant::now())
}

fn submit_to(
    net: &mut GuestNet,
    sqe: Sqe,
    log: &mut RequestLog,
    now: Instant,
) -> Result<(), RequestError> {
    let entry = SqeEntry {
        sqe,
        path: PATH,
        meta: b"",
        body: &mut Vec::new(),
    };
    net.submit(entry, log, now)
}

fn collect_outcomes(net: &GuestNet) -> Vec<u8> {
    (net.completions().iter())
        .map(|completion| completion.cqe.outcome)
        .collect()
}
