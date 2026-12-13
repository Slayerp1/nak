use std::time::Duration;

use bytes::Bytes;

use super::{Answer, SimNet};
use crate::net::{CallRequest, Fetched, FetchedApp, MAX_IMAGES, NetEvent, NetEventKind, RemoteAddress, RouteClaim};
use nak_abi::queue::{CQE_MORE, CQE_OUTCOME_OK};
use nak_abi::wire::{TRANSPORT_ERR_BUSY, WIRE_OP_ACTION, WIRE_OP_QUERY, WIRE_OP_STREAM};
use nak_transport::{FALLBACK_DELAY, KEEP_ALIVE_INTERVAL, Transport};

const ANTI_STARVATION: &str = "anti-starvation: a Load waits behind guest calls";
pub(super) const AT_MOST_ONCE: &str = "at-most-once: a handler ran twice";
const BUSY_CONNECTION_PROBE: &str = "busy-connection probe: a busy connection was retired by the idle probe";
const EXPIRY_DRAIN: &str = "expiry drain: an expired connection was held by a slow call";
const ORPHAN_SHARE: &str = "orphan cap: orphan actions held the guest share of a connection";
pub(super) const EARLY_DATA_CLEANUP: &str = "0-RTT reject cleanup: a rejected 0-RTT left bytes or demands behind";
pub(super) const SLUG: &str = "app";
const LOAD_WAIT: Duration = Duration::from_secs(30);
const SLOW_CALL_TIMEOUT: Duration = Duration::from_secs(120);
const CALL_TIMEOUT: Duration = Duration::from_secs(10);
const STREAM_RECV_BYTES: u32 = 64 * 1024;
const CALL_RECV_BYTES: u32 = 4096;
const MUX_SLOTS: u64 = 128;
const BUSY_STORM_CALLS: u64 = 16;
const BUSY_STORM_WAIT: Duration = Duration::from_secs(10);
const STREAM_RETRY_WAIT: Duration = Duration::from_secs(5);
/// The gap of the ACKs of a lost server, as long as the shortest wait of the probe of a reused connection.
const ACK_GAP: Duration = FALLBACK_DELAY;
const EXPIRY_DRAIN_WAIT: Duration = Duration::from_secs(5);
const EARLY_HANDSHAKE_HOLD: Duration = Duration::from_millis(10);
/// One query more than the 512 KiB window of a QUIC connection of `nakd` takes, each within the 16 KiB of 0-RTT.
const EARLY_QUERIES: u64 = 33;
const EARLY_BODY_BYTES: usize = 16_000;
/// The size of the first datagram of a QUIC client. A client with early data sends more before its handshake ends.
const MIN_DATAGRAM_BYTES: u64 = 1200;
/// More orphans than `MAX_ORPHAN_ACTIONS` keeps, past the guest share of a connection.
const ORPHAN_ACTIONS: u64 = 128;
const ANSWER_WAIT: Duration = Duration::from_secs(1);
const IMAGE: &[u8] = b"image";
const TABLE: &[u8] = b"table";

// Catches a Load that waits behind 128 unanswered guest calls of one origin and ends at its own timeout (W1)
#[test]
fn a_load_finishes_within_its_deadline_while_128_guest_calls_wait_on_the_connection() {
    let mut sim = SimNet::new(1, Transport::Quic);
    sim.server().answer_unscripted(Answer::Hold);
    for ticket in 1..=MUX_SLOTS {
        let path = format!("/held/{ticket}");
        let request = build_call(&sim, WIRE_OP_QUERY, &path, SLOW_CALL_TIMEOUT);
        sim.client().call(sim.remote(), None, request, ticket);
    }
    sim.settle();
    assert!(sim.take_events().is_empty());
    sim.server().script("/", [Answer::ok(IMAGE)]);
    let ticket = MUX_SLOTS + 1;
    sim.client().load(sim.remote(), None, ticket);
    sim.advance(LOAD_WAIT);
    let results = sim.take_events();
    let has_loaded = has_loaded(&results, ticket);
    check_oracle(&mut sim, has_loaded, ANTI_STARVATION);
}

