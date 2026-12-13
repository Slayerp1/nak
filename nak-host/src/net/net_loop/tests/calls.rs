use nak_abi::queue::{CQE_OUTCOME_OK, CQE_OUTCOME_TRANSPORT_ERROR, SQE_QUIC_ONLY};
use nak_abi::wire::{
    ERR_VIEW_CLOSED, OUTCOME_GATEWAY_ERROR, OUTCOME_OK, OUTCOME_RETRY_1RTT, ResponseHeader, TRANSPORT_ERR_BUSY,
    TRANSPORT_ERR_CONNECT_FAILED, TRANSPORT_ERR_OVERSIZED, TRANSPORT_ERR_PROTOCOL_ERROR,
    TRANSPORT_ERR_QUIC_UNAVAILABLE, TRANSPORT_ERR_RESET_OR_TRUNCATED, TRANSPORT_ERR_TIMEOUT,
    TRANSPORT_ERR_UPSTREAM_UNAVAILABLE, WIRE_OP_ACTION, WIRE_OP_QUERY,
};
use nak_transport::{IDLE_TIMEOUT, KEEP_ALIVE_INTERVAL};

use super::tcp_peer::ClientRig;
use super::*;
use crate::net::CallRequest;

const CALL_TIMEOUT: Duration = Duration::from_secs(10);
const LONG_TIMEOUT: Duration = Duration::from_secs(60);
const BUSY: ResponseHeader = ResponseHeader {
    outcome: OUTCOME_GATEWAY_ERROR,
    reserved: 0,
    content_type: 0,
    code: TRANSPORT_ERR_BUSY,
    body_len_hint: 0,
};

// Catches a gateway `Busy` that ends a call the server did not run, a call sent again before its wait, a `Busy` reset of an
// `ACTION` that sends it again after its handler ran, and a `Busy` reset of a `QUERY` that ends it
#[test]
fn a_gateway_busy_sends_a_query_and_an_action_again_and_a_busy_reset_ends_only_the_action() {
    let started = Instant::now();
    let jobs = vec![
        build_call_job(1, WIRE_OP_QUERY, 1, started),
        build_call_job(2, WIRE_OP_ACTION, 1, started),
    ];
    let mut rig = start_rig(jobs, started);
    rig.run_until(|rig| rig.tcp.held_len() == 2);
    rig.tcp.answer_calls(BUSY, &[], true);
    rig.run_until(|rig| (rig.net_loop.origins.values()).all(|origin| origin.jobs.iter().all(|job| job.sent.is_none())));
    assert!(rig.calls.is_empty());
    let wait = Duration::from_millis(100);
    rig.now = started + wait - Duration::from_millis(1);
    rig.turn();
    assert_eq!(rig.tcp.held_len(), 0);
    rig.now = started + wait;
    rig.run_until(|rig| rig.tcp.held_len() == 2);
    rig.tcp.reset_held(ERR_BUSY);
    rig.run_until(|rig| rig.calls.len() == 1);
    let (ticket, ended) = &rig.calls[0];
    assert_eq!(
        (*ticket, ended.outcome, ended.code),
        (2, CQE_OUTCOME_TRANSPORT_ERROR, TRANSPORT_ERR_RESET_OR_TRUNCATED)
    );
    assert_eq!(rig.find_job(1).busy_retries, 2);
    rig.now += Duration::from_millis(200);
    rig.run_until(|rig| rig.tcp.held_len() == 1);
    let answer = ResponseHeader {
        outcome: OUTCOME_OK,
        body_len_hint: 3,
        ..ResponseHeader::default()
    };
    rig.tcp.answer_calls(answer, b"abc", true);
    rig.run_until(|rig| rig.calls.len() == 2);
    let (ticket, done) = &rig.calls[1];
    assert_eq!(
        (*ticket, done.outcome, done.body.as_slice()),
        (1, CQE_OUTCOME_OK, &b"abc"[..])
    );
}

