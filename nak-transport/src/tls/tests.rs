use std::sync::Arc;

use rustls::server::StoresServerSessions;
use rustls::{ClientConnection, Connection, HandshakeKind, InconsistentKeys, ServerConnection};
use rustls_pki_types::ServerName;

use super::*;
use crate::test_support::{NOT_AFTER, NOW, SERVER_KEY, TestClock, build_leaf};

#[test]
fn a_server_refuses_the_leaf_of_another_key() {
    assert_eq!(
        build_server_tls_config(build_leaf(), &[0x33; 32], TestClock::new(NOW)).err(),
        Some(Error::InconsistentKeys(InconsistentKeys::KeyMismatch))
    );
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
            is_quic_server.then(|| Arc::new(ServerSessionStore::new(NOT_AFTER, clock.clone())));
        let server = match &store {
            Some(store) => build_server_quic_tls_config(
                build_leaf(),
                &SERVER_KEY,
                store.clone(),
                clock.clone(),
            ),
            None => build_server_tls_config(build_leaf(), &SERVER_KEY, clock.clone()),
        }
        .unwrap();
        let client = if is_quic_client {
            build_client_quic_tls_config(None, clock)
        } else {
            build_client_tls_config(None, clock)
        }
        .unwrap();
        run_handshake(&client, &server);
        if let (Some(store), Some(tickets)) = (&store, expected_tickets) {
            assert_eq!(count_tickets(store), tickets, "{name}");
        }
        assert_eq!(
            run_handshake(&client, &server),
            Some(second_handshake),
            "{name}"
        );
    }
}

#[test]
fn a_ticket_resumes_once_within_the_delegation_and_the_store_stays_bounded() {
    let clock = TestClock::new(NOW);
    let store = ServerSessionStore::new(NOT_AFTER, clock.clone());
    assert!(store.put(vec![1; 32], vec![0xAA]));
    assert_eq!(store.take(&[1; 32]), Some(vec![0xAA]));
    assert_eq!(store.take(&[1; 32]), None);

    assert!(store.put(vec![2; 32], vec![0xBB]));
    clock.set(Some(NOT_AFTER));
    assert_eq!(store.take(&[2; 32]), None);
    assert!(!store.put(vec![3; 32], vec![0xCC]));

    let far = TestClock::new(NOW);
    let store = ServerSessionStore::new(NOW + 10 * MAX_TICKET_TTL_SECS, far.clone());
    assert!(store.put(vec![4; 32], vec![0xDD]));
    far.set(Some(NOW + MAX_TICKET_TTL_SECS));
    assert_eq!(store.take(&[4; 32]), None);

    let full = ServerSessionStore::new(NOT_AFTER, TestClock::new(NOW));
    let per_shard = (SESSION_CAPACITY / SESSION_SHARDS) as u32;
    let key_of = |i: u32| [&[0][..], &i.to_le_bytes()].concat();
    for i in 0..=per_shard {
        assert!(full.put(key_of(i), vec![0xEE]));
    }
    assert_eq!(full.take(&key_of(0)), None);
    assert_eq!(full.take(&key_of(1)), Some(vec![0xEE]));
    assert_eq!(full.take(&key_of(per_shard)), Some(vec![0xEE]));
}

#[test]
fn a_store_refuses_and_drops_its_tickets_while_the_clock_reads_before_1970() {
    let clock = TestClock::new(NOW);
    let store = ServerSessionStore::new(NOT_AFTER, clock.clone());
    assert!(store.put(vec![1; 32], vec![0xAA]));
    clock.set(None);
    assert!(!store.can_cache());
    assert!(!store.put(vec![2; 32], vec![0xBB]));
    assert_eq!(store.take(&[1; 32]), None);
    clock.set(Some(NOW));
    assert_eq!(store.take(&[1; 32]), None);
}

fn run_handshake(
    client_config: &Arc<ClientConfig>,
    server_config: &Arc<ServerConfig>,
) -> Option<HandshakeKind> {
    let name = ServerName::try_from("nak.example").unwrap();
    let mut client = Connection::from(ClientConnection::new(client_config.clone(), name).unwrap());
    let mut server = Connection::from(ServerConnection::new(server_config.clone()).unwrap());
    while move_bytes(&mut client, &mut server) + move_bytes(&mut server, &mut client) > 0 {}
    assert!(!client.is_handshaking() && !server.is_handshaking());
    client.handshake_kind()
}

fn move_bytes(from: &mut Connection, to: &mut Connection) -> usize {
    let mut bytes = Vec::new();
    while from.wants_write() {
        from.write_tls(&mut bytes).unwrap();
    }
    let mut reader = bytes.as_slice();
    while !reader.is_empty() {
        to.read_tls(&mut reader).unwrap();
        to.process_new_packets().unwrap();
    }
    bytes.len()
}

fn count_tickets(store: &ServerSessionStore) -> usize {
    store
        .shards
        .iter()
        .map(|shard| shard.lock().unwrap().tickets.len())
        .sum()
}
