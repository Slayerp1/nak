use std::net::{Ipv6Addr, SocketAddr};
use std::sync::Mutex;
use std::time::Duration;

use nak_abi::delegation::DelegationSan;
use nak_abi::route::split_route;
use nak_abi::wire::{
    ERR_CANCELLED, ERR_WIRE_VERSION_BASE, Flight1RequestHeader, MAX_RESPONSE_BYTES, MAX_SLUG_BYTES,
    MAX_SQE_SEND_BYTES_PER_FRAME, MAX_STREAM_CHUNK_BYTES, MUX_KIND_CREDIT, MUX_KIND_DATA, MUX_KIND_HEADERS,
    MUX_MAX_DATA_PAYLOAD, MUX_MAX_STREAMS, MuxFrameHeader, NAK1_WIRE_VERSION, TRANSPORT_ERR_OVERSIZED, WIRE_OP_STREAM,
};
use nak_pack::{build_delegation, derive_pubkey};
use nak_transport::MIN_SERVER_SEND_WINDOW;

use super::memory::{fill_memory_of_another_ip, fill_share_of_address, read_wakes};
use super::upstreams::{Client, Link, Seen};
use super::*;
use crate::catalog::AppFiles;
use crate::limits::{
    AddressValidation, HANDSHAKE_TIMEOUT, HANDSHAKE_WINDOW, HEADER_TIMEOUT, REJECTION_SUMMARY_INTERVAL, RETRY_THRESHOLD,
};
use crate::router::Reply as RouteReply;
use crate::startup::{SECS_PER_DAY, first_expiry_warning_secs};
use crate::static_files::{STATIC_CHUNK_BYTES, StaticOpenError, StaticRequest};
use crate::stream::StreamWriter;
use crate::test_support::{FixedClock, NOW, SERVER_KEY, build_limits_for_cap, build_test_sizing, mark_early};

const RAW_TLS_PART: usize = 16 << 10;
const TEST_STATIC_CAP: u32 = 64 << 10;

#[test]
fn cross_endpoint_zero_rtt_ticket_replay_is_rejected_on_the_second_core() {
    let mut harness = Harness::new();
    let mut second_core = ServerCore::new(harness.catalog.clone(), &harness.configs, 1, true);
    let config = build_client_quic_config(None, Arc::new(SystemClock), Arc::default()).unwrap();

    // Warm one single-use session ticket on the first ServerCore
    let mut warm = harness.connect_quic(config.clone());
    let list = build_request(WIRE_OP_LIST_APPS, b"", b"", b"", 0);
    assert!(matches!(harness.ask_quic(&mut warm, &list), Reply::Bytes(_)));

    let mut first = harness.start_quic_at(config, ipv4_client(1, 51_000));
    assert!(first.connection.has_0rtt());
    let early_stream = first.write(&mark_early(list), true);

    // Capture the raw Initial + 0-RTT UDP datagrams so an identical copy can be replayed to second_core
    let mut captured = Vec::new();
    let mut buffer = Vec::new();
    while let Some(transmit) = first.connection.poll_transmit(harness.now, 1, &mut buffer) {
        captured.push(buffer[..transmit.size].to_vec());
        buffer.clear();
    }
    assert!(!captured.is_empty());

    // First ServerCore consumes the ticket and answers the 0-RTT stream immediately
    for packet in &captured {
        harness.core.handle_datagram(
            harness.now,
            first.addr,
            Some(SERVER.ip()),
            None,
            BytesMut::from(&packet[..]),
        );
    }
    harness.pump_quic(&mut first);
    assert!(first.connection.accepted_0rtt());
    assert!(matches!(first.read(early_stream), Reply::Bytes(_)));

    // Replaying the exact captured Initial + 0-RTT flight against second_core fails ticket consumption
    for packet in &captured {
        second_core.handle_datagram(
            harness.now,
            first.addr,
            Some(SERVER.ip()),
            None,
            BytesMut::from(&packet[..]),
        );
    }
    assert_eq!(second_core.quic.len(), 1);
    let replayed_peer = second_core.quic.values().next().unwrap();
    assert!(replayed_peer.exchanges.is_empty());
}

#[test]
fn unread_128_stream_request_stall_stays_within_the_stream_windows_while_honest_clients_succeed() {
    // 128-stream 8,271-byte incomplete-header stall on QUIC and TCP holds one stream window per stream
    let max_meta = build_meta(b"k", &vec![b'v'; MAX_SQE_META_BYTES - 5]);
    let full_max_head = build_request(
        WIRE_OP_QUERY,
        &[b's'; MAX_SLUG_BYTES],
        &[b'/'; MAX_ROUTE_BYTES],
        &max_meta,
        0,
    );
    assert_eq!(full_max_head.len(), MAX_REQUEST_HEADERS_BYTES as usize);
    let partial_head = &full_max_head[..full_max_head.len() - 1];

    let mut head_harness = Harness::new();
    let head_cfg = build_client_quic_config(None, Arc::new(SystemClock), Arc::default()).unwrap();
    let mut quic_partial = head_harness.connect_quic_at(head_cfg.clone(), ipv4_client(14, 52_010));
    let mut quic_opened = 0usize;
    let mut quic_partial_sent = 0usize;
    while let Some(stream) = quic_partial.connection.streams().open(Dir::Bi) {
        quic_opened += 1;
        if let Ok(n) = quic_partial.connection.send_stream(stream).write(partial_head) {
            quic_partial_sent += n;
        }
    }
    send_client_flight(&mut head_harness.core, &mut quic_partial, head_harness.now);
    assert_eq!(quic_opened, MUX_MAX_STREAMS);
    let windows = MUX_MAX_STREAMS * MUX_INITIAL_REQ_STREAM_CREDIT as usize;
    assert_eq!(quic_partial_sent, MUX_MAX_STREAMS * partial_head.len());
    let quic_mem = head_harness.core.shared().memory_used();
    assert!(quic_mem > 0 && quic_mem <= windows);

    let mut honest_after_partial = head_harness.connect_quic_at(head_cfg, ipv4_client(15, 52_011));
    assert_eq!(
        head_harness.ask_quic(&mut honest_after_partial, &build_open(b"/", 0)),
        Reply::Bytes(build_flight1(FLIGHT1_NAK_FOLLOWS, "", &head_harness.index))
    );

    let mut tcp_head_harness = Harness::new();
    let mut tcp_partial = tcp_head_harness.connect_tcp_at(ipv4_client(16, 52_012)).unwrap();
    let mut tcp_opened = 0usize;
    while tcp_partial
        .link
        .mux_mut()
        .open_stream(partial_head.to_vec(), MUX_FILE_INITIAL_CREDIT, false)
        .is_some()
    {
        tcp_opened += 1;
    }
    tcp_head_harness.pump_tcp(&mut tcp_partial);
    assert_eq!(tcp_opened, MUX_MAX_STREAMS);
    // Unparsed TCP headers stay unconsumed in the mux within the window of their stream across RTTs, charged as read
    let tcp_mem = tcp_head_harness.core.shared().memory_used();
    assert_eq!(tcp_mem, MUX_MAX_STREAMS * partial_head.len());

    let mut honest_tcp_after = tcp_head_harness.connect_tcp_at(ipv4_client(17, 52_013)).unwrap();
    let ok_stream = honest_tcp_after
        .link
        .mux_mut()
        .open_stream(build_open(b"/", 0), MUX_FILE_INITIAL_CREDIT, true)
        .unwrap();
    assert_eq!(
        tcp_head_harness.read_tcp_reply(&mut honest_tcp_after, ok_stream),
        Reply::Bytes(build_flight1(FLIGHT1_NAK_FOLLOWS, "", &tcp_head_harness.index))
    );
}

#[test]
fn catalog_responses_count_only_their_packet_records_while_static_chunks_count_in_flight_and_release_on_ack() {
    let mut harness = Harness::new();
    harness.dir.write("chunk.bin", &vec![0x77u8; STATIC_CHUNK_BYTES]);
    let config = build_client_quic_config(None, Arc::new(SystemClock), Arc::default()).unwrap();

    // Static QUERY reserves STATIC_CHUNK_BYTES while InFlight and keeps the chunk counted until ACKed
    harness.hold_jobs = true;
    let mut static_quic = harness.connect_quic_at(config.clone(), ipv4_client(18, 52_800));
    let chunk_stream = static_quic.write(&build_request(WIRE_OP_QUERY, b"", b"/chunk.bin", b"", 0), true);
    send_client_flight(&mut harness.core, &mut static_quic, harness.now);
    assert!(harness.core.shared().memory_used() >= STATIC_CHUNK_BYTES);

    harness.hold_jobs = false;
    assert!(harness.drain_jobs());
    let static_packets = drain_server_flight(&mut harness.core, harness.now);
    assert!(harness.core.shared().memory_used() >= STATIC_CHUNK_BYTES);
    feed_client_packets(&mut static_quic, &static_packets, harness.now);
    harness.pump_quic(&mut static_quic);
    assert!(matches!(static_quic.read(chunk_stream), Reply::Bytes(_)));
    harness.now += Duration::from_millis(30);
    static_quic.connection.handle_timeout(harness.now);
    harness.pump_quic(&mut static_quic);
    assert_eq!(harness.core.shared().memory_used(), 0);

    // One IP stalling 64 TCP connections * 128 zero-credit OPEN_APP /large streams plus 128 QUIC streams
    // leaves zero-copy Catalog slices uncounted so the global counter stays under the cap. The QUIC peer acknowledges
    // every packet and holds back its credit, and it is charged the records of the bytes `quinn-proto` holds for it
    let attacker_ip = IpAddr::V4(Ipv4Addr::new(198, 51, 100, 180));
    let open_large = build_open(b"/large", 0);
    let mut stalled_tcp = Vec::with_capacity(64);
    for batch in 0..2u16 {
        if batch == 1 {
            harness.now += HANDSHAKE_WINDOW;
        }
        for index in 0..32u16 {
            let port = 52_810 + batch * 32 + index;
            let mut client = harness.connect_tcp_at(SocketAddr::new(attacker_ip, port)).unwrap();
            for _ in 0..MUX_MAX_STREAMS {
                client.link.mux_mut().open_stream(open_large.clone(), 0, true).unwrap();
            }
            harness.pump_tcp(&mut client);
            stalled_tcp.push(client);
        }
    }
    let mut stalled_quic = harness.connect_quic_at(config.clone(), ipv4_client(181, 52_900));
    while let Some(stream) = stalled_quic.connection.streams().open(Dir::Bi) {
        let mut send = stalled_quic.connection.send_stream(stream);
        send.write(&open_large).unwrap();
        send.finish().unwrap();
    }
    harness.pump_quic(&mut stalled_quic);

    assert!(!harness.core.shared().is_over_memory_cap());
    let stalled = find_quic_handle(&harness, stalled_quic.addr);
    let records = (harness.core.quic.get_mut(&stalled).unwrap()).calculate_record_bytes();
    assert!(records > 0);
    assert!(harness.core.shared().memory_used() - records < 256 * 1024);

    let mut honest = harness.connect_quic_at(config, ipv4_client(182, 52_901));
    assert!(matches!(
        harness.ask_quic(&mut honest, &build_open(b"/", 0)),
        Reply::Bytes(_)
    ));
}

#[test]
fn closed_quic_peers_count_their_unacked_chunks_until_drained_and_a_request_they_held_at_a_gate_runs_after() {
    for is_closed_by_server in [true, false] {
        let router = Router::new().query("/feed", |_| Ok(RouteReply::text("feed")));
        let mut harness = Harness::with_router(ServerLimits::default(), router);
        harness
            .dir
            .write("two_chunks.bin", &vec![0x42u8; 2 * STATIC_CHUNK_BYTES]);
        // Another address holds the counter 96 KiB under its cap, so the chunks of the stalled peers pass it, and its
        // request windows leave each stalled peer the slot of a second request
        let filler = fill_memory_of_another_ip(&harness, 96 * 1024);
        let start = harness.now;
        let mut waiting = harness.connect_tcp_at(ipv4_client(40, 53_200)).unwrap();
        waiting.link.mux_mut().set_keep_alive(true, start);
        let config = build_client_quic_config(None, Arc::new(SystemClock), Arc::default()).unwrap();
        let mut stalled: Vec<QuicClient> = (0..3)
            .map(|index| harness.connect_quic_at(config.clone(), ipv4_client(41 + index, 53_201)))
            .collect();

        // The packets of the server do not reach the clients, so the chunk bytes in each send window stay unacked,
        // and three send windows of half the memory pass the cap
        for client in &mut stalled {
            client.write(&build_request(WIRE_OP_QUERY, b"", b"/two_chunks.bin", b"", 0), true);
            send_client_flight(&mut harness.core, client, harness.now);
        }
        harness.drain_jobs();
        drain_server_flight(&mut harness.core, harness.now);
        assert!(harness.core.shared().is_over_memory_cap());
        let feed = waiting
            .link
            .mux_mut()
            .open_stream(
                build_request(WIRE_OP_QUERY, b"", b"/feed", b"", 0),
                MUX_FILE_INITIAL_CREDIT,
                true,
            )
            .unwrap();
        harness.pump_tcp(&mut waiting);
        assert!(holds_parked_ask(
            &harness.core.mux_peer(waiting.id).exchanges,
            Gate::Start
        ));

        for client in &mut stalled {
            if is_closed_by_server {
                // The server closes on the header deadline of a second request that stays short of its head
                let partial = client.connection.streams().open(Dir::Bi).unwrap();
                client
                    .connection
                    .send_stream(partial)
                    .write(&build_open(b"/", 0)[..1])
                    .unwrap();
            } else {
                client.connection.close(harness.now, VarInt::from_u32(0), Bytes::new());
            }
            send_client_flight(&mut harness.core, client, harness.now);
        }
        if is_closed_by_server {
            drain_server_flight(&mut harness.core, harness.now);
            harness.now = start + HEADER_TIMEOUT;
            harness.core.handle_timeout(harness.now);
        }
        let servers: Vec<ConnectionHandle> = harness.core.quic.keys().copied().collect();
        assert!((servers.iter()).all(|server| harness.core.quic[server].connection.is_closed()));
        while (servers.iter()).all(|server| harness.core.quic.contains_key(server)) {
            assert!(harness.core.shared().is_over_memory_cap());
            assert!(holds_parked_ask(
                &harness.core.mux_peer(waiting.id).exchanges,
                Gate::Start
            ));
            harness.now = harness.core.poll_timeout().unwrap();
            harness.core.handle_timeout(harness.now);
        }
        while !harness.core.quic.is_empty() {
            harness.now = harness.core.poll_timeout().unwrap();
            harness.core.handle_timeout(harness.now);
        }
        assert_eq!(
            harness.read_tcp_reply(&mut waiting, feed),
            Reply::Bytes(build_reply(OUTCOME_OK, CONTENT_UTF8, 0, b"feed"))
        );
        drop(filler);
        assert_eq!(harness.core.shared().memory_used(), 0);
    }
}

#[test]
fn global_memory_cap_pauses_the_tcp_credit_and_recovers_without_deadlock() {
    let small_limits = build_limits_for_cap(96 * 1024);
    let big_file = vec![0x42u8; 4 * STATIC_CHUNK_BYTES];
    let query_big = build_request(WIRE_OP_QUERY, b"", b"/big.bin", b"", 0);

    // QUIC pause and recovery on heap-backed static chunks
    let mut harness = Harness::with_limits(small_limits);
    harness.dir.write("big.bin", &big_file);
    let config = build_client_quic_config(None, Arc::new(SystemClock), Arc::default()).unwrap();
    let mut slow_client = harness.connect_quic_at(config.clone(), ipv4_client(20, 53_000));
    let mut waiting_client = harness.connect_quic_at(config.clone(), ipv4_client(21, 53_001));
    assert_eq!(harness.core.shared().memory_used(), 0);

    // Slow client requests /big.bin (256 KB) twice without acknowledging packets. Its send window holds half of the
    // 96 KB, and the chunks read behind it pass the cap
    let big_streams = [slow_client.write(&query_big, true), slow_client.write(&query_big, true)];
    send_client_flight(&mut harness.core, &mut slow_client, harness.now);
    while harness.drain_jobs() {}
    let mut initial_packets = drain_server_flight(&mut harness.core, harness.now);
    assert!(harness.core.shared().is_over_memory_cap());

    // Already-open waiting_client sends LIST_APPS, which needs no memory and gets its answer over the cap
    let Reply::Bytes(listed) =
        harness.ask_quic(&mut waiting_client, &build_request(WIRE_OP_LIST_APPS, b"", b"", b"", 0))
    else {
        panic!("a request without memory answers over the cap");
    };
    assert_eq!(&listed[RESPONSE_BYTES..], &harness.catalog.body()[..]);

    // Outbound writes and ACKs drain unhindered on slow_client, freeing memory and waking waiting_client
    feed_client_packets(&mut slow_client, &initial_packets, harness.now);
    initial_packets.clear();
    let mut drained = [Vec::new(), Vec::new()];
    let mut is_eof = [false; 2];
    for _ in 0..64 {
        for (index, &stream) in big_streams.iter().enumerate() {
            is_eof[index] = is_eof[index] || slow_client.drain_available(stream, &mut drained[index]);
        }
        harness.pump_quic_clients(&mut [&mut slow_client, &mut waiting_client]);
        if is_eof == [true; 2] {
            break;
        }
        harness.now += Duration::from_millis(30);
        slow_client.connection.handle_timeout(harness.now);
    }
    assert_eq!(is_eof, [true; 2]);
    assert!(!harness.core.shared().is_over_memory_cap());
    for reply in &drained {
        assert_eq!(reply, &build_unary_ok(&big_file));
    }

    harness.now += Duration::from_millis(30);
    slow_client.connection.handle_timeout(harness.now);
    waiting_client.connection.handle_timeout(harness.now);
    harness.pump_quic_clients(&mut [&mut slow_client, &mut waiting_client]);
    assert_eq!(harness.core.shared().memory_used(), 0);

    let mut fresh = harness.connect_quic_at(config, ipv4_client(24, 53_004));
    assert!(matches!(
        harness.ask_quic(&mut fresh, &build_open(b"/", 0)),
        Reply::Bytes(_)
    ));

    // TCP pause and recovery via STOP on two 0-credit static streams (128 KB > 96 KB cap)
    let mut tcp_harness = Harness::with_limits(small_limits);
    tcp_harness.dir.write("big.bin", &big_file);
    let mut slow_tcp = tcp_harness.connect_tcp_at(ipv4_client(25, 53_010)).unwrap();
    let mut waiting_tcp = tcp_harness.connect_tcp_at(ipv4_client(26, 53_011)).unwrap();

    let stalled_a = slow_tcp.link.mux_mut().open_stream(query_big.clone(), 0, true).unwrap();
    let stalled_b = slow_tcp.link.mux_mut().open_stream(query_big, 0, true).unwrap();
    tcp_harness.pump_tcp(&mut slow_tcp);
    assert!(tcp_harness.core.shared().is_over_memory_cap());

    // A waiting TCP client opens the most streams of a connection with the largest heads while server credit is paused
    let path = [b"/".as_slice(), &[b'p'; MAX_ROUTE_BYTES - 1]].concat();
    let meta = build_meta(b"k", &vec![b'v'; MAX_SQE_META_BYTES - 5]);
    let big_req = build_request(WIRE_OP_QUERY, b"", &path, &meta, 0);
    let count = MUX_MAX_STREAMS;
    let waiter_streams: Vec<u32> = (0..count)
        .map(|_| {
            waiting_tcp
                .link
                .mux_mut()
                .open_stream(big_req.clone(), MUX_FILE_INITIAL_CREDIT, true)
                .unwrap()
        })
        .collect();
    let initial_events = tcp_harness.pump_tcp(&mut waiting_tcp);
    let last_stream = *waiter_streams.last().unwrap();
    assert!(
        !initial_events
            .iter()
            .any(|event| matches!(event, MuxEvent::Fin { stream_id } if *stream_id == last_stream))
    );

    // Sending STOP on slow_tcp frees queued static chunks immediately, unpauses credit, and finishes last_stream
    slow_tcp.link.mux_mut().stop_recv(stalled_a, ERR_CANCELLED);
    slow_tcp.link.mux_mut().stop_recv(stalled_b, ERR_CANCELLED);
    tcp_harness.pump_tcp(&mut slow_tcp);
    assert!(!tcp_harness.core.shared().is_over_memory_cap());

    let resumed_events = tcp_harness.pump_tcp(&mut waiting_tcp);
    assert!(
        resumed_events
            .iter()
            .any(|event| matches!(event, MuxEvent::Fin { stream_id } if *stream_id == last_stream))
    );
    assert!(tcp_harness.connect_tcp_at(ipv4_client(28, 53_013)).is_some());
}

#[test]
fn quic_client_handshake_crypto_abort_records_tls_rejection_and_clears_half_open_before_drain() {
    let mut harness = Harness::new();
    let wrong_key_config = build_client_quic_config(Some([0xEE; 32]), Arc::new(SystemClock), Arc::default()).unwrap();
    let mut client = harness.start_quic_at(wrong_key_config, ipv4_client(29, 53_500));

    send_client_flight(&mut harness.core, &mut client, harness.now);
    assert_eq!(harness.core.shared().half_open_quic(), 1);
    let server_flight = drain_server_flight(&mut harness.core, harness.now);
    feed_client_packets(&mut client, &server_flight, harness.now);

    // Client rejects the certificate and sends CONNECTION_CLOSE with a TLS alert while the peer enters 3-PTO drain
    send_client_flight(&mut harness.core, &mut client, harness.now);
    assert_eq!(harness.core.quic.len(), 1);
    assert_eq!(harness.core.shared().half_open_quic(), 0);

    let lines = harness
        .core
        .shared()
        .run_housekeeping(harness.now + REJECTION_SUMMARY_INTERVAL, NOW + 60);
    assert_eq!(
        lines,
        ["rejected 1 connection (tls_or_alpn=1)"],
        "an address without a finished handshake is not named"
    );
}