// Catches the `Busy` bucket of an origin, spent by the calls of a second View, which refuses the retry of a Load and of a
// symbol fetch (C5)
#[test]
fn a_load_and_a_symbol_fetch_retry_a_busy_reset_after_another_view_spent_the_busy_bucket() {
    let mut sim = SimNet::new(5, Transport::Tcp);
    let busy = Answer::Gateway {
        code: TRANSPORT_ERR_BUSY,
        body_len_hint: 0,
    };
    sim.server().answer_unscripted(busy);
    for ticket in 1..=BUSY_STORM_CALLS {
        let mut request = build_call(&sim, WIRE_OP_QUERY, &format!("/storm/{ticket}"), CALL_TIMEOUT);
        request.instance = 2;
        sim.client().call(sim.remote(), None, request, ticket);
    }
    sim.advance(BUSY_STORM_WAIT);
    let storm = sim.take_events();
    assert_eq!(storm.len(), BUSY_STORM_CALLS as usize);
    let reset_then_ok = |answer: &[u8]| [Answer::BusyReset { after_head: false }, Answer::ok(answer)];
    sim.server().script("/", reset_then_ok(IMAGE));
    sim.server().script(&format!("symbols/{SLUG}"), reset_then_ok(TABLE));
    let (load, symbols) = (BUSY_STORM_CALLS + 1, BUSY_STORM_CALLS + 2);
    sim.client().load(sim.remote(), None, load);
    sim.client().fetch_symbols(sim.remote(), None, SLUG, symbols);
    sim.advance(LOAD_WAIT);
    let results = sim.take_events();
    let has_table = (results.iter())
        .any(|result| result.ticket == symbols && matches!(result.kind, NetEventKind::Symbols(Some(_))));
    let has_loaded = has_loaded(&results, load);
    check_oracle(&mut sim, has_loaded && has_table, ANTI_STARVATION);
}

// Catches a stream open that the client sends again after a `Busy` reset ahead of its head, which runs its handler twice
// (W3)
#[test]
fn a_busy_reset_ahead_of_the_head_of_a_stream_runs_its_handler_once() {
    let mut sim = SimNet::new(3, Transport::Tcp);
    let open = Answer::Open {
        body: b"tick".to_vec(),
        split: 1,
    };
    sim.server()
        .script("/feed", [Answer::BusyReset { after_head: false }, open]);
    let request = build_call(&sim, WIRE_OP_STREAM, "/feed", CALL_TIMEOUT);
    sim.client().call(sim.remote(), None, request, 1);
    sim.advance(STREAM_RETRY_WAIT);
    check_handler_ran_at_most_once(&mut sim, "/feed");
}

// Catches the probe of a lost server that a call arms on a QUIC connection busy with a stream, so a gap of 300 ms in the
// ACKs retires the connection and ends the stream (W2)
#[test]
fn an_ack_gap_of_300_ms_leaves_the_quic_connection_of_an_open_stream_and_a_call_live() {
    let mut sim = SimNet::new(2, Transport::Quic);
    let open = Answer::Open {
        body: Vec::new(),
        split: 1,
    };
    sim.server().script("/feed", [open]);
    let stream = build_call(&sim, WIRE_OP_STREAM, "/feed", CALL_TIMEOUT);
    sim.client().call(sim.remote(), None, stream, 1);
    sim.settle();
    let head = sim.take_events();
    assert!(head.iter().any(|result| is_stream_chunk(result, 1)));
    sim.server().hold_datagrams(ACK_GAP);
    let query = build_call(&sim, WIRE_OP_QUERY, "/query", CALL_TIMEOUT);
    sim.client().call(sim.remote(), None, query, 2);
    sim.advance(ACK_GAP);
    let is_live = sim.server().count_closed_connections() == 0;
    check_oracle(&mut sim, is_live, BUSY_CONNECTION_PROBE);

    // After 15 s of silence the keep-alive PING arms a 5 s liveness probe, so a 500 ms ACK gap over the PING must
    // still leave the busy connection and open stream live.
    let ping_gap = Duration::from_millis(500);
    let lead = Duration::from_millis(10);
    sim.settle();
    sim.advance(KEEP_ALIVE_INTERVAL - lead);
    sim.server().hold_datagrams(ping_gap);
    sim.advance(lead + ping_gap);
    let is_live = sim.server().count_closed_connections() == 0;
    check_oracle(&mut sim, is_live, BUSY_CONNECTION_PROBE);
}

