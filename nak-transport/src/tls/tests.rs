use std::sync::Arc;

use rustls::server::StoresServerSessions;
use rustls::{ClientConnection, Connection, HandshakeKind, InconsistentKeys, ServerConnection};
use rustls_pki_types::ServerName;

use nak_abi::rotation::MAX_KEY_ROTATIONS;

use super::*;
use crate::test_support::{
    NOT_AFTER, NOT_BEFORE, NOW, SERVER_KEY, TICKET_CAPACITY, TestClock, build_leaf, build_rotated_key,
    build_rotated_leaf,
};

#[test]
fn a_server_refuses_the_leaf_of_another_key() {
    assert_eq!(
        build_server_tls_config(build_leaf(), &[0x33; 32], TestClock::new(NOW)).err(),
        Some(Error::InconsistentKeys(InconsistentKeys::KeyMismatch))
    );
}

#[test]
fn a_server_serves_a_leaf_with_a_key_chain_that_proves_the_genesis_key_and_not_the_signing_key() {
    let refused = Some(Error::InvalidCertificate(CertificateError::UnknownIssuer));
    for rotations in [1, MAX_KEY_ROTATIONS as u8] {
        let key = build_rotated_key(rotations);
        let clock: Arc<dyn Clock> = TestClock::new(NOW);
        let leaf = build_rotated_leaf(&key);
        let server = build_server_tls_config(leaf, &SERVER_KEY, clock.clone()).unwrap();
        let rows = [
            ("a client without a link key", None, None),
            ("a link with the genesis key", Some(key.identity.genesis), None),
            (
                "a link with the signing key",
                Some(key.identity.active),
                refused.clone(),
            ),
        ];
        for (name, link_key, expected) in rows {
            let client = build_client_tls_config(link_key, clock.clone(), Arc::default()).unwrap();
            assert_eq!(
                find_handshake_error(&client, &server),
                expected,
                "{name} after {rotations} rotations"
            );
        }
    }
}

#[test]
fn a_repeat_tcp_connection_does_not_resume_and_a_tcp_server_does_not_issue_a_ticket() {
    let rows = [
        (
            "a QUIC client against a QUIC server",
            true,
            true,
            Some(1),
            HandshakeKind::Resumed,
        ),
        (
            "a TCP client against a QUIC server",
            false,
            true,
            Some(1),
            HandshakeKind::Full,
        ),
        (
            "a QUIC client against a TCP server",
            true,
            false,
            None,
            HandshakeKind::Full,
        ),
    ];
    for (name, is_quic_client, is_quic_server, expected_tickets, second_handshake) in rows {
        let clock: Arc<dyn Clock> = TestClock::new(NOW);
        let store =
            is_quic_server.then(|| Arc::new(ServerSessionStore::new(NOT_AFTER, TICKET_CAPACITY, clock.clone())));
        let server = match &store {
            Some(store) => build_server_quic_tls_config(build_leaf(), &SERVER_KEY, store.clone(), clock.clone()),
            None => build_server_tls_config(build_leaf(), &SERVER_KEY, clock.clone()),
        }
        .unwrap();
        let client = if is_quic_client {
            build_client_quic_tls_config(None, clock, Arc::default())
        } else {
            build_client_tls_config(None, clock, Arc::default())
        }
        .unwrap();
        run_handshake(&client, &server);
        if let (Some(store), Some(tickets)) = (&store, expected_tickets) {
            assert_eq!(count_tickets(store), tickets, "{name}");
        }
        assert_eq!(run_handshake(&client, &server), Some(second_handshake), "{name}");
    }
}

#[test]
fn a_ticket_resumes_once_within_the_delegation_and_the_store_stays_bounded() {
    let clock = TestClock::new(NOW);
    let store = ServerSessionStore::new(NOT_AFTER, TICKET_CAPACITY, clock.clone());
    assert!(store.put(vec![1; 32], vec![0xAA]));
    assert_eq!(store.take(&[1; 32]), Some(vec![0xAA]));
    assert_eq!(store.take(&[1; 32]), None);

    assert!(store.put(vec![2; 32], vec![0xBB]));
    clock.set(Some(NOT_AFTER));
    assert_eq!(store.take(&[2; 32]), None);
    assert!(!store.put(vec![3; 32], vec![0xCC]));

    let far = TestClock::new(NOW);
    let store = ServerSessionStore::new(NOW + 10 * MAX_TICKET_TTL_SECS, TICKET_CAPACITY, far.clone());
    assert!(store.put(vec![4; 32], vec![0xDD]));
    far.set(Some(NOW + MAX_TICKET_TTL_SECS));
    assert_eq!(store.take(&[4; 32]), None);

    let full = ServerSessionStore::new(NOT_AFTER, TICKET_CAPACITY, TestClock::new(NOW));
    let per_shard = full.shard_capacity as u32;
    let key_of = |i: u32| [&[0][..], &i.to_le_bytes()].concat();
    for i in 0..=per_shard {
        assert!(full.put(key_of(i), vec![0xEE]));
    }
    assert_eq!(full.take(&key_of(0)), None);
    assert_eq!(full.take(&key_of(1)), Some(vec![0xEE]));
    assert_eq!(full.take(&key_of(per_shard)), Some(vec![0xEE]));

    // A full shard skips the entry of taken ticket 1 and evicts ticket 2, the oldest one it still holds
    for i in per_shard + 1..=per_shard + 3 {
        assert!(full.put(key_of(i), vec![0xEE]));
    }
    assert_eq!(full.take(&key_of(2)), None);
    assert_eq!(full.take(&key_of(3)), Some(vec![0xEE]));

    for i in 0..1000 {
        let key = key_of(1_000_000 + i);
        assert!(full.put(key.clone(), vec![0xEE]));
        assert_eq!(full.take(&key), Some(vec![0xEE]));
    }
    let order_len = full.shards[0].lock().unwrap().order.len();
    assert!(order_len < 1000, "{order_len}");

    let large = ServerSessionStore::new(NOT_AFTER, 1 << 21, TestClock::new(NOW));
    assert!(large.shard_capacity <= TICKETS_PER_SHARD);
}

