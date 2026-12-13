use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;

use bytes::BytesMut;
use quinn_proto::{
    ApplicationClose, ConnectionClose, DatagramEvent, EndpointConfig, TransportError, TransportErrorCode,
};

use nak_abi::delegation::DelegationSan;
use nak_abi::wire::{
    CLIENT_MAX_STREAM_WINDOW, ERR_BUSY, ERR_CANCELLED, Flight1RequestHeader, MAX_ROUTE_BYTES, MAX_SQE_RECV_BYTES,
    MAX_SQE_SEND_BYTES_PER_FRAME, MAX_STREAM_CHUNK_BYTES, MUX_INITIAL_REQ_STREAM_CREDIT, WIRE_OP_ACTION, WIRE_OP_QUERY,
    WIRE_OP_STREAM,
};
use nak_pack::{build_delegation, derive_pubkey};
use nak_transport::{Clock, ServerSessionStore, SystemClock, build_client_quic_config, build_server_quic_config};

use super::*;
use crate::net::CallRequest;
use crate::net::job::{Job, JobKind, LOAD_TIMEOUT, PictureFetch, RESPONSE_BYTES};

const SERVER: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 9000);
const CLIENT: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 50_000);
const PUBLISHER_KEY: [u8; 32] = [0x15; 32];
const SERVER_KEY: [u8; 32] = [0x22; 32];
const SECS_PER_DAY: u64 = 86_400;

#[test]
fn a_local_unknown_ca_reads_as_another_key_a_refused_handshake_as_a_web_server_and_other_alerts_as_tls_failures() {
    let crypto = |alert: AlertDescription| TransportErrorCode::crypto(u8::from(alert));
    let local = |alert| {
        ConnectionError::TransportError(TransportError {
            code: crypto(alert),
            frame: None,
            reason: String::new(),
        })
    };
    let peer = |alert| {
        ConnectionError::ConnectionClosed(ConnectionClose {
            error_code: crypto(alert),
            frame_type: None,
            reason: Bytes::new(),
        })
    };
    let tls = |alert: &str| AttemptError::Tls(alert.to_owned());
    let rows = [
        (local(AlertDescription::UnknownCA), AttemptError::KeyMismatch),
        (peer(AlertDescription::UnknownCA), tls("UnknownCA")),
        (local(AlertDescription::DecryptError), tls("DecryptError")),
        (peer(AlertDescription::CertificateExpired), tls("CertificateExpired")),
        (peer(AlertDescription::HandshakeFailure), AttemptError::NotNakServer),
        (local(AlertDescription::HandshakeFailure), tls("HandshakeFailure")),
        (
            peer(AlertDescription::NoApplicationProtocol),
            AttemptError::NoNakProtocol,
        ),
        (
            local(AlertDescription::NoApplicationProtocol),
            AttemptError::NoNakProtocol,
        ),
    ];
    for (error, expected) in rows {
        assert_eq!(classify_quic_error(&error), expected, "{error}");
    }
    for error in [
        ConnectionError::TimedOut,
        ConnectionError::Reset,
        ConnectionError::ApplicationClosed(ApplicationClose {
            error_code: VarInt::from_u32(6),
            reason: Bytes::new(),
        }),
    ] {
        assert!(
            matches!(classify_quic_error(&error), AttemptError::Connect(_)),
            "{error}"
        );
    }

    let tls_rows = [
        (
            rustls::Error::InvalidCertificate(CertificateError::UnknownIssuer),
            AttemptError::KeyMismatch,
        ),
        (
            rustls::Error::AlertReceived(AlertDescription::UnknownCA),
            tls("UnknownCA"),
        ),
        (
            rustls::Error::InvalidCertificate(CertificateError::BadSignature),
            tls("DecryptError"),
        ),
        (
            rustls::Error::AlertReceived(AlertDescription::NoApplicationProtocol),
            AttemptError::NoNakProtocol,
        ),
        (rustls::Error::NoApplicationProtocol, AttemptError::NoNakProtocol),
        (
            rustls::Error::AlertReceived(AlertDescription::HandshakeFailure),
            AttemptError::NotNakServer,
        ),
    ];
    for (error, expected) in tls_rows {
        assert_eq!(classify_tls_error(&error), expected, "{error}");
    }
}

