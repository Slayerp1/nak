use nak_abi::queue::{CQE_MORE, CQE_OUTCOME_OK, CQE_UTF8};
use nak_abi::wire::{
    CONTENT_UTF8, ERR_VIEW_CLOSED, MAX_STREAM_CHUNK_LEN, OUTCOME_APP_ERROR, OUTCOME_GATEWAY_ERROR,
    OUTCOME_OK, ResponseHeader, TRANSPORT_ERR_BUSY, TRANSPORT_ERR_CONNECT_FAILED,
    TRANSPORT_ERR_RESET_OR_TRUNCATED, TRANSPORT_ERR_TIMEOUT, TRANSPORT_ERR_TOO_MANY_OPS,
    WIRE_OP_QUERY, WIRE_OP_STREAM,
};
use nak_transport::{IDLE_TIMEOUT, KEEP_ALIVE_INTERVAL};

use super::calls::{build_call_job, start_rig};
use super::tcp_peer::ClientRig;
use super::*;
use crate::net::CallRequest;

const OPEN_TIMEOUT: Duration = Duration::from_secs(10);

// Catches a stream that hands on more than a read asks or a chunk without a read, a head that keeps the deadline of the
// open, and an end that goes out ahead of the bytes that wait
#[test]
fn a_tcp_stream_hands_on_what_each_read_asks_and_ends_after_its_last_byte() {
    let started = Instant::now();
    let mut rig = start_rig(vec![build_stream_job(1, 4, started)], started);
    send_head_then(&mut rig, 0, b"abcdefgh");
    rig.now = started + 2 * OPEN_TIMEOUT;
    rig.turn();
    rig.turn();
    assert_eq!(rig.calls.len(), 1);
    read_stream(&mut rig, 1, 4);
    rig.run_until(|rig| rig.calls.len() == 2);
    read_stream(&mut rig, 1, 3);
    rig.run_until(|rig| rig.calls.len() == 3);
    rig.tcp.answer_calls(build_head(0), b"", true);
    read_stream(&mut rig, 1, 10);
    rig.run_until(|rig| rig.calls.len() == 5);
    assert_eq!(
        collect_chunks(&rig),
        [
            (Vec::new(), CQE_MORE | CQE_UTF8),
            (b"abcd".to_vec(), CQE_MORE | CQE_UTF8),
            (b"efg".to_vec(), CQE_MORE | CQE_UTF8),
            (b"h".to_vec(), CQE_MORE | CQE_UTF8),
            (Vec::new(), CQE_UTF8),
        ]
    );
    assert_eq!(rig.calls[4].1.outcome, CQE_OUTCOME_OK);
    assert!(rig.find_origin().jobs.is_empty());
}

// Catches a TCP stream that replenishes credit before the guest reads a chunk (letting the server exceed the stream
// window) or omits credit replenishment on hand-off (stalling the stream on the server)
#[test]
fn a_tcp_stream_returns_its_credit_only_when_a_chunk_goes_to_the_guest() {
    let started = Instant::now();
    let mut rig = start_rig(vec![build_stream_job(1, 64, started)], started);
    let sent = MAX_STREAM_CHUNK_LEN as usize + 88 * 1024;
    rig.run_until(|rig| rig.tcp.held_len() == 1);
    rig.tcp.answer_calls(build_head(0), b"", false);
    rig.run_until(|rig| rig.calls.len() == 1);
    rig.tcp
        .answer_calls(build_head(0), &vec![b'd'; sent], false);
    let window = size_of::<ResponseHeader>() + MAX_STREAM_CHUNK_LEN as usize;
    rig.run_until(|rig| rig.find_job(1).rx_bytes == window);
    rig.turn();
    rig.turn();
    assert_eq!(rig.find_job(1).rx_bytes, window);
    assert_eq!(rig.tcp.count_queued_bytes(), 88 * 1024);
    assert_eq!(rig.calls.len(), 1);
    read_stream(&mut rig, 1, 64 * 1024);
    rig.run_until(|rig| rig.tcp.count_queued_bytes() == 24 * 1024);
    assert_eq!(rig.calls.len(), 2);
    assert_eq!(rig.calls[1].1.body.len(), 64 * 1024);
}

