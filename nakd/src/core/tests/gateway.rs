use std::mem::offset_of;
use std::net::Ipv6Addr;
use std::sync::Mutex;

use nak_abi::wire::{
    MAX_STREAM_CHUNK_BYTES, MUX_INITIAL_REQ_STREAM_CREDIT, OUTCOME_APP_ERROR, OUTCOME_RETRY_1RTT,
    TRANSPORT_ERR_UPSTREAM_UNAVAILABLE, WIRE_OP_STREAM,
};

use super::*;
use crate::limits::clock::WINDOW_LEN;
use crate::router::{AppError, Reply as RouteReply};
use crate::startup::{BackendOptions, DEFAULT_MAX_CONNECTIONS_PER_IP, ServerSizing};
use crate::stream::{SendError, StreamWriter};
use crate::test_support::{LoopSocket, build_test_backend};
use crate::upstream::{ForwardedHead, encode_request};

const CLIENT_IP: IpAddr = IpAddr::V4(Ipv4Addr::new(198, 51, 100, 7));
const OTHER_IP: IpAddr = IpAddr::V4(Ipv4Addr::new(203, 0, 113, 9));
const STREAM_QUEUE_CHUNKS: usize = MAX_STREAM_CHUNK_BYTES as usize / RESPONSE_CHUNK_BYTES;
const STALLED_REPLY: usize = 16 << 20;
const STALLED_UPLOAD: usize = 8 << 20;
const HONEST_UPLOAD: usize = 16 << 20;
const UPLOAD_MEMORY: usize = 32 << 20;
const SENT_PART: usize = 1024;
const OPEN_FILE_LIMIT: u64 = 256;
const PIECE_BYTES: usize = 7;
const ACTION_BODY_BYTES: usize = 3000;

#[test]
fn a_query_reads_the_client_address_and_the_pairs_of_the_client_without_the_pairs_of_the_gateway() {
    let router = Router::new().query("/who/:name", |request| {
        let pairs = (request.find_meta("nak-client-ip"), request.find_meta("nak-early-data"));
        assert_eq!(pairs, (None, None), "the pairs of the gateway stay out of the request");
        let text = format!(
            "{} {} {} {} {}",
            request.param("name").unwrap(),
            request.peer_ip(),
            request.is_0rtt(),
            request.meta().len(),
            String::from_utf8_lossy(request.find_meta("lang").unwrap()),
        );
        Ok(RouteReply::text(text))
    });
    let mut harness = GatewayHarness::new(router);
    let client_meta = build_meta(b"lang", b"el");
    let meta_len = client_meta.len();
    let rows: [(IpAddr, bool, String); 2] = [
        (CLIENT_IP, false, format!("ada 198.51.100.7 false {meta_len} el")),
        (
            IpAddr::V6(Ipv6Addr::LOCALHOST),
            true,
            format!("ada ::1 true {meta_len} el"),
        ),
    ];
    for (client_ip, is_early, expected) in rows {
        let id = harness.accept();
        let request = build_forwarded(WIRE_OP_QUERY, "/who/ada?x=1", &client_meta, b"", client_ip, is_early);
        let reply = harness.ask(id, &request);
        assert_eq!(
            reply,
            build_reply(OUTCOME_OK, CONTENT_UTF8, 0, expected.as_bytes()),
            "{client_ip}"
        );
        harness.close(id);
    }
}

#[test]
fn an_action_uploads_its_body_in_pieces_and_the_socket_carries_the_next_request_after_its_reply() {
    let router = Router::new()
        .action("/echo", |request| Ok(RouteReply::bytes(request.body().clone())))
        .query("/feed", |_| Err(AppError::new(7).with_body(CONTENT_UTF8, "late")));
    let mut harness = GatewayHarness::new(router);
    let id = harness.accept();
    let body = build_body(MUX_INITIAL_REQ_STREAM_CREDIT as usize * 3);
    let request = build_forwarded(WIRE_OP_ACTION, "/echo", b"", &body, CLIENT_IP, false);
    for piece in request.chunks(10_000) {
        assert!(harness.send(id, piece), "a piece of an upload keeps the socket open");
    }
    assert_eq!(harness.read_all(id), build_reply(OUTCOME_OK, CONTENT_BYTES, 0, &body));
    assert!(harness.wants_read(id), "a reply that left whole reads the next request");

    let next = build_forwarded(WIRE_OP_QUERY, "/feed", b"", b"", CLIENT_IP, false);
    assert_eq!(
        harness.ask(id, &next),
        build_reply(OUTCOME_APP_ERROR, CONTENT_UTF8, 7, b"late")
    );
    let missing = build_forwarded(WIRE_OP_QUERY, "/absent", b"", b"", CLIENT_IP, false);
    assert_eq!(harness.ask(id, &missing), build_gateway_error(TRANSPORT_ERR_NOT_FOUND));
    harness.close(id);
}

