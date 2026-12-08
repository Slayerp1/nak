use std::mem;
use std::sync::atomic::Ordering;

use mio::Poll;

use nak_abi::wire::MAX_SQE_SEND_BYTES_PER_FRAME;

use super::memory::{
    build_shared_with_polls, count_parked_bodies, fill_memory_of_another_ip, fill_share_of_address, find_exchange,
    find_ip, read_wakes,
};
use super::upstreams::{Client, Key, Link, Seen};
use super::*;
use crate::limits::clock::WINDOW_LEN;
use crate::limits::{BODY_TIMEOUT, GrantKind, REJECTION_SUMMARY_INTERVAL};
use crate::router::{Reply as RouteReply, RouteBound};
use crate::test_support::NOW;

const STALLED_REPLY: usize = 16 << 20;
const OLDER_BODY: usize = 1 << 20;
const YOUNGER_BODY: usize = 4 << 20;
const OTHER_BODY: usize = 2 << 20;
const ROOM_UNDER_SMALL: usize = 512;
const WAKE_STATES: usize = 20_000;
const WAKE_KINDS: usize = 6;
const LARGE_FILE: usize = 4 << 20;
const LARGE_FILE_READS: usize = 512;
const MASK_WORKERS: usize = 65;
const HELD_ADDRESSES: u8 = 16;
const HELD_PEERS_PER_ADDRESS: u16 = 32;

#[test]
fn two_releases_past_the_value_of_one_head_wake_its_thread_once_and_a_head_that_still_waits_after_its_try_wakes_on_the_next()
 {
    let (mut polls, shared) = build_shared_with_polls(ServerLimits {
        max_memory_bytes: 1024,
        ..ServerLimits::default()
    });
    let mut holder = shared.admit_tcp(IpKey::V4(1), Instant::now()).unwrap();
    holder.sync_memory(1100, 0);
    let head = park_in_server_line(&shared, 1, IpKey::V4(9), AskTest::Read);
    holder.sync_memory(1000, 0);
    assert_eq!(read_wakes(&mut polls), [false, true]);
    assert!(!shared.is_head_active(Gate::Read));
    holder.sync_memory(900, 0);
    assert_eq!(read_wakes(&mut polls), [false, false], "the first release took the bit");
    holder.sync_memory(1100, 0);
    {
        let line = shared.lock_line(Gate::Read);
        assert_eq!(
            shared.install_head(Gate::Read, &line),
            None,
            "the try of the woken thread finds the gate shut again"
        );
    }
    holder.sync_memory(1000, 0);
    assert_eq!(read_wakes(&mut polls), [false, true], "the next release");
    drop(head);
}

#[test]
fn a_release_before_the_second_read_of_an_install_or_after_its_bit_wakes_the_thread_of_the_head() {
    let (mut polls, shared) = build_shared_with_polls(ServerLimits {
        max_memory_bytes: 1024,
        ..ServerLimits::default()
    });
    let mut holder = shared.admit_tcp(IpKey::V4(1), Instant::now()).unwrap();
    holder.sync_memory(1100, 0);
    holder.sync_memory(1000, 0);
    assert_eq!(read_wakes(&mut polls), [false, false]);
    let early = park_in_server_line(&shared, 1, IpKey::V4(9), AskTest::Read);
    assert_eq!(
        read_wakes(&mut polls),
        [false, true],
        "a release before the second read"
    );
    drop(early);
    holder.sync_memory(1100, 0);
    let late = park_in_server_line(&shared, 0, IpKey::V4(9), AskTest::Read);
    assert_eq!(read_wakes(&mut polls), [false, false]);
    holder.sync_memory(1000, 0);
    assert_eq!(read_wakes(&mut polls), [true, false], "a release after the bit");
    drop(late);
}

#[test]
fn a_read_beside_16_mib_waiting_at_24_mib_wakes_at_27_5_mib_and_a_start_of_16_mib_beside_15_mib_waiting_at_30_mib_wakes_at_15_mib()
 {
    let cases = [
        (24 << 20, 28 << 20, 16 << 20, AskTest::Read, (55 << 20) / 2),
        (
            30 << 20,
            30 << 20,
            15 << 20,
            AskTest::Start(RouteBound::new(16 << 20)),
            15 << 20,
        ),
    ];
    for (cap, used, waiting, test, freed) in cases {
        let (mut polls, shared) = build_shared_with_polls(ServerLimits {
            max_memory_bytes: cap,
            ..ServerLimits::default()
        });
        let gate = test.gate();
        let mut holder = shared.admit_tcp(IpKey::V4(1), Instant::now()).unwrap();
        holder.sync_memory(used, waiting);
        let head = park_in_server_line(&shared, 1, IpKey::V4(9), test);
        assert_eq!(read_wakes(&mut polls), [false, false], "{gate:?} the head waits");
        holder.sync_memory(freed, waiting);
        assert_eq!(read_wakes(&mut polls), [false, true], "{gate:?}");
        drop(head);
    }
}

#[test]
fn the_wake_values_of_a_head_equal_its_test_on_random_states_of_the_cap_the_need_and_waiting_bytes_moved_after_the_park()
 {
    let mut seed = 0x9E37_79B9_7F4A_7C15_u64;
    let mut draw = |bound: usize| -> usize {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % (bound as u64 + 1)) as usize
    };
    let mut passes = [0; WAKE_KINDS];
    for state in 0..WAKE_STATES {
        let limits = ServerLimits {
            max_memory_bytes: (17 << 20) + draw(983 << 20),
            ..ServerLimits::default()
        };
        let shared = SharedLimits::new(limits, &build_test_sizing(&limits), NOW + 3600, NOW);
        let cap = limits.max_memory_bytes;
        let need = draw(MAX_SQE_SEND_BYTES_PER_FRAME as usize + STATIC_CHUNK_BYTES);
        let kind = state % WAKE_KINDS;
        let test = match kind {
            0 => AskTest::Read,
            1 | 4 | 5 => AskTest::Start(RouteBound::new(need.max(1))),
            2 => AskTest::Body { need },
            _ => AskTest::Open,
        };
        let files: Vec<_> = match kind {
            3 => std::iter::from_fn(|| shared.try_acquire_file(None).ok()).collect(),
            _ => Vec::new(),
        };
        let jobs: Vec<_> = match kind {
            4 => shared
                .try_acquire_router_job(None, draw(cap / 2).max(1))
                .into_iter()
                .collect(),
            5 => std::iter::from_fn(|| shared.try_acquire_router_job(None, 1).ok()).collect(),
            _ => Vec::new(),
        };
        let (gate, need) = (test.gate(), test.read_need());
        let used = draw(2 * cap);
        let waiting = draw(used);
        let mut holder = shared.admit_tcp(IpKey::V4(1), Instant::now()).unwrap();
        holder.sync_memory(2 * cap + 1, 0);
        let head = park_in_server_line(&shared, 0, IpKey::V4(9), test);
        assert!(shared.is_head_active(gate));
        holder.sync_memory(2 * cap + 1, waiting);
        holder.sync_memory(used, waiting);
        let opens = shared.has_server_room(gate, need, Ordering::SeqCst);
        assert_eq!(
            !shared.is_head_active(gate),
            opens,
            "{gate:?} cap {cap} need {need} used {used} waiting {waiting}"
        );
        passes[kind] += usize::from(opens);
        drop((head, holder, files, jobs));
    }
    let per_kind = WAKE_STATES / WAKE_KINDS;
    assert!(
        [0, 1, 2, 4]
            .iter()
            .all(|&kind| passes[kind] > 0 && passes[kind] < per_kind),
        "{passes:?}"
    );
    assert_eq!((passes[3], passes[5]), (0, 0), "a head whose slots are taken");
}