// Catches a request whose tail passes the 64 KiB stream window before the server admits its body, and a tail held back
// that does not reset its stream when its job is abandoned, while the requests beside it go on
#[test]
fn the_tail_of_a_request_past_its_stream_window_waits_and_an_abandoned_tail_resets_its_stream() {
    let mut pair = QuicPair::connect();
    let head = vec![b'h'; size_of::<Flight1RequestHeader>() + MAX_ROUTE_BYTES];
    let body = Bytes::from(vec![b'b'; 2 * MUX_INITIAL_REQ_STREAM_CREDIT as usize]);
    let held = pair.client.open(head.clone(), body.clone(), 0, 0).unwrap();
    let beside = pair.client.open(head.clone(), Bytes::new(), 0, 0).unwrap();
    let (StreamKey::Quic(held_id), StreamKey::Quic(beside_id)) = (held, beside) else {
        panic!("a QUIC connection opens QUIC streams");
    };
    let quic = pair.client.quic_mut().unwrap();
    let tail: usize = quic.unsent[&held_id].iter().map(Bytes::len).sum();
    let window = MUX_INITIAL_REQ_STREAM_CREDIT as usize;
    assert_eq!(tail, head.len() + body.len() - window);
    assert!(!quic.unsent.contains_key(&beside_id));
    pair.client.abandon(held, ERR_CANCELLED);
    pair.pump();
    assert!(pair.received[&held_id].is_reset);
    let received = &pair.received[&beside_id];
    assert!(received.is_finished);
    assert_eq!(received.bytes, head);
}

// Catches a QUIC stream that reads past the demand of the guest, which returns window to a server the guest does not
// read so the server sends on past the window of the stream, and a demand that rises without reading at once
#[test]
fn a_quic_stream_at_a_demand_of_0_keeps_the_server_within_its_window_and_a_demand_reads_at_once() {
    let mut pair = QuicPair::connect();
    let stream = pair.client.open(b"head".to_vec(), Bytes::new(), 0, 0).unwrap();
    assert!(pair.client.set_read_demand(stream, 0).is_empty());
    pair.pump();
    let StreamKey::Quic(id) = stream else {
        panic!("a QUIC connection opens QUIC streams");
    };
    let piece = vec![b'd'; 64 * 1024];
    let mut sent = 0;
    for _ in 0..8 {
        let (_, server) = pair.server.as_mut().unwrap();
        while let Ok(len) = server.send_stream(id).write(&piece) {
            sent += len;
        }
        pair.pump();
    }
    assert_eq!(sent, MAX_STREAM_CHUNK_BYTES as usize);
    let read: usize = (pair.client.set_read_demand(stream, 1000).iter())
        .map(|signal| match signal {
            Signal::Bytes { bytes, .. } => bytes.len(),
            _ => 0,
        })
        .sum();
    assert_eq!(read, 1000);
}

// Catches a raise of the QUIC window that does not leave with the request, so a call past the default window waits a
// round trip per window, a raise under an eighth of the window that `quinn-proto` holds back, and a window under the
// default that is lowered
#[test]
fn a_quic_call_opens_with_the_window_of_its_whole_answer_and_a_smaller_one_keeps_the_default() {
    let mut pair = QuicPair::connect();
    let largest_call = MAX_SQE_RECV_BYTES + 1 + RESPONSE_BYTES as u32;
    let rows = [
        ((1 << 20) + 1, (1 << 20) + 1),
        (largest_call, largest_call),
        (MAX_STREAM_CHUNK_BYTES + 1, MIN_RAISED_STREAM_WINDOW),
        (MAX_STREAM_CHUNK_BYTES, MAX_STREAM_CHUNK_BYTES),
        (MAX_STREAM_CHUNK_BYTES - 1, MAX_STREAM_CHUNK_BYTES),
    ];
    let streams = rows.map(|(window, _)| {
        let stream = pair.client.open(b"head".to_vec(), Bytes::new(), 0, window);
        let Some(StreamKey::Quic(id)) = stream else {
            panic!("a QUIC connection opens QUIC streams");
        };
        id
    });
    pair.pump();
    let (_, server) = pair.server.as_mut().unwrap();
    server.set_send_window(64 << 20);
    let piece = vec![b'd'; 64 * 1024];
    let written = streams.map(|id| {
        let mut sent = 0;
        while let Ok(len) = server.send_stream(id).write(&piece) {
            sent += len;
        }
        sent as u32
    });
    assert_eq!(written, rows.map(|(_, credit)| credit));
}