#[test]
fn a_head_split_over_two_reads_takes_the_window_of_a_stream_before_its_body_parks() {
    let router = Router::new().action("/echo", |request| Ok(RouteReply::bytes(request.body().clone())));
    let mut harness = GatewayHarness::new(router);
    let id = harness.accept();
    let body = build_body(MUX_INITIAL_REQ_STREAM_CREDIT as usize * 3);
    let request = build_forwarded(WIRE_OP_ACTION, "/echo", b"", &body, CLIENT_IP, false);
    let full = harness.fill_memory();
    let first = harness.feed(id, &request[..10]);
    let second = harness.feed(id, &request[10..]);
    assert_eq!(
        first + second,
        MUX_INITIAL_REQ_STREAM_CREDIT as usize,
        "the head and the parked body take the window of one stream"
    );
    assert_eq!(harness.core.shared().line_count(Gate::Body), 1);

    drop(full);
    harness.core.resume_memory_paused(harness.now);
    assert_eq!(harness.read(id, usize::MAX), (Vec::new(), Flush::Open));
    assert!(
        harness.wants_read(id),
        "the flush of the promoted body asks for its read"
    );
    assert_eq!(
        harness.links[&id].read_room(),
        request.len() - first - second,
        "the promoted body reads the rest of its body"
    );
    assert!(harness.send(id, &request[first + second..]));
    assert_eq!(harness.read_all(id), build_reply(OUTCOME_OK, CONTENT_BYTES, 0, &body));
    harness.close(id);
}

#[test]
fn an_upload_answered_after_its_head_drops_the_rest_of_its_body_and_reads_the_next_request_after_its_reply() {
    let router = Router::new().query("/feed", |_| Ok(RouteReply::text("feed")));
    let mut harness = GatewayHarness::new(router);
    let id = harness.accept();
    let body = build_body(ACTION_BODY_BYTES);
    let action = build_forwarded(WIRE_OP_ACTION, "/absent", b"", &body, CLIENT_IP, false);
    let first = action.len() - body.len() + PIECE_BYTES;
    assert!(harness.send(id, &action[..first]));
    let next = build_forwarded(WIRE_OP_QUERY, "/feed", b"", b"", CLIENT_IP, false);
    let rest = [&action[first..], &next[..]].concat();
    assert_eq!(
        harness.feed(id, &rest),
        action.len() - first,
        "the socket drops the rest of the body and waits for its reply before the next read"
    );
    assert!(harness.core.links.contains_key(&id));
    assert_eq!(harness.read_all(id), build_gateway_error(TRANSPORT_ERR_NOT_FOUND));
    assert!(harness.wants_read(id));
    assert_eq!(
        harness.ask(id, &next),
        build_reply(OUTCOME_OK, CONTENT_UTF8, 0, b"feed")
    );
    harness.close(id);
}

#[test]
fn a_deadline_of_a_socket_that_answers_no_gate_queues_no_flush() {
    let router = Router::new().query("/feed", |_| Ok(RouteReply::text("feed")));
    let mut harness = GatewayHarness::new(router);
    let id = harness.accept();
    assert!(harness.send(id, &build_forwarded(WIRE_OP_QUERY, "/feed", b"", b"", CLIENT_IP, false)));
    while harness.core.poll_ready_link().is_some() {}
    harness.core.handle_link_timeout(id, harness.now);
    assert!(
        !harness.core.has_ready_links(),
        "a deadline without a gate timeout leaves the socket off the ready queue"
    );
    assert_eq!(harness.read_all(id), build_reply(OUTCOME_OK, CONTENT_UTF8, 0, b"feed"));
    harness.close(id);
}