#[test]
fn a_thread_that_serves_its_head_installs_the_head_of_another_thread_and_wakes_it_when_it_passes_already() {
    let mut harness = Harness::new();
    harness.dir.write("small.txt", b"small-ok");
    let request = build_request(WIRE_OP_QUERY, b"", b"/small.txt", b"", 0);
    let shared = harness.core.shared().clone();
    let mut polls = register_polls(&shared, TEST_IO_WORKERS);
    let mut other = ServerCore::new(harness.catalog.clone(), &harness.configs, 1, true);
    let mut slots: Vec<_> = std::iter::from_fn(|| shared.try_acquire_file(None).ok()).collect();
    let mut first = Client::connect_at(&mut harness, Transport::Tcp, ipv4_client(1, 50_000));
    let first_key = first.send(&mut harness, &request);
    mem::swap(&mut harness.core, &mut other);
    let mut second = Client::connect_at(&mut harness, Transport::Tcp, ipv4_client(2, 50_001));
    let second_key = second.send(&mut harness, &request);
    mem::swap(&mut harness.core, &mut other);
    read_wakes(&mut polls);
    assert_eq!((shared.line_count(Gate::Open), shared.head_worker(Gate::Open)), (2, 0));
    slots.pop();
    assert_eq!(read_wakes(&mut polls), [true, false], "a slot that frees");

    harness.core.resume_memory_paused(harness.now);
    assert_eq!(shared.head_worker(Gate::Open), 1);
    assert!(shared.is_head_active(Gate::Open));
    let mut releaser = shared.admit_tcp(IpKey::V4(9), harness.now).unwrap();
    releaser.sync_memory(1 << 20, 0);
    releaser.sync_memory(0, 0);
    assert_eq!(
        read_wakes(&mut polls),
        [false, false],
        "the head of the other thread waits for a slot, and a release of memory wakes no thread"
    );
    assert!(matches!(first.read(&mut harness, first_key), Seen::Done(_)));
    assert_eq!(
        read_wakes(&mut polls),
        [false, true],
        "the slot of the served open frees"
    );
    mem::swap(&mut harness.core, &mut other);
    harness.core.resume_memory_paused(harness.now);
    assert!(matches!(second.read(&mut harness, second_key), Seen::Done(_)));
    mem::swap(&mut harness.core, &mut other);
    assert_eq!(shared.line_count(Gate::Open), 0);
    assert_eq!(shared.head_worker(Gate::Open), usize::MAX);
    assert!(!shared.is_head_active(Gate::Open));

    slots.extend(std::iter::from_fn(|| shared.try_acquire_file(None).ok()));
    let third_key = first.send(&mut harness, &request);
    mem::swap(&mut harness.core, &mut other);
    let fourth_key = second.send(&mut harness, &request);
    mem::swap(&mut harness.core, &mut other);
    read_wakes(&mut polls);
    slots.pop();
    assert_eq!(read_wakes(&mut polls), [true, false], "the first slot takes the bit");
    slots.pop();
    assert_eq!(
        read_wakes(&mut polls),
        [false, false],
        "the second slot finds the bit taken"
    );
    harness.core.resume_memory_paused(harness.now);
    assert_eq!(read_wakes(&mut polls), [false, true], "the head that passes already");
    assert!(matches!(first.read(&mut harness, third_key), Seen::Done(_)));
    mem::swap(&mut harness.core, &mut other);
    harness.core.resume_memory_paused(harness.now);
    assert!(matches!(second.read(&mut harness, fourth_key), Seen::Done(_)));
    harness.core.links.clear();
    mem::swap(&mut harness.core, &mut other);
    drop(slots);
}

#[test]
fn a_walk_passes_a_head_of_another_thread_that_fits_into_its_mailbox_and_that_thread_serves_it_on_its_next_resume() {
    let mut harness = Harness::new();
    harness.dir.write("small.txt", b"small-ok");
    let request = build_request(WIRE_OP_QUERY, b"", b"/small.txt", b"", 0);
    let shared = harness.core.shared().clone();
    let mut other = ServerCore::new(harness.catalog.clone(), &harness.configs, 1, true);
    let mut slots: Vec<_> = std::iter::from_fn(|| shared.try_acquire_file(None).ok()).collect();
    let mut first = Client::connect_at(&mut harness, Transport::Tcp, ipv4_client(1, 50_000));
    let first_key = first.send(&mut harness, &request);
    mem::swap(&mut harness.core, &mut other);
    let mut second = Client::connect_at(&mut harness, Transport::Tcp, ipv4_client(2, 50_001));
    let second_key = second.send(&mut harness, &request);
    mem::swap(&mut harness.core, &mut other);
    assert_eq!(shared.line_count(Gate::Open), 2);
    slots.truncate(slots.len() - 2);
    shared.take_wake_count(1);

    harness.core.resume_memory_paused(harness.now);
    assert_eq!(
        (shared.line_count(Gate::Open), shared.take_wake_count(1)),
        (0, 1),
        "the walk of the first thread passes both heads and wakes the second thread"
    );
    assert!(matches!(first.read(&mut harness, first_key), Seen::Done(_)));
    mem::swap(&mut harness.core, &mut other);
    assert!(
        waits_at(&harness, second_key, Gate::Open),
        "the pass waits in the mailbox until its thread drains it"
    );
    harness.core.resume_memory_paused(harness.now);
    assert!(matches!(second.read(&mut harness, second_key), Seen::Done(_)));
    harness.core.links.clear();
    mem::swap(&mut harness.core, &mut other);
    drop(slots);
}

#[test]
fn a_pass_in_the_mailbox_whose_ticket_drops_before_the_drain_gives_its_file_slot_back_at_the_drop() {
    let mut harness = Harness::new();
    harness.dir.write("small.txt", b"small-ok");
    let request = build_request(WIRE_OP_QUERY, b"", b"/small.txt", b"", 0);
    let shared = harness.core.shared().clone();
    let mut other = ServerCore::new(harness.catalog.clone(), &harness.configs, 1, true);
    let mut slots: Vec<_> = std::iter::from_fn(|| shared.try_acquire_file(None).ok()).collect();
    let mut first = Client::connect_at(&mut harness, Transport::Tcp, ipv4_client(1, 50_000));
    first.send(&mut harness, &request);
    mem::swap(&mut harness.core, &mut other);
    let mut second = Client::connect_at(&mut harness, Transport::Tcp, ipv4_client(2, 50_001));
    second.send(&mut harness, &request);
    mem::swap(&mut harness.core, &mut other);
    slots.truncate(slots.len() - 2);
    harness.core.resume_memory_paused(harness.now);
    assert_eq!(shared.line_count(Gate::Open), 0);

    mem::swap(&mut harness.core, &mut other);
    harness.core.links.clear();
    let free: Vec<_> = std::iter::from_fn(|| shared.try_acquire_file(None).ok()).collect();
    assert_eq!(
        free.len(),
        1,
        "the slot that the pass of the dropped ticket held, before any drain"
    );
    assert!(shared.take_grants(1).is_empty());
    mem::swap(&mut harness.core, &mut other);
    drop((slots, free, second));
}

#[test]
fn a_pass_in_the_mailbox_for_an_ask_that_the_ticket_of_its_exchange_no_longer_carries_is_dropped_with_its_slot() {
    let mut harness = Harness::new();
    harness.dir.write("small.txt", b"small-ok");
    let request = build_request(WIRE_OP_QUERY, b"", b"/small.txt", b"", 0);
    let shared = harness.core.shared().clone();
    let mut client = Client::connect(&mut harness, Transport::Tcp);
    let holder = shared.admit_tcp(IpKey::from_ip(CLIENT.ip()), harness.now).unwrap();
    let slots: Vec<_> = std::iter::from_fn(|| shared.try_acquire_file(holder.ip_counters()).ok()).collect();
    let key = client.send(&mut harness, &request);
    let Key::Tcp(stream_id) = key else {
        unreachable!("a TCP client")
    };
    let exchange_id = ExchangeId::Link {
        id: *harness.core.links.keys().next().unwrap(),
        stream_id,
    };
    let ticket = harness.core.find_ticket_mut(exchange_id, Gate::Open).unwrap();
    assert!(ticket.place().is_held(), "the open waits at the share of its address");
    let id = ticket.id();
    let count_free = || {
        let free: Vec<_> = std::iter::from_fn(|| shared.try_acquire_file(None).ok()).collect();
        free.len()
    };
    let before = count_free();
    shared.try_take_file(None).unwrap();
    let stale = AskId { seq: id.seq + 1, ..id };
    shared.post_grant(
        0,
        Grant {
            id: stale,
            exchange_id,
            kind: GrantKind::File,
            ip_counters: None,
        },
    );

    harness.core.resume_memory_paused(harness.now);
    assert!(waits_at(&harness, key, Gate::Open), "the ask stays at its address");
    assert_eq!(count_free(), before, "the slot of the dropped pass goes back");
    drop(slots);
    harness.core.resume_memory_paused(harness.now);
    assert!(matches!(client.read(&mut harness, key), Seen::Done(_)));
}