// Catches a client connection at the send window of `quinn-proto`, about 10 MB, which holds an upload of 16 MiB back by
// a round trip and more, and keeps a View from sending the requests it holds in one flight
#[test]
fn a_quic_client_buffers_uploads_past_the_default_send_window_of_quinn_in_one_flight() {
    let mut pair = QuicPair::connect();
    let connection = &mut pair.client.quic_mut().unwrap().connection;
    let id = connection.streams().open(Dir::Bi).unwrap();
    connection.send_stream(id).write(b"head").unwrap();
    pair.pump();
    let credit = 3 * MAX_SQE_SEND_BYTES_PER_FRAME as usize;
    let (_, server) = pair.server.as_mut().unwrap();
    server.set_receive_window(VarInt::MAX);
    server
        .recv_stream(id)
        .set_window(VarInt::from_u32(credit as u32))
        .unwrap();
    pair.pump();
    let connection = &mut pair.client.quic_mut().unwrap().connection;
    let piece = vec![b'u'; 1 << 20];
    let mut written = 0;
    while let Ok(len) = connection.send_stream(id).write(&piece) {
        written += len;
    }
    assert_eq!(written, credit);
}

// Catches a QUIC stream at a demand of 0 whose reset by the server goes unseen, so its job and the keep-alive of its
// connection live on, and a read of 0 bytes that takes bytes the guest did not ask for
#[test]
fn a_quic_stream_at_a_demand_of_0_reads_a_reset_and_no_bytes() {
    let mut pair = QuicPair::connect();
    let stream = pair.client.open(b"head".to_vec(), Bytes::new(), 0, 0).unwrap();
    assert!(pair.client.set_read_demand(stream, 0).is_empty());
    pair.pump();
    let StreamKey::Quic(id) = stream else {
        panic!("a QUIC connection opens QUIC streams");
    };
    let (_, server) = pair.server.as_mut().unwrap();
    server.send_stream(id).write(&[b'd'; 4096]).unwrap();
    pair.signals.clear();
    pair.pump();
    assert!(pair.signals.is_empty());
    assert!(pair.client.set_read_demand(stream, 0).is_empty());
    let (_, server) = pair.server.as_mut().unwrap();
    server.send_stream(id).reset(VarInt::from_u32(ERR_BUSY)).unwrap();
    pair.signals.clear();
    pair.pump();
    let codes: Vec<u64> = (pair.signals.iter())
        .map(|signal| match signal {
            Signal::Reset { code, .. } => *code,
            _ => u64::MAX,
        })
        .collect();
    assert_eq!(codes, [u64::from(ERR_BUSY)]);
}

// Catches a QUIC call whose window rolls ahead of the bytes it reads, so a server sends past the byte after `recv_len`
// as fast as the client reads
#[test]
fn a_quic_call_read_as_its_answer_comes_keeps_the_window_of_its_open() {
    let mut pair = QuicPair::connect();
    let mut job = build_call_job(WIRE_OP_QUERY, 1 << 20);
    let window = job.calculate_quic_window();
    let stream = (pair.client).open(b"head".to_vec(), Bytes::new(), 0, window).unwrap();
    let StreamKey::Quic(id) = stream else {
        panic!("a QUIC connection opens QUIC streams");
    };
    pair.pump();
    let now = pair.now;
    let piece = vec![b'd'; 64 * 1024];
    let mut sent = 0;
    for _ in 0..8 {
        let (_, server) = pair.server.as_mut().unwrap();
        while let Ok(len) = server.send_stream(id).write(&piece) {
            sent += len;
        }
        pair.pump_reading(|client, signal| {
            if let Signal::Bytes { stream, bytes } = signal {
                job.rx_bytes += bytes.len();
                client.consume(*stream, bytes.len(), job.read_window(bytes.len(), now), now);
            }
        });
    }
    assert_eq!(sent, window as usize);
}