#[test]
fn a_stream_holds_its_writer_to_its_queue_while_the_gateway_does_not_read_and_ends_with_a_close() {
    let writers: Arc<Mutex<Vec<StreamWriter>>> = Arc::default();
    let hub = Arc::clone(&writers);
    let router = Router::new().stream("/live", CONTENT_BYTES, move |_, writer| {
        hub.lock().unwrap().push(writer);
        Ok(())
    });
    let mut harness = GatewayHarness::new(router);
    let id = harness.accept();
    harness.send(
        id,
        &build_forwarded(WIRE_OP_STREAM, "/live", b"", b"", CLIENT_IP, false),
    );
    let (head, state) = harness.read(id, usize::MAX);
    assert_eq!((head, state), (build_stream_head(), Flush::Open));
    let writer = writers.lock().unwrap().pop().unwrap();

    let chunk = Bytes::from(vec![9u8; RESPONSE_CHUNK_BYTES]);
    for _ in 0..STREAM_QUEUE_CHUNKS {
        assert_eq!(writer.try_send_chunk(chunk.clone()), Ok(()));
    }
    assert_eq!(
        writer.try_send_chunk(chunk.clone()),
        Err(SendError::Full(chunk.clone()))
    );
    // A socket that takes zero bytes holds the stream to the one chunk it took out of the queue
    for _ in 0..2 {
        assert_eq!(harness.read(id, 0), (Vec::new(), Flush::Blocked));
    }
    assert_eq!(writer.try_send_chunk(chunk.clone()), Ok(()));
    assert_eq!(
        writer.try_send_chunk(chunk.clone()),
        Err(SendError::Full(chunk.clone()))
    );
    assert_eq!(harness.read(id, 0), (Vec::new(), Flush::Blocked));

    let mut pushed = Vec::new();
    while pushed.len() < RESPONSE_CHUNK_BYTES * (STREAM_QUEUE_CHUNKS + 1) {
        let (bytes, state) = harness.read(id, usize::MAX);
        assert_eq!(state, Flush::Open);
        pushed.extend(bytes);
    }
    assert_eq!(pushed, vec![9u8; RESPONSE_CHUNK_BYTES * (STREAM_QUEUE_CHUNKS + 1)]);
    assert_eq!(writer.try_send_message(&b"end"[..]), Ok(()));
    drop(writer);
    let (tail, state) = harness.read(id, usize::MAX);
    assert_eq!((tail, state), (b"\x03\x00\x00\x00end".to_vec(), Flush::Closed));

    let cancelled = harness.accept();
    harness.send(
        cancelled,
        &build_forwarded(WIRE_OP_STREAM, "/live", b"", b"", CLIENT_IP, false),
    );
    harness.drain_jobs();
    let writer = writers.lock().unwrap().pop().unwrap();
    assert!(!writer.is_closed());
    harness.close(cancelled);
    assert!(
        writer.is_closed(),
        "the close of the gateway cancels the stream of its socket"
    );
    assert_eq!(writer.try_send_chunk(chunk), Err(SendError::Closed));
}

#[test]
fn a_reply_past_the_write_budget_leaves_the_socket_and_queues_it_again() {
    let reply_len = 4 * LINK_WRITE_BUDGET;
    let router = Router::new().query("/big", move |_| Ok(RouteReply::bytes(vec![5u8; reply_len])));
    let mut harness = GatewayHarness::new(router);
    let id = harness.accept();
    assert!(harness.send(id, &build_forwarded(WIRE_OP_QUERY, "/big", b"", b"", CLIENT_IP, false)));
    let (first, state) = harness.read(id, usize::MAX);
    assert_eq!((first.len(), state), (LINK_WRITE_BUDGET, Flush::Open));
    assert!(
        harness.core.links[&id].queued_flush,
        "a socket that ran out of budget waits for the next turn of the loop"
    );
    let mut reply = first;
    while reply.len() < RESPONSE_BYTES + reply_len {
        reply.extend(harness.read_all(id));
    }
    assert_eq!(reply, build_reply(OUTCOME_OK, CONTENT_BYTES, 0, &vec![5u8; reply_len]));
    harness.close(id);
}

#[test]
fn a_reply_that_ends_on_the_last_byte_of_the_write_budget_ends_its_request_and_the_socket_answers_the_next() {
    let body = vec![5u8; 2 * LINK_WRITE_BUDGET - RESPONSE_BYTES];
    let expected = build_reply(OUTCOME_OK, CONTENT_BYTES, 0, &body);
    let router = Router::new().query("/big", move |_| Ok(RouteReply::bytes(body.clone())));
    let mut harness = GatewayHarness::new(router);
    let id = harness.accept();
    let request = build_forwarded(WIRE_OP_QUERY, "/big", b"", b"", CLIENT_IP, false);
    for turn in ["the first request", "the next request on the same socket"] {
        assert!(harness.send(id, &request), "{turn} is taken and is no Violation");
        let mut reply = harness.read_all(id);
        reply.extend(harness.read_all(id));
        assert!(reply == expected, "{turn} reads its whole reply in two flushes");
    }
    assert!(
        !harness.core.links[&id].queued_flush,
        "a reply that ends on the last byte of the budget leaves the socket off the ready queue"
    );
    assert!(
        harness.wants_read(id),
        "a reply that ends on the last byte of the budget forgets its request in that flush"
    );
    harness.close(id);
}

