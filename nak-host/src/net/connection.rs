//! Per-origin client connection wrapper abstracting `quinn-proto` QUIC and TLS-over-TCP mux links into `Signal` events.
//! Both transports verify the server's delegation certificate on completion and report uniform stream and error signals.

use std::collections::{HashMap, VecDeque};
use std::io::{self, ErrorKind, IoSlice, Read, Write};
use std::net::SocketAddr;
use std::ops::RangeInclusive;
#[cfg(test)]
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use bytes::Bytes;
use mio::net::TcpStream;
use mio::{Registry, Token};
use quinn_proto::{
    Connection, ConnectionError, ConnectionHandle, Dir, Endpoint, Event, ReadError, StreamEvent, StreamId, VarInt,
    WriteError,
};
use rustls::{AlertDescription, CertificateError};
use rustls_pki_types::CertificateDer;

use nak_abi::wire::MAX_STREAM_CHUNK_BYTES;
use nak_transport::{
    KEEP_ALIVE_INTERVAL, MuxEvent, PeerDelegationError, TcpMux, TlsMux, TlsMuxError, Transport, UdpPort,
    ValidityRefusal, parse_peer_delegation, rearm_writable,
};

use super::{LoadError, PublisherChain};

pub(super) const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
const PROBE_RTTS: u32 = 8;
/// The smallest stream window past `MAX_STREAM_CHUNK_BYTES` whose `MAX_STREAM_DATA` `quinn-proto` sends at once, since
/// it sends one only for a raise of an eighth of the new window.
const MIN_RAISED_STREAM_WINDOW: u32 = MAX_STREAM_CHUNK_BYTES + MAX_STREAM_CHUNK_BYTES / 7;
const CRYPTO_ERROR_CODES: RangeInclusive<u64> = 0x100..=0x1FF;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum AttemptError {
    KeyMismatch,
    PinRefused(LoadError),
    Tls(String),
    NotNakServer,
    NoNakProtocol,
    Validity(ValidityRefusal),
    Connect(String),
    Refused(String),
    /// The handshake timed out on a QUIC attempt that did not receive a datagram or on a TCP attempt that did not
    /// connect.
    Unanswered,
}

impl AttemptError {
    pub(super) fn into_load_error(self) -> LoadError {
        match self {
            Self::KeyMismatch => LoadError::KeyMismatch,
            Self::PinRefused(error) => error,
            Self::Tls(alert) => LoadError::Tls(alert),
            Self::NotNakServer => LoadError::NotNakServer,
            Self::NoNakProtocol => LoadError::NoNakProtocol,
            Self::Validity(refusal) => LoadError::Validity(refusal),
            Self::Connect(reason) | Self::Refused(reason) => LoadError::Connect(reason),
            Self::Unanswered => LoadError::Unanswered,
        }
    }