// Catches a bucket that stops the retries before its sixteenth `Busy` or after it, a wait past 100, 200 and 400 ms before
// the three retries, a fourth retry, and a retry whose wait passes the deadline of its call
#[test]
fn the_bucket_stops_the_retries_at_16_tokens_and_a_retry_past_the_deadline_fails_with_busy() {
    let now = Instant::now();
    let (results, loads) = mpsc::channel();
    let wake = WakeProxy::default();
    let jobs = (1..=17)
        .map(|ticket| build_call_job(ticket, WIRE_OP_QUERY, 1, now))
        .collect();
    let mut origin = Origin {
        jobs,
        phase: Phase::Resolving,
        pin: None,
        busy_tokens: BUSY_BUCKET_HALVES,
        quic_lost_at: None,
    };
    for _ in 0..16 {
        let index = origin.jobs.iter().position(|job| job.busy_retries == 0).unwrap();
        origin.retry_busy(index, now, &results, &wake, |cap| cap);
    }
    assert!(loads.try_recv().is_err());
    assert_eq!(origin.busy_tokens, BUSY_RETRY_FLOOR_HALVES);
    origin.retry_busy(16, now, &results, &wake, |cap| cap);
    let failed = loads.try_recv().unwrap();
    assert_eq!(failed.ticket, 17);
    assert!(matches!(
        failed.kind,
        NetEventKind::Call(CallResult {
            code: TRANSPORT_ERR_BUSY,
            ..
        })
    ));

    let mut origin = Origin {
        jobs: vec![build_call_job(1, WIRE_OP_QUERY, 1, now)],
        phase: Phase::Resolving,
        pin: None,
        busy_tokens: BUSY_BUCKET_HALVES,
        quic_lost_at: None,
    };
    for (retry, cap_ms) in (1..=MAX_BUSY_RETRIES).zip([100, 200, 400]) {
        origin.retry_busy(0, now, &results, &wake, |cap| cap);
        let job = &origin.jobs[0];
        assert_eq!(job.busy_retries, retry);
        assert_eq!(job.retry_at, Some(now + Duration::from_millis(cap_ms)));
    }
    origin.retry_busy(0, now, &results, &wake, |cap| cap);
    assert!(origin.jobs.is_empty());
    assert_eq!(loads.try_recv().unwrap().ticket, 1);

    let mut origin = Origin {
        jobs: vec![build_call_job(1, WIRE_OP_QUERY, 1, now)],
        phase: Phase::Resolving,
        pin: None,
        busy_tokens: BUSY_BUCKET_HALVES,
        quic_lost_at: None,
    };
    origin.jobs[0].deadline = Some(now + Duration::from_millis(99));
    origin.retry_busy(0, now, &results, &wake, |cap| cap);
    assert!(origin.jobs.is_empty());
    assert_eq!(loads.try_recv().unwrap().ticket, 1);
}

// Catches a call held to the timeout of a load, and a call that ends without the code of its timeout
#[test]
fn a_call_ends_with_timeout_at_its_own_deadline() {
    let now = Instant::now();
    let (results, loads) = mpsc::channel();
    let mut short = build_call_job(1, WIRE_OP_QUERY, 1, now);
    short.deadline = Some(now);
    let mut origin = Origin {
        jobs: vec![short, Job::new(2, JobKind::Load, "/", now)],
        phase: Phase::Resolving,
        pin: None,
        busy_tokens: BUSY_BUCKET_HALVES,
        quic_lost_at: None,
    };
    origin.expire_jobs(now, &results, &WakeProxy::default());
    let expired = loads.try_recv().unwrap();
    assert_eq!(expired.ticket, 1);
    assert!(matches!(
        expired.kind,
        NetEventKind::Call(CallResult {
            code: TRANSPORT_ERR_TIMEOUT,
            ..
        })
    ));
    assert!(loads.try_recv().is_err());
    assert_eq!(origin.jobs.len(), 1);
}

// Catches an `ACTION` sent a second time after its connection was lost, which could run its handler twice, and a `QUERY`
// that does not race again
#[test]
fn a_lost_connection_ends_an_action_that_went_out_and_sends_a_query_again() {
    let started = Instant::now();
    let jobs = vec![
        build_call_job(1, WIRE_OP_QUERY, 1, started),
        build_call_job(2, WIRE_OP_ACTION, 1, started),
    ];
    let mut rig = start_rig(jobs, started);
    rig.run_until(|rig| rig.tcp.held_len() == 2);
    rig.tcp.close_sessions();
    rig.run_until(|rig| !rig.calls.is_empty());
    let (ticket, ended) = &rig.calls[0];
    assert_eq!((*ticket, ended.code), (2, TRANSPORT_ERR_RESET_OR_TRUNCATED));
    assert_ne!(ended.flags & CQE_DEGRADED, 0);
    assert!(rig.find_job(1).is_reraced);
}