#[test]
fn a_handler_that_panics_answers_and_the_same_socket_and_a_new_one_serve_the_next_request() {
    let router = Router::new()
        .query("/boom", |_| -> Result<RouteReply, AppError> {
            panic!("boom in a handler of a Router served as a backend")
        })
        .query("/feed", |_| Ok(RouteReply::text("feed")));
    let mut harness = GatewayHarness::new(router);
    let id = harness.accept();
    let boom = build_forwarded(WIRE_OP_QUERY, "/boom", b"", b"", CLIENT_IP, false);
    assert_eq!(
        harness.ask(id, &boom),
        build_gateway_error(TRANSPORT_ERR_UPSTREAM_UNAVAILABLE)
    );
    let feed = build_forwarded(WIRE_OP_QUERY, "/feed", b"", b"", CLIENT_IP, false);
    let expected = build_reply(OUTCOME_OK, CONTENT_UTF8, 0, b"feed");
    assert_eq!(harness.ask(id, &feed), expected);
    let fresh = harness.accept();
    assert_eq!(harness.ask(fresh, &feed), expected);
    harness.close(id);
    harness.close(fresh);
}

#[test]
fn an_early_query_that_its_handler_sends_back_to_1_rtt_answers_retry_1rtt() {
    let router = Router::new().query("/pay", |request| {
        if request.is_0rtt() {
            Ok(RouteReply::retry_1rtt())
        } else {
            Ok(RouteReply::text("paid"))
        }
    });
    let mut harness = GatewayHarness::new(router);
    let id = harness.accept();
    let early = build_forwarded(WIRE_OP_QUERY, "/pay", b"", b"", CLIENT_IP, true);
    let reply = harness.ask(id, &early);
    let header = ResponseHeader::from_le_bytes(reply[..RESPONSE_BYTES].try_into().unwrap());
    assert_eq!(header.outcome, OUTCOME_RETRY_1RTT);
    let late = build_forwarded(WIRE_OP_QUERY, "/pay", b"", b"", CLIENT_IP, false);
    assert_eq!(
        harness.ask(id, &late),
        build_reply(OUTCOME_OK, CONTENT_UTF8, 0, b"paid")
    );
    harness.close(id);
}

#[test]
fn a_head_outside_the_upstream_protocol_closes_the_socket_and_frees_its_counters() {
    let router = Router::new().query("/feed", |_| Ok(RouteReply::text("feed")));
    let mut harness = GatewayHarness::new(router);
    let valid = build_forwarded(WIRE_OP_QUERY, "/feed", b"", b"", CLIENT_IP, false);
    let gateway_pairs = |slug: &[u8], pairs: &[(&[u8], &[u8])]| {
        let meta: Vec<u8> = pairs.iter().flat_map(|(key, value)| build_meta(key, value)).collect();
        build_request(WIRE_OP_QUERY, slug, b"/feed", &meta, 0)
    };
    let mut flagged = valid.clone();
    let flags = offset_of!(RequestHeader, flags);
    flagged[flags..flags + 2].copy_from_slice(&REQ_FLAG_0RTT.to_le_bytes());
    let rows: [(&str, Vec<u8>); 9] = [
        ("a head without nak-client-ip", gateway_pairs(b"", &[(b"lang", b"el")])),
        (
            "a head with a slug",
            gateway_pairs(b"app", &[(b"nak-client-ip", b"198.51.100.7")]),
        ),
        (
            "a client address that does not parse",
            gateway_pairs(b"", &[(b"nak-client-ip", b"cafe")]),
        ),
        (
            "a pair of the client after the pairs of the gateway",
            gateway_pairs(b"", &[(b"nak-client-ip", b"198.51.100.7"), (b"lang", b"el")]),
        ),
        (
            "two client addresses",
            gateway_pairs(
                b"",
                &[(b"nak-client-ip", b"198.51.100.7"), (b"nak-client-ip", b"192.0.2.1")],
            ),
        ),
        (
            "an early action",
            build_forwarded(WIRE_OP_ACTION, "/feed", b"", b"", CLIENT_IP, true),
        ),
        ("a flag on the head", flagged),
        ("an op of a client", build_open(b"/", 0)),
        ("a byte past the end of the request", [valid.clone(), vec![0]].concat()),
    ];
    for (name, request) in rows {
        let id = harness.accept();
        assert!(!harness.send(id, &request), "{name}");
        assert_eq!(harness.read(id, usize::MAX), (Vec::new(), Flush::Closed), "{name}");
        assert_eq!(
            harness.configs.shared.collect_counters(),
            CounterSnapshot::default(),
            "{name}"
        );
    }
    let id = harness.accept();
    assert_eq!(
        harness.ask(id, &valid),
        build_reply(OUTCOME_OK, CONTENT_UTF8, 0, b"feed")
    );
    harness.close(id);
}

