use std::time::Duration;

use mio::{Events, Poll, Token, Waker};
use quinn_proto::Dir;

use nak_abi::wire::{MAX_SQE_RECV_LEN, MAX_SQE_SEND_BYTES_PER_FRAME};

use super::streams::read_tcp_stream;
use super::*;
use crate::limits::{HEADER_TIMEOUT, MemoryRules, admits_router_job, gate_passes};
use crate::router::Reply as RouteReply;
use crate::test_support::NOW;

const UNIT_HEAD: usize = 1;
const UNIT_BODIES: [usize; 3] = [0, 2, 6];
const UNIT_REPLIES: [usize; 3] = [0, 2, 6];
const UNIT_LARGEST_REPLY: usize = 6;
const UNIT_CHUNK: usize = 2;
const UNIT_FLOOR: usize = 6 + UNIT_CHUNK;
const MODEL_REQUESTS: usize = 4;
const MODEL_IPS: usize = 2;
const MODEL_ROUTER_THREADS: usize = 2;
const FILE_CHUNKS: u8 = 3;
const FILE_SLOTS: usize = 2;
const SOCKET_SLOTS: usize = 2;
const PHASE_BITS: usize = 5;

#[test]
fn a_walk_of_every_state_finds_a_passing_request_a_bounded_peak_and_no_refused_honest_body() {
    let reply = UNIT_LARGEST_REPLY;
    let mut whole_counter_stuck = 0;
    let mut refusals_without_floor = 0;
    let mut peaks_past_without_budget = 0;
    let mut stuck_without_first_job = 0;
    for cap in 2..=28 {
        for has_share in [false, true] {
            for has_paused_heads in [false, true] {
                let scaled = if has_share { cap / 4 } else { cap };
                let walk = RequestWalk {
                    rules: MemoryRules::new(cap, scaled, UNIT_FLOOR),
                    bodies: &UNIT_BODIES,
                    has_paused_heads,
                    gate: gate_passes,
                    budget: admits_router_job,
                };
                let row = format!(
                    "cap {cap} share {has_share} heads through the pause {has_paused_heads}"
                );
                let report = walk.run();
                assert_eq!(report.stuck_states, 0, "{row}");
                assert_eq!(report.honest_refusals, 0, "{row}");
                // A head that arrives while a handler runs, after its re-check, stops at the cap
                let paused_heads = if has_paused_heads { UNIT_HEAD } else { 0 };
                let jobs_alone = RequestWalk {
                    bodies: &[0],
                    ..walk
                };
                let peak = jobs_alone.run().peak_under_half;
                assert!(peak <= cap + reply + paused_heads, "{row} {peak}");
                // Below two of the largest replies one body passes half of the cap, the known item from 17 to 32 MiB
                if cap >= 2 * reply {
                    assert!(
                        report.peak <= cap + walk.rules.waiting_bound,
                        "{row} {report:?}"
                    );
                }
                let without_budget = RequestWalk {
                    budget: |_, _, _, _| true,
                    ..jobs_alone
                };
                if without_budget.run().peak_under_half > cap + reply + paused_heads {
                    peaks_past_without_budget += 1;
                }
                let without_first_job = RequestWalk {
                    budget: |used, jobs, reply, cap| used + (jobs + 1) * reply <= cap,
                    ..jobs_alone
                };
                stuck_without_first_job += without_first_job.run().stuck_states;
                if whole_counter_stuck == 0 {
                    let whole_counter = RequestWalk {
                        gate: |used, _, cap| used < cap,
                        ..walk
                    };
                    whole_counter_stuck = whole_counter.run().stuck_states;
                }
                if refusals_without_floor == 0 {
                    let without_floor = RequestWalk {
                        rules: MemoryRules::new(cap, scaled, 0),
                        ..walk
                    };
                    refusals_without_floor = without_floor.run().honest_refusals;
                }
            }
        }
    }
    assert!(
        peaks_past_without_budget > 0,
        "jobs admitted without the budget pile one reply for each router thread over the cap"
    );
    assert!(
        stuck_without_first_job > 0,
        "a budget that refuses the first job holds its waiting requests under one reply of memory"
    );
    assert!(
        whole_counter_stuck > 0,
        "a gate on the whole counter holds its waiting requests"
    );
    assert!(
        refusals_without_floor > 0,
        "a bound without the floor refuses an honest body"
    );
}

#[test]
fn a_walk_with_file_slots_reads_the_next_chunk_on_the_rule_of_the_gates_without_a_stuck_state() {
    let mut whole_counter_stuck = 0;
    for cap in 2..=16 {
        for has_paused_heads in [false, true] {
            let walk = FileWalk {
                cap,
                has_paused_heads,
                reads_whole_counter: false,
            };
            assert_eq!(
                walk.run(),
                0,
                "cap {cap} heads through the pause {has_paused_heads}"
            );
            whole_counter_stuck += FileWalk {
                reads_whole_counter: true,
                ..walk
            }
            .run();
        }
    }
    assert!(
        whole_counter_stuck > 0,
        "a chunk read on the whole counter waits on the waiting opens"
    );
}

#[test]
fn a_walk_with_socket_slots_keeps_each_body_counted_until_its_response_starts_without_a_stuck_state()
 {
    let mut gated_stuck = 0;
    for cap in 2..=28 {
        for has_share in [false, true] {
            for has_paused_heads in [false, true] {
                let scaled = if has_share { cap / 4 } else { cap };
                let walk = SocketWalk {
                    rules: MemoryRules::new(cap, scaled, UNIT_FLOOR),
                    has_paused_heads,
                    is_head_gated: false,
                };
                assert_eq!(
                    walk.run(),
                    0,
                    "cap {cap} share {has_share} heads through the pause {has_paused_heads}"
                );
                gated_stuck += SocketWalk {
                    is_head_gated: true,
                    ..walk
                }
                .run();
            }
        }
    }
    assert!(
        gated_stuck > 0,
        "a head read behind the rule of the gates waits on the bodies that its own requests hold"
    );
}