#[test]
fn quic_retry_activates_strictly_above_128_half_open_for_cold_initials_and_banked_tokens() {
    let mut harness = Harness::with_limits(ServerLimits {
        max_connections_per_ip: 2,
        ..ServerLimits::default()
    });
    let clock = Arc::new(SystemClock);

    // Warm one NEW_TOKEN on a distinct IP before opening 128 half-open handshakes, then advance past drain
    let token_config = build_client_quic_config(None, clock.clone(), Arc::default()).unwrap();
    let mut warm = harness.connect_quic_at(token_config.clone(), ipv4_client(250, 54_999));
    warm.connection.close(harness.now, VarInt::from_u32(0), Bytes::new());
    harness.pump_quic(&mut warm);
    harness.now += IDLE_TIMEOUT + Duration::from_secs(10);
    harness.core.handle_timeout(harness.now);
    harness.now += Duration::from_secs(10);
    harness.core.handle_timeout(harness.now);
    assert_eq!(harness.core.shared().half_open_quic(), 0);

    // Saturate a validated victim IP at max_connections_per_ip = 2 so spoofed Initials cannot reflect Retry to it
    let saturated_victim = IpAddr::V4(Ipv4Addr::new(198, 51, 100, 88));
    let _v1 = harness
        .connect_tcp_at(SocketAddr::new(saturated_victim, 54_800))
        .unwrap();
    let _v2 = harness
        .connect_tcp_at(SocketAddr::new(saturated_victim, 54_801))
        .unwrap();

    // 1..=128 cold unvalidated Initials are accepted directly without Retry
    let cold_config = build_client_quic_config(None, clock, Arc::default()).unwrap();
    let mut half_open = Vec::with_capacity(RETRY_THRESHOLD);
    for index in 0..RETRY_THRESHOLD {
        let addr = SocketAddr::new(
            IpAddr::V4(Ipv4Addr::new(10, 20, (index / 200) as u8, (index % 200 + 1) as u8)),
            54_000 + index as u16,
        );
        let mut client = harness.start_quic_at(cold_config.clone(), addr);
        send_client_flight(&mut harness.core, &mut client, harness.now);
        let replies = drain_server_flight(&mut harness.core, harness.now);
        assert!(!replies.is_empty());
        // QUIC v1 Retry long-header byte has fixed bits 0b1111_xxxx (packet type 0b11)
        assert_ne!(replies[0].1[0] & 0xF0, 0xF0, "unexpected Retry at {index}");
        half_open.push(client);
    }
    assert_eq!(harness.core.shared().half_open_quic(), RETRY_THRESHOLD);

    // Spoofed Initial claiming saturated_victim while half_open == 128 is ignored (0 B, zero Retry reflection)
    let mut spoofed_to_victim = harness.start_quic_at(cold_config.clone(), SocketAddr::new(saturated_victim, 54_802));
    send_client_flight(&mut harness.core, &mut spoofed_to_victim, harness.now);
    assert!(drain_server_flight(&mut harness.core, harness.now).is_empty());

    // 129th cold unvalidated Initial receives a Retry packet and completes after echoing the Retry token
    let mut retried = harness.start_quic_at(cold_config, ipv4_client(200, 54_500));
    send_client_flight(&mut harness.core, &mut retried, harness.now);
    let retry_packets = drain_server_flight(&mut harness.core, harness.now);
    assert_eq!(retry_packets.len(), 1);
    assert_eq!(retry_packets[0].1[0] & 0xF0, 0xF0);
    assert_eq!(harness.core.shared().half_open_quic(), RETRY_THRESHOLD);

    feed_client_packets(&mut retried, &retry_packets, harness.now);
    harness.pump_quic(&mut retried);
    assert!(!retried.connection.is_handshaking());
    assert!(matches!(
        harness.ask_quic(&mut retried, &build_open(b"/", 0)),
        Reply::Bytes(_)
    ));

    // A client carrying a banked NEW_TOKEN gets a Retry while 128 handshakes remain half-open and completes after it
    let mut token_client = harness.start_quic_at(token_config, ipv4_client(250, 54_998));
    send_client_flight(&mut harness.core, &mut token_client, harness.now);
    let token_retry = drain_server_flight(&mut harness.core, harness.now);
    assert_eq!(token_retry.len(), 1);
    assert_eq!(token_retry[0].1[0] & 0xF0, 0xF0);
    feed_client_packets(&mut token_client, &token_retry, harness.now);
    harness.pump_quic(&mut token_client);
    assert!(!token_client.connection.is_handshaking());
}

// Catches an Initial past `RETRY_THRESHOLD` that does not claim its address, so one address that echoes `Retry` or
// spends banked `NEW_TOKEN`s holds every half-open slot and the handshakes of every other address are refused
#[test]
fn one_address_past_the_retry_threshold_stops_at_its_connection_cap_and_other_addresses_still_connect() {
    let per_ip = 8;
    let mut harness = Harness::with_limits(ServerLimits {
        max_connections_per_ip: per_ip,
        max_handshakes_per_ip: 16,
        ..ServerLimits::default()
    });
    let clock = Arc::new(SystemClock);
    let token_ip = IpAddr::V4(Ipv4Addr::new(198, 51, 100, 10));
    let source_ip = IpAddr::V4(Ipv4Addr::new(198, 51, 100, 200));
    let token_config = build_client_quic_config(None, clock.clone(), Arc::default()).unwrap();
    let mut warm = harness.connect_quic_at(token_config.clone(), SocketAddr::new(token_ip, 54_999));
    warm.connection.close(harness.now, VarInt::from_u32(0), Bytes::new());
    harness.pump_quic(&mut warm);
    harness.now += IDLE_TIMEOUT + HANDSHAKE_WINDOW;
    harness.core.handle_timeout(harness.now);
    assert_eq!(harness.core.shared().half_open_quic(), 0);

    let cold_config = build_client_quic_config(None, clock, Arc::default()).unwrap();
    let mut held = Vec::new();
    for index in 0..RETRY_THRESHOLD {
        let mut client = harness.start_quic_at(cold_config.clone(), SocketAddr::new(source_ip, 54_000 + index as u16));
        send_client_flight(&mut harness.core, &mut client, harness.now);
        let replies = drain_server_flight(&mut harness.core, harness.now);
        assert_ne!(replies[0].1[0] & 0xF0, 0xF0, "a Retry at {index}");
        held.push(client);
    }
    let mut raced = harness.start_quic_at(cold_config.clone(), SocketAddr::new(source_ip, 55_200));
    send_client_flight(&mut harness.core, &mut raced, harness.now);
    let raced_retry = drain_server_flight(&mut harness.core, harness.now);
    for index in RETRY_THRESHOLD..RETRY_THRESHOLD + per_ip {
        let mut client = harness.start_quic_at(cold_config.clone(), SocketAddr::new(source_ip, 54_000 + index as u16));
        send_client_flight(&mut harness.core, &mut client, harness.now);
        let retry = drain_server_flight(&mut harness.core, harness.now);
        assert_eq!(retry[0].1[0] & 0xF0, 0xF0, "{index}");
        feed_client_packets(&mut client, &retry, harness.now);
        send_client_flight(&mut harness.core, &mut client, harness.now);
        let replies = drain_server_flight(&mut harness.core, harness.now);
        feed_client_packets(&mut client, &replies, harness.now);
        assert!(!client.connection.is_closed(), "{index}");
        held.push(client);
    }
    assert_eq!(harness.core.shared().half_open_quic(), RETRY_THRESHOLD + per_ip);
    let mut past_cap = harness.start_quic_at(cold_config, SocketAddr::new(source_ip, 55_100));
    for _ in 0..2 {
        send_client_flight(&mut harness.core, &mut past_cap, harness.now);
        let replies = drain_server_flight(&mut harness.core, harness.now);
        feed_client_packets(&mut past_cap, &replies, harness.now);
    }
    assert_eq!(harness.core.shared().half_open_quic(), RETRY_THRESHOLD + per_ip);
    assert_eq!(
        harness.core.shared().take_pending_summary(harness.now),
        ["rejected 1 connection (per_ip_connections=1)"],
        "a token of an earlier connection does not prove the address"
    );
    feed_client_packets(&mut raced, &raced_retry, harness.now);
    send_client_flight(&mut harness.core, &mut raced, harness.now);
    let _ = drain_server_flight(&mut harness.core, harness.now);
    assert_eq!(
        harness.core.shared().take_pending_summary(harness.now),
        ["rejected 1 connection in last 1s (per_ip_connections=1), top: 198.51.100.200 (1)"],
        "the echo of a Retry proves the address"
    );

    let mut token_client = harness.start_quic_at(token_config, SocketAddr::new(token_ip, 55_000));
    send_client_flight(&mut harness.core, &mut token_client, harness.now);
    let token_retry = drain_server_flight(&mut harness.core, harness.now);
    assert_eq!(token_retry[0].1[0] & 0xF0, 0xF0);
    feed_client_packets(&mut token_client, &token_retry, harness.now);
    harness.pump_quic(&mut token_client);
    assert!(!token_client.connection.is_handshaking());
    assert!(!token_client.connection.is_closed());
}

#[test]
fn per_ip_caps_count_validated_peers_only_with_canonical_v4_and_v6_slash56_buckets() {
    let limits = ServerLimits {
        max_connections_per_ip: 2,
        max_handshakes_per_ip: 3,
        ..ServerLimits::default()
    };
    let mut harness = Harness::with_limits(limits);
    let victim = IpAddr::V4(Ipv4Addr::new(198, 51, 100, 77));

    // Warm two fresh NEW_TOKENs for victim IP, then drain and reset victim's 10s handshake window
    let token_cfg_a = build_client_quic_config(None, Arc::new(SystemClock), Arc::default()).unwrap();
    let token_cfg_b = build_client_quic_config(None, Arc::new(SystemClock), Arc::default()).unwrap();
    let mut warm_a = harness.connect_quic_at(token_cfg_a.clone(), SocketAddr::new(victim, 54_990));
    let mut warm_b = harness.connect_quic_at(token_cfg_b.clone(), SocketAddr::new(victim, 54_991));
    warm_a.connection.close(harness.now, VarInt::from_u32(0), Bytes::new());
    warm_b.connection.close(harness.now, VarInt::from_u32(0), Bytes::new());
    harness.pump_quic_clients(&mut [&mut warm_a, &mut warm_b]);
    harness.now += IDLE_TIMEOUT + Duration::from_secs(20);
    harness.core.handle_timeout(harness.now);
    harness.now += Duration::from_secs(10);
    harness.core.handle_timeout(harness.now);
    assert_eq!(harness.core.shared().active_connections(), 0);
    assert_eq!(harness.core.shared().half_open_quic(), 0);

    // Spoofed Initials replaying harvested NEW_TOKENs or cold Initials leave victim's per-IP quota untouched
    for (cfg, port) in [(token_cfg_a, 54_992), (token_cfg_b, 54_993)] {
        let mut spoofed_token = harness.start_quic_at(cfg, SocketAddr::new(victim, port));
        send_client_flight(&mut harness.core, &mut spoofed_token, harness.now);
        let _ = drain_server_flight(&mut harness.core, harness.now);
    }
    assert_eq!(harness.core.shared().half_open_quic(), 2);
    for port in 55_000..55_016 {
        let cfg = build_client_quic_config(None, Arc::new(SystemClock), Arc::default()).unwrap();
        let mut spoofed = harness.start_quic_at(cfg, SocketAddr::new(victim, port));
        send_client_flight(&mut harness.core, &mut spoofed, harness.now);
        let _ = drain_server_flight(&mut harness.core, harness.now);
    }

    // Real victim connects twice up to max_connections_per_ip = 2
    let first_victim = harness
        .connect_tcp_at(SocketAddr::new(victim, 55_100))
        .expect("first validated victim connection succeeds");
    let _second_victim = harness
        .connect_tcp_at(SocketAddr::new(victim, 55_101))
        .expect("second validated victim connection succeeds");

    // Dual-stack IPv4-mapped IPv6 buckets with 198.51.100.77 (/32), leaving the zero /56 prefix free
    let mapped_v6 = IpAddr::V6(Ipv4Addr::new(198, 51, 100, 77).to_ipv6_mapped());
    assert!(
        harness
            .core
            .accept_link(Some(SocketAddr::new(mapped_v6, 55_102)), harness.now)
            .is_none()
    );
    let loopback_slash56 = IpAddr::V6(Ipv6Addr::new(0, 0, 0, 0, 0, 0, 0, 2));
    assert!(
        harness
            .connect_tcp_at(SocketAddr::new(loopback_slash56, 55_103))
            .is_some()
    );

    // Unvalidated QUIC Initial from already-saturated victim IP gets Ignore (0 response bytes)
    let cfg = build_client_quic_config(None, Arc::new(SystemClock), Arc::default()).unwrap();
    let mut over_cap_unvalidated = harness.start_quic_at(cfg, SocketAddr::new(victim, 55_104));
    send_client_flight(&mut harness.core, &mut over_cap_unvalidated, harness.now);
    assert!(drain_server_flight(&mut harness.core, harness.now).is_empty());

    // Closing one victim connection frees 1 connection slot for handshake #3, then handshake #4 hits 3/10s rate cap
    harness.core.handle_link_eof(first_victim.id, harness.now);
    let third_victim = harness
        .connect_tcp_at(SocketAddr::new(victim, 55_105))
        .expect("third handshake within 10s succeeds");
    harness.core.handle_link_eof(third_victim.id, harness.now);
    assert!(
        harness
            .core
            .accept_link(Some(SocketAddr::new(victim, 55_106)), harness.now)
            .is_none()
    );

    // Advancing past the 10s handshake window replenishes victim's handshake rate budget
    harness.now += HANDSHAKE_WINDOW;
    assert!(harness.connect_tcp_at(SocketAddr::new(victim, 55_107)).is_some());

    // IPv6 /56 prefix bucketing groups addresses in one /56 subnet while keeping adjacent /56 subnets separate
    let v6_a = IpAddr::V6("2001:db8:1:2::1".parse().unwrap());
    let v6_b = IpAddr::V6("2001:db8:1:ff::1".parse().unwrap());
    let v6_c = IpAddr::V6("2001:db8:1:3::42".parse().unwrap());
    let v6_other = IpAddr::V6("2001:db8:1:100::1".parse().unwrap());
    assert!(harness.connect_tcp_at(SocketAddr::new(v6_a, 55_200)).is_some());
    assert!(harness.connect_tcp_at(SocketAddr::new(v6_b, 55_201)).is_some());
    assert!(
        harness
            .core
            .accept_link(Some(SocketAddr::new(v6_c, 55_202)), harness.now)
            .is_none()
    );
    assert!(harness.connect_tcp_at(SocketAddr::new(v6_other, 55_203)).is_some());

    // Three concurrent cold QUIC handshakes from one IP complete two and close the third at Event Connected
    let cold_ip = IpAddr::V4(Ipv4Addr::new(198, 51, 100, 99));
    let q_cfg = build_client_quic_config(None, Arc::new(SystemClock), Arc::default()).unwrap();
    let mut q1 = harness.start_quic_at(q_cfg.clone(), SocketAddr::new(cold_ip, 55_300));
    let mut q2 = harness.start_quic_at(q_cfg.clone(), SocketAddr::new(cold_ip, 55_301));
    let mut q3 = harness.start_quic_at(q_cfg, SocketAddr::new(cold_ip, 55_302));
    for client in [&mut q1, &mut q2, &mut q3] {
        send_client_flight(&mut harness.core, client, harness.now);
    }
    harness.pump_quic_clients(&mut [&mut q1, &mut q2, &mut q3]);
    let outcomes = [
        harness.ask_quic(&mut q1, &build_open(b"/", 0)),
        harness.ask_quic(&mut q2, &build_open(b"/", 0)),
        harness.ask_quic(&mut q3, &build_open(b"/", 0)),
    ];
    let ok_count = outcomes.iter().filter(|reply| matches!(reply, Reply::Bytes(_))).count();
    let closed_count = outcomes.iter().filter(|reply| matches!(reply, Reply::Closed)).count();
    assert_eq!((ok_count, closed_count), (2, 1));
    let names = "198.51.100.77 (2), 198.51.100.99 (1), 2001:db8:1::/56 (1)";
    assert_eq!(
        harness.core.shared().take_pending_summary(harness.now),
        [format!(
            "rejected 5 connections (per_ip_connections=4, per_ip_handshakes=1), top: {names}"
        )],
        "an unvalidated Initial is not named"
    );
}

#[test]
fn handshake_5s_and_slowloris_10s_header_timeouts_close_stalled_quic_and_tcp_connections() {
    let mut harness = Harness::new();
    let t0 = harness.now;

    // 5s QUIC handshake timeout (cold Initial without client Handshake Finished)
    let cfg = build_client_quic_config(None, Arc::new(SystemClock), Arc::default()).unwrap();
    let mut half_quic = harness.start_quic_at(cfg.clone(), ipv4_client(30, 56_000));
    send_client_flight(&mut harness.core, &mut half_quic, t0);
    let _ = drain_server_flight(&mut harness.core, t0);
    let quic_handle = *harness.core.quic.keys().next().unwrap();

    // 5s TCP handshake timeout (accepted TCP socket without TLS ClientHello)
    let half_tcp = harness.core.accept_link(Some(ipv4_client(31, 56_001)), t0).unwrap().id;

    harness.core.handle_timeout(t0 + Duration::from_millis(4_900));
    assert!(!harness.core.quic[&quic_handle].connection.is_closed());
    assert!(harness.core.links.contains_key(&half_tcp));

    harness.core.handle_timeout(t0 + HANDSHAKE_TIMEOUT);
    assert!(harness.core.quic[&quic_handle].connection.is_closed());
    assert!(!harness.core.links.contains_key(&half_tcp));
    assert_eq!(harness.core.poll_ready_link(), Some(half_tcp));
    assert_eq!(
        harness.core.shared().take_pending_summary(t0 + HANDSHAKE_TIMEOUT),
        ["rejected 2 connections (handshake_timeout=2), top: 198.51.100.31 (1)"],
        "the QUIC client did not prove its address"
    );

    // 10s QUIC Slowloris stream header timeout (1 byte dripped every 4s does not extend header_deadline)
    let mut slow_harness = Harness::new();
    let start = slow_harness.now;
    let mut slow_quic = slow_harness.connect_quic_at(cfg, ipv4_client(32, 56_010));
    let full_open = build_open(b"/hello", 0);
    let stream = slow_quic.connection.streams().open(Dir::Bi).unwrap();
    slow_quic.connection.send_stream(stream).write(&full_open[..1]).unwrap();
    slow_harness.pump_quic(&mut slow_quic);

    for step_secs in [4u64, 8] {
        slow_harness.now = start + Duration::from_secs(step_secs);
        let index = step_secs as usize / 4;
        slow_quic
            .connection
            .send_stream(stream)
            .write(&full_open[index..index + 1])
            .unwrap();
        slow_harness.pump_quic(&mut slow_quic);
        slow_harness.core.handle_timeout(slow_harness.now);
        assert!(!slow_harness.core.quic[&slow_quic.handle].connection.is_closed());
    }

    slow_harness.now = start + HEADER_TIMEOUT;
    slow_harness.core.handle_timeout(slow_harness.now);
    assert!(slow_harness.core.quic[&slow_quic.handle].connection.is_closed());
    assert_eq!(
        slow_harness.core.shared().take_pending_summary(slow_harness.now),
        ["rejected 1 connection (header_timeout=1), top: 198.51.100.32 (1)"]
    );

    // 10s TCP Slowloris timeout on partial Exchange header, partial MuxFrameHeader, and raw TLS 0x17 record
    let mut slow_tcp_exchange = slow_harness.connect_tcp_at(ipv4_client(33, 56_011)).unwrap();
    let tcp_start = slow_harness.now;
    let (slow_frame_id, mut slow_frame_tls) = connect_raw_tls(
        &mut slow_harness.core,
        ipv4_client(34, 56_012),
        Arc::new(SystemClock),
        tcp_start,
    );
    let (slow_record_id, _slow_record_tls) = connect_raw_tls(
        &mut slow_harness.core,
        ipv4_client(35, 56_013),
        Arc::new(SystemClock),
        tcp_start,
    );

    // Drip 1 byte of RequestHeader in the opening Headers event, then 1 byte per Data event at +4s and +8s
    let mux_stream = slow_tcp_exchange
        .link
        .mux_mut()
        .open_stream(full_open[..1].to_vec(), MUX_FILE_INITIAL_CREDIT, false)
        .unwrap();
    slow_harness.pump_tcp(&mut slow_tcp_exchange);

    // Drip 1 byte of a raw 8-byte MuxFrameHeader and 1 byte of an incomplete TLS 0x17 ciphertext record
    let raw_mux_header = MuxFrameHeader::new(1, 5, 20).unwrap().to_le_bytes();
    let raw_tls_record: [u8; 8] = [0x17, 0x03, 0x03, 0x00, 0x20, 0xAA, 0xBB, 0xCC];
    push_raw_tls(
        &mut slow_harness.core,
        slow_frame_id,
        &mut slow_frame_tls,
        &raw_mux_header[..1],
        tcp_start,
    );
    slow_harness
        .core
        .handle_link_bytes(slow_record_id, &raw_tls_record[..1], tcp_start);

    for step_secs in [4u64, 8] {
        let tick = tcp_start + Duration::from_secs(step_secs);
        slow_harness.now = tick;
        let index = step_secs as usize / 4;
        slow_tcp_exchange.link.mux_mut().send_data(
            mux_stream,
            Bytes::copy_from_slice(&full_open[index..index + 1]),
            false,
        );
        slow_harness.pump_tcp(&mut slow_tcp_exchange);

        push_raw_tls(
            &mut slow_harness.core,
            slow_frame_id,
            &mut slow_frame_tls,
            &raw_mux_header[index..index + 1],
            tick,
        );
        slow_harness
            .core
            .handle_link_bytes(slow_record_id, &raw_tls_record[index..index + 1], tick);

        slow_harness.core.handle_timeout(tick);
        assert!(slow_harness.core.links.contains_key(&slow_tcp_exchange.id));
        assert!(slow_harness.core.links.contains_key(&slow_frame_id));
        assert!(slow_harness.core.links.contains_key(&slow_record_id));
    }

    slow_harness.core.handle_timeout(tcp_start + HEADER_TIMEOUT);
    assert!(!slow_harness.core.links.contains_key(&slow_tcp_exchange.id));
    assert!(!slow_harness.core.links.contains_key(&slow_frame_id));
    assert!(!slow_harness.core.links.contains_key(&slow_record_id));

    // Complete TLS 1.3 KeyUpdate record keeps partial_record_since clear, whereas coalescing a trailing partial record arms it
    let ku_start = slow_harness.now + HEADER_TIMEOUT;
    let (ku_ok_id, mut ku_ok_tls) = connect_raw_tls(
        &mut slow_harness.core,
        ipv4_client(36, 56_014),
        Arc::new(SystemClock),
        ku_start,
    );
    let (ku_coalesced_id, mut ku_coalesced_tls) = connect_raw_tls(
        &mut slow_harness.core,
        ipv4_client(37, 56_015),
        Arc::new(SystemClock),
        ku_start,
    );
    ku_ok_tls.refresh_traffic_keys().unwrap();
    let mut ku_ok_bytes = Vec::new();
    while ku_ok_tls.wants_write() {
        ku_ok_tls.write_tls(&mut ku_ok_bytes).unwrap();
    }
    slow_harness.core.handle_link_bytes(ku_ok_id, &ku_ok_bytes, ku_start);

    ku_coalesced_tls.refresh_traffic_keys().unwrap();
    let mut ku_plus_partial = Vec::new();
    while ku_coalesced_tls.wants_write() {
        ku_coalesced_tls.write_tls(&mut ku_plus_partial).unwrap();
    }
    ku_plus_partial.extend_from_slice(&raw_tls_record[..3]);
    slow_harness
        .core
        .handle_link_bytes(ku_coalesced_id, &ku_plus_partial, ku_start);

    slow_harness.core.handle_timeout(ku_start + HEADER_TIMEOUT);
    assert!(slow_harness.core.links.contains_key(&ku_ok_id));
    assert!(!slow_harness.core.links.contains_key(&ku_coalesced_id));
}