// Catches an expired delegation whose connection a slow query keeps, so every new Load waits for that query (C1)
#[test]
fn a_load_after_the_delegation_ends_waits_at_most_5_s_behind_a_slow_query() {
    let mut sim = SimNet::new(4, Transport::Tcp);
    sim.server().script("/slow", [Answer::Hold]);
    let slow = build_call(&sim, WIRE_OP_QUERY, "/slow", SLOW_CALL_TIMEOUT);
    sim.client().call(sim.remote(), None, slow, 1);
    sim.settle();
    assert_eq!(sim.server().count_held("/slow"), 1);
    sim.expire_delegation();
    sim.server().script("/", [Answer::ok(IMAGE)]);
    sim.client().load(sim.remote(), None, 2);
    sim.advance(EXPIRY_DRAIN_WAIT + Duration::from_millis(1));
    let results = sim.take_events();
    let has_loaded = has_loaded(&results, 2);
    check_oracle(&mut sim, has_loaded, EXPIRY_DRAIN);
}

// Catches the orphan actions of a dropped View that keep the whole guest share of a connection, so a call of another
// View waits for them up to 5 s (C2)
#[test]
fn a_call_of_another_view_goes_out_beside_the_orphan_actions_of_a_dropped_view() {
    let mut sim = SimNet::new(6, Transport::Tcp);
    sim.server().answer_unscripted(Answer::Hold);
    for ticket in 1..=ORPHAN_ACTIONS {
        let path = format!("/save/{ticket}");
        let request = build_call(&sim, WIRE_OP_ACTION, &path, SLOW_CALL_TIMEOUT);
        sim.client().call(sim.remote(), None, request, ticket);
    }
    sim.settle();
    sim.client().cancel_instance(1);
    sim.settle();
    sim.server().script("/items", [Answer::ok(b"items")]);
    let ticket = ORPHAN_ACTIONS + 1;
    let mut query = build_call(&sim, WIRE_OP_QUERY, "/items", CALL_TIMEOUT);
    query.instance = 2;
    sim.client().call(sim.remote(), None, query, ticket);
    sim.advance(ANSWER_WAIT);
    let results = sim.take_events();
    let has_answer = (results.iter()).any(|result| {
        result.ticket == ticket && matches!(&result.kind, NetEventKind::Call(call) if call.body == b"items")
    });
    check_oracle(&mut sim, has_answer, ORPHAN_SHARE);
}

// Catches a 0-RTT reject that forgets the early jobs and keeps the request bytes their blocked stream had left, under a
// stream id that a later stream of the connection opens again (C9)
#[test]
fn a_rejected_0rtt_leaves_no_request_bytes_or_read_allowance_of_its_early_streams() {
    let mut sim = SimNet::new(9, Transport::Quic);
    sim.client().load(sim.remote(), None, 1);
    sim.settle();
    assert!(has_loaded(&sim.take_events(), 1));
    sim.server().kill_connections();
    sim.settle();
    sim.server().reject_next_early_data();
    sim.server().hold_datagrams(EARLY_HANDSHAKE_HOLD);
    let body = Bytes::from(vec![b'q'; EARLY_BODY_BYTES]);
    let tickets = 10..10 + EARLY_QUERIES;
    let received = sim.server().count_received_bytes();
    for ticket in tickets.clone() {
        let path = format!("/early/{ticket}");
        let mut request = build_call(&sim, WIRE_OP_QUERY, &path, CALL_TIMEOUT);
        request.body = body.clone();
        sim.client().call(sim.remote(), None, request, ticket);
    }
    sim.settle();
    let early = sim.server().count_received_bytes() - received;
    assert!(early > 2 * MIN_DATAGRAM_BYTES, "the queries leave in 0-RTT");
    sim.client().cancel(tickets.start);
    sim.settle();
    sim.advance(EARLY_HANDSHAKE_HOLD);
    let is_clean = sim.count_stray_stream_entries() == 0;
    check_oracle(&mut sim, is_clean, EARLY_DATA_CLEANUP);
}