#[test]
fn a_walk_that_passes_several_heads_of_each_of_two_other_threads_wakes_each_thread_once() {
    let mut harness = Harness::with_workers(ServerLimits::default(), Router::new(), &[], 3);
    harness.dir.write("small.txt", b"small-ok");
    let request = build_request(WIRE_OP_QUERY, b"", b"/small.txt", b"", 0);
    let shared = harness.core.shared().clone();
    let mut slots: Vec<_> = std::iter::from_fn(|| shared.try_acquire_file(None).ok()).collect();
    let mut own = Client::connect_at(&mut harness, Transport::Tcp, ipv4_client(1, 50_000));
    own.send(&mut harness, &request);
    let mut cores: Vec<ServerCore> = (1..3)
        .map(|worker| ServerCore::new(harness.catalog.clone(), &harness.configs, worker, true))
        .collect();
    let mut clients = Vec::new();
    for (index, core) in cores.iter_mut().enumerate() {
        mem::swap(&mut harness.core, core);
        let host = u8::try_from(index).unwrap() + 2;
        let mut client = Client::connect_at(&mut harness, Transport::Tcp, ipv4_client(host, 50_001));
        for _ in 0..3 {
            client.send(&mut harness, &request);
        }
        clients.push(client);
        mem::swap(&mut harness.core, core);
    }
    assert_eq!(shared.line_count(Gate::Open), 7);
    slots.truncate(slots.len() - 7);
    shared.take_wake_count(1);
    shared.take_wake_count(2);

    harness.core.resume_memory_paused(harness.now);
    assert_eq!(shared.line_count(Gate::Open), 0);
    assert_eq!(
        (shared.take_wake_count(1), shared.take_wake_count(2)),
        (1, 1),
        "three passes for each thread and one wake"
    );
    for core in &mut cores {
        mem::swap(&mut harness.core, core);
        harness.core.links.clear();
        mem::swap(&mut harness.core, core);
    }
    drop((slots, clients));
}

#[test]
fn with_12_mib_free_a_head_of_16_mib_whose_peer_leaves_hands_the_line_to_an_ask_of_64_kib_that_waits_behind_it_on_another_thread()
 {
    let router = Router::new().action("/up", |_| Ok(RouteReply::text("up")));
    let mut harness = Harness::with_router(ServerLimits::default(), router);
    let shared = harness.core.shared().clone();
    let mut polls = register_polls(&shared, TEST_IO_WORKERS);
    let mut other = ServerCore::new(harness.catalog.clone(), &harness.configs, 1, true);
    let filler = fill_memory_of_another_ip(&harness, 12 << 20);
    let large = build_request(WIRE_OP_ACTION, b"", b"/up", b"", MAX_SQE_SEND_BYTES_PER_FRAME);
    let small = build_upload(WIRE_OP_ACTION, b"/up", &vec![2u8; STATIC_CHUNK_BYTES]);

    mem::swap(&mut harness.core, &mut other);
    let mut leaving = Client::connect_at(&mut harness, Transport::Tcp, ipv4_client(50, 55_000));
    leaving.send_open(&mut harness, &large);
    mem::swap(&mut harness.core, &mut other);
    assert_eq!(shared.head_worker(Gate::Body), 1);

    let mut staying = Client::connect_at(&mut harness, Transport::Tcp, ipv4_client(50, 55_001));
    let key = staying.send(&mut harness, &small);
    assert_eq!(
        (shared.line_count(Gate::Body), count_parked_bodies(&harness)),
        (2, 1),
        "an ask that arrives while the line holds an ask waits behind its head with room for it"
    );
    read_wakes(&mut polls);

    mem::swap(&mut harness.core, &mut other);
    let Link::Tcp(client, _) = &leaving.link else {
        unreachable!("a TCP client")
    };
    harness.core.handle_link_eof(client.id, harness.now);
    mem::swap(&mut harness.core, &mut other);
    assert_eq!(
        read_wakes(&mut polls),
        [true, false],
        "the leave installs the ask behind the head, which passes"
    );
    assert_eq!(
        staying.read(&mut harness, key),
        Seen::Done(build_reply(OUTCOME_OK, CONTENT_UTF8, 0, b"up"))
    );
    drop(filler);
}

#[test]
fn a_release_of_an_address_wakes_the_threads_on_its_bit_where_each_finds_its_asks_and_a_release_of_another_address_wakes_none()
 {
    let mut harness = Harness::with_workers(ServerLimits::default(), Router::new(), &[], MASK_WORKERS);
    harness.dir.write("small.txt", b"small-ok");
    let request = build_request(WIRE_OP_QUERY, b"", b"/small.txt", b"", 0);
    let shared = harness.core.shared().clone();
    let mut polls = register_polls(&shared, MASK_WORKERS);
    let mut cores: Vec<ServerCore> = [1, 64]
        .map(|worker| ServerCore::new(harness.catalog.clone(), &harness.configs, worker, true))
        .into();
    let woken = |polls: &mut [Poll]| -> Vec<usize> {
        read_wakes(polls)
            .into_iter()
            .enumerate()
            .filter_map(|(worker, is_woken)| is_woken.then_some(worker))
            .collect()
    };
    let [first_addr, second_addr, quiet_addr] = [60, 61, 62].map(|host| ipv4_client(host, 56_000));
    let now = harness.now;
    let fill = |addr: SocketAddr| fill_share_of_address(&shared, IpKey::from_ip(addr.ip()), now);

    mem::swap(&mut harness.core, &mut cores[0]);
    let mut on_one = Client::connect_at(&mut harness, Transport::Tcp, first_addr);
    let mut first_filler = fill(first_addr);
    let one_key = on_one.send(&mut harness, &request);
    mem::swap(&mut harness.core, &mut cores[0]);
    assert_eq!(shared.line_count(Gate::Open), 0, "the address holds the ask");
    read_wakes(&mut polls);
    let mut quiet = fill(quiet_addr);
    quiet.sync_memory(0, 0);
    assert_eq!(woken(&mut polls), Vec::<usize>::new(), "another address");
    first_filler.sync_memory(0, 0);
    assert_eq!(woken(&mut polls), [1], "threads 0 and 1");
    mem::swap(&mut harness.core, &mut cores[0]);
    harness.core.resume_memory_paused(harness.now);
    assert!(matches!(on_one.read(&mut harness, one_key), Seen::Done(_)));
    assert!(harness.core.jobs.addresses.is_empty());
    mem::swap(&mut harness.core, &mut cores[0]);

    let mut on_zero = Client::connect_at(&mut harness, Transport::Tcp, first_addr);
    first_filler.sync_memory(shared.rules().ip_cap, 0);
    let zero_key = on_zero.send(&mut harness, &request);
    mem::swap(&mut harness.core, &mut cores[1]);
    let mut on_sixty_four = Client::connect_at(&mut harness, Transport::Tcp, second_addr);
    let mut second_filler = fill(second_addr);
    let sixty_four_key = on_sixty_four.send(&mut harness, &request);
    mem::swap(&mut harness.core, &mut cores[1]);
    read_wakes(&mut polls);
    first_filler.sync_memory(0, 0);
    assert_eq!(woken(&mut polls), [0, 64], "threads 0 and 64 on one bit");
    harness.core.resume_memory_paused(harness.now);
    assert!(matches!(on_zero.read(&mut harness, zero_key), Seen::Done(_)));
    mem::swap(&mut harness.core, &mut cores[1]);
    harness.core.resume_memory_paused(harness.now);
    assert_eq!(
        harness.core.jobs.addresses.len(),
        1,
        "thread 64 keeps its ask at the other address"
    );
    second_filler.sync_memory(0, 0);
    assert_eq!(woken(&mut polls), [0, 64]);
    harness.core.resume_memory_paused(harness.now);
    assert!(matches!(
        on_sixty_four.read(&mut harness, sixty_four_key),
        Seen::Done(_)
    ));
    mem::swap(&mut harness.core, &mut cores[1]);
    for core in &mut cores {
        core.links.clear();
    }
    drop((first_filler, second_filler, quiet));
}