#[test]
fn the_first_summary_prints_at_once_a_rollup_after_60s_and_the_first_one_after_a_quiet_minute_at_once() {
    let dir = TempDir::create("logs-site");
    dir.write("index.nak", &build_image(&PUBLISHER_KEY, None));
    let keys = TempDir::create("logs-keys");
    let not_after = NOW + 15 * SECS_PER_DAY;
    let cert = build_delegation(
        &PUBLISHER_KEY,
        99,
        NOW - 60,
        not_after,
        derive_pubkey(&SERVER_KEY),
        &[DelegationSan::Ipv4([127, 0, 0, 1])],
    )
    .unwrap();
    let options = ServeOptions {
        target: dir.path().to_owned(),
        binds: vec![SERVER.ip()],
        port: Some(SERVER.port()),
        keys: KeyFiles::Delegation {
            cert: keys.write("cert.der", &cert),
            server_key: keys.write("server.key", &SERVER_KEY),
        },
        limits: ServerLimits {
            max_connections: 1,
            ..ServerLimits::default()
        },
        upstreams: Vec::new(),
        statics: Vec::new(),
        log_requests: false,
    };
    let site = Site::prepare(&options, NOW).unwrap();
    assert!(site.notices().is_empty());
    let sizing = build_test_sizing(&site.limits);
    let configs = ServerConfigs::build(&site, &sizing, Arc::new(FixedClock(NOW)), Arc::default()).unwrap();
    let mut core = ServerCore::new(site.catalog.clone(), &configs, 0, true);
    let t0 = Instant::now();

    // Quiet interval emits zero log lines
    assert!(
        core.shared()
            .run_housekeeping(t0 + REJECTION_SUMMARY_INTERVAL, NOW + 60)
            .is_empty()
    );

    // Admit 1 TCP connection, reject a 2nd on max_connections, then send an invalid stream_id = 0 DATA mux frame
    let (id, mut raw_tls) = connect_raw_tls(&mut core, CLIENT, Arc::new(FixedClock(NOW)), t0);
    assert!(core.accept_link(Some(ipv4_client(40, 57_000)), t0).is_none());

    let mut invalid_mux = MuxFrameHeader::new(0, MUX_KIND_DATA, 1).unwrap().to_le_bytes().to_vec();
    invalid_mux.push(0xAA);
    assert!(!push_raw_tls(&mut core, id, &mut raw_tls, &invalid_mux, t0));
    let mut close_out = Vec::new();
    assert_eq!(core.poll_link_bytes(id, &mut close_out, t0), LinkState::Closed);
    assert_eq!(core.shared().active_connections(), 0);

    assert_eq!(core.shared().find_next_housekeeping_at(t0, NOW), Some(t0));
    assert_eq!(
        core.shared().run_housekeeping(t0, NOW),
        ["rejected 2 connections (max_connections=1, protocol_error=1), top: 127.0.0.1 (1)"]
    );

    let t1 = t0 + Duration::from_secs(10);
    core.shared()
        .record_rejection(0, RejectionReason::MaxConnections, None, t1);
    let rollup_at = t0 + REJECTION_SUMMARY_INTERVAL;
    assert!(
        core.shared()
            .run_housekeeping(rollup_at - Duration::from_secs(1), NOW + 59)
            .is_empty()
    );
    assert_eq!(
        core.shared().run_housekeeping(rollup_at, NOW + 60),
        ["rejected 1 connection in last 60s (max_connections=1)"]
    );
    assert!(
        core.shared()
            .run_housekeeping(rollup_at + REJECTION_SUMMARY_INTERVAL, NOW + 120)
            .is_empty()
    );

    let t2 = rollup_at + REJECTION_SUMMARY_INTERVAL + Duration::from_secs(5);
    core.shared()
        .record_rejection(0, RejectionReason::ProtocolError, None, t2);
    assert_eq!(
        core.shared().run_housekeeping(t2, NOW + 125),
        ["rejected 1 connection (protocol_error=1)"]
    );

    // Daily delegation expiry warning fires upon entering the 14-day window, repeats every 24h, and handles post-expiry
    let warn_start = first_expiry_warning_secs(not_after);
    let t_warn = t0 + Duration::from_secs(300);
    assert!(core.shared().run_housekeeping(t_warn, warn_start - 1).is_empty());

    let day_1 = core.shared().run_housekeeping(t_warn, warn_start);
    assert_eq!(day_1.len(), 1);
    assert!(day_1[0].contains("in 13 days"), "{day_1:?}");

    assert!(
        core.shared()
            .run_housekeeping(t_warn, warn_start + SECS_PER_DAY - 1)
            .is_empty()
    );
    let day_2 = core.shared().run_housekeeping(t_warn, warn_start + SECS_PER_DAY);
    assert_eq!(day_2.len(), 1);
    assert!(day_2[0].contains("in 12 days"), "{day_2:?}");
    let last_days = [(12, "(in 1 day)"), (13, "(in under a day)")];
    for (day, left) in last_days {
        let warning = core.shared().run_housekeeping(t_warn, warn_start + day * SECS_PER_DAY);
        assert_eq!(warning.len(), 1);
        assert!(warning[0].contains(left), "{warning:?}");
    }

    let post_expiry = core.shared().run_housekeeping(t_warn, not_after + 10);
    assert_eq!(post_expiry.len(), 1);
    assert!(post_expiry[0].contains("delegation expired at"), "{post_expiry:?}");
}

#[test]
fn static_files_four_layer_path_and_key_hardening_rejects_traversal_devices_symlinks_keys_and_oversized_files() {
    let dir = TempDir::create("static-hardening");
    let outside = TempDir::create("static-outside");
    outside.write("secret.txt", b"outside-root");

    let index = build_image_with_symbols(&PUBLISHER_KEY, None, SYMBOL_TABLE);
    dir.write("index.nak", &index);
    dir.write("index.sym", SYMBOL_TABLE.as_bytes());
    dir.write("hello.nak", &build_image(&PUBLISHER_KEY, Some("hello")));
    dir.write("escaped_slug.nak", &build_image(&PUBLISHER_KEY, Some("escaped_slug")));
    dir.write("dot_slug.nak", &build_image(&PUBLISHER_KEY, Some("dot_slug")));

    dir.write("public.txt", b"public-ok");
    std::fs::create_dir_all(dir.path().join("dir")).unwrap();
    std::fs::write(dir.path().join("dir/inside.txt"), b"inside-ok").unwrap();
    std::fs::create_dir_all(dir.path().join("hello")).unwrap();
    std::fs::write(dir.path().join("hello/app.txt"), b"hello-ok").unwrap();
    dir.write(".env", b"DOTFILE=1");
    std::fs::create_dir_all(dir.path().join("sub/.git")).unwrap();
    std::fs::write(dir.path().join("sub/.git/config"), b"git-config").unwrap();
    std::fs::create_dir_all(dir.path().join(".dotdir")).unwrap();
    std::fs::write(dir.path().join(".dotdir/leak.txt"), b"dotdir-secret").unwrap();

    dir.write("secret.key", b"k");
    dir.write("Upper.KEY", b"k");
    dir.write("cert.PeM", b"p");
    dir.write("app.NaK", b"n");
    dir.write("debug.SyM", b"s");
    dir.write("index.nakidx", b"i");
    dir.write("photos.NakIdx", b"i");
    dir.write("äöü.KEY", b"utf8-key");
    dir.write("dev.key.bak", b"key-backup");
    dir.write("server.key.old", b"key-old");
    dir.write("privkey.pem.1", b"pem-rotated");
    dir.write("index.html~", b"editor-backup");
    dir.write("secret.\u{212A}ey", b"kelvin-key");
    dir.write("debug.\u{017F}ym", b"long-s-sym");

    #[cfg(unix)]
    {
        dir.write("con", b"unix-device-name");
        dir.write("prn.txt", b"unix-prn");
        dir.write("c:public.txt", b"unix-colon");
        dir.write("public.txt.", b"unix-trailing-dot");
        dir.write("public.txt ", b"unix-trailing-space");
        dir.write("HIDDEN~1", b"ntfs-short-alias");
        std::fs::create_dir_all(dir.path().join("GIT~1")).unwrap();
        std::fs::write(dir.path().join("GIT~1/config"), b"ntfs-short-dir").unwrap();
    }

    // Configure publisher seed inside <dir> under a plain .bin name to verify canonical key-path exclusion
    let seed_in_dir = dir.write("seed.bin", &PUBLISHER_KEY);

    dir.write("boundary.bin", &vec![7; TEST_STATIC_CAP as usize]);
    dir.write("oversized.bin", &vec![7; TEST_STATIC_CAP as usize + 1]);

    let options = ServeOptions {
        target: dir.path().to_owned(),
        binds: vec![SERVER.ip()],
        port: Some(SERVER.port()),
        keys: KeyFiles::Publisher(seed_in_dir.clone()),
        limits: ServerLimits::default(),
        upstreams: Vec::new(),
        statics: Vec::new(),
        log_requests: false,
    };
    let keys_unused = TempDir::create("static-hardening-unused");
    let mut harness = Harness::from_options(dir, keys_unused, &options, index, Router::new());
    assert_eq!(harness.static_files.max_file_len, MAX_RESPONSE_BYTES);
    harness.static_files = Arc::new(harness.static_files.with_max_file_len(TEST_STATIC_CAP));

    let guard_ok = harness.core.shared().try_acquire_file(None).unwrap();
    let exact = harness
        .static_files
        .open_and_read_first(&build_root_request("/boundary.bin"), guard_ok)
        .unwrap();
    assert_eq!(exact.total_len, TEST_STATIC_CAP);
    drop(exact);

    let rejected_routes = [
        "/..",
        "/../public.txt",
        "/dir/../../public.txt",
        r"/dir\inside.txt",
        "/a\0b",
        "/c:public.txt",
        "//public.txt",
        "/dir/",
        "/dir",
        "/",
        "/.env",
        "/sub/.git/config",
        "/HIDDEN~1",
        "/GIT~1/config",
        "/index.html~",
        "/public.txt.",
        "/public.txt ",
        "/CON ",
        "/con",
        "/prn.txt",
        "/aux.json",
        "/nul",
        "/conin$",
        "/conout$.log",
        "/com1",
        "/lpt9",
        "/com\u{00b9}",
        "/lpt\u{00b3}",
        "/con/inside.txt",
        "/dir/aux.sub/inside.txt",
        "/secret.key",
        "/Upper.KEY",
        "/cert.PeM",
        "/app.NaK",
        "/debug.SyM",
        "/index.nakidx",
        "/photos.NakIdx",
        "/äöü.KEY",
        "/dev.key.bak",
        "/server.key.old",
        "/privkey.pem.1",
        "/secret.\u{212A}ey",
        "/debug.\u{017F}ym",
        "/seed.bin",
        "/public.txt/x",
        "/a*b.txt",
    ];
    let not_found = Reply::Bytes(build_gateway_error(TRANSPORT_ERR_NOT_FOUND));
    let mut quic_client = harness.connect_quic_at(
        build_client_quic_config(None, Arc::new(SystemClock), Arc::default()).unwrap(),
        ipv4_client(50, 57_500),
    );
    let mut tcp_client = harness.connect_tcp_at(ipv4_client(51, 57_501)).unwrap();
    // A `STREAM` of a file reads it through the checks of a `QUERY`, on the connections the refusals leave open
    let mut ask_both = |op: u8, route: &str| {
        let req = build_request(op, b"", route.as_bytes(), b"", 0);
        let quic = harness.ask_quic(&mut quic_client, &req);
        let sid = (tcp_client.link.mux_mut())
            .open_stream(req, MUX_FILE_INITIAL_CREDIT, true)
            .unwrap();
        [quic, harness.read_tcp_reply(&mut tcp_client, sid)]
    };
    let over_err = Reply::Bytes(build_gateway_error(TRANSPORT_ERR_OVERSIZED));
    let public = Reply::Bytes(build_unary_ok(b"public-ok"));
    for op in [WIRE_OP_QUERY, WIRE_OP_STREAM] {
        let refused = (rejected_routes.into_iter())
            .filter(|route| split_route(route).validate().is_ok())
            .map(|route| (route, &not_found));
        let rows = refused.chain([("/oversized.bin?q=x", &over_err), ("/public.txt", &public)]);
        for (route, reply) in rows {
            assert_eq!(ask_both(op, route), [reply.clone(), reply.clone()], "{op} {route:?}");
        }
    }
    let closing = (rejected_routes.into_iter()).filter(|route| split_route(route).validate().is_err());
    for route in closing {
        // A route the check of the client refuses closes its connection, and the folder refuses it on its own
        for op in [WIRE_OP_QUERY, WIRE_OP_STREAM] {
            let req = build_request(op, b"", route.as_bytes(), b"", 0);
            for transport in [Transport::Quic, Transport::Tcp] {
                assert_eq!(
                    harness.ask(transport, &req),
                    Reply::Closed,
                    "{op} {transport:?} {route:?}"
                );
            }
        }
        let guard = harness.core.shared().try_acquire_file(None).unwrap();
        let opened = harness
            .static_files
            .open_and_read_first(&build_root_request(route), guard);
        assert!(opened.is_err(), "{route:?}");
    }
    let lines = harness.core.shared().run_housekeeping(
        harness.now + REJECTION_SUMMARY_INTERVAL,
        SystemClock.unix_secs().unwrap(),
    );
    let over_len = TEST_STATIC_CAP + 1;
    let failed: Vec<&String> = lines.iter().filter(|line| line.contains(" failed ")).collect();
    // Missing files, directories, and rejected names in the table above do not emit a warning
    assert_eq!(
        failed,
        [&format!(
            "warning: static file /oversized.bin failed 4 times, last: size {over_len} bytes exceeds {TEST_STATIC_CAP}"
        )]
    );

    // Symlink escapes, symlink to dotfile or key, unlinked symlinked publisher key, and slug-root symlinks
    if try_symlink_file(
        &outside.path().join("secret.txt"),
        &harness.dir.path().join("escape_link.txt"),
    ) {
        assert!(try_symlink_file(
            &harness.dir.path().join(".env"),
            &harness.dir.path().join("dot_link.txt"),
        ));
        assert!(try_symlink_file(&seed_in_dir, &harness.dir.path().join("key_link.bin")));
        assert!(try_symlink_file(
            &harness.dir.path().join("public.txt"),
            &harness.dir.path().join("valid_link.txt"),
        ));
        assert!(try_symlink_file(
            &harness.dir.path().join("public.txt"),
            &harness.dir.path().join("hello/up.txt"),
        ));

        for route in ["/escape_link.txt", "/dot_link.txt", "/key_link.bin"] {
            assert_eq!(
                harness.ask(
                    Transport::Quic,
                    &build_request(WIRE_OP_QUERY, b"", route.as_bytes(), b"", 0),
                ),
                not_found,
                "symlink {route}"
            );
        }
        assert_eq!(
            harness.ask(
                Transport::Quic,
                &build_request(WIRE_OP_QUERY, b"hello", b"/up.txt", b"", 0),
            ),
            not_found,
            "slug symlink into parent root"
        );
        assert_eq!(
            harness.ask(
                Transport::Quic,
                &build_request(WIRE_OP_QUERY, b"", b"/valid_link.txt", b"", 0),
            ),
            Reply::Bytes(build_unary_ok(b"public-ok"))
        );

        let key_symlink = outside.path().join("dev_key_link.bin");
        assert!(try_symlink_file(&seed_in_dir, &key_symlink));
        let symlink_key_opts = ServeOptions {
            target: harness.dir.path().to_owned(),
            binds: vec![SERVER.ip()],
            port: Some(SERVER.port()),
            keys: KeyFiles::Publisher(key_symlink.clone()),
            limits: ServerLimits::default(),
            upstreams: Vec::new(),
            statics: Vec::new(),
            log_requests: false,
        };
        let symlink_key_site = Site::prepare(&symlink_key_opts, NOW).unwrap();
        std::fs::remove_file(&key_symlink).unwrap();
        let unlinked_guard = harness.core.shared().try_acquire_file(None).unwrap();
        assert!(
            symlink_key_site
                .static_files
                .open_and_read_first(&build_root_request("/seed.bin"), unlinked_guard)
                .err()
                .is_some_and(|error| matches!(error, StaticOpenError::NotFound))
        );
    }

    if try_symlink_dir(outside.path(), &harness.dir.path().join("escaped_slug")) {
        assert!(try_symlink_dir(
            &harness.dir.path().join(".dotdir"),
            &harness.dir.path().join("dot_slug"),
        ));
        assert_eq!(
            harness.ask(
                Transport::Tcp,
                &build_request(WIRE_OP_QUERY, b"escaped_slug", b"/secret.txt", b"", 0),
            ),
            not_found
        );
        assert_eq!(
            harness.ask(
                Transport::Tcp,
                &build_request(WIRE_OP_QUERY, b"dot_slug", b"/leak.txt", b"", 0),
            ),
            not_found
        );
    }

    // Production StaticFiles excludes the server seed while keeping the delegation certificate public
    let prod_dir = TempDir::create("static-prod-keys");
    prod_dir.write("index.nak", &build_image(&PUBLISHER_KEY, None));
    let cert_bytes = build_delegation(
        &PUBLISHER_KEY,
        7,
        NOW - 60,
        NOW + 3600,
        derive_pubkey(&SERVER_KEY),
        &[DelegationSan::Ipv4([127, 0, 0, 1])],
    )
    .unwrap();
    let cert_in_dir = prod_dir.write("delegation.der", &cert_bytes);
    let prod_outside = TempDir::create("static-prod-secret");
    let server_seed = prod_outside.write("server_seed.bin", &SERVER_KEY);
    let prod_opts = ServeOptions {
        target: prod_dir.path().to_owned(),
        binds: vec![SERVER.ip()],
        port: Some(SERVER.port()),
        keys: KeyFiles::Delegation {
            cert: cert_in_dir,
            server_key: server_seed.clone(),
        },
        limits: ServerLimits::default(),
        upstreams: Vec::new(),
        statics: Vec::new(),
        log_requests: false,
    };
    let prod_site = Site::prepare(&prod_opts, NOW).unwrap();
    let prod_guard = harness.core.shared().try_acquire_file(None).unwrap();
    assert!(
        prod_site
            .static_files
            .open_and_read_first(&build_root_request("/delegation.der"), prod_guard)
            .is_ok()
    );

    #[cfg(unix)]
    {
        // Hard link to publisher seed stays blocked even after unlinking the original seed path
        let hard_link = harness.dir.path().join("hardlinked_seed.bin");
        std::fs::hard_link(&seed_in_dir, &hard_link).unwrap();
        std::fs::remove_file(&seed_in_dir).unwrap();
        assert_eq!(
            harness.ask(
                Transport::Quic,
                &build_request(WIRE_OP_QUERY, b"", b"/hardlinked_seed.bin", b"", 0),
            ),
            not_found
        );

        // Hard link to the server seed inside prod_dir is blocked by startup and live inode checks
        let server_hard = prod_dir.path().join("server_hard.bin");
        if std::fs::hard_link(&server_seed, &server_hard).is_ok() {
            let g = harness.core.shared().try_acquire_file(None).unwrap();
            assert!(
                prod_site
                    .static_files
                    .open_and_read_first(&build_root_request("/server_hard.bin"), g)
                    .err()
                    .is_some_and(|error| matches!(error, StaticOpenError::NotFound))
            );
        }

        // Named pipe FIFO returns NotFound immediately without blocking
        let fifo_path = harness.dir.path().join("pipe.fifo");
        let status = std::process::Command::new("mkfifo").arg(&fifo_path).status().unwrap();
        assert!(status.success());
        assert_eq!(
            harness.ask(
                Transport::Tcp,
                &build_request(WIRE_OP_QUERY, b"", b"/pipe.fifo", b"", 0),
            ),
            not_found
        );
    }
}