    pub(super) fn into_lost_error(self) -> LoadError {
        match self {
            Self::Connect(reason) | Self::Refused(reason) => LoadError::Io(reason),
            error => error.into_load_error(),
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub(super) enum StreamKey {
    Quic(StreamId),
    Tcp(u32),
}

impl StreamKey {
    pub(super) fn transport(self) -> Transport {
        match self {
            Self::Quic(_) => Transport::Quic,
            Self::Tcp(_) => Transport::Tcp,
        }
    }
}

pub(super) enum Signal {
    Connected { not_after: u64 },
    Failed(AttemptError),
    Bytes { stream: StreamKey, bytes: Bytes },
    End { stream: StreamKey },
    Reset { stream: StreamKey, code: u64 },
}

#[rustfmt::skip]
pub(super) struct Conn {
    pub(super) link         : Link,
    pub(super) started      : Instant,
    pub(super) publisher    : Option<PublisherChain>,
    pub(super) not_after    : Option<u64>,
    pub(super) connected_at : Option<Instant>,
    /// The first turn that found the delegation of the connection expired, from which it drains its sent jobs.
    pub(super) expired_at   : Option<Instant>,
}

impl Conn {
    pub(super) fn new(link: Link, now: Instant) -> Self {
        Self {
            link,
            started: now,
            publisher: None,
            not_after: None,
            connected_at: None,
            expired_at: None,
        }
    }

    pub(super) fn is_expired(&self, unix_secs: u64) -> bool {
        self.not_after.is_some_and(|not_after| unix_secs >= not_after)
    }

    pub(super) fn transport(&self) -> Transport {
        match &self.link {
            Link::Quic(_) => Transport::Quic,
            Link::Tcp(_) => Transport::Tcp,
        }
    }

    pub(super) fn quic_mut(&mut self) -> Option<&mut QuicConn> {
        match &mut self.link {
            Link::Quic(quic) => Some(quic),
            Link::Tcp(_) => None,
        }
    }

    pub(super) fn tcp_mut(&mut self) -> Option<&mut TcpConn> {
        match &mut self.link {
            Link::Tcp(tcp) => Some(tcp),
            Link::Quic(_) => None,
        }
    }

    pub(super) fn can_send_early(&self) -> bool {
        match &self.link {
            Link::Quic(quic) => quic.connection.is_handshaking() && quic.connection.has_0rtt(),
            Link::Tcp(_) => false,
        }
    }

    /// Returns `false` if QUIC rejected 0-RTT early data, requiring early streams to be resent on 1-RTT.
    pub(super) fn keeps_early_streams(&self) -> bool {
        match &self.link {
            Link::Quic(quic) => quic.connection.accepted_0rtt(),
            Link::Tcp(_) => true,
        }
    }

    /// Drops the request bytes and the read allowances of the early streams of a QUIC connection whose server rejected
    /// 0-RTT, since the server did not open those streams and their jobs go out again on 1-RTT.
    pub(super) fn clear_early(&mut self) {
        if let Link::Quic(quic) = &mut self.link {
            quic.unsent.clear();
            quic.demands.clear();
        }
    }

    pub(super) fn is_unanswered(&self) -> bool {
        match &self.link {
            Link::Quic(quic) => quic.connection.stats().udp_rx.datagrams == 0,
            Link::Tcp(tcp) => !tcp.is_connected,
        }
    }

    /// Opens a request stream sending `head` followed by `body`. On TCP, `head` leaves as one `HEADERS` frame with
    /// `response_credit` bytes of initial response body credit. On QUIC a `quic_window` past `MAX_STREAM_CHUNK_BYTES`
    /// raises the stream window to at least `MIN_RAISED_STREAM_WINDOW` before the request leaves.
    pub(super) fn open(
        &mut self,
        head: Vec<u8>,
        body: Bytes,
        response_credit: u32,
        quic_window: u32,
    ) -> Option<StreamKey> {
        match &mut self.link {
            Link::Quic(quic) => {
                let stream = quic.connection.streams().open(Dir::Bi)?;
                if quic_window > MAX_STREAM_CHUNK_BYTES {
                    let window = quic_window.max(MIN_RAISED_STREAM_WINDOW);
                    let _ = (quic.connection.recv_stream(stream)).set_window(VarInt::from_u32(window));
                }
                let mut chunks = vec![Bytes::from(head)];
                if !body.is_empty() {
                    chunks.push(body);
                }
                quic.unsent.insert(stream, chunks);
                quic.write_unsent(stream);
                Some(StreamKey::Quic(stream))
            }
            Link::Tcp(tcp) => {
                if !tcp.link.is_ready() || tcp.failure.is_some() {
                    return None;
                }
                let mux = tcp.link.mux_mut();
                let has_body = !body.is_empty();
                let stream = mux.open_stream(head, response_credit, !has_body)?;
                if has_body {
                    mux.send_data(stream, body, true);
                }
                Some(StreamKey::Tcp(stream))
            }
        }
    }

    /// A window of 0 keeps the credit the stream already holds on both transports, since `quinn-proto` rolls its window
    /// ahead of the bytes read.
    pub(super) fn consume(&mut self, stream: StreamKey, len: usize, window: u32, now: Instant) {
        match (&mut self.link, stream) {
            (Link::Tcp(tcp), StreamKey::Tcp(stream)) => {
                (tcp.link.mux_mut()).handle_bytes_consumed(stream, len as u32, window, false, now);
            }
            (Link::Quic(quic), StreamKey::Quic(stream)) => {
                let _ = (quic.connection.recv_stream(stream)).set_window(VarInt::from_u32(window));
            }
            _ => {}
        }
    }

    pub(super) fn grant_claimed_window(&mut self, stream: StreamKey, window: u32, now: Instant) {
        match (&mut self.link, stream) {
            (Link::Tcp(tcp), StreamKey::Tcp(stream)) => {
                (tcp.link.mux_mut()).handle_bytes_consumed(stream, 0, window, true, now);
            }
            (Link::Quic(quic), StreamKey::Quic(stream)) => {
                let window = if window > MAX_STREAM_CHUNK_BYTES {
                    window.max(MIN_RAISED_STREAM_WINDOW)
                } else {
                    window
                };
                let _ = (quic.connection.recv_stream(stream)).set_window(VarInt::from_u32(window));
            }
            _ => {}
        }
    }

    /// Sets the remaining read allowance of a QUIC `stream` to `demand` bytes and drains up to that limit immediately,
    /// because `quinn-proto` fires `Readable` only when a peer frame arrives. TCP streams buffer within their mux credit
    /// without emitting signals here.
    pub(super) fn set_read_demand(&mut self, stream: StreamKey, demand: usize) -> Vec<Signal> {
        let mut signals = Vec::new();
        if let (Link::Quic(quic), StreamKey::Quic(id)) = (&mut self.link, stream) {
            quic.demands.insert(id, demand);
            read_quic_stream(&mut quic.connection, id, quic.demands.get_mut(&id), &mut signals);
        }
        signals
    }

    /// Clears the read demand cap on a QUIC `stream` and drains any buffered bytes so an admitted picture reads to
    /// completion.
    pub(super) fn clear_read_demand(&mut self, stream: StreamKey) -> Vec<Signal> {
        let mut signals = Vec::new();
        if let (Link::Quic(quic), StreamKey::Quic(id)) = (&mut self.link, stream) {
            quic.demands.remove(&id);
            read_quic_stream(&mut quic.connection, id, None, &mut signals);
        }
        signals
    }

    /// Stops the receive half of `stream` with `code` and resets the send half if the request has not finished sending.
    pub(super) fn abandon(&mut self, stream: StreamKey, code: u32) {
        match (&mut self.link, stream) {
            (Link::Quic(quic), StreamKey::Quic(stream)) => {
                quic.demands.remove(&stream);
                let code = VarInt::from_u32(code);
                if quic.unsent.remove(&stream).is_some() {
                    let _ = quic.connection.send_stream(stream).reset(code);
                }
                let _ = quic.connection.recv_stream(stream).stop(code);
            }
            (Link::Tcp(tcp), StreamKey::Tcp(stream)) => {
                // @INVARIANT Call `reset_send` before `stop_recv` so an unopened stream drops silently without emitting
                // HEADERS and STOP, while a stream past `FinSent` keeps its completed send half
                let mux = tcp.link.mux_mut();
                mux.reset_send(stream, code);
                mux.stop_recv(stream, code);
            }
            _ => {}
        }
    }

    /// Returns `true` once the entire request on `stream` has been queued with `finish` on QUIC or `FIN` on TCP.
    pub(super) fn has_sent_whole(&self, stream: StreamKey) -> bool {
        match (&self.link, stream) {
            (Link::Quic(quic), StreamKey::Quic(stream)) => !quic.unsent.contains_key(&stream),
            (Link::Tcp(tcp), StreamKey::Tcp(stream)) => tcp.link.mux().has_sent_fin(stream),
            _ => false,
        }
    }

    /// Returns the connection round-trip estimate once connected (from QUIC's estimator or the TCP handshake).
    pub(super) fn rtt(&self) -> Option<Duration> {
        match &self.link {
            Link::Quic(quic) => self.connected_at.map(|_| quic.connection.rtt()),
            Link::Tcp(tcp) => tcp.connect_rtt,
        }
    }

    /// Enables or disables periodic `KEEP_ALIVE_INTERVAL` pings (via QUIC `PING` when peer frames stop arriving, or
    /// `TcpMux` `MUX_KIND_PING` on TCP).
    pub(super) fn set_keep_alive(&mut self, is_active: bool, now: Instant) {
        match &mut self.link {
            Link::Quic(quic) => match (is_active, quic.ping) {
                (true, Some(_)) => {}
                (true, None) => {
                    quic.ping = Some(Probe {
                        frames: count_authenticated_frames(&quic.connection),
                        deadline: now + KEEP_ALIVE_INTERVAL,
                    });
                }
                (false, _) => quic.ping = None,
            },
            Link::Tcp(tcp) => tcp.link.mux_mut().set_keep_alive(is_active, now),
        }
    }

    /// Defers the next QUIC keep-alive deadline when peer frames arrived since the last check, or queues a `PING` and
    /// arms the liveness probe with a `HANDSHAKE_TIMEOUT` floor once due.
    pub(super) fn send_due_ping(&mut self, now: Instant) {
        let mut sent_ping = false;
        if let Link::Quic(quic) = &mut self.link
            && let Some(ping) = &mut quic.ping
        {
            let frames = count_authenticated_frames(&quic.connection);
            if frames != ping.frames {
                ping.frames = frames;
                ping.deadline = now + KEEP_ALIVE_INTERVAL;
            } else if now >= ping.deadline {
                quic.connection.ping();
                ping.deadline = now + KEEP_ALIVE_INTERVAL;
                sent_ping = true;
            }
        }
        if sent_ping {
            self.start_probe(now, HANDSHAKE_TIMEOUT);
        }
    }

    pub(super) fn ping_deadline(&self) -> Option<Instant> {
        match &self.link {
            Link::Quic(quic) => quic.ping.map(|ping| ping.deadline),
            Link::Tcp(_) => None,
        }
    }

    pub(super) fn start_probe(&mut self, now: Instant, min_wait: Duration) {
        if let Link::Quic(quic) = &mut self.link
            && quic.probe.is_none()
        {
            let wait = (PROBE_RTTS * quic.connection.rtt()).clamp(min_wait, HANDSHAKE_TIMEOUT);
            quic.probe = Some(Probe {
                frames: count_authenticated_frames(&quic.connection),
                deadline: now + wait,
            });
        }
    }

    pub(super) fn clear_probe(&mut self) {
        if let Link::Quic(quic) = &mut self.link {
            quic.probe = None;
        }
    }

    pub(super) fn has_lost_server(&mut self, now: Instant) -> bool {
        let Link::Quic(quic) = &mut self.link else {
            return false;
        };
        let Some(probe) = quic.probe else {
            return false;
        };
        if count_authenticated_frames(&quic.connection) != probe.frames {
            quic.probe = None;
            return false;
        }
        now >= probe.deadline
    }

    pub(super) fn probe_deadline(&self) -> Option<Instant> {
        match &self.link {
            Link::Quic(quic) => quic.probe.map(|probe| probe.deadline),
            Link::Tcp(_) => None,
        }
    }

    pub(super) fn take_signals(&mut self, now: Instant, unix_secs: u64) -> Vec<Signal> {
        let mut signals = Vec::new();
        match &mut self.link {
            Link::Quic(quic) => {
                while let Some(event) = quic.connection.poll() {
                    match event {
                        Event::Connected => match read_quic_delegation(&quic.connection, unix_secs) {
                            Ok((publisher, not_after)) => {
                                self.publisher = Some(publisher);
                                self.not_after = Some(not_after);
                                self.connected_at = Some(now);
                                signals.push(Signal::Connected { not_after });
                            }
                            Err(error) => {
                                signals.push(Signal::Failed(error));
                                break;
                            }
                        },
                        Event::ConnectionLost { reason } => {
                            signals.push(Signal::Failed(classify_quic_error(&reason)));
                        }
                        Event::Stream(StreamEvent::Readable { id }) => {
                            let demand = quic.demands.get_mut(&id);
                            read_quic_stream(&mut quic.connection, id, demand, &mut signals);
                        }
                        Event::Stream(StreamEvent::Writable { id }) => quic.write_unsent(id),
                        _ => {}
                    }
                }
            }
            Link::Tcp(tcp) => {
                while let Some(input) = tcp.inbox.pop_front() {
                    match input {
                        TcpInput::HandshakeDone => match read_tcp_delegation(tcp.link.tls(), unix_secs) {
                            Ok((publisher, not_after)) => {
                                self.publisher = Some(publisher);
                                self.not_after = Some(not_after);
                                self.connected_at = Some(now);
                                signals.push(Signal::Connected { not_after });
                            }
                            Err(error) => {
                                tcp.fail(error);
                                tcp.inbox.clear();
                            }
                        },
                        TcpInput::Mux(event) => read_mux_event(tcp, event, &mut signals),
                    }
                }
                signals.extend(tcp.failure.clone().map(Signal::Failed));
            }
        }
        signals
    }
}

pub(super) enum Link {
    Quic(QuicConn),
    Tcp(Box<TcpConn>),
}

#[rustfmt::skip]
pub(super) struct QuicConn {
    pub(super) family     : usize,
    pub(super) handle     : ConnectionHandle,
    pub(super) connection : Connection,
    pub(super) is_drained : bool,
    unsent  : HashMap<StreamId, Vec<Bytes>>,
    /// Bytes each stream of a guest may still read, which a stream without an entry does not limit.
    demands : HashMap<StreamId, usize>,
    probe   : Option<Probe>,
    /// Next keep-alive deadline and last observed peer frame count while a long-timeout call is active.
    ping    : Option<Probe>,
}

impl QuicConn {
    pub(super) fn new(family: usize, handle: ConnectionHandle, connection: Connection) -> Self {
        Self {
            family,
            handle,
            connection,
            is_drained: false,
            unsent: HashMap::new(),
            demands: HashMap::new(),
            probe: None,
            ping: None,
        }
    }

    /// The streams whose unsent request bytes or read allowance the connection keeps.
    #[cfg(test)]
    pub(super) fn collect_kept_streams(&self) -> Vec<StreamId> {
        self.unsent.keys().chain(self.demands.keys()).copied().collect()
    }

    fn write_unsent(&mut self, stream: StreamId) {
        let Some(tail) = self.unsent.get_mut(&stream) else {
            return;
        };
        let mut send = self.connection.send_stream(stream);
        // @INVARIANT `quinn-proto` emits `Writable` only after returning `Blocked`, so partial writes loop until `Blocked`
        loop {
            match send.write_chunks(tail) {
                Ok(_) if tail.iter().all(Bytes::is_empty) => {
                    let _ = send.finish();
                    break;
                }
                Ok(_) => {}
                Err(WriteError::Blocked) => return,
                Err(WriteError::Stopped(code)) => {
                    let _ = send.reset(code);
                    break;
                }
                Err(WriteError::ClosedStream) => break,
            }
        }
        self.unsent.remove(&stream);
    }
}

#[rustfmt::skip]
pub(super) struct TcpConn {
    pub(super) token : Token,
    socket           : TcpSocket,
    link             : TlsMux,
    is_connected     : bool,
    is_write_armed   : bool,
    inbox            : VecDeque<TcpInput>,
    failure          : Option<AttemptError>,
    opened_at        : Instant,
    /// Elapsed TCP connect handshake duration (SYN to SYN-ACK).
    connect_rtt      : Option<Duration>,
}

impl TcpConn {
    /// `socket` is registered for `READABLE` and `WRITABLE` while it connects.
    pub(super) fn new(token: Token, socket: TcpStream, link: TlsMux, now: Instant) -> Self {
        Self {
            token,
            socket: TcpSocket::Os(socket),
            link,
            is_connected: false,
            is_write_armed: true,
            inbox: VecDeque::new(),
            failure: None,
            opened_at: now,
            connect_rtt: None,
        }
    }

    /// A connection over `socket` in memory, which counts as connected at once and stays outside the poll.
    #[cfg(test)]
    pub(super) fn new_in_memory(token: Token, socket: MemorySocket, link: TlsMux, now: Instant) -> Self {
        Self {
            token,
            socket: TcpSocket::Memory(socket),
            link,
            is_connected: true,
            is_write_armed: false,
            inbox: VecDeque::new(),
            failure: None,
            opened_at: now,
            connect_rtt: Some(Duration::ZERO),
        }
    }

    pub(super) fn serve_write(&mut self, scratch: &mut [u8], now: Instant) {
        self.check_connect(now);
        self.flush(scratch);
    }

    /// Reads at most `budget` bytes and returns `true` when the budget stopped the read before `WouldBlock`, so the
    /// socket still holds bytes that a later turn reads.
    pub(super) fn read_socket(&mut self, buffer: &mut [u8], now: Instant, budget: usize) -> bool {
        if !self.is_connected || self.failure.is_some() {
            return false;
        }
        let mut total_read = 0;
        while total_read < budget {
            let room = (budget - total_read).min(buffer.len());
            #[expect(clippy::indexing_slicing, reason = "room is at most buffer.len()")]
            let read = self.socket.read(&mut buffer[..room]);
            let len = match read {
                Ok(0) => {
                    self.fail(AttemptError::Connect("server closed the connection".to_owned()));
                    return false;
                }
                Ok(len) => len,
                Err(error) if error.kind() == ErrorKind::WouldBlock => return false,
                Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                Err(error) => {
                    self.fail(AttemptError::Connect(error.to_string()));
                    return false;
                }
            };
            total_read += len;
            let was_ready = self.link.is_ready();
            let mut events = Vec::new();
            #[expect(clippy::indexing_slicing, reason = "a read returns at most room bytes")]
            let fed = self.link.feed_tls(&buffer[..len], now, &mut events);
            if !was_ready && self.link.is_ready() {
                self.inbox.push_back(TcpInput::HandshakeDone);
            }
            self.inbox.extend(events.into_iter().map(TcpInput::Mux));
            if let Err(error) = fed {
                self.fail(classify_link_error(error));
                return false;
            }
        }
        true
    }

    pub(super) fn flush(&mut self, scratch: &mut [u8]) {
        if !self.is_connected || self.failure.is_some() {
            return;
        }
        match self.link.write_tls(scratch, &mut self.socket) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::WouldBlock => {}
            Err(error) => self.fail(AttemptError::Connect(error.to_string())),
        }
    }

    pub(super) fn rearm(&mut self, registry: &Registry) {
        let wants_writable = self.failure.is_none() && (!self.is_connected || self.link.has_unsent());
        if let Some(socket) = self.socket.os_mut() {
            rearm_writable(registry, socket, self.token, &mut self.is_write_armed, wants_writable);
        }
    }

    pub(super) fn has_failure(&self) -> bool {
        self.failure.is_some()
    }

    pub(super) fn mux_mut(&mut self) -> &mut TcpMux {
        self.link.mux_mut()
    }

    pub(super) fn deregister(&mut self, registry: &Registry) {
        if let Some(socket) = self.socket.os_mut() {
            let _ = registry.deregister(socket);
        }
    }

    pub(super) fn fail(&mut self, error: AttemptError) {
        self.failure.get_or_insert(error);
    }

    pub(super) fn find_peer_address(&self) -> Option<SocketAddr> {
        match &self.socket {
            TcpSocket::Os(socket) => socket.peer_addr().ok(),
            #[cfg(test)]
            TcpSocket::Memory(_) => None,
        }
    }

    #[cfg(test)]
    pub(super) fn peek_unread_len(&self, buffer: &mut [u8]) -> usize {
        match &self.socket {
            TcpSocket::Os(socket) => socket.peek(buffer).unwrap_or(0),
            TcpSocket::Memory(_) => 0,
        }
    }

    #[cfg(test)]
    pub(super) fn is_handshake_done(&self) -> bool {
        self.link.is_ready()
    }

    fn check_connect(&mut self, now: Instant) {
        if self.is_connected || self.failure.is_some() {
            return;
        }
        let Some(socket) = self.socket.os_mut() else {
            return;
        };
        match (socket.take_error(), socket.peer_addr()) {
            (Ok(Some(error)) | Err(error), _) => self.fail(classify_connect_error(&error)),
            // Windows AFD clears WRITABLE when delivering an event without WouldBlock, so rearm restores it
            (Ok(None), Err(error)) if error.kind() == ErrorKind::NotConnected => {
                self.is_write_armed = false;
            }
            (Ok(None), Err(error)) => self.fail(classify_connect_error(&error)),
            (Ok(None), Ok(_)) => {
                self.is_connected = true;
                self.connect_rtt = Some(now.saturating_duration_since(self.opened_at));
                let _ = socket.set_nodelay(true);
            }
        }
    }
}

pub(super) struct UdpEndpoint {
    pub(super) port: UdpPort,
    pub(super) endpoint: Endpoint,
}

impl UdpEndpoint {
    pub(super) fn new(port: UdpPort, endpoint: Endpoint) -> Self {
        Self { port, endpoint }
    }

    pub(super) fn flush(&mut self, quic: &mut QuicConn, now: Instant, buffer: &mut Vec<u8>) {
        while let Some(event) = quic.connection.poll_endpoint_events() {
            if event.is_drained() {
                quic.is_drained = true;
            }
            if let Some(reply) = self.endpoint.handle_event(quic.handle, event) {
                quic.connection.handle_event(reply);
            }
        }
        if self.port.has_blocked() {
            return;
        }
        loop {
            let max_datagrams = self.port.max_datagrams();
            buffer.clear();
            let Some(transmit) = quic.connection.poll_transmit(now, max_datagrams, buffer) else {
                return;
            };
            #[expect(
                clippy::indexing_slicing,
                reason = "poll_transmit wrote transmit.size bytes into buffer"
            )]
            let bytes = &buffer[..transmit.size];
            if !self.port.send(transmit, bytes) {
                return;
            }
        }
    }
}