#[test]
fn a_release_that_fits_a_parked_ask_of_one_thread_serves_the_small_head_of_another_and_the_tick_of_g_wakes_a_silent_head()
 {
    let router = Router::new().action("/up", |_| Ok(RouteReply::text("up")));
    let mut harness = Harness::with_router(ServerLimits::default(), router);
    let shared = harness.core.shared().clone();
    let mut polls = register_polls(&shared, TEST_IO_WORKERS);
    let mut other = ServerCore::new(harness.catalog.clone(), &harness.configs, 1, true);
    let mut filler = fill_memory_of_another_ip(&harness, 0);
    let large = build_request(WIRE_OP_ACTION, b"", b"/up", b"", MAX_SQE_SEND_BYTES_PER_FRAME);
    let small = build_upload(WIRE_OP_ACTION, b"/up", &[2u8; 1024]);
    let mut hostile: Vec<Client> = (0..4)
        .map(|host| Client::connect_at(&mut harness, Transport::Tcp, ipv4_client(70 + host, 57_000)))
        .collect();
    for client in &mut hostile {
        client.send_open(&mut harness, &large);
    }
    mem::swap(&mut harness.core, &mut other);
    let mut honest = Client::connect_at(&mut harness, Transport::Tcp, ipv4_client(80, 57_100));
    let key = honest.send(&mut harness, &small);
    mem::swap(&mut harness.core, &mut other);
    assert_eq!((shared.line_count(Gate::Body), shared.head_worker(Gate::Body)), (5, 1));
    harness.now += WINDOW_LEN;
    harness.core.handle_timeout(harness.now);
    assert!(shared.has_running_clock());
    read_wakes(&mut polls);

    assert!(!harness.core.credit_paused.is_empty());
    let hostile_need = harness
        .core
        .mux_peers()
        .flat_map(|peer| peer.exchanges.values())
        .find_map(Exchange::find_ask_test)
        .map(|test| test.read_need())
        .unwrap();
    filler.sync_memory(shared.rules().cap - hostile_need, 0);
    assert_eq!(
        read_wakes(&mut polls),
        [true, true],
        "a release under the cap wakes the thread in the credit pause and the thread of the head"
    );
    harness.core.resume_memory_paused(harness.now);
    assert_eq!(count_parked_bodies(&harness), 4);
    assert_eq!(
        (shared.line_count(Gate::Body), shared.head_worker(Gate::Body)),
        (5, 1),
        "the resume of the thread that runs first leaves the bytes to the head"
    );
    assert_eq!(read_wakes(&mut polls), [false, false]);
    harness.now += WINDOW_LEN;
    harness.core.handle_timeout(harness.now);
    assert_eq!(
        read_wakes(&mut polls),
        [false, true],
        "the tick of a thread whose peers are silent reads the head and wakes its thread"
    );

    mem::swap(&mut harness.core, &mut other);
    harness.core.resume_memory_paused(harness.now);
    assert_eq!(
        honest.read(&mut harness, key),
        Seen::Done(build_reply(OUTCOME_OK, CONTENT_UTF8, 0, b"up"))
    );
    harness.core.links.clear();
    mem::swap(&mut harness.core, &mut other);
    assert_eq!(count_parked_bodies(&harness), 4);
    drop(filler);
}

#[test]
fn a_thread_whose_pass_frees_16_mib_leaves_them_to_the_small_head_of_another_thread_beside_its_parked_ask_that_fits_them_on_both_transports()
 {
    for transport in [Transport::Quic, Transport::Tcp] {
        let router = Router::new()
            .query("/big", |_| Ok(RouteReply::bytes(vec![7u8; STALLED_REPLY])))
            .action("/up", |_| Ok(RouteReply::text("up")));
        let mut harness = Harness::with_router(
            ServerLimits {
                max_memory_bytes: 64 << 20,
                ..ServerLimits::default()
            },
            router,
        );
        let shared = harness.core.shared().clone();
        let cap = shared.rules().cap;
        let mut polls = register_polls(&shared, TEST_IO_WORKERS);
        let mut other = ServerCore::new(harness.catalog.clone(), &harness.configs, 1, true);
        let mut stalled = Client::connect_at(&mut harness, transport, ipv4_client(70, 57_000));
        let stalled_key = stalled.send(&mut harness, &build_request(WIRE_OP_QUERY, b"", b"/big", b"", 0));
        let mut filler = shared.admit_tcp(IpKey::V4(9), harness.now).unwrap();
        filler.sync_memory(cap - ROOM_UNDER_SMALL - shared.memory_used(), 0);
        let mut hostile = Client::connect_at(&mut harness, transport, ipv4_client(71, 57_000));
        let large = build_request(WIRE_OP_ACTION, b"", b"/up", b"", MAX_SQE_SEND_BYTES_PER_FRAME);
        hostile.send_open(&mut harness, &large);
        mem::swap(&mut harness.core, &mut other);
        let mut honest = Client::connect_at(&mut harness, transport, ipv4_client(80, 57_100));
        let key = honest.send(&mut harness, &build_upload(WIRE_OP_ACTION, b"/up", &[2u8; 1024]));
        mem::swap(&mut harness.core, &mut other);
        assert_eq!(
            (shared.line_count(Gate::Body), shared.head_worker(Gate::Body)),
            (2, 1),
            "{transport:?}"
        );
        let hostile_need = harness
            .core
            .quic
            .values()
            .flat_map(|peer| peer.exchanges.values())
            .chain(harness.core.mux_peers().flat_map(|peer| peer.exchanges.values()))
            .find_map(Exchange::find_ask_test)
            .map(|test| test.read_need())
            .unwrap();

        for at in 1..=3 {
            harness.now = shared.started() + WINDOW_LEN * at;
            harness.core.handle_timeout(harness.now);
        }
        assert!(
            matches!(stalled.read(&mut harness, stalled_key), Seen::Reset(_, ERR_BUSY)),
            "{transport:?} the pass at 3 G resets the stalled reply"
        );
        assert!(
            shared.memory_used() + hostile_need <= cap,
            "{transport:?} the parked ask fits the bytes the pass freed"
        );
        assert_eq!(count_parked_bodies(&harness), 1, "{transport:?}");
        assert_eq!(
            (shared.line_count(Gate::Body), shared.head_worker(Gate::Body)),
            (2, 1),
            "{transport:?}"
        );
        assert!(read_wakes(&mut polls)[1], "{transport:?}");

        mem::swap(&mut harness.core, &mut other);
        harness.core.resume_memory_paused(harness.now);
        assert_eq!(
            honest.read(&mut harness, key),
            Seen::Done(build_reply(OUTCOME_OK, CONTENT_UTF8, 0, b"up")),
            "{transport:?}"
        );
        harness.core.quic.clear();
        harness.core.links.clear();
        mem::swap(&mut harness.core, &mut other);
        drop(filler);
    }
}

#[test]
fn an_address_that_refuses_its_front_ask_holds_its_younger_ask_of_that_thread_with_it_so_the_older_passes_first_once_room_opens_on_both_transports()
 {
    let open = |body_len: usize| build_request(WIRE_OP_ACTION, b"", b"/up", b"", body_len as u32);
    for transport in [Transport::Quic, Transport::Tcp] {
        let router = Router::new().action("/up", |_| Ok(RouteReply::text("up")));
        let limits = ServerLimits {
            max_memory_bytes: 64 << 20,
            ..ServerLimits::default()
        };
        let mut harness = Harness::with_router(limits, router);
        let shared = harness.core.shared().clone();
        let cap = shared.rules().cap;
        let mut owner = Client::connect_at(&mut harness, transport, ipv4_client(60, 57_000));
        let mut other = Client::connect_at(&mut harness, transport, ipv4_client(61, 57_000));
        let mut filler = fill_memory_of_another_ip(&harness, 0);
        let older = owner.send_open(&mut harness, &open(OLDER_BODY));
        let younger = owner.send_open(&mut harness, &open(YOUNGER_BODY));
        other.send_open(&mut harness, &open(OTHER_BODY));
        assert_eq!(shared.line_count(Gate::Body), 3, "{transport:?}");

        let share = fill_share_of_address(&shared, find_ip(&harness, &owner).key, harness.now);
        harness.core.walk_line(Gate::Body, harness.now, None);
        drop(share);
        harness.core.resume_memory_paused(harness.now);
        filler.sync_memory(cap - OLDER_BODY - OTHER_BODY - (64 << 10), 0);
        harness.core.resume_memory_paused(harness.now);
        assert!(
            find_exchange(&harness, &owner, older).is_some_and(Exchange::is_uploading),
            "{transport:?} the older ask passes"
        );
        assert!(
            find_exchange(&harness, &owner, younger).is_some_and(Exchange::is_body_parked),
            "{transport:?}"
        );
        harness.core.quic.clear();
        harness.core.links.clear();
        drop(filler);
    }
}