#[test]
fn concurrent_static_file_truncation_resets_stream_and_releases_file_slot() {
    let mut harness = Harness::new();
    harness.dir.write("public.txt", b"public-ok");
    let trunc_path = harness.dir.path().join("trunc.bin");
    std::fs::write(&trunc_path, vec![0x5Au8; 2 * STATIC_CHUNK_BYTES]).unwrap();
    let mut tcp = harness.connect_tcp_at(ipv4_client(60, 58_000)).unwrap();
    let trunc_stream = tcp
        .link
        .mux_mut()
        .open_stream(build_request(WIRE_OP_QUERY, b"", b"/trunc.bin", b"", 0), 0, true)
        .unwrap();
    harness.pump_tcp(&mut tcp);
    assert_eq!(harness.core.shared().open_files(), 1);

    std::fs::OpenOptions::new()
        .write(true)
        .open(&trunc_path)
        .unwrap()
        .set_len((STATIC_CHUNK_BYTES / 2) as u64)
        .unwrap();
    tcp.link.mux_mut().grant_credit(trunc_stream, MUX_FILE_INITIAL_CREDIT);
    let mut saw_reset = false;
    for _ in 0..4 {
        for event in harness.pump_tcp(&mut tcp) {
            if let MuxEvent::Data { stream_id, payload } = &event
                && *stream_id == trunc_stream
            {
                tcp.link.mux_mut().handle_bytes_consumed(
                    trunc_stream,
                    payload.len() as u32,
                    MUX_FILE_INITIAL_CREDIT,
                    false,
                    harness.now,
                );
            }
            if matches!(event, MuxEvent::Reset { stream_id, code } if stream_id == trunc_stream && code == ERR_CANCELLED)
            {
                saw_reset = true;
            }
        }
    }
    assert!(saw_reset);
    assert_eq!(harness.core.shared().open_files(), 0);
    let lines = harness
        .core
        .shared()
        .run_housekeeping(harness.now + REJECTION_SUMMARY_INTERVAL, 0);
    assert_eq!(
        lines,
        ["warning: static file /trunc.bin failed 1 time, last: file shrank while being served"]
    );
    let ok_after = tcp
        .link
        .mux_mut()
        .open_stream(
            build_request(WIRE_OP_QUERY, b"", b"/public.txt", b"", 0),
            MUX_FILE_INITIAL_CREDIT,
            true,
        )
        .unwrap();
    assert_eq!(
        harness.read_tcp_reply(&mut tcp, ok_after),
        Reply::Bytes(build_unary_ok(b"public-ok"))
    );
}

// Catches a TCP stream stalled on its credit for `IDLE_TIMEOUT` that ends every exchange of its connection, or that keeps
// its file open past it
#[test]
fn a_tcp_send_stalled_for_the_idle_timeout_is_reset_busy_and_its_connection_serves_on() {
    let mut harness = Harness::new();
    harness.dir.write("big.bin", &vec![0xA5u8; 4 * STATIC_CHUNK_BYTES]);
    let query_big = build_request(WIRE_OP_QUERY, b"", b"/big.bin", b"", 0);

    // 0-credit streams stall beside an active cycling stream and keep-alive PINGs
    let t0 = harness.now;
    let mut client = harness.connect_tcp_at(ipv4_client(70, 58_100)).unwrap();
    client.link.mux_mut().set_keep_alive(true, t0);
    let stalled: Vec<u32> = (0..MUX_MAX_STREAMS - 1)
        .map(|_| client.link.mux_mut().open_stream(query_big.clone(), 0, true).unwrap())
        .collect();
    let active_sid = client
        .link
        .mux_mut()
        .open_stream(build_open(b"/", 0), MUX_FILE_INITIAL_CREDIT, true)
        .unwrap();
    assert!(matches!(
        harness.read_tcp_reply(&mut client, active_sid),
        Reply::Bytes(_)
    ));
    assert_eq!(harness.core.shared().open_files(), MUX_MAX_STREAMS - 1);

    for step in [25u64, 50] {
        harness.now = t0 + Duration::from_secs(step);
        client.link.mux_mut().handle_timeout(harness.now).unwrap();
        let next_sid = client
            .link
            .mux_mut()
            .open_stream(build_open(b"/", 0), MUX_FILE_INITIAL_CREDIT, true)
            .unwrap();
        assert!(matches!(harness.read_tcp_reply(&mut client, next_sid), Reply::Bytes(_)));
        harness.core.handle_timeout(harness.now);
        assert!(harness.core.links.contains_key(&client.id));
    }

    // At IDLE_TIMEOUT each stalled stream is reset with ERR_BUSY and the connection answers the next request
    harness.now = t0 + IDLE_TIMEOUT;
    harness.core.handle_timeout(harness.now);
    assert!(harness.core.links.contains_key(&client.id));
    assert!(harness.core.mux_peer(client.id).exchanges.is_empty());
    assert_eq!(harness.core.shared().open_files(), 0);
    let mut reset: Vec<u32> = harness
        .pump_tcp(&mut client)
        .into_iter()
        .filter_map(|event| match event {
            MuxEvent::Reset { stream_id, code } if code == ERR_BUSY => Some(stream_id),
            _ => None,
        })
        .collect();
    reset.sort_unstable();
    assert_eq!(reset, stalled);
    let next_sid = client
        .link
        .mux_mut()
        .open_stream(build_open(b"/", 0), MUX_FILE_INITIAL_CREDIT, true)
        .unwrap();
    assert!(matches!(harness.read_tcp_reply(&mut client, next_sid), Reply::Bytes(_)));
}

// Catches a QUIC send stalled for `IDLE_TIMEOUT` that closes its whole connection, or that keeps its file or its unacked
// bytes past it
#[test]
fn a_quic_send_stalled_for_the_idle_timeout_is_reset_busy_and_its_connection_serves_on() {
    let mut harness = Harness::new();
    harness.dir.write("big.bin", &vec![0xA5u8; 4 * STATIC_CHUNK_BYTES]);
    harness.dir.write("one_mb.bin", &vec![0x55u8; 16 * STATIC_CHUNK_BYTES]);
    harness.dir.write("small.txt", b"small-ok");
    let query_small = build_request(WIRE_OP_QUERY, b"", b"/small.txt", b"", 0);

    // A stream blocked on its 512 KiB receive window while the client sends 1-RTT PING frames
    let t0 = harness.now;
    let config = build_client_quic_config(None, Arc::new(SystemClock), Arc::default()).unwrap();
    let mut unread = harness.connect_quic_at(config, ipv4_client(72, 58_102));
    let unread_handle = find_quic_handle(&harness, unread.addr);
    let unread_sid = unread.write(&build_request(WIRE_OP_QUERY, b"", b"/one_mb.bin", b"", 0), true);
    harness.pump_quic(&mut unread);
    assert_eq!(harness.core.shared().open_files(), 1);

    for step in [20u64, 40] {
        harness.now = t0 + Duration::from_secs(step);
        unread.connection.ping();
        harness.pump_quic(&mut unread);
        harness.core.handle_timeout(harness.now);
        assert!(!harness.core.quic[&unread_handle].connection.is_closed());
    }
    harness.now = t0 + IDLE_TIMEOUT;
    harness.core.handle_timeout(harness.now);
    assert!(!harness.core.quic[&unread_handle].connection.is_closed());
    assert!(harness.core.quic[&unread_handle].exchanges.is_empty());
    assert_eq!(harness.core.shared().open_files(), 0);
    assert_eq!(
        harness.ask_quic(&mut unread, &query_small),
        Reply::Bytes(build_unary_ok(b"small-ok"))
    );
    assert_eq!(
        read_reset_code(&mut unread, unread_sid),
        Some(VarInt::from_u32(ERR_BUSY))
    );

    // A peer withholding STREAM ACKs under the 2 MiB send window while sending PINGs
    let t1 = harness.now;
    let config = build_client_quic_config(None, Arc::new(SystemClock), Arc::default()).unwrap();
    let mut unacked = harness.connect_quic_at(config, ipv4_client(74, 58_104));
    let unacked_handle = find_quic_handle(&harness, unacked.addr);
    let unacked_sid = unacked.write(&build_request(WIRE_OP_QUERY, b"", b"/big.bin", b"", 0), true);
    send_client_flight(&mut harness.core, &mut unacked, t1);
    while harness.drain_jobs() {}
    let _ = drain_server_flight(&mut harness.core, t1);
    assert!(harness.core.shared().memory_used() >= 4 * STATIC_CHUNK_BYTES);

    for step in [20u64, 40] {
        harness.now = t1 + Duration::from_secs(step);
        unacked.connection.ping();
        send_client_flight(&mut harness.core, &mut unacked, harness.now);
        let _ = drain_server_flight(&mut harness.core, harness.now);
        harness.core.handle_timeout(harness.now);
        assert!(!harness.core.quic[&unacked_handle].connection.is_closed());
    }
    harness.now = t1 + IDLE_TIMEOUT;
    harness.core.handle_timeout(harness.now);
    assert!(!harness.core.quic[&unacked_handle].connection.is_closed());
    assert!(harness.core.quic[&unacked_handle].exchanges.is_empty());
    assert_eq!(harness.core.shared().memory_used(), 0);
    assert_eq!(
        harness.ask_quic(&mut unacked, &query_small),
        Reply::Bytes(build_unary_ok(b"small-ok"))
    );
    assert_eq!(
        read_reset_code(&mut unacked, unacked_sid),
        Some(VarInt::from_u32(ERR_BUSY))
    );
}

// Catches a router stream whose pushes wait in its queue while its client stops reading, so that the stream holds its
// queue past `IDLE_TIMEOUT` on one transport or closes its whole connection
#[test]
fn a_router_stream_stalled_past_its_queue_is_reset_busy_at_the_idle_timeout_and_its_connection_serves_on_both_transports()
 {
    for transport in [Transport::Quic, Transport::Tcp] {
        let hub: Arc<Mutex<Vec<StreamWriter>>> = Arc::default();
        let handler_hub = hub.clone();
        let router = Router::new().stream("/flood", CONTENT_BYTES, move |_, writer| {
            handler_hub.lock().unwrap().push(writer);
            Ok(())
        });
        let mut harness = Harness::with_router(ServerLimits::default(), router);
        harness.dir.write("small.txt", b"small-ok");
        let t0 = harness.now;
        let mut client = Client::connect(&mut harness, transport);
        let flood = client.send(&mut harness, &build_request(WIRE_OP_STREAM, b"", b"/flood", b"", 0));
        let Seen::Open(head) = client.read(&mut harness, flood) else {
            panic!("{transport:?} the stream opens");
        };
        assert_eq!(head.len(), RESPONSE_BYTES, "{transport:?}");
        let writer = hub.lock().unwrap().pop().unwrap();

        // The client does not read past the head, so its window and then the queue of the stream fill
        let mut pushed = 0;
        loop {
            let before = pushed;
            while writer.try_send_chunk(vec![0x5Au8; RESPONSE_CHUNK_BYTES]).is_ok() {
                pushed += RESPONSE_CHUNK_BYTES;
            }
            match &mut client.link {
                Link::Quic(quic) => harness.pump_quic(quic),
                Link::Tcp(tcp, events) => events.extend(harness.pump_tcp(tcp)),
            }
            if pushed == before {
                break;
            }
            assert!(
                pushed <= 4 * MAX_STREAM_CHUNK_BYTES as usize,
                "{transport:?} the client window does not fill"
            );
        }
        assert!(
            pushed >= 2 * MAX_STREAM_CHUNK_BYTES as usize,
            "{transport:?} the window and the queue hold {pushed} bytes"
        );
        let count_open_exchanges = |harness: &Harness, client: &Client| match &client.link {
            Link::Quic(quic) => harness
                .core
                .quic
                .values()
                .find(|peer| peer.connection.remote_address() == quic.addr)
                .filter(|peer| !peer.connection.is_closed())
                .map(|peer| peer.exchanges.len()),
            Link::Tcp(tcp, _) => harness.core.find_mux_peer(tcp.id).map(|peer| peer.exchanges.len()),
        };

        client.wait(&mut harness, Duration::from_secs(40));
        assert_eq!(count_open_exchanges(&harness, &client), Some(1), "{transport:?}");
        assert!(!writer.is_closed(), "{transport:?}");

        harness.now = t0 + IDLE_TIMEOUT;
        harness.core.handle_timeout(harness.now);
        assert_eq!(count_open_exchanges(&harness, &client), Some(0), "{transport:?}");
        assert!(writer.is_closed(), "{transport:?}");
        let reset_code = match client.read(&mut harness, flood) {
            Seen::Reset(_, code) => Some(code),
            _ => None,
        };
        assert_eq!(reset_code, Some(ERR_BUSY), "{transport:?}");
        let small = client.send(&mut harness, &build_request(WIRE_OP_QUERY, b"", b"/small.txt", b"", 0));
        assert_eq!(
            client.read(&mut harness, small),
            Seen::Done(build_unary_ok(b"small-ok")),
            "{transport:?}"
        );
    }
}

#[test]
fn a_socket_stalled_for_the_idle_timeout_closes_its_connection_while_slow_progress_survives() {
    let mut harness = Harness::new();
    harness.dir.write("big.bin", &vec![0xA5u8; 4 * STATIC_CHUNK_BYTES]);
    let ten_kb = vec![0x33u8; 10 * 1024];
    harness.dir.write("ten_kb.bin", &ten_kb);
    let query_big = build_request(WIRE_OP_QUERY, b"", b"/big.bin", b"", 0);

    // TCP socket blocked in WouldBlock (0 bytes written) closes at IDLE_TIMEOUT despite incoming PINGs
    let t1 = harness.now;
    let mut socket_stalled = harness.connect_tcp_at(ipv4_client(71, 58_101)).unwrap();
    socket_stalled.link.mux_mut().set_keep_alive(true, t1);
    socket_stalled
        .link
        .mux_mut()
        .open_stream(query_big, MUX_FILE_INITIAL_CREDIT, true)
        .unwrap();
    harness.push_tcp(&mut socket_stalled);
    let mut empty = Vec::new();
    let mut blocked_out = CappedWriter::new(&mut empty, 0);
    assert_eq!(
        harness.core.poll_link_bytes(socket_stalled.id, &mut blocked_out, t1),
        MUX_BLOCKED
    );
    assert_eq!(harness.core.shared().open_files(), 1);

    for step in [25u64, 50] {
        harness.now = t1 + Duration::from_secs(step);
        socket_stalled.link.mux_mut().handle_timeout(harness.now).unwrap();
        harness.push_tcp(&mut socket_stalled);
        let mut still_blocked = CappedWriter::new(&mut empty, 0);
        assert_eq!(
            harness
                .core
                .poll_link_bytes(socket_stalled.id, &mut still_blocked, harness.now),
            MUX_BLOCKED
        );
        harness.core.handle_timeout(harness.now);
        assert!(harness.core.links.contains_key(&socket_stalled.id));
    }
    harness.now = t1 + IDLE_TIMEOUT;
    harness.core.handle_timeout(harness.now);
    assert!(!harness.core.links.contains_key(&socket_stalled.id));
    assert_eq!(harness.core.shared().open_files(), 0);

    // Honest slow TCP download starting at 0 credit then granting CREDIT at +5s while draining 2 KiB every 20s survives past +60s
    let t3 = harness.now;
    let mut honest_slow = harness.connect_tcp_at(ipv4_client(73, 58_103)).unwrap();
    let slow_sid = honest_slow
        .link
        .mux_mut()
        .open_stream(build_request(WIRE_OP_QUERY, b"", b"/ten_kb.bin", b"", 0), 0, true)
        .unwrap();
    harness.push_tcp(&mut honest_slow);
    let mut wire_bytes = Vec::new();
    let mut first_trickle = CappedWriter::new(&mut wire_bytes, 2048);
    assert_ne!(
        harness.core.poll_link_bytes(honest_slow.id, &mut first_trickle, t3),
        LinkState::Closed
    );

    harness.now = t3 + Duration::from_secs(5);
    honest_slow
        .link
        .mux_mut()
        .grant_credit(slow_sid, MUX_FILE_INITIAL_CREDIT);
    harness.push_tcp(&mut honest_slow);

    for step in [20u64, 40, 60, 80, 100] {
        harness.now = t3 + Duration::from_secs(step);
        harness.core.handle_timeout(harness.now);
        assert!(harness.core.links.contains_key(&honest_slow.id));
        let mut trickle = CappedWriter::new(&mut wire_bytes, 2560);
        let state = harness.core.poll_link_bytes(honest_slow.id, &mut trickle, harness.now);
        assert_ne!(state, LinkState::Closed);
    }
    let mut events = Vec::new();
    honest_slow
        .link
        .feed_tls(&wire_bytes, harness.now, &mut events)
        .unwrap();
    let mut received = Vec::new();
    let mut saw_fin = false;
    for event in events {
        match event {
            MuxEvent::Headers { stream_id, payload } | MuxEvent::Data { stream_id, payload }
                if stream_id == slow_sid =>
            {
                received.extend_from_slice(&payload);
            }
            MuxEvent::Fin { stream_id } if stream_id == slow_sid => saw_fin = true,
            _ => {}
        }
    }
    assert!(saw_fin);
    assert_eq!(received, build_unary_ok(&ten_kb));
}