/// Classifies a QUIC connection failure. A local `UnknownCA` is `KeyMismatch`, a `HandshakeFailure` the server sent is
/// `NotNakServer`, and a `NoApplicationProtocol` from either side is `NoNakProtocol`.
pub(super) fn classify_quic_error(error: &ConnectionError) -> AttemptError {
    let (code, is_local) = match error {
        ConnectionError::TransportError(error) => (u64::from(error.code), true),
        ConnectionError::ConnectionClosed(close) => (u64::from(close.error_code), false),
        error => return AttemptError::Connect(error.to_string()),
    };
    if !CRYPTO_ERROR_CODES.contains(&code) {
        return AttemptError::Connect(error.to_string());
    }
    match AlertDescription::from((code - CRYPTO_ERROR_CODES.start()) as u8) {
        AlertDescription::UnknownCA if is_local => AttemptError::KeyMismatch,
        AlertDescription::HandshakeFailure if !is_local => AttemptError::NotNakServer,
        AlertDescription::NoApplicationProtocol => AttemptError::NoNakProtocol,
        alert => AttemptError::Tls(format!("{alert:?}")),
    }
}

pub(super) fn classify_tls_error(error: &rustls::Error) -> AttemptError {
    match error {
        rustls::Error::InvalidCertificate(CertificateError::UnknownIssuer) => AttemptError::KeyMismatch,
        rustls::Error::InvalidCertificate(error) => {
            AttemptError::Tls(format!("{:?}", AlertDescription::from(error.clone())))
        }
        rustls::Error::AlertReceived(AlertDescription::HandshakeFailure) => AttemptError::NotNakServer,
        rustls::Error::AlertReceived(AlertDescription::NoApplicationProtocol)
        | rustls::Error::NoApplicationProtocol => AttemptError::NoNakProtocol,
        rustls::Error::AlertReceived(alert) => AttemptError::Tls(format!("{alert:?}")),
        error => AttemptError::Tls(error.to_string()),
    }
}