#[test]
fn a_resume_beside_512_peers_held_at_their_address_tries_no_ask_at_a_gate_on_quic_and_in_the_credit_pause_on_tcp() {
    let limits = ServerLimits {
        max_memory_bytes: 512 << 20,
        max_connections: 16_384,
        max_connections_per_ip: 64,
        max_handshakes_per_ip: 128,
        ..ServerLimits::default()
    };
    for transport in [Transport::Quic, Transport::Tcp] {
        let mut harness = Harness::with_router(limits, Router::new());
        harness.dir.write("small.txt", b"small-ok");
        let request = build_request(WIRE_OP_QUERY, b"", b"/small.txt", b"", 0);
        let shared = harness.core.shared().clone();
        let mut fillers = Vec::new();
        let mut clients = Vec::new();
        for host in 0..HELD_ADDRESSES {
            let addresses = (0..HELD_PEERS_PER_ADDRESS).map(|port| ipv4_client(100 + host, 58_000 + port));
            let mut held: Vec<Client> = addresses
                .map(|addr| Client::connect_at(&mut harness, transport, addr))
                .collect();
            let address = IpKey::from_ip(ipv4_client(100 + host, 0).ip());
            let filler = fill_share_of_address(&shared, address, harness.now);
            for client in &mut held {
                client.send(&mut harness, &request);
            }
            fillers.push(filler);
            clients.extend(held);
        }
        assert!(!shared.is_over_memory_cap(), "{transport:?}");
        let held: usize = harness
            .core
            .jobs
            .addresses
            .values()
            .map(|entry| match transport {
                Transport::Quic => entry.asks[Gate::Open as usize].len(),
                Transport::Tcp => entry.paused_mux.len(),
            })
            .sum();
        assert_eq!(
            held,
            usize::from(HELD_ADDRESSES) * usize::from(HELD_PEERS_PER_ADDRESS),
            "{transport:?}"
        );
        harness.core.jobs.tries = 0;
        harness.core.resume_memory_paused(harness.now);
        assert_eq!(harness.core.jobs.tries, 0, "{transport:?}");
        harness.core.quic.clear();
        harness.core.links.clear();
        drop((clients, fillers));
    }
}

#[test]
fn each_path_that_ends_a_parked_body_takes_its_ask_out_of_the_line_of_the_server_and_of_its_address() {
    let parked = build_request(WIRE_OP_ACTION, b"", b"/up", b"", 1 << 20);
    let paths = [
        (Transport::Quic, Ending::Stop),
        (Transport::Quic, Ending::Reset),
        (Transport::Quic, Ending::Close),
        (Transport::Quic, Ending::Deadline),
        (Transport::Tcp, Ending::Stop),
        (Transport::Tcp, Ending::Reset),
        (Transport::Tcp, Ending::TlsError),
        (Transport::Tcp, Ending::Removal),
        (Transport::Tcp, Ending::Deadline),
    ];
    for (transport, ending) in paths {
        for is_at_address in [false, true] {
            let router = Router::new().action("/up", |_| Ok(RouteReply::text("up")));
            let mut harness = Harness::with_router(ServerLimits::default(), router);
            let shared = harness.core.shared().clone();
            let mut client = Client::connect(&mut harness, transport);
            let mut filler = if is_at_address {
                shared.admit_tcp(IpKey::from_ip(CLIENT.ip()), harness.now).unwrap()
            } else {
                shared.admit_tcp(IpKey::V4(9), harness.now).unwrap()
            };
            let room = if is_at_address {
                shared.rules().ip_cap
            } else {
                shared.rules().cap
            };
            filler.sync_memory(room, 0);
            let head = park_in_server_line(&shared, 1, IpKey::V4(10), AskTest::Body { need: 1 });
            let key = client.send_open(&mut harness, &parked);
            let row = format!("{transport:?} {ending:?} at the address {is_at_address}");
            let read_places = |harness: &Harness| {
                (
                    shared.line_count(Gate::Body),
                    count_address_asks(harness),
                    shared.parked_count(0, Gate::Body),
                )
            };
            let parked_places = if is_at_address { (1, 1, 1) } else { (2, 0, 1) };
            assert_eq!(read_places(&harness), parked_places, "{row}");
            match (ending, &mut client.link) {
                (Ending::Stop, _) => client.stop(&mut harness, key, ERR_CANCELLED),
                (Ending::Reset, _) => client.reset_request(&mut harness, key),
                (Ending::Close, Link::Quic(quic)) => {
                    quic.connection.close(harness.now, VarInt::from_u32(0), Bytes::new());
                    harness.pump_quic(quic);
                }
                (Ending::TlsError, Link::Tcp(tcp, _)) => {
                    harness
                        .core
                        .handle_link_bytes(tcp.id, &[0x17, 0x03, 0x03, 0x00, 0x01, 0xff], harness.now);
                }
                (Ending::Removal, Link::Tcp(tcp, _)) => {
                    harness.core.handle_link_eof(tcp.id, harness.now);
                }
                (Ending::Deadline, _) => {
                    harness.now += BODY_TIMEOUT;
                    harness.core.handle_timeout(harness.now);
                }
                _ => unreachable!("an ending of the other transport"),
            }
            assert_eq!(read_places(&harness), (1, 0, 0), "{row}");
            harness.core.quic.clear();
            harness.core.links.clear();
            drop((head, filler));
        }
    }
}

#[test]
fn an_ask_held_at_its_address_is_served_at_the_next_tick_once_the_bound_of_its_route_passes_half_the_share_with_no_release_of_the_address_on_both_transports()
 {
    for transport in [Transport::Quic, Transport::Tcp] {
        let calls = Arc::new(AtomicUsize::new(0));
        let counted = calls.clone();
        let router = Router::new().query("/r", move |_| {
            let len = if counted.fetch_add(1, Ordering::SeqCst) == 0 {
                16 << 20
            } else {
                1
            };
            Ok(RouteReply::bytes(vec![3u8; len]))
        });
        let limits = ServerLimits {
            max_memory_bytes: 128 << 20,
            ..ServerLimits::default()
        };
        let mut harness = Harness::with_router(limits, router);
        let shared = harness.core.shared().clone();
        let ip_cap = shared.rules().ip_cap;
        let address = ipv4_client(20, 50_000);
        let mut held = Client::connect_at(&mut harness, transport, address);
        let mut downloads = shared.admit_tcp(IpKey::from_ip(address.ip()), harness.now).unwrap();
        downloads.sync_memory(ip_cap - (32 << 10), 0);
        let query = build_request(WIRE_OP_QUERY, b"", b"/r", b"", 0);
        let key = held.send(&mut harness, &query);
        assert_eq!(count_address_asks(&harness), 1, "{transport:?}");
        let mut other = Client::connect_at(&mut harness, transport, ipv4_client(21, 50_000));
        other.send(&mut harness, &query);
        assert_eq!(calls.load(Ordering::SeqCst), 1, "{transport:?}");
        assert_eq!(
            count_address_asks(&harness),
            1,
            "{transport:?} no release of the address wakes the ask"
        );

        harness.now = shared.started() + WINDOW_LEN;
        harness.core.handle_timeout(harness.now);
        assert_eq!(count_address_asks(&harness), 0, "{transport:?}");
        assert_eq!(
            held.read(&mut harness, key),
            Seen::Done(build_unary_ok(&[3u8])),
            "{transport:?}"
        );
        drop(downloads);
    }
}

#[test]
fn a_job_that_raises_the_bound_of_a_route_past_half_the_cap_and_drops_its_slot_between_the_stores_of_an_install_and_its_bit_lets_the_head_pass_there()
 {
    let (_polls, shared) = build_shared_with_polls(ServerLimits {
        max_memory_bytes: 24 << 20,
        ..ServerLimits::default()
    });
    let cap = shared.rules().cap;
    let jobs: Vec<_> = std::iter::from_fn(|| shared.try_acquire_router_job(None, STATIC_CHUNK_BYTES).ok()).collect();
    let mut holder = shared.admit_tcp(IpKey::V4(1), Instant::now()).unwrap();
    holder.sync_memory(cap - (32 << 10), 0);
    let bound = RouteBound::new(STATIC_CHUNK_BYTES);
    let key = IpKey::V4(9);
    let ask = build_ask(0, key, AskTest::Start(bound.clone()), None);
    let (seq, passing) = {
        let mut line = shared.lock_line(Gate::Start);
        let seq = line.enter(key, STATIC_CHUNK_BYTES, |_| false, ask);
        let passing = shared.install_head_around(Gate::Start, &line, || {
            bound.raise(16 << 20);
            drop(jobs);
        });
        (seq, passing)
    };
    assert_eq!(passing, Some(0), "the install reads the need of the bound that rose");
    let mut line = shared.lock_line(Gate::Start);
    line.remove(key, seq);
    shared.install_head(Gate::Start, &line);
    drop(line);
    drop(holder);
}