#[test]
fn per_ip_file_and_memory_shares_isolate_saturated_ip_while_honest_clients_succeed() {
    let mut harness = Harness::with_limits(build_limits_for_cap(144 * 1024 * 1024));
    harness.dir.write("big.bin", &vec![0xA5u8; 2 * STATIC_CHUNK_BYTES]);
    harness
        .dir
        .write("three_mb.bin", &vec![0x66u8; 48 * STATIC_CHUNK_BYTES]);
    harness.dir.write("small.txt", b"small-ok");
    let query_big = build_request(WIRE_OP_QUERY, b"", b"/big.bin", b"", 0);
    let query_small = build_request(WIRE_OP_QUERY, b"", b"/small.txt", b"", 0);

    // One IP opening 2 * 128 zero-credit static streams caps at its 1/8 share (128 open files)
    let hog_ip = IpAddr::V4(Ipv4Addr::new(198, 51, 100, 80));
    let mut hog_a = harness.connect_tcp_at(SocketAddr::new(hog_ip, 58_200)).unwrap();
    let mut hog_b = harness.connect_tcp_at(SocketAddr::new(hog_ip, 58_201)).unwrap();
    for _ in 0..MUX_MAX_STREAMS {
        hog_a.link.mux_mut().open_stream(query_big.clone(), 0, true).unwrap();
    }
    harness.pump_tcp(&mut hog_a);
    assert_eq!(harness.core.shared().open_files(), 128);

    // Second connection on hog_ip pauses at PausedOpen while a distinct IP downloads /small.txt immediately
    let hog_paused_sid = hog_b
        .link
        .mux_mut()
        .open_stream(query_small.clone(), MUX_FILE_INITIAL_CREDIT, true)
        .unwrap();
    let hog_b_initial = harness.pump_tcp(&mut hog_b);
    assert!(hog_b_initial.is_empty());
    assert_eq!(harness.core.shared().open_files(), 128);

    let mut honest_fast = harness.connect_tcp_at(ipv4_client(89, 58_299)).unwrap();
    let fast_sid = honest_fast
        .link
        .mux_mut()
        .open_stream(query_small.clone(), MUX_FILE_INITIAL_CREDIT, true)
        .unwrap();
    assert_eq!(
        harness.read_tcp_reply(&mut honest_fast, fast_sid),
        Reply::Bytes(build_unary_ok(b"small-ok"))
    );

    // Seven additional IPs fill the remaining 896 slots (total 1024), pausing an honest 9th IP behind hog_b
    let mut other_hogs = Vec::with_capacity(7);
    let mut first_other_sid = 0u32;
    for index in 0..7u8 {
        let mut client = harness
            .connect_tcp_at(ipv4_client(81 + index, 58_210 + u16::from(index)))
            .unwrap();
        for stream_num in 0..MUX_MAX_STREAMS {
            let sid = client.link.mux_mut().open_stream(query_big.clone(), 0, true).unwrap();
            if index == 0 && stream_num == 0 {
                first_other_sid = sid;
            }
        }
        harness.pump_tcp(&mut client);
        other_hogs.push(client);
    }
    assert_eq!(
        harness.core.shared().open_files(),
        harness.core.shared().max_open_files()
    );

    let mut waiting_honest = harness.connect_tcp_at(ipv4_client(90, 58_300)).unwrap();
    let paused_honest_sid = waiting_honest
        .link
        .mux_mut()
        .open_stream(query_small.clone(), MUX_FILE_INITIAL_CREDIT, true)
        .unwrap();
    assert!(harness.pump_tcp(&mut waiting_honest).is_empty());

    // 160 transient TCP connections churning while open_files == 1024 compact JobQueues paused_opens
    for conn_index in 0..160u16 {
        let addr = SocketAddr::new(
            IpAddr::V4(Ipv4Addr::new(
                10,
                40,
                (conn_index / 200) as u8,
                (conn_index % 200 + 1) as u8,
            )),
            58_400 + conn_index,
        );
        let mut transient = harness.connect_tcp_at(addr).unwrap();
        transient
            .link
            .mux_mut()
            .open_stream(query_small.clone(), MUX_FILE_INITIAL_CREDIT, true)
            .unwrap();
        harness.pump_tcp(&mut transient);
        harness.core.handle_link_eof(transient.id, harness.now);
    }
    let parked = harness
        .core
        .mux_peers()
        .flat_map(|peer| peer.exchanges.values())
        .filter(|exchange| matches!(exchange.body_flow, BodyFlow::PausedOpen(..)))
        .count();
    let held: usize = harness
        .core
        .jobs
        .addresses
        .values()
        .map(|entry| entry.asks[Gate::Open].len())
        .sum();
    assert_eq!(
        harness.core.shared().line_count(Gate::Open) + held,
        parked,
        "the asks of the transient connections left the lines with their peers"
    );

    // Freeing 1 slot on another IP rotates past still-capped hog_b at the queue head to dispatch waiting_honest
    other_hogs[0].link.mux_mut().stop_recv(first_other_sid, ERR_CANCELLED);
    harness.pump_tcp(&mut other_hogs[0]);
    assert_eq!(
        harness.read_tcp_reply(&mut waiting_honest, paused_honest_sid),
        Reply::Bytes(build_unary_ok(b"small-ok"))
    );

    // Advancing IDLE_TIMEOUT evicts all 8 credit-stalled peers while keeping non-stalled hog_b alive to finish
    hog_b.link.mux_mut().set_keep_alive(true, harness.now);
    for step in [25u64, 50] {
        let tick = harness.now + Duration::from_secs(step);
        hog_b.link.mux_mut().handle_timeout(tick).unwrap();
        let mut scratch = vec![0; TLS_MUX_SCRATCH_BYTES];
        let mut ping_bytes = Vec::new();
        hog_b.link.write_tls(&mut scratch, &mut ping_bytes).unwrap();
        harness.core.handle_link_bytes(hog_b.id, &ping_bytes, tick);
    }
    harness.now += IDLE_TIMEOUT;
    harness.core.handle_timeout(harness.now);
    assert!(!harness.core.links.contains_key(&hog_a.id));
    assert_eq!(
        harness.read_tcp_reply(&mut hog_b, hog_paused_sid),
        Reply::Bytes(build_unary_ok(b"small-ok"))
    );
    assert_eq!(harness.core.shared().open_files(), 0);

    // Per-IP memory share (18 MiB = 1/8 of 144 MiB) caps one IP across 9 QUIC downloads while other IPs proceed
    let mem_hog_ip = IpAddr::V4(Ipv4Addr::new(198, 51, 100, 120));
    let quic_cfg = build_client_quic_config(None, Arc::new(SystemClock), Arc::default()).unwrap();
    let mut hog_waiter = harness.connect_quic_at(quic_cfg.clone(), SocketAddr::new(mem_hog_ip, 58_599));
    let query_three_mb = build_request(WIRE_OP_QUERY, b"", b"/three_mb.bin", b"", 0);
    let mut mem_hogs = Vec::with_capacity(9);
    for index in 0..9u16 {
        let mut client = harness.connect_quic_at(quic_cfg.clone(), SocketAddr::new(mem_hog_ip, 58_600 + index));
        for _ in 0..4 {
            client.write(&query_three_mb, true);
        }
        send_client_flight(&mut harness.core, &mut client, harness.now);
        while harness.drain_jobs() {}
        mem_hogs.push(client);
    }
    assert!(!harness.core.shared().is_over_memory_cap());
    assert!(
        harness
            .core
            .accept_link(Some(SocketAddr::new(mem_hog_ip, 58_699)), harness.now)
            .is_none()
    );
    let paused_hog_sid = hog_waiter.write(&query_small, true);
    send_client_flight(&mut harness.core, &mut hog_waiter, harness.now);
    assert!(!harness.drain_jobs());

    let mut unaffected = harness.connect_quic_at(quic_cfg, ipv4_client(121, 58_700));
    assert_eq!(
        harness.ask_quic(&mut unaffected, &query_small),
        Reply::Bytes(build_unary_ok(b"small-ok"))
    );

    // Two stalled connections that close and drain drop mem_hog_ip below its 18 MiB share and wake its paused stream
    for hog in &mut mem_hogs[..2] {
        hog.connection.close(harness.now, VarInt::from_u32(0), Bytes::new());
    }
    let [hog_0, hog_1, ..] = mem_hogs.as_mut_slice() else {
        panic!("two stalled connections");
    };
    let closed = [hog_0.addr, hog_1.addr];
    harness.pump_quic_clients(&mut [hog_0, hog_1, &mut hog_waiter]);
    drain_closed_quic(&mut harness, &closed);
    harness.pump_quic(&mut hog_waiter);
    assert_eq!(
        hog_waiter.read(paused_hog_sid),
        Reply::Bytes(build_unary_ok(b"small-ok"))
    );
    hog_waiter
        .connection
        .close(harness.now, VarInt::from_u32(0), Bytes::new());
    harness.pump_quic(&mut hog_waiter);
    for hog in &mut mem_hogs[2..] {
        hog.connection.close(harness.now, VarInt::from_u32(0), Bytes::new());
        harness.pump_quic(hog);
    }
    harness.now += IDLE_TIMEOUT + Duration::from_secs(20);
    harness.core.handle_timeout(harness.now);
    assert_eq!(harness.core.shared().open_files(), 0);

    // 0-RTT QUIC static QUERY bursts bind per-IP counters before Connected so one IP caps at 128 open files
    let early_ip = IpAddr::V4(Ipv4Addr::new(198, 51, 100, 130));
    let early_cfg_a = build_client_quic_config(None, Arc::new(SystemClock), Arc::default()).unwrap();
    let early_cfg_b = build_client_quic_config(None, Arc::new(SystemClock), Arc::default()).unwrap();
    for (index, cfg) in [early_cfg_a.clone(), early_cfg_b.clone()].into_iter().enumerate() {
        let mut warm = harness.connect_quic_at(cfg, SocketAddr::new(early_ip, 58_710 + index as u16));
        warm.connection.close(harness.now, VarInt::from_u32(0), Bytes::new());
        harness.pump_quic(&mut warm);
    }
    harness.now += IDLE_TIMEOUT + Duration::from_secs(20);
    harness.core.handle_timeout(harness.now);

    let mut early_a = harness.start_quic_at(early_cfg_a, SocketAddr::new(early_ip, 58_720));
    let mut early_b = harness.start_quic_at(early_cfg_b, SocketAddr::new(early_ip, 58_721));
    assert!(early_a.connection.has_0rtt() && early_b.connection.has_0rtt());
    let early_query_big = mark_early(query_big);
    for client in [&mut early_a, &mut early_b] {
        while let Some(stream) = client.connection.streams().open(Dir::Bi) {
            let mut send = client.connection.send_stream(stream);
            send.write(&early_query_big).unwrap();
            send.finish().unwrap();
        }
        send_client_flight(&mut harness.core, client, harness.now);
    }
    while harness.drain_jobs() {}
    assert_eq!(harness.core.shared().open_files(), 128);

    // Banked NEW_TOKEN half-open bursts stop at the Retry threshold, half of one quarter of max_connections on a server
    // this small, preserving TCP admission
    let max_connections = 8;
    let mut quarter_harness = Harness::with_limits(ServerLimits {
        max_connections,
        max_connections_per_ip: 8,
        max_handshakes_per_ip: 16,
        ..ServerLimits::default()
    });
    let mut banked_configs = Vec::with_capacity(4);
    for index in 0..4u16 {
        let cfg = build_client_quic_config(None, Arc::new(SystemClock), Arc::default()).unwrap();
        let mut warm = quarter_harness.connect_quic_at(cfg.clone(), ipv4_client(140, 58_750 + index));
        warm.connection
            .close(quarter_harness.now, VarInt::from_u32(0), Bytes::new());
        quarter_harness.pump_quic(&mut warm);
        banked_configs.push(cfg);
    }
    quarter_harness.now += IDLE_TIMEOUT + Duration::from_secs(30);
    quarter_harness.core.handle_timeout(quarter_harness.now);
    quarter_harness.now += Duration::from_secs(10);
    quarter_harness.core.handle_timeout(quarter_harness.now);
    assert_eq!(quarter_harness.core.shared().active_connections(), 0);

    let mut banked_clients = Vec::with_capacity(4);
    for (index, cfg) in banked_configs.into_iter().enumerate() {
        let mut client = quarter_harness.start_quic_at(cfg, ipv4_client(140, 58_760 + index as u16));
        send_client_flight(&mut quarter_harness.core, &mut client, quarter_harness.now);
        let _ = drain_server_flight(&mut quarter_harness.core, quarter_harness.now);
        banked_clients.push(client);
    }
    assert_eq!(
        quarter_harness.core.shared().half_open_quic(),
        RETRY_THRESHOLD.min(max_connections / 4 / 2)
    );
    assert!(quarter_harness.connect_tcp_at(ipv4_client(141, 58_770)).is_some());
}

#[test]
fn deferred_stop_on_in_flight_disk_job_holds_stream_slot_until_completion_on_quic_and_tcp() {
    let mut harness = Harness::new();
    harness.dir.write("small.txt", b"small-ok");
    let query_small = build_request(WIRE_OP_QUERY, b"", b"/small.txt", b"", 0);

    // QUIC STOP_SENDING while Open is InFlight
    harness.hold_jobs = true;
    let config = build_client_quic_config(None, Arc::new(SystemClock), Arc::default()).unwrap();
    let mut quic_client = harness.connect_quic_at(config, ipv4_client(92, 58_301));
    let q_sid = quic_client.write(&query_small, true);
    harness.pump_quic(&mut quic_client);
    assert_eq!(harness.core.shared().open_files(), 1);
    quic_client
        .connection
        .recv_stream(q_sid)
        .stop(VarInt::from_u32(ERR_CANCELLED))
        .unwrap();
    harness.pump_quic(&mut quic_client);
    assert!(harness.core.quic[&quic_client.handle].exchanges.contains_key(&q_sid));
    assert_eq!(harness.core.shared().open_files(), 1);

    harness.hold_jobs = false;
    assert!(harness.drain_jobs());
    harness.pump_quic(&mut quic_client);
    assert!(!harness.core.quic[&quic_client.handle].exchanges.contains_key(&q_sid));
    assert_eq!(harness.core.shared().open_files(), 0);

    // TCP MUX_KIND_STOP while Open is InFlight
    harness.hold_jobs = true;
    let mut tcp_client = harness.connect_tcp_at(ipv4_client(92, 58_302)).unwrap();
    let t_sid = tcp_client
        .link
        .mux_mut()
        .open_stream(query_small, MUX_FILE_INITIAL_CREDIT, true)
        .unwrap();
    harness.pump_tcp(&mut tcp_client);
    assert_eq!(harness.core.shared().open_files(), 1);
    tcp_client.link.mux_mut().stop_recv(t_sid, ERR_CANCELLED);
    harness.pump_tcp(&mut tcp_client);
    assert_eq!(tcp_client.link.mux().active_streams(), 1);
    assert_eq!(harness.core.mux_peer(tcp_client.id).link.mux().active_streams(), 1);
    assert!(harness.core.mux_peer(tcp_client.id).exchanges.contains_key(&t_sid));
    harness.hold_jobs = false;
    assert!(harness.drain_jobs());
    let after_events = harness.pump_tcp(&mut tcp_client);
    assert!(after_events.is_empty());
    assert_eq!(tcp_client.link.mux().active_streams(), 0);
    assert_eq!(harness.core.mux_peer(tcp_client.id).link.mux().active_streams(), 0);
    assert_eq!(harness.core.shared().open_files(), 0);
}

#[test]
fn paused_reads_dispatch_ahead_of_paused_opens_when_memory_recovers() {
    let mut mem_harness = Harness::with_limits(build_limits_for_cap(96 * 1024));
    let two_chunks = vec![0x3Cu8; 2 * STATIC_CHUNK_BYTES];
    mem_harness.dir.write("two.bin", &two_chunks);
    mem_harness.dir.write("small.txt", b"small-ok");
    let query_two = build_request(WIRE_OP_QUERY, b"", b"/two.bin", b"", 0);
    let query_small = build_request(WIRE_OP_QUERY, b"", b"/small.txt", b"", 0);

    let mut reader_tcp = mem_harness.connect_tcp_at(ipv4_client(93, 58_303)).unwrap();
    let mut blocker_tcp = mem_harness.connect_tcp_at(ipv4_client(94, 58_304)).unwrap();
    let mut opener_tcp = mem_harness.connect_tcp_at(ipv4_client(95, 58_305)).unwrap();

    // Start two.bin with 0 credit so chunk 1 sits queued while reader stays Idle holding 1 OpenFileGuard
    let two_sid = reader_tcp
        .link
        .mux_mut()
        .open_stream(query_two.clone(), 0, true)
        .unwrap();
    let mut reader_bytes = Vec::new();
    for event in mem_harness.pump_tcp(&mut reader_tcp) {
        if let MuxEvent::Headers { stream_id, payload } = event
            && stream_id == two_sid
        {
            reader_bytes.extend_from_slice(&payload);
        }
    }
    assert_eq!(mem_harness.core.shared().open_files(), 1);

    // Push memory above 96 KB on blocker_tcp using two 0-credit static streams, then move reader_tcp into PausedRead
    let block_a = blocker_tcp
        .link
        .mux_mut()
        .open_stream(query_two.clone(), 0, true)
        .unwrap();
    let block_b = blocker_tcp
        .link
        .mux_mut()
        .open_stream(query_two.clone(), 0, true)
        .unwrap();
    mem_harness.pump_tcp(&mut blocker_tcp);
    assert!(mem_harness.core.shared().is_over_memory_cap());

    reader_tcp.link.mux_mut().grant_credit(two_sid, MUX_FILE_INITIAL_CREDIT);
    for event in mem_harness.pump_tcp(&mut reader_tcp) {
        match event {
            MuxEvent::Headers { stream_id, payload } if stream_id == two_sid => {
                reader_bytes.extend_from_slice(&payload);
            }
            MuxEvent::Data { stream_id, payload } if stream_id == two_sid => {
                reader_tcp.link.mux_mut().handle_bytes_consumed(
                    two_sid,
                    payload.len() as u32,
                    MUX_FILE_INITIAL_CREDIT,
                    false,
                    mem_harness.now,
                );
                reader_bytes.extend_from_slice(&payload);
            }
            _ => {}
        }
    }
    let open_sid = opener_tcp
        .link
        .mux_mut()
        .open_stream(query_small, MUX_FILE_INITIAL_CREDIT, true)
        .unwrap();
    mem_harness.pump_tcp(&mut opener_tcp);
    assert!(holds_parked_ask(
        &mem_harness.core.mux_peer(reader_tcp.id).exchanges,
        Gate::Read
    ));
    assert!(holds_parked_ask(
        &mem_harness.core.mux_peer(opener_tcp.id).exchanges,
        Gate::Open
    ));

    // Stopping only block_a frees 64 KiB (< 96 KiB cap), letting ReadChunk claim the sole slot while Open stays paused
    mem_harness.hold_jobs = true;
    blocker_tcp.link.mux_mut().stop_recv(block_a, ERR_CANCELLED);
    mem_harness.pump_tcp(&mut blocker_tcp);

    let Some(Job::Disk(first_job)) = mem_harness.core.poll_job() else {
        panic!("PausedRead dispatches first");
    };
    assert!(matches!(first_job, DiskRequest::ReadChunk { .. }));
    assert!(mem_harness.core.poll_job().is_none());

    blocker_tcp.link.mux_mut().stop_recv(block_b, ERR_CANCELLED);
    mem_harness.pump_tcp(&mut blocker_tcp);
    let first_done = first_job.execute(&mem_harness.static_files);
    mem_harness.core.handle_completion(first_done, mem_harness.now);

    mem_harness.hold_jobs = false;
    mem_harness.drain_jobs();
    let mut two_done = false;
    for _ in 0..6 {
        for event in mem_harness.pump_tcp(&mut reader_tcp) {
            match event {
                MuxEvent::Data { stream_id, payload } if stream_id == two_sid => {
                    reader_tcp.link.mux_mut().handle_bytes_consumed(
                        two_sid,
                        payload.len() as u32,
                        MUX_FILE_INITIAL_CREDIT,
                        false,
                        mem_harness.now,
                    );
                    reader_bytes.extend_from_slice(&payload);
                }
                MuxEvent::Fin { stream_id } if stream_id == two_sid => two_done = true,
                _ => {}
            }
        }
        if two_done {
            break;
        }
    }
    assert!(two_done);
    let expected_two = build_unary_ok(&two_chunks);
    assert_eq!(reader_bytes, expected_two);
    assert_eq!(
        mem_harness.read_tcp_reply(&mut opener_tcp, open_sid),
        Reply::Bytes(build_unary_ok(b"small-ok"))
    );
    assert_eq!(mem_harness.core.shared().open_files(), 0);

    // Multi-chunk QUIC static download larger than max_memory_bytes (128 KB > 96 KB) completes via ACK-driven release
    let q_cfg = build_client_quic_config(None, Arc::new(SystemClock), Arc::default()).unwrap();
    let mut quic_reader = mem_harness.connect_quic_at(q_cfg, ipv4_client(96, 58_306));
    let q_two_sid = quic_reader.write(&query_two, true);
    let mut quic_two_bytes = Vec::new();
    let mut quic_two_done = false;
    for _ in 0..16 {
        mem_harness.pump_quic(&mut quic_reader);
        quic_two_done = quic_reader.drain_available(q_two_sid, &mut quic_two_bytes);
        if quic_two_done {
            break;
        }
        mem_harness.now += Duration::from_millis(30);
        quic_reader.connection.handle_timeout(mem_harness.now);
    }
    assert!(quic_two_done);
    assert_eq!(quic_two_bytes, expected_two);
    mem_harness.now += Duration::from_millis(30);
    quic_reader.connection.handle_timeout(mem_harness.now);
    mem_harness.pump_quic(&mut quic_reader);
    assert_eq!(mem_harness.core.shared().open_files(), 0);
    assert_eq!(mem_harness.core.shared().memory_used(), 0);
}

#[test]
fn a_release_under_the_cap_wakes_the_thread_in_the_credit_pause_and_the_thread_of_each_head_and_no_other() {
    let limits = build_limits_for_cap(1024);
    let shared = SharedLimits::new(limits, &build_test_sizing(&limits), NOW + 3600, NOW);
    let mut polls = register_polls(&shared, TEST_IO_WORKERS);
    let mut guard = shared.admit_tcp(IpKey::from_ip(CLIENT.ip()), Instant::now()).unwrap();
    guard.sync_memory(1024, 0);
    assert!(shared.should_pause_for_memory(None));
    shared.arm_credit_wait(0);
    guard.sync_memory(1023, 0);
    assert_eq!(read_wakes(&mut polls), [true, false], "the crossing of the cap");
    guard.sync_memory(1024, 0);
    let head = park_in_server_line(&shared, 1, IpKey::V4(9), AskTest::Read);
    guard.sync_memory(0, 0);
    assert_eq!(read_wakes(&mut polls), [false, true], "the head of Read");
    drop(head);

    let file_limits = ServerLimits::default();
    let file_shared = SharedLimits::new(file_limits, &build_test_sizing(&file_limits), NOW + 3600, NOW);
    let mut polls = register_polls(&file_shared, TEST_IO_WORKERS);
    let mut guards: Vec<_> = (0..file_shared.max_open_files())
        .map(|_| file_shared.try_acquire_file(None).unwrap())
        .collect();
    assert_eq!(file_shared.try_acquire_file(None).err(), Some(Refusal::Server));
    let head = park_in_server_line(&file_shared, 0, IpKey::V4(9), AskTest::Open);
    guards.pop();
    assert_eq!(read_wakes(&mut polls), [true, false], "the head of Open");
    drop(head);
}

