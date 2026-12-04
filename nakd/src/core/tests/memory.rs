use std::time::Duration;

use mio::{Events, Poll, Token, Waker};
use quinn_proto::Dir;

use nak_abi::wire::{MAX_SQE_RECV_LEN, MAX_SQE_SEND_BYTES_PER_FRAME};

use super::hostile::{drain_server_flight, feed_client_packets};
use super::streams::read_tcp_stream;
use super::upstreams::{Client, Key, Link, Seen};
use super::*;
use crate::limits::{
    HEADER_TIMEOUT, MemoryRules, REJECTION_SUMMARY_INTERVAL, fits_router_reserved, gate_passes,
    job_passes,
};
use crate::router::{Reply as RouteReply, RouteBound};
use crate::test_support::NOW;

const ROUTER_REPLY: usize = 1 << 20;
const UNIT_HEAD: usize = 1;
const UNIT_BODIES: [usize; 3] = [0, 2, 6];
const UNIT_REPLIES: [usize; 3] = [0, 2, 6];
const UNIT_LARGEST_REPLY: usize = 6;
const UNIT_CHUNK: usize = 2;
const UNIT_BOUNDS: [usize; 2] = [UNIT_CHUNK, 8];
const UNIT_FLOOR: usize = 6 + UNIT_CHUNK;
const MODEL_REQUESTS: usize = 4;
const MODEL_IPS: usize = 2;
const MODEL_ROUTER_THREADS: usize = 2;
const MODEL_DEPTH: usize = 3;
const FILE_CHUNKS: u8 = 3;
const FILE_SLOTS: usize = 2;
const SOCKET_SLOTS: usize = 2;
const PHASE_BITS: usize = 5;
const JOB_CODES: usize = UNIT_BODIES.len() * UNIT_BOUNDS.len();
const PARKED_CODE: usize = 1 + UNIT_BODIES.len();
const PASSED_CODE: usize = PARKED_CODE + UNIT_BODIES.len();
const RUNNING_CODE: usize = PASSED_CODE + JOB_CODES;
const REPLIED_CODE: usize = RUNNING_CODE + JOB_CODES;
const DRAINING_CODE: usize = REPLIED_CODE + JOB_CODES * UNIT_REPLIES.len();
const PHASE_CODES: usize = DRAINING_CODE + UNIT_REPLIES.len() + 1;

