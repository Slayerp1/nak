use std::collections::HashMap;
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Instant;

use bytes::BytesMut;
use quinn_proto::{
    Connection, ConnectionError, ConnectionHandle, DatagramEvent, Dir, Endpoint, EndpointConfig,
    Event, TokenMemoryCache, TransportErrorCode,
};
use rustls::AlertDescription;
use rustls::crypto::ring::sign::any_supported_type;
use rustls::sign::{CertifiedKey, SingleCertAndKey};
use rustls_pki_types::CertificateDer;

use nak_pack::derive_pubkey;

use super::*;
use crate::test_support::{
    NOT_AFTER, NOT_BEFORE, NOW, PUBLISHER_KEY, SANS, SERVER_KEY, TICKET_CAPACITY, TOKEN_USES,
    TestClock, build_leaf,
};
use crate::{PeerDelegationError, read_peer_delegation, wrap_ed25519_pkcs8};

const SERVER_ADDR: SocketAddr = SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), 443);
const CLIENT_ADDR: SocketAddr = SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), 50_000);

#[test]
fn a_full_handshake_trusts_the_leaf_only_for_its_names_its_publisher_and_its_time() {
    let publisher = derive_pubkey(&PUBLISHER_KEY);
    for name in ["nak.example", "192.0.2.1", "2001:db8::1"] {
        for expected in [None, Some(publisher)] {
            let mut pair = QuicPair::new(build_server(build_leaf()));
            let client = pair.connect(build_client(expected, NOW), name);
            pair.drive();
            assert_eq!(
                pair.read_outcome(client),
                Outcome::Connected,
                "{name} {expected:?}"
            );
        }
    }

    let alert = |description: AlertDescription| TransportErrorCode::crypto(description.into());
    let expired = alert(AlertDescription::CertificateExpired);
    let decrypt_error = alert(AlertDescription::DecryptError);
    let mut forged = build_leaf();
    let last = forged.len() - 1;
    forged[last] ^= 1;
    let base = Rejection {
        name: "",
        chain: vec![build_leaf()],
        signing_key: SERVER_KEY,
        expected: None,
        client_now: NOW,
        server_name: "nak.example",
        error: alert(AlertDescription::BadCertificate),
    };
    let rows = [
        Rejection {
            name: "another name",
            server_name: "other.example",
            ..base.clone()
        },
        Rejection {
            name: "an unnamed address",
            server_name: "192.0.2.2",
            ..base.clone()
        },
        Rejection {
            name: "another publisher",
            expected: Some([0x55; 32]),
            error: alert(AlertDescription::UnknownCA),
            ..base.clone()
        },
        Rejection {
            name: "the end of the delegation",
            client_now: NOT_AFTER,
            error: expired,
            ..base.clone()
        },
        Rejection {
            name: "a second before it",
            client_now: NOT_BEFORE - 1,
            error: expired,
            ..base.clone()
        },
        Rejection {
            name: "a chain of two",
            chain: vec![build_leaf(), build_leaf()],
            ..base.clone()
        },
        Rejection {
            name: "a forged publisher signature",
            chain: vec![forged],
            error: decrypt_error,
            ..base.clone()
        },
        Rejection {
            name: "a handshake signed by a key the leaf does not name",
            signing_key: [0x33; 32],
            error: decrypt_error,
            ..base
        },
    ];
    for row in rows {
        let mut pair = QuicPair::new(build_server_with_chain(row.chain, &row.signing_key));
        let client = pair.connect(build_client(row.expected, row.client_now), row.server_name);
        pair.drive();
        assert_eq!(
            pair.read_outcome(client),
            Outcome::Lost(row.error),
            "{}",
            row.name
        );
    }
}

#[test]
fn a_second_connect_on_the_same_config_resumes_with_early_data_and_a_validated_address() {
    let mut pair = QuicPair::new(build_server(build_leaf()));
    let config = build_client(None, NOW);
    let first = pair.connect(config.clone(), "nak.example");
    pair.drive();
    assert_eq!(pair.read_outcome(first), Outcome::Connected);

    let second = pair.connect(config, "nak.example");
    assert!(pair.client_connection(second).has_0rtt());
    pair.write_early(second, b"query /feed");
    pair.drive();
    assert_eq!(pair.read_outcome(second), Outcome::Connected);
    assert!(pair.client_connection(second).accepted_0rtt());
    assert_eq!(pair.server.validated, [false, true]);
    let certs = read_peer_certs(pair.client_connection(second));
    let delegation = read_peer_delegation(&certs, NOW).unwrap();
    assert_eq!(
        read_peer_delegation(&certs, NOT_AFTER).err(),
        Some(PeerDelegationError::NotValidAt(NOT_AFTER))
    );
    assert_eq!(delegation.publisher_pubkey, derive_pubkey(&PUBLISHER_KEY));
    assert_eq!(delegation.sans(), SANS);
    let (_, resumed) = pair
        .server
        .connections
        .iter_mut()
        .max_by_key(|(handle, _)| handle.0)
        .unwrap();
    assert_eq!(read_stream(resumed), Some(b"query /feed".to_vec()));
    assert_eq!(resumed.streams().open(Dir::Bi), None);
    assert_eq!(resumed.streams().open(Dir::Uni), None);
}