// Catches a claim of a route reply that leaves the QUIC window at 0 once the unclaimed chunk arrived, so the rest of a
// reply under 1 MiB waits for its deadline
#[test]
fn a_claim_after_the_unclaimed_chunk_arrived_opens_the_quic_window_for_the_rest() {
    const CLAIMED: usize = 768 * 1024;
    let mut pair = QuicPair::connect();
    let stream = (pair.client)
        .open(b"head".to_vec(), Bytes::new(), 0, MAX_STREAM_CHUNK_BYTES)
        .unwrap();
    let StreamKey::Quic(id) = stream else {
        panic!("a QUIC connection opens QUIC streams");
    };
    pair.pump();
    let now = pair.now;
    let piece = vec![b'd'; 64 * 1024];
    let mut sent = 0;
    let mut received = 0;
    for end in [MAX_STREAM_CHUNK_BYTES as usize, CLAIMED] {
        if end == CLAIMED {
            let window = (CLAIMED - received) as u32;
            pair.client.grant_claimed_window(stream, window, now);
        }
        for _ in 0..16 {
            let (_, server) = pair.server.as_mut().unwrap();
            while let Ok(len) = server.send_stream(id).write(&piece) {
                sent += len;
            }
            pair.pump_reading(|client, signal| {
                if let Signal::Bytes { stream, bytes } = signal {
                    received += bytes.len();
                    let window = end.saturating_sub(received) as u32;
                    client.consume(*stream, bytes.len(), window, now);
                }
            });
        }
        assert_eq!(sent, end);
    }
}

// Catches a QUIC stream that reads its first window ahead of its guest and a held picture that reads its head and its
// prefix, whose windows `quinn-proto` then rolls by the bytes the job holds unread
#[test]
fn a_quic_stream_and_a_held_picture_keep_their_window_while_their_reader_waits() {
    let mut pair = QuicPair::connect();
    let jobs = [build_call_job(WIRE_OP_STREAM, 4096), build_picture_job()];
    let streams = jobs.each_ref().map(|job| open_job(&mut pair, job));
    pair.pump();
    let piece = vec![b'd'; 64 * 1024];
    let mut sent = [0; 2];
    for _ in 0..16 {
        let (_, server) = pair.server.as_mut().unwrap();
        for (index, stream) in streams.iter().enumerate() {
            let StreamKey::Quic(id) = *stream else {
                panic!("a QUIC connection opens QUIC streams");
            };
            while let Ok(len) = server.send_stream(id).write(&piece) {
                sent[index] += len;
            }
        }
        pair.pump();
    }
    assert_eq!(sent, [MAX_STREAM_CHUNK_BYTES as usize; 2]);
}