#[test]
fn a_release_that_opens_a_gate_over_the_cap_wakes_both_cores_and_one_under_the_share_of_its_ip_wakes_none()
 {
    let (mut polls, shared) = build_shared_with_polls(ServerLimits {
        max_memory_bytes: 1024,
        ..ServerLimits::default()
    });
    let now = Instant::now();
    let mut waiting_peer = shared.admit_tcp(IpKey::V4(1), now).unwrap();
    let heads = shared.charge_waiting(waiting_peer.ip_counters(), 600);
    waiting_peer.sync_memory(600, 0);
    assert!(!shared.passes_memory_gates(None));
    waiting_peer.sync_memory(500, 0);
    assert!(shared.memory_used() >= 1024);
    assert!(polls.iter_mut().all(has_woken));

    let (mut polls, shared) = build_shared_with_polls(ServerLimits {
        max_memory_bytes: 64 << 20,
        ..ServerLimits::default()
    });
    let mut full_ip = shared.admit_tcp(IpKey::V4(2), now).unwrap();
    let mut quiet_ip = shared.admit_tcp(IpKey::V4(3), now).unwrap();
    let ip_cap = shared.rules().ip_cap;
    full_ip.sync_memory(ip_cap, 0);
    assert!(!shared.passes_memory_gates(full_ip.ip_counters()));
    quiet_ip.sync_memory(4096, 0);
    quiet_ip.sync_memory(0, 0);
    assert!(polls.iter_mut().all(|poll| !has_woken(poll)));
    full_ip.sync_memory(0, 0);
    assert!(polls.iter_mut().all(has_woken));
    drop(heads);
}

#[test]
fn a_waiter_at_the_router_gate_wakes_when_a_job_ends_or_memory_frees_under_the_cap_of_jobs_and_of_memory()
 {
    let (mut polls, shared) = build_shared_with_polls(ServerLimits {
        max_memory_bytes: 256 << 20,
        ..ServerLimits::default()
    });
    let reply = MAX_SQE_RECV_LEN as usize;
    let mut peer = shared.admit_tcp(IpKey::V4(1), Instant::now()).unwrap();
    peer.sync_memory(reply, 0);
    let mut jobs: Vec<_> = (0..15)
        .map(|_| shared.try_acquire_router_job(None).unwrap())
        .collect();
    assert!(shared.try_acquire_router_job(None).is_none());
    for poll in &mut polls {
        has_woken(poll);
    }
    jobs.pop();
    assert!(polls.iter_mut().all(has_woken), "a job that ends");

    jobs.push(shared.try_acquire_router_job(None).unwrap());
    assert!(shared.try_acquire_router_job(None).is_none());
    peer.sync_memory(0, 0);
    assert!(polls.iter_mut().all(has_woken), "memory that frees");
}

#[test]
fn a_job_at_the_cap_of_its_ip_wakes_the_workers_when_its_ip_frees_a_slot_and_a_release_of_memory_wakes_none()
 {
    let (mut polls, shared) = build_shared_with_polls(ServerLimits::default());
    let now = Instant::now();
    let busy = shared.admit_tcp(IpKey::V4(1), now).unwrap();
    let mut other = shared.admit_tcp(IpKey::V4(2), now).unwrap();
    let held = shared.try_acquire_router_job(busy.ip_counters()).unwrap();
    assert!(shared.try_acquire_router_job(busy.ip_counters()).is_none());
    other.sync_memory(4096, 0);
    other.sync_memory(0, 0);
    assert!(polls.iter_mut().all(|poll| !has_woken(poll)));
    drop(held);
    assert!(polls.iter_mut().all(has_woken));
}

#[test]
fn a_body_fits_the_global_cap_exactly_and_the_share_of_its_ip_by_one_body_at_most() {
    let now = Instant::now();
    let shared = build_shared(64 << 20);
    let peer = shared.admit_tcp(IpKey::V4(1), now).unwrap();
    let ip_cap = shared.rules().ip_cap;
    assert_eq!(
        ip_cap,
        MAX_SQE_SEND_BYTES_PER_FRAME as usize + STATIC_CHUNK_SIZE
    );

    // A 16 MB upload beside two static chunks at the floor of the share passes, and one more byte waits for the share
    let mut chunks = shared.admit_tcp(IpKey::V4(1), now).unwrap();
    chunks.sync_memory(2 * STATIC_CHUNK_SIZE, 0);
    let mut upload = peer.charge_waiting(24);
    assert!(peer.try_reserve_body(&mut upload, MAX_SQE_SEND_BYTES_PER_FRAME as usize));
    let mut second = peer.charge_waiting(24);
    assert!(!peer.try_reserve_body(&mut second, 1));

    // The upload of an IP that fills its share passes its gate on the bytes it brought
    assert!(shared.passes_memory_gates(peer.ip_counters()));
    let slot = shared.try_acquire_router_job(peer.ip_counters());
    assert!(slot.is_some());
    drop((chunks, upload, second, slot));
    assert_eq!(
        (
            shared.memory_used(),
            shared.waiting_request_bytes(),
            shared.router_jobs()
        ),
        (0, 0, 0)
    );

    let small = build_shared(1 << 20);
    let peer = small.admit_tcp(IpKey::V4(4), now).unwrap();
    let mut exact = peer.charge_waiting(0);
    assert!(peer.try_reserve_body(&mut exact, 1 << 20));
    let mut over = peer.charge_waiting(0);
    assert!(!peer.try_reserve_body(&mut over, 1));
    assert_eq!(small.memory_used(), 1 << 20);
    drop((exact, over));
    assert_eq!(small.memory_used(), 0);
}