// Catches a chunk of text that splits a code point, a read that ends with 0 bytes and `CQE_MORE` while the bytes of an
// incomplete code point wait, and a tail that is lost
#[test]
fn a_chunk_of_text_ends_at_a_whole_code_point_and_its_tail_goes_with_the_next_read() {
    let started = Instant::now();
    let mut rig = start_rig(vec![build_stream_job(1, 64, started)], started);
    send_head_then(&mut rig, CONTENT_UTF8, b"a\xC3");
    read_stream(&mut rig, 1, 64);
    rig.run_until(|rig| rig.calls.len() == 2);
    read_stream(&mut rig, 1, 64);
    rig.turn();
    assert_eq!(rig.calls.len(), 2);
    rig.tcp
        .answer_calls(build_head(CONTENT_UTF8), b"\xA9b", false);
    rig.run_until(|rig| rig.calls.len() == 3);
    assert_eq!(
        collect_chunks(&rig)[1..],
        [
            (b"a".to_vec(), CQE_MORE | CQE_UTF8),
            ("\u{e9}b".as_bytes().to_vec(), CQE_MORE | CQE_UTF8),
        ]
    );
}

// Catches a `Busy` reset past the head that sends the open again, and one that does not end the stream
#[test]
fn a_busy_reset_past_the_head_ends_the_stream_without_a_resend() {
    let started = Instant::now();
    let mut rig = start_rig(vec![build_stream_job(1, 64, started)], started);
    rig.run_until(|rig| rig.tcp.held_len() == 1);
    rig.tcp.answer_calls(build_head(0), b"", false);
    rig.run_until(|rig| rig.calls.len() == 1);
    rig.tcp.reset_held(ERR_BUSY);
    rig.run_until(|rig| rig.calls.len() == 2);
    assert_eq!(rig.calls[1].1.code, TRANSPORT_ERR_RESET_OR_TRUNCATED);
    rig.turn();
    assert_eq!(rig.tcp.held_len(), 0);
    assert!(rig.find_origin().jobs.is_empty());
}

// Catches an open stream that leaves its TCP connection to the idle timeout of a NAT, since its open has a short timeout
#[test]
fn a_tcp_connection_pings_while_a_stream_is_open() {
    let started = Instant::now();
    let mut rig = start_rig(vec![build_stream_job(1, 64, started)], started);
    rig.run_until(|rig| rig.tcp.held_len() == 1);
    rig.tcp.answer_calls(build_head(0), b"", false);
    rig.run_until(|rig| rig.calls.len() == 1);
    let Phase::Live { main, .. } = &mut rig.find_origin().phase else {
        panic!("the origin is live");
    };
    let ping_at = main.tcp_mut().unwrap().mux_mut().poll_timeout().unwrap();
    assert!(ping_at <= rig.now + KEEP_ALIVE_INTERVAL);
}

// Catches a stream past its head that holds a connection past its delegation, so the next call of the origin waits on it
#[test]
fn an_expired_delegation_ends_a_stream_and_the_next_call_races_again() {
    let started = Instant::now();
    let mut rig = start_rig(vec![build_stream_job(1, 64, started)], started);
    rig.run_until(|rig| rig.tcp.held_len() == 1);
    rig.tcp.answer_calls(build_head(0), b"", false);
    rig.run_until(|rig| rig.calls.len() == 1);
    let origin = rig.find_origin();
    let Phase::Live { main, .. } = &mut origin.phase else {
        panic!("the origin is live");
    };
    main.not_after = Some(0);
    origin
        .jobs
        .push(build_call_job(2, WIRE_OP_QUERY, 1, started));
    rig.turn();
    let ended: Vec<_> = (rig.calls.iter())
        .map(|(ticket, result)| (*ticket, result.code))
        .collect();
    assert_eq!(ended, [(1, 0), (1, TRANSPORT_ERR_RESET_OR_TRUNCATED)]);
    let origin = rig.find_origin();
    assert!(matches!(origin.phase, Phase::Racing(_) | Phase::Resolving));
    assert_eq!(origin.jobs.len(), 1);
}