// Catches a client QUIC window of one kind of response past the term of the bound of one View, which adds 3
// calls of 16 MiB, 117 smaller calls, 32 streams and 15 held pictures at the 512 KiB of the transport parameters, and
// one picture at `CLIENT_MAX_STREAM_WINDOW`
#[test]
fn the_windows_a_quic_client_opens_for_one_view_behind_a_server_that_holds_back_every_answer_add_up_to_194_mib() {
    let mut pair = QuicPair::connect();
    let jobs = [
        build_call_job(WIRE_OP_QUERY, MAX_SQE_RECV_BYTES),
        build_call_job(WIRE_OP_ACTION, 1024),
        build_call_job(WIRE_OP_STREAM, MAX_SQE_RECV_BYTES),
        build_picture_job(),
        build_picture_job(),
    ];
    let streams = jobs.each_ref().map(|job| open_job(&mut pair, job));
    pair.client.consume(streams[4], 0, CLIENT_MAX_STREAM_WINDOW, pair.now);
    pair.pump();
    let (_, server) = pair.server.as_mut().unwrap();
    server.set_send_window(u64::from(2 * CLIENT_MAX_STREAM_WINDOW));
    let piece = vec![b'd'; 1 << 20];
    let held = streams.map(|stream| {
        let StreamKey::Quic(id) = stream else {
            panic!("a QUIC connection opens QUIC streams");
        };
        let mut sent = 0;
        while let Ok(len) = server.send_stream(id).write(&piece) {
            sent += len as u64;
        }
        sent
    });
    let chunk = u64::from(MAX_STREAM_CHUNK_BYTES);
    let largest = u64::from(MAX_SQE_RECV_BYTES) + 1 + RESPONSE_BYTES as u64;
    let grown = u64::from(CLIENT_MAX_STREAM_WINDOW);
    assert_eq!(held, [largest, chunk, chunk, chunk, grown]);
    let view = 3 * held[0] + 117 * held[1] + 32 * held[2] + 15 * held[3] + held[4];
    assert_eq!(view, (194 << 20) + 39);
}

#[rustfmt::skip]
struct QuicPair {
    client          : Conn,
    client_endpoint : Endpoint,
    server_endpoint : Endpoint,
    server          : Option<(ConnectionHandle, Connection)>,
    received        : HashMap<StreamId, Received>,
    /// The signals of the client that `pump` read, oldest first.
    signals         : Vec<Signal>,
    now             : Instant,
}

impl QuicPair {
    fn connect() -> Self {
        let clock: Arc<dyn Clock> = Arc::new(SystemClock);
        let unix_secs = clock.unix_secs().unwrap();
        let not_after = unix_secs + SECS_PER_DAY;
        let cert = build_delegation(
            &PUBLISHER_KEY,
            9,
            unix_secs - 60,
            not_after,
            derive_pubkey(&SERVER_KEY),
            &[DelegationSan::Ipv4([127, 0, 0, 1])],
        )
        .unwrap();
        let sessions = Arc::new(ServerSessionStore::new(not_after, 1024, clock.clone()));
        let server_config = build_server_quic_config(cert, &SERVER_KEY, sessions, 1000, clock.clone()).unwrap();
        let config = Arc::new(EndpointConfig::default());
        let server_endpoint = Endpoint::new(config.clone(), Some(server_config), true, None);
        let mut client_endpoint = Endpoint::new(config, None, true, None);
        let now = Instant::now();
        let client_config = build_client_quic_config(None, clock, Arc::default()).unwrap();
        let (handle, connection) = client_endpoint
            .connect(now, client_config, SERVER, "127.0.0.1")
            .unwrap();
        let mut pair = Self {
            client: Conn::new(Link::Quic(QuicConn::new(0, handle, connection)), now),
            client_endpoint,
            server_endpoint,
            server: None,
            received: HashMap::new(),
            signals: Vec::new(),
            now,
        };
        pair.pump();
        assert!(pair.client.publisher.is_some(), "the handshake ends");
        pair
    }

    fn pump(&mut self) {
        self.pump_reading(|_, _| {});
    }