#[test]
fn a_16_mib_body_with_its_head_fits_an_idle_server_of_17_mib_and_a_body_past_the_bound_of_waiting_bytes_does_not()
 {
    let shared = build_shared(17 << 20);
    let peer = shared.admit_tcp(IpKey::V4(1), Instant::now()).unwrap();
    let mut honest = peer.charge_waiting(MAX_REQUEST_HEADERS_BYTES as usize);
    assert!(peer.try_reserve_body(&mut honest, MAX_SQE_SEND_BYTES_PER_FRAME as usize));
    let mut next = peer.charge_waiting(24);
    assert!(!peer.try_reserve_body(&mut next, STATIC_CHUNK_SIZE));
    assert_eq!(shared.waiting_request_bytes(), shared.memory_used());
    drop((honest, next));
    assert_eq!(shared.waiting_request_bytes(), 0);
}

#[test]
fn the_next_chunk_of_a_large_file_reads_while_waiting_opens_hold_the_counter_at_the_cap() {
    let limits = ServerLimits {
        max_memory_bytes: 96 * 1024,
        max_connections_per_ip: 1,
        ..ServerLimits::default()
    };
    let mut harness = Harness::with_limits(limits);
    let big = vec![0x5Au8; 4 * STATIC_CHUNK_SIZE];
    harness.dir.write("big.bin", &big);
    let mut client = harness.connect_tcp();
    let downloads: Vec<u32> = (0..2)
        .map(|_| {
            let request = build_request(WIRE_OP_QUERY, b"", b"/big.bin", b"", 0);
            client
                .link
                .mux_mut()
                .open_stream(request, MUX_FILE_INITIAL_CREDIT, true)
                .unwrap()
        })
        .collect();
    let route = [b"/".as_slice(), &[b'w'; MAX_ROUTE_LEN - 1]].concat();
    let waiting: Vec<u32> = (0..24)
        .map(|_| {
            let request = build_request(WIRE_OP_QUERY, b"", &route, b"", 0);
            client
                .link
                .mux_mut()
                .open_stream(request, MUX_FILE_INITIAL_CREDIT, true)
                .unwrap()
        })
        .collect();
    harness.push_tcp(&mut client);
    assert!(harness.core.shared().waiting_request_bytes() >= 24 * (MAX_ROUTE_LEN - 1));
    assert!(harness.core.shared().is_over_memory_cap());

    let streams: Vec<u32> = downloads.iter().chain(&waiting).copied().collect();
    let replies = harness.read_tcp_replies(&mut client, &streams);
    for stream in downloads {
        assert_eq!(replies[&stream], build_unary_ok(&big));
    }
    for stream in waiting {
        assert_eq!(
            replies[&stream],
            build_gateway_error(TRANSPORT_ERR_NOT_FOUND)
        );
    }
    assert_eq!(harness.core.shared().waiting_request_bytes(), 0);
}

#[test]
fn a_small_query_at_the_cap_waits_at_the_router_gate_on_tcp_and_runs_once_the_memory_past_the_gates_frees()
 {
    let router = Router::new().query("/feed", |_| Ok(RouteReply::text("feed")));
    let mut harness = Harness::with_router(
        ServerLimits {
            max_memory_bytes: 96 * 1024,
            ..ServerLimits::default()
        },
        router,
    );
    harness
        .dir
        .write("big.bin", &vec![0x42u8; 4 * STATIC_CHUNK_SIZE]);
    let mut client = harness
        .connect_tcp_at(SocketAddr::new(CLIENT.ip(), 50_001))
        .unwrap();
    let mut slow = harness
        .connect_tcp_at(SocketAddr::new(CLIENT.ip(), 50_002))
        .unwrap();
    let query_big = build_request(WIRE_OP_QUERY, b"", b"/big.bin", b"", 0);

    let stalled: Vec<u32> = (0..2)
        .map(|_| {
            slow.link
                .mux_mut()
                .open_stream(query_big.clone(), 0, true)
                .unwrap()
        })
        .collect();
    harness.pump_tcp(&mut slow);
    assert!(harness.core.shared().is_over_memory_cap());
    let feed = client
        .link
        .mux_mut()
        .open_stream(
            build_request(WIRE_OP_QUERY, b"", b"/feed", b"", 0),
            MUX_FILE_INITIAL_CREDIT,
            true,
        )
        .unwrap();
    harness.pump_tcp(&mut client);
    assert!(harness.core.jobs.pending.is_empty());
    assert!(harness.core.tcp[&client.id].gates.is_paused(Gate::Start));
    assert!(harness.core.shared().waiting_request_bytes() > 0);

    for stream in &stalled {
        slow.link.mux_mut().stop_recv(*stream, ERR_CANCELLED);
    }
    harness.pump_tcp(&mut slow);
    assert_eq!(
        harness.read_tcp_reply(&mut client, feed),
        Reply::Bytes(build_reply(OUTCOME_OK, CONTENT_UTF8, 0, b"feed"))
    );
}

#[test]
fn a_reply_is_counted_before_the_reservation_of_its_request_goes() {
    let router = Router::new().action("/grow", |req| {
        Ok(RouteReply::bytes(vec![7u8; 2 * req.body().len()]))
    });
    let mut harness = Harness::with_router(ServerLimits::default(), router);
    let body = vec![1u8; 100_000];
    let mut client =
        harness.connect_quic(build_client_quic_config(None, Arc::new(SystemClock)).unwrap());
    harness.hold_jobs = true;
    let stream = harness.send_quic(
        &mut client,
        &build_upload(WIRE_OP_ACTION, b"/grow", &body),
        true,
    );
    let Some(Job::Router(job)) = harness.core.poll_job() else {
        panic!("the complete upload is a router job");
    };
    let before = harness.core.shared().memory_used();
    assert!(before >= body.len(), "{before}");
    let completion = job.start().unwrap().run(harness.now, &harness.ready);
    let reply_len = 2 * body.len();
    let after = harness.core.shared().memory_used();
    assert!(
        after >= reply_len && after < reply_len + body.len(),
        "{after}"
    );
    harness.core.handle_completion(completion, harness.now);
    assert!(harness.core.shared().memory_used() >= reply_len);
    harness.hold_jobs = false;
    harness.pump_quic(&mut client);
    let Reply::Bytes(reply) = client.read(stream) else {
        panic!("the reply arrives");
    };
    assert_eq!(reply.len(), RESPONSE_SIZE + reply_len);
}

