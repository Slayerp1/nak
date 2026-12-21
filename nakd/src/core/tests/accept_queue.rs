use super::hostile::{drain_server_flight, feed_client_packets, receive_client_flight};
use super::*;
use crate::limits::{REJECTION_SUMMARY_INTERVAL, RETRY_THRESHOLD};
use crate::test_support::NOW;

#[test]
fn queued_attempts_stay_unaccepted_until_accept_queued_and_open_in_order_of_arrival() {
    let mut harness = Harness::new();
    let config = build_quic_config();
    let mut clients: Vec<QuicClient> = (0..3)
        .map(|index| harness.start_quic_at(config.clone(), ipv4_client(40 + index, 55_000)))
        .collect();
    for client in &mut clients {
        queue_flight(&mut harness, client);
    }
    assert_eq!(harness.core.queued_incoming_len(), 3);
    assert!(harness.core.quic.is_empty());
    assert!(drain_server_flight(&mut harness.core, harness.now).is_empty());
    assert_eq!(harness.core.shared().half_open_quic(), 3);

    for (index, client) in clients.iter().enumerate() {
        harness.core.accept_queued(harness.now);
        assert_eq!(harness.core.queued_incoming_len(), 2 - index);
        assert_eq!(harness.core.quic.len(), index + 1);
        assert!(
            harness
                .core
                .quic
                .values()
                .any(|peer| peer.connection.remote_address() == client.addr)
        );
    }
    harness.core.drive_received(harness.now);
    harness.pump_quic_clients(&mut clients.iter_mut().collect::<Vec<_>>());
    let list = build_request(WIRE_OP_LIST_APPS, b"", b"", b"", 0);
    for client in &mut clients {
        assert!(matches!(harness.ask_quic(client, &list), Reply::Bytes(_)));
    }
}

#[test]
fn an_attempt_queued_past_the_handshake_timeout_is_ignored_and_frees_its_counts() {
    let mut harness = Harness::new();
    let config = build_quic_config();
    let mut expired = harness.start_quic_at(config.clone(), ipv4_client(70, 55_300));
    queue_flight(&mut harness, &mut expired);
    assert_eq!(harness.core.shared().half_open_quic(), 1);
    assert_eq!(harness.core.shared().active_connections(), 1);

    harness.core.accept_queued(harness.now + HANDSHAKE_TIMEOUT);
    assert!(!harness.core.has_queued_incoming());
    assert!(harness.core.quic.is_empty());
    assert_eq!(harness.core.shared().half_open_quic(), 0);
    assert_eq!(harness.core.shared().active_connections(), 0);
    assert!(drain_server_flight(&mut harness.core, harness.now + HANDSHAKE_TIMEOUT).is_empty());
    let lines = harness
        .core
        .shared()
        .run_housekeeping(harness.now + HANDSHAKE_TIMEOUT + REJECTION_SUMMARY_INTERVAL, NOW + 65);
    assert_eq!(lines, ["rejected 1 connection (handshake_timeout=1)"]);

    let mut late = harness.start_quic_at(config, ipv4_client(71, 55_301));
    queue_flight(&mut harness, &mut late);
    harness
        .core
        .accept_queued(harness.now + HANDSHAKE_TIMEOUT - Duration::from_secs(1));
    let peer = harness.core.quic.values().next().unwrap();
    assert_eq!(peer.handshake_deadline, Some(harness.now + HANDSHAKE_TIMEOUT));
}

// Catches an address named for a wait that the accept queue of the server caused
#[test]
fn a_retried_attempt_that_expires_in_the_accept_queue_is_not_named() {
    let limits = ServerLimits {
        max_connections: 8,
        ..ServerLimits::default()
    };
    let mut harness = Harness::with_limits(limits);
    let config = build_quic_config();
    let mut first = harness.start_quic_at(config.clone(), ipv4_client(81, 57_001));
    queue_flight(&mut harness, &mut first);
    let mut retried = harness.start_quic_at(config, ipv4_client(82, 57_002));
    queue_flight(&mut harness, &mut retried);
    let retry = drain_server_flight(&mut harness.core, harness.now);
    assert_eq!(retry[0].1[0] & 0xF0, 0xF0);
    feed_client_packets(&mut retried, &retry, harness.now);
    queue_flight(&mut harness, &mut retried);
    assert_eq!(harness.core.queued_incoming_len(), 2);

    let expired = harness.now + HANDSHAKE_TIMEOUT;
    harness.core.accept_queued(expired);
    harness.core.accept_queued(expired);
    assert_eq!(
        harness.core.shared().take_pending_summary(expired),
        ["rejected 2 connections (handshake_timeout=2)"]
    );
}

#[test]
fn queued_attempts_count_as_half_open_so_the_initial_past_the_retry_threshold_gets_a_retry() {
    let mut harness = Harness::new();
    let config = build_quic_config();
    for index in 0..RETRY_THRESHOLD {
        let addr = SocketAddr::new(
            IpAddr::V4(Ipv4Addr::new(10, 30, (index / 200) as u8, (index % 200 + 1) as u8)),
            56_000 + index as u16,
        );
        let mut client = harness.start_quic_at(config.clone(), addr);
        queue_flight(&mut harness, &mut client);
    }
    assert_eq!(harness.core.queued_incoming_len(), RETRY_THRESHOLD);
    assert!(drain_server_flight(&mut harness.core, harness.now).is_empty());

    let mut late = harness.start_quic_at(config, ipv4_client(80, 57_000));
    queue_flight(&mut harness, &mut late);
    assert_eq!(harness.core.queued_incoming_len(), RETRY_THRESHOLD);
    let replies = drain_server_flight(&mut harness.core, harness.now);
    assert_eq!(replies.len(), 1);
    assert_eq!(replies[0].1[0] & 0xF0, 0xF0);
}

#[test]
fn a_0rtt_request_that_arrives_while_its_attempt_waits_is_answered_after_the_accept() {
    let mut harness = Harness::new();
    let config = build_quic_config();
    let mut warm = harness.connect_quic(config.clone());
    let list = build_request(WIRE_OP_LIST_APPS, b"", b"", b"", 0);
    assert!(matches!(harness.ask_quic(&mut warm, &list), Reply::Bytes(_)));

    let mut resumed = harness.start_quic(config);
    assert!(resumed.connection.has_0rtt());
    // A route past the room of the Initial datagram puts the 0-RTT request into separate datagrams
    let route = [b"/".as_slice(), &[b'a'; 2047]].concat();
    let stream = resumed.write(&mark_early(build_request(WIRE_OP_QUERY, b"", &route, b"", 0)), true);
    assert!(queue_flight(&mut harness, &mut resumed) >= 2);
    assert_eq!(harness.core.queued_incoming_len(), 1);
    assert_eq!(harness.core.quic.len(), 1);

    harness.core.accept_queued(harness.now);
    harness.core.drive_received(harness.now);
    harness.pump_quic(&mut resumed);
    assert!(resumed.connection.accepted_0rtt());
    assert!(matches!(resumed.read(stream), Reply::Bytes(_)));
}

fn queue_flight(harness: &mut Harness, client: &mut QuicClient) -> usize {
    let sent = receive_client_flight(&mut harness.core, client, harness.now);
    harness.core.drive_received(harness.now);
    sent
}