// Catches a stream of a dropped instance that stays open or reports a result
#[test]
fn a_dropped_instance_ends_its_streams_without_a_result() {
    let started = Instant::now();
    let mut rig = start_rig(vec![build_stream_job(1, 64, started)], started);
    rig.run_until(|rig| rig.tcp.held_len() == 1);
    rig.tcp.answer_calls(build_head(0), b"", false);
    rig.run_until(|rig| rig.calls.len() == 1);
    rig.commands
        .send(Command::DropInstance { instance: 1 })
        .unwrap();
    rig.run_until(|rig| rig.tcp.collect_stop_codes() == [ERR_VIEW_CLOSED]);
    assert!(rig.find_origin().jobs.is_empty());
    assert_eq!(rig.calls.len(), 1);
}

// Catches a stream of another key that retires a live connection, goes out on it, or overwrites `Origin::pin`, which ends
// the jobs of every View on the origin with a mismatched key
#[test]
fn a_stream_of_another_key_ends_with_connect_failed_and_leaves_the_connection_and_its_jobs_alone() {
    let started = Instant::now();
    let mut held = build_call_job(1, WIRE_OP_QUERY, 1, started);
    held.pin = Some(build_pin(derive_pubkey(&TEST_KEY)));
    let mut rig = start_rig(vec![held], started);
    rig.run_until(|rig| rig.tcp.held_len() == 1);
    let key: String = (derive_pubkey(&TEST_KEY).iter())
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let port = rig.tcp.address.port();
    let remote = RemoteAddress::parse(&format!("nak://127.0.0.1:{port}/?nak-key={key}")).unwrap();
    let other = build_stream_job(2, 64, started).kind;
    let pin = Some(build_pin(OTHER_KEY));
    rig.net_loop.start_job(2, &remote, pin, other, rig.now);
    rig.run_until(|rig| rig.calls.len() == 1);
    assert_eq!(
        (rig.calls[0].0, rig.calls[0].1.code),
        (2, TRANSPORT_ERR_CONNECT_FAILED)
    );
    assert_eq!(rig.tcp.held_len(), 1);
    assert_eq!(rig.tcp.session_count(), 1);
    assert_eq!(rig.find_origin().pin, None);
    assert!(rig.find_job(1).sent.is_some());
}

// Catches a crowded connection that fails a stream of another key with `TooManyOps`, an error a guest retries, where the
// mismatch of its key stays
#[test]
fn a_stream_of_another_key_on_a_crowded_connection_ends_with_connect_failed() {
    let started = Instant::now();
    let mut held = build_call_job(1, WIRE_OP_QUERY, 1, started);
    held.pin = Some(build_pin(derive_pubkey(&TEST_KEY)));
    let mut jobs = vec![held];
    jobs.extend((2..=113).map(|ticket| build_stream_job(ticket, 64, started)));
    let mut rig = start_rig(jobs, started);
    rig.run_until(|rig| rig.tcp.held_len() == 113);
    let key: String = (derive_pubkey(&TEST_KEY).iter())
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let port = rig.tcp.address.port();
    let remote = RemoteAddress::parse(&format!("nak://127.0.0.1:{port}/?nak-key={key}")).unwrap();
    let other = build_stream_job(200, 64, started).kind;
    rig.net_loop
        .start_job(200, &remote, Some(build_pin(OTHER_KEY)), other, rig.now);
    rig.run_until(|rig| !rig.calls.is_empty());
    let ended: Vec<_> = (rig.calls.iter())
        .map(|(ticket, result)| (*ticket, result.code))
        .collect();
    assert_eq!(ended, [(200, TRANSPORT_ERR_CONNECT_FAILED)]);
}