// Catches a call of a dropped instance that goes on, an `ACTION` the server holds whole that is reset before its handler
// answers, a result of a dropped call that reaches the View, and a call of another instance that the drop ends
#[test]
fn a_dropped_instance_ends_its_calls_and_keeps_an_action_sent_whole_until_its_answer_starts() {
    let started = Instant::now();
    let jobs = vec![
        build_call_job(1, WIRE_OP_QUERY, 1, started),
        build_call_job(2, WIRE_OP_ACTION, 1, started),
        build_call_job(3, WIRE_OP_QUERY, 2, started),
    ];
    let mut rig = start_rig(jobs, started);
    rig.run_until(|rig| rig.tcp.held_len() == 3);
    rig.run_until(|rig| {
        let origin = rig.net_loop.origins.values().next().unwrap();
        let Phase::Live { main, .. } = &origin.phase else {
            return false;
        };
        (origin.jobs.iter()).all(|job| job.sent.is_some_and(|sent| main.has_sent_whole(sent.stream)))
    });
    rig.net_loop.cancel_instance(1, rig.now);
    let tickets: Vec<_> = rig.find_origin().jobs.iter().map(|job| job.ticket).collect();
    assert_eq!(tickets, [2, 3]);
    assert!(rig.find_job(2).is_orphaned);
    assert_eq!(rig.find_job(2).deadline, Some(rig.now + ORPHAN_ACTION_WAIT));
    let answer = ResponseHeader {
        outcome: OUTCOME_OK,
        body_len_hint: 1,
        ..ResponseHeader::default()
    };
    rig.tcp.answer_calls(answer, b"x", true);
    rig.run_until(|rig| rig.net_loop.origins.values().all(|origin| origin.jobs.is_empty()));
    let tickets: Vec<_> = rig.calls.iter().map(|call| call.0).collect();
    assert_eq!(tickets, [3]);
}

// Catches a long call that leaves its TCP connection to the idle timeout of a NAT, and a keep-alive that stays on after the
// call ends
#[test]
fn a_tcp_connection_pings_while_a_long_call_is_out_and_stops_after_it_ends() {
    let started = Instant::now();
    let mut long = build_call_job(1, WIRE_OP_QUERY, 1, started);
    long.deadline = Some(started + LONG_TIMEOUT);
    if let JobKind::Query(call) = &mut long.kind {
        call.timeout = LONG_TIMEOUT;
    }
    let mut rig = start_rig(vec![long], started);
    rig.run_until(|rig| rig.tcp.held_len() == 1);
    let find_timeout = |rig: &mut ClientRig| {
        let Phase::Live { main, .. } = &mut rig.find_origin().phase else {
            panic!("the origin is live");
        };
        main.tcp_mut().unwrap().mux_mut().poll_timeout().unwrap()
    };
    let first_ping = find_timeout(&mut rig);
    assert!(first_ping <= rig.now + KEEP_ALIVE_INTERVAL);
    rig.now = first_ping;
    rig.turn();
    assert_eq!(find_timeout(&mut rig), first_ping + KEEP_ALIVE_INTERVAL);
    let answer = ResponseHeader {
        outcome: OUTCOME_OK,
        body_len_hint: 0,
        ..ResponseHeader::default()
    };
    rig.tcp.answer_calls(answer, &[], true);
    rig.run_until(|rig| rig.calls.len() == 1);
    assert_eq!(find_timeout(&mut rig), rig.now + IDLE_TIMEOUT);
}