#[test]
fn a_parked_body_past_its_deadline_counts_as_request_body_in_the_line_of_timeouts_and_two_reasons_count_each_on_both_transports()
 {
    for transport in [Transport::Quic, Transport::Tcp] {
        let router = Router::new().action("/up", |_| Ok(RouteReply::text("up")));
        let mut harness = Harness::with_router(ServerLimits::default(), router);
        let shared = harness.core.shared().clone();
        let mut client = Client::connect_at(&mut harness, transport, ipv4_client(20, 50_000));
        let filler = fill_memory_of_another_ip(&harness, 0);
        client.send(&mut harness, &build_upload(WIRE_OP_ACTION, b"/up", &[1u8; 1024]));
        assert_eq!(shared.line_count(Gate::Body), 1, "{transport:?}");
        harness.now += BODY_TIMEOUT;
        harness.core.handle_timeout(harness.now);
        let read_timeouts = |now| {
            shared
                .run_housekeeping(now + REJECTION_SUMMARY_INTERVAL, 0)
                .into_iter()
                .filter(|line| line.starts_with("returned Timeout"))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            read_timeouts(harness.now),
            ["returned Timeout for 1 request (request_body)"],
            "{transport:?}"
        );
        let now = harness.now + 2 * REJECTION_SUMMARY_INTERVAL;
        shared.record_gate_timeouts(1, 1, now);
        assert_eq!(
            read_timeouts(now),
            ["returned Timeout for 2 requests (upstream_socket_gate=1, request_body=1)"],
            "{transport:?}"
        );
        drop(filler);
    }
}

#[test]
fn the_map_of_a_line_holds_its_bound_of_addresses_ahead_of_vtime_and_an_empty_line_holds_none() {
    let limits = ServerLimits::default();
    let shared = SharedLimits::new(limits, &build_test_sizing(&limits), NOW + 3600, NOW);
    let mut line = shared.lock_line(Gate::Body);
    let bound = (4 * limits.max_connections).max(1024);
    assert_eq!(line.max_entries(), bound);
    let ask = |need: usize| build_ask(0, IpKey::V4(0), AskTest::Body { need }, None);
    let held = 1 << 40;
    line.enter(IpKey::V4(0), held, |_| false, ask(held));
    for host in 1..=u32::try_from(3 * bound).unwrap() {
        line.enter(IpKey::V4(host), STATIC_CHUNK_BYTES, |_| false, ask(STATIC_CHUNK_BYTES));
        assert!(line.pass_head(|_| false).is_some());
        assert!(line.entry_count() <= bound);
    }
    assert_eq!(line.entry_count(), bound, "the map at its bound");
    assert!(line.pass_head(|_| false).is_some());
    assert_eq!(line.entry_count(), 0, "an empty line");
}

#[test]
fn the_drop_of_the_ticket_of_a_head_installs_the_ask_behind_it_and_wakes_its_thread_when_it_passes() {
    let (mut polls, shared) = build_shared_with_polls(ServerLimits::default());
    let head = park_in_server_line(&shared, 1, IpKey::V4(9), AskTest::Read);
    shared.enter_line(build_ask(0, IpKey::V4(9), AskTest::Read, None));
    read_wakes(&mut polls);
    drop(head);
    assert_eq!(read_wakes(&mut polls), [true, false]);
    assert_eq!(shared.head_worker(Gate::Read), 0);
}

#[test]
fn a_body_of_1_kib_sent_after_a_body_of_16_mib_that_its_address_holds_waits_behind_it_and_a_third_body_gets_busy_on_both_transports()
 {
    let large = build_request(WIRE_OP_ACTION, b"", b"/up", b"", MAX_SQE_SEND_BYTES_PER_FRAME);
    let small = build_upload(WIRE_OP_ACTION, b"/up", &[2u8; 1024]);
    let small_head = build_request(WIRE_OP_ACTION, b"", b"/up", b"", 1024);
    let up = Seen::Done(build_reply(OUTCOME_OK, CONTENT_UTF8, 0, b"up"));
    for transport in [Transport::Quic, Transport::Tcp] {
        let router = Router::new().action("/up", |_| Ok(RouteReply::text("up")));
        let mut harness = Harness::with_router(ServerLimits::default(), router);
        let shared = harness.core.shared().clone();
        let mut client = Client::connect(&mut harness, transport);
        let mut address = shared.admit_tcp(IpKey::from_ip(CLIENT.ip()), harness.now).unwrap();
        address.sync_memory(shared.rules().ip_cap - (1 << 20), 0);
        client.send_open(&mut harness, &large);
        let behind = client.send(&mut harness, &small);
        let third = client.send_open(&mut harness, &small_head);
        assert_eq!(
            client.read(&mut harness, third),
            Seen::Done(build_gateway_error(TRANSPORT_ERR_BUSY)),
            "{transport:?} a third body"
        );
        assert_eq!(
            (count_address_asks(&harness), shared.line_count(Gate::Body)),
            (2, 0),
            "{transport:?}"
        );
        assert!(
            matches!(client.read(&mut harness, behind), Seen::Open(bytes) if bytes.is_empty()),
            "{transport:?} the body of 1 KiB waits behind the body of 16 MiB"
        );
        address.sync_memory(0, 0);
        harness.core.resume_memory_paused(harness.now);
        assert_eq!(
            (count_address_asks(&harness), count_parked_bodies(&harness)),
            (0, 0),
            "{transport:?}"
        );
        assert_eq!(client.read(&mut harness, behind), up, "{transport:?}");
        harness.core.quic.clear();
        harness.core.links.clear();
    }
}

#[test]
fn two_opens_at_an_address_at_its_share_of_files_pass_in_the_order_of_their_arrival_on_both_transports() {
    for transport in [Transport::Quic, Transport::Tcp] {
        let mut harness = Harness::new();
        harness.dir.write("large.bin", &vec![7u8; LARGE_FILE]);
        let request = build_request(WIRE_OP_QUERY, b"", b"/large.bin", b"", 0);
        let shared = harness.core.shared().clone();
        let mut client = Client::connect(&mut harness, transport);
        let holder = shared.admit_tcp(IpKey::from_ip(CLIENT.ip()), harness.now).unwrap();
        let mut slots: Vec<_> = std::iter::from_fn(|| shared.try_acquire_file(holder.ip_counters()).ok()).collect();
        let first = client.send(&mut harness, &request);
        assert!(waits_at(&harness, first, Gate::Open), "{transport:?}");
        slots.pop();
        let second = client.send(&mut harness, &request);
        assert_eq!(
            (
                waits_at(&harness, first, Gate::Open),
                waits_at(&harness, second, Gate::Open)
            ),
            (false, true),
            "{transport:?} the first open holds the freed slot while its client reads, and the second waits behind it"
        );
        for key in [first, second] {
            let is_done = (0..LARGE_FILE_READS).any(|_| matches!(client.read(&mut harness, key), Seen::Done(_)));
            assert!(is_done, "{transport:?} {key:?}");
        }
        harness.core.quic.clear();
        harness.core.links.clear();
        drop((slots, holder));
    }
}

#[test]
fn a_head_behind_an_ask_that_the_same_walk_moves_to_its_address_moves_behind_it_without_a_try_on_both_transports() {
    let large = build_request(WIRE_OP_ACTION, b"", b"/up", b"", MAX_SQE_SEND_BYTES_PER_FRAME);
    let small = build_upload(WIRE_OP_ACTION, b"/up", &[2u8; 1024]);
    let up = Seen::Done(build_reply(OUTCOME_OK, CONTENT_UTF8, 0, b"up"));
    for transport in [Transport::Quic, Transport::Tcp] {
        let router = Router::new().action("/up", |_| Ok(RouteReply::text("up")));
        let mut harness = Harness::with_router(ServerLimits::default(), router);
        let shared = harness.core.shared().clone();
        let mut client = Client::connect(&mut harness, transport);
        let mut server = fill_memory_of_another_ip(&harness, 0);
        client.send_open(&mut harness, &large);
        let behind = client.send(&mut harness, &small);
        assert_eq!(shared.line_count(Gate::Body), 2, "{transport:?}");
        let mut address = shared.admit_tcp(IpKey::from_ip(CLIENT.ip()), harness.now).unwrap();
        address.sync_memory(shared.rules().ip_cap - (1 << 20), 0);
        server.sync_memory(0, 0);
        harness.core.resume_memory_paused(harness.now);
        assert_eq!(
            (shared.line_count(Gate::Body), count_address_asks(&harness)),
            (0, 2),
            "{transport:?} the body of 1 KiB follows the body of 16 MiB to their address"
        );
        assert!(
            matches!(client.read(&mut harness, behind), Seen::Open(bytes) if bytes.is_empty()),
            "{transport:?}"
        );
        address.sync_memory(0, 0);
        harness.core.resume_memory_paused(harness.now);
        assert_eq!(client.read(&mut harness, behind), up, "{transport:?}");
        harness.core.quic.clear();
        harness.core.links.clear();
    }
}