#[test]
fn per_ip_table_sweeps_idle_slash56_entries_at_capacity_and_housekeeping() {
    let limits = ServerLimits {
        max_connections: 1,
        ..ServerLimits::default()
    };
    let shared = SharedLimits::new(limits, &build_test_sizing(&limits), NOW + 3600, NOW);
    let t0 = Instant::now();

    // Hold one in-flight OpenFileGuard after its connection closes so its IpCounters stay retained across sweeps
    let retained_ip = IpAddr::V6(Ipv6Addr::new(0x2001, 0x0db8, 0xFFFF, 1, 0, 0, 0, 1));
    let retained_peer = shared.admit_tcp(IpKey::from_ip(retained_ip), t0).unwrap();
    let held_file = shared.try_acquire_file(retained_peer.ip_counters()).unwrap();
    drop(retained_peer);

    for subnet in 0..4096u16 {
        let ip = IpAddr::V6(Ipv6Addr::new(0x2001, 0x0db8, subnet, 1, 0, 0, 0, 1));
        let guard = shared.admit_tcp(IpKey::from_ip(ip), t0).unwrap();
        drop(guard);
    }
    assert!(shared.tracked_ip_count() <= 1024);

    shared.run_housekeeping(t0 + REJECTION_SUMMARY_INTERVAL, NOW + 60);
    assert_eq!(shared.tracked_ip_count(), 1);

    drop(held_file);
    shared.run_housekeeping(t0 + 2 * REJECTION_SUMMARY_INTERVAL, NOW + 120);
    assert_eq!(shared.tracked_ip_count(), 0);
}

#[test]
fn endpoint_reply_queue_caps_at_512_and_alternates_fairly_with_ready_connections() {
    let mut harness = Harness::new();
    let config = build_client_quic_config(None, Arc::new(SystemClock), Arc::default()).unwrap();
    let mut live = harness.connect_quic_at(config.clone(), ipv4_client(210, 59_000));

    let mut half_open = Vec::with_capacity(RETRY_THRESHOLD);
    for index in 0..RETRY_THRESHOLD {
        let addr = SocketAddr::new(
            IpAddr::V4(Ipv4Addr::new(10, 90, (index / 200) as u8, (index % 200 + 1) as u8)),
            59_100 + index as u16,
        );
        let mut cold = harness.start_quic_at(config.clone(), addr);
        send_client_flight(&mut harness.core, &mut cold, harness.now);
        let _ = drain_server_flight(&mut harness.core, harness.now);
        half_open.push(cold);
    }
    assert_eq!(harness.core.shared().half_open_quic(), RETRY_THRESHOLD);

    // Queue a multi-packet response on live alongside 600 unvalidated Initials that trigger Retry
    live.write(&build_open(b"/large", 0), true);
    send_client_flight(&mut harness.core, &mut live, harness.now);
    for index in 0..600u16 {
        let addr = SocketAddr::new(
            IpAddr::V4(Ipv4Addr::new(10, 91, (index / 200) as u8, (index % 200 + 1) as u8)),
            59_300 + index,
        );
        let mut flood = harness.start_quic_at(config.clone(), addr);
        send_client_flight(&mut harness.core, &mut flood, harness.now);
    }

    let packets = drain_server_flight(&mut harness.core, harness.now);
    assert!(packets.len() >= 4);
    assert_ne!(packets[0].0.destination, live.addr);
    assert_eq!(packets[1].0.destination, live.addr);
    assert_ne!(packets[2].0.destination, live.addr);
    assert_eq!(packets[3].0.destination, live.addr);

    let retry_count = packets
        .iter()
        .filter(|(tx, bytes)| tx.destination != live.addr && (bytes[0] & 0xF0) == 0xF0)
        .count();
    assert_eq!(retry_count, MAX_ENDPOINT_REPLIES);
}

#[test]
fn tcp_stops_at_the_cap_of_the_open_file_limit_while_quic_still_admits() {
    let limits = ServerLimits::default();
    let sizing = ServerSizing::calculate(&limits, 1, 2, 2, Some(2048), 0, 0, 0).unwrap();
    assert!(sizing.max_links < limits.max_connections);
    let shared = SharedLimits::new(limits, &sizing, NOW + 3600, NOW);
    let now = Instant::now();

    let mut guards: Vec<_> = (0..sizing.max_links as u32)
        .map(|host| shared.admit_tcp(IpKey::V4(host), now).unwrap())
        .collect();
    let next = IpKey::V4(u32::MAX);
    assert_eq!(shared.admit_tcp(next, now).err(), Some(RejectionReason::MaxConnections));
    assert_eq!(shared.active_connections(), sizing.max_links);
    assert!(matches!(
        shared.admit_quic(next, AddressValidation::Unvalidated, now),
        QuicDecision::Accept(_)
    ));

    guards.pop();
    assert!(shared.admit_tcp(next, now).is_ok());
}

#[test]
fn a_new_ip_connects_at_a_full_memory_counter_and_an_ip_at_its_share_stays_out_on_both_transports() {
    let limits = build_limits_for_cap(96 * 1024);
    let list = build_request(WIRE_OP_LIST_APPS, b"", b"", b"", 0);
    let config = build_client_quic_config(None, Arc::new(SystemClock), Arc::default()).unwrap();
    for transport in [Transport::Quic, Transport::Tcp] {
        let mut harness = Harness::with_limits(limits);
        let shared = harness.core.shared().clone();
        let ip_at_share = ipv4_client(60, 54_000);
        let holder = ipv4_client(61, 54_001);
        let new_ip = ipv4_client(62, 54_002);
        let mut at_share = shared.admit_tcp(IpKey::from_ip(ip_at_share.ip()), harness.now).unwrap();
        at_share.sync_memory(shared.rules().ip_cap, 0);
        let mut first_of_holder = shared.admit_tcp(IpKey::from_ip(holder.ip()), harness.now).unwrap();
        first_of_holder.sync_memory(STATIC_CHUNK_BYTES, 0);
        assert!(shared.is_over_memory_cap(), "{transport:?}");

        for addr in [new_ip, holder] {
            let reply = match transport {
                Transport::Quic => {
                    let mut client = harness.connect_quic_at(config.clone(), addr);
                    harness.ask_quic(&mut client, &list)
                }
                Transport::Tcp => {
                    let mut client = harness.connect_tcp_at(addr).expect("a TCP client admitted");
                    let stream = client
                        .link
                        .mux_mut()
                        .open_stream(list.clone(), MUX_FILE_INITIAL_CREDIT, true)
                        .unwrap();
                    harness.read_tcp_reply(&mut client, stream)
                }
            };
            let Reply::Bytes(listed) = reply else {
                panic!("{transport:?} {addr} connects and lists the apps at a full counter");
            };
            assert_eq!(&listed[RESPONSE_BYTES..], &harness.catalog.body()[..]);
        }

        let refused = SocketAddr::new(ip_at_share.ip(), 54_003);
        match transport {
            Transport::Quic => {
                let mut client = harness.start_quic_at(config.clone(), refused);
                send_client_flight(&mut harness.core, &mut client, harness.now);
                assert!(drain_server_flight(&mut harness.core, harness.now).is_empty());
            }
            Transport::Tcp => assert!(harness.connect_tcp_at(refused).is_none()),
        }
        let at = harness.now + 2 * REJECTION_SUMMARY_INTERVAL;
        let rejected: Vec<String> = shared
            .run_housekeeping(at, NOW)
            .into_iter()
            .filter(|line| line.starts_with("rejected "))
            .collect();
        assert_eq!(rejected, ["rejected 1 connection (per_ip_memory=1)"], "{transport:?}");
    }
}

// Catches a victim named for a memory share that a stranger filled from its forged address
#[test]
fn a_victim_refused_for_memory_that_forged_early_data_holds_is_not_named() {
    let mut harness = Harness::with_limits(build_limits_for_cap(96 * 1024));
    harness.dir.write("page.bin", &[7; 2 * STATIC_CHUNK_BYTES]);
    let config = build_client_quic_config(None, Arc::new(SystemClock), Arc::default()).unwrap();
    harness.connect_quic(config.clone());

    let victim = ipv4_client(90, 54_100);
    let mut forged = harness.start_quic_at(config, victim);
    assert!(forged.connection.has_0rtt());
    for _ in 0..2 {
        forged.write(
            &mark_early(build_request(WIRE_OP_QUERY, b"", b"/page.bin", b"", 0)),
            true,
        );
    }
    send_client_flight(&mut harness.core, &mut forged, harness.now);
    harness.drain_jobs();
    let shared = harness.core.shared().clone();
    let held = shared.collect_ip_counters(IpKey::from_ip(victim.ip())).ip_memory();
    assert!(held >= shared.rules().ip_cap, "{held}");

    assert!(harness.connect_tcp_at(victim).is_none());
    assert_eq!(
        shared.take_pending_summary(harness.now),
        ["rejected 1 connection (per_ip_memory=1)"]
    );
}

#[test]
fn a_refused_head_with_a_short_fin_keeps_the_tcp_connection_split_or_coalesced() {
    for coalesced in [false, true] {
        let mut harness = Harness::new();
        harness.dir.write("page.bin", b"page");
        let mut client = harness.connect_tcp();
        let mut scratch = vec![0; TLS_MUX_SCRATCH_BYTES];
        let mut batch = Vec::new();
        let mux = client.link.mux_mut();
        let refused = mux
            .open_stream(
                build_request(WIRE_OP_QUERY, b"", b"/missing.bin", b"", 10),
                MUX_FILE_INITIAL_CREDIT,
                false,
            )
            .unwrap();
        mux.send_data(refused, Bytes::from_static(b"abc"), false);
        if !coalesced {
            client.link.write_tls(&mut scratch, &mut batch).unwrap();
            assert!(harness.core.handle_link_bytes(client.id, &batch, harness.now).is_some());
            batch.clear();
        }
        client.link.mux_mut().send_data(refused, Bytes::new(), true);
        let sibling = client
            .link
            .mux_mut()
            .open_stream(
                build_request(WIRE_OP_QUERY, b"", b"/page.bin", b"", 0),
                MUX_FILE_INITIAL_CREDIT,
                true,
            )
            .unwrap();
        client.link.write_tls(&mut scratch, &mut batch).unwrap();
        let is_open = harness.core.handle_link_bytes(client.id, &batch, harness.now).is_some();
        assert!(is_open, "coalesced {coalesced}: the short FIN of a refused stream");
        let replies = harness.read_tcp_replies(&mut client, &[sibling]);
        assert_eq!(replies[&sibling], build_unary_ok(b"page"), "coalesced {coalesced}");
    }
}

#[test]
fn a_head_with_its_fin_and_stop_sending_in_one_quic_packet_starts_no_work_as_on_tcp() {
    let router = Router::new().query("/feed", |_| Ok(RouteReply::text("feed")));
    let mut harness = Harness::with_router(ServerLimits::default(), router);
    harness.dir.write("page.bin", b"page");
    harness.hold_jobs = true;
    let config = build_client_quic_config(None, Arc::new(SystemClock), Arc::default()).unwrap();
    let mut client = harness.connect_quic(config);
    let mut counts = Vec::new();
    for path in [b"/page.bin".as_slice(), b"/feed"] {
        let stream = client.write(&build_request(WIRE_OP_QUERY, b"", path, b"", 0), true);
        client
            .connection
            .recv_stream(stream)
            .stop(VarInt::from_u32(ERR_CANCELLED))
            .unwrap();
        send_one_datagram(&mut harness, &mut client);
        counts.push((
            String::from_utf8_lossy(path).into_owned(),
            harness.core.jobs.pending.len(),
            harness.core.shared().open_files(),
            harness.core.shared().router_jobs(),
        ));
    }
    let tcp_router = Router::new().query("/feed", |_| Ok(RouteReply::text("feed")));
    let mut tcp_harness = Harness::with_router(ServerLimits::default(), tcp_router);
    tcp_harness.dir.write("page.bin", b"page");
    tcp_harness.hold_jobs = true;
    let mut tcp = tcp_harness.connect_tcp();
    let mut tcp_counts = Vec::new();
    for path in [b"/page.bin".as_slice(), b"/feed"] {
        let mut scratch = vec![0; TLS_MUX_SCRATCH_BYTES];
        let mut batch = Vec::new();
        let mux = tcp.link.mux_mut();
        let stream = mux
            .open_stream(
                build_request(WIRE_OP_QUERY, b"", path, b"", 0),
                MUX_FILE_INITIAL_CREDIT,
                true,
            )
            .unwrap();
        tcp.link.write_tls(&mut scratch, &mut batch).unwrap();
        tcp.link.mux_mut().stop_recv(stream, ERR_CANCELLED);
        tcp.link.write_tls(&mut scratch, &mut batch).unwrap();
        assert!(
            tcp_harness
                .core
                .handle_link_bytes(tcp.id, &batch, tcp_harness.now)
                .is_some()
        );
        tcp_counts.push((
            String::from_utf8_lossy(path).into_owned(),
            tcp_harness.core.jobs.pending.len(),
            tcp_harness.core.shared().open_files(),
            tcp_harness.core.shared().router_jobs(),
        ));
    }
    assert_eq!(counts, tcp_counts, "QUIC against TCP for STOP in the batch of the head");
}

#[test]
fn a_tcp_head_that_data_completes_in_the_batch_of_its_stop_starts_no_work() {
    let mut harness = Harness::new();
    harness.dir.write("page.bin", b"page");
    harness.hold_jobs = true;
    let mut client = harness.connect_tcp();
    let request = build_request(WIRE_OP_QUERY, b"", b"/page.bin", b"", 0);
    let mut scratch = vec![0; TLS_MUX_SCRATCH_BYTES];
    let mut batch = Vec::new();
    let stream = client
        .link
        .mux_mut()
        .open_stream(request[..1].to_vec(), MUX_FILE_INITIAL_CREDIT, false)
        .unwrap();
    client.link.write_tls(&mut scratch, &mut batch).unwrap();
    assert!(harness.core.handle_link_bytes(client.id, &batch, harness.now).is_some());
    batch.clear();
    let mux = client.link.mux_mut();
    mux.send_data(stream, Bytes::copy_from_slice(&request[1..]), true);
    client.link.write_tls(&mut scratch, &mut batch).unwrap();
    client.link.mux_mut().stop_recv(stream, ERR_CANCELLED);
    client.link.write_tls(&mut scratch, &mut batch).unwrap();
    assert!(harness.core.handle_link_bytes(client.id, &batch, harness.now).is_some());
    assert_eq!(
        (harness.core.jobs.pending.len(), harness.core.shared().open_files()),
        (0, 0),
        "pending jobs and open files after the head completed in the batch of its STOP"
    );
}

#[test]
fn a_tcp_stream_stopped_in_the_batch_that_opened_it_opens_no_file_and_takes_no_job_slot() {
    let router = Router::new().query("/feed", |_| Ok(RouteReply::text("feed")));
    let mut harness = Harness::with_router(ServerLimits::default(), router);
    harness.dir.write("page.bin", b"page");
    let mut client = harness.connect_tcp();
    for path in [b"/page.bin".as_slice(), b"/feed"] {
        let query = build_request(WIRE_OP_QUERY, b"", path, b"", 0);
        let (_, is_open) = send_in_one_batch(&mut harness, &mut client, &query, true);
        assert!(is_open);
        assert!(harness.core.jobs.pending.is_empty());
        assert_eq!(harness.core.shared().open_files(), 0);
        assert_eq!(harness.core.shared().router_jobs(), 0);
        assert!(harness.core.mux_peer(client.id).exchanges.is_empty());
    }
    harness.pump_tcp(&mut client);
    let stream = client
        .link
        .mux_mut()
        .open_stream(
            build_request(WIRE_OP_QUERY, b"", b"/page.bin", b"", 0),
            MUX_FILE_INITIAL_CREDIT,
            true,
        )
        .unwrap();
    assert_eq!(
        harness.read_tcp_reply(&mut client, stream),
        Reply::Bytes(build_unary_ok(b"page"))
    );
}

#[test]
fn a_malformed_head_stopped_in_the_batch_that_opened_it_closes_the_tcp_connection() {
    let mut harness = Harness::new();
    let mut client = harness.connect_tcp();
    let mut query = build_request(WIRE_OP_QUERY, b"", b"/hello.bin", b"", 0);
    query[offset_of!(RequestHeader, wire_op)] = 99;
    let (_, is_open) = send_in_one_batch(&mut harness, &mut client, &query, true);
    assert!(!is_open);
}

// Catches a request of another wire version that closes its connection with `ERR_PROTOCOL` as a malformed head does,
// a reset that names another version than the one of the server, and a refusal left out of the summary
#[test]
fn a_request_of_another_wire_version_is_reset_with_the_version_of_the_server_and_its_connection_serves_on_both_transports()
 {
    for transport in [Transport::Quic, Transport::Tcp] {
        let mut harness = Harness::new();
        harness.dir.write("small.txt", b"small-ok");
        let mut client = Client::connect(&mut harness, transport);
        for wire_version in [0, 2] {
            let mut query = build_request(WIRE_OP_QUERY, b"", b"/small.txt", b"", 0);
            query[offset_of!(RequestHeader, wire_version)] = wire_version;
            let stream = client.send_unfinished(&mut harness, &query);
            let reset_code = match client.read(&mut harness, stream) {
                Seen::Reset(_, code) => Some(code),
                _ => None,
            };
            let expected = ERR_WIRE_VERSION_BASE + u32::from(NAK1_WIRE_VERSION);
            assert_eq!(reset_code, Some(expected), "{transport:?} {wire_version}");
        }
        let small = client.send(&mut harness, &build_request(WIRE_OP_QUERY, b"", b"/small.txt", b"", 0));
        assert_eq!(
            client.read(&mut harness, small),
            Seen::Done(build_unary_ok(b"small-ok")),
            "{transport:?}"
        );
        assert_eq!(harness.core.shared().request_windows(), 0, "{transport:?}");
        let lines = harness.core.shared().run_housekeeping(harness.now, NOW);
        assert!(
            lines.iter().any(|line| line == "refused 2 requests (wire_version=2)"),
            "{transport:?} {lines:?}"
        );
    }
}

// Catches the first request of an old client, a Flight 1 in 0-RTT, refused with `ERR_PROTOCOL` as before, or by a check
// that the operation or the early flag reaches first, and a refused stream that keeps its request window
#[test]
fn a_flight1_of_another_wire_version_in_0rtt_is_reset_and_its_connection_serves() {
    let mut harness = Harness::new();
    harness.dir.write("small.txt", b"small-ok");
    let config = build_client_quic_config(None, Arc::new(SystemClock), Arc::default()).unwrap();
    let mut warm = harness.connect_quic(config.clone());
    assert!(matches!(
        harness.ask_quic(&mut warm, &build_open(b"/", 0)),
        Reply::Bytes(_)
    ));
    let mut early = harness.start_quic(config);
    assert!(early.connection.has_0rtt());
    let mut open = build_open(b"/", REQ_FLAG_0RTT);
    open[offset_of!(Flight1RequestHeader, wire_version)] = 2;
    let stream = early.write(&open, true);
    harness.pump_quic(&mut early);
    assert!(early.connection.accepted_0rtt());
    let expected = ERR_WIRE_VERSION_BASE + u32::from(NAK1_WIRE_VERSION);
    assert_eq!(read_reset_code(&mut early, stream), Some(VarInt::from_u32(expected)));
    assert_eq!(harness.core.shared().request_windows(), 0);
    assert_eq!(
        harness.ask_quic(&mut early, &build_request(WIRE_OP_QUERY, b"", b"/small.txt", b"", 0)),
        Reply::Bytes(build_unary_ok(b"small-ok"))
    );
}

#[test]
fn a_tcp_query_reset_without_a_stop_in_the_batch_that_opened_it_gets_its_response() {
    let mut harness = Harness::new();
    harness.dir.write("page.bin", b"page");
    let mut client = harness.connect_tcp();
    let query = build_request(WIRE_OP_QUERY, b"", b"/page.bin", b"", 0);
    let (stream, is_open) = send_in_one_batch(&mut harness, &mut client, &query, false);
    assert!(is_open);
    assert_eq!(
        harness.read_tcp_reply(&mut client, stream),
        Reply::Bytes(build_unary_ok(b"page"))
    );
}

#[test]
fn an_upload_admitted_at_once_whose_head_and_first_bytes_fill_its_stream_window_in_one_frame_gets_its_stream_credit_under_a_paused_mux_credit()
 {
    let router = Router::new().action("/up", |_| Ok(RouteReply::text("up")));
    let mut harness = Harness::with_router(ServerLimits::default(), router);
    let now = harness.now;
    let (id, mut tls) = connect_raw_tls(&mut harness.core, CLIENT, Arc::new(SystemClock), now);
    let peer = harness.core.mux_peer_mut(id);
    peer.link.mux_mut().set_credit_paused(true);
    let upload = build_upload(WIRE_OP_ACTION, b"/up", &vec![3u8; 1 << 20]);
    let window = MUX_INITIAL_REQ_STREAM_CREDIT as usize;
    let headers = MuxFrameHeader::new(1, MUX_KIND_HEADERS, 1).unwrap();
    let data = MuxFrameHeader::new(1, MUX_KIND_DATA, (window - 1) as u32).unwrap();
    let frames = [
        &headers.to_le_bytes()[..],
        &upload[..1],
        &data.to_le_bytes(),
        &upload[1..window],
    ]
    .concat();
    for part in frames.chunks(RAW_TLS_PART) {
        push_raw_tls(&mut harness.core, id, &mut tls, part, now);
    }
    assert!(harness.core.mux_peer(id).exchanges[&1].is_uploading());
    let credits: Vec<u32> = read_raw_frames(&mut harness.core, id, &mut tls, now)
        .into_iter()
        .filter(|frame| frame.stream_id == 1 && frame.kind() == MUX_KIND_CREDIT)
        .map(|frame| frame.field())
        .collect();
    assert_eq!(credits, [upload.len() as u32 - MUX_INITIAL_REQ_STREAM_CREDIT]);
}