// Catches `Job::new` restarting `deadline` when the FIFO dispatches a call or evaluating keep-alive against remaining
// time after FIFO wait
#[test]
fn a_call_of_40_s_that_waited_12_s_in_the_fifo_keeps_the_deadline_of_its_submit_and_its_keep_alive() {
    let submitted = Instant::now();
    let JobKind::Query(mut call) = build_call_job(1, WIRE_OP_QUERY, 1, submitted).kind else {
        panic!("the helper builds a call");
    };
    call.timeout = Duration::from_secs(40);
    call.deadline = submitted + call.timeout;
    let started = submitted + Duration::from_secs(12);
    let job = Job::new(1, JobKind::Query(call), "/", started);
    assert_eq!(job.deadline, Some(submitted + Duration::from_secs(40)));
    assert!(job.needs_keep_alive());
}

// Catches a `quic_only` call that goes out on TCP or waits on an origin live on TCP without a QUIC attempt
#[test]
fn a_quic_only_call_fails_at_once_on_an_origin_live_on_tcp() {
    let started = Instant::now();
    let quic_only = build_quic_only_call(1, started);
    let mut rig = start_rig(vec![quic_only], started);
    rig.run_until(|rig| !rig.calls.is_empty());
    let (ticket, failed) = &rig.calls[0];
    assert_eq!((*ticket, failed.code), (1, TRANSPORT_ERR_QUIC_UNAVAILABLE));
    assert_eq!(rig.tcp.held_len(), 0);
}

// Catches a QUIC attempt of an origin live on TCP that goes to another address than the one its TCP connection reached
#[test]
fn a_quic_only_call_past_the_pause_opens_a_quic_side_toward_the_address_of_the_tcp_connection() {
    let started = Instant::now();
    let mut rig = start_rig(Vec::new(), started);
    rig.net_loop.transports = Transports::BOTH;
    rig.run_until(|rig| {
        let origin = rig.net_loop.origins.values().next().unwrap();
        matches!(&origin.phase, Phase::Live { main, .. } if main.publisher.is_some())
    });
    rig.now = started + QUIC_RETRY_PAUSE;
    let quic_only = build_quic_only_call(1, rig.now);
    rig.find_origin().jobs.push(quic_only);
    rig.turn();
    assert!(rig.calls.is_empty());
    let address = rig.tcp.address;
    let Phase::Live { side: Some(side), .. } = &mut rig.find_origin().phase else {
        panic!("the call starts a QUIC side");
    };
    let quic = side.quic_mut().expect("the side runs on QUIC");
    assert_eq!(quic.connection.remote_address(), address);
}

// Catches a call with a mismatched key retiring a live connection, sending on it, or overwriting `Origin::pin`
#[test]
fn a_call_of_another_key_ends_with_connect_failed_and_leaves_the_connection_and_its_jobs_alone() {
    let started = Instant::now();
    let shown = build_pin(derive_pubkey(&TEST_KEY));
    let mut held = build_call_job(1, WIRE_OP_QUERY, 1, started);
    held.pin = Some(shown);
    let mut rig = start_rig(vec![held], started);
    rig.run_until(|rig| rig.tcp.held_len() == 1);
    let key: String = (derive_pubkey(&TEST_KEY).iter())
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let port = rig.tcp.address.port();
    let remote = RemoteAddress::parse(&format!("nak://127.0.0.1:{port}/?nak-key={key}")).unwrap();
    let other = build_call_job(2, WIRE_OP_QUERY, 1, started).kind;
    let pin = Some(build_pin(OTHER_KEY));
    rig.net_loop.start_job(2, &remote, pin, other, None, rig.now);
    rig.run_until(|rig| rig.calls.len() == 1);
    let (ticket, ended) = &rig.calls[0];
    assert_eq!(
        (*ticket, ended.outcome, ended.code),
        (2, CQE_OUTCOME_TRANSPORT_ERROR, TRANSPORT_ERR_CONNECT_FAILED)
    );
    assert_eq!(rig.tcp.held_len(), 1);
    assert_eq!(rig.tcp.session_count(), 1);
    assert_eq!(rig.find_origin().pin, None);
    assert!(rig.find_job(1).sent.is_some());
}