// Catches a Flight 1 prefetched route reply that stalls after filling UNCLAIMED_ROUTE_WINDOW when claimed with a
// recv_len across the MAX_STREAM_CHUNK_BYTES and 1 MiB boundaries on either QUIC or TCP
#[test]
fn a_claimed_route_reply_finishes_across_flow_control_boundaries_on_quic_and_tcp() {
    const ROUTE_LENS: [usize; 6] = [0, 1024, 524_287, 524_289, 700_000, 1 << 20];
    for transport in [Transport::Quic, Transport::Tcp] {
        for &is_sized in &[true, false] {
            for &route_len in &ROUTE_LENS {
                let mut sim = SimNet::new(route_len as u64 + u64::from(is_sized), transport);
                let route: Vec<u8> = (0..route_len).map(|i| (i % 251) as u8).collect();
                let answer = Answer::AppAndRoute {
                    image: IMAGE.to_vec(),
                    route: route.clone(),
                    split: 64 * 1024,
                    is_sized,
                };
                sim.server().script("/", [answer]);
                let ticket = 1;
                sim.client().load(sim.remote(), None, ticket);
                sim.settle();
                let results = sim.take_events();
                let has_app = results.iter().any(|result| {
                    result.ticket == ticket
                        && matches!(
                            &result.kind,
                            NetEventKind::Load(Ok(Fetched::App(app))) if app.has_route_payload
                        )
                });
                check_oracle(
                    &mut sim,
                    has_app,
                    &format!("app with route payload loaded ({transport:?}, len {route_len})"),
                );
                let mut route_result = results.into_iter().find_map(|result| {
                    (result.ticket == ticket)
                        .then_some(result.kind)
                        .and_then(|kind| match kind {
                            NetEventKind::Call(call) => Some(call),
                            _ => None,
                        })
                });
                if route_result.is_none() {
                    let claim = RouteClaim {
                        instance: 1,
                        flags: 0,
                        recv_len: route_len.max(1) as u32,
                        timeout: CALL_TIMEOUT,
                        deadline: sim.now() + CALL_TIMEOUT,
                    };
                    sim.client().claim_route(ticket, claim);
                    sim.advance(CALL_TIMEOUT);
                    route_result = sim.take_events().into_iter().find_map(|result| {
                        (result.ticket == ticket)
                            .then_some(result.kind)
                            .and_then(|kind| match kind {
                                NetEventKind::Call(call) => Some(call),
                                _ => None,
                            })
                    });
                }
                let call = route_result.unwrap_or_else(|| {
                    panic!("claimed route reply missing ({transport:?}, len {route_len}, sized {is_sized})")
                });
                check_oracle(
                    &mut sim,
                    call.outcome == CQE_OUTCOME_OK && call.body == route,
                    &format!(
                        "claimed route reply failed: outcome {}, code {}, got {} of {} bytes ({transport:?}, sized {is_sized})",
                        call.outcome,
                        call.code,
                        call.body.len(),
                        route_len,
                    ),
                );
                let is_clean = sim.count_stray_stream_entries() == 0;
                check_oracle(&mut sim, is_clean, EARLY_DATA_CLEANUP);
            }
        }
    }
}

// Catches a second load that sends a zero hash, an answer of `NakUpToDate` whose bytes or mark are lost, an entry
// evicted between the send and the answer that takes its bytes with it, and a changed image read from the cache
#[test]
fn a_second_load_sends_the_hash_of_its_cached_image_and_takes_its_bytes_on_nak_up_to_date_on_quic_and_tcp() {
    for transport in [Transport::Quic, Transport::Tcp] {
        let mut sim = SimNet::new(1, transport);
        let answers = [IMAGE, IMAGE, TABLE, IMAGE].map(Answer::ok);
        sim.server().script("/", answers);
        let first = load_app(&mut sim, 1);
        assert!(!first.load.is_cached, "{transport:?}");
        sim.client()
            .insert_image(sim.remote(), "", first.publisher.genesis, &first.body);
        let cached = load_app(&mut sim, 2);
        assert!(cached.load.is_cached, "{transport:?}");
        assert_eq!(cached.body, first.body, "{transport:?}");
        assert!(cached.load.rx_bytes < first.body.len(), "{transport:?}");
        let changed = load_app(&mut sim, 3);
        assert!(!changed.load.is_cached, "{transport:?}");
        assert_eq!(&changed.body[..TABLE.len()], TABLE, "{transport:?}");
        sim.client().load(sim.remote(), None, 4);
        let other = RemoteAddress::parse("nak://127.0.0.1:1/").unwrap();
        for at in 0..MAX_IMAGES {
            sim.client().insert_image(&other, &format!("s{at}"), [0; 32], IMAGE);
        }
        sim.settle();
        let evicted = take_app(&mut sim, 4);
        assert!(evicted.load.is_cached, "{transport:?}");
        assert_eq!(evicted.body, first.body, "{transport:?}");
    }
}

