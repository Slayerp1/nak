use std::net::{Ipv6Addr, SocketAddr};
use std::time::Duration;

use nak_abi::delegation::DelegationSan;
use nak_abi::wire::{
    ERR_CANCELLED, MAX_SLUG_LEN, MAX_SQE_RECV_LEN, MUX_KIND_DATA, MUX_MAX_STREAMS, MuxFrameHeader,
    TRANSPORT_ERR_OVERSIZED,
};
use nak_pack::{build_delegation, derive_pubkey};

use super::*;
use crate::limits::{
    HANDSHAKE_TIMEOUT, HANDSHAKE_WINDOW, HEADER_TIMEOUT, MAX_OPEN_STATIC_FILES,
    REJECTION_SUMMARY_INTERVAL, RETRY_THRESHOLD,
};
use crate::startup::{SECS_PER_DAY, first_expiry_warning_secs};
use crate::static_files::{STATIC_CHUNK_SIZE, StaticOpenError};
use crate::test_support::{NOW, SERVER_KEY};

fn ipv4_client(host: u8, port: u16) -> SocketAddr {
    SocketAddr::new(IpAddr::V4(Ipv4Addr::new(198, 51, 100, host)), port)
}

fn connect_raw_tls(
    core: &mut ServerCore,
    addr: SocketAddr,
    now: Instant,
) -> (TcpId, ClientConnection) {
    let id = core
        .accept_tcp(addr, now)
        .expect("raw TLS test client admitted");
    let config = build_client_tls_config(None, Arc::new(SystemClock)).unwrap();
    let name = ServerName::try_from(SERVER_NAME).unwrap();
    let mut tls = ClientConnection::new(config, name).unwrap();
    loop {
        let mut to_server = Vec::new();
        while tls.wants_write() {
            tls.write_tls(&mut to_server).unwrap();
        }
        core.handle_tcp_bytes(id, &to_server, now);
        let mut to_client = Vec::new();
        core.poll_tcp_bytes(id, &mut to_client, now);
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

fn push_raw_tls(
    core: &mut ServerCore,
    id: TcpId,
    tls: &mut ClientConnection,
    plain: &[u8],
    now: Instant,
) -> bool {
    tls.writer().write_all(plain).unwrap();
    let mut cipher = Vec::new();
    while tls.wants_write() {
        tls.write_tls(&mut cipher).unwrap();
    }
    core.handle_tcp_bytes(id, &cipher, now)
}

fn send_client_flight(core: &mut ServerCore, client: &mut QuicClient, now: Instant) -> usize {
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

fn drain_server_flight(core: &mut ServerCore, now: Instant) -> Vec<(Transmit, Vec<u8>)> {
    let mut packets = Vec::new();
    let mut buffer = Vec::new();
    while let Some(transmit) = core.poll_transmit(now, 1, &mut buffer) {
        let bytes = buffer[..transmit.size].to_vec();
        packets.push((transmit, bytes));
        buffer.clear();
    }
    packets
}

fn feed_client_packets(client: &mut QuicClient, packets: &[(Transmit, Vec<u8>)], now: Instant) {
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

#[test]
fn cross_endpoint_zero_rtt_ticket_replay_is_rejected_on_the_second_core() {
    let mut harness = Harness::new();
    let mut second_core = ServerCore::new(harness.catalog.clone(), &harness.configs);
    let config = build_client_quic_config(None, Arc::new(SystemClock)).unwrap();

    // Warm one single-use session ticket on the first ServerCore
    let mut warm = harness.connect_quic(config.clone());
    let list = build_request(WIRE_OP_LIST_APPS, b"", b"", b"", 0);
    assert!(matches!(
        harness.ask_quic(&mut warm, &list),
        Reply::Bytes(_)
    ));

    let mut first = harness.start_quic_at(config, ipv4_client(1, 51_000));
    assert!(first.connection.has_0rtt());
    let early_stream = first.write(&list, true);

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
fn unread_128_stream_request_stall_stays_within_512_kb_while_honest_clients_succeed() {
    // QUIC 128-stream stall
    let mut harness = Harness::new();
    let config = build_client_quic_config(None, Arc::new(SystemClock)).unwrap();
    let mut attacker = harness.connect_quic_at(config.clone(), ipv4_client(10, 52_000));
    let header = build_request(WIRE_OP_ACTION, b"", b"/upload", b"", 64 * 1024);
    let body_chunk = vec![b'a'; 8 * 1024];
    let mut total_quic_sent = 0usize;
    let mut opened = 0usize;
    while let Some(stream) = attacker.connection.streams().open(Dir::Bi) {
        opened += 1;
        let mut send = attacker.connection.send_stream(stream);
        if let Ok(n) = send.write(&header) {
            total_quic_sent += n;
        }
        if let Ok(n) = send.write(&body_chunk) {
            total_quic_sent += n;
        }
    }
    harness.pump_quic(&mut attacker);
    assert_eq!(opened, MUX_MAX_STREAMS);
    assert!(total_quic_sent <= MUX_INITIAL_REQ_CONN_CREDIT as usize);
    assert!(attacker.connection.streams().open(Dir::Bi).is_none());

    let mut honest_quic = harness.connect_quic_at(config, ipv4_client(11, 52_001));
    assert_eq!(
        harness.ask_quic(&mut honest_quic, &build_open(b"/", 0)),
        Reply::Bytes(build_flight1(FLIGHT1_NAK_FOLLOWS, "", &harness.index))
    );

    // TCP 128-stream stall
    let mut attacker_tcp = harness.connect_tcp_at(ipv4_client(12, 52_002)).unwrap();
    let mut opened_tcp = 0usize;
    while attacker_tcp
        .link
        .mux_mut()
        .open_stream(header.clone(), MUX_FILE_INITIAL_CREDIT, false)
        .is_some()
    {
        let id = opened_tcp as u32 + 1;
        attacker_tcp
            .link
            .mux_mut()
            .send_data(id, Bytes::from(body_chunk.clone()), false);
        opened_tcp += 1;
    }
    harness.pump_tcp(&mut attacker_tcp);
    assert_eq!(opened_tcp, MUX_MAX_STREAMS);

    let mut honest_tcp = harness.connect_tcp_at(ipv4_client(13, 52_003)).unwrap();
    let stream = honest_tcp
        .link
        .mux_mut()
        .open_stream(build_open(b"/", 0), MUX_FILE_INITIAL_CREDIT, true)
        .unwrap();
    assert_eq!(
        harness.read_tcp_reply(&mut honest_tcp, stream),
        Reply::Bytes(build_flight1(FLIGHT1_NAK_FOLLOWS, "", &harness.index))
    );

    // 128-stream 8,271-byte incomplete-header stall on QUIC and TCP
    let max_meta = build_meta(b"k", &vec![b'v'; MAX_SQE_META_LEN - 5]);
    let full_max_head = build_request(
        WIRE_OP_QUERY,
        &[b's'; MAX_SLUG_LEN],
        &[b'/'; MAX_ROUTE_LEN],
        &max_meta,
        0,
    );
    assert_eq!(full_max_head.len(), MAX_REQUEST_HEADERS_BYTES as usize);
    let partial_head = &full_max_head[..full_max_head.len() - 1];

    let mut head_harness = Harness::new();
    let head_cfg = build_client_quic_config(None, Arc::new(SystemClock)).unwrap();
    let mut quic_partial = head_harness.connect_quic_at(head_cfg.clone(), ipv4_client(14, 52_010));
    let mut quic_partial_sent = 0usize;
    while let Some(stream) = quic_partial.connection.streams().open(Dir::Bi) {
        if let Ok(n) = quic_partial
            .connection
            .send_stream(stream)
            .write(partial_head)
        {
            quic_partial_sent += n;
        }
    }
    send_client_flight(&mut head_harness.core, &mut quic_partial, head_harness.now);
    assert!(quic_partial_sent <= MUX_INITIAL_REQ_CONN_CREDIT as usize);
    assert!(head_harness.core.shared().memory_used() <= MUX_INITIAL_REQ_CONN_CREDIT as usize);

    let mut honest_after_partial = head_harness.connect_quic_at(head_cfg, ipv4_client(15, 52_011));
    assert!(matches!(
        head_harness.ask_quic(&mut honest_after_partial, &build_open(b"/", 0)),
        Reply::Bytes(_)
    ));

    let mut tcp_head_harness = Harness::new();
    let mut tcp_partial = tcp_head_harness
        .connect_tcp_at(ipv4_client(16, 52_012))
        .unwrap();
    while tcp_partial
        .link
        .mux_mut()
        .open_stream(partial_head.to_vec(), MUX_FILE_INITIAL_CREDIT, false)
        .is_some()
    {}
    tcp_head_harness.pump_tcp(&mut tcp_partial);
    // Unparsed TCP headers stay unconsumed against the 512 KiB connection window across RTTs
    assert!(tcp_head_harness.core.shared().memory_used() <= MUX_INITIAL_REQ_CONN_CREDIT as usize);

    let mut honest_tcp_after = tcp_head_harness
        .connect_tcp_at(ipv4_client(17, 52_013))
        .unwrap();
    let ok_stream = honest_tcp_after
        .link
        .mux_mut()
        .open_stream(build_open(b"/", 0), MUX_FILE_INITIAL_CREDIT, true)
        .unwrap();
    assert!(matches!(
        tcp_head_harness.read_tcp_reply(&mut honest_tcp_after, ok_stream),
        Reply::Bytes(_)
    ));
}

#[test]
fn global_memory_cap_pauses_admissions_and_inbound_reads_and_recovers_without_deadlock() {
    let small_limits = ServerLimits {
        max_memory_bytes: 32 * 1024,
        ..ServerLimits::default()
    };

    // QUIC pause and recovery
    let mut harness = Harness::with_limits(small_limits);
    let clock = Arc::new(SystemClock);
    let config = build_client_quic_config(None, clock.clone()).unwrap();
    let validated_config = build_client_quic_config(None, clock).unwrap();

    // Warm a NEW_TOKEN on validated_config and verify sub-window responses stay accounted until ACKed
    let mut token_warm = harness.connect_quic_at(validated_config.clone(), ipv4_client(19, 52_999));
    let small_stream = token_warm.write(&build_open(b"/hello", 0), true);
    send_client_flight(&mut harness.core, &mut token_warm, harness.now);
    let small_packets = drain_server_flight(&mut harness.core, harness.now);
    assert!(harness.core.shared().memory_used() > 0);
    feed_client_packets(&mut token_warm, &small_packets, harness.now);
    let _ = token_warm.read(small_stream);
    harness.now += Duration::from_millis(30);
    token_warm.connection.handle_timeout(harness.now);
    harness.pump_quic(&mut token_warm);
    assert_eq!(harness.core.shared().memory_used(), 0);

    let mut slow_client = harness.connect_quic_at(config.clone(), ipv4_client(20, 53_000));
    let mut waiting_client = harness.connect_quic_at(config.clone(), ipv4_client(21, 53_001));
    assert_eq!(harness.core.shared().memory_used(), 0);

    // Slow client requests /large (1.1 MB) without reading, pinning unacknowledged bytes past the 32 KB cap
    let large_stream = slow_client.write(&build_open(b"/large", 0), true);
    harness.pump_quic(&mut slow_client);
    assert!(harness.core.shared().is_over_memory_cap());

    // While over cap, unvalidated Initial is ignored (0 B), validated NEW_TOKEN is refused, and TCP returns None
    let mut unvalidated = harness.start_quic_at(config.clone(), ipv4_client(22, 53_002));
    send_client_flight(&mut harness.core, &mut unvalidated, harness.now);
    assert!(drain_server_flight(&mut harness.core, harness.now).is_empty());

    let mut validated_over_cap = harness.start_quic_at(validated_config, ipv4_client(19, 53_005));
    send_client_flight(&mut harness.core, &mut validated_over_cap, harness.now);
    let refused_packets = drain_server_flight(&mut harness.core, harness.now);
    assert_eq!(refused_packets.len(), 1);
    assert_ne!(refused_packets[0].1[0] & 0xF0, 0xF0);
    feed_client_packets(&mut validated_over_cap, &refused_packets, harness.now);
    assert!(matches!(
        validated_over_cap.connection.poll(),
        Some(Event::ConnectionLost { .. })
    ));

    assert!(
        harness
            .core
            .accept_tcp(ipv4_client(23, 53_003), harness.now)
            .is_none()
    );

    // Already-open waiting_client sends LIST_APPS, whose stream read pauses without answering yet
    let paused_stream =
        waiting_client.write(&build_request(WIRE_OP_LIST_APPS, b"", b"", b"", 0), true);
    harness.pump_quic(&mut waiting_client);
    let mut paused_recv = waiting_client.connection.recv_stream(paused_stream);
    let mut paused_chunks = paused_recv.read(true).unwrap();
    assert!(matches!(paused_chunks.next(1), Err(ReadError::Blocked)));
    let _ = paused_chunks.finalize();

    // Outbound writes and ACKs drain unhindered on slow_client, freeing memory and waking waiting_client
    let mut drained = Vec::new();
    let mut is_eof = false;
    for _ in 0..64 {
        is_eof = slow_client.drain_available(large_stream, &mut drained);
        harness.pump_quic_clients(&mut [&mut slow_client, &mut waiting_client]);
        if is_eof {
            break;
        }
    }
    assert!(is_eof);
    assert!(!harness.core.shared().is_over_memory_cap());
    assert!(drained.len() > LARGE_IMAGE_CODE_LEN);

    let Reply::Bytes(listed) = waiting_client.read(paused_stream) else {
        panic!("paused QUIC stream recovers once memory drops below cap");
    };
    assert_eq!(&listed[RESPONSE_SIZE..], &harness.catalog.body()[..]);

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

    // TCP pause and recovery via STOP
    let mut tcp_harness = Harness::with_limits(small_limits);
    let mut slow_tcp = tcp_harness.connect_tcp_at(ipv4_client(25, 53_010)).unwrap();
    let mut waiting_tcp = tcp_harness.connect_tcp_at(ipv4_client(26, 53_011)).unwrap();

    // Slow TCP client opens /large with 0 initial credit so 128 KB queues inside TcpMux (>= 32 KB cap)
    let stalled_stream = slow_tcp
        .link
        .mux_mut()
        .open_stream(build_open(b"/large", 0), 0, true)
        .unwrap();
    tcp_harness.pump_tcp(&mut slow_tcp);
    assert!(tcp_harness.core.shared().is_over_memory_cap());
    assert!(
        tcp_harness
            .core
            .accept_tcp(ipv4_client(27, 53_012), tcp_harness.now)
            .is_none()
    );

    // Waiting TCP client exhausts its 512 KB request credit plus 1 waiter stream while server credit is paused
    let path = [b"/".as_slice(), &[b'p'; MAX_ROUTE_LEN - 1]].concat();
    let meta = build_meta(b"k", &vec![b'v'; MAX_SQE_META_LEN - 5]);
    let big_req = build_request(WIRE_OP_QUERY, b"", &path, &meta, 0);
    let count = MUX_INITIAL_REQ_CONN_CREDIT as usize / big_req.len() + 1;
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

    // Sending STOP on slow_tcp frees queued response bytes immediately, unpauses credit, and finishes last_stream
    slow_tcp
        .link
        .mux_mut()
        .stop_recv(stalled_stream, ERR_CANCELLED);
    tcp_harness.pump_tcp(&mut slow_tcp);
    assert!(!tcp_harness.core.shared().is_over_memory_cap());

    let resumed_events = tcp_harness.pump_tcp(&mut waiting_tcp);
    assert!(
        resumed_events
            .iter()
            .any(|event| matches!(event, MuxEvent::Fin { stream_id } if *stream_id == last_stream))
    );
    assert!(
        tcp_harness
            .connect_tcp_at(ipv4_client(28, 53_013))
            .is_some()
    );
}

#[test]
fn quic_retry_activates_strictly_above_128_half_open_and_validated_tokens_bypass_retry() {
    let mut harness = Harness::with_limits(ServerLimits {
        max_connections_per_ip: 2,
        ..ServerLimits::default()
    });
    let clock = Arc::new(SystemClock);

    // Warm one NEW_TOKEN on a distinct IP before opening 128 half-open handshakes, then advance past drain
    let token_config = build_client_quic_config(None, clock.clone()).unwrap();
    let mut warm = harness.connect_quic_at(token_config.clone(), ipv4_client(250, 54_999));
    warm.connection
        .close(harness.now, VarInt::from_u32(0), Bytes::new());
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
    let cold_config = build_client_quic_config(None, clock).unwrap();
    let mut half_open = Vec::with_capacity(RETRY_THRESHOLD);
    for index in 0..RETRY_THRESHOLD {
        let addr = SocketAddr::new(
            IpAddr::V4(Ipv4Addr::new(
                10,
                20,
                (index / 200) as u8,
                (index % 200 + 1) as u8,
            )),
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
    let mut spoofed_to_victim = harness.start_quic_at(
        cold_config.clone(),
        SocketAddr::new(saturated_victim, 54_802),
    );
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

    // A client carrying the validated NEW_TOKEN bypasses Retry even while 128 handshakes remain half-open
    let mut token_client = harness.start_quic_at(token_config, ipv4_client(250, 54_998));
    send_client_flight(&mut harness.core, &mut token_client, harness.now);
    let token_replies = drain_server_flight(&mut harness.core, harness.now);
    assert!(!token_replies.is_empty());
    assert_ne!(token_replies[0].1[0] & 0xF0, 0xF0);
    feed_client_packets(&mut token_client, &token_replies, harness.now);
    harness.pump_quic(&mut token_client);
    assert!(!token_client.connection.is_handshaking());
}

#[test]
fn per_ip_caps_count_validated_peers_only_with_canonical_v4_and_v6_slash64_buckets() {
    let limits = ServerLimits {
        max_connections_per_ip: 2,
        max_handshakes_per_ip: 3,
        ..ServerLimits::default()
    };
    let mut harness = Harness::with_limits(limits);
    let victim = IpAddr::V4(Ipv4Addr::new(198, 51, 100, 77));

    // 16 spoofed unvalidated QUIC Initials claiming victim IP leave victim's per-IP quota untouched
    for port in 55_000..55_016 {
        let cfg = build_client_quic_config(None, Arc::new(SystemClock)).unwrap();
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

    // Dual-stack IPv4-mapped IPv6 buckets with 198.51.100.77 (/32), leaving the zero /64 prefix free
    let mapped_v6 = IpAddr::V6(Ipv4Addr::new(198, 51, 100, 77).to_ipv6_mapped());
    assert!(
        harness
            .core
            .accept_tcp(SocketAddr::new(mapped_v6, 55_102), harness.now)
            .is_none()
    );
    let loopback_slash64 = IpAddr::V6(Ipv6Addr::new(0, 0, 0, 0, 0, 0, 0, 2));
    assert!(
        harness
            .connect_tcp_at(SocketAddr::new(loopback_slash64, 55_103))
            .is_some()
    );

    // Unvalidated QUIC Initial from already-saturated victim IP gets Ignore (0 response bytes)
    let cfg = build_client_quic_config(None, Arc::new(SystemClock)).unwrap();
    let mut over_cap_unvalidated = harness.start_quic_at(cfg, SocketAddr::new(victim, 55_104));
    send_client_flight(&mut harness.core, &mut over_cap_unvalidated, harness.now);
    assert!(drain_server_flight(&mut harness.core, harness.now).is_empty());

    // Closing one victim connection frees 1 connection slot for handshake #3, then handshake #4 hits 3/10s rate cap
    harness.core.handle_tcp_eof(first_victim.id, harness.now);
    let third_victim = harness
        .connect_tcp_at(SocketAddr::new(victim, 55_105))
        .expect("third handshake within 10s succeeds");
    harness.core.handle_tcp_eof(third_victim.id, harness.now);
    assert!(
        harness
            .core
            .accept_tcp(SocketAddr::new(victim, 55_106), harness.now)
            .is_none()
    );

    // Advancing past the 10s handshake window replenishes victim's handshake rate budget
    harness.now += HANDSHAKE_WINDOW;
    assert!(
        harness
            .connect_tcp_at(SocketAddr::new(victim, 55_107))
            .is_some()
    );

    // IPv6 /64 prefix bucketing groups addresses in one /64 subnet while keeping adjacent /64 subnets separate
    let v6_a = IpAddr::V6("2001:db8:1:2::1".parse().unwrap());
    let v6_b = IpAddr::V6("2001:db8:1:2::ffff".parse().unwrap());
    let v6_c = IpAddr::V6("2001:db8:1:2::42".parse().unwrap());
    let v6_other = IpAddr::V6("2001:db8:1:3::1".parse().unwrap());
    assert!(
        harness
            .connect_tcp_at(SocketAddr::new(v6_a, 55_200))
            .is_some()
    );
    assert!(
        harness
            .connect_tcp_at(SocketAddr::new(v6_b, 55_201))
            .is_some()
    );
    assert!(
        harness
            .core
            .accept_tcp(SocketAddr::new(v6_c, 55_202), harness.now)
            .is_none()
    );
    assert!(
        harness
            .connect_tcp_at(SocketAddr::new(v6_other, 55_203))
            .is_some()
    );

    // Three concurrent cold QUIC handshakes from one IP complete two and close the third at Event Connected
    let cold_ip = IpAddr::V4(Ipv4Addr::new(198, 51, 100, 99));
    let q_cfg = build_client_quic_config(None, Arc::new(SystemClock)).unwrap();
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
    let ok_count = outcomes
        .iter()
        .filter(|reply| matches!(reply, Reply::Bytes(_)))
        .count();
    let closed_count = outcomes
        .iter()
        .filter(|reply| matches!(reply, Reply::Closed))
        .count();
    assert_eq!((ok_count, closed_count), (2, 1));
}

#[test]
fn handshake_5s_and_slowloris_10s_header_timeouts_close_stalled_quic_and_tcp_connections() {
    let mut harness = Harness::new();
    let t0 = harness.now;

    // 5s QUIC handshake timeout (cold Initial without client Handshake Finished)
    let cfg = build_client_quic_config(None, Arc::new(SystemClock)).unwrap();
    let mut half_quic = harness.start_quic_at(cfg.clone(), ipv4_client(30, 56_000));
    send_client_flight(&mut harness.core, &mut half_quic, t0);
    let _ = drain_server_flight(&mut harness.core, t0);
    let quic_handle = *harness.core.quic.keys().next().unwrap();

    // 5s TCP handshake timeout (accepted TCP socket without TLS ClientHello)
    let half_tcp = harness
        .core
        .accept_tcp(ipv4_client(31, 56_001), t0)
        .unwrap();

    harness
        .core
        .handle_timeout(t0 + Duration::from_millis(4_900));
    assert!(!harness.core.quic[&quic_handle].connection.is_closed());
    assert!(harness.core.tcp.contains_key(&half_tcp));

    harness.core.handle_timeout(t0 + HANDSHAKE_TIMEOUT);
    assert!(harness.core.quic[&quic_handle].connection.is_closed());
    assert!(!harness.core.tcp.contains_key(&half_tcp));
    assert_eq!(harness.core.poll_ready_tcp(), Some(half_tcp));

    // 10s QUIC Slowloris stream header timeout (1 byte dripped every 4s does not extend header_deadline)
    let mut slow_harness = Harness::new();
    let start = slow_harness.now;
    let mut slow_quic = slow_harness.connect_quic_at(cfg, ipv4_client(32, 56_010));
    let full_open = build_open(b"/hello", 0);
    let stream = slow_quic.connection.streams().open(Dir::Bi).unwrap();
    slow_quic
        .connection
        .send_stream(stream)
        .write(&full_open[..1])
        .unwrap();
    slow_harness.pump_quic(&mut slow_quic);

    for step_secs in [4u64, 8] {
        slow_harness.now = start + Duration::from_secs(step_secs);
        let idx = step_secs as usize / 4;
        slow_quic
            .connection
            .send_stream(stream)
            .write(&full_open[idx..idx + 1])
            .unwrap();
        slow_harness.pump_quic(&mut slow_quic);
        slow_harness.core.handle_timeout(slow_harness.now);
        assert!(
            !slow_harness.core.quic[&slow_quic.handle]
                .connection
                .is_closed()
        );
    }

    slow_harness.now = start + HEADER_TIMEOUT;
    slow_harness.core.handle_timeout(slow_harness.now);
    assert!(
        slow_harness.core.quic[&slow_quic.handle]
            .connection
            .is_closed()
    );

    // 10s TCP Slowloris timeout on partial Exchange header, partial MuxFrameHeader, and raw TLS 0x17 record
    let mut slow_tcp_exchange = slow_harness
        .connect_tcp_at(ipv4_client(33, 56_011))
        .unwrap();
    let tcp_start = slow_harness.now;
    let (slow_frame_id, mut slow_frame_tls) =
        connect_raw_tls(&mut slow_harness.core, ipv4_client(34, 56_012), tcp_start);
    let (slow_record_id, _slow_record_tls) =
        connect_raw_tls(&mut slow_harness.core, ipv4_client(35, 56_013), tcp_start);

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
        .handle_tcp_bytes(slow_record_id, &raw_tls_record[..1], tcp_start);

    for step_secs in [4u64, 8] {
        let tick = tcp_start + Duration::from_secs(step_secs);
        slow_harness.now = tick;
        let idx = step_secs as usize / 4;
        slow_tcp_exchange.link.mux_mut().send_data(
            mux_stream,
            Bytes::copy_from_slice(&full_open[idx..idx + 1]),
            false,
        );
        slow_harness.pump_tcp(&mut slow_tcp_exchange);

        push_raw_tls(
            &mut slow_harness.core,
            slow_frame_id,
            &mut slow_frame_tls,
            &raw_mux_header[idx..idx + 1],
            tick,
        );
        slow_harness
            .core
            .handle_tcp_bytes(slow_record_id, &raw_tls_record[idx..idx + 1], tick);

        slow_harness.core.handle_timeout(tick);
        assert!(slow_harness.core.tcp.contains_key(&slow_tcp_exchange.id));
        assert!(slow_harness.core.tcp.contains_key(&slow_frame_id));
        assert!(slow_harness.core.tcp.contains_key(&slow_record_id));
    }

    slow_harness.core.handle_timeout(tcp_start + HEADER_TIMEOUT);
    assert!(!slow_harness.core.tcp.contains_key(&slow_tcp_exchange.id));
    assert!(!slow_harness.core.tcp.contains_key(&slow_frame_id));
    assert!(!slow_harness.core.tcp.contains_key(&slow_record_id));
}

#[test]
fn mux_protocol_error_rejection_summary_60s_cadence_and_daily_delegation_warning() {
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
    };
    let site = Site::prepare(&options, NOW).unwrap();
    assert!(site.notices().is_empty());
    let configs = ServerConfigs::build(&site, Arc::new(SystemClock)).unwrap();
    let mut core = ServerCore::new(site.catalog.clone(), &configs);
    let t0 = Instant::now();

    // Quiet interval emits zero log lines
    assert!(
        core.shared()
            .run_housekeeping(t0 + REJECTION_SUMMARY_INTERVAL, NOW + 60)
            .is_empty()
    );

    // Admit 1 TCP connection, reject a 2nd on max_connections, then send an invalid stream_id = 0 DATA mux frame
    let (id, mut raw_tls) = connect_raw_tls(&mut core, CLIENT, t0);
    assert!(core.accept_tcp(ipv4_client(40, 57_000), t0).is_none());

    let mut invalid_mux = MuxFrameHeader::new(0, MUX_KIND_DATA, 1)
        .unwrap()
        .to_le_bytes()
        .to_vec();
    invalid_mux.push(0xAA);
    assert!(!push_raw_tls(&mut core, id, &mut raw_tls, &invalid_mux, t0));
    let mut close_out = Vec::new();
    assert_eq!(
        core.poll_tcp_bytes(id, &mut close_out, t0),
        TcpState::Closed
    );
    assert_eq!(core.shared().active_connections(), 0);

    // Before 60s elapses, rejection summary stays buffered
    assert!(
        core.shared()
            .run_housekeeping(t0 + Duration::from_secs(59), NOW + 59)
            .is_empty()
    );

    // At +60s, one aggregated summary line flushes grouped by reason, and the following quiet 60s stays silent
    let lines = core
        .shared()
        .run_housekeeping(t0 + REJECTION_SUMMARY_INTERVAL, NOW + 60);
    assert_eq!(lines.len(), 1);
    assert!(
        lines[0].contains("rejected 2 connections in last 60s"),
        "{lines:?}"
    );
    assert!(lines[0].contains("max_connections=1"), "{lines:?}");
    assert!(lines[0].contains("protocol_error=1"), "{lines:?}");
    assert!(
        core.shared()
            .run_housekeeping(t0 + 2 * REJECTION_SUMMARY_INTERVAL, NOW + 120)
            .is_empty()
    );

    // Daily delegation expiry warning fires upon entering the 14-day window, repeats every 24h, and handles post-expiry
    let warn_start = first_expiry_warning_secs(not_after);
    let t_warn = t0 + Duration::from_secs(300);
    assert!(
        core.shared()
            .run_housekeeping(t_warn, warn_start - 1)
            .is_empty()
    );

    let day_1 = core.shared().run_housekeeping(t_warn, warn_start);
    assert_eq!(day_1.len(), 1);
    assert!(day_1[0].contains("in 13 days"), "{day_1:?}");

    assert!(
        core.shared()
            .run_housekeeping(t_warn, warn_start + SECS_PER_DAY - 1)
            .is_empty()
    );
    let day_2 = core
        .shared()
        .run_housekeeping(t_warn, warn_start + SECS_PER_DAY);
    assert_eq!(day_2.len(), 1);
    assert!(day_2[0].contains("in 12 days"), "{day_2:?}");

    let post_expiry = core.shared().run_housekeeping(t_warn, not_after + 10);
    assert_eq!(post_expiry.len(), 1);
    assert!(
        post_expiry[0].contains("delegation expired at"),
        "{post_expiry:?}"
    );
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

#[test]
fn static_dir_four_layer_path_and_key_hardening_rejects_traversal_devices_symlinks_keys_and_oversized_files()
 {
    let dir = TempDir::create("static-hardening");
    let outside = TempDir::create("static-outside");
    outside.write("secret.txt", b"outside-root");

    let index = build_image(&PUBLISHER_KEY, None);
    dir.write("index.nak", &index);
    dir.write("index.sym", &build_symbols(&index));
    dir.write("hello.nak", &build_image(&PUBLISHER_KEY, None));
    dir.write("escaped_slug.nak", &build_image(&PUBLISHER_KEY, None));
    dir.write("dot_slug.nak", &build_image(&PUBLISHER_KEY, None));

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
    dir.write("äöü.KEY", b"utf8-key");

    // Configure publisher seed inside <dir> under a plain .bin name to verify canonical key-path exclusion
    let seed_in_dir = dir.write("seed.bin", &PUBLISHER_KEY);

    let boundary_path = dir.path().join("boundary_16m.bin");
    std::fs::File::create(&boundary_path)
        .unwrap()
        .set_len(u64::from(MAX_SQE_RECV_LEN))
        .unwrap();
    let oversized_path = dir.path().join("oversized.bin");
    std::fs::File::create(&oversized_path)
        .unwrap()
        .set_len(u64::from(MAX_SQE_RECV_LEN) + 1)
        .unwrap();

    let options = ServeOptions {
        target: dir.path().to_owned(),
        binds: vec![SERVER.ip()],
        port: Some(SERVER.port()),
        keys: KeyFiles::Publisher(seed_in_dir.clone()),
        limits: ServerLimits::default(),
    };
    let keys_unused = TempDir::create("static-hardening-unused");
    let mut harness = Harness::from_options(dir, keys_unused, &options, index);

    // Direct 16 MiB exact boundary succeeds
    let guard_ok = harness.core.shared().try_acquire_file().unwrap();
    let exact = harness
        .configs
        .static_dir
        .open_and_read_first("", "/boundary_16m.bin", guard_ok)
        .unwrap();
    assert_eq!(exact.total_len, MAX_SQE_RECV_LEN);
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
        "/äöü.KEY",
        "/seed.bin",
    ];
    let not_found = Reply::Bytes(build_gateway_error(TRANSPORT_ERR_NOT_FOUND));
    let mut quic_client = harness.connect_quic_at(
        build_client_quic_config(None, Arc::new(SystemClock)).unwrap(),
        ipv4_client(50, 57_500),
    );
    let mut tcp_client = harness.connect_tcp_at(ipv4_client(51, 57_501)).unwrap();
    for route in rejected_routes {
        let req = build_request(WIRE_OP_QUERY, b"", route.as_bytes(), b"", 0);
        assert_eq!(
            harness.ask_quic(&mut quic_client, &req),
            not_found,
            "Quic {route:?}"
        );
        let sid = tcp_client
            .link
            .mux_mut()
            .open_stream(req, MUX_FILE_INITIAL_CREDIT, true)
            .unwrap();
        assert_eq!(
            harness.read_tcp_reply(&mut tcp_client, sid),
            not_found,
            "Tcp {route:?}"
        );
    }
    let over_req = build_request(WIRE_OP_QUERY, b"", b"/oversized.bin", b"", 0);
    assert_eq!(
        harness.ask_quic(&mut quic_client, &over_req),
        Reply::Bytes(build_gateway_error(TRANSPORT_ERR_OVERSIZED))
    );
    let over_sid = tcp_client
        .link
        .mux_mut()
        .open_stream(over_req, MUX_FILE_INITIAL_CREDIT, true)
        .unwrap();
    assert_eq!(
        harness.read_tcp_reply(&mut tcp_client, over_sid),
        Reply::Bytes(build_gateway_error(TRANSPORT_ERR_OVERSIZED))
    );
    let pub_req = build_request(WIRE_OP_QUERY, b"", b"/public.txt", b"", 0);
    assert_eq!(
        harness.ask_quic(&mut quic_client, &pub_req),
        Reply::Bytes(build_unary_ok(b"public-ok"))
    );
    let pub_sid = tcp_client
        .link
        .mux_mut()
        .open_stream(pub_req, MUX_FILE_INITIAL_CREDIT, true)
        .unwrap();
    assert_eq!(
        harness.read_tcp_reply(&mut tcp_client, pub_sid),
        Reply::Bytes(build_unary_ok(b"public-ok"))
    );

    // Symlink escapes, symlink to dotfile or key, unlinked symlinked --key, and slug-root symlinks
    if try_symlink_file(
        &outside.path().join("secret.txt"),
        &harness.dir.path().join("escape_link.txt"),
    ) {
        assert!(try_symlink_file(
            &harness.dir.path().join(".env"),
            &harness.dir.path().join("dot_link.txt"),
        ));
        assert!(try_symlink_file(
            &seed_in_dir,
            &harness.dir.path().join("key_link.bin")
        ));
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
        };
        let symlink_key_site = Site::prepare(&symlink_key_opts, NOW).unwrap();
        std::fs::remove_file(&key_symlink).unwrap();
        let unlinked_guard = harness.core.shared().try_acquire_file().unwrap();
        assert_eq!(
            symlink_key_site
                .static_dir
                .open_and_read_first("", "/seed.bin", unlinked_guard)
                .err(),
            Some(StaticOpenError::NotFound)
        );
    } else {
        let missing_guard = harness.core.shared().try_acquire_file().unwrap();
        assert_eq!(
            harness
                .configs
                .static_dir
                .open_and_read_first("", "/seed.bin", missing_guard)
                .err(),
            Some(StaticOpenError::NotFound)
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

    // Production StaticDir excludes --server-key while keeping --delegation public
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
    };
    let prod_site = Site::prepare(&prod_opts, NOW).unwrap();
    let prod_guard = harness.core.shared().try_acquire_file().unwrap();
    assert!(
        prod_site
            .static_dir
            .open_and_read_first("", "/delegation.der", prod_guard)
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

        // Hard link to --server-key inside prod_dir is blocked by startup and live (dev, ino) checks
        let server_hard = prod_dir.path().join("server_hard.bin");
        if std::fs::hard_link(&server_seed, &server_hard).is_ok() {
            let g = harness.core.shared().try_acquire_file().unwrap();
            assert_eq!(
                prod_site
                    .static_dir
                    .open_and_read_first("", "/server_hard.bin", g)
                    .err(),
                Some(StaticOpenError::NotFound)
            );
        }

        // Named pipe FIFO returns NotFound immediately without blocking
        let fifo_path = harness.dir.path().join("pipe.fifo");
        let status = std::process::Command::new("mkfifo")
            .arg(&fifo_path)
            .status()
            .unwrap();
        assert!(status.success());
        assert_eq!(
            harness.ask(
                Transport::Tcp,
                &build_request(WIRE_OP_QUERY, b"", b"/pipe.fifo", b"", 0),
            ),
            not_found
        );
    }

    // Concurrent mid-stream truncation after ResponseHeader resets the stream without leaking open_files
    let trunc_path = harness.dir.path().join("trunc.bin");
    std::fs::write(&trunc_path, vec![0x5Au8; 2 * STATIC_CHUNK_SIZE]).unwrap();
    let mut tcp = harness.connect_tcp_at(ipv4_client(60, 58_000)).unwrap();
    let trunc_stream = tcp
        .link
        .mux_mut()
        .open_stream(
            build_request(WIRE_OP_QUERY, b"", b"/trunc.bin", b"", 0),
            0,
            true,
        )
        .unwrap();
    harness.pump_tcp(&mut tcp);
    assert_eq!(harness.core.shared().open_files(), 1);

    std::fs::OpenOptions::new()
        .write(true)
        .open(&trunc_path)
        .unwrap()
        .set_len((STATIC_CHUNK_SIZE / 2) as u64)
        .unwrap();
    tcp.link
        .mux_mut()
        .grant_credit(trunc_stream, MUX_FILE_INITIAL_CREDIT);
    let mut saw_reset = false;
    for _ in 0..4 {
        for event in harness.pump_tcp(&mut tcp) {
            if let MuxEvent::Data { stream_id, payload } = &event
                && *stream_id == trunc_stream
            {
                tcp.link.mux_mut().on_bytes_consumed(
                    trunc_stream,
                    payload.len() as u32,
                    MUX_FILE_INITIAL_CREDIT,
                    false,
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

#[test]
fn slow_reader_128_stream_static_query_stall_respects_memory_and_1024_open_file_caps_while_honest_clients_succeed()
 {
    let mut harness = Harness::new();
    let multi_chunk = vec![0xA5u8; 10 * STATIC_CHUNK_SIZE];
    harness.dir.write("big.bin", &multi_chunk);
    harness.dir.write("small.txt", b"small-ok");
    let query_big = build_request(WIRE_OP_QUERY, b"", b"/big.bin", b"", 0);
    let query_small = build_request(WIRE_OP_QUERY, b"", b"/small.txt", b"", 0);

    // QUIC 128-stream slow-reader stall
    let config = build_client_quic_config(None, Arc::new(SystemClock)).unwrap();
    let mut quic_slow = harness.connect_quic_at(config.clone(), ipv4_client(70, 58_100));
    let mut quic_opened = 0usize;
    while let Some(stream) = quic_slow.connection.streams().open(Dir::Bi) {
        quic_slow
            .connection
            .send_stream(stream)
            .write(&query_big)
            .unwrap();
        quic_slow.connection.send_stream(stream).finish().unwrap();
        quic_opened += 1;
    }
    harness.pump_quic(&mut quic_slow);
    assert_eq!(quic_opened, MUX_MAX_STREAMS);
    assert_eq!(harness.core.shared().open_files(), MUX_MAX_STREAMS);

    let mut honest_quic = harness.connect_quic_at(config, ipv4_client(71, 58_101));
    assert!(matches!(
        harness.ask_quic(&mut honest_quic, &build_open(b"/", 0)),
        Reply::Bytes(_)
    ));
    assert_eq!(
        harness.ask_quic(&mut honest_quic, &query_small),
        Reply::Bytes(build_unary_ok(b"small-ok"))
    );
    quic_slow
        .connection
        .close(harness.now, VarInt::from_u32(0), Bytes::new());
    harness.pump_quic(&mut quic_slow);
    harness.now += IDLE_TIMEOUT + Duration::from_secs(20);
    harness.core.handle_timeout(harness.now);
    harness.now += Duration::from_secs(10);
    harness.core.handle_timeout(harness.now);
    assert_eq!(harness.core.shared().open_files(), 0);

    // Saturate all 1024 open-file slots across 8 slow 0-credit TCP connections (8 * 128 = 1024)
    let mut slow_clients = Vec::with_capacity(8);
    let mut first_stalled_stream = 0u32;
    for idx in 0..8u8 {
        let mut client = harness
            .connect_tcp_at(ipv4_client(80 + idx, 58_200 + u16::from(idx)))
            .unwrap();
        for stream_num in 0..MUX_MAX_STREAMS {
            let sid = client
                .link
                .mux_mut()
                .open_stream(query_big.clone(), 0, true)
                .unwrap();
            if idx == 0 && stream_num == 0 {
                first_stalled_stream = sid;
            }
        }
        harness.pump_tcp(&mut client);
        // Verify 1 chunk (<= 64 KB) queued per 0-credit stream
        for ex in harness.core.tcp[&client.id].exchanges.values() {
            assert_eq!(ex.heap_response_bytes(), 0);
        }
        assert!(
            harness.core.tcp[&client.id].link.mux().buffered_bytes()
                <= MUX_MAX_STREAMS * (STATIC_CHUNK_SIZE + RESPONSE_SIZE)
        );
        slow_clients.push(client);
    }
    assert_eq!(harness.core.shared().open_files(), MAX_OPEN_STATIC_FILES);

    // Honest 9th client gets immediate in-RAM OPEN_APP and LIST_APPS while its 1025th QUERY pauses cleanly
    let mut waiting_honest = harness.connect_tcp_at(ipv4_client(90, 58_300)).unwrap();
    let app_stream = waiting_honest
        .link
        .mux_mut()
        .open_stream(build_open(b"/", 0), MUX_FILE_INITIAL_CREDIT, true)
        .unwrap();
    assert_eq!(
        harness.read_tcp_reply(&mut waiting_honest, app_stream),
        Reply::Bytes(build_flight1(FLIGHT1_NAK_FOLLOWS, "", &harness.index))
    );
    let list_stream = waiting_honest
        .link
        .mux_mut()
        .open_stream(
            build_request(WIRE_OP_LIST_APPS, b"", b"", b"", 0),
            MUX_FILE_INITIAL_CREDIT,
            true,
        )
        .unwrap();
    assert!(matches!(
        harness.read_tcp_reply(&mut waiting_honest, list_stream),
        Reply::Bytes(_)
    ));

    let paused_query = waiting_honest
        .link
        .mux_mut()
        .open_stream(query_small.clone(), MUX_FILE_INITIAL_CREDIT, true)
        .unwrap();
    let initial_events = harness.pump_tcp(&mut waiting_honest);
    assert!(
        !initial_events
            .iter()
            .any(|ev| matches!(ev, MuxEvent::Fin { stream_id } if *stream_id == paused_query))
    );

    // 200 QUERY + STOP churn cycles while saturated keep per-peer paused_opens compacted within MUX_MAX_STREAMS
    let mut churn_client = harness.connect_tcp_at(ipv4_client(91, 58_301)).unwrap();
    for _ in 0..200 {
        let sid = churn_client
            .link
            .mux_mut()
            .open_stream(query_small.clone(), MUX_FILE_INITIAL_CREDIT, true)
            .unwrap();
        harness.pump_tcp(&mut churn_client);
        churn_client.link.mux_mut().stop_recv(sid, ERR_CANCELLED);
        harness.pump_tcp(&mut churn_client);
    }
    assert!(
        harness.core.tcp[&churn_client.id]
            .disk_queue
            .paused_opens
            .len()
            <= MUX_MAX_STREAMS
    );

    // 160 transient TCP connections churning while open_files == 1024 compact ServerCore paused_disk_opens
    for conn_idx in 0..160u16 {
        let addr = SocketAddr::new(
            IpAddr::V4(Ipv4Addr::new(
                10,
                40,
                (conn_idx / 200) as u8,
                (conn_idx % 200 + 1) as u8,
            )),
            58_400 + conn_idx,
        );
        let mut transient = harness.connect_tcp_at(addr).unwrap();
        transient
            .link
            .mux_mut()
            .open_stream(query_small.clone(), MUX_FILE_INITIAL_CREDIT, true)
            .unwrap();
        harness.pump_tcp(&mut transient);
        harness.core.handle_tcp_eof(transient.id, harness.now);
    }
    assert!(harness.core.paused_disk_opens.len() <= MUX_MAX_STREAMS);

    // Stopping 1 stalled stream frees 1 OpenFileGuard and immediately unblocks waiting_honest's 1025th QUERY
    slow_clients[0]
        .link
        .mux_mut()
        .stop_recv(first_stalled_stream, ERR_CANCELLED);
    harness.pump_tcp(&mut slow_clients[0]);
    assert_eq!(
        harness.read_tcp_reply(&mut waiting_honest, paused_query),
        Reply::Bytes(build_unary_ok(b"small-ok"))
    );

    // Deferred STOP while InFlight holds the stream slot until the disk job returns, then resets cleanly
    let mut inflight_harness = Harness::new();
    inflight_harness.dir.write("small.txt", b"small-ok");
    inflight_harness.hold_disk = true;
    let mut inflight_tcp = inflight_harness
        .connect_tcp_at(ipv4_client(92, 58_302))
        .unwrap();
    let inflight_sid = inflight_tcp
        .link
        .mux_mut()
        .open_stream(query_small.clone(), MUX_FILE_INITIAL_CREDIT, true)
        .unwrap();
    inflight_harness.pump_tcp(&mut inflight_tcp);
    assert_eq!(inflight_harness.core.shared().open_files(), 1);
    inflight_tcp
        .link
        .mux_mut()
        .stop_recv(inflight_sid, ERR_CANCELLED);
    inflight_harness.pump_tcp(&mut inflight_tcp);
    assert_eq!(inflight_tcp.link.mux().active_streams(), 1);
    assert_eq!(
        inflight_harness.core.tcp[&inflight_tcp.id]
            .link
            .mux()
            .active_streams(),
        1
    );
    assert!(
        inflight_harness.core.tcp[&inflight_tcp.id]
            .exchanges
            .contains_key(&inflight_sid)
    );
    inflight_harness.hold_disk = false;
    inflight_harness.drain_disk();
    let after_events = inflight_harness.pump_tcp(&mut inflight_tcp);
    assert!(after_events.is_empty());
    assert_eq!(inflight_tcp.link.mux().active_streams(), 0);
    assert_eq!(
        inflight_harness.core.tcp[&inflight_tcp.id]
            .link
            .mux()
            .active_streams(),
        0
    );
    assert_eq!(inflight_harness.core.shared().open_files(), 0);

    // PausedRead resumes ahead of PausedOpen under a tight memory cap without deadlock
    let mut mem_harness = Harness::with_limits(ServerLimits {
        max_memory_bytes: 48 * 1024,
        ..ServerLimits::default()
    });
    let two_chunks = vec![0x3Cu8; 2 * STATIC_CHUNK_SIZE];
    mem_harness.dir.write("two.bin", &two_chunks);
    mem_harness.dir.write("small.txt", b"small-ok");
    let mut reader_tcp = mem_harness.connect_tcp_at(ipv4_client(93, 58_303)).unwrap();
    let mut blocker_tcp = mem_harness.connect_tcp_at(ipv4_client(94, 58_304)).unwrap();
    let mut opener_tcp = mem_harness.connect_tcp_at(ipv4_client(95, 58_305)).unwrap();

    // Start two.bin with 0 credit so chunk 1 sits queued while reader stays Idle holding 1 OpenFileGuard
    let two_sid = reader_tcp
        .link
        .mux_mut()
        .open_stream(
            build_request(WIRE_OP_QUERY, b"", b"/two.bin", b"", 0),
            0,
            true,
        )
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

    // Push memory above 48 KB on blocker_tcp, then drain chunk 1 on reader_tcp so chunk 2 enters PausedRead
    let block_sid = blocker_tcp
        .link
        .mux_mut()
        .open_stream(build_open(b"/large", 0), 0, true)
        .unwrap();
    mem_harness.pump_tcp(&mut blocker_tcp);
    assert!(mem_harness.core.shared().is_over_memory_cap());

    reader_tcp
        .link
        .mux_mut()
        .grant_credit(two_sid, MUX_FILE_INITIAL_CREDIT);
    for event in mem_harness.pump_tcp(&mut reader_tcp) {
        match event {
            MuxEvent::Headers { stream_id, payload } if stream_id == two_sid => {
                reader_bytes.extend_from_slice(&payload);
            }
            MuxEvent::Data { stream_id, payload } if stream_id == two_sid => {
                reader_tcp.link.mux_mut().on_bytes_consumed(
                    two_sid,
                    payload.len() as u32,
                    MUX_FILE_INITIAL_CREDIT,
                    false,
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
    assert!(
        !mem_harness.core.tcp[&reader_tcp.id]
            .disk_queue
            .paused_reads
            .is_empty()
    );
    assert!(
        !mem_harness.core.tcp[&opener_tcp.id]
            .disk_queue
            .paused_opens
            .is_empty()
    );

    // Stopping blocker_tcp drops below 48 KB, resuming PausedRead ahead of PausedOpen until both finish
    blocker_tcp
        .link
        .mux_mut()
        .stop_recv(block_sid, ERR_CANCELLED);
    mem_harness.pump_tcp(&mut blocker_tcp);

    let mut two_done = false;
    for _ in 0..6 {
        for event in mem_harness.pump_tcp(&mut reader_tcp) {
            match event {
                MuxEvent::Data { stream_id, payload } if stream_id == two_sid => {
                    reader_tcp.link.mux_mut().on_bytes_consumed(
                        two_sid,
                        payload.len() as u32,
                        MUX_FILE_INITIAL_CREDIT,
                        false,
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
    assert_eq!(reader_bytes.len(), expected_two.len());
    assert!(reader_bytes == expected_two);
    assert_eq!(
        mem_harness.read_tcp_reply(&mut opener_tcp, open_sid),
        Reply::Bytes(build_unary_ok(b"small-ok"))
    );
    assert_eq!(mem_harness.core.shared().open_files(), 0);

    // Multi-chunk QUIC static download larger than max_memory_bytes (128 KB > 48 KB) completes via ACK-driven release
    let q_cfg = build_client_quic_config(None, Arc::new(SystemClock)).unwrap();
    let mut quic_reader = mem_harness.connect_quic_at(q_cfg, ipv4_client(96, 58_306));
    let q_two_sid = quic_reader.write(
        &build_request(WIRE_OP_QUERY, b"", b"/two.bin", b"", 0),
        true,
    );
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
    assert_eq!(quic_two_bytes.len(), expected_two.len());
    assert!(quic_two_bytes == expected_two);
    mem_harness.now += Duration::from_millis(30);
    quic_reader.connection.handle_timeout(mem_harness.now);
    mem_harness.pump_quic(&mut quic_reader);
    assert_eq!(mem_harness.core.shared().open_files(), 0);
    assert_eq!(mem_harness.core.shared().memory_used(), 0);
}