// Catches an `ACTION` still being sent when its instance drops before the first `NetLoop` turn
#[test]
fn an_action_of_an_instance_dropped_before_its_first_turn_does_not_go_out() {
    let mut rig = ClientRig::start(Instant::now());
    let remote = format_peer_remote(rig.tcp.address);
    let action = build_call_job(1, WIRE_OP_ACTION, 1, rig.now).kind;
    let query = build_call_job(2, WIRE_OP_QUERY, 2, rig.now).kind;
    rig.net_loop.start_job(1, &remote, None, action, None, rig.now);
    rig.net_loop.start_job(2, &remote, None, query, None, rig.now);
    rig.net_loop.cancel_instance(1, rig.now);
    rig.run_until(|rig| rig.tcp.held_len() == 1);
    let tickets: Vec<_> = rig.find_origin().jobs.iter().map(|job| job.ticket).collect();
    assert_eq!(tickets, [2]);
    rig.tcp.answer_calls(build_ok(1), b"x", true);
    rig.run_until(|rig| rig.calls.len() == 1);
    assert_eq!(rig.calls[0].0, 2);
}

// Catches `cancel_instance` or orphan expiry stopping streams with `ERR_CANCELLED`, or `cancel_job` stopping with
// `ERR_VIEW_CLOSED`
#[test]
fn a_dropped_instance_and_an_expired_orphan_stop_with_view_closed_and_a_cancel_with_cancelled() {
    let started = Instant::now();
    let jobs = vec![
        build_call_job(1, WIRE_OP_QUERY, 1, started),
        build_call_job(2, WIRE_OP_ACTION, 2, started),
        build_call_job(3, WIRE_OP_QUERY, 3, started),
    ];
    let mut rig = start_rig(jobs, started);
    rig.run_until(|rig| rig.tcp.held_len() == 3);
    rig.run_until(|rig| {
        let origin = rig.net_loop.origins.values().next().unwrap();
        let Phase::Live { main, .. } = &origin.phase else {
            return false;
        };
        (origin.jobs.iter()).all(|job| job.sent.is_some_and(|sent| main.has_sent_whole(sent.stream)))
    });
    rig.net_loop.cancel_instance(1, rig.now);
    rig.net_loop.cancel_instance(2, rig.now);
    rig.net_loop.cancel_job(3);
    rig.now = started + ORPHAN_ACTION_WAIT;
    rig.run_until(|rig| rig.tcp.collect_stop_codes().len() == 3);
    assert_eq!(
        rig.tcp.collect_stop_codes(),
        [ERR_CANCELLED, ERR_VIEW_CLOSED, ERR_VIEW_CLOSED]
    );
}

// Catches `CallResult::rtt_us` omitting or misreporting the TCP handshake round-trip duration
#[test]
fn a_call_carries_the_round_trip_of_the_connect_of_its_connection() {
    let started = Instant::now();
    let mut rig = ClientRig::start(started);
    let remote = format_peer_remote(rig.tcp.address);
    let call = build_call_job(1, WIRE_OP_QUERY, 1, started).kind;
    rig.net_loop.start_job(1, &remote, None, call, None, started);
    rig.run_until(|rig| {
        let origin = rig.net_loop.origins.values().next().unwrap();
        matches!(origin.phase, Phase::Racing(_))
    });
    rig.now = started + Duration::from_millis(30);
    rig.run_until(|rig| rig.tcp.held_len() == 1);
    rig.tcp.answer_calls(build_ok(1), b"x", true);
    rig.run_until(|rig| rig.calls.len() == 1);
    assert_eq!(rig.calls[0].1.rtt_us, 30_000);
}

// Catches an unpinned load allowing a call pinned to another key to leave on the connection it opened
#[test]
fn a_load_without_a_pin_does_not_open_a_call_to_a_connection_of_another_key() {
    let mut rig = ClientRig::start(Instant::now());
    let remote = format_peer_remote(rig.tcp.address);
    let call = build_call_job(1, WIRE_OP_QUERY, 1, rig.now).kind;
    let pin = Some(build_pin(OTHER_KEY));
    rig.net_loop.start_job(1, &remote, pin, call, None, rig.now);
    rig.net_loop.start_job(2, &remote, None, JobKind::Load, None, rig.now);
    rig.run_until(|rig| rig.calls.len() == 1 && rig.tcp.held_len() == 1);
    assert_eq!(rig.calls[0].1.code, TRANSPORT_ERR_CONNECT_FAILED);
    assert_eq!(rig.tcp.collect_held_payloads().len(), 1);
    assert!(rig.find_job(2).sent.is_some());
}