enum TcpInput {
    HandshakeDone,
    Mux(MuxEvent),
}

/// The socket of a TCP connection, which a test replaces with a pair of byte queues in memory.
enum TcpSocket {
    Os(TcpStream),
    #[cfg(test)]
    Memory(MemorySocket),
}

impl TcpSocket {
    fn os_mut(&mut self) -> Option<&mut TcpStream> {
        match self {
            Self::Os(socket) => Some(socket),
            #[cfg(test)]
            Self::Memory(_) => None,
        }
    }
}

impl Read for TcpSocket {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Os(socket) => socket.read(buffer),
            #[cfg(test)]
            Self::Memory(socket) => socket.read(buffer),
        }
    }
}

impl Write for TcpSocket {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        match self {
            Self::Os(socket) => socket.write(bytes),
            #[cfg(test)]
            Self::Memory(socket) => socket.write(bytes),
        }
    }

    fn write_vectored(&mut self, slices: &[IoSlice<'_>]) -> io::Result<usize> {
        match self {
            Self::Os(socket) => socket.write_vectored(slices),
            #[cfg(test)]
            Self::Memory(socket) => socket.write_vectored(slices),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Os(socket) => socket.flush(),
            #[cfg(test)]
            Self::Memory(socket) => socket.flush(),
        }
    }
}