#[test]
fn a_router_reply_passes_to_its_peer_without_a_second_count_on_the_share_of_its_ip() {
    let limits = ServerLimits {
        max_memory_bytes: 64 << 20,
        ..ServerLimits::default()
    };
    let ip_cap = build_shared(limits.max_memory_bytes).rules().ip_cap;
    let reply_len = ip_cap * 5 / 8;
    assert!(reply_len <= MAX_SQE_RECV_LEN as usize);
    let router = Router::new().query("/big", move |_| Ok(RouteReply::bytes(vec![7u8; reply_len])));
    let mut poll = Poll::new().unwrap();
    let mut harness = Harness::with_router(limits, router);
    let waker = Waker::new(poll.registry(), Token(1)).unwrap();
    harness.core.shared().register_wakers(vec![Arc::new(waker)]);
    let mut client =
        harness.connect_quic(build_client_quic_config(None, Arc::new(SystemClock)).unwrap());
    harness.hold_jobs = true;
    harness.send_quic(
        &mut client,
        &build_request(WIRE_OP_QUERY, b"", b"/big", b"", 0),
        true,
    );
    let Some(Job::Router(job)) = harness.core.poll_job() else {
        panic!("the query is a router job");
    };
    let completion = job.start().unwrap().run(harness.now, &harness.ready);

    // A full share on another IP arms the wake that a release crossing the share of the client would fire
    let mut full_ip = harness
        .core
        .shared()
        .admit_tcp(IpKey::V4(9), harness.now)
        .unwrap();
    full_ip.sync_memory(ip_cap, 0);
    assert!(
        harness
            .core
            .shared()
            .should_pause_for_memory(full_ip.ip_counters())
    );
    has_woken(&mut poll);
    harness.core.handle_completion(completion, harness.now);
    assert!(harness.core.shared().memory_used() >= ip_cap + reply_len);
    assert!(
        !has_woken(&mut poll),
        "a reply counted twice crosses the share of its IP"
    );
}

#[test]
fn a_router_reply_past_one_chunk_stays_counted_whole_while_its_client_reads_it_on_both_transports()
{
    for reply_len in [RESPONSE_CHUNK_SIZE, 1 << 20] {
        let router =
            Router::new().query("/big", move |_| Ok(RouteReply::bytes(vec![7u8; reply_len])));
        let mut harness = Harness::with_router(ServerLimits::default(), router);
        let request = build_request(WIRE_OP_QUERY, b"", b"/big", b"", 0);
        let expected = build_unary_ok(&vec![7u8; reply_len]);

        // The window of a client holds 512 KiB, so the server keeps the rest of a larger reply until the client reads
        let mut quic =
            harness.connect_quic(build_client_quic_config(None, Arc::new(SystemClock)).unwrap());
        let stream = quic.write(&request, true);
        let mut received = Vec::new();
        loop {
            let before = received.len();
            harness.pump_quic(&mut quic);
            if quic.drain_available(stream, &mut received) {
                break;
            }
            assert!(
                received.len() > before,
                "the reply stalls at {before} bytes"
            );
            assert_counted_whole(&harness, reply_len);
        }
        assert_eq!(received, expected);
        harness.now += Duration::from_millis(30);
        quic.connection.handle_timeout(harness.now);
        harness.pump_quic(&mut quic);
        assert_eq!(harness.core.shared().memory_used(), 0);
        assert_eq!(harness.core.shared().collect_counters().ip_memory(), 0);

        let mut tcp = harness.connect_tcp();
        let stream = tcp
            .link
            .mux_mut()
            .open_stream(request, MUX_FILE_INITIAL_CREDIT, true)
            .unwrap();
        let mut received = Vec::new();
        loop {
            let (bytes, is_fin) = read_tcp_stream(&mut harness, &mut tcp, stream);
            assert!(
                !bytes.is_empty(),
                "the reply stalls at {} bytes",
                received.len()
            );
            received.extend(bytes);
            if is_fin {
                break;
            }
            assert_counted_whole(&harness, reply_len);
        }
        assert_eq!(received, expected);
        assert_eq!(harness.core.shared().memory_used(), 0);
        assert_eq!(harness.core.shared().collect_counters().ip_memory(), 0);
    }
}

#[test]
fn an_action_with_a_body_at_a_full_memory_counter_answers_busy_at_once_on_both_transports() {
    let upload = build_upload(WIRE_OP_ACTION, b"/grow", &[1u8; 1024]);
    for transport in [Transport::Quic, Transport::Tcp] {
        let router = Router::new().action("/grow", |_| Ok(RouteReply::text("grown")));
        let mut harness = Harness::with_router(ServerLimits::default(), router);
        assert_eq!(
            ask_at_full_memory(&mut harness, transport, &upload, upload.len() - 1024),
            Reply::Bytes(build_gateway_error(TRANSPORT_ERR_BUSY)),
            "{transport:?}"
        );
    }
}

#[test]
fn a_head_cut_short_at_a_full_memory_counter_closes_its_connection_at_the_header_deadline_on_both_transports()
 {
    let open = build_open(b"/hello", 0);
    for transport in [Transport::Quic, Transport::Tcp] {
        let mut harness = Harness::new();
        let start = harness.now;
        let _filler = send_at_full_memory(&mut harness, transport, &open[..10]);
        harness
            .core
            .handle_timeout(start + HEADER_TIMEOUT - Duration::from_secs(1));
        assert!(is_connected(&harness, transport), "{transport:?}");
        harness.core.handle_timeout(start + HEADER_TIMEOUT);
        assert!(!is_connected(&harness, transport), "{transport:?}");
    }
}