#[test]
fn the_sockets_of_the_gateway_count_against_max_connections_and_skip_the_cap_of_an_address() {
    let router = Router::new().query("/feed", |_| Ok(RouteReply::text("feed")));
    let mut options = BackendOptions::new("127.0.0.1:0");
    let connections = 3 * DEFAULT_MAX_CONNECTIONS_PER_IP;
    options.max_connections = connections;
    let mut harness = GatewayHarness::with_options(&options, router);
    assert_eq!(
        harness.core.shared().rules().ip_cap,
        options.max_memory_bytes / 8,
        "an address holds an eighth of the memory cap at {connections} sockets"
    );
    let ids: Vec<LinkId> = (0..connections).map(|_| harness.accept()).collect();
    assert_eq!(harness.core.accept_link(None, harness.now), None);
    assert_eq!(harness.core.shared().active_connections(), connections);
    assert_eq!(harness.core.shared().tracked_ip_count(), 0);
    let request = build_forwarded(WIRE_OP_QUERY, "/feed", b"", b"", CLIENT_IP, false);
    for &id in &ids {
        assert!(harness.send(id, &request));
    }
    for &id in &ids {
        assert_eq!(harness.read_all(id), build_reply(OUTCOME_OK, CONTENT_UTF8, 0, b"feed"));
    }
    for id in ids {
        harness.close(id);
    }
    let reopened = harness.accept();
    harness.close(reopened);
}

#[test]
fn the_sockets_of_the_gateway_stop_at_the_count_that_the_open_file_limit_fits_and_reserve_no_files() {
    let router = Router::new().query("/feed", |_| Ok(RouteReply::text("feed")));
    let options = BackendOptions::new("127.0.0.1:0");
    let mut harness = GatewayHarness::with_open_file_limit(&options, Some(OPEN_FILE_LIMIT), router);
    assert_eq!(
        harness.sizing.max_open_files, 0,
        "a Router served as a backend does not read files"
    );
    let fitted = harness.sizing.max_links;
    assert!(fitted < options.max_connections);
    let ids: Vec<LinkId> = (0..fitted).map(|_| harness.accept()).collect();
    assert_eq!(harness.core.accept_link(None, harness.now), None);
    for id in ids {
        harness.close(id);
    }
}

#[test]
fn two_requests_of_two_addresses_on_one_socket_leave_the_counters_of_each_address_at_zero() {
    let router = Router::new().query("/feed", |_| Ok(RouteReply::text("feed")));
    let mut harness = GatewayHarness::new(router);
    let shared = harness.configs.shared.clone();
    let (first, second) = (IpKey::from_ip(CLIENT_IP), IpKey::from_ip(OTHER_IP));
    let expected = build_reply(OUTCOME_OK, CONTENT_UTF8, 0, b"feed");
    let id = harness.accept();
    assert_eq!(
        harness.ask(id, &build_forwarded(WIRE_OP_QUERY, "/feed", b"", b"", CLIENT_IP, false)),
        expected
    );
    let next = build_forwarded(WIRE_OP_QUERY, "/feed", b"", b"", OTHER_IP, false);
    for piece in next.chunks(PIECE_BYTES) {
        assert!(harness.send(id, piece));
        assert_eq!(
            shared.collect_ip_counters(first),
            CounterSnapshot::default(),
            "the first address gives back its counters before the next head binds"
        );
    }
    assert_eq!(shared.collect_ip_counters(second).ip_router_jobs(), 1);
    assert_eq!(harness.read_all(id), expected);
    assert_eq!(shared.collect_ip_counters(second), CounterSnapshot::default());
    harness.close(id);
}

#[test]
fn an_action_of_another_address_in_pieces_after_a_reply_leaves_the_first_address_no_request_window() {
    let router = Router::new()
        .query("/feed", |_| Ok(RouteReply::text("feed")))
        .action("/echo", |request| Ok(RouteReply::bytes(request.body().clone())));
    let mut harness = GatewayHarness::new(router);
    let shared = harness.configs.shared.clone();
    let first = IpKey::from_ip(CLIENT_IP);
    let id = harness.accept();
    assert_eq!(
        harness.ask(id, &build_forwarded(WIRE_OP_QUERY, "/feed", b"", b"", CLIENT_IP, false)),
        build_reply(OUTCOME_OK, CONTENT_UTF8, 0, b"feed")
    );
    let body = build_body(ACTION_BODY_BYTES);
    let action = build_forwarded(WIRE_OP_ACTION, "/echo", b"", &body, OTHER_IP, false);
    for piece in action.chunks(PIECE_BYTES) {
        assert!(harness.send(id, piece));
        assert_eq!(
            (
                shared.count_ip_request_windows(first),
                shared.collect_ip_counters(first)
            ),
            (0, CounterSnapshot::default()),
            "the first address holds no request window and no memory while the action of the next arrives"
        );
    }
    assert_eq!(harness.read_all(id), build_reply(OUTCOME_OK, CONTENT_BYTES, 0, &body));
    harness.close(id);
}