// Catches a crowded connection past its delegation that fails a waiting stream with `TooManyOps`, where the stream waits
// for the next connection
#[test]
fn a_crowded_connection_past_its_delegation_leaves_a_waiting_stream_waiting() {
    let started = Instant::now();
    let jobs = (1..=112)
        .map(|ticket| build_stream_job(ticket, 64, started))
        .collect();
    let mut rig = start_rig(jobs, started);
    rig.run_until(|rig| rig.tcp.held_len() == 112);
    let origin = rig.find_origin();
    let Phase::Live { main, .. } = &mut origin.phase else {
        panic!("the origin is live");
    };
    main.not_after = Some(0);
    origin.jobs.push(build_stream_job(113, 64, started));
    rig.turn();
    assert!(rig.calls.is_empty());
    assert!(rig.find_job(113).sent.is_none());
}

// Catches an `OK` head of a stream that leaves the `Busy` bucket of its origin where its retry took it, so the streams of
// the Views drain the bucket that their calls share
#[test]
fn an_ok_head_after_a_busy_retry_refills_the_bucket_as_an_answer_does() {
    let busy = ResponseHeader {
        outcome: OUTCOME_GATEWAY_ERROR,
        code: TRANSPORT_ERR_BUSY,
        ..ResponseHeader::default()
    };
    let tokens = [false, true].map(|is_stream| {
        let started = Instant::now();
        let job = if is_stream {
            build_stream_job(1, 64, started)
        } else {
            build_call_job(1, WIRE_OP_QUERY, 1, started)
        };
        let mut rig = start_rig(vec![job], started);
        rig.run_until(|rig| rig.tcp.held_len() == 1);
        rig.tcp.answer_calls(busy, &[], true);
        rig.run_until(|rig| rig.find_job(1).retry_at.is_some());
        rig.now = started + Duration::from_millis(100);
        rig.run_until(|rig| rig.tcp.held_len() == 1);
        rig.tcp.answer_calls(build_head(0), b"", !is_stream);
        rig.run_until(|rig| rig.calls.len() == 1);
        assert_eq!(rig.calls[0].1.outcome, CQE_OUTCOME_OK);
        rig.find_origin().busy_tokens
    });
    assert_eq!(tokens[0], tokens[1]);
}

// Catches streams that take every slot of the connection that the calls and loads of every View on the origin share
#[test]
fn a_connection_that_carries_112_streams_fails_the_next_stream_and_sends_a_query() {
    let started = Instant::now();
    let mut jobs: Vec<Job> = (1..=113)
        .map(|ticket| build_stream_job(ticket, 64, started))
        .collect();
    jobs.push(build_call_job(114, WIRE_OP_QUERY, 1, started));
    let mut rig = start_rig(jobs, started);
    rig.run_until(|rig| rig.tcp.held_len() == 113 && !rig.calls.is_empty());
    assert_eq!(
        (rig.calls[0].0, rig.calls[0].1.code),
        (113, TRANSPORT_ERR_TOO_MANY_OPS)
    );
    assert!(rig.find_job(114).sent.is_some());
    assert_eq!(rig.calls.len(), 1);
}