// Catches an elapsed `Busy` backoff deadline remaining in `find_next_deadline` and spinning the network thread while
// waiting for a connection
#[test]
fn a_passed_retry_time_of_a_job_that_waits_for_its_origin_leaves_the_next_deadline_at_the_job_deadline() {
    let now = Instant::now();
    let mut rig = ClientRig::start(now);
    let remote = format_peer_remote(rig.tcp.address);
    let call = build_call_job(1, WIRE_OP_QUERY, 1, now).kind;
    rig.net_loop.start_job(1, &remote, None, call, None, now);
    let deadline = rig.find_job(1).deadline;
    let origin = rig.find_origin();
    origin.phase = Phase::Resolving;
    origin.jobs[0].retry_at = Some(now);
    let NetLoop {
        origins, results, wake, ..
    } = &mut rig.net_loop;
    for origin in origins.values_mut() {
        origin.expire_jobs(now, results, wake);
    }
    assert_eq!(rig.find_next_deadline(), deadline);
}

// Catches TCP calls that time out or exhaust `Busy` retries omitting `CQE_DEGRADED`
#[test]
fn a_timeout_and_a_busy_past_the_retries_on_tcp_carry_degraded() {
    let started = Instant::now();
    let mut rig = start_rig(vec![build_call_job(1, WIRE_OP_QUERY, 1, started)], started);
    rig.run_until(|rig| rig.tcp.held_len() == 1);
    rig.now = started + CALL_TIMEOUT;
    rig.run_until(|rig| rig.calls.len() == 1);
    let timed_out = &rig.calls[0].1;
    assert_eq!(timed_out.code, TRANSPORT_ERR_TIMEOUT);
    assert_ne!(timed_out.flags & CQE_DEGRADED, 0);

    let mut rig = start_rig(vec![build_call_job(1, WIRE_OP_QUERY, 1, started)], started);
    rig.find_origin().busy_tokens = BUSY_RETRY_FLOOR_HALVES;
    rig.run_until(|rig| rig.tcp.held_len() == 1);
    rig.tcp.answer_calls(BUSY, &[], true);
    rig.run_until(|rig| rig.calls.len() == 1);
    let refused = &rig.calls[0].1;
    assert_eq!(refused.code, TRANSPORT_ERR_BUSY);
    assert_ne!(refused.flags & CQE_DEGRADED, 0);
}

// Catches `Busy` bucket accounting dropping the refunded `Busy` token or half-token on retried answers, refilling on
// gateway errors, skipping first-try refills, or leaving tokens unspent when retries fail
#[test]
fn the_bucket_refills_from_answers_and_retries_that_pass_and_drains_from_busy() {
    let started = Instant::now();
    let jobs = (1..=5)
        .map(|ticket| build_call_job(ticket, WIRE_OP_QUERY, 1, started))
        .collect();
    let mut rig = start_rig(jobs, started);
    rig.find_origin().busy_tokens = 44;
    rig.run_until(|rig| rig.tcp.held_len() == 5);
    rig.tcp.answer_calls(BUSY, &[], true);
    rig.run_until(|rig| (1..=5).all(|ticket| rig.find_job(ticket).sent.is_none()));
    assert_eq!(rig.find_origin().busy_tokens, 34);
    rig.now = started + Duration::from_millis(100);
    rig.run_until(|rig| rig.tcp.held_len() == 5);
    rig.tcp.answer_calls(build_ok(1), b"x", true);
    rig.run_until(|rig| rig.calls.len() == 5);
    assert_eq!(rig.find_origin().busy_tokens, 49);

    let mut rig = start_rig(vec![build_call_job(1, WIRE_OP_QUERY, 1, started)], started);
    rig.find_origin().busy_tokens = 40;
    rig.run_until(|rig| rig.tcp.held_len() == 1);
    let unavailable = ResponseHeader {
        code: TRANSPORT_ERR_UPSTREAM_UNAVAILABLE,
        ..BUSY
    };
    rig.tcp.answer_calls(unavailable, &[], true);
    rig.run_until(|rig| rig.calls.len() == 1);
    assert_eq!(rig.find_origin().busy_tokens, 40);
    let answered = build_call_job(2, WIRE_OP_QUERY, 1, started);
    rig.find_origin().jobs.push(answered);
    rig.run_until(|rig| rig.tcp.held_len() == 1);
    rig.tcp.answer_calls(build_ok(1), b"x", true);
    rig.run_until(|rig| rig.calls.len() == 2);
    assert_eq!(rig.find_origin().busy_tokens, 41);

    let mut rig = start_rig(vec![build_call_job(1, WIRE_OP_QUERY, 1, started)], started);
    for retry in 0..MAX_BUSY_RETRIES {
        rig.run_until(|rig| rig.tcp.held_len() == 1);
        rig.tcp.answer_calls(BUSY, &[], true);
        rig.run_until(|rig| rig.find_job(1).busy_retries == retry + 1);
        rig.now += calculate_busy_wait_cap(retry);
    }
    rig.run_until(|rig| rig.tcp.held_len() == 1);
    rig.tcp.answer_calls(BUSY, &[], true);
    rig.run_until(|rig| rig.calls.len() == 1);
    assert_eq!(rig.calls[0].1.code, TRANSPORT_ERR_BUSY);
    let taken = (MAX_BUSY_RETRIES + 1) * BUSY_TOKEN_HALVES;
    assert_eq!(rig.find_origin().busy_tokens, BUSY_BUCKET_HALVES - taken);
}