// Catches a `NakUpToDate` with the flag of the route whose reply does not reach the claim of the guest
#[test]
fn nak_up_to_date_with_the_reply_of_the_route_hands_the_reply_to_its_claim_on_quic_and_tcp() {
    for transport in [Transport::Quic, Transport::Tcp] {
        let mut sim = SimNet::new(1, transport);
        let answer = Answer::AppAndRoute {
            image: IMAGE.to_vec(),
            route: b"page".to_vec(),
            split: 64 * 1024,
            is_sized: true,
        };
        sim.server().script("/", [Answer::ok(IMAGE), answer]);
        let first = load_app(&mut sim, 1);
        sim.client()
            .insert_image(sim.remote(), "", first.publisher.genesis, &first.body);
        sim.client().load(sim.remote(), None, 2);
        sim.settle();
        let mut cached = None;
        let mut reply = None;
        for result in sim.take_events() {
            match result.kind {
                NetEventKind::Load(Ok(Fetched::App(app))) if result.ticket == 2 => cached = Some(app),
                NetEventKind::Call(call) if result.ticket == 2 => reply = Some(call),
                _ => {}
            }
        }
        let cached = cached.unwrap_or_else(|| panic!("{transport:?} the second load fetches the app"));
        assert!(cached.load.is_cached && cached.has_route_payload, "{transport:?}");
        assert_eq!(cached.body, first.body, "{transport:?}");
        if reply.is_none() {
            let claim = RouteClaim {
                instance: 1,
                flags: 0,
                recv_len: 4,
                timeout: CALL_TIMEOUT,
                deadline: sim.now() + CALL_TIMEOUT,
            };
            sim.client().claim_route(2, claim);
            sim.advance(CALL_TIMEOUT);
            reply = (sim.take_events().into_iter()).find_map(|result| match result.kind {
                NetEventKind::Call(call) if result.ticket == 2 => Some(call),
                _ => None,
            });
        }
        let reply = reply.unwrap_or_else(|| panic!("{transport:?} the claim gets the reply of the route"));
        assert_eq!(
            (reply.outcome, &reply.body[..]),
            (CQE_OUTCOME_OK, &b"page"[..]),
            "{transport:?}"
        );
    }
}

/// A guest request of `wire_op` to `path` of the instance 1, with a deadline `timeout` from now.
pub(super) fn build_call(sim: &SimNet, wire_op: u8, path: &str, timeout: Duration) -> CallRequest {
    let recv_len = if wire_op == WIRE_OP_STREAM {
        STREAM_RECV_BYTES
    } else {
        CALL_RECV_BYTES
    };
    CallRequest {
        wire_op,
        flags: 0,
        instance: 1,
        slug: SLUG.to_owned(),
        path: Bytes::copy_from_slice(path.as_bytes()),
        meta: Vec::new(),
        body: Bytes::new(),
        content_type: 0,
        recv_len,
        timeout,
        deadline: sim.now() + timeout,
        takes_digest: false,
        renews_deadline: false,
    }
}

pub(super) fn check_handler_ran_at_most_once(sim: &mut SimNet, name: &str) {
    let runs = sim.server().count_handler_runs(name);
    check_oracle(sim, runs <= 1, AT_MOST_ONCE);
}

/// Panics with `message` when `holds` is false, after the trace of `sim` goes to the error output of the test.
pub(super) fn check_oracle(sim: &mut SimNet, holds: bool, message: &str) {
    if !holds {
        eprintln!("{}", sim.take_trace().join("\n"));
        panic!("{message}");
    }
}

fn has_loaded(results: &[NetEvent], ticket: u64) -> bool {
    (results.iter()).any(|result| result.ticket == ticket && matches!(result.kind, NetEventKind::Load(Ok(_))))
}

fn load_app(sim: &mut SimNet, ticket: u64) -> FetchedApp {
    sim.client().load(sim.remote(), None, ticket);
    sim.settle();
    take_app(sim, ticket)
}

fn take_app(sim: &mut SimNet, ticket: u64) -> FetchedApp {
    let app = (sim.take_events().into_iter()).find_map(|result| match result.kind {
        NetEventKind::Load(Ok(Fetched::App(app))) if result.ticket == ticket => Some(app),
        _ => None,
    });
    app.unwrap_or_else(|| panic!("the load {ticket} fetches an app"))
}

fn is_stream_chunk(result: &NetEvent, ticket: u64) -> bool {
    result.ticket == ticket && matches!(&result.kind, NetEventKind::Call(call) if call.flags & CQE_MORE != 0)
}