#[derive(Copy, Clone)]
struct Probe {
    frames: u64,
    deadline: Instant,
}

fn count_authenticated_frames(connection: &Connection) -> u64 {
    let rx = &connection.stats().frame_rx;
    rx.acks + rx.stream
}

fn classify_link_error(error: TlsMuxError) -> AttemptError {
    match error {
        TlsMuxError::Tls(error) => classify_tls_error(&error),
        TlsMuxError::NoApplicationProtocol => classify_tls_error(&rustls::Error::NoApplicationProtocol),
        TlsMuxError::Mux(error) => AttemptError::Connect(error.to_string()),
        TlsMuxError::Closed => AttemptError::Connect("server closed the connection".to_owned()),
        TlsMuxError::Io(error) => AttemptError::Connect(error.to_string()),
    }
}

fn classify_connect_error(error: &io::Error) -> AttemptError {
    if error.kind() == ErrorKind::ConnectionRefused {
        AttemptError::Refused(error.to_string())
    } else {
        AttemptError::Connect(error.to_string())
    }
}

fn read_mux_event(tcp: &mut TcpConn, event: MuxEvent, signals: &mut Vec<Signal>) {
    match event {
        MuxEvent::Headers { stream_id, payload } | MuxEvent::Data { stream_id, payload } => {
            signals.push(Signal::Bytes {
                stream: StreamKey::Tcp(stream_id),
                bytes: Bytes::from(payload),
            });
        }
        MuxEvent::Fin { stream_id } => signals.push(Signal::End {
            stream: StreamKey::Tcp(stream_id),
        }),
        MuxEvent::Reset { stream_id, code } => signals.push(Signal::Reset {
            stream: StreamKey::Tcp(stream_id),
            code: u64::from(code),
        }),
        MuxEvent::Stopped { stream_id, code } => tcp.link.mux_mut().reset_send(stream_id, code),
    }
}