#[test]
fn a_store_refuses_and_drops_its_tickets_while_the_clock_reads_before_1970() {
    let clock = TestClock::new(NOW);
    let store = ServerSessionStore::new(NOT_AFTER, TICKET_CAPACITY, clock.clone());
    assert!(store.put(vec![1; 32], vec![0xAA]));
    clock.set(None);
    assert!(!store.can_cache());
    assert!(!store.put(vec![2; 32], vec![0xBB]));
    assert_eq!(store.take(&[1; 32]), None);
    clock.set(Some(NOW));
    assert_eq!(store.take(&[1; 32]), None);
}

#[test]
fn a_client_keeps_the_bound_of_the_delegation_that_its_time_misses() {
    let server = build_server_tls_config(build_leaf(), &SERVER_KEY, TestClock::new(NOW)).unwrap();
    for (time, expected) in [
        (
            NOT_BEFORE - 1,
            ValidityRefusal::NotYetValid {
                not_before: NOT_BEFORE,
                now: NOT_BEFORE - 1,
            },
        ),
        (
            NOT_AFTER,
            ValidityRefusal::Expired {
                not_after: NOT_AFTER,
                now: NOT_AFTER,
            },
        ),
    ] {
        let refused = Arc::new(RefusedValidity::default());
        let client = build_client_tls_config(None, TestClock::new(time), refused.clone()).unwrap();
        assert!(find_handshake_error(&client, &server).is_some(), "{expected:?}");
        assert_eq!(refused.take().map(|refused| refused.refusal), Some(expected));
        assert_eq!(refused.take(), None);
    }
    let refused = Arc::new(RefusedValidity::default());
    let client = build_client_tls_config(Some([0x77; 32]), TestClock::new(NOT_AFTER), refused.clone()).unwrap();
    assert_eq!(
        find_handshake_error(&client, &server),
        Some(Error::InvalidCertificate(CertificateError::UnknownIssuer))
    );
    assert_eq!(refused.take(), None);
}

#[test]
fn a_utc_date_reads_the_calendar_across_leap_days() {
    for (secs, date) in [
        (0, "1970-01-01 00:00 UTC"),
        (951_782_400, "2000-02-29 00:00 UTC"),
        (1_795_741_140, "2026-11-27 00:59 UTC"),
        (4_107_542_400, "2100-03-01 00:00 UTC"),
    ] {
        assert_eq!(format_utc(secs), date, "{secs}");
    }
}

fn run_handshake(client_config: &Arc<ClientConfig>, server_config: &Arc<ServerConfig>) -> Option<HandshakeKind> {
    let (client, server) = start_connections(client_config, server_config);
    let (mut client, mut server) = (Connection::from(client), Connection::from(server));
    while move_bytes(&mut client, &mut server).unwrap() + move_bytes(&mut server, &mut client).unwrap() > 0 {}
    assert!(!client.is_handshaking() && !server.is_handshaking());
    client.handshake_kind()
}

fn find_handshake_error(client_config: &Arc<ClientConfig>, server_config: &Arc<ServerConfig>) -> Option<Error> {
    let (client, server) = start_connections(client_config, server_config);
    let (mut client, mut server) = (Connection::from(client), Connection::from(server));
    loop {
        let moved =
            move_bytes(&mut client, &mut server).and_then(|sent| Ok(sent + move_bytes(&mut server, &mut client)?));
        match moved {
            Ok(0) => {
                assert!(!client.is_handshaking() && !server.is_handshaking());
                return None;
            }
            Ok(_) => {}
            Err(error) => return Some(error),
        }
    }
}

fn start_connections(
    client_config: &Arc<ClientConfig>,
    server_config: &Arc<ServerConfig>,
) -> (ClientConnection, ServerConnection) {
    let name = ServerName::try_from("nak.example").unwrap();
    (
        ClientConnection::new(client_config.clone(), name).unwrap(),
        ServerConnection::new(server_config.clone()).unwrap(),
    )
}

fn move_bytes(from: &mut Connection, to: &mut Connection) -> Result<usize, Error> {
    let mut bytes = Vec::new();
    while from.wants_write() {
        from.write_tls(&mut bytes).unwrap();
    }
    let mut reader = bytes.as_slice();
    while !reader.is_empty() {
        to.read_tls(&mut reader).unwrap();
        to.process_new_packets()?;
    }
    Ok(bytes.len())
}

fn count_tickets(store: &ServerSessionStore) -> usize {
    store
        .shards
        .iter()
        .map(|shard| shard.lock().unwrap().tickets.len())
        .sum()
}