#[test]
fn a_request_that_needs_no_memory_answers_at_once_at_a_full_memory_counter_on_both_transports() {
    let requests = [
        build_open(b"/hello", 0),
        build_request(WIRE_OP_LIST_APPS, b"", b"", b"", 0),
        build_request(WIRE_OP_QUERY, b"absent", b"/a.bin", b"", 0),
    ];
    for transport in [Transport::Quic, Transport::Tcp] {
        let mut harness = Harness::new();
        for request in &requests {
            let free = harness.ask(transport, request);
            assert!(matches!(free, Reply::Bytes(_)), "{transport:?}");
            assert_eq!(
                ask_at_full_memory(&mut harness, transport, request, request.len()),
                free,
                "{transport:?}"
            );
        }
    }
}

#[test]
fn a_reserved_body_finishes_beside_eight_streams_that_sent_a_head_and_64_kib_at_a_full_memory_counter_on_both_transports()
 {
    let body = vec![9u8; 256 * 1024];
    let upload = build_upload(WIRE_OP_ACTION, b"/up", &body);
    let head_len = upload.len() - body.len();
    let first = head_len + 64 * 1024;
    let refused = build_upload(WIRE_OP_ACTION, b"/up", &vec![8u8; 1 << 20]);
    let refused_head_len = refused.len() - (1 << 20);
    for transport in [Transport::Quic, Transport::Tcp] {
        let router = Router::new().action("/up", |req| {
            Ok(RouteReply::text(req.body().len().to_string()))
        });
        let mut harness = Harness::with_router(ServerLimits::default(), router);
        let reply = match transport {
            Transport::Quic => {
                let config = build_client_quic_config(None, Arc::new(SystemClock)).unwrap();
                let mut client = harness.connect_quic(config);
                let stream = harness.send_quic(&mut client, &upload[..first], false);
                let _filler = fill_memory(&harness);
                for _ in 0..8 {
                    let refused_stream = client.connection.streams().open(Dir::Bi).unwrap();
                    let _ = client
                        .connection
                        .send_stream(refused_stream)
                        .write(&refused);
                }
                harness.pump_quic(&mut client);
                harness.write_quic(&mut client, stream, &upload[first..], true);
                client.read(stream)
            }
            Transport::Tcp => {
                let mut client = harness.connect_tcp();
                let mux = client.link.mux_mut();
                let stream = mux
                    .open_stream(upload[..head_len].to_vec(), MUX_FILE_INITIAL_CREDIT, false)
                    .unwrap();
                mux.send_data(
                    stream,
                    Bytes::copy_from_slice(&upload[head_len..first]),
                    false,
                );
                harness.pump_tcp(&mut client);
                let _filler = fill_memory(&harness);
                for _ in 0..8 {
                    let mux = client.link.mux_mut();
                    let refused_stream = mux
                        .open_stream(
                            refused[..refused_head_len].to_vec(),
                            MUX_FILE_INITIAL_CREDIT,
                            false,
                        )
                        .unwrap();
                    mux.send_data(
                        refused_stream,
                        Bytes::copy_from_slice(&refused[refused_head_len..]),
                        false,
                    );
                }
                harness.pump_tcp(&mut client);
                client.link.mux_mut().send_data(
                    stream,
                    Bytes::copy_from_slice(&upload[first..]),
                    true,
                );
                harness.read_tcp_reply(&mut client, stream)
            }
        };
        assert_eq!(
            reply,
            Reply::Bytes(build_reply(OUTCOME_OK, CONTENT_UTF8, 0, b"262144")),
            "{transport:?}"
        );
    }
}

pub(super) fn assert_counted_whole(harness: &Harness, len: usize) {
    let used = harness.core.shared().memory_used();
    let ip_used = harness.core.shared().collect_counters().ip_memory();
    assert!(
        used >= len && ip_used >= len,
        "{used} B counted and {ip_used} B on the IP for a body of {len} B"
    );
}

pub(super) fn has_woken(poll: &mut Poll) -> bool {
    let mut events = Events::with_capacity(4);
    poll.poll(&mut events, Some(Duration::ZERO)).unwrap();
    !events.is_empty()
}

#[derive(Debug, Default)]
struct WalkReport {
    stuck_states: usize,
    honest_refusals: usize,
    peak_under_half: usize,
    peak: usize,
}

#[derive(Copy, Clone, Debug)]
enum Phase {
    Absent,
    Waiting(u8),
    Passed(u8),
    Running(u8),
    Charged { body: u8, reply: u8 },
    Draining(u8),
    Done,
}

impl Phase {
    fn code(self) -> usize {
        let replies = UNIT_REPLIES.len();
        match self {
            Self::Absent => 0,
            Self::Waiting(body) => 1 + usize::from(body),
            Self::Passed(body) => 4 + usize::from(body),
            Self::Running(body) => 7 + usize::from(body),
            Self::Charged { body, reply } => 10 + replies * usize::from(body) + usize::from(reply),
            Self::Draining(reply) => 19 + usize::from(reply),
            Self::Done => 22,
        }
    }
}

/// A small model of requests to routes over the two rules and the budget of router jobs, a head of one unit, the
/// bodies and replies above, and two IPs that the requests take in turn. A router thread runs the re-check, the charge
/// of the reply and the drop of the request as three events, so the jobs of several threads interleave.
#[rustfmt::skip]
#[derive(Copy, Clone)]
struct RequestWalk {
    rules            : MemoryRules,
    bodies           : &'static [usize],
    has_paused_heads : bool,
    gate             : fn(usize, usize, usize) -> bool,
    budget           : fn(usize, usize, usize, usize) -> bool,
}

impl RequestWalk {
    fn run(&self) -> WalkReport {
        let mut report = WalkReport::default();
        let first = [Phase::Absent; MODEL_REQUESTS];
        let mut seen = vec![false; 1 << (PHASE_BITS * MODEL_REQUESTS)];
        seen[encode_state(&first, Phase::code)] = true;
        let mut stack = vec![first];
        while let Some(state) = stack.pop() {
            let counters = ModelCounters::count(&state, self.bodies);
            self.check(&state, &counters, &mut report);
            for next in self.find_successors(&state, &counters, &mut report) {
                let index = encode_state(&next, Phase::code);
                if !seen[index] {
                    seen[index] = true;
                    stack.push(next);
                }
            }
        }
        report
    }