// Catches an open request half charged past the bytes it read, which lets a few addresses fill the counter of the
// server with grants, an address that holds more than the windows of one connection over its connections on either
// transport, and a slot that a closed request half keeps. A
// stream whose next byte the client holds back leaves the server in the state of a hole at that byte, which the client
// of the harness cannot keep, since its loss recovery fills it
#[test]
fn the_streams_of_an_address_on_its_most_connections_hold_its_slots_and_are_charged_as_read_while_another_address_is_served()
 {
    let router = Router::new().action("/up", |_| Ok(RouteReply::text("up")));
    let mut harness = Harness::with_router(ServerLimits::default(), router);
    harness.dir.write("small.txt", b"small");
    let config = build_client_quic_config(None, Arc::new(SystemClock), Arc::default()).unwrap();
    let action = build_request(WIRE_OP_ACTION, b"", b"/up", b"", 1);
    let query = build_request(WIRE_OP_QUERY, b"", b"/absent.txt", b"", 0);
    let rows: [&[u8]; 3] = [&action, &query, &query[..4]];
    let mut client = harness.connect_quic_at(config.clone(), ipv4_client(76, 51_000));
    for bytes in rows {
        let before = harness.core.shared().collect_counters().ip_memory();
        let stream = client.connection.streams().open(Dir::Bi).unwrap();
        client.connection.send_stream(stream).write(bytes).unwrap();
        harness.pump_quic(&mut client);
        send_held_acks(&mut harness, &mut client);
        let charged = harness.core.shared().collect_counters().ip_memory() - before;
        assert!(charged <= bytes.len(), "{charged} for {bytes:?}");
    }

    let slots = harness.core.shared().ip_request_window_cap();
    let connections = ServerLimits::default().max_connections_per_ip;
    let mut clients: Vec<QuicClient> = (0..connections)
        .map(|at| harness.connect_quic_at(config.clone(), ipv4_client(77, 51_000 + at as u16)))
        .collect();
    let before = harness.core.shared().collect_counters().ip_memory();
    let mut streams = Vec::new();
    for (at, client) in clients.iter_mut().enumerate() {
        let count = if at + 1 == connections {
            MUX_MAX_STREAMS - 1
        } else {
            MUX_MAX_STREAMS
        };
        for _ in 0..count {
            let stream = client.connection.streams().open(Dir::Bi).unwrap();
            client.connection.send_stream(stream).write(rows[2]).unwrap();
            streams.push((at, stream));
        }
        harness.pump_quic(client);
        send_held_acks(&mut harness, client);
    }
    let charged = harness.core.shared().collect_counters().ip_memory() - before;
    assert_eq!((slots, charged), (MUX_MAX_STREAMS, slots * rows[2].len()));
    let refused = (streams.iter())
        .filter(|&&(at, stream)| read_reset_code(&mut clients[at], stream) == Some(VarInt::from_u32(ERR_BUSY)))
        .count();
    assert_eq!(refused, streams.len() - slots);

    let other = build_client_quic_config(None, Arc::new(SystemClock), Arc::default()).unwrap();
    let mut honest = harness.connect_quic_at(other, ipv4_client(78, 51_000));
    let small = build_request(WIRE_OP_QUERY, b"", b"/small.txt", b"", 0);
    assert_eq!(
        harness.ask_quic(&mut honest, &small),
        Reply::Bytes(build_unary_ok(b"small"))
    );

    let (at, stream) = streams[0];
    let held = &mut clients[at];
    held.connection.send_stream(stream).write(&query[4..]).unwrap();
    held.connection.send_stream(stream).finish().unwrap();
    harness.pump_quic(held);
    let last = clients.last_mut().unwrap();
    let freed = last.connection.streams().open(Dir::Bi).unwrap();
    last.connection.send_stream(freed).write(rows[2]).unwrap();
    harness.pump_quic(last);
    assert_eq!(read_reset_code(last, freed), None);

    let mut refused = 0;
    for at in 0..slots / MUX_MAX_STREAMS + 1 {
        let mut client = harness.connect_tcp_at(ipv4_client(79, 51_000 + at as u16)).unwrap();
        for _ in 0..MUX_MAX_STREAMS {
            let head = rows[2].to_vec();
            let mux = client.link.mux_mut();
            mux.open_stream(head, MUX_FILE_INITIAL_CREDIT, false).unwrap();
        }
        refused += (harness.pump_tcp(&mut client).iter())
            .filter(|event| matches!(event, MuxEvent::Reset { code, .. } if *code == ERR_BUSY))
            .count();
    }
    assert_eq!(refused, MUX_MAX_STREAMS);
}

// Catches an admitted or promoted upload held at the window of a head, which moves 64 KiB per round trip, and a credit
// that rolls past the wire head and the body, which lets a client park bytes past its reservation
#[test]
fn an_admitted_or_promoted_upload_takes_the_credit_of_its_head_and_body_from_byte_0_on_both_transports() {
    let tail = vec![4u8; MUX_INITIAL_REQ_STREAM_CREDIT as usize];
    for transport in [Transport::Quic, Transport::Tcp] {
        for body_len in [80 << 10, 1 << 20] {
            for is_parked in [false, true] {
                let router = Router::new().action("/up", |_| Ok(RouteReply::text("up")));
                let mut harness = Harness::with_router(ServerLimits::default(), router);
                let filler = is_parked.then(|| fill_memory_of_another_ip(&harness, body_len / 2));
                let request = build_upload(WIRE_OP_ACTION, b"/up", &vec![3u8; body_len]);
                let head_len = request.len() - body_len;
                let row = format!("{transport:?} {body_len} parked {is_parked}");
                let sent = match transport {
                    Transport::Quic => {
                        let config = build_client_quic_config(None, Arc::new(SystemClock), Arc::default()).unwrap();
                        let mut client = harness.connect_quic(config);
                        let stream = client.connection.streams().open(Dir::Bi).unwrap();
                        let bytes = [request.as_slice(), &tail].concat();
                        let mut written = 0;
                        write_quic_until_blocked(&mut harness, &mut client, stream, &bytes, &mut written);
                        assert_eq!(written < request.len(), is_parked, "{row}");
                        drop(filler);
                        let now = harness.now;
                        harness.core.resume_memory_paused(now);
                        harness.pump_quic(&mut client);
                        write_quic_until_blocked(&mut harness, &mut client, stream, &bytes, &mut written);
                        written
                    }
                    Transport::Tcp => {
                        let mut client = harness.connect_tcp();
                        let mux = client.link.mux_mut();
                        let head = request[..head_len].to_vec();
                        let stream = mux.open_stream(head, MUX_FILE_INITIAL_CREDIT, false).unwrap();
                        let data = [&request[head_len..], &tail].concat();
                        mux.send_data(stream, Bytes::from(data), false);
                        harness.pump_tcp(&mut client);
                        let queued = client.link.mux().queued_send_len(stream);
                        assert_eq!(queued > tail.len(), is_parked, "{row}");
                        drop(filler);
                        let now = harness.now;
                        harness.core.resume_memory_paused(now);
                        harness.pump_tcp(&mut client);
                        request.len() + tail.len() - client.link.mux().queued_send_len(stream)
                    }
                };
                assert_eq!(sent, request.len(), "{row}");
            }
        }
    }
}

// Catches a cancelled upload whose reservation or window stays charged at its address, so the users behind one NAT
// address who leave four uploads find a fifth parked or refused
#[test]
fn four_uploads_of_16_mib_cancelled_behind_one_address_leave_its_share_empty_and_a_fifth_uploads_at_once_on_both_transports()
 {
    let body_len = MAX_SQE_SEND_BYTES_PER_FRAME as usize;
    let request = build_upload(WIRE_OP_ACTION, b"/up", &vec![3u8; body_len]);
    let head_len = request.len() - body_len;
    let part = &request[..head_len + (256 << 10)];
    let code = VarInt::from_u32(ERR_CANCELLED);
    for transport in [Transport::Quic, Transport::Tcp] {
        let router = Router::new().action("/up", |_| Ok(RouteReply::text("up")));
        let mut harness = Harness::with_router(ServerLimits::default(), router);
        let sent = match transport {
            Transport::Quic => {
                let config = build_client_quic_config(None, Arc::new(SystemClock), Arc::default()).unwrap();
                let mut client = harness.connect_quic(config);
                for _ in 0..4 {
                    let stream = client.connection.streams().open(Dir::Bi).unwrap();
                    let mut written = 0;
                    write_quic_until_blocked(&mut harness, &mut client, stream, part, &mut written);
                    client.connection.send_stream(stream).reset(code).unwrap();
                }
                harness.pump_quic(&mut client);
                send_held_acks(&mut harness, &mut client);
                let charged = harness.core.shared().collect_counters().ip_memory();
                assert_eq!(charged, 0, "{transport:?}");
                let stream = client.connection.streams().open(Dir::Bi).unwrap();
                let mut written = 0;
                write_quic_until_blocked(&mut harness, &mut client, stream, &request, &mut written);
                written
            }
            Transport::Tcp => {
                let mut client = harness.connect_tcp();
                let open = |client: &mut TcpClient, data: &[u8]| {
                    let mux = client.link.mux_mut();
                    let head = request[..head_len].to_vec();
                    let stream = mux.open_stream(head, MUX_FILE_INITIAL_CREDIT, false).unwrap();
                    mux.send_data(stream, Bytes::copy_from_slice(data), false);
                    stream
                };
                for _ in 0..4 {
                    let stream = open(&mut client, &part[head_len..]);
                    harness.pump_tcp(&mut client);
                    client.link.mux_mut().reset_send(stream, ERR_CANCELLED);
                }
                harness.pump_tcp(&mut client);
                let charged = harness.core.shared().collect_counters().ip_memory();
                assert_eq!(charged, 0, "{transport:?}");
                let stream = open(&mut client, &request[head_len..]);
                harness.pump_tcp(&mut client);
                request.len() - client.link.mux().queued_send_len(stream)
            }
        };
        assert_eq!(sent, request.len(), "{transport:?}");
        assert_eq!(harness.core.shared().line_count(Gate::Body), 0, "{transport:?}");
    }
}

// Catches a small upload that gives its slot back when its body turns `Uploading`, while its guard reserves its head
// and body only, so an address holds windows past its slots with uploads whose FIN it holds back
#[test]
fn small_uploads_whose_fin_is_held_keep_their_slots_and_the_stream_past_them_gets_busy() {
    let router = Router::new().action("/up", |_| Ok(RouteReply::text("up")));
    let limits = build_limits_for_cap(32 << 20);
    let mut harness = Harness::with_router(limits, router);
    let slots = harness.core.shared().ip_request_window_cap();
    let head = build_request(WIRE_OP_ACTION, b"", b"/up", b"", 1);
    let connections = slots / MUX_MAX_STREAMS + 1;
    let mut busy = 0;
    for at in 0..connections {
        let mut client = harness.connect_tcp_at(ipv4_client(80, 51_000 + at as u16)).unwrap();
        for _ in 0..MUX_MAX_STREAMS {
            let mux = client.link.mux_mut();
            let stream = mux.open_stream(head.clone(), MUX_FILE_INITIAL_CREDIT, false).unwrap();
            mux.send_data(stream, Bytes::from_static(b"b"), false);
        }
        busy += (harness.pump_tcp(&mut client).iter())
            .filter(|event| matches!(event, MuxEvent::Reset { code, .. } if *code == ERR_BUSY))
            .count();
    }
    assert_eq!(busy, connections * MUX_MAX_STREAMS - slots);
}

// Catches a request half closed in a batch whose slot waits for the next `sync_memory`, so the next stream of the same
// batch finds the address at its cap and gets `Busy`
#[test]
fn a_refused_request_gives_its_slot_to_the_next_stream_of_the_same_batch() {
    let limits = build_limits_for_cap(32 << 20);
    let mut harness = Harness::with_limits(limits);
    harness.dir.write("small.txt", b"small");
    let slots = harness.core.shared().ip_request_window_cap();
    let query = build_request(WIRE_OP_QUERY, b"", b"/small.txt", b"", 0);
    let mut held = harness.connect_tcp_at(ipv4_client(81, 51_000)).unwrap();
    for _ in 0..slots - 1 {
        (held.link.mux_mut())
            .open_stream(query[..4].to_vec(), MUX_FILE_INITIAL_CREDIT, false)
            .unwrap();
    }
    harness.pump_tcp(&mut held);
    let mut client = harness.connect_tcp_at(ipv4_client(81, 51_001)).unwrap();
    let refused = build_request(WIRE_OP_QUERY, b"", b"/absent.txt", b"", 10);
    let mux = client.link.mux_mut();
    mux.open_stream(refused, MUX_FILE_INITIAL_CREDIT, false).unwrap();
    let second = mux.open_stream(query, MUX_FILE_INITIAL_CREDIT, true).unwrap();
    let events = harness.pump_tcp(&mut client);
    assert!(
        (events.iter()).any(|event| matches!(event, MuxEvent::Fin { stream_id } if *stream_id == second)),
        "{events:?}"
    );
}

// Catches request windows sized apart from the memory cap, which held 2 GiB of unread bytes beside a counter of
// 512 MiB at the defaults, and a counter whose cap leaves the windows out of the memory cap
#[test]
fn the_request_windows_and_the_counter_together_stay_within_the_memory_cap() {
    for mib in [1, 17, 32, 512, 1536] {
        let limits = ServerLimits {
            max_memory_bytes: mib << 20,
            ..ServerLimits::default()
        };
        let shared = SharedLimits::new(limits, &build_test_sizing(&limits), NOW + 3600, NOW);
        let windows = shared.max_request_windows() * MUX_INITIAL_REQ_STREAM_CREDIT as usize;
        assert_eq!(windows, limits.max_memory_bytes / 8, "{mib} MiB");
        assert_eq!(windows + shared.rules().cap, limits.max_memory_bytes, "{mib} MiB");
    }
}

// Catches addresses under their own caps that together hold windows past the eighth of the memory cap, a pool that
// keeps a slot after its FIN, and a pool under the windows of one connection, which refuses streams on a server of one
// connection
#[test]
fn the_request_windows_of_all_addresses_share_an_eighth_of_the_memory_cap_and_one_connection_keeps_its_128_streams() {
    let partial = build_request(WIRE_OP_QUERY, b"", b"/small.txt", b"", 0);
    let open_partial = |harness: &mut Harness, client: &mut TcpClient, count: usize| {
        let streams: Vec<u32> = (0..count)
            .map(|_| {
                (client.link.mux_mut())
                    .open_stream(partial[..4].to_vec(), MUX_FILE_INITIAL_CREDIT, false)
                    .unwrap()
            })
            .collect();
        let busy = (harness.pump_tcp(client).iter())
            .filter(|event| matches!(event, MuxEvent::Reset { code, .. } if *code == ERR_BUSY))
            .count();
        (streams, busy)
    };
    let limits = ServerLimits {
        max_memory_bytes: 128 << 20,
        ..ServerLimits::default()
    };
    let mut harness = Harness::with_limits(limits);
    harness.dir.write("small.txt", b"small");
    let full = harness.core.shared().max_request_windows() / MUX_MAX_STREAMS;
    let mut held = Vec::new();
    for at in 0..full {
        let host = 82 + at as u8;
        let mut client = harness.connect_tcp_at(ipv4_client(host, 51_000)).unwrap();
        let (streams, busy) = open_partial(&mut harness, &mut client, MUX_MAX_STREAMS);
        assert_eq!(busy, 0, "{host}");
        held.push((client, streams));
    }
    let mut late = harness.connect_tcp_at(ipv4_client(82 + full as u8, 51_000)).unwrap();
    assert_eq!(open_partial(&mut harness, &mut late, 1).1, 1);
    let (client, streams) = &mut held[0];
    (client.link.mux_mut()).send_data(streams[0], Bytes::copy_from_slice(&partial[4..]), true);
    assert_eq!(
        harness.read_tcp_reply(client, streams[0]),
        Reply::Bytes(build_unary_ok(b"small"))
    );
    assert_eq!(open_partial(&mut harness, &mut late, 1).1, 0);

    let limits = ServerLimits {
        max_connections: 1,
        max_connections_per_ip: 1,
        ..ServerLimits::default()
    };
    let mut harness = Harness::with_limits(limits);
    let mut client = harness.connect_tcp_at(ipv4_client(85, 51_000)).unwrap();
    assert_eq!(open_partial(&mut harness, &mut client, MUX_MAX_STREAMS).1, 0);
}

// Catches a cap on the request windows of an address that stays at one connection when the share of the address
// grows, so a load test from one address gets `Busy` past 128 open requests, and a share that lets one address take
// windows past the pool
#[test]
fn an_address_holds_its_share_of_the_request_windows_and_one_connection_at_the_least() {
    let partial = build_request(WIRE_OP_QUERY, b"", b"/small.txt", b"", 0);
    let open_partial = |harness: &mut Harness, client: &mut TcpClient, count: usize| {
        for _ in 0..count {
            (client.link.mux_mut())
                .open_stream(partial[..4].to_vec(), MUX_FILE_INITIAL_CREDIT, false)
                .unwrap();
        }
        (harness.pump_tcp(client).iter())
            .filter(|event| matches!(event, MuxEvent::Reset { code, .. } if *code == ERR_BUSY))
            .count()
    };
    for (mib, connections_per_ip, cap) in [(512, 64, 128), (1536, 64, 384), (512, 32, 128), (512, 4096, 1024)] {
        let limits = ServerLimits {
            max_memory_bytes: mib << 20,
            max_connections_per_ip: connections_per_ip,
            max_handshakes_per_ip: 1_000_000,
            ..ServerLimits::default()
        };
        let mut harness = Harness::with_limits(limits);
        assert_eq!(
            harness.core.shared().ip_request_window_cap(),
            cap,
            "{mib} MiB, {connections_per_ip}"
        );
        let mut clients: Vec<TcpClient> = (0..cap / MUX_MAX_STREAMS)
            .map(|at| harness.connect_tcp_at(ipv4_client(86, 51_000 + at as u16)).unwrap())
            .collect();
        for client in &mut clients {
            assert_eq!(
                open_partial(&mut harness, client, MUX_MAX_STREAMS),
                0,
                "{mib} MiB, {connections_per_ip}"
            );
        }
        let mut late = harness.connect_tcp_at(ipv4_client(86, 52_000)).unwrap();
        assert_eq!(
            open_partial(&mut harness, &mut late, 1),
            1,
            "{mib} MiB, {connections_per_ip}"
        );
        let mut other = harness.connect_tcp_at(ipv4_client(87, 51_000)).unwrap();
        let busy = open_partial(&mut harness, &mut other, 1);
        assert_eq!(busy, usize::from(cap == harness.core.shared().max_request_windows()));
    }
}

// Catches a header deadline that the parse of a head ends, so a parsed head whose FIN the client holds back keeps its
// slot and its window for the life of its connection
#[test]
fn a_query_whose_fin_is_held_after_its_reply_closes_its_connection_at_the_header_timeout_on_both_transports() {
    let query = build_request(WIRE_OP_QUERY, b"", b"/small.txt", b"", 0);
    for transport in [Transport::Quic, Transport::Tcp] {
        let mut harness = Harness::new();
        harness.dir.write("small.txt", b"small");
        let shared = harness.core.shared().clone();
        let start = harness.now;
        let reply = match transport {
            Transport::Quic => {
                let config = build_client_quic_config(None, Arc::new(SystemClock), Arc::default()).unwrap();
                let mut client = harness.connect_quic(config);
                let stream = client.write(&query, false);
                harness.pump_quic(&mut client);
                let mut reply = Vec::new();
                client.drain_available(stream, &mut reply);
                reply
            }
            Transport::Tcp => {
                let mut client = harness.connect_tcp();
                let stream = (client.link.mux_mut())
                    .open_stream(query.clone(), MUX_FILE_INITIAL_CREDIT, false)
                    .unwrap();
                let Reply::Bytes(reply) = harness.read_tcp_reply(&mut client, stream) else {
                    panic!("{transport:?} the query gets its reply");
                };
                reply
            }
        };
        assert_eq!(reply, build_unary_ok(b"small"), "{transport:?}");
        assert_eq!(shared.request_windows(), 1, "{transport:?}");
        harness.now = start + HEADER_TIMEOUT - Duration::from_millis(1);
        harness.core.handle_timeout(harness.now);
        assert_eq!(shared.request_windows(), 1, "{transport:?}");
        harness.now = start + HEADER_TIMEOUT;
        harness.core.handle_timeout(harness.now);
        assert_eq!(shared.request_windows(), 0, "{transport:?}");
    }
}