// Catches an unknown-length response failing at `FIN`, accepting bytes past `recv_len`, or completing as `Ok` on stream
// reset before `FIN`
#[test]
fn a_body_of_unknown_length_ends_at_fin_past_its_buffer_as_oversized_and_at_a_reset_as_truncated() {
    let started = Instant::now();
    let unknown = ResponseHeader {
        outcome: OUTCOME_OK,
        body_len_hint: u32::MAX,
        ..ResponseHeader::default()
    };
    let cases: [(&[u8], bool, u32); 3] = [
        (b"abc", true, 0),
        (&[7; 65], true, TRANSPORT_ERR_OVERSIZED),
        (b"ab", false, TRANSPORT_ERR_RESET_OR_TRUNCATED),
    ];
    for (body, is_fin, code) in cases {
        let mut rig = start_rig(vec![build_call_job(1, WIRE_OP_QUERY, 1, started)], started);
        rig.run_until(|rig| rig.tcp.held_len() == 1);
        rig.tcp.answer_calls(unknown, body, is_fin);
        if !is_fin {
            rig.turn();
            rig.tcp.reset_held(ERR_CANCELLED);
        }
        rig.run_until(|rig| rig.calls.len() == 1);
        let ended = &rig.calls[0].1;
        assert_eq!(ended.code, code, "{body:?}");
        if code == 0 {
            assert_eq!((ended.outcome, ended.body.as_slice()), (CQE_OUTCOME_OK, body));
        }
    }
}

// Catches `OUTCOME_RETRY_1RTT` failing to resend an early call, retaining `CQE_0RTT_USED` on the `1-RTT` retry, or
// succeeding on a `1-RTT` request
#[test]
fn a_retry_in_1rtt_sends_an_early_call_again_without_0rtt_used_and_fails_a_call_that_was_not_early() {
    let started = Instant::now();
    let retry = ResponseHeader {
        outcome: OUTCOME_RETRY_1RTT,
        ..ResponseHeader::default()
    };
    let ok = [&build_ok(1).to_le_bytes()[..], b"x"].concat();
    let mut job = build_call_job(1, WIRE_OP_QUERY, 1, started);
    let early = Sent {
        stream: StreamKey::Tcp(1),
        is_early: true,
    };
    job.mark_sent(early, 10, Instant::now());
    assert!(matches!(
        job.feed_bytes(&retry.to_le_bytes(), started),
        JobProgress::Resend
    ));
    job.has_retried = true;
    let late = Sent {
        stream: StreamKey::Tcp(3),
        is_early: false,
    };
    job.mark_sent(late, 10, Instant::now());
    let JobProgress::Done(Reply::Call { mut result, .. }) = job.feed_bytes(&ok, started) else {
        panic!("the resent call is answered");
    };
    mark_call_result(&job, &mut result);
    assert_eq!(result.flags & CQE_0RTT_USED, 0);

    let mut job = build_call_job(2, WIRE_OP_QUERY, 1, started);
    job.mark_sent(late, 10, Instant::now());
    let JobProgress::Failed(error) = job.feed_bytes(&retry.to_le_bytes(), started) else {
        panic!("a retry to a request that was not early fails");
    };
    assert_eq!(error.to_transport_code(), TRANSPORT_ERR_PROTOCOL_ERROR);
}