#[test]
fn an_address_takes_every_router_slot_and_another_address_takes_the_first_freed_slot_ahead_of_it() {
    let runs = Arc::new(Mutex::new(Vec::new()));
    let ran = runs.clone();
    let router = Router::new().query("/feed", move |request| {
        ran.lock().unwrap().push(request.peer_ip());
        Ok(RouteReply::text("feed"))
    });
    let mut harness = GatewayHarness::new(router);
    let slots = harness.sizing.max_router_jobs;
    let request = |ip| build_forwarded(WIRE_OP_QUERY, "/feed", b"", b"", ip, false);
    let mut held = Vec::new();
    let mut sockets = Vec::new();
    while sockets.len() < 64 {
        let id = harness.accept();
        sockets.push(id);
        assert!(harness.send(id, &request(CLIENT_IP)));
        match harness.core.poll_job() {
            Some(job) => held.push(job),
            None => break,
        }
    }
    assert_eq!(held.len(), slots, "the address takes every router slot");
    let other = harness.accept();
    sockets.push(other);
    assert!(harness.send(other, &request(OTHER_IP)));
    assert!(harness.core.poll_job().is_none());
    let mut held = held.into_iter();
    harness.run_job(held.next().unwrap());
    let Some(job) = harness.core.poll_job() else {
        panic!("a freed slot takes the next job");
    };
    harness.run_job(job);
    assert_eq!(*runs.lock().unwrap(), [CLIENT_IP, OTHER_IP]);
    for job in held {
        harness.run_job(job);
    }
    let expected = build_reply(OUTCOME_OK, CONTENT_UTF8, 0, b"feed");
    for id in sockets {
        assert_eq!(harness.read_all(id), expected);
        harness.close(id);
    }
}

#[test]
fn a_stalled_reply_of_16_mib_closes_its_socket_at_3_g_where_the_request_parked_beside_it_passes() {
    let router = Router::new()
        .query("/big", |_| Ok(RouteReply::bytes(vec![7u8; STALLED_REPLY])))
        .query("/small", |_| Ok(RouteReply::bytes(b"small".to_vec())));
    let mut options = BackendOptions::new("127.0.0.1:0");
    options.max_memory_bytes = STALLED_REPLY;
    let mut harness = GatewayHarness::with_options(&options, router);
    let shared = harness.core.shared().clone();
    let holder = harness.accept();
    assert!(harness.send(
        holder,
        &build_forwarded(WIRE_OP_QUERY, "/big", b"", b"", CLIENT_IP, false)
    ));
    assert_eq!(harness.read(holder, SENT_PART).0.len(), SENT_PART);
    let waiter = harness.accept();
    assert!(harness.send(
        waiter,
        &build_forwarded(WIRE_OP_QUERY, "/small", b"", b"", OTHER_IP, false)
    ));
    assert_eq!(shared.line_count(Gate::Start), 1);

    for at in 1..=2 {
        harness.tick(at);
        assert!(harness.core.links.contains_key(&holder), "at {at} G");
    }
    harness.tick(3);
    assert!(
        !harness.core.links.contains_key(&holder),
        "the look at 3 G closes the socket of the stalled reply"
    );
    assert_eq!(
        shared.line_count(Gate::Start),
        0,
        "the request passes in the turn of the close"
    );
    assert_eq!(harness.read(holder, usize::MAX), (Vec::new(), Flush::Closed));
    assert_eq!(
        harness.read_all(waiter),
        build_reply(OUTCOME_OK, CONTENT_BYTES, 0, b"small")
    );
    harness.close(waiter);
}