    fn passes(&self, counters: &ModelCounters, ip: usize, extra: usize) -> bool {
        (self.gate)(counters.used, counters.waiting + extra, self.rules.cap)
            && (self.gate)(
                counters.ip_used[ip],
                counters.ip_waiting[ip] + extra,
                self.rules.ip_cap,
            )
    }

    fn admits_job(&self, counters: &ModelCounters) -> bool {
        (self.budget)(
            counters.used,
            counters.jobs,
            UNIT_LARGEST_REPLY,
            self.rules.cap,
        )
    }

    fn check(&self, state: &[Phase], counters: &ModelCounters, report: &mut WalkReport) {
        let is_past_empty = state.iter().all(|phase| {
            !matches!(
                phase,
                Phase::Passed(_) | Phase::Running(_) | Phase::Charged { .. } | Phase::Draining(_)
            )
        });
        let mut waiting = state
            .iter()
            .enumerate()
            .filter(|(_, phase)| matches!(phase, Phase::Waiting(_)))
            .peekable();
        if is_past_empty
            && waiting.peek().is_some()
            && !waiting.any(|(index, _)| {
                self.passes(counters, index % MODEL_IPS, 0) && self.admits_job(counters)
            })
        {
            report.stuck_states += 1;
        }
        if counters.waiting <= self.rules.cap / 2 {
            report.peak_under_half = report.peak_under_half.max(counters.used);
        }
        report.peak = report.peak.max(counters.used);
    }

    fn find_successors(
        &self,
        state: &[Phase; MODEL_REQUESTS],
        counters: &ModelCounters,
        report: &mut WalkReport,
    ) -> Vec<[Phase; MODEL_REQUESTS]> {
        let mut next = Vec::new();
        let mut moved = |index: usize, phase: Phase| {
            let mut changed = *state;
            changed[index] = phase;
            next.push(changed);
        };
        for (index, &phase) in state.iter().enumerate() {
            let ip = index % MODEL_IPS;
            match phase {
                Phase::Absent => {
                    let is_paused = counters.used >= self.rules.cap
                        || counters.ip_used[ip] >= self.rules.ip_cap;
                    if is_paused && !self.has_paused_heads {
                        continue;
                    }
                    for (body_index, &body) in self.bodies.iter().enumerate() {
                        let fits = self.rules.body_fits(
                            counters.used + UNIT_HEAD,
                            counters.waiting + UNIT_HEAD,
                            counters.ip_used[ip] + UNIT_HEAD,
                            body,
                        );
                        if fits {
                            moved(index, Phase::Waiting(body_index as u8));
                        } else {
                            if counters.used == 0 && UNIT_HEAD + body <= self.rules.cap {
                                report.honest_refusals += 1;
                            }
                            moved(index, Phase::Done);
                        }
                    }
                }
                Phase::Waiting(body_index) => {
                    if self.passes(counters, ip, 0) && self.admits_job(counters) {
                        moved(index, Phase::Passed(body_index));
                    }
                    moved(index, Phase::Done);
                }
                Phase::Passed(body_index) => {
                    if counters.running == MODEL_ROUTER_THREADS {
                        continue;
                    }
                    let size = UNIT_HEAD + self.bodies[usize::from(body_index)];
                    if self.passes(counters, ip, size) {
                        moved(index, Phase::Running(body_index));
                    } else {
                        moved(index, Phase::Done);
                    }
                }
                Phase::Running(body) => {
                    for reply in 0..UNIT_REPLIES.len() as u8 {
                        moved(index, Phase::Charged { body, reply });
                    }
                }
                Phase::Charged { reply, .. } => moved(index, Phase::Draining(reply)),
                Phase::Draining(_) => moved(index, Phase::Done),
                Phase::Done => {}
            }
        }
        next
    }
}

#[rustfmt::skip]
#[derive(Default)]
struct ModelCounters {
    used       : usize,
    waiting    : usize,
    ip_used    : [usize; MODEL_IPS],
    ip_waiting : [usize; MODEL_IPS],
    jobs       : usize,
    running    : usize,
}

impl ModelCounters {
    fn count(state: &[Phase], bodies: &[usize]) -> Self {
        let mut counters = Self::default();
        for (index, phase) in state.iter().enumerate() {
            let ip = index % MODEL_IPS;
            let request = |body: u8| UNIT_HEAD + bodies[usize::from(body)];
            let (used, waiting) = match *phase {
                Phase::Waiting(body) => (request(body), request(body)),
                Phase::Passed(body) | Phase::Running(body) => (request(body), 0),
                Phase::Charged { body, reply } => {
                    (request(body) + UNIT_REPLIES[usize::from(reply)], 0)
                }
                Phase::Draining(reply) => (UNIT_REPLIES[usize::from(reply)], 0),
                Phase::Absent | Phase::Done => (0, 0),
            };
            let is_running = matches!(phase, Phase::Running(_) | Phase::Charged { .. });
            let is_job = is_running || matches!(phase, Phase::Passed(_));
            counters.used += used;
            counters.waiting += waiting;
            counters.ip_used[ip] += used;
            counters.ip_waiting[ip] += waiting;
            counters.jobs += usize::from(is_job);
            counters.running += usize::from(is_running);
        }
        counters
    }
}

#[derive(Copy, Clone, Debug)]
enum FilePhase {
    Absent,
    Waiting,
    Reading { left: u8, is_held: bool },
    Done,
}

impl FilePhase {
    fn code(self) -> usize {
        match self {
            Self::Absent => 0,
            Self::Waiting => 1,
            Self::Reading { left, is_held } => 2 + 2 * usize::from(left) + usize::from(is_held),
            Self::Done => 8,
        }
    }
}