#[test]
fn early_data_replayed_to_a_second_endpoint_finds_its_ticket_spent() {
    let server_config = build_server(build_leaf());
    let mut pair = QuicPair::new(server_config.clone());
    let config = build_client(None, NOW);
    let first = pair.connect(config.clone(), "nak.example");
    pair.drive();
    assert_eq!(pair.read_outcome(first), Outcome::Connected);

    let mut without_token = config;
    without_token.token_store(Arc::new(TokenMemoryCache::new(0, 0)));
    let replayed = pair.connect(without_token, "nak.example");
    pair.write_early(replayed, b"action /pay");
    let first_flight = pair.client.collect_transmits(pair.now);
    let mut second_worker = Side::new(Some(server_config));
    for (name, side, expected) in [
        (
            "the endpoint of the first delivery",
            &mut pair.server,
            Some(b"action /pay".to_vec()),
        ),
        ("the endpoint of the replay", &mut second_worker, None),
    ] {
        let before: Vec<ConnectionHandle> = side.connections.keys().copied().collect();
        side.receive(pair.now, CLIENT_ADDR, &first_flight);
        let (_, connection) = side
            .connections
            .iter_mut()
            .find(|(handle, _)| !before.contains(handle))
            .expect("the first flight opens a connection");
        assert!(connection.is_handshaking(), "{name}");
        assert_eq!(read_stream(connection), expected, "{name}");
    }
}

struct QuicPair {
    now: Instant,
    client: Side,
    server: Side,
}

impl QuicPair {
    fn new(server_config: Arc<quinn_proto::ServerConfig>) -> Self {
        Self {
            now: Instant::now(),
            client: Side::new(None),
            server: Side::new(Some(server_config)),
        }
    }

    fn connect(
        &mut self,
        config: quinn_proto::ClientConfig,
        server_name: &str,
    ) -> ConnectionHandle {
        let (handle, connection) = self
            .client
            .endpoint
            .connect(self.now, config, SERVER_ADDR, server_name)
            .unwrap();
        self.client.connections.insert(handle, connection);
        handle
    }

    fn client_connection(&mut self, handle: ConnectionHandle) -> &mut Connection {
        self.client.connections.get_mut(&handle).unwrap()
    }

    fn write_early(&mut self, handle: ConnectionHandle, bytes: &[u8]) {
        let connection = self.client_connection(handle);
        let stream = connection.streams().open(Dir::Bi).unwrap();
        assert_eq!(
            connection.send_stream(stream).write(bytes).unwrap(),
            bytes.len()
        );
        connection.send_stream(stream).finish().unwrap();
    }

    fn drive(&mut self) {
        loop {
            let to_server = self.client.collect_transmits(self.now);
            let replies = self.server.receive(self.now, CLIENT_ADDR, &to_server);
            let mut to_client = self.server.collect_transmits(self.now);
            to_client.extend(replies);
            self.client.receive(self.now, SERVER_ADDR, &to_client);
            if to_server.is_empty() && to_client.is_empty() {
                return;
            }
        }
    }

    fn read_outcome(&mut self, handle: ConnectionHandle) -> Outcome {
        let connection = self.client_connection(handle);
        let mut outcome = None;
        while let Some(event) = connection.poll() {
            match event {
                Event::Connected => outcome = Some(Outcome::Connected),
                Event::ConnectionLost {
                    reason: ConnectionError::TransportError(error),
                } => outcome = Some(Outcome::Lost(error.code)),
                Event::ConnectionLost { reason } => panic!("the connection ended with {reason}"),
                _ => {}
            }
        }
        outcome.expect("the handshake ended")
    }
}

struct Side {
    endpoint: Endpoint,
    connections: HashMap<ConnectionHandle, Connection>,
    validated: Vec<bool>,
}

impl Side {
    fn new(server_config: Option<Arc<quinn_proto::ServerConfig>>) -> Self {
        Self {
            endpoint: Endpoint::new(
                Arc::new(EndpointConfig::default()),
                server_config,
                false,
                None,
            ),
            connections: HashMap::new(),
            validated: Vec::new(),
        }
    }