#[test]
fn a_walk_that_holds_a_head_at_its_address_takes_the_younger_ask_of_its_thread_there_without_a_try_and_both_stay_across_the_turns_that_follow_on_both_transports()
 {
    let large = build_request(WIRE_OP_ACTION, b"", b"/up", b"", MAX_SQE_SEND_BYTES_PER_FRAME);
    let small = build_upload(WIRE_OP_ACTION, b"/up", &[2u8; 1024]);
    let up = Seen::Done(build_reply(OUTCOME_OK, CONTENT_UTF8, 0, b"up"));
    for transport in [Transport::Quic, Transport::Tcp] {
        let router = Router::new().action("/up", |_| Ok(RouteReply::text("up")));
        let mut harness = Harness::with_router(ServerLimits::default(), router);
        let shared = harness.core.shared().clone();
        let mut polls = register_polls(&shared, TEST_IO_WORKERS);
        let mut client = Client::connect(&mut harness, transport);
        let keep = park_in_server_line(&shared, 1, IpKey::V4(12), AskTest::Body { need: 1 << 40 });
        let granted = park_in_server_line(&shared, 1, IpKey::V4(11), AskTest::Body { need: 32 << 20 });
        {
            let mut line = shared.lock_line(Gate::Body);
            line.pass_head(|_| false);
            shared.install_head(Gate::Body, &line);
        }
        drop(granted);
        let mut server = fill_memory_of_another_ip(&harness, 0);
        client.send_open(&mut harness, &large);
        let behind = client.send(&mut harness, &small);
        let between = park_in_server_line(&shared, 1, IpKey::V4(11), AskTest::Body { need: 1 << 40 });
        drop(keep);
        let mut address = shared.admit_tcp(IpKey::from_ip(CLIENT.ip()), harness.now).unwrap();
        address.sync_memory(shared.rules().ip_cap - (1 << 20), 0);
        server.sync_memory(0, 0);
        harness.core.resume_memory_paused(harness.now);
        assert_eq!(
            (
                shared.head_worker(Gate::Body),
                shared.line_count(Gate::Body),
                count_address_asks(&harness)
            ),
            (1, 1, 2),
            "{transport:?} the walk holds the body of 16 MiB at its address with the body of 1 KiB behind it and stops at a head of another thread"
        );
        read_wakes(&mut polls);
        drop(between);
        let tries = harness.core.jobs.tries;
        for _ in 0..3 {
            harness.core.resume_memory_paused(harness.now);
        }
        assert_eq!(harness.core.jobs.tries, tries, "{transport:?}");
        assert_eq!(read_wakes(&mut polls), [false, false], "{transport:?}");
        assert!(
            matches!(client.read(&mut harness, behind), Seen::Open(bytes) if bytes.is_empty()),
            "{transport:?}"
        );
        address.sync_memory(0, 0);
        harness.core.resume_memory_paused(harness.now);
        assert_eq!(client.read(&mut harness, behind), up, "{transport:?}");
        harness.core.quic.clear();
        harness.core.links.clear();
    }
}

#[test]
fn a_head_that_arrived_before_the_ask_its_address_holds_tries_its_pass_on_both_transports() {
    let large = build_request(WIRE_OP_ACTION, b"", b"/up", b"", MAX_SQE_SEND_BYTES_PER_FRAME);
    let small = build_upload(WIRE_OP_ACTION, b"/up", &[2u8; 1024]);
    let up = Seen::Done(build_reply(OUTCOME_OK, CONTENT_UTF8, 0, b"up"));
    for transport in [Transport::Quic, Transport::Tcp] {
        let router = Router::new().action("/up", |_| Ok(RouteReply::text("up")));
        let mut harness = Harness::with_router(ServerLimits::default(), router);
        let shared = harness.core.shared().clone();
        let mut client = Client::connect(&mut harness, transport);
        let mut server = fill_memory_of_another_ip(&harness, 0);
        let older = client.send(&mut harness, &small);
        let mut address = shared.admit_tcp(IpKey::from_ip(CLIENT.ip()), harness.now).unwrap();
        address.sync_memory(shared.rules().ip_cap - (1 << 20), 0);
        client.send_open(&mut harness, &large);
        assert_eq!(
            (shared.line_count(Gate::Body), count_address_asks(&harness)),
            (1, 1),
            "{transport:?}"
        );
        server.sync_memory(0, 0);
        harness.core.resume_memory_paused(harness.now);
        assert_eq!(client.read(&mut harness, older), up, "{transport:?}");
        assert_eq!(count_address_asks(&harness), 1, "{transport:?}");
        drop(address);
        harness.core.quic.clear();
        harness.core.links.clear();
    }
}

#[test]
fn a_front_flagged_by_the_last_job_of_its_address_orders_as_idle_once_that_job_ends_and_its_thread_takes_the_wake_of_the_head()
 {
    let (mut polls, shared) = build_shared_with_polls(ServerLimits::default());
    let (busy, idle, late) = (IpKey::V4(1), IpKey::V4(2), IpKey::V4(3));
    let guard = shared.admit_tcp(busy, Instant::now()).unwrap();
    let ip = guard.ip_counters().unwrap();
    let job = shared.try_acquire_router_job(Some(ip), STATIC_CHUNK_BYTES).unwrap();
    let enter = |worker: usize, key: IpKey, ip: Option<&Arc<IpCounters>>| {
        shared.enter_line(build_ask(
            worker,
            key,
            AskTest::Start(RouteBound::new(STATIC_CHUNK_BYTES)),
            ip,
        ));
    };
    enter(0, busy, Some(ip));
    enter(1, idle, None);
    assert_eq!(
        shared.head_worker(Gate::Start),
        1,
        "an address without a running job goes first at an equal finish"
    );
    read_wakes(&mut polls);

    drop(job);
    assert_eq!(
        read_wakes(&mut polls),
        [true, false],
        "the end of the job clears the flag and installs its head before the wake"
    );
    enter(1, late, None);
    let mut line = shared.lock_line(Gate::Start);
    let order: Vec<IpKey> = std::iter::from_fn(|| {
        let key = line.head()?.key;
        line.pass_head(|_| false);
        Some(key)
    })
    .collect();
    assert_eq!(order, [busy, idle, late]);
}

#[test]
fn a_held_ask_of_16_mib_stops_the_small_asks_of_its_address_on_another_thread_until_the_address_drains_and_it_passes() {
    let HeldLarge {
        mut harness,
        mut other,
        mut polls,
        mut small,
        ..
    } = hold_large_ask_beside_a_small_job();
    mem::swap(&mut harness.core, &mut other);
    small.send(&mut harness, &build_request(WIRE_OP_QUERY, b"", b"/small", b"", 0));
    assert_eq!(
        (harness.core.jobs.pending.len(), count_address_asks(&harness)),
        (1, 1),
        "a small ask of the address waits behind the large one"
    );
    let Some(Job::Router(job)) = harness.core.poll_job() else {
        panic!("the small job of the address");
    };
    let completion = job.start().unwrap().run(harness.now, &harness.ready);
    harness.core.handle_completion(completion, harness.now);
    assert_eq!(count_address_asks(&harness), 1);
    mem::swap(&mut harness.core, &mut other);
    assert!(read_wakes(&mut polls)[0], "the address drained");

    harness.core.resume_memory_paused(harness.now);
    assert_eq!(
        (harness.core.jobs.pending.len(), count_address_asks(&harness)),
        (1, 0),
        "the large ask passes"
    );
    let Some(Job::Router(job)) = harness.core.poll_job() else {
        panic!("the large job of the address");
    };
    let completion = job.start().unwrap().run(harness.now, &harness.ready);
    harness.core.handle_completion(completion, harness.now);
    mem::swap(&mut harness.core, &mut other);
    harness.core.resume_memory_paused(harness.now);
    assert_eq!(
        (harness.core.jobs.pending.len(), count_address_asks(&harness)),
        (1, 0),
        "the small ask passes once the large job ends"
    );
}