    /// Pumps as `pump` does, handing each signal of the client to `on_signal` before the client sends again, as the net
    /// loop delivers a batch of signals before it flushes the connection.
    fn pump_reading(&mut self, mut on_signal: impl FnMut(&mut Conn, &Signal)) {
        let now = self.now;
        let unix_secs = SystemClock.unix_secs().unwrap();
        let mut buffer = Vec::new();
        loop {
            let mut has_moved = false;
            let quic = self.client.quic_mut().unwrap();
            while let Some(transmit) = quic.connection.poll_transmit(now, 1, &mut buffer) {
                let datagram = BytesMut::from(&buffer[..transmit.size]);
                buffer.clear();
                has_moved = true;
                let event = self
                    .server_endpoint
                    .handle(now, CLIENT, None, None, datagram, &mut Vec::new());
                match event {
                    Some(DatagramEvent::NewConnection(incoming)) => {
                        let accepted = self
                            .server_endpoint
                            .accept(incoming, now, &mut Vec::new(), None)
                            .unwrap();
                        self.server = Some(accepted);
                    }
                    Some(DatagramEvent::ConnectionEvent(_, event)) => {
                        if let Some((_, server)) = &mut self.server {
                            server.handle_event(event);
                        }
                    }
                    _ => {}
                }
            }
            while let Some(event) = quic.connection.poll_endpoint_events() {
                if let Some(reply) = self.client_endpoint.handle_event(quic.handle, event) {
                    quic.connection.handle_event(reply);
                }
            }
            if let Some((handle, server)) = &mut self.server {
                read_server_streams(server, &mut self.received);
                while let Some(event) = server.poll_endpoint_events() {
                    if let Some(reply) = self.server_endpoint.handle_event(*handle, event) {
                        server.handle_event(reply);
                    }
                }
                while let Some(transmit) = server.poll_transmit(now, 1, &mut buffer) {
                    let datagram = BytesMut::from(&buffer[..transmit.size]);
                    buffer.clear();
                    has_moved = true;
                    let event = self
                        .client_endpoint
                        .handle(now, SERVER, None, None, datagram, &mut Vec::new());
                    if let Some(DatagramEvent::ConnectionEvent(_, event)) = event {
                        quic.connection.handle_event(event);
                    }
                }
            }
            for signal in self.client.take_signals(now, unix_secs) {
                assert!(!matches!(signal, Signal::Failed(_)), "the connection fails");
                on_signal(&mut self.client, &signal);
                self.signals.push(signal);
            }
            if !has_moved {
                return;
            }
        }
    }
}

#[derive(Default)]
struct Received {
    bytes: Vec<u8>,
    is_finished: bool,
    is_reset: bool,
}

fn read_server_streams(server: &mut Connection, received: &mut HashMap<StreamId, Received>) {
    while let Some(event) = server.poll() {
        if let Event::Stream(StreamEvent::Opened { dir: Dir::Bi }) = event {
            while let Some(id) = server.streams().accept(Dir::Bi) {
                received.entry(id).or_default();
            }
        }
    }
    for (&id, stream) in received.iter_mut() {
        if stream.is_finished || stream.is_reset {
            continue;
        }
        let mut recv = server.recv_stream(id);
        let Ok(mut chunks) = recv.read(true) else {
            continue;
        };
        loop {
            match chunks.next(usize::MAX) {
                Ok(Some(chunk)) => stream.bytes.extend_from_slice(&chunk.bytes),
                Ok(None) => {
                    stream.is_finished = true;
                    break;
                }
                Err(ReadError::Blocked) => break,
                Err(ReadError::Reset(_)) => {
                    stream.is_reset = true;
                    break;
                }
            }
        }
        let _ = chunks.finalize();
    }
}

fn build_call_job(wire_op: u8, recv_len: u32) -> Job {
    let request = build_call(wire_op, recv_len);
    Job::new(1, JobKind::from_request(Box::new(request)), "/", Instant::now())
}

fn build_picture_job() -> Job {
    let picture = PictureFetch::new(build_call(WIRE_OP_QUERY, MAX_SQE_RECV_BYTES));
    Job::new(1, JobKind::Picture(Box::new(picture)), "/", Instant::now())
}

fn build_call(wire_op: u8, recv_len: u32) -> CallRequest {
    CallRequest {
        wire_op,
        flags: 0,
        instance: 1,
        slug: String::new(),
        path: Bytes::from_static(b"/items"),
        meta: Vec::new(),
        body: Bytes::new(),
        content_type: 0,
        recv_len,
        timeout: LOAD_TIMEOUT,
        deadline: Instant::now() + LOAD_TIMEOUT,
        takes_digest: false,
        renews_deadline: false,
    }
}

/// Opens the stream of `job` as the net loop does, with its window at open and its reads.
fn open_job(pair: &mut QuicPair, job: &Job) -> StreamKey {
    let stream = (pair.client)
        .open(b"head".to_vec(), Bytes::new(), 0, job.calculate_quic_window())
        .unwrap();
    job.start_reads(&mut pair.client, stream, pair.now);
    stream
}