// Reads up to `demand` bytes and stops once `demand` reaches `0` because `chunks.next(0)` yields an empty chunk while
// data remains buffered. At a demand of `0`, leaves incoming data unread inside the window and checks only for peer resets
fn read_quic_stream(
    connection: &mut Connection,
    id: StreamId,
    mut demand: Option<&mut usize>,
    signals: &mut Vec<Signal>,
) {
    let stream = StreamKey::Quic(id);
    if demand.as_deref() == Some(&0) {
        if let Ok(Some(code)) = connection.recv_stream(id).received_reset() {
            let code = code.into_inner();
            signals.push(Signal::Reset { stream, code });
        }
        return;
    }
    let mut recv = connection.recv_stream(id);
    let Ok(mut chunks) = recv.read(true) else {
        return;
    };
    loop {
        let max_len = demand.as_deref().copied().unwrap_or(usize::MAX);
        match chunks.next(max_len) {
            Ok(Some(chunk)) => {
                let len = chunk.bytes.len();
                signals.push(Signal::Bytes {
                    stream,
                    bytes: chunk.bytes,
                });
                if let Some(demand) = demand.as_deref_mut() {
                    *demand -= len;
                    if *demand == 0 {
                        break;
                    }
                }
            }
            Ok(None) => {
                signals.push(Signal::End { stream });
                break;
            }
            Err(ReadError::Blocked) => break,
            Err(ReadError::Reset(code)) => {
                signals.push(Signal::Reset {
                    stream,
                    code: code.into_inner(),
                });
                break;
            }
        }
    }
    let _ = chunks.finalize();
}