// Catches `ERR_BUSY` stream resets failing app loads or symbol fetches without retrying
#[test]
fn a_busy_reset_sends_a_load_and_a_symbol_fetch_again() {
    let started = Instant::now();
    let kinds = [
        JobKind::Load,
        JobKind::Symbols {
            slug: "hello".to_owned(),
        },
    ];
    for kind in kinds {
        let mut rig = start_rig(vec![Job::new(1, kind, "/", started)], started);
        rig.run_until(|rig| rig.tcp.held_len() == 1);
        rig.tcp.reset_held(ERR_BUSY);
        rig.run_until(|rig| rig.find_job(1).busy_retries == 1);
        assert!(rig.find_job(1).sent.is_none());
        assert!(rig.results.is_empty() && rig.calls.is_empty());
    }
}

// Catches `Stop` aborting a fully sent unanswered `ACTION` or exiting `NetLoop` before the server responds
#[test]
fn an_action_the_server_holds_whole_still_gets_its_answer_after_stop() {
    let started = Instant::now();
    let mut rig = start_rig(
        vec![
            build_call_job(1, WIRE_OP_ACTION, 1, started),
            build_call_job(2, WIRE_OP_QUERY, 1, started),
        ],
        started,
    );
    rig.run_until(|rig| rig.tcp.held_len() == 2);
    rig.run_until(|rig| {
        let origin = rig.net_loop.origins.values().next().unwrap();
        let Phase::Live { main, .. } = &origin.phase else {
            return false;
        };
        (origin.jobs.iter()).all(|job| job.sent.is_some_and(|sent| main.has_sent_whole(sent.stream)))
    });
    rig.commands.send(Command::Stop).unwrap();
    rig.turn();
    let tickets: Vec<_> = rig.find_origin().jobs.iter().map(|job| job.ticket).collect();
    assert_eq!(tickets, [1]);
    assert!(rig.find_job(1).is_orphaned);
    rig.tcp.answer_calls(build_ok(1), b"x", true);
    rig.run_until_stopped();
    assert!(rig.calls.is_empty());
}

pub(super) fn build_call_job(ticket: u64, wire_op: u8, instance: u64, now: Instant) -> Job {
    let request = CallRequest {
        wire_op,
        flags: 0,
        instance,
        slug: String::new(),
        path: bytes::Bytes::from_static(b"/items"),
        meta: Vec::new(),
        body: bytes::Bytes::new(),
        content_type: 0,
        recv_len: 64,
        timeout: CALL_TIMEOUT,
        deadline: now + CALL_TIMEOUT,
        takes_digest: false,
        renews_deadline: false,
    };
    Job::new(ticket, JobKind::from_request(Box::new(request)), "/", now)
}

pub(super) fn build_quic_only_call(ticket: u64, now: Instant) -> Job {
    let mut job = build_call_job(ticket, WIRE_OP_QUERY, 1, now);
    if let JobKind::Query(call) = &mut job.kind {
        call.flags = SQE_QUIC_ONLY;
    }
    job
}

pub(super) fn start_rig(jobs: Vec<Job>, now: Instant) -> ClientRig {
    let mut rig = ClientRig::start(now);
    connect_live(&mut rig.net_loop, rig.tcp.address, jobs);
    rig.net_loop.draw_wait = |cap| cap;
    rig
}

fn build_ok(body_len_hint: u32) -> ResponseHeader {
    ResponseHeader {
        outcome: OUTCOME_OK,
        body_len_hint,
        ..ResponseHeader::default()
    }
}