#[test]
fn a_walk_of_every_state_finds_a_passing_request_a_bounded_peak_and_no_refused_honest_body() {
    let excess = (UNIT_LARGEST_REPLY - UNIT_CHUNK) * MODEL_DEPTH;
    let largest_bound = UNIT_BOUNDS[UNIT_BOUNDS.len() - 1];
    let mut stuck_without_alone_arm = 0;
    let mut peaks_past_without_reservation = 0;
    let mut whole_counter_stuck = 0;
    let mut refusals_without_floor = 0;
    for cap in 2..=28 {
        for has_share in [false, true] {
            for has_paused_heads in [false, true] {
                for first_bucket in [0, 1] {
                    let scaled = if has_share { cap / 4 } else { cap };
                    let walk = RequestWalk {
                        rules: MemoryRules::new(cap, scaled, UNIT_FLOOR),
                        bodies: &UNIT_BODIES,
                        has_paused_heads,
                        first_bucket,
                        is_reserving: true,
                        pass: job_passes,
                    };
                    let row = format!(
                        "cap {cap} share {has_share} heads through the pause {has_paused_heads} first bound {}",
                        UNIT_BOUNDS[usize::from(first_bucket)]
                    );
                    let report = walk.run();
                    assert_eq!(report.stuck_states, 0, "{row}");
                    assert_eq!(report.honest_refusals, 0, "{row}");
                    let can_park = UNIT_BODIES.iter().any(|&body| {
                        body > 0 && !walk.rules.is_request_too_large(UNIT_HEAD + body)
                    });
                    if can_park {
                        assert!(report.parked_states > 0, "{row}");
                    }
                    let paused_heads = if has_paused_heads { UNIT_HEAD } else { 0 };
                    let alone = if largest_bound >= cap / 2 {
                        largest_bound
                    } else {
                        0
                    };
                    let jobs_alone = RequestWalk {
                        bodies: &[0],
                        ..walk
                    };
                    let peak = jobs_alone.run().peak_under_half;
                    assert!(peak <= cap + paused_heads + excess + alone, "{row} {peak}");
                    if cap >= 2 * largest_bound {
                        let transitions = if first_bucket == 0 { excess } else { 0 };
                        let ceiling = cap + walk.rules.waiting_bound + transitions;
                        assert!(report.peak <= ceiling, "{row} {report:?}");
                        if first_bucket == 1 && peaks_past_without_reservation == 0 {
                            let without_reservation = RequestWalk {
                                is_reserving: false,
                                ..walk
                            };
                            if without_reservation.run().peak > ceiling {
                                peaks_past_without_reservation += 1;
                            }
                        }
                    }
                    if stuck_without_alone_arm == 0 {
                        let without_alone_arm = RequestWalk {
                            pass: |used, waiting, cap, bound, _| {
                                gate_passes(used, waiting, cap)
                                    && gate_passes(used + bound, waiting, cap)
                            },
                            ..walk
                        };
                        stuck_without_alone_arm = without_alone_arm.run().stuck_states;
                    }
                    if whole_counter_stuck == 0 {
                        let whole_counter = RequestWalk {
                            pass: |used, _, cap, bound, is_idle| {
                                used < cap && (used + bound < cap || (bound >= cap / 2 && is_idle))
                            },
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
    }
    assert!(
        peaks_past_without_reservation > 0,
        "jobs that do not reserve pile their replies over the cap"
    );
    assert!(
        stuck_without_alone_arm > 0,
        "a pass that refuses a bound of half the cap alone holds its waiting requests"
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
fn a_release_that_opens_a_gate_over_the_cap_wakes_the_thread_of_its_head_and_a_release_of_an_address_the_threads_on_its_mask()
 {
    let (mut polls, shared) = build_shared_with_polls(ServerLimits {
        max_memory_bytes: 1024,
        ..ServerLimits::default()
    });
    let now = Instant::now();
    let mut waiting_peer = shared.admit_tcp(IpKey::V4(1), now).unwrap();
    let heads = shared.charge_waiting(waiting_peer.ip_counters(), 600);
    waiting_peer.sync_memory(600, 0);
    assert_eq!(shared.passes_memory_gates(None), Err(Refusal::Server));
    let head = park_in_server_line(&shared, 1, IpKey::V4(9), AskTest::Read);
    assert!(polls.iter_mut().all(|poll| !has_woken(poll)));
    waiting_peer.sync_memory(500, 0);
    assert!(shared.memory_used() >= 1024);
    assert_eq!(read_wakes(&mut polls), [false, true]);
    drop((head, heads));

    let (mut polls, shared) = build_shared_with_polls(ServerLimits {
        max_memory_bytes: 64 << 20,
        ..ServerLimits::default()
    });
    let mut full_ip = shared.admit_tcp(IpKey::V4(2), now).unwrap();
    let mut quiet_ip = shared.admit_tcp(IpKey::V4(3), now).unwrap();
    full_ip.sync_memory(shared.rules().ip_cap, 0);
    assert_eq!(
        shared.passes_memory_gates(full_ip.ip_counters()),
        Err(Refusal::Address)
    );
    shared.arm_address_wait(full_ip.ip_counters().unwrap(), 0);
    quiet_ip.sync_memory(4096, 0);
    quiet_ip.sync_memory(0, 0);
    assert!(polls.iter_mut().all(|poll| !has_woken(poll)));
    full_ip.sync_memory(0, 0);
    assert_eq!(read_wakes(&mut polls), [true, false]);
    assert_eq!(shared.take_ready_addresses(0), [IpKey::V4(2)]);
    assert!(shared.take_ready_addresses(1).is_empty());
}

#[test]
fn a_head_of_start_wakes_its_thread_when_a_job_ends_and_when_memory_frees_past_the_value_of_its_bound()
 {
    let (mut polls, shared) = build_shared_with_polls(ServerLimits {
        max_memory_bytes: 64 << 20,
        ..ServerLimits::default()
    });
    let cap = shared.rules().cap;
    let bound = MAX_SQE_RECV_LEN as usize;
    let mut jobs: Vec<_> = (0..2)
        .map(|_| shared.try_acquire_router_job(None, bound).unwrap())
        .collect();
    let replies: Vec<_> = jobs.iter_mut().map(|job| job.take_reply(bound)).collect();
    assert_eq!(shared.router_reserved_bytes(), cap / 2);
    assert_eq!(
        shared.try_acquire_router_job(None, bound).err(),
        Some(Refusal::Server)
    );
    let head = park_in_server_line(
        &shared,
        1,
        IpKey::V4(9),
        AskTest::Start(RouteBound::new(bound)),
    );
    assert!(polls.iter_mut().all(|poll| !has_woken(poll)));
    jobs.pop();
    assert_eq!(read_wakes(&mut polls), [false, true], "a job that ends");
    drop((head, jobs, replies));

    let mut peer = shared.admit_tcp(IpKey::V4(1), Instant::now()).unwrap();
    peer.sync_memory(cap, 0);
    let head = park_in_server_line(
        &shared,
        1,
        IpKey::V4(9),
        AskTest::Start(RouteBound::new(bound)),
    );
    peer.sync_memory(cap - bound, 0);
    assert!(
        polls.iter_mut().all(|poll| !has_woken(poll)),
        "a release that leaves no room for the bound"
    );
    peer.sync_memory(cap - bound - 1, 0);
    assert_eq!(read_wakes(&mut polls), [false, true], "memory that frees");
    drop(head);
}

#[test]
fn a_router_job_that_the_server_refuses_does_not_move_a_counter_or_wake_the_waiter_of_its_ip_or_the_head_of_start()
 {
    let (mut polls, shared) = build_shared_with_polls(ServerLimits::default());
    let now = Instant::now();
    let depth = build_test_sizing(&ServerLimits::default()).max_router_jobs;
    let peers: Vec<_> = (0..=depth as u32 + 1)
        .map(|host| shared.admit_tcp(IpKey::V4(host), now).unwrap())
        .collect();
    let (fresh, others) = peers.split_last().unwrap();
    let take = |peer: &PeerGuard| {
        (shared.router_jobs() < depth)
            .then(|| shared.try_acquire_router_job(peer.ip_counters(), STATIC_CHUNK_SIZE))
            .and_then(Result::ok)
    };
    let mut held: Vec<_> = std::iter::from_fn(|| take(&others[0])).collect();
    assert!(
        shared.router_jobs() < depth,
        "the IP refuses before the server"
    );
    for peer in &others[1..] {
        held.extend(std::iter::from_fn(|| take(peer)));
    }
    assert_eq!(shared.router_jobs(), depth);
    shared.arm_address_wait(fresh.ip_counters().unwrap(), 0);
    let head = park_in_server_line(
        &shared,
        1,
        IpKey::V4(depth as u32 + 2),
        AskTest::Start(RouteBound::new(STATIC_CHUNK_SIZE)),
    );
    for poll in &mut polls {
        has_woken(poll);
    }
    let before = shared.collect_counters();
    let refused = shared.try_acquire_router_job(fresh.ip_counters(), STATIC_CHUNK_SIZE);
    assert!(refused.is_err());
    assert_eq!(shared.collect_counters(), before);
    assert!(polls.iter_mut().all(|poll| !has_woken(poll)));
    drop((head, held));
}

#[test]
fn a_reply_moves_out_of_the_reservation_of_its_slot_and_only_its_excess_is_charged() {
    let shared = build_shared(64 << 20);
    let now = Instant::now();
    let small_peer = shared.admit_tcp(IpKey::V4(1), now).unwrap();
    let large_peer = shared.admit_tcp(IpKey::V4(2), now).unwrap();
    let start = shared.collect_counters();
    let read = |peer: &PeerGuard| {
        let ip = peer.ip_counters().unwrap().memory();
        (shared.memory_used(), ip)
    };

    let mut small = shared
        .try_acquire_router_job(small_peer.ip_counters(), STATIC_CHUNK_SIZE)
        .unwrap();
    let reserved = read(&small_peer);
    let small_reply = small.take_reply(1000);
    assert_eq!(read(&small_peer), reserved);

    let mut large = shared
        .try_acquire_router_job(large_peer.ip_counters(), STATIC_CHUNK_SIZE)
        .unwrap();
    let (used, ip_used) = read(&large_peer);
    let large_reply = large.take_reply(1 << 20);
    let excess = (1 << 20) - STATIC_CHUNK_SIZE;
    assert_eq!(read(&large_peer), (used + excess, ip_used + excess));

    drop((small_reply, small, large_reply, large));
    assert_eq!(shared.collect_counters(), start);
}

#[test]
fn a_job_at_the_cap_of_its_ip_wakes_the_thread_on_the_mask_of_its_ip_when_its_ip_frees_a_slot() {
    let (mut polls, shared) = build_shared_with_polls(ServerLimits::default());
    let busy = shared.admit_tcp(IpKey::V4(1), Instant::now()).unwrap();
    let held = shared
        .try_acquire_router_job(busy.ip_counters(), STATIC_CHUNK_SIZE)
        .unwrap();
    assert_eq!(
        shared
            .try_acquire_router_job(busy.ip_counters(), STATIC_CHUNK_SIZE)
            .err(),
        Some(Refusal::Address)
    );
    shared.arm_address_wait(busy.ip_counters().unwrap(), 1);
    assert!(polls.iter_mut().all(|poll| !has_woken(poll)));
    drop(held);
    assert_eq!(read_wakes(&mut polls), [false, true]);
    assert_eq!(shared.take_ready_addresses(1), [IpKey::V4(1)]);
}

#[test]
fn a_job_of_16_mib_that_the_memory_of_its_address_holds_wakes_the_thread_on_its_mask_when_its_address_frees_memory()
 {
    let (mut polls, shared) = build_shared_with_polls(ServerLimits::default());
    let bound = MAX_SQE_RECV_LEN as usize;
    let mut busy = shared.admit_tcp(IpKey::V4(1), Instant::now()).unwrap();
    busy.sync_memory(shared.rules().ip_cap - bound + 1, 0);
    assert_eq!(
        shared
            .try_acquire_router_job(busy.ip_counters(), bound)
            .err(),
        Some(Refusal::Address)
    );
    shared.arm_address_wait(busy.ip_counters().unwrap(), 1);
    assert_eq!(read_wakes(&mut polls), [false, false]);
    busy.sync_memory(0, 0);
    assert_eq!(read_wakes(&mut polls), [false, true]);
    assert_eq!(shared.take_ready_addresses(1), [IpKey::V4(1)]);
    assert!(
        shared
            .try_acquire_router_job(busy.ip_counters(), bound)
            .is_ok()
    );
}

#[test]
fn a_body_fits_the_global_cap_and_the_share_of_its_ip_exactly_and_an_upload_beside_two_chunks_waits_for_them()
 {
    let now = Instant::now();
    let (mut polls, shared) = build_shared_with_polls(ServerLimits {
        max_memory_bytes: 64 << 20,
        ..ServerLimits::default()
    });
    let peer = shared.admit_tcp(IpKey::V4(1), now).unwrap();
    let ip_cap = shared.rules().ip_cap;
    assert_eq!(
        ip_cap,
        MAX_SQE_SEND_BYTES_PER_FRAME as usize + STATIC_CHUNK_SIZE
    );

    // A 16 MB upload beside two static chunks at the floor of the share waits for them, and passes once they drop
    let mut chunks = shared.admit_tcp(IpKey::V4(1), now).unwrap();
    chunks.sync_memory(2 * STATIC_CHUNK_SIZE, 0);
    let need = 24 + MAX_SQE_SEND_BYTES_PER_FRAME as usize;
    assert_eq!(peer.try_reserve_body(need).err(), Some(Refusal::Address));
    shared.arm_address_wait(peer.ip_counters().unwrap(), 0);
    assert!(polls.iter_mut().all(|poll| !has_woken(poll)));
    drop(chunks);
    assert_eq!(read_wakes(&mut polls), [true, false]);
    let upload = peer.try_reserve_body(need);
    assert!(upload.is_ok());
    let room = ip_cap - peer.ip_counters().unwrap().memory();
    assert!(peer.try_reserve_body(room + 1).is_err());
    let second = peer.try_reserve_body(room);
    assert!(second.is_ok());
    assert_eq!(peer.ip_counters().unwrap().memory(), ip_cap);

    // The upload of an IP that fills its share passes its gate on the bytes it brought
    assert!(shared.passes_memory_gates(peer.ip_counters()).is_ok());
    let slot = shared.try_acquire_router_job(peer.ip_counters(), STATIC_CHUNK_SIZE);
    assert!(slot.is_ok());
    drop((upload, second, slot));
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
    let exact = peer.try_reserve_body(1 << 20);
    assert!(exact.is_ok());
    assert!(peer.try_reserve_body(1).is_err());
    assert_eq!(small.memory_used(), 1 << 20);
    drop(exact);
    assert_eq!(small.memory_used(), 0);
}

#[test]
fn a_16_mib_body_with_its_head_fits_an_idle_server_of_17_mib_and_a_body_past_the_bound_of_waiting_bytes_does_not()
 {
    let shared = build_shared(17 << 20);
    let peer = shared.admit_tcp(IpKey::V4(1), Instant::now()).unwrap();
    let honest = peer.try_reserve_body(
        MAX_REQUEST_HEADERS_BYTES as usize + MAX_SQE_SEND_BYTES_PER_FRAME as usize,
    );
    assert!(honest.is_ok());
    let other = shared.admit_tcp(IpKey::V4(2), Instant::now()).unwrap();
    assert!(other.try_reserve_body(24 + STATIC_CHUNK_SIZE).is_err());
    assert_eq!(shared.waiting_request_bytes(), shared.memory_used());
    drop(honest);
    assert_eq!(shared.waiting_request_bytes(), 0);
}

#[test]
fn a_body_that_the_share_of_its_ip_or_the_cap_refuses_does_not_move_a_counter_or_wake_the_waiter_of_its_ip_or_the_head_of_bodies()
 {
    let (mut polls, shared) = build_shared_with_polls(ServerLimits {
        max_memory_bytes: 64 << 20,
        ..ServerLimits::default()
    });
    let now = Instant::now();
    let rules = shared.rules();
    let body_len = MAX_SQE_SEND_BYTES_PER_FRAME as usize;
    assert_eq!(rules.ip_cap, body_len + STATIC_CHUNK_SIZE);
    let mut full = shared.admit_tcp(IpKey::V4(1), now).unwrap();
    full.sync_memory(rules.ip_cap, 0);
    let mut others = shared.admit_tcp(IpKey::V4(3), now).unwrap();
    others.sync_memory(rules.cap - body_len - rules.ip_cap, 0);
    let second = shared.admit_tcp(IpKey::V4(2), now).unwrap();
    assert!(!gate_passes(
        full.ip_counters().unwrap().memory(),
        0,
        rules.ip_cap
    ));
    assert!(shared.try_acquire_router_job(None, body_len).is_err());
    assert!(polls.iter_mut().all(|poll| !has_woken(poll)));
    shared.arm_address_wait(full.ip_counters().unwrap(), 0);
    shared.arm_address_wait(second.ip_counters().unwrap(), 0);
    let head = park_in_server_line(&shared, 1, IpKey::V4(4), AskTest::Body { need: 1 });
    for poll in &mut polls {
        has_woken(poll);
    }

    let before = shared.collect_counters();
    assert!(full.try_reserve_body(24 + STATIC_CHUNK_SIZE).is_err());
    assert_eq!(
        shared.collect_counters(),
        before,
        "the share of the IP refuses"
    );
    assert!(polls.iter_mut().all(|poll| !has_woken(poll)));

    let before = shared.collect_counters();
    assert!(second.try_reserve_body(24 + body_len).is_err());
    assert_eq!(shared.collect_counters(), before, "the cap refuses");
    assert!(polls.iter_mut().all(|poll| !has_woken(poll)));
    drop(head);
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
    assert!(holds_parked_ask(
        &harness.core.tcp[&client.id].exchanges,
        Gate::Start
    ));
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
fn a_router_reply_passes_to_its_peer_without_a_second_count_on_the_share_of_its_ip_on_both_transports()
 {
    for transport in [Transport::Quic, Transport::Tcp] {
        let router =
            Router::new().query("/big", |_| Ok(RouteReply::bytes(vec![7u8; ROUTER_REPLY])));
        let mut poll = Poll::new().unwrap();
        let mut harness = Harness::with_router(ServerLimits::default(), router);
        let waker = Waker::new(poll.registry(), Token(1)).unwrap();
        harness.core.shared().register_wakers(vec![Arc::new(waker)]);
        let mut client = Client::connect(&mut harness, transport);
        harness.hold_jobs = true;
        client.send(
            &mut harness,
            &build_request(WIRE_OP_QUERY, b"", b"/big", b"", 0),
        );
        let Some(Job::Router(job)) = harness.core.poll_job() else {
            panic!("{transport:?} the query is a router job");
        };
        let completion = job.start().unwrap().run(harness.now, &harness.ready);
        let ip = find_ip(&harness, &client);
        harness.core.shared().arm_address_wait(&ip, 0);
        has_woken(&mut poll);
        harness.core.handle_completion(completion, harness.now);
        assert!(ip.memory() >= ROUTER_REPLY, "{transport:?}");
        assert!(
            !has_woken(&mut poll),
            "{transport:?} a reply counted twice releases bytes of its address"
        );
    }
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
fn an_action_with_a_body_at_a_full_memory_counter_parks_and_passes_when_memory_frees_on_both_transports()
 {
    let upload = build_upload(WIRE_OP_ACTION, b"/grow", &[1u8; 1024]);
    let head_len = upload.len() - 1024;
    for transport in [Transport::Quic, Transport::Tcp] {
        let router = Router::new().action("/grow", |_| Ok(RouteReply::text("grown")));
        let mut harness = Harness::with_router(ServerLimits::default(), router);
        let reply = match transport {
            Transport::Quic => {
                let config = build_client_quic_config(None, Arc::new(SystemClock)).unwrap();
                let mut client = harness.connect_quic(config);
                let filler = fill_memory(&harness);
                let before = harness.core.shared().collect_counters();
                let stream = client.write(&upload, true);
                harness.pump_quic(&mut client);
                assert_eq!(count_parked_bodies(&harness), 1, "{transport:?}");
                assert_eq!(
                    harness.core.shared().collect_counters(),
                    before,
                    "{transport:?} a parked body does not move a counter"
                );
                drop(filler);
                harness.core.resume_memory_paused(harness.now);
                harness.pump_quic(&mut client);
                client.read(stream)
            }
            Transport::Tcp => {
                let mut client = harness.connect_tcp();
                let filler = fill_memory(&harness);
                let before = harness.core.shared().collect_counters();
                let stream = send_tcp_upload(&mut client, &upload, head_len, true);
                harness.pump_tcp(&mut client);
                assert_eq!(count_parked_bodies(&harness), 1, "{transport:?}");
                assert_eq!(
                    harness.core.shared().collect_counters(),
                    before,
                    "{transport:?} a parked body does not move a counter"
                );
                drop(filler);
                harness.core.resume_memory_paused(harness.now);
                harness.read_tcp_reply(&mut client, stream)
            }
        };
        assert_eq!(
            reply,
            Reply::Bytes(build_reply(OUTCOME_OK, CONTENT_UTF8, 0, b"grown")),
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
fn a_reserved_body_finishes_beside_eight_bodies_at_a_full_memory_counter_where_two_park_and_six_get_busy_on_both_transports()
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
                assert_eq!(count_parked_bodies(&harness), 2);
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
                assert_eq!(count_parked_bodies(&harness), 2);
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
        assert_eq!(
            take_busy_lines(&harness),
            ["returned Busy for 6 requests (body=6)"],
            "{transport:?}"
        );
    }
}

#[test]
fn a_head_of_bodies_wakes_its_thread_on_a_release_of_memory_and_of_waiting_bytes_that_frees_its_need_and_on_none_short_of_it()
 {
    let (mut polls, shared) = build_shared_with_polls(ServerLimits {
        max_memory_bytes: 64 << 20,
        ..ServerLimits::default()
    });
    let now = Instant::now();
    let rules = shared.rules();
    let need = MAX_SQE_SEND_BYTES_PER_FRAME as usize;
    let mut others = shared.admit_tcp(IpKey::V4(2), now).unwrap();
    let park = |shared: &Arc<SharedLimits>| {
        park_in_server_line(shared, 1, IpKey::V4(1), AskTest::Body { need })
    };

    others.sync_memory(rules.cap, 0);
    let head = park(&shared);
    others.sync_memory(rules.cap - need + 1, 0);
    assert!(
        polls.iter_mut().all(|poll| !has_woken(poll)),
        "a release one byte short of the need"
    );
    others.sync_memory(rules.cap - need, 0);
    assert_eq!(read_wakes(&mut polls), [false, true], "a release of memory");
    drop(head);
    others.sync_memory(0, 0);

    let full = rules.waiting_bound + 1;
    others.sync_memory(full, full);
    let head = park(&shared);
    others.sync_memory(full, rules.waiting_bound - need + 1);
    assert!(
        polls.iter_mut().all(|poll| !has_woken(poll)),
        "a release of waiting bytes one byte short of the need"
    );
    others.sync_memory(full, rules.waiting_bound - need);
    assert_eq!(
        read_wakes(&mut polls),
        [false, true],
        "a release of waiting bytes"
    );
    drop((head, others));
}

#[test]
fn a_tcp_client_that_pushes_past_its_stream_window_on_a_parked_body_stays_at_64_kib_less_its_head()
{
    let router = Router::new().action("/up", |_| Ok(RouteReply::text("up")));
    let mut harness = Harness::with_router(ServerLimits::default(), router);
    let body = vec![3u8; 1 << 20];
    let upload = build_upload(WIRE_OP_ACTION, b"/up", &body);
    let head_len = upload.len() - body.len();
    let mut client = harness.connect_tcp();
    let filler = fill_memory_of_another_ip(&harness, body.len() / 2);
    let before = harness.core.shared().collect_counters();
    let stream = send_tcp_upload(&mut client, &upload, head_len, false);
    for _ in 0..4 {
        harness.pump_tcp(&mut client);
    }
    let peer = &harness.core.tcp[&client.id];
    assert!(!peer.link.mux().is_credit_paused());
    let exchange = &peer.exchanges[&stream];
    assert!(exchange.is_body_parked());
    assert_eq!(exchange.received, MUX_INITIAL_REQ_STREAM_CREDIT as usize);
    assert_eq!(
        harness.core.shared().collect_counters(),
        before,
        "a parked body does not move a counter"
    );
    drop(filler);
}

#[test]
fn a_quic_stream_with_a_parked_body_keeps_its_bytes_in_quinn_and_its_reset_is_seen_without_a_read()
{
    let router = Router::new().action("/up", |_| Ok(RouteReply::text("up")));
    let mut harness = Harness::with_router(ServerLimits::default(), router);
    let body = vec![3u8; 256 * 1024];
    let upload = build_upload(WIRE_OP_ACTION, b"/up", &body);
    let head_len = upload.len() - body.len();
    let config = build_client_quic_config(None, Arc::new(SystemClock)).unwrap();
    let mut client = harness.connect_quic(config);
    let filler = fill_memory(&harness);
    let before = harness.core.shared().collect_counters();
    let stream = client.connection.streams().open(Dir::Bi).unwrap();
    for part in upload.chunks(16 * 1024).take(3) {
        let _ = client.connection.send_stream(stream).write(part);
        harness.pump_quic(&mut client);
    }
    let read_bytes = |harness: &Harness| {
        harness
            .core
            .quic
            .values()
            .find_map(|peer| peer.exchanges.get(&stream))
            .map(|exchange| (exchange.is_body_parked(), exchange.received))
    };
    assert_eq!(read_bytes(&harness), Some((true, head_len)));
    assert_eq!(
        harness.core.shared().collect_counters(),
        before,
        "a parked body does not move a counter"
    );

    client
        .connection
        .send_stream(stream)
        .reset(VarInt::from_u32(ERR_CANCELLED))
        .unwrap();
    harness.pump_quic(&mut client);
    assert_eq!(read_bytes(&harness), None);
    assert_eq!(harness.core.shared().collect_counters(), before);
    drop(filler);
}

#[test]
fn a_body_of_1_kib_of_another_address_passes_beside_a_parked_body_of_16_mib_and_one_sent_after_it_on_its_connection_waits_behind_it_on_both_transports()
 {
    let large = build_request(
        WIRE_OP_ACTION,
        b"",
        b"/up",
        b"",
        MAX_SQE_SEND_BYTES_PER_FRAME,
    );
    let small = build_upload(WIRE_OP_ACTION, b"/up", &[2u8; 1024]);
    let small_head = small.len() - 1024;
    let up = Reply::Bytes(build_reply(OUTCOME_OK, CONTENT_UTF8, 0, b"up"));
    let (first_addr, other_addr) = (ipv4_client(40, 54_100), ipv4_client(41, 54_101));
    for transport in [Transport::Quic, Transport::Tcp] {
        let router = Router::new().action("/up", |_| Ok(RouteReply::text("up")));
        let mut harness = Harness::with_router(ServerLimits::default(), router);
        let mut filler = fill_memory_of_another_ip(&harness, 1 << 20);
        match transport {
            Transport::Quic => {
                let config = build_client_quic_config(None, Arc::new(SystemClock)).unwrap();
                let mut first = harness.connect_quic_at(config.clone(), first_addr);
                first.write(&large, false);
                let behind = first.write(&small, true);
                harness.pump_quic(&mut first);
                assert_eq!(count_parked_bodies(&harness), 2, "{transport:?}");
                let mut other = harness.connect_quic_at(config, other_addr);
                let beside = other.write(&small, true);
                harness.pump_quic(&mut other);
                assert_eq!(other.read(beside), up, "{transport:?}");
                assert_eq!(count_parked_bodies(&harness), 2, "{transport:?}");
                filler.sync_memory(0, 0);
                harness.core.resume_memory_paused(harness.now);
                harness.pump_quic(&mut first);
                assert_eq!(first.read(behind), up, "{transport:?}");
            }
            Transport::Tcp => {
                let mut first = harness.connect_tcp_at(first_addr).unwrap();
                first
                    .link
                    .mux_mut()
                    .open_stream(large.clone(), MUX_FILE_INITIAL_CREDIT, false)
                    .unwrap();
                let behind = send_tcp_upload(&mut first, &small, small_head, true);
                harness.pump_tcp(&mut first);
                assert_eq!(count_parked_bodies(&harness), 2, "{transport:?}");
                let mut other = harness.connect_tcp_at(other_addr).unwrap();
                let beside = send_tcp_upload(&mut other, &small, small_head, true);
                assert_eq!(
                    harness.read_tcp_reply(&mut other, beside),
                    up,
                    "{transport:?}"
                );
                assert_eq!(count_parked_bodies(&harness), 2, "{transport:?}");
                filler.sync_memory(0, 0);
                harness.core.resume_memory_paused(harness.now);
                assert_eq!(
                    harness.read_tcp_reply(&mut first, behind),
                    up,
                    "{transport:?}"
                );
            }
        }
        assert_eq!(count_parked_bodies(&harness), 0, "{transport:?}");
        assert_eq!(
            harness.core.shared().line_count(Gate::Body),
            0,
            "{transport:?}"
        );
    }
}

#[test]
fn a_reset_and_a_stop_of_a_parked_body_free_its_head_and_its_place_among_the_two_on_both_transports()
 {
    let parked = build_request(WIRE_OP_ACTION, b"", b"/up", b"", 1 << 20);
    for transport in [Transport::Quic, Transport::Tcp] {
        let router = Router::new().action("/up", |_| Ok(RouteReply::text("up")));
        let mut harness = Harness::with_router(ServerLimits::default(), router);
        let mut client = Client::connect(&mut harness, transport);
        let filler = fill_memory(&harness);
        let before = harness.core.shared().collect_counters();
        let first = client.send_open(&mut harness, &parked);
        let second = client.send_open(&mut harness, &parked);
        let third = client.send_open(&mut harness, &parked);
        assert_eq!(
            client.read(&mut harness, third),
            Seen::Done(build_gateway_error(TRANSPORT_ERR_BUSY)),
            "{transport:?} a third body"
        );
        client.wait(&mut harness, Duration::from_millis(30));
        assert_eq!(
            harness.core.shared().collect_counters(),
            before,
            "{transport:?} two parked bodies and a third answered Busy do not move a counter"
        );

        client.reset_request(&mut harness, first);
        assert_eq!(count_parked_bodies(&harness), 1, "{transport:?} a reset");
        assert_eq!(
            harness.core.shared().collect_counters(),
            before,
            "{transport:?} a reset"
        );
        client.send_open(&mut harness, &parked);
        assert_eq!(count_parked_bodies(&harness), 2, "{transport:?}");

        client.stop(&mut harness, second, ERR_CANCELLED);
        assert_eq!(count_parked_bodies(&harness), 1, "{transport:?} a stop");
        assert_eq!(
            harness.core.shared().collect_counters(),
            before,
            "{transport:?} a stop"
        );
        assert_ne!(
            harness.find_recv_done(second),
            Some(false),
            "{transport:?} the body of a stopped request is stopped"
        );
        client.send_open(&mut harness, &parked);
        assert_eq!(count_parked_bodies(&harness), 2, "{transport:?}");
        assert_eq!(
            take_busy_lines(&harness),
            ["returned Busy for 1 request (body=1)"],
            "{transport:?}"
        );
        drop(filler);
    }
}

#[test]
fn a_promoted_body_past_64_kib_reads_and_returns_its_window_in_the_turn_of_its_promotion_on_both_transports()
 {
    let body = vec![6u8; 256 * 1024];
    let upload = build_upload(WIRE_OP_ACTION, b"/up", &body);
    let head_len = upload.len() - body.len();
    let reply = Reply::Bytes(build_reply(OUTCOME_OK, CONTENT_UTF8, 0, b"262144"));
    for transport in [Transport::Quic, Transport::Tcp] {
        let router = Router::new().action("/up", |request| {
            Ok(RouteReply::text(request.body().len().to_string()))
        });
        let mut harness = Harness::with_router(ServerLimits::default(), router);
        match transport {
            Transport::Quic => {
                let config = build_client_quic_config(None, Arc::new(SystemClock)).unwrap();
                let mut client = harness.connect_quic(config);
                let filler = fill_memory_of_another_ip(&harness, 0);
                let stream = client.connection.streams().open(Dir::Bi).unwrap();
                let sent = client
                    .connection
                    .send_stream(stream)
                    .write(&upload)
                    .unwrap();
                harness.pump_quic(&mut client);
                assert!(sent < upload.len());
                assert!(matches!(
                    client.connection.send_stream(stream).write(&upload[sent..]),
                    Err(WriteError::Blocked)
                ));
                drop(filler);
                harness.core.resume_memory_paused(harness.now);
                let received = harness
                    .core
                    .quic
                    .values()
                    .find_map(|peer| peer.exchanges.get(&stream))
                    .map(|exchange| exchange.received);
                assert_eq!(
                    received,
                    Some(sent),
                    "the bytes held in quinn read at the promotion"
                );
                let flight = drain_server_flight(&mut harness.core, harness.now);
                feed_client_packets(&mut client, &flight, harness.now);
                let written = client
                    .connection
                    .send_stream(stream)
                    .write(&upload[sent..])
                    .unwrap_or(0);
                assert!(
                    written > 0,
                    "the window of the stream returns in the flight of the promotion"
                );
                harness.pump_quic(&mut client);
                harness.write_quic(&mut client, stream, &upload[sent + written..], true);
                assert_eq!(client.read(stream), reply);
            }
            Transport::Tcp => {
                let mut client = harness.connect_tcp();
                let filler = fill_memory_of_another_ip(&harness, 0);
                let stream = send_tcp_upload(&mut client, &upload, head_len, true);
                harness.pump_tcp(&mut client);
                assert_eq!(count_parked_bodies(&harness), 1);
                let queued = client.link.mux().queued_send_len(stream);
                assert!(queued > 0);
                drop(filler);
                harness.core.walk_line(Gate::Body, harness.now, None);
                assert_eq!(count_parked_bodies(&harness), 0);
                assert!(harness.core.tcp[&client.id].link.mux().is_credit_paused());
                let mut to_client = Vec::new();
                harness
                    .core
                    .poll_tcp_bytes(client.id, &mut to_client, harness.now);
                client
                    .link
                    .feed_tls(&to_client, harness.now, &mut Vec::new())
                    .unwrap();
                let mut to_server = Vec::new();
                client
                    .link
                    .write_tls(&mut client.scratch, &mut to_server)
                    .unwrap();
                assert!(
                    client.link.mux().queued_send_len(stream) < queued,
                    "the stream credit of the promotion reaches the client under a paused connection credit"
                );
                harness
                    .core
                    .handle_tcp_bytes(client.id, &to_server, harness.now);
                assert_eq!(harness.read_tcp_reply(&mut client, stream), reply);
            }
        }
    }
}

/// The bodies that wait at the gate of bodies, on every connection of both transports.
pub(super) fn count_parked_bodies(harness: &Harness) -> usize {
    let quic = harness
        .core
        .quic
        .values()
        .flat_map(|peer| peer.exchanges.values());
    let tcp = harness
        .core
        .tcp
        .values()
        .flat_map(|peer| peer.exchanges.values());
    quic.chain(tcp)
        .filter(|exchange| exchange.is_body_parked())
        .count()
}

pub(super) fn assert_counted_whole(harness: &Harness, len: usize) {
    let used = harness.core.shared().memory_used();
    let ip_used = harness.core.shared().collect_counters().ip_memory();
    assert!(
        used >= len && ip_used >= len,
        "{used} B counted and {ip_used} B on the IP for a body of {len} B"
    );
}

pub(super) fn read_wakes(polls: &mut [Poll]) -> Vec<bool> {
    polls.iter_mut().map(has_woken).collect()
}

pub(super) fn has_woken(poll: &mut Poll) -> bool {
    let mut events = Events::with_capacity(4);
    poll.poll(&mut events, Some(Duration::ZERO)).unwrap();
    !events.is_empty()
}

pub(super) fn send_tcp_upload(
    client: &mut TcpClient,
    upload: &[u8],
    head_len: usize,
    fin: bool,
) -> u32 {
    let mux = client.link.mux_mut();
    let stream = mux
        .open_stream(upload[..head_len].to_vec(), MUX_FILE_INITIAL_CREDIT, false)
        .unwrap();
    mux.send_data(stream, Bytes::copy_from_slice(&upload[head_len..]), fin);
    stream
}

pub(super) fn take_busy_lines(harness: &Harness) -> Vec<String> {
    let at = harness.now + 2 * REJECTION_SUMMARY_INTERVAL;
    harness
        .core
        .shared()
        .run_housekeeping(at, 0)
        .into_iter()
        .filter(|line| line.starts_with("returned "))
        .collect()
}

/// Holds the memory of another IP at `room` bytes under the cap, outside the waiting bytes. At 0 it closes the gates of
/// every IP.
pub(super) fn fill_memory_of_another_ip(harness: &Harness, room: usize) -> PeerGuard {
    let shared = harness.core.shared();
    let mut filler = shared.admit_tcp(IpKey::V4(9), harness.now).unwrap();
    filler.sync_memory(shared.rules().cap - room, 0);
    filler
}

/// Admits a guard at the address `key` and fills the share of the address with it.
pub(super) fn fill_share_of_address(
    shared: &Arc<SharedLimits>,
    key: IpKey,
    now: Instant,
) -> PeerGuard {
    let mut filler = shared.admit_tcp(key, now).unwrap();
    filler.sync_memory(shared.rules().ip_cap, 0);
    filler
}

pub(super) fn build_shared_with_polls(limits: ServerLimits) -> (Vec<Poll>, Arc<SharedLimits>) {
    let shared = SharedLimits::new(limits, &build_test_sizing(&limits), NOW + 3600, NOW);
    (register_polls(&shared, TEST_IO_WORKERS), shared)
}

/// The exchange of `key` on the connection of `client`, since stream ids repeat across connections.
pub(super) fn find_exchange<'a>(
    harness: &'a Harness,
    client: &Client,
    key: Key,
) -> Option<&'a Exchange> {
    match (&client.link, key) {
        (Link::Quic(quic), Key::Quic(stream)) => harness
            .core
            .quic
            .values()
            .find(|peer| peer.connection.remote_address() == quic.addr)?
            .exchanges
            .get(&stream),
        (Link::Tcp(tcp, _), Key::Tcp(stream)) => {
            harness.core.tcp.get(&tcp.id)?.exchanges.get(&stream)
        }
        _ => None,
    }
}

/// The counters of the address of `client`, read on the server.
pub(super) fn find_ip(harness: &Harness, client: &Client) -> Arc<IpCounters> {
    let guard = match &client.link {
        Link::Quic(quic) => {
            &harness
                .core
                .quic
                .values()
                .find(|peer| peer.connection.remote_address() == quic.addr)
                .unwrap()
                .guard
        }
        Link::Tcp(tcp, _) => &harness.core.tcp[&tcp.id].guard,
    };
    guard.ip_counters().unwrap().clone()
}

#[rustfmt::skip]
#[derive(Debug, Default)]
struct WalkReport {
    stuck_states    : usize,
    parked_states   : usize,
    honest_refusals : usize,
    peak_under_half : usize,
    peak            : usize,
}

#[derive(Copy, Clone, Debug)]
enum Phase {
    Absent,
    Waiting(u8),
    Parked(u8),
    Passed { body: u8, bucket: u8 },
    Running { body: u8, bucket: u8 },
    Replied { body: u8, bucket: u8, reply: u8 },
    Draining(u8),
    Done,
}

impl Phase {
    fn code(self) -> usize {
        let job =
            |body: u8, bucket: u8| usize::from(body) * UNIT_BOUNDS.len() + usize::from(bucket);
        match self {
            Self::Absent => 0,
            Self::Waiting(body) => 1 + usize::from(body),
            Self::Parked(body) => PARKED_CODE + usize::from(body),
            Self::Passed { body, bucket } => PASSED_CODE + job(body, bucket),
            Self::Running { body, bucket } => RUNNING_CODE + job(body, bucket),
            Self::Replied {
                body,
                bucket,
                reply,
            } => REPLIED_CODE + job(body, bucket) * UNIT_REPLIES.len() + usize::from(reply),
            Self::Draining(reply) => DRAINING_CODE + usize::from(reply),
            Self::Done => PHASE_CODES - 1,
        }
    }

    fn job_bucket(self) -> Option<u8> {
        match self {
            Self::Passed { bucket, .. }
            | Self::Running { bucket, .. }
            | Self::Replied { bucket, .. } => Some(bucket),
            _ => None,
        }
    }
}

#[derive(Copy, Clone)]
struct WalkState {
    phases: [Phase; MODEL_REQUESTS],
    bucket: u8,
}

impl WalkState {
    fn calculate_index_in_ip_order(&self) -> usize {
        let mut codes = self.phases.map(Phase::code);
        for ip in 0..MODEL_IPS {
            if codes[ip] > codes[ip + MODEL_IPS] {
                codes.swap(ip, ip + MODEL_IPS);
            }
        }
        let phases = codes
            .iter()
            .fold(0, |index, code| index * PHASE_CODES + code);
        phases * UNIT_BOUNDS.len() + usize::from(self.bucket)
    }
}

/// A small model of requests to one route over the two rules and the pass of a job, a head of one unit, the bodies
/// and replies above, and two IPs that the requests take in turn. A job reserves the bound of the route when it
/// passes, and a router thread takes the reply out of the slot and drops the request with the slot as two events, so
/// the jobs of several threads interleave. A reply past the reservation raises the bound to its bucket. A held
/// request that its address refuses waits in the line of its address, every other one in the line of the server of its
/// gate, and only the head of that line passes, any of them since the order of the line follows what each address was
/// granted before.
#[rustfmt::skip]
#[derive(Copy, Clone)]
struct RequestWalk {
    rules            : MemoryRules,
    bodies           : &'static [usize],
    has_paused_heads : bool,
    first_bucket     : u8,
    is_reserving     : bool,
    pass             : fn(usize, usize, usize, usize, bool) -> bool,
}

impl RequestWalk {
    fn run(&self) -> WalkReport {
        let mut report = WalkReport::default();
        let first = WalkState {
            phases: [Phase::Absent; MODEL_REQUESTS],
            bucket: self.first_bucket,
        };
        let mut seen = vec![false; PHASE_CODES.pow(MODEL_REQUESTS as u32) * UNIT_BOUNDS.len()];
        seen[first.calculate_index_in_ip_order()] = true;
        let mut stack = vec![first];
        while let Some(state) = stack.pop() {
            let counters = self.count(&state.phases);
            self.check(&state, &counters, &mut report);
            for next in self.find_successors(&state, &counters, &mut report) {
                let index = next.calculate_index_in_ip_order();
                if !seen[index] {
                    seen[index] = true;
                    stack.push(next);
                }
            }
        }
        report
    }

    fn calculate_reservation(&self, bucket: u8) -> usize {
        if self.is_reserving {
            UNIT_BOUNDS[usize::from(bucket)]
        } else {
            0
        }
    }

    fn admits_job(&self, counters: &ModelCounters, ip: usize, bucket: u8) -> bool {
        self.admits_job_on_server(counters, bucket) && self.admits_job_on_ip(counters, ip, bucket)
    }

    fn admits_job_on_server(&self, counters: &ModelCounters, bucket: u8) -> bool {
        let bound = self.calculate_reservation(bucket);
        let rules = self.rules;
        counters.jobs < MODEL_DEPTH
            && fits_router_reserved(counters.reserved, bound, rules.cap)
            && (self.pass)(
                counters.used,
                counters.waiting,
                rules.cap,
                bound,
                counters.reserved == 0,
            )
    }

    fn admits_job_on_ip(&self, counters: &ModelCounters, ip: usize, bucket: u8) -> bool {
        (self.pass)(
            counters.ip_used[ip],
            counters.ip_waiting[ip],
            self.rules.ip_cap,
            self.calculate_reservation(bucket),
            counters.ip_jobs[ip] == 0,
        )
    }

    /// Whether a head of a line of the server passes on every order of the lines. The asks of one gate that their
    /// address lets go wait in its line, and the line passes its head whichever ask that is only when each passes on
    /// the server.
    fn finds_passing_head(&self, state: &WalkState, counters: &ModelCounters) -> bool {
        let mut lines = [(false, true); 2];
        for (index, &phase) in state.phases.iter().enumerate() {
            let ip = index % MODEL_IPS;
            let (line, on_ip, on_server) = match phase {
                Phase::Waiting(_) => (
                    0,
                    self.admits_job_on_ip(counters, ip, state.bucket),
                    self.admits_job_on_server(counters, state.bucket),
                ),
                Phase::Parked(body) => {
                    let need = UNIT_HEAD + self.bodies[usize::from(body)];
                    (
                        1,
                        self.rules.body_fits(0, 0, counters.ip_used[ip], need),
                        self.rules
                            .body_fits(counters.used, counters.waiting, 0, need),
                    )
                }
                _ => continue,
            };
            if on_ip {
                lines[line].0 = true;
                lines[line].1 &= on_server;
            }
        }
        lines.iter().any(|&(has_asks, passes)| has_asks && passes)
    }

    /// The pass of a held request, a job for a whole body and the reservation of its need for a parked one.
    fn passes_held(&self, counters: &ModelCounters, ip: usize, phase: Phase, bucket: u8) -> bool {
        match phase {
            Phase::Waiting(_) => self.admits_job(counters, ip, bucket),
            Phase::Parked(body) => self.fits_need(counters, ip, self.bodies[usize::from(body)]),
            _ => false,
        }
    }

    /// The fit of the need of a request with a body, its head with its body, reserved in one step.
    fn fits_need(&self, counters: &ModelCounters, ip: usize, body: usize) -> bool {
        self.rules.body_fits(
            counters.used,
            counters.waiting,
            counters.ip_used[ip],
            UNIT_HEAD + body,
        )
    }

    fn check(&self, state: &WalkState, counters: &ModelCounters, report: &mut WalkReport) {
        let is_past_empty = state
            .phases
            .iter()
            .all(|phase| phase.job_bucket().is_none() && !matches!(phase, Phase::Draining(_)));
        let is_held = state
            .phases
            .iter()
            .any(|phase| matches!(phase, Phase::Waiting(_) | Phase::Parked(_)));
        let passes = self.finds_passing_head(state, counters);
        if is_past_empty && is_held && !passes {
            report.stuck_states += 1;
        }
        if state
            .phases
            .iter()
            .any(|phase| matches!(phase, Phase::Parked(_)))
        {
            report.parked_states += 1;
        }
        if counters.waiting <= self.rules.cap / 2 {
            report.peak_under_half = report.peak_under_half.max(counters.used);
        }
        report.peak = report.peak.max(counters.used);
    }

    fn find_successors(
        &self,
        state: &WalkState,
        counters: &ModelCounters,
        report: &mut WalkReport,
    ) -> Vec<WalkState> {
        let mut next = Vec::new();
        let mut moved = |index: usize, phase: Phase, bucket: u8| {
            let mut changed = *state;
            changed.phases[index] = phase;
            changed.bucket = bucket;
            next.push(changed);
        };
        for (index, &phase) in state.phases.iter().enumerate() {
            let ip = index % MODEL_IPS;
            match phase {
                Phase::Absent => {
                    let is_paused = counters.used >= self.rules.cap
                        || counters.ip_used[ip] >= self.rules.ip_cap;
                    if is_paused && !self.has_paused_heads {
                        continue;
                    }
                    for (body_index, &body) in self.bodies.iter().enumerate() {
                        let body_index = body_index as u8;
                        if body == 0 {
                            moved(index, Phase::Waiting(body_index), state.bucket);
                        } else if self.rules.is_request_too_large(UNIT_HEAD + body) {
                            if UNIT_HEAD + body <= self.rules.cap {
                                report.honest_refusals += 1;
                            }
                            moved(index, Phase::Done, state.bucket);
                        } else if self.fits_need(counters, ip, body) {
                            moved(index, Phase::Waiting(body_index), state.bucket);
                        } else {
                            moved(index, Phase::Parked(body_index), state.bucket);
                        }
                    }
                }
                Phase::Parked(body) => {
                    if self.passes_held(counters, ip, phase, state.bucket) {
                        moved(index, Phase::Waiting(body), state.bucket);
                    }
                    moved(index, Phase::Done, state.bucket);
                }
                Phase::Waiting(body) => {
                    if self.admits_job(counters, ip, state.bucket) {
                        let bucket = state.bucket;
                        moved(index, Phase::Passed { body, bucket }, bucket);
                    }
                    moved(index, Phase::Done, state.bucket);
                }
                Phase::Passed { body, bucket } => {
                    if counters.running < MODEL_ROUTER_THREADS {
                        moved(index, Phase::Running { body, bucket }, state.bucket);
                    }
                }
                Phase::Running { body, bucket } => {
                    for (reply, &len) in UNIT_REPLIES.iter().enumerate() {
                        let route = if len > UNIT_BOUNDS[usize::from(bucket)] {
                            state.bucket.max(find_bucket(len))
                        } else {
                            state.bucket
                        };
                        let reply = reply as u8;
                        moved(
                            index,
                            Phase::Replied {
                                body,
                                bucket,
                                reply,
                            },
                            route,
                        );
                    }
                }
                Phase::Replied { reply, .. } => moved(index, Phase::Draining(reply), state.bucket),
                Phase::Draining(_) => moved(index, Phase::Done, state.bucket),
                Phase::Done => {}
            }
        }
        next
    }

    fn count(&self, phases: &[Phase]) -> ModelCounters {
        let mut counters = ModelCounters::default();
        for (index, &phase) in phases.iter().enumerate() {
            let ip = index % MODEL_IPS;
            let request = |body: u8| UNIT_HEAD + self.bodies[usize::from(body)];
            let (used, waiting) = match phase {
                Phase::Waiting(body) => (request(body), request(body)),
                Phase::Parked(_) => (0, 0),
                Phase::Passed { body, bucket } | Phase::Running { body, bucket } => {
                    (request(body) + self.calculate_reservation(bucket), 0)
                }
                Phase::Replied {
                    body,
                    bucket,
                    reply,
                } => {
                    let reply = UNIT_REPLIES[usize::from(reply)];
                    (
                        request(body) + self.calculate_reservation(bucket).max(reply),
                        0,
                    )
                }
                Phase::Draining(reply) => (UNIT_REPLIES[usize::from(reply)], 0),
                Phase::Absent | Phase::Done => (0, 0),
            };
            let is_running = matches!(phase, Phase::Running { .. } | Phase::Replied { .. });
            counters.used += used;
            counters.waiting += waiting;
            counters.ip_used[ip] += used;
            counters.ip_waiting[ip] += waiting;
            counters.running += usize::from(is_running);
            if let Some(bucket) = phase.job_bucket() {
                counters.jobs += 1;
                counters.ip_jobs[ip] += 1;
                counters.reserved += self.calculate_reservation(bucket);
            }
        }
        counters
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
    ip_jobs    : [usize; MODEL_IPS],
    reserved   : usize,
    running    : usize,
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

/// Opens a connection, fills the counter and asks `request` on it.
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
            let stream = if head_len == request.len() {
                client
                    .link
                    .mux_mut()
                    .open_stream(request.to_vec(), MUX_FILE_INITIAL_CREDIT, true)
                    .unwrap()
            } else {
                send_tcp_upload(&mut client, request, head_len, true)
            };
            harness.read_tcp_reply(&mut client, stream)
        }
    }
}

/// Opens a connection, fills the counter and sends `part` on a new stream, and returns the guard that holds the counter
/// full for as long as the row keeps it.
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

fn find_bucket(len: usize) -> u8 {
    UNIT_BOUNDS
        .iter()
        .position(|&bound| bound >= len)
        .unwrap_or(UNIT_BOUNDS.len() - 1) as u8
}

fn build_shared(max_memory_bytes: usize) -> Arc<SharedLimits> {
    let limits = ServerLimits {
        max_memory_bytes,
        ..ServerLimits::default()
    };
    SharedLimits::new(limits, &build_test_sizing(&limits), NOW + 3600, NOW)
}