// Catches a resume of the TCP credit that tops every open stream up to its initial window, which grants a raised
// upload with less than half that window left credit past its `expected_len`, and a small upload whose FIN waits its
// received bytes again
#[test]
fn a_resumed_tcp_credit_does_not_grant_a_raised_upload_or_a_small_one_past_their_requests() {
    let window = MUX_INITIAL_REQ_STREAM_CREDIT as usize;
    for (body_len, held_back) in [(80 << 10, 16 << 10), (40 << 10, 0)] {
        let router = Router::new().action("/up", |_| Ok(RouteReply::text("up")));
        let mut harness = Harness::with_router(ServerLimits::default(), router);
        let now = harness.now;
        let (id, mut tls) = connect_raw_tls(&mut harness.core, CLIENT, Arc::new(SystemClock), now);
        let upload = build_upload(WIRE_OP_ACTION, b"/up", &vec![3u8; body_len]);
        let sent = upload.len() - held_back;
        let mut frames = [
            &MuxFrameHeader::new(1, MUX_KIND_HEADERS, 1).unwrap().to_le_bytes()[..],
            &upload[..1],
        ]
        .concat();
        let mut credit = window;
        let mut granted = 0;
        let mut at = 1;
        while at < sent {
            let end = sent.min(credit).min(at + MUX_MAX_DATA_PAYLOAD as usize);
            let data = MuxFrameHeader::new(1, MUX_KIND_DATA, (end - at) as u32).unwrap();
            frames.extend_from_slice(&data.to_le_bytes());
            frames.extend_from_slice(&upload[at..end]);
            at = end;
            for part in frames.chunks(RAW_TLS_PART) {
                push_raw_tls(&mut harness.core, id, &mut tls, part, now);
            }
            frames.clear();
            let found: u32 = (read_raw_frames(&mut harness.core, id, &mut tls, now).iter())
                .filter(|frame| frame.stream_id == 1 && frame.kind() == MUX_KIND_CREDIT)
                .map(|frame| frame.field())
                .sum();
            granted += found as usize;
            credit = window + granted;
        }
        let peer = harness.core.mux_peer_mut(id);
        peer.link.mux_mut().set_credit_paused(true);
        harness.core.settle_mux_credit(id);
        granted += (read_raw_frames(&mut harness.core, id, &mut tls, now).iter())
            .filter(|frame| frame.stream_id == 1 && frame.kind() == MUX_KIND_CREDIT)
            .map(|frame| frame.field() as usize)
            .sum::<usize>();
        assert_eq!(window + granted, upload.len().max(window), "{body_len}");
    }
}

// Catches a half-open connection whose send window passes `MIN_SERVER_SEND_WINDOW`, which lets each of the 128
// half-opens of a spoofed address in 0-RTT buffer a larger window of replies until its handshake times out
#[test]
fn an_early_burst_without_a_client_finished_buffers_the_minimum_send_window() {
    let mut harness = Harness::new();
    harness.dir.write("big.bin", &vec![5u8; 1 << 20]);
    let config = build_client_quic_config(None, Arc::new(SystemClock), Arc::default()).unwrap();
    let mut warm = harness.connect_quic_at(config.clone(), ipv4_client(90, 58_800));
    warm.connection.close(harness.now, VarInt::from_u32(0), Bytes::new());
    harness.pump_quic(&mut warm);
    let mut early = harness.start_quic_at(config, ipv4_client(90, 58_801));
    assert!(early.connection.has_0rtt());
    let query = mark_early(build_request(WIRE_OP_QUERY, b"", b"/big.bin", b"", 0));
    for _ in 0..8 {
        early.write(&query, true);
    }
    let now = harness.now;
    send_client_flight(&mut harness.core, &mut early, now);
    while harness.drain_jobs() {}
    let _ = drain_server_flight(&mut harness.core, now);
    let handle = find_quic_handle(&harness, early.addr);
    let peer = &harness.core.quic[&handle];
    assert!(peer.connection.is_handshaking());
    let window = MIN_SERVER_SEND_WINDOW as usize;
    let handed = calculate_handed_bytes(&peer.exchanges);
    assert!(
        handed <= window && window - handed < RESPONSE_CHUNK_BYTES,
        "{handed} of {window}"
    );
}

// Catches a connection that buffers past twice its congestion window, so a peer that stops acknowledging holds the
// whole send window whatever its path carried, and a window past `max_send_window` on a server of 6 MiB
#[test]
fn a_quic_peer_that_stops_acknowledging_holds_twice_its_congestion_window_up_to_the_send_window_of_the_server() {
    let mib = 1 << 20;
    for (memory, is_capped) in [(ServerLimits::default().max_memory_bytes, false), (6 * mib, true)] {
        let mut harness = Harness::with_limits(build_limits_for_cap(memory));
        let max = harness.core.shared().max_send_window();
        let config = build_client_quic_config(None, Arc::new(SystemClock), Arc::default()).unwrap();
        let mut client = harness.connect_quic(config);
        let handle = find_quic_handle(&harness, client.addr);
        let target = if is_capped { max } else { MIN_SERVER_SEND_WINDOW };
        grow_congestion_window(&mut harness, &mut client, target);
        let doubled = 2 * read_congestion_window(&harness, handle);
        assert_eq!(doubled > max, is_capped, "{doubled} of {max}");

        let streams: Vec<StreamId> = (0..max as usize / LARGE_IMAGE_CODE_BYTES + 2)
            .map(|_| write_large_load(&mut client))
            .collect();
        let now = harness.now;
        send_client_flight(&mut harness.core, &mut client, now);
        while harness.drain_jobs() {}
        let _ = drain_server_flight(&mut harness.core, now);
        assert_eq!(2 * read_congestion_window(&harness, handle), doubled);
        let exchanges = &harness.core.quic[&handle].exchanges;
        assert!(streams.iter().all(|stream| exchanges.contains_key(stream)));
        let window = doubled.min(max) as usize;
        let handed = calculate_handed_bytes(exchanges);
        assert!(
            handed <= window && window - handed < RESPONSE_CHUNK_BYTES,
            "{handed} of {window}"
        );
    }
}

// Catches the records `quinn-proto` keeps for the packets in flight of a zero-copy reply going uncharged, so a peer that
// grew its congestion window and stops acknowledging holds about 6 MiB of them per connection, and a reset of its
// streams (at `Stopped` or on `Writable` ahead of `Stopped`) that drops the charge before the peer acknowledges it
#[test]
fn a_peer_that_stops_acknowledging_catalog_replies_past_2_mib_is_charged_their_packet_records_until_it_acknowledges_the_resets()
 {
    for raises_with_stop in [false, true] {
        let mut harness = Harness::new();
        let config = build_client_quic_config(None, Arc::new(SystemClock), Arc::default()).unwrap();
        let mut client = harness.connect_quic(config);
        let handle = find_quic_handle(&harness, client.addr);
        grow_congestion_window(&mut harness, &mut client, 4 * MIN_SERVER_SEND_WINDOW);
        assert_eq!(harness.core.shared().memory_used(), 0);
        let cwnd = read_congestion_window(&harness, handle) as usize;
        let records = (cwnd - MIN_SERVER_SEND_WINDOW as usize) / 1200 * 208;

        let step = if raises_with_stop {
            MAX_STREAM_CHUNK_BYTES as usize
        } else {
            LARGE_IMAGE_CODE_BYTES
        };
        let streams: Vec<StreamId> = (0..2 * cwnd / step + 2)
            .map(|_| {
                if raises_with_stop {
                    client.write(&build_open(b"/large", 0), true)
                } else {
                    write_large_load(&mut client)
                }
            })
            .collect();
        let now = harness.now;
        send_client_flight(&mut harness.core, &mut client, now);
        while harness.drain_jobs() {}
        let mut packets = drain_server_flight(&mut harness.core, now);
        assert_eq!(harness.core.shared().memory_used(), records);

        if raises_with_stop {
            let raised = VarInt::from_u32(2 * LARGE_IMAGE_CODE_BYTES as u32);
            for &stream in &streams {
                (client.connection.recv_stream(stream)).set_window(raised).unwrap();
            }
            receive_client_flight(&mut harness.core, &mut client, now);
            for &stream in &streams {
                let _ = (client.connection.recv_stream(stream)).stop(VarInt::from_u32(ERR_CANCELLED));
            }
            receive_client_flight(&mut harness.core, &mut client, now);
            harness.core.drive_received(now);
        } else {
            for &stream in &streams {
                let _ = (client.connection.recv_stream(stream)).stop(VarInt::from_u32(ERR_CANCELLED));
            }
            send_client_flight(&mut harness.core, &mut client, now);
        }
        packets.extend(drain_server_flight(&mut harness.core, now));
        assert!(harness.core.quic[&handle].exchanges.is_empty());
        assert_eq!(harness.core.shared().memory_used(), records, "{raises_with_stop}");

        feed_client_packets(&mut client, &packets, now);
        for _ in 0..64 {
            if harness.core.shared().memory_used() == 0 {
                break;
            }
            harness.pump_quic(&mut client);
            send_held_acks(&mut harness, &mut client);
        }
        assert_eq!(harness.core.shared().memory_used(), 0, "{raises_with_stop}");
    }
}

// Catches a send window that follows the congestion window while the address of the peer is over its share, so the
// replies of the peer grow past `MIN_SERVER_SEND_WINDOW` with the memory gates of its address closed
#[test]
fn a_connection_whose_address_is_over_its_share_keeps_its_send_window_at_the_floor() {
    let mut harness = Harness::new();
    let config = build_client_quic_config(None, Arc::new(SystemClock), Arc::default()).unwrap();
    let mut client = harness.connect_quic(config);
    let handle = find_quic_handle(&harness, client.addr);
    grow_congestion_window(&mut harness, &mut client, MIN_SERVER_SEND_WINDOW);
    let window = MIN_SERVER_SEND_WINDOW as usize;
    assert!(2 * read_congestion_window(&harness, handle) as usize > window);

    let now = harness.now;
    let share = fill_share_of_address(harness.core.shared(), IpKey::from_ip(client.addr.ip()), now);
    for _ in 0..window / LARGE_IMAGE_CODE_BYTES + 2 {
        write_large_load(&mut client);
    }
    send_client_flight(&mut harness.core, &mut client, now);
    while harness.drain_jobs() {}
    let _ = drain_server_flight(&mut harness.core, now);
    let handed = calculate_handed_bytes(&harness.core.quic[&handle].exchanges);
    assert!(
        handed <= window && window - handed < RESPONSE_CHUNK_BYTES,
        "{handed} of {window}"
    );
    drop(share);
}

pub(super) fn send_client_flight(core: &mut ServerCore, client: &mut QuicClient, now: Instant) -> usize {
    let mut sent = 0;
    let mut buffer = Vec::new();
    while let Some(transmit) = client.connection.poll_transmit(now, 1, &mut buffer) {
        let datagram = BytesMut::from(&buffer[..transmit.size]);
        core.handle_datagram(now, client.addr, Some(SERVER.ip()), None, datagram);
        buffer.clear();
        sent += 1;
    }
    while let Some(event) = client.connection.poll_endpoint_events() {
        if let Some(reply) = client.endpoint.handle_event(client.handle, event) {
            client.connection.handle_event(reply);
        }
    }
    sent
}

pub(super) fn receive_client_flight(core: &mut ServerCore, client: &mut QuicClient, now: Instant) -> usize {
    let mut sent = 0;
    let mut buffer = Vec::new();
    while let Some(transmit) = client.connection.poll_transmit(now, 1, &mut buffer) {
        let datagram = BytesMut::from(&buffer[..transmit.size]);
        core.receive_datagram(now, client.addr, Some(SERVER.ip()), None, datagram);
        buffer.clear();
        sent += 1;
    }
    while let Some(event) = client.connection.poll_endpoint_events() {
        if let Some(reply) = client.endpoint.handle_event(client.handle, event) {
            client.connection.handle_event(reply);
        }
    }
    sent
}

pub(super) fn drain_server_flight(core: &mut ServerCore, now: Instant) -> Vec<(Transmit, Vec<u8>)> {
    let mut packets = Vec::new();
    let mut buffer = Vec::new();
    while let Some(transmit) = core.poll_transmit(now, 1, &mut buffer) {
        let bytes = buffer[..transmit.size].to_vec();
        packets.push((transmit, bytes));
        buffer.clear();
    }
    packets
}

pub(super) fn drain_closed_quic(harness: &mut Harness, addrs: &[SocketAddr]) {
    while harness
        .core
        .quic
        .values()
        .any(|peer| addrs.contains(&peer.connection.remote_address()))
    {
        let at = harness
            .core
            .poll_timeout()
            .expect("a closed connection keeps its drain timer");
        harness.now = harness.now.max(at);
        harness.core.handle_timeout(harness.now);
    }
}

pub(super) fn feed_client_packets(client: &mut QuicClient, packets: &[(Transmit, Vec<u8>)], now: Instant) {
    for (transmit, bytes) in packets {
        if transmit.destination != client.addr {
            continue;
        }
        let datagram = BytesMut::from(&bytes[..]);
        let event = client
            .endpoint
            .handle(now, SERVER, None, None, datagram, &mut Vec::new());
        if let Some(DatagramEvent::ConnectionEvent(_, event)) = event {
            client.connection.handle_event(event);
        }
    }
    while let Some(event) = client.connection.poll_endpoint_events() {
        if let Some(reply) = client.endpoint.handle_event(client.handle, event) {
            client.connection.handle_event(reply);
        }
    }
}

/// Sends the `HEADERS` of `request`, then its `RESET` and on `stops` its `STOP`, as one run of TLS bytes, so the
/// server reads every frame in one batch of mux events. Returns the stream and whether the connection stays open.
fn send_in_one_batch(harness: &mut Harness, client: &mut TcpClient, request: &[u8], stops: bool) -> (u32, bool) {
    let mut scratch = vec![0; TLS_MUX_SCRATCH_BYTES];
    let mut batch = Vec::new();
    let stream = client
        .link
        .mux_mut()
        .open_stream(request.to_vec(), MUX_FILE_INITIAL_CREDIT, false)
        .unwrap();
    // @INVARIANT The opening leaves the mux first, since a reset of an unsent stream drops it without a frame
    client.link.write_tls(&mut scratch, &mut batch).unwrap();
    let mux = client.link.mux_mut();
    mux.reset_send(stream, ERR_CANCELLED);
    if stops {
        mux.stop_recv(stream, ERR_CANCELLED);
    }
    client.link.write_tls(&mut scratch, &mut batch).unwrap();
    let is_open = harness.core.handle_link_bytes(client.id, &batch, harness.now).is_some();
    (stream, is_open)
}

fn connect_raw_tls(
    core: &mut ServerCore,
    addr: SocketAddr,
    clock: Arc<dyn Clock>,
    now: Instant,
) -> (LinkId, ClientConnection) {
    let id = core
        .accept_link(Some(addr), now)
        .expect("raw TLS test client admitted")
        .id;
    let config = build_client_tls_config(None, clock, Arc::default()).unwrap();
    let name = ServerName::try_from(SERVER_NAME).unwrap();
    let mut tls = ClientConnection::new(config, name).unwrap();
    loop {
        let mut to_server = Vec::new();
        while tls.wants_write() {
            tls.write_tls(&mut to_server).unwrap();
        }
        core.handle_link_bytes(id, &to_server, now);
        let mut to_client = Vec::new();
        core.poll_link_bytes(id, &mut to_client, now);
        if !to_client.is_empty() {
            tls.read_tls(&mut &to_client[..]).unwrap();
            tls.process_new_packets().unwrap();
        }
        if !tls.is_handshaking() && to_server.is_empty() && to_client.is_empty() {
            break;
        }
    }
    (id, tls)
}

fn push_raw_tls(core: &mut ServerCore, id: LinkId, tls: &mut ClientConnection, plain: &[u8], now: Instant) -> bool {
    tls.writer().write_all(plain).unwrap();
    let mut cipher = Vec::new();
    while tls.wants_write() {
        tls.write_tls(&mut cipher).unwrap();
    }
    core.handle_link_bytes(id, &cipher, now).is_some()
}

/// The mux frames the server writes to a raw TLS client, payloads skipped.
fn read_raw_frames(core: &mut ServerCore, id: LinkId, tls: &mut ClientConnection, now: Instant) -> Vec<MuxFrameHeader> {
    let mut cipher = Vec::new();
    core.poll_link_bytes(id, &mut cipher, now);
    if cipher.is_empty() {
        return Vec::new();
    }
    tls.read_tls(&mut &cipher[..]).unwrap();
    tls.process_new_packets().unwrap();
    let mut plain = Vec::new();
    let read = tls.reader().read_to_end(&mut plain);
    assert!(read.is_ok() || read.is_err_and(|error| error.kind() == ErrorKind::WouldBlock));
    let mut frames = Vec::new();
    let mut at = 0;
    while let Some(head) = plain.get(at..at + 8) {
        let frame = MuxFrameHeader::from_le_bytes(head.try_into().unwrap());
        at += 8;
        if matches!(frame.kind(), MUX_KIND_DATA | MUX_KIND_HEADERS) {
            at += frame.field() as usize;
        }
        frames.push(frame);
    }
    frames
}

fn send_one_datagram(harness: &mut Harness, client: &mut QuicClient) {
    let mut buffer = Vec::new();
    let transmit = client.connection.poll_transmit(harness.now, 1, &mut buffer).unwrap();
    let datagram = BytesMut::from(&buffer[..transmit.size]);
    buffer.clear();
    assert!(
        client.connection.poll_transmit(harness.now, 1, &mut buffer).is_none(),
        "a second datagram"
    );
    harness
        .core
        .handle_datagram(harness.now, client.addr, Some(SERVER.ip()), None, datagram);
}

fn find_quic_handle(harness: &Harness, addr: SocketAddr) -> ConnectionHandle {
    *harness
        .core
        .quic
        .iter()
        .find(|(_, peer)| peer.connection.remote_address() == addr)
        .unwrap()
        .0
}

fn calculate_handed_bytes(exchanges: &ExchangeMap<StreamId>) -> usize {
    (exchanges.values())
        .map(|exchange| exchange.handed_len - exchange.outgoing[1].len())
        .sum()
}

/// The code of the reset that ended `stream` on the client, read past any bytes that arrived before it.
fn read_reset_code(client: &mut QuicClient, stream: StreamId) -> Option<VarInt> {
    let mut recv = client.connection.recv_stream(stream);
    let mut chunks = recv.read(true).ok()?;
    let code = loop {
        match chunks.next(usize::MAX) {
            Ok(Some(_)) => {}
            Err(ReadError::Reset(code)) => break Some(code),
            Ok(None) | Err(ReadError::Blocked) => break None,
        }
    };
    let _ = chunks.finalize();
    code
}

fn try_symlink_file(target: &std::path::Path, link: &std::path::Path) -> bool {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link).unwrap();
        true
    }
    #[cfg(windows)]
    {
        match std::os::windows::fs::symlink_file(target, link) {
            Ok(()) => true,
            Err(error) => {
                assert_eq!(error.raw_os_error(), Some(1314), "{error}");
                false
            }
        }
    }
}

fn build_root_request(route: &str) -> StaticRequest {
    StaticRequest {
        slug: "".into(),
        route: route.into(),
        files: AppFiles::Folder(None),
    }
}

fn try_symlink_dir(target: &std::path::Path, link: &std::path::Path) -> bool {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link).unwrap();
        true
    }
    #[cfg(windows)]
    {
        match std::os::windows::fs::symlink_dir(target, link) {
            Ok(()) => true,
            Err(error) => {
                assert_eq!(error.raw_os_error(), Some(1314), "{error}");
                false
            }
        }
    }
}

fn write_quic_until_blocked(
    harness: &mut Harness,
    client: &mut QuicClient,
    stream: StreamId,
    bytes: &[u8],
    written: &mut usize,
) {
    loop {
        let before = *written;
        while let Ok(len) = client.connection.send_stream(stream).write(&bytes[*written..]) {
            *written += len;
            if *written == bytes.len() {
                break;
            }
        }
        harness.pump_quic(client);
        if *written == before {
            return;
        }
    }
}

/// Two PINGs carry an ACK the client holds for `max_ack_delay` and make the server acknowledge at once, since the frozen
/// clock of the harness does not run the timer of that delay.
fn send_held_acks(harness: &mut Harness, client: &mut QuicClient) {
    for _ in 0..2 {
        client.connection.ping();
        harness.pump_quic(client);
    }
}

/// Rounds of three loads read to the end grow the congestion window until twice of it passes `target`. One load at a
/// time leaves the window unfilled, and `quinn-proto` does not grow it then.
fn grow_congestion_window(harness: &mut Harness, client: &mut QuicClient, target: u64) {
    let handle = find_quic_handle(harness, client.addr);
    for round in 0.. {
        let cwnd = read_congestion_window(harness, handle);
        if 2 * cwnd > target {
            break;
        }
        assert!(round < 16, "{cwnd}");
        let streams: Vec<StreamId> = (0..3).map(|_| write_large_load(client)).collect();
        let mut replies = vec![Vec::new(); streams.len()];
        let mut is_eof = vec![false; streams.len()];
        for _ in 0..256 {
            for (index, &stream) in streams.iter().enumerate() {
                is_eof[index] = is_eof[index] || client.drain_available(stream, &mut replies[index]);
            }
            if is_eof.iter().all(|&is_done| is_done) {
                break;
            }
            harness.pump_quic(client);
            send_held_acks(harness, client);
        }
        assert!(is_eof.iter().all(|&is_done| is_done), "{is_eof:?}");
    }
}

fn read_congestion_window(harness: &Harness, handle: ConnectionHandle) -> u64 {
    harness.core.quic[&handle].connection.congestion_state().window()
}

/// Opens `/large` with a stream window of twice its length, so the client reads the whole reply.
fn write_large_load(client: &mut QuicClient) -> StreamId {
    let stream = client.write(&build_open(b"/large", 0), true);
    let window = VarInt::from_u32(2 * LARGE_IMAGE_CODE_BYTES as u32);
    client.connection.recv_stream(stream).set_window(window).unwrap();
    stream
}