    fn collect_transmits(&mut self, now: Instant) -> Vec<Vec<u8>> {
        let mut datagrams = Vec::new();
        loop {
            let mut endpoint_events = Vec::new();
            for (&handle, connection) in &mut self.connections {
                while let Some(event) = connection.poll_endpoint_events() {
                    endpoint_events.push((handle, event));
                }
                let mut buffer = Vec::new();
                while let Some(transmit) = connection.poll_transmit(now, 1, &mut buffer) {
                    datagrams.push(buffer[..transmit.size].to_vec());
                    buffer.clear();
                }
            }
            if endpoint_events.is_empty() {
                return datagrams;
            }
            for (handle, event) in endpoint_events {
                if let Some(event) = self.endpoint.handle_event(handle, event)
                    && let Some(connection) = self.connections.get_mut(&handle)
                {
                    connection.handle_event(event);
                }
            }
        }
    }

    fn receive(&mut self, now: Instant, from: SocketAddr, datagrams: &[Vec<u8>]) -> Vec<Vec<u8>> {
        let mut replies = Vec::new();
        for datagram in datagrams {
            let mut buffer = Vec::new();
            let event = self.endpoint.handle(
                now,
                from,
                None,
                None,
                BytesMut::from(&datagram[..]),
                &mut buffer,
            );
            match event {
                Some(DatagramEvent::NewConnection(incoming)) => {
                    self.validated.push(incoming.remote_address_validated());
                    let mut buffer = Vec::new();
                    match self.endpoint.accept(incoming, now, &mut buffer, None) {
                        Ok((handle, connection)) => {
                            self.connections.insert(handle, connection);
                        }
                        Err(error) => {
                            if let Some(transmit) = error.response {
                                replies.push(buffer[..transmit.size].to_vec());
                            }
                        }
                    }
                }
                Some(DatagramEvent::ConnectionEvent(handle, event)) => {
                    if let Some(connection) = self.connections.get_mut(&handle) {
                        connection.handle_event(event);
                    }
                }
                Some(DatagramEvent::Response(transmit)) => {
                    replies.push(buffer[..transmit.size].to_vec())
                }
                None => {}
            }
        }
        replies
    }
}

#[rustfmt::skip]
#[derive(Clone)]
struct Rejection {
    name        : &'static str,
    chain       : Vec<Vec<u8>>,
    signing_key : [u8; 32],
    expected    : Option<[u8; 32]>,
    client_now  : u64,
    server_name : &'static str,
    error       : TransportErrorCode,
}

#[derive(Debug, PartialEq, Eq)]
enum Outcome {
    Connected,
    Lost(TransportErrorCode),
}

fn build_server(leaf: Vec<u8>) -> Arc<quinn_proto::ServerConfig> {
    let clock = TestClock::new(NOW);
    let sessions = build_sessions(&clock);
    build_server_quic_config(leaf, &SERVER_KEY, sessions, TOKEN_USES, clock).unwrap()
}

// Bypasses `with_single_cert` validation so tests can present mismatched keys or multi-cert chains.
fn build_server_with_chain(
    chain: Vec<Vec<u8>>,
    signing_key: &[u8; 32],
) -> Arc<quinn_proto::ServerConfig> {
    let clock = TestClock::new(NOW);
    let sessions = build_sessions(&clock);
    let mut tls =
        build_server_quic_tls_config(build_leaf(), &SERVER_KEY, sessions, clock.clone()).unwrap();
    let certified = CertifiedKey::new(
        chain.into_iter().map(CertificateDer::from).collect(),
        any_supported_type(&wrap_ed25519_pkcs8(signing_key)).unwrap(),
    );
    Arc::get_mut(&mut tls).unwrap().cert_resolver = Arc::new(SingleCertAndKey::from(certified));
    wrap_server_tls(tls, TOKEN_USES, clock)
}

fn build_sessions(clock: &Arc<TestClock>) -> Arc<ServerSessionStore> {
    Arc::new(ServerSessionStore::new(
        NOT_AFTER,
        TICKET_CAPACITY,
        clock.clone(),
    ))
}

fn build_client(expected: Option<[u8; 32]>, now: u64) -> quinn_proto::ClientConfig {
    build_client_quic_config(expected, TestClock::new(now)).unwrap()
}

fn read_peer_certs(connection: &Connection) -> Vec<CertificateDer<'static>> {
    *connection
        .crypto_session()
        .peer_identity()
        .expect("the handshake read the certificate")
        .downcast::<Vec<CertificateDer<'static>>>()
        .unwrap()
}

fn read_stream(connection: &mut Connection) -> Option<Vec<u8>> {
    let stream = connection.streams().accept(Dir::Bi)?;
    let mut bytes = Vec::new();
    let mut recv = connection.recv_stream(stream);
    let mut chunks = recv.read(true).unwrap();
    while let Ok(Some(chunk)) = chunks.next(usize::MAX) {
        bytes.extend_from_slice(&chunk.bytes);
    }
    let _ = chunks.finalize();
    Some(bytes)
}