/// A small model of static files, routes of one unit that wait for one of two file slots, and files of three chunks
/// of two units each, read one chunk at a time.
#[derive(Copy, Clone)]
struct FileWalk {
    cap: usize,
    has_paused_heads: bool,
    reads_whole_counter: bool,
}

impl FileWalk {
    fn run(&self) -> usize {
        let first = [FilePhase::Absent; MODEL_REQUESTS];
        let mut seen = vec![false; 1 << (PHASE_BITS * MODEL_REQUESTS)];
        seen[encode_state(&first, FilePhase::code)] = true;
        let mut stack = vec![first];
        let mut stuck_states = 0;
        while let Some(state) = stack.pop() {
            let (moves, arrivals) = self.find_successors(&state);
            let is_busy = state
                .iter()
                .any(|phase| matches!(phase, FilePhase::Waiting | FilePhase::Reading { .. }));
            if is_busy && moves.is_empty() {
                stuck_states += 1;
            }
            for next in moves.into_iter().chain(arrivals) {
                let index = encode_state(&next, FilePhase::code);
                if !seen[index] {
                    seen[index] = true;
                    stack.push(next);
                }
            }
        }
        stuck_states
    }

    fn find_successors(
        &self,
        state: &[FilePhase; MODEL_REQUESTS],
    ) -> (
        Vec<[FilePhase; MODEL_REQUESTS]>,
        Vec<[FilePhase; MODEL_REQUESTS]>,
    ) {
        let mut used = 0;
        let mut waiting = 0;
        let mut slots = 0;
        for phase in state {
            match *phase {
                FilePhase::Waiting => {
                    used += UNIT_HEAD;
                    waiting += UNIT_HEAD;
                }
                FilePhase::Reading { is_held, .. } => {
                    slots += 1;
                    if is_held {
                        used += UNIT_CHUNK;
                    }
                }
                FilePhase::Absent | FilePhase::Done => {}
            }
        }
        let gate_open = gate_passes(used, waiting, self.cap);
        let reads_next = if self.reads_whole_counter {
            used < self.cap
        } else {
            gate_open
        };
        let mut moves = Vec::new();
        let mut arrivals = Vec::new();
        for (index, &phase) in state.iter().enumerate() {
            let mut changed = *state;
            match phase {
                FilePhase::Absent => {
                    if used < self.cap || self.has_paused_heads {
                        changed[index] = FilePhase::Waiting;
                        arrivals.push(changed);
                    }
                }
                FilePhase::Waiting => {
                    if gate_open && slots < FILE_SLOTS {
                        changed[index] = FilePhase::Reading {
                            left: FILE_CHUNKS - 1,
                            is_held: true,
                        };
                        moves.push(changed);
                    }
                }
                FilePhase::Reading { left, is_held } => {
                    if is_held {
                        changed[index] = FilePhase::Reading {
                            left,
                            is_held: false,
                        };
                        moves.push(changed);
                    } else if left == 0 {
                        changed[index] = FilePhase::Done;
                        moves.push(changed);
                    } else if reads_next {
                        changed[index] = FilePhase::Reading {
                            left: left - 1,
                            is_held: true,
                        };
                        moves.push(changed);
                    }
                }
                FilePhase::Done => {}
            }
        }
        (moves, arrivals)
    }
}

#[derive(Copy, Clone, Debug)]
enum SocketPhase {
    Absent,
    Waiting(u8),
    Sent(u8),
    Reading { left: u8, is_held: bool },
    Done,
}

impl SocketPhase {
    fn code(self) -> usize {
        match self {
            Self::Absent => 0,
            Self::Waiting(body) => 1 + usize::from(body),
            Self::Sent(body) => 4 + usize::from(body),
            Self::Reading { left, is_held } => 7 + 2 * usize::from(left) + usize::from(is_held),
            Self::Done => 15,
        }
    }
}

/// The walk with file slots, with requests of one IP that carry a body, wait for a socket slot and keep their head and
/// body counted past the gate until the head of their response.
#[derive(Copy, Clone)]
struct SocketWalk {
    rules: MemoryRules,
    has_paused_heads: bool,
    is_head_gated: bool,
}

impl SocketWalk {
    fn run(&self) -> usize {
        let first = [SocketPhase::Absent; MODEL_REQUESTS];
        let mut seen = vec![false; 1 << (PHASE_BITS * MODEL_REQUESTS)];
        seen[encode_state(&first, SocketPhase::code)] = true;
        let mut stack = vec![first];
        let mut stuck_states = 0;
        while let Some(state) = stack.pop() {
            let (moves, arrivals) = self.find_successors(&state);
            let is_busy = state.iter().any(|phase| {
                matches!(
                    phase,
                    SocketPhase::Waiting(_) | SocketPhase::Sent(_) | SocketPhase::Reading { .. }
                )
            });
            if is_busy && moves.is_empty() {
                stuck_states += 1;
            }
            for next in moves.into_iter().chain(arrivals) {
                let index = encode_state(&next, SocketPhase::code);
                if !seen[index] {
                    seen[index] = true;
                    stack.push(next);
                }
            }
        }
        stuck_states
    }