// @SECURITY Resumed QUIC sessions carry the ticket's leaf certificate, so re-check delegation expiry on every connect
fn read_quic_delegation(connection: &Connection, unix_secs: u64) -> Result<(PublisherChain, u64), AttemptError> {
    let certs = connection
        .crypto_session()
        .peer_identity()
        .and_then(|identity| identity.downcast::<Vec<CertificateDer<'static>>>().ok())
        .ok_or_else(|| AttemptError::Tls("BadCertificate".to_owned()))?;
    parse_delegation_keys(&certs, unix_secs)
}

fn read_tcp_delegation(tls: &rustls::Connection, unix_secs: u64) -> Result<(PublisherChain, u64), AttemptError> {
    let certs = tls
        .peer_certificates()
        .ok_or_else(|| AttemptError::Tls("BadCertificate".to_owned()))?;
    parse_delegation_keys(certs, unix_secs)
}

fn parse_delegation_keys(certs: &[CertificateDer<'_>], unix_secs: u64) -> Result<(PublisherChain, u64), AttemptError> {
    let delegation = parse_peer_delegation(certs, unix_secs).map_err(|error| match error {
        PeerDelegationError::Validity(refusal) => AttemptError::Validity(refusal),
        _ => AttemptError::Tls("BadCertificate".to_owned()),
    })?;
    Ok((
        PublisherChain::from_chain(delegation.publisher_pubkey, delegation.key_chain),
        delegation.not_after,
    ))
}

/// One end of a TCP connection in memory, which reads what the other end wrote and reads its end once that end drops.
#[cfg(test)]
pub(crate) struct MemorySocket {
    inbound: Arc<Mutex<MemoryQueue>>,
    outbound: Arc<Mutex<MemoryQueue>>,
}

#[cfg(test)]
impl MemorySocket {
    /// The two ends of one connection.
    pub(crate) fn pair() -> (Self, Self) {
        let ahead = Arc::new(Mutex::new(MemoryQueue::default()));
        let back = Arc::new(Mutex::new(MemoryQueue::default()));
        let near = Self {
            inbound: Arc::clone(&back),
            outbound: Arc::clone(&ahead),
        };
        let far = Self {
            inbound: ahead,
            outbound: back,
        };
        (near, far)
    }

    /// The bytes both ends have read so far, a count that grows while bytes move between them.
    pub(crate) fn count_moved(&self) -> u64 {
        lock_queue(&self.inbound).moved + lock_queue(&self.outbound).moved
    }
}

#[cfg(test)]
impl Read for MemorySocket {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let mut inbound = lock_queue(&self.inbound);
        if inbound.bytes.is_empty() {
            if inbound.is_writer_gone {
                return Ok(0);
            }
            return Err(ErrorKind::WouldBlock.into());
        }
        let len = buffer.len().min(inbound.bytes.len());
        for (slot, byte) in buffer.iter_mut().zip(inbound.bytes.drain(..len)) {
            *slot = byte;
        }
        inbound.moved += len as u64;
        Ok(len)
    }
}

#[cfg(test)]
impl Write for MemorySocket {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let mut outbound = lock_queue(&self.outbound);
        if outbound.is_reader_gone {
            return Err(ErrorKind::BrokenPipe.into());
        }
        outbound.bytes.extend(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
impl Drop for MemorySocket {
    fn drop(&mut self) {
        lock_queue(&self.outbound).is_writer_gone = true;
        lock_queue(&self.inbound).is_reader_gone = true;
    }
}

/// The bytes one end of a connection in memory wrote and the other end has not read yet.
#[cfg(test)]
#[derive(Default)]
struct MemoryQueue {
    bytes: VecDeque<u8>,
    moved: u64,
    is_writer_gone: bool,
    is_reader_gone: bool,
}

#[cfg(test)]
fn lock_queue(queue: &Mutex<MemoryQueue>) -> MutexGuard<'_, MemoryQueue> {
    crate::crash_report::ignore_poison(queue.lock())
}

#[cfg(test)]
mod tests;