#[test]
fn the_cancel_of_a_held_ask_of_16_mib_wakes_the_small_asks_of_its_address_on_another_thread() {
    let HeldLarge {
        mut harness,
        mut other,
        mut polls,
        mut large,
        large_key,
        mut small,
    } = hold_large_ask_beside_a_small_job();
    mem::swap(&mut harness.core, &mut other);
    small.send(&mut harness, &build_request(WIRE_OP_QUERY, b"", b"/small", b"", 0));
    assert_eq!((harness.core.jobs.pending.len(), count_address_asks(&harness)), (1, 1));
    mem::swap(&mut harness.core, &mut other);
    read_wakes(&mut polls);

    large.stop(&mut harness, large_key, ERR_CANCELLED);
    assert!(
        read_wakes(&mut polls)[1],
        "the cancel wakes the thread of the small ask"
    );
    mem::swap(&mut harness.core, &mut other);
    harness.core.resume_memory_paused(harness.now);
    assert_eq!(
        (harness.core.jobs.pending.len(), count_address_asks(&harness)),
        (2, 0),
        "the small ask passes beside the running small job"
    );
}

#[test]
fn a_small_ask_that_the_walk_holds_ahead_of_a_large_ask_of_its_address_lets_the_large_ask_pass_first_once_the_address_drains()
 {
    let mut harness = build_raised_large_harness();
    let shared = harness.core.shared().clone();
    let small_query = build_request(WIRE_OP_QUERY, b"", b"/small", b"", 0);
    harness.hold_jobs = true;
    let mut running = Client::connect_at(&mut harness, Transport::Quic, ipv4_client(41, 50_000));
    running.send(&mut harness, &small_query);
    assert_eq!(harness.core.jobs.pending.len(), 1);
    let fillers: Vec<_> = std::iter::from_fn(|| shared.try_acquire_router_job(None, STATIC_CHUNK_BYTES).ok()).collect();
    let mut small = Client::connect_at(&mut harness, Transport::Quic, ipv4_client(41, 50_001));
    small.send(&mut harness, &small_query);
    assert_eq!(shared.line_count(Gate::Start), 1, "the small ask waits for a slot");
    let mut large = Client::connect_at(&mut harness, Transport::Quic, ipv4_client(41, 50_002));
    large.send(&mut harness, &build_request(WIRE_OP_QUERY, b"", b"/large", b"", 0));
    assert_eq!(
        (shared.line_count(Gate::Start), count_address_asks(&harness)),
        (0, 2),
        "the large ask waits for its address to go idle, and the walk holds the small ask there ahead of it"
    );

    let run_next = |harness: &mut Harness| {
        let Some(Job::Router(job)) = harness.core.poll_job() else {
            panic!("a router job");
        };
        let completion = job.start().unwrap().run(harness.now, &harness.ready);
        harness.core.handle_completion(completion, harness.now);
        harness.core.resume_memory_paused(harness.now);
    };
    run_next(&mut harness);
    assert_eq!(
        (harness.core.jobs.pending.len(), count_address_asks(&harness)),
        (1, 1),
        "the large ask passes once the address drains"
    );
    run_next(&mut harness);
    assert_eq!(
        (harness.core.jobs.pending.len(), count_address_asks(&harness)),
        (1, 0),
        "the small ask passes after it"
    );
    drop(fillers);
}

#[test]
fn a_walk_that_refuses_a_large_head_of_its_thread_at_its_address_leaves_a_small_ask_of_that_address_on_another_thread_in_the_line()
 {
    let mut harness = build_raised_large_harness();
    let shared = harness.core.shared().clone();
    let mut other = ServerCore::new(harness.catalog.clone(), &harness.configs, 1, true);
    harness.hold_jobs = true;
    let mut fillers: Vec<_> =
        std::iter::from_fn(|| shared.try_acquire_router_job(None, STATIC_CHUNK_BYTES).ok()).collect();
    let mut large = Client::connect_at(&mut harness, Transport::Quic, ipv4_client(41, 50_000));
    large.send(&mut harness, &build_request(WIRE_OP_QUERY, b"", b"/large", b"", 0));
    mem::swap(&mut harness.core, &mut other);
    let mut small = Client::connect_at(&mut harness, Transport::Quic, ipv4_client(41, 50_001));
    small.send(&mut harness, &build_request(WIRE_OP_QUERY, b"", b"/small", b"", 0));
    mem::swap(&mut harness.core, &mut other);
    assert_eq!(shared.line_count(Gate::Start), 2, "both asks wait for a slot");
    fillers.pop();
    let address = shared
        .admit_tcp(IpKey::from_ip(ipv4_client(41, 0).ip()), harness.now)
        .unwrap();
    let running = shared.try_acquire_router_job(address.ip_counters(), STATIC_CHUNK_BYTES);
    assert!(running.is_ok(), "a job of the address takes the freed slot");
    fillers.pop();

    harness.core.resume_memory_paused(harness.now);
    assert_eq!(
        (shared.line_count(Gate::Start), count_address_asks(&harness)),
        (1, 1),
        "the large ask waits at its address and the small ask of the other thread stays in the line behind it"
    );
    drop((running, fillers, address));
}

#[rustfmt::skip]
struct HeldLarge {
    harness   : Harness,
    other     : ServerCore,
    polls     : Vec<Poll>,
    large     : Client,
    large_key : Key,
    small     : Client,
}

fn hold_large_ask_beside_a_small_job() -> HeldLarge {
    let mut harness = build_raised_large_harness();
    let shared = harness.core.shared().clone();
    let mut polls = register_polls(&shared, TEST_IO_WORKERS);
    let mut other = ServerCore::new(harness.catalog.clone(), &harness.configs, 1, true);
    let large_query = build_request(WIRE_OP_QUERY, b"", b"/large", b"", 0);
    harness.hold_jobs = true;
    mem::swap(&mut harness.core, &mut other);
    let mut small = Client::connect_at(&mut harness, Transport::Quic, ipv4_client(41, 50_001));
    small.send(&mut harness, &build_request(WIRE_OP_QUERY, b"", b"/small", b"", 0));
    assert_eq!(harness.core.jobs.pending.len(), 1);
    mem::swap(&mut harness.core, &mut other);
    let mut large = Client::connect_at(&mut harness, Transport::Quic, ipv4_client(41, 50_000));
    let large_key = large.send(&mut harness, &large_query);
    assert_eq!(
        (harness.core.jobs.pending.len(), count_address_asks(&harness)),
        (0, 1),
        "the large ask waits for its address to go idle"
    );
    read_wakes(&mut polls);
    HeldLarge {
        harness,
        other,
        polls,
        large,
        large_key,
        small,
    }
}

fn build_raised_large_harness() -> Harness {
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = calls.clone();
    let router = Router::new()
        .query("/large", move |_| {
            let len = if counted.fetch_add(1, Ordering::SeqCst) == 0 {
                STALLED_REPLY
            } else {
                1
            };
            Ok(RouteReply::bytes(vec![3u8; len]))
        })
        .query("/small", |_| Ok(RouteReply::text("small")));
    let limits = ServerLimits {
        max_memory_bytes: 128 << 20,
        ..ServerLimits::default()
    };
    let mut harness = Harness::with_router(limits, router);
    let mut raiser = Client::connect_at(&mut harness, Transport::Quic, ipv4_client(40, 50_000));
    raiser.send(&mut harness, &build_request(WIRE_OP_QUERY, b"", b"/large", b"", 0));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(STALLED_REPLY >= harness.core.shared().rules().ip_cap / 2);
    harness
}

#[derive(Copy, Clone, Debug)]
enum Ending {
    Stop,
    Reset,
    Close,
    TlsError,
    Removal,
    Deadline,
}

/// Whether the exchange of `key` on the one peer of its transport waits at `gate` with the ticket of its ask.
fn waits_at(harness: &Harness, key: Key, gate: Gate) -> bool {
    let exchange = match key {
        Key::Quic(stream) => (harness.core.quic.values().next()).and_then(|peer| peer.exchanges.get(&stream)),
        Key::Tcp(stream) => (harness.core.mux_peers().next()).and_then(|peer| peer.exchanges.get(&stream)),
    };
    exchange
        .and_then(Exchange::ticket)
        .is_some_and(|ticket| ticket.id().gate == gate)
}