#[test]
fn a_stalled_upload_answers_busy_at_3_g_and_keeps_its_socket_where_the_body_parked_beside_it_passes() {
    let router = Router::new()
        .action("/up", |_| Ok(RouteReply::text("up")))
        .query("/feed", |_| Ok(RouteReply::text("feed")));
    let mut options = BackendOptions::new("127.0.0.1:0");
    options.max_memory_bytes = UPLOAD_MEMORY;
    let mut harness = GatewayHarness::with_options(&options, router);
    let shared = harness.core.shared().clone();
    let uploader = harness.accept();
    let stalled = build_forwarded(
        WIRE_OP_ACTION,
        "/up",
        b"",
        &build_body(STALLED_UPLOAD),
        CLIENT_IP,
        false,
    );
    let last = stalled.len() - 1;
    assert!(harness.send(uploader, &stalled[..last]));
    let waiter = harness.accept();
    let honest = build_forwarded(WIRE_OP_ACTION, "/up", b"", &build_body(HONEST_UPLOAD), OTHER_IP, false);
    let sent = honest.len() - HONEST_UPLOAD + SENT_PART;
    assert!(harness.send(waiter, &honest[..sent]));
    assert_eq!(shared.line_count(Gate::Body), 1);

    for at in 1..=2 {
        harness.tick(at);
        assert!(harness.core.links.contains_key(&uploader), "at {at} G");
    }
    harness.tick(3);
    assert_eq!(
        shared.line_count(Gate::Body),
        0,
        "the body parked beside the upload passes at 3 G"
    );
    assert_eq!(
        harness.read_all(uploader),
        build_gateway_error(TRANSPORT_ERR_BUSY),
        "the look at 3 G answers the stalled upload Busy and keeps its socket"
    );
    assert!(harness.wants_read(uploader));
    assert!(
        harness.send(uploader, &stalled[last..]),
        "the socket drops the rest of the body"
    );
    let feed = build_forwarded(WIRE_OP_QUERY, "/feed", b"", b"", CLIENT_IP, false);
    assert_eq!(
        harness.ask(uploader, &feed),
        build_reply(OUTCOME_OK, CONTENT_UTF8, 0, b"feed")
    );
    harness.close(uploader);
    assert_eq!(harness.read(waiter, usize::MAX), (Vec::new(), Flush::Open));
    assert!(
        harness.wants_read(waiter),
        "the flush of the promoted body asks for its read"
    );
    assert!(harness.send(waiter, &honest[sent..]));
    assert_eq!(
        harness.read_all(waiter),
        build_reply(OUTCOME_OK, CONTENT_UTF8, 0, b"up")
    );
    harness.close(waiter);
}

/// How a flush of the harness left a socket. The read it returned stays in the harness.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Flush {
    Open,
    Blocked,
    Closed,
}

/// The core of a `Router` served as a backend with the sockets of the gateway as its loop holds them.
#[rustfmt::skip]
struct GatewayHarness {
    configs  : ServerConfigs,
    sizing   : ServerSizing,
    core     : ServerCore,
    links    : BTreeMap<LinkId, LoopSocket>,
    now      : Instant,
    ready    : CompletionSender,
    ready_rx : Receiver<Completion>,
    _poll    : Poll,
}

impl GatewayHarness {
    fn new(router: Router) -> Self {
        Self::with_options(&BackendOptions::new("127.0.0.1:0"), router)
    }

    fn with_options(options: &BackendOptions, router: Router) -> Self {
        Self::with_open_file_limit(options, None, router)
    }

    fn with_open_file_limit(options: &BackendOptions, open_file_limit: Option<u64>, router: Router) -> Self {
        install_panic_hook();
        let BackendSetup { configs, sizing } = build_test_backend(options, open_file_limit, router);
        let core = ServerCore::new(Arc::default(), &configs, 0, true);
        let poll = Poll::new().unwrap();
        let waker = Arc::new(Waker::new(poll.registry(), Token(0)).unwrap());
        let (ready_tx, ready_rx) = mpsc::channel();
        Self {
            now: configs.shared.started(),
            configs,
            sizing,
            core,
            links: BTreeMap::new(),
            ready: CompletionSender::new(ready_tx, waker),
            ready_rx,
            _poll: poll,
        }
    }

    fn accept(&mut self) -> LinkId {
        let accepted = self
            .core
            .accept_link(None, self.now)
            .expect("a socket under max_connections");
        self.links.insert(accepted.id, LoopSocket::new(accepted));
        accepted.id
    }

    /// Delivers `bytes` to the socket and runs the read they queue as the loop runs it, and returns the bytes the socket
    /// took before its read room ran out. The bytes it did not take go back to the caller, and the jobs the bytes start
    /// wait for a read of the socket.
    fn feed(&mut self, id: LinkId, bytes: &[u8]) -> usize {
        let mut taken = 0;
        if let Some(socket) = self.links.get_mut(&id) {
            socket.deliver(bytes);
            taken = socket.read(&mut self.core, self.now);
            socket.take_unread();
        }
        self.core.check_links(self.links.keys().copied());
        taken
    }

    /// Feeds every byte, and returns whether the socket is open.
    fn send(&mut self, id: LinkId, bytes: &[u8]) -> bool {
        self.feed(id, bytes) == bytes.len() && self.core.links.contains_key(&id)
    }