// Catches an open whose deadline does not end it before its head, and an answer of an open that is not `OK` and waits
// past the deadline
#[test]
fn an_open_ends_with_timeout_at_its_deadline_before_its_head_and_during_an_answer_that_is_not_ok() {
    let error = ResponseHeader {
        outcome: OUTCOME_APP_ERROR,
        code: 409,
        body_len_hint: 10,
        ..ResponseHeader::default()
    };
    for has_head in [false, true] {
        let started = Instant::now();
        let mut rig = start_rig(vec![build_stream_job(1, 64, started)], started);
        rig.run_until(|rig| rig.tcp.held_len() == 1);
        if has_head {
            rig.tcp.answer_calls(error, b"abc", false);
            rig.run_until(|rig| rig.find_job(1).rx_bytes == size_of::<ResponseHeader>() + 3);
        }
        rig.now = started + OPEN_TIMEOUT;
        rig.turn();
        let ended: Vec<_> = (rig.calls.iter())
            .map(|(ticket, result)| (*ticket, result.code))
            .collect();
        assert_eq!(ended, [(1, TRANSPORT_ERR_TIMEOUT)], "{has_head}");
    }
}

// Catches a keep-alive that stays on after the stream that needed it ends or closes
#[test]
fn a_tcp_connection_stops_its_pings_once_its_stream_ends_or_closes() {
    for is_closed in [false, true] {
        let started = Instant::now();
        let mut rig = start_rig(vec![build_stream_job(1, 64, started)], started);
        rig.run_until(|rig| rig.tcp.held_len() == 1);
        rig.tcp.answer_calls(build_head(0), b"", false);
        rig.run_until(|rig| rig.calls.len() == 1);
        if is_closed {
            rig.commands.send(Command::Cancel { ticket: 1 }).unwrap();
        } else {
            rig.tcp.answer_calls(build_head(0), b"", true);
        }
        rig.run_until(|rig| {
            rig.net_loop
                .origins
                .values()
                .all(|origin| origin.jobs.is_empty())
        });
        rig.turn();
        let Phase::Live { main, .. } = &mut rig.find_origin().phase else {
            panic!("the origin is live");
        };
        let next = main.tcp_mut().unwrap().mux_mut().poll_timeout().unwrap();
        assert_eq!(next, rig.now + IDLE_TIMEOUT, "{is_closed}");
    }
}

pub(super) fn build_stream_job(ticket: u64, recv_len: u32, now: Instant) -> Job {
    let request = CallRequest {
        wire_op: WIRE_OP_STREAM,
        flags: 0,
        instance: 1,
        slug: String::new(),
        path: bytes::Bytes::from_static(b"/feed"),
        meta: Vec::new(),
        body: bytes::Bytes::new(),
        content_type: 0,
        recv_len,
        timeout: OPEN_TIMEOUT,
        deadline: now + OPEN_TIMEOUT,
    };
    Job::new(ticket, JobKind::Stream(Box::new(request)), "/", now)
}

pub(super) fn build_head(content_type: u16) -> ResponseHeader {
    ResponseHeader {
        outcome: OUTCOME_OK,
        content_type,
        body_len_hint: u32::MAX,
        ..ResponseHeader::default()
    }
}

// Sends the head of the held stream alone and its bytes after it, and waits for the head and for every byte to reach the
// job, so a test does not depend on whether a head and its bytes arrive in one turn
fn send_head_then(rig: &mut ClientRig, content_type: u16, bytes: &[u8]) {
    rig.run_until(|rig| rig.tcp.held_len() == 1);
    rig.tcp.answer_calls(build_head(content_type), b"", false);
    rig.run_until(|rig| rig.calls.len() == 1);
    rig.tcp.answer_calls(build_head(content_type), bytes, false);
    let len = size_of::<ResponseHeader>() + bytes.len();
    rig.run_until(|rig| rig.find_job(1).rx_bytes == len);
}

fn read_stream(rig: &mut ClientRig, ticket: u64, max_len: u32) {
    rig.commands
        .send(Command::ReadStream { ticket, max_len })
        .unwrap();
    rig.turn();
}

// The bytes of each result and its flags without the mark of TCP
fn collect_chunks(rig: &ClientRig) -> Vec<(Vec<u8>, u16)> {
    (rig.calls.iter())
        .map(|(_, result)| (result.body.clone(), result.flags & (CQE_MORE | CQE_UTF8)))
        .collect()
}