    fn find_successors(
        &self,
        state: &[SocketPhase; MODEL_REQUESTS],
    ) -> (
        Vec<[SocketPhase; MODEL_REQUESTS]>,
        Vec<[SocketPhase; MODEL_REQUESTS]>,
    ) {
        let mut used = 0;
        let mut waiting = 0;
        let mut slots = 0;
        for phase in state {
            match *phase {
                SocketPhase::Waiting(body) => {
                    used += UNIT_HEAD + UNIT_BODIES[usize::from(body)];
                    waiting += UNIT_HEAD + UNIT_BODIES[usize::from(body)];
                }
                SocketPhase::Sent(body) => {
                    used += UNIT_HEAD + UNIT_BODIES[usize::from(body)];
                    slots += 1;
                }
                SocketPhase::Reading { is_held, .. } => {
                    slots += 1;
                    if is_held {
                        used += UNIT_CHUNK;
                    }
                }
                SocketPhase::Absent | SocketPhase::Done => {}
            }
        }
        let gate_open = gate_passes(used, waiting, self.rules.cap)
            && gate_passes(used, waiting, self.rules.ip_cap);
        let mut moves = Vec::new();
        let mut arrivals = Vec::new();
        for (index, &phase) in state.iter().enumerate() {
            let moved = |next: SocketPhase, into: &mut Vec<[SocketPhase; MODEL_REQUESTS]>| {
                let mut changed = *state;
                changed[index] = next;
                into.push(changed);
            };
            match phase {
                SocketPhase::Absent => {
                    let is_paused = used >= self.rules.cap || used >= self.rules.ip_cap;
                    if is_paused && !self.has_paused_heads {
                        continue;
                    }
                    for (body_index, &body) in UNIT_BODIES.iter().enumerate() {
                        let fits = self.rules.body_fits(
                            used + UNIT_HEAD,
                            waiting + UNIT_HEAD,
                            used + UNIT_HEAD,
                            body,
                        );
                        let next = if fits {
                            SocketPhase::Waiting(body_index as u8)
                        } else {
                            SocketPhase::Done
                        };
                        moved(next, &mut arrivals);
                    }
                }
                SocketPhase::Waiting(body) => {
                    if gate_open && slots < SOCKET_SLOTS {
                        moved(SocketPhase::Sent(body), &mut moves);
                    }
                }
                SocketPhase::Sent(_) => {
                    if !self.is_head_gated || gate_open {
                        let reading = SocketPhase::Reading {
                            left: FILE_CHUNKS,
                            is_held: false,
                        };
                        moved(reading, &mut moves);
                    }
                }
                SocketPhase::Reading { left, is_held } => {
                    if is_held {
                        moved(
                            SocketPhase::Reading {
                                left,
                                is_held: false,
                            },
                            &mut moves,
                        );
                    } else if left == 0 {
                        moved(SocketPhase::Done, &mut moves);
                    } else if gate_open {
                        moved(
                            SocketPhase::Reading {
                                left: left - 1,
                                is_held: true,
                            },
                            &mut moves,
                        );
                    }
                }
                SocketPhase::Done => {}
            }
        }
        (moves, arrivals)
    }
}

/// Holds the memory counter at its cap with waiting bytes of no peer, the way reserved uploads of other clients hold
/// it, so the rule of the gates stays open while every read before a gate meets the full counter.
fn fill_memory(harness: &Harness) -> MemoryGuard {
    let shared = harness.core.shared();
    shared.charge_waiting(None, shared.rules().cap)
}

/// Asks `request` on a connection made before the counter fills, since a full counter refuses new connections.
fn ask_at_full_memory(
    harness: &mut Harness,
    transport: Transport,
    request: &[u8],
    head_len: usize,
) -> Reply {
    match transport {
        Transport::Quic => {
            let config = build_client_quic_config(None, Arc::new(SystemClock)).unwrap();
            let mut client = harness.connect_quic(config);
            let _filler = fill_memory(harness);
            harness.ask_quic(&mut client, request)
        }
        Transport::Tcp => {
            let mut client = harness.connect_tcp();
            let _filler = fill_memory(harness);
            let is_head_only = head_len == request.len();
            let mux = client.link.mux_mut();
            let stream = mux
                .open_stream(
                    request[..head_len].to_vec(),
                    MUX_FILE_INITIAL_CREDIT,
                    is_head_only,
                )
                .unwrap();
            if !is_head_only {
                mux.send_data(stream, Bytes::copy_from_slice(&request[head_len..]), true);
            }
            harness.read_tcp_reply(&mut client, stream)
        }
    }
}

/// Sends `part` on a new stream of a connection made before the counter fills, and returns the guard that holds the
/// counter full for as long as the row keeps it.
fn send_at_full_memory(harness: &mut Harness, transport: Transport, part: &[u8]) -> MemoryGuard {
    match transport {
        Transport::Quic => {
            let config = build_client_quic_config(None, Arc::new(SystemClock)).unwrap();
            let mut client = harness.connect_quic(config);
            let filler = fill_memory(harness);
            let stream = client.connection.streams().open(Dir::Bi).unwrap();
            client.connection.send_stream(stream).write(part).unwrap();
            harness.pump_quic(&mut client);
            filler
        }
        Transport::Tcp => {
            let mut client = harness.connect_tcp();
            let filler = fill_memory(harness);
            client
                .link
                .mux_mut()
                .open_stream(part.to_vec(), MUX_FILE_INITIAL_CREDIT, false)
                .unwrap();
            harness.pump_tcp(&mut client);
            filler
        }
    }
}

fn is_connected(harness: &Harness, transport: Transport) -> bool {
    match transport {
        Transport::Quic => harness
            .core
            .quic
            .values()
            .any(|peer| !peer.connection.is_closed()),
        Transport::Tcp => !harness.core.tcp.is_empty(),
    }
}

fn encode_state<P: Copy>(state: &[P], code: fn(P) -> usize) -> usize {
    state
        .iter()
        .fold(0, |index, &phase| (index << PHASE_BITS) | code(phase))
}

fn build_shared(max_memory_bytes: usize) -> Arc<SharedLimits> {
    let limits = ServerLimits {
        max_memory_bytes,
        ..ServerLimits::default()
    };
    SharedLimits::new(limits, &build_test_sizing(&limits), NOW + 3600, NOW)
}

fn build_shared_with_polls(limits: ServerLimits) -> (Vec<Poll>, Arc<SharedLimits>) {
    let polls: Vec<Poll> = (0..2).map(|_| Poll::new().unwrap()).collect();
    let shared = SharedLimits::new(limits, &build_test_sizing(&limits), NOW + 3600, NOW);
    shared.register_wakers(
        polls
            .iter()
            .enumerate()
            .map(|(index, poll)| Arc::new(Waker::new(poll.registry(), Token(index + 1)).unwrap()))
            .collect(),
    );
    (polls, shared)
}