    /// Writes the socket into a buffer that takes `cap` bytes, as a socket whose kernel buffer holds `cap`, in a flush
    /// that takes the ready queue as the loop does. A ready socket without its peer leaves the harness, and every other
    /// ready socket waits on the queue for its own read. A socket that stays keeps the read the flush returned.
    fn read(&mut self, id: LinkId, cap: usize) -> (Vec<u8>, Flush) {
        self.drain_jobs();
        let mut ready = Vec::new();
        while let Some(next) = self.core.poll_ready_link() {
            ready.push(next);
        }
        let mut out = Vec::new();
        let socket = self.links.get_mut(&id).expect("a socket that the harness holds");
        let flush = match socket.flush(&mut self.core, &mut CappedWriter::new(&mut out, cap), self.now) {
            LinkState::Open(_) => Flush::Open,
            LinkState::Blocked(_) => Flush::Blocked,
            LinkState::Closed => {
                self.links.remove(&id);
                Flush::Closed
            }
        };
        for other in ready.into_iter().filter(|&other| other != id) {
            if self.core.links.contains_key(&other) {
                self.core.enqueue_link(other);
            } else {
                self.links.remove(&other);
            }
        }
        self.core.check_links(self.links.keys().copied());
        (out, flush)
    }

    fn read_all(&mut self, id: LinkId) -> Vec<u8> {
        let (bytes, flush) = self.read(id, usize::MAX);
        assert_eq!(flush, Flush::Open);
        bytes
    }

    /// Whether a read of the socket waits in the queue of the loop, as a flush that asks for a read queues it.
    fn wants_read(&self, id: LinkId) -> bool {
        self.links.get(&id).is_some_and(LoopSocket::wants_read)
    }

    fn ask(&mut self, id: LinkId, request: &[u8]) -> Vec<u8> {
        assert!(self.send(id, request));
        let reply = self.read_all(id);
        assert!(self.wants_read(id), "a reply that left whole reads the next request");
        assert_eq!(
            self.links[&id].read_room(),
            MUX_INITIAL_REQ_STREAM_CREDIT as usize,
            "the next request reads the initial window of a stream"
        );
        reply
    }

    fn close(&mut self, id: LinkId) {
        if let Some(mut socket) = self.links.remove(&id) {
            socket.reset();
            socket.read(&mut self.core, self.now);
        }
        self.drain_jobs();
        self.core.check_links(self.links.keys().copied());
    }

    /// Charges the whole memory cap, so a body without room parks at the gate of bodies until the guard drops.
    fn fill_memory(&self) -> MemoryGuard {
        let shared = self.core.shared();
        shared.charge_waiting(None, shared.rules().cap)
    }

    fn tick(&mut self, at: u32) {
        self.now = self.core.shared().started() + WINDOW_LEN * at;
        self.core.handle_timeout(self.now);
        self.core.check_links(self.links.keys().copied());
    }

    fn run_job(&mut self, job: Job) {
        let completion = match job {
            Job::Router(job) => job.start().map(|job| job.run(self.now, &self.ready)),
            Job::Disk(_) => panic!("a Router served as a backend reads files"),
        };
        if let Some(completion) = completion {
            self.core.handle_completion(completion, self.now);
        }
        self.core.check_links(self.links.keys().copied());
    }

    fn drain_jobs(&mut self) {
        loop {
            if let Some(job) = self.core.poll_job() {
                self.run_job(job);
                continue;
            }
            match self.ready_rx.try_recv() {
                Ok(completion) => self.core.handle_completion(completion, self.now),
                Err(_) => return,
            }
        }
    }
}

impl Drop for GatewayHarness {
    fn drop(&mut self) {
        if thread::panicking() {
            return;
        }
        self.drain_jobs();
        self.core.check_links(self.links.keys().copied());
        assert!(self.core.links.is_empty(), "every row closes its sockets");
        assert_eq!(self.configs.shared.collect_counters(), CounterSnapshot::default());
    }
}

fn build_forwarded(op: u8, path: &str, client_meta: &[u8], body: &[u8], client_ip: IpAddr, is_early: bool) -> Vec<u8> {
    let head = encode_request(&ForwardedHead {
        wire_op: op,
        content_type: CONTENT_BYTES,
        path,
        meta: client_meta,
        body_len: body.len() as u32,
        peer_ip: client_ip,
        is_early,
    });
    [&head[..], body].concat()
}

fn build_body(len: usize) -> Vec<u8> {
    (0..len).map(|index| index as u8).collect()
}

fn build_stream_head() -> Vec<u8> {
    ResponseHeader {
        outcome: OUTCOME_OK,
        reserved: 0,
        content_type: CONTENT_BYTES,
        code: 0,
        body_len_hint: u32::MAX,
    }
    .to_le_bytes()
    .to_vec()
}
