//! Sans-IO `nak/1` server state machine driving `quinn-proto` QUIC and the TLS-over-TCP credit mux on one I/O thread.
//! Callers supply `now` on every event so tests can drive the core deterministically without sockets or timers.

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::hash::Hash;
use std::io::{ErrorKind, Write};
use std::mem;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::{Bytes, BytesMut};
use quinn_proto::{
    Connection, ConnectionError, ConnectionHandle, DatagramEvent, Dir, EcnCodepoint, Endpoint,
    EndpointConfig, Event, FinishError, ReadError, StreamEvent, StreamId, Transmit, VarInt,
    WriteError,
};
use rustls::ServerConnection;

use nak_abi::wire::{
    CONTENT_BYTES, CONTENT_UTF8, ERR_BODY_IGNORED, ERR_CANCELLED, ERR_PROTOCOL,
    FLIGHT1_CATALOG_FOLLOWS, FLIGHT1_NAK_FOLLOWS, FLIGHT1_NOT_FOUND, Flight1RequestHeader,
    Flight1ResponseHeader, MAX_REQUEST_HEADERS_BYTES, MAX_SQE_META_PAIRS,
    MUX_INITIAL_REQ_STREAM_CREDIT, OUTCOME_GATEWAY_ERROR, OUTCOME_OK, REQ_FLAG_0RTT, RequestHeader,
    ResponseHeader, TRANSPORT_ERR_INVALID_ARG, TRANSPORT_ERR_NOT_FOUND, WIRE_OP_FETCH_SYM,
    WIRE_OP_LIST_APPS, WIRE_OP_OPEN_APP, is_valid_slug, validate_flight1_request_header,
    validate_meta_bytes, validate_request_header,
};
use nak_transport::{
    Clock, MuxError, MuxEvent, SERVER_SEND_WINDOW, ServerSessionStore, TLS_MUX_SCRATCH_SIZE,
    TlsMux, TlsMuxError, build_server_quic_config, build_server_tls_config,
};

use crate::catalog::{Catalog, Route};
use crate::limits::{
    HANDSHAKE_TIMEOUT, HEADER_TIMEOUT, IpKey, PeerGuard, QuicDecision, RejectionReason,
    SharedLimits,
};
use crate::startup::Site;

const RESPONSE_CHUNK_SIZE: usize = 64 * 1024;
const MAX_ENDPOINT_REPLIES: usize = 512;
const TIMER_FLOOR: Duration = Duration::from_millis(1);
const FLIGHT1_REQUEST_SIZE: usize = size_of::<Flight1RequestHeader>();
const REQUEST_SIZE: usize = size_of::<RequestHeader>();
const QUIC_CRYPTO_ERROR_START: u64 = 0x0100;
const QUIC_CRYPTO_ERROR_END: u64 = 0x01FF;

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct TcpId(pub(crate) usize);

#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum TimerTarget {
    Quic(usize),
    Tcp(usize),
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum TcpState {
    Open,
    Blocked,
    /// Connection was removed from the core and its socket should close.
    Closed,
}

/// Shared endpoint, QUIC, TLS, and admission state across server I/O threads (reset key, token log, tickets, and limits).
#[derive(Clone)]
pub(crate) struct ServerConfigs {
    pub(crate) endpoint: Arc<EndpointConfig>,
    pub(crate) quic: Arc<quinn_proto::ServerConfig>,
    pub(crate) tcp: Arc<rustls::ServerConfig>,
    pub(crate) shared: Arc<SharedLimits>,
}

impl ServerConfigs {
    pub(crate) fn build(site: &Site, clock: Arc<dyn Clock>) -> Result<Self, String> {
        let sessions = Arc::new(ServerSessionStore::new(site.not_after, clock.clone()));
        let quic = build_server_quic_config(
            site.cert_der.clone(),
            &site.server_seed,
            sessions,
            clock.clone(),
        )
        .map_err(|error| format!("failed to build QUIC config: {error}"))?;
        let tcp = build_server_tls_config(site.cert_der.clone(), &site.server_seed, clock)
            .map_err(|error| format!("failed to build TLS config: {error}"))?;
        let shared = SharedLimits::new(site.limits, site.not_after, site.startup_secs);
        Ok(Self {
            endpoint: Arc::new(EndpointConfig::default()),
            quic,
            tcp,
            shared,
        })
    }
}

#[rustfmt::skip]
pub(crate) struct ServerCore {
    catalog            : Arc<Catalog>,
    tcp_config         : Arc<rustls::ServerConfig>,
    shared             : Arc<SharedLimits>,
    endpoint           : Endpoint,
    quic               : HashMap<ConnectionHandle, QuicPeer>,
    next_quic_gen      : u64,
    /// Active QUIC connections with pending transmits, rotated one batch per `poll_transmit` call for fairness.
    ready_quic         : VecDeque<(ConnectionHandle, u64)>,
    paused_quic        : VecDeque<(ConnectionHandle, u64)>,
    tcp                : HashMap<TcpId, TcpPeer>,
    next_tcp_id        : usize,
    ready_tcp          : VecDeque<TcpId>,
    paused_tcp         : VecDeque<TcpId>,
    timers             : BTreeSet<(Instant, TimerTarget)>,
    endpoint_replies   : VecDeque<(Transmit, Vec<u8>)>,
    next_from_endpoint : bool,
    scratch            : Box<[u8]>,
}

impl ServerCore {
    pub(crate) fn new(catalog: Arc<Catalog>, configs: &ServerConfigs) -> Self {
        Self {
            catalog,
            tcp_config: configs.tcp.clone(),
            shared: configs.shared.clone(),
            endpoint: Endpoint::new(
                configs.endpoint.clone(),
                Some(configs.quic.clone()),
                true,
                None,
            ),
            quic: HashMap::new(),
            next_quic_gen: 0,
            ready_quic: VecDeque::new(),
            paused_quic: VecDeque::new(),
            tcp: HashMap::new(),
            next_tcp_id: 0,
            ready_tcp: VecDeque::new(),
            paused_tcp: VecDeque::new(),
            timers: BTreeSet::new(),
            endpoint_replies: VecDeque::new(),
            next_from_endpoint: true,
            scratch: vec![0; TLS_MUX_SCRATCH_SIZE].into_boxed_slice(),
        }
    }

    pub(crate) fn shared(&self) -> &Arc<SharedLimits> {
        &self.shared
    }

    pub(crate) fn handle_datagram(
        &mut self,
        now: Instant,
        remote: SocketAddr,
        local_ip: Option<IpAddr>,
        ecn: Option<EcnCodepoint>,
        data: BytesMut,
    ) {
        let mut buffer = Vec::new();
        match self
            .endpoint
            .handle(now, remote, local_ip, ecn, data, &mut buffer)
        {
            Some(DatagramEvent::NewConnection(incoming)) => {
                let ip_key = IpKey::from_ip(incoming.remote_address().ip());
                let is_validated = incoming.remote_address_validated();
                let mut reply = Vec::new();
                match self.shared.admit_quic(ip_key, is_validated, now) {
                    QuicDecision::Accept(guard) => {
                        match self.endpoint.accept(incoming, now, &mut reply, None) {
                            Ok((handle, connection)) => {
                                let generation = self.next_quic_gen;
                                self.next_quic_gen += 1;
                                self.quic.insert(
                                    handle,
                                    QuicPeer {
                                        connection,
                                        exchanges: HashMap::new(),
                                        paused_reads: VecDeque::new(),
                                        ip_key,
                                        guard,
                                        handshake_deadline: Some(now + HANDSHAKE_TIMEOUT),
                                        generation,
                                        queued_tx: false,
                                        is_mem_paused: false,
                                        armed_deadline: None,
                                    },
                                );
                                self.drive_quic(handle, now);
                            }
                            Err(error) => {
                                drop(guard);
                                self.shared
                                    .record_rejection(classify_quic_error(&error.cause), now);
                                if let Some(transmit) = error.response {
                                    self.push_endpoint_reply(transmit, reply);
                                }
                            }
                        }
                    }
                    QuicDecision::Retry => {
                        if let Ok(transmit) = self.endpoint.retry(incoming, &mut reply) {
                            self.push_endpoint_reply(transmit, reply);
                        }
                    }
                    QuicDecision::Refuse => {
                        let transmit = self.endpoint.refuse(incoming, &mut reply);
                        self.push_endpoint_reply(transmit, reply);
                    }
                    QuicDecision::Ignore => self.endpoint.ignore(incoming),
                }
            }
            Some(DatagramEvent::ConnectionEvent(handle, event)) => {
                if let Some(peer) = self.quic.get_mut(&handle) {
                    peer.connection.handle_event(event);
                    self.drive_quic(handle, now);
                }
            }
            Some(DatagramEvent::Response(transmit)) => {
                self.push_endpoint_reply(transmit, buffer);
            }
            None => {}
        }
    }

    pub(crate) fn poll_transmit(
        &mut self,
        now: Instant,
        max_datagrams: usize,
        buffer: &mut Vec<u8>,
    ) -> Option<Transmit> {
        buffer.clear();
        let prefer_endpoint = self.next_from_endpoint || self.ready_quic.is_empty();
        if prefer_endpoint && let Some((transmit, bytes)) = self.endpoint_replies.pop_front() {
            self.next_from_endpoint = false;
            buffer.extend_from_slice(&bytes);
            return Some(transmit);
        }
        self.next_from_endpoint = true;
        while let Some((handle, generation)) = self.ready_quic.pop_front() {
            let Some(peer) = self.quic.get_mut(&handle) else {
                continue;
            };
            if peer.generation != generation {
                continue;
            }
            let transmit = peer.connection.poll_transmit(now, max_datagrams, buffer);
            if transmit.is_some() {
                self.ready_quic.push_back((handle, generation));
            } else {
                peer.queued_tx = false;
            }
            // @INVARIANT `quinn-proto` updates PTO and pacing deadlines inside `poll_transmit`
            self.sync_quic_timer(handle, None);
            if let Some(transmit) = transmit {
                return Some(transmit);
            }
        }
        if let Some((transmit, bytes)) = self.endpoint_replies.pop_front() {
            buffer.extend_from_slice(&bytes);
            return Some(transmit);
        }
        None
    }

    pub(crate) fn accept_tcp(&mut self, remote: SocketAddr, now: Instant) -> Option<TcpId> {
        let ip_key = IpKey::from_ip(remote.ip());
        let guard = self.shared.admit_tcp(ip_key, now)?;
        let tls = ServerConnection::new(self.tcp_config.clone())
            .expect("a config built by build_server_tls_config opens a connection");
        let id = TcpId(self.next_tcp_id);
        self.next_tcp_id += 1;
        let link = TlsMux::new(tls, now);
        self.tcp.insert(
            id,
            TcpPeer {
                link,
                exchanges: HashMap::new(),
                guard,
                handshake_deadline: Some(now + HANDSHAKE_TIMEOUT),
                queued_flush: false,
                armed_deadline: None,
            },
        );
        self.sync_tcp_timer(id);
        Some(id)
    }

    pub(crate) fn handle_tcp_bytes(&mut self, id: TcpId, bytes: &[u8], now: Instant) -> bool {
        self.pause_tcp_credit(id);
        let Some(peer) = self.tcp.get_mut(&id) else {
            return false;
        };
        let mut events = Vec::new();
        let fed = peer.link.feed_tls(bytes, now, &mut events);
        if peer.link.is_ready() {
            peer.handshake_deadline = None;
        }
        let mut has_violation = false;
        for event in events {
            if peer.handle_event(event, &self.catalog, now).is_err() {
                peer.close();
                self.shared
                    .record_rejection(RejectionReason::ProtocolError, now);
                has_violation = true;
                break;
            }
        }
        if !has_violation {
            match fed {
                Ok(()) => {}
                // rustls already queued the fatal alert record, which flushes on the next poll without sending close_notify
                Err(TlsMuxError::Tls(_)) => {
                    peer.exchanges.clear();
                    self.shared
                        .record_rejection(RejectionReason::TlsOrAlpn, now);
                }
                Err(TlsMuxError::NoApplicationProtocol) => {
                    peer.close();
                    self.shared
                        .record_rejection(RejectionReason::TlsOrAlpn, now);
                }
                Err(TlsMuxError::Mux(MuxError::Protocol(_))) => {
                    peer.close();
                    self.shared
                        .record_rejection(RejectionReason::ProtocolError, now);
                }
                Err(_) => peer.close(),
            }
        }
        peer.sync_memory();
        let is_open = !peer.link.is_closing();
        self.pause_tcp_credit(id);
        self.resume_memory_paused(now);
        self.sync_tcp_timer(id);
        self.enqueue_tcp(id);
        is_open
    }

    pub(crate) fn handle_tcp_eof(&mut self, id: TcpId, now: Instant) {
        self.remove_tcp(id);
        self.resume_memory_paused(now);
    }

    pub(crate) fn poll_ready_tcp(&mut self) -> Option<TcpId> {
        while let Some(id) = self.ready_tcp.pop_front() {
            match self.tcp.get_mut(&id) {
                Some(peer) if peer.queued_flush => {
                    peer.queued_flush = false;
                    return Some(id);
                }
                Some(_) => {}
                // Yield removed connections (such as idle timeouts) so `IoLoop` closes and deregisters their socket
                None => return Some(id),
            }
        }
        None
    }

    pub(crate) fn poll_tcp_bytes(
        &mut self,
        id: TcpId,
        socket: &mut dyn Write,
        now: Instant,
    ) -> TcpState {
        let Some(peer) = self.tcp.get_mut(&id) else {
            return TcpState::Closed;
        };
        peer.queued_flush = false;
        let written = loop {
            let has_refilled = !peer.link.is_closing() && peer.refill_responses();
            match peer.link.write_tls(&mut self.scratch, socket) {
                Ok(()) if has_refilled => {}
                written => break written,
            }
        };
        // @SECURITY Drop closing connections immediately if the socket blocks or errors so a stalled peer cannot pin state
        let state = match written {
            Ok(()) if !peer.link.is_closing() => TcpState::Open,
            Err(error) if error.kind() == ErrorKind::WouldBlock && !peer.link.is_closing() => {
                TcpState::Blocked
            }
            _ => TcpState::Closed,
        };
        if state == TcpState::Closed {
            self.remove_tcp(id);
        } else {
            if let Some(peer) = self.tcp.get_mut(&id) {
                peer.sync_memory();
            }
            self.sync_tcp_timer(id);
            self.pause_tcp_credit(id);
        }
        self.resume_memory_paused(now);
        state
    }

    pub(crate) fn poll_timeout(&self) -> Option<Instant> {
        self.timers.first().map(|&(at, _)| at)
    }

    pub(crate) fn handle_timeout(&mut self, now: Instant) {
        // @INVARIANT `quinn-proto` advances `last_ack_eliciting` inside `poll_transmit`, so floor post-timeout deadlines
        // to `now + 1 ms` so each peer runs at most once per tick and blocked UDP sockets sleep between retries
        let floor = now.checked_add(TIMER_FLOOR);
        while let Some(&(at, target)) = self.timers.first() {
            if at > now {
                break;
            }
            self.timers.pop_first();
            match target {
                TimerTarget::Quic(index) => {
                    let handle = ConnectionHandle(index);
                    if let Some(peer) = self.quic.get_mut(&handle) {
                        peer.armed_deadline = None;
                        if !peer.connection.is_closed() {
                            if peer.handshake_deadline.is_some_and(|due| now >= due) {
                                peer.close_connection(now, ERR_PROTOCOL);
                                self.shared
                                    .record_rejection(RejectionReason::HandshakeTimeout, now);
                            } else if find_header_deadline(&peer.exchanges)
                                .is_some_and(|due| now >= due)
                            {
                                peer.close_connection(now, ERR_PROTOCOL);
                                self.shared
                                    .record_rejection(RejectionReason::HeaderTimeout, now);
                            }
                        }
                        peer.connection.handle_timeout(now);
                        self.drive_quic_inner(handle, now, floor);
                    }
                }
                TimerTarget::Tcp(raw_id) => {
                    let id = TcpId(raw_id);
                    let Some(peer) = self.tcp.get_mut(&id) else {
                        continue;
                    };
                    peer.armed_deadline = None;
                    if peer.link.is_closing() {
                        continue;
                    }
                    let timeout_reason = if peer.handshake_deadline.is_some_and(|due| now >= due) {
                        Some(Some(RejectionReason::HandshakeTimeout))
                    } else if peer.find_header_deadline().is_some_and(|due| now >= due) {
                        Some(Some(RejectionReason::HeaderTimeout))
                    } else if peer.link.mux_mut().handle_timeout(now).is_err() {
                        Some(None)
                    } else {
                        None
                    };
                    if let Some(reason) = timeout_reason {
                        let was_queued = peer.queued_flush;
                        self.tcp.remove(&id);
                        if !was_queued {
                            self.ready_tcp.push_back(id);
                        }
                        if let Some(reason) = reason {
                            self.shared.record_rejection(reason, now);
                        }
                    } else {
                        self.sync_tcp_timer(id);
                    }
                }
            }
        }
        self.resume_memory_paused_with_floor(now, floor);
    }

    pub(crate) fn resume_memory_paused(&mut self, now: Instant) {
        self.resume_memory_paused_with_floor(now, None);
    }

    fn resume_memory_paused_with_floor(&mut self, now: Instant, floor: Option<Instant>) {
        while !self.paused_quic.is_empty() || !self.paused_tcp.is_empty() {
            if self.shared.should_pause_for_memory() {
                break;
            }
            if let Some((handle, generation)) = self.paused_quic.pop_front() {
                let should_resume = match self.quic.get_mut(&handle) {
                    Some(peer) if peer.generation == generation => {
                        peer.is_mem_paused = false;
                        !peer.connection.is_closed() && !peer.paused_reads.is_empty()
                    }
                    _ => false,
                };
                if should_resume {
                    self.resume_quic_reads(handle, now, floor);
                }
            } else if let Some(id) = self.paused_tcp.pop_front() {
                let needs_flush = match self.tcp.get_mut(&id) {
                    Some(peer) if !peer.link.is_closing() => {
                        peer.link.mux_mut().set_credit_paused(false);
                        peer.link.mux().has_pending_write()
                    }
                    _ => false,
                };
                if needs_flush {
                    self.enqueue_tcp(id);
                }
            }
        }
    }

    fn resume_quic_reads(
        &mut self,
        handle: ConnectionHandle,
        now: Instant,
        floor: Option<Instant>,
    ) {
        loop {
            let Some(peer) = self.quic.get(&handle) else {
                return;
            };
            if peer.connection.is_closed() || peer.paused_reads.is_empty() {
                if let Some(peer) = self.quic.get_mut(&handle)
                    && peer.connection.is_closed()
                {
                    peer.paused_reads.clear();
                }
                break;
            }
            if self.shared.should_pause_for_memory() {
                break;
            }
            let Some(peer) = self.quic.get_mut(&handle) else {
                return;
            };
            let Some(stream_id) = peer.paused_reads.pop_front() else {
                break;
            };
            if let Some(exchange) = peer.exchanges.get_mut(&stream_id) {
                exchange.is_read_paused = false;
                if exchange.header_deadline.is_some() {
                    exchange.header_deadline = Some(now + HEADER_TIMEOUT);
                }
            }
            if peer.read_stream(stream_id, &self.catalog, now).is_err() {
                peer.close_connection(now, ERR_PROTOCOL);
                self.shared
                    .record_rejection(RejectionReason::ProtocolError, now);
                break;
            }
            peer.sync_memory();
        }
        self.drive_quic_inner(handle, now, floor);
    }

    fn pause_tcp_credit(&mut self, id: TcpId) {
        let can_pause = self
            .tcp
            .get(&id)
            .is_some_and(|peer| !peer.link.is_closing() && !peer.link.mux().is_credit_paused());
        if can_pause
            && self.shared.should_pause_for_memory()
            && let Some(peer) = self.tcp.get_mut(&id)
        {
            peer.link.mux_mut().set_credit_paused(true);
            self.paused_tcp.push_back(id);
        }
    }

    fn push_endpoint_reply(&mut self, transmit: Transmit, bytes: Vec<u8>) {
        if self.endpoint_replies.len() < MAX_ENDPOINT_REPLIES {
            self.endpoint_replies.push_back((transmit, bytes));
        }
    }

    fn drive_quic(&mut self, handle: ConnectionHandle, now: Instant) {
        self.drive_quic_inner(handle, now, None);
        self.resume_memory_paused(now);
    }

    fn drive_quic_inner(&mut self, handle: ConnectionHandle, now: Instant, floor: Option<Instant>) {
        loop {
            let Some(peer) = self.quic.get_mut(&handle) else {
                return;
            };
            while !peer.connection.is_closed() {
                let Some(event) = peer.connection.poll() else {
                    break;
                };
                if peer
                    .handle_event(event, &self.catalog, &self.shared, now)
                    .is_err()
                {
                    peer.close_connection(now, ERR_PROTOCOL);
                    self.shared
                        .record_rejection(RejectionReason::ProtocolError, now);
                    break;
                }
            }
            if !peer.paused_reads.is_empty() && !peer.is_mem_paused && !peer.connection.is_closed()
            {
                peer.is_mem_paused = true;
                self.paused_quic.push_back((handle, peer.generation));
            }
            peer.sync_memory();
            let mut has_replies = false;
            while let Some(event) = peer.connection.poll_endpoint_events() {
                let is_drained = event.is_drained();
                if let Some(reply) = self.endpoint.handle_event(handle, event) {
                    peer.connection.handle_event(reply);
                    has_replies = true;
                }
                if is_drained {
                    if let Some(removed) = self.quic.remove(&handle)
                        && let Some(at) = removed.armed_deadline
                    {
                        self.timers.remove(&(at, TimerTarget::Quic(handle.0)));
                    }
                    return;
                }
            }
            if !has_replies {
                if let Some(peer) = self.quic.get_mut(&handle)
                    && !peer.queued_tx
                {
                    peer.queued_tx = true;
                    self.ready_quic.push_back((handle, peer.generation));
                }
                self.sync_quic_timer(handle, floor);
                return;
            }
        }
    }

    fn enqueue_tcp(&mut self, id: TcpId) {
        if let Some(peer) = self.tcp.get_mut(&id)
            && !peer.queued_flush
        {
            peer.queued_flush = true;
            self.ready_tcp.push_back(id);
        }
    }

    fn remove_tcp(&mut self, id: TcpId) {
        if let Some(removed) = self.tcp.remove(&id)
            && let Some(at) = removed.armed_deadline
        {
            self.timers.remove(&(at, TimerTarget::Tcp(id.0)));
        }
    }

    fn sync_quic_timer(&mut self, handle: ConnectionHandle, floor: Option<Instant>) {
        let Some(peer) = self.quic.get_mut(&handle) else {
            return;
        };
        let quinn_next = peer
            .connection
            .poll_timeout()
            .map(|at| floor.map_or(at, |min| at.max(min)));
        let is_open = !peer.connection.is_closed();
        let next = [
            quinn_next,
            is_open.then_some(peer.handshake_deadline).flatten(),
            is_open
                .then(|| find_header_deadline(&peer.exchanges))
                .flatten(),
        ]
        .into_iter()
        .flatten()
        .min();
        update_timer(
            &mut self.timers,
            &mut peer.armed_deadline,
            next,
            TimerTarget::Quic(handle.0),
        );
    }

    fn sync_tcp_timer(&mut self, id: TcpId) {
        let Some(peer) = self.tcp.get_mut(&id) else {
            return;
        };
        let next = (!peer.link.is_closing())
            .then(|| {
                [
                    peer.link.mux().poll_timeout(),
                    peer.handshake_deadline,
                    peer.find_header_deadline(),
                ]
                .into_iter()
                .flatten()
                .min()
            })
            .flatten();
        update_timer(
            &mut self.timers,
            &mut peer.armed_deadline,
            next,
            TimerTarget::Tcp(id.0),
        );
    }
}

fn find_header_deadline<K>(exchanges: &HashMap<K, Exchange>) -> Option<Instant> {
    exchanges
        .values()
        .filter(|exchange| !exchange.is_read_paused)
        .filter_map(|exchange| exchange.header_deadline)
        .min()
}

fn classify_quic_error(error: &ConnectionError) -> RejectionReason {
    match error {
        ConnectionError::TimedOut => RejectionReason::HandshakeTimeout,
        ConnectionError::TransportError(err)
            if (QUIC_CRYPTO_ERROR_START..=QUIC_CRYPTO_ERROR_END).contains(&u64::from(err.code)) =>
        {
            RejectionReason::TlsOrAlpn
        }
        ConnectionError::ConnectionClosed(close)
            if (QUIC_CRYPTO_ERROR_START..=QUIC_CRYPTO_ERROR_END)
                .contains(&u64::from(close.error_code)) =>
        {
            RejectionReason::TlsOrAlpn
        }
        ConnectionError::TransportError(_) | ConnectionError::VersionMismatch => {
            RejectionReason::ProtocolError
        }
        _ => RejectionReason::TlsOrAlpn,
    }
}

fn update_timer(
    timers: &mut BTreeSet<(Instant, TimerTarget)>,
    armed: &mut Option<Instant>,
    next: Option<Instant>,
    target: TimerTarget,
) {
    if *armed == next {
        return;
    }
    if let Some(old) = *armed {
        timers.remove(&(old, target));
    }
    if let Some(at) = next {
        timers.insert((at, target));
    }
    *armed = next;
}

#[derive(Debug)]
struct Violation;

#[rustfmt::skip]
struct QuicPeer {
    connection         : Connection,
    exchanges          : HashMap<StreamId, Exchange>,
    paused_reads       : VecDeque<StreamId>,
    ip_key             : IpKey,
    guard              : PeerGuard,
    handshake_deadline : Option<Instant>,
    generation         : u64,
    queued_tx          : bool,
    is_mem_paused      : bool,
    armed_deadline     : Option<Instant>,
}

impl QuicPeer {
    fn close_connection(&mut self, now: Instant, code: u32) {
        self.connection
            .close(now, VarInt::from_u32(code), Bytes::new());
        self.clear_state();
    }

    fn clear_state(&mut self) {
        self.handshake_deadline = None;
        self.guard.finish_handshake();
        self.exchanges.clear();
        self.paused_reads.clear();
    }

    fn pause_stream_read(&mut self, id: StreamId) {
        if let Some(exchange) = self.exchanges.get_mut(&id)
            && !exchange.is_read_paused
        {
            exchange.is_read_paused = true;
            self.paused_reads.push_back(id);
        }
    }

    fn sync_memory(&mut self) {
        let request_bytes: usize = self
            .exchanges
            .values()
            .map(|exchange| exchange.request.capacity())
            .sum();
        let send_bytes: usize = self
            .exchanges
            .values()
            .map(|exchange| exchange.blocked_send_bytes)
            .sum();
        self.guard
            .sync_memory(request_bytes + send_bytes.min(SERVER_SEND_WINDOW as usize));
    }

    fn handle_event(
        &mut self,
        event: Event,
        catalog: &Catalog,
        shared: &Arc<SharedLimits>,
        now: Instant,
    ) -> Result<(), Violation> {
        match event {
            Event::Connected => {
                self.handshake_deadline = None;
                self.guard.finish_handshake();
                if !self.guard.admit_ip(self.ip_key, now) {
                    self.close_connection(now, ERR_PROTOCOL);
                }
            }
            Event::ConnectionLost { reason } => {
                if self.guard.is_handshaking() {
                    shared.record_rejection(classify_quic_error(&reason), now);
                }
                self.clear_state();
            }
            Event::Stream(StreamEvent::Opened { dir: Dir::Bi }) => {
                while let Some(id) = self.connection.streams().accept(Dir::Bi) {
                    // @SECURITY Server connections drop 1-RTT packets during the handshake, so streams opened while
                    // handshaking arrived in 0-RTT
                    let is_early = self.connection.is_handshaking();
                    self.exchanges.insert(id, Exchange::new(is_early));
                    if shared.should_pause_for_memory() {
                        self.pause_stream_read(id);
                    } else {
                        self.read_stream(id, catalog, now)?;
                    }
                }
            }
            Event::Stream(StreamEvent::Readable { id }) => {
                if shared.should_pause_for_memory() {
                    self.pause_stream_read(id);
                } else {
                    self.read_stream(id, catalog, now)?;
                }
            }
            Event::Stream(StreamEvent::Writable { id }) => self.write_stream(id),
            Event::Stream(StreamEvent::Finished { id }) => {
                if let Some(exchange) = self.exchanges.get_mut(&id) {
                    exchange.end_send();
                }
                forget_if_done(&mut self.exchanges, id);
            }
            Event::Stream(StreamEvent::Stopped { id, error_code }) => {
                let _ = self.connection.send_stream(id).reset(error_code);
                if let Some(exchange) = self.exchanges.get_mut(&id) {
                    exchange.end_send();
                }
                forget_if_done(&mut self.exchanges, id);
            }
            _ => {}
        }
        Ok(())
    }

    fn read_stream(
        &mut self,
        id: StreamId,
        catalog: &Catalog,
        now: Instant,
    ) -> Result<(), Violation> {
        let Some(exchange) = self.exchanges.get_mut(&id) else {
            return Ok(());
        };
        let mut recv = self.connection.recv_stream(id);
        let Ok(mut chunks) = recv.read(true) else {
            return Ok(());
        };
        let mut parsed = None;
        let mut outcome = Ok(());
        loop {
            match chunks.next(usize::MAX) {
                Ok(Some(chunk)) => match exchange.take(&chunk.bytes, false, catalog) {
                    Ok(Some(taken)) => parsed = Some(taken),
                    Ok(None) => {}
                    Err(violation) => {
                        outcome = Err(violation);
                        break;
                    }
                },
                Ok(None) => {
                    exchange.is_recv_done = true;
                    if exchange.expected_len != Some(exchange.received) {
                        outcome = Err(Violation);
                    }
                    break;
                }
                Err(ReadError::Blocked) => break,
                Err(ReadError::Reset(_)) => {
                    exchange.is_recv_done = true;
                    break;
                }
            }
        }
        let _ = chunks.finalize();
        outcome?;
        if exchange.is_recv_done {
            exchange.header_deadline = None;
            if exchange.expected_len.is_none() {
                let _ = self
                    .connection
                    .send_stream(id)
                    .reset(VarInt::from_u32(ERR_CANCELLED));
                exchange.end_send();
            }
        } else if exchange.expected_len.is_none() {
            exchange.header_deadline.get_or_insert(now + HEADER_TIMEOUT);
        }
        if let Some(parsed) = parsed {
            if parsed.stops_body && !exchange.is_recv_done {
                let _ = self
                    .connection
                    .recv_stream(id)
                    .stop(VarInt::from_u32(ERR_BODY_IGNORED));
                exchange.is_recv_done = true;
            }
            self.write_stream(id);
        }
        forget_if_done(&mut self.exchanges, id);
        Ok(())
    }

    fn write_stream(&mut self, id: StreamId) {
        let Some(exchange) = self.exchanges.get_mut(&id) else {
            return;
        };
        let Some(response) = &mut exchange.response else {
            return;
        };
        let mut send = self.connection.send_stream(id);
        // @INVARIANT `quinn-proto` emits `Writable` only after returning `Blocked`, so partial writes loop until `Blocked`
        loop {
            let mut parts = [mem::take(&mut response.head), mem::take(&mut response.body)];
            let written = send.write_chunks(&mut parts);
            [response.head, response.body] = parts;
            let is_sent = response.head.is_empty() && response.body.is_empty();
            match written {
                Ok(written) => {
                    exchange.blocked_send_bytes = (exchange.blocked_send_bytes + written.bytes)
                        .min(SERVER_SEND_WINDOW as usize);
                    if is_sent {
                        exchange.response = None;
                        match send.finish() {
                            // Retain `blocked_send_bytes` until the stream `Finished` event confirms peer ACKs
                            Ok(()) => break,
                            Err(FinishError::Stopped(code)) => {
                                let _ = send.reset(code);
                                exchange.end_send();
                                break;
                            }
                            Err(FinishError::ClosedStream) => {
                                exchange.end_send();
                                break;
                            }
                        }
                    }
                }
                Err(WriteError::Blocked) => return,
                Err(WriteError::Stopped(code)) => {
                    let _ = send.reset(code);
                    exchange.end_send();
                    break;
                }
                Err(WriteError::ClosedStream) => {
                    exchange.end_send();
                    break;
                }
            }
        }
        forget_if_done(&mut self.exchanges, id);
    }
}

#[rustfmt::skip]
struct TcpPeer {
    link               : TlsMux,
    exchanges          : HashMap<u32, Exchange>,
    guard              : PeerGuard,
    handshake_deadline : Option<Instant>,
    queued_flush       : bool,
    armed_deadline     : Option<Instant>,
}

impl TcpPeer {
    fn close(&mut self) {
        self.link.close();
        self.handshake_deadline = None;
        self.exchanges.clear();
    }

    fn sync_memory(&mut self) {
        let request_bytes: usize = self
            .exchanges
            .values()
            .map(|exchange| exchange.request.capacity())
            .sum();
        self.guard
            .sync_memory(self.link.buffered_bytes() + request_bytes);
    }

    fn find_header_deadline(&self) -> Option<Instant> {
        let partial = self
            .link
            .partial_since()
            .map(|since| since + HEADER_TIMEOUT);
        [partial, find_header_deadline(&self.exchanges)]
            .into_iter()
            .flatten()
            .min()
    }

    // @INVARIANT Partial request headers stay unconsumed in `TcpMux` against the 512 KB window until parsed
    fn handle_event(
        &mut self,
        event: MuxEvent,
        catalog: &Catalog,
        now: Instant,
    ) -> Result<(), Violation> {
        match event {
            MuxEvent::Headers { stream_id, payload } => {
                self.exchanges.insert(stream_id, Exchange::new(false));
                self.take(stream_id, &payload, catalog, now)?;
            }
            MuxEvent::Data { stream_id, payload } => {
                self.take(stream_id, &payload, catalog, now)?;
            }
            MuxEvent::Fin { stream_id } => {
                let Some(exchange) = self.exchanges.get_mut(&stream_id) else {
                    return Ok(());
                };
                if exchange.expected_len != Some(exchange.received) {
                    return Err(Violation);
                }
                exchange.is_recv_done = true;
                exchange.header_deadline = None;
                forget_if_done(&mut self.exchanges, stream_id);
            }
            MuxEvent::Reset { stream_id, .. } => {
                let Some(exchange) = self.exchanges.get_mut(&stream_id) else {
                    return Ok(());
                };
                exchange.is_recv_done = true;
                exchange.header_deadline = None;
                if exchange.expected_len.is_none() {
                    self.link.mux_mut().reset_send(stream_id, ERR_CANCELLED);
                    exchange.end_send();
                }
                forget_if_done(&mut self.exchanges, stream_id);
            }
            MuxEvent::Stopped { stream_id, code } => {
                // Catalog responses are synchronous, so the handler is already finished and we reply with RESET now
                self.link.mux_mut().reset_send(stream_id, code);
                if let Some(exchange) = self.exchanges.get_mut(&stream_id) {
                    exchange.end_send();
                }
                forget_if_done(&mut self.exchanges, stream_id);
            }
        }
        Ok(())
    }

    fn take(
        &mut self,
        stream_id: u32,
        bytes: &[u8],
        catalog: &Catalog,
        now: Instant,
    ) -> Result<(), Violation> {
        let mux = self.link.mux_mut();
        let Some(exchange) = self.exchanges.get_mut(&stream_id) else {
            mux.on_bytes_consumed(
                stream_id,
                bytes.len() as u32,
                MUX_INITIAL_REQ_STREAM_CREDIT,
                false,
            );
            return Ok(());
        };
        let was_parsed = exchange.expected_len.is_some();
        if let Some(parsed) = exchange.take(bytes, true, catalog)? {
            mux.on_bytes_consumed(
                stream_id,
                exchange.received as u32,
                MUX_INITIAL_REQ_STREAM_CREDIT,
                false,
            );
            if let Some(response) = &mut exchange.response {
                mux.send_headers(stream_id, mem::take(&mut response.head).to_vec());
            }
            if parsed.stops_body && !exchange.is_recv_done {
                mux.stop_recv(stream_id, ERR_BODY_IGNORED);
                exchange.is_recv_done = true;
            }
        } else if was_parsed {
            mux.on_bytes_consumed(
                stream_id,
                bytes.len() as u32,
                MUX_INITIAL_REQ_STREAM_CREDIT,
                false,
            );
        } else if !exchange.is_recv_done {
            exchange.header_deadline.get_or_insert(now + HEADER_TIMEOUT);
        }
        forget_if_done(&mut self.exchanges, stream_id);
        Ok(())
    }

    fn refill_responses(&mut self) -> bool {
        let mux = self.link.mux_mut();
        let mut has_queued = false;
        for (&stream_id, exchange) in &mut self.exchanges {
            let Some(response) = &mut exchange.response else {
                continue;
            };
            let mut is_sent = false;
            while !is_sent && mux.queued_send_len(stream_id) < RESPONSE_CHUNK_SIZE {
                let len = response.body.len().min(RESPONSE_CHUNK_SIZE);
                let chunk = response.body.split_to(len);
                is_sent = response.body.is_empty();
                mux.send_data(stream_id, chunk, is_sent);
                has_queued = true;
            }
            if is_sent {
                exchange.end_send();
            }
        }
        self.exchanges.retain(|_, exchange| !exchange.is_done());
        has_queued
    }
}

#[rustfmt::skip]
struct Exchange {
    request            : Vec<u8>,
    received           : usize,
    expected_len       : Option<usize>,
    header_deadline    : Option<Instant>,
    blocked_send_bytes : usize,
    is_early           : bool,
    is_read_paused     : bool,
    response           : Option<Response>,
    is_recv_done       : bool,
    is_send_done       : bool,
}

impl Exchange {
    fn new(is_early: bool) -> Self {
        Self {
            request: Vec::new(),
            received: 0,
            expected_len: None,
            header_deadline: None,
            blocked_send_bytes: 0,
            is_early,
            is_read_paused: false,
            response: None,
            is_recv_done: false,
            is_send_done: false,
        }
    }

    fn take(
        &mut self,
        bytes: &[u8],
        is_tcp: bool,
        catalog: &Catalog,
    ) -> Result<Option<Parsed>, Violation> {
        self.received += bytes.len();
        if let Some(expected) = self.expected_len {
            return if self.received > expected {
                Err(Violation)
            } else {
                Ok(None)
            };
        }
        let max_head = MAX_REQUEST_HEADERS_BYTES as usize;
        let slice = &bytes[..bytes.len().min(max_head - self.request.len())];
        let needed = self.request.len() + slice.len();
        if needed > self.request.capacity() {
            let target = needed
                .max(self.request.capacity().saturating_mul(2))
                .min(max_head);
            self.request.reserve_exact(target - self.request.len());
        }
        self.request.extend_from_slice(slice);
        let Some(request) = parse_request(&self.request, self.is_early, is_tcp)? else {
            return Ok(None);
        };
        let expected = request.head_len + request.body_len;
        if self.received > expected {
            return Err(Violation);
        }
        self.expected_len = Some(expected);
        self.header_deadline = None;
        if !self.is_send_done {
            self.response = Some(answer(&request.op, catalog));
        }
        let parsed = Parsed {
            stops_body: request.body_len > 0,
        };
        self.request = Vec::new();
        Ok(Some(parsed))
    }

    fn end_send(&mut self) {
        self.response = None;
        self.blocked_send_bytes = 0;
        self.is_send_done = true;
    }

    fn is_done(&self) -> bool {
        self.is_send_done && self.is_recv_done
    }
}

struct Parsed {
    stops_body: bool,
}

struct Response {
    head: Bytes,
    body: Bytes,
}

impl Response {
    fn flight1(status: u8, slug: &str, body: Bytes) -> Self {
        let header = Flight1ResponseHeader {
            status,
            flags: 0,
            slug_len: slug.len() as u16,
            nak_len: body.len() as u32,
        };
        Self {
            head: [&header.to_le_bytes()[..], slug.as_bytes()].concat().into(),
            body,
        }
    }

    fn unary(content_type: u16, body: Bytes) -> Self {
        let header = ResponseHeader {
            outcome: OUTCOME_OK,
            reserved: 0,
            content_type,
            code: 0,
            body_len_hint: body.len() as u32,
        };
        Self {
            head: header.to_le_bytes().to_vec().into(),
            body,
        }
    }

    fn gateway_error(code: u32) -> Self {
        let header = ResponseHeader {
            outcome: OUTCOME_GATEWAY_ERROR,
            reserved: 0,
            content_type: CONTENT_BYTES,
            code,
            body_len_hint: 0,
        };
        Self {
            head: header.to_le_bytes().to_vec().into(),
            body: Bytes::new(),
        }
    }
}

struct Request<'a> {
    head_len: usize,
    body_len: usize,
    op: Op<'a>,
}

enum Op<'a> {
    OpenApp { path: &'a str },
    ListApps,
    FetchSym { slug: &'a [u8] },
    Unserved { is_meta_valid: bool },
}

/// Parses a stream's opening request once its header, slug, route, and metadata have arrived.
/// On 0-RTT streams, `REQ_FLAG_0RTT` is ORed in so header validation rejects non-0-RTT operations.
fn parse_request(
    bytes: &[u8],
    is_early: bool,
    is_tcp: bool,
) -> Result<Option<Request<'_>>, Violation> {
    let Some(&op) = bytes.get(1) else {
        return Ok(None);
    };
    let early_flag = if is_early { REQ_FLAG_0RTT } else { 0 };
    if op == WIRE_OP_OPEN_APP {
        let Some(head) = bytes.first_chunk::<FLIGHT1_REQUEST_SIZE>() else {
            return Ok(None);
        };
        let header = Flight1RequestHeader::from_le_bytes(head);
        if is_tcp && header.flags & REQ_FLAG_0RTT != 0 {
            return Err(Violation);
        }
        let flags = header.flags | early_flag;
        validate_flight1_request_header(&Flight1RequestHeader { flags, ..header })
            .map_err(|_| Violation)?;
        let head_len = FLIGHT1_REQUEST_SIZE + usize::from(header.path_len);
        let Some(path) = bytes.get(FLIGHT1_REQUEST_SIZE..head_len) else {
            return Ok(None);
        };
        return Ok(Some(Request {
            head_len,
            body_len: 0,
            op: Op::OpenApp {
                path: read_path(path)?,
            },
        }));
    }
    let Some(head) = bytes.first_chunk::<REQUEST_SIZE>() else {
        return Ok(None);
    };
    let header = RequestHeader::from_le_bytes(head);
    if is_tcp && header.flags & REQ_FLAG_0RTT != 0 {
        return Err(Violation);
    }
    let flags = header.flags | early_flag;
    validate_request_header(&RequestHeader { flags, ..header }).map_err(|_| Violation)?;
    let slug_end = REQUEST_SIZE + usize::from(header.slug_len);
    let path_end = slug_end + usize::from(header.path_len);
    let head_len = path_end + usize::from(header.meta_len);
    if bytes.len() < head_len {
        return Ok(None);
    }
    let slug = &bytes[REQUEST_SIZE..slug_end];
    if !is_valid_slug(slug) {
        return Err(Violation);
    }
    let op = match header.wire_op {
        WIRE_OP_LIST_APPS => Op::ListApps,
        WIRE_OP_FETCH_SYM => Op::FetchSym { slug },
        _ => {
            read_path(&bytes[slug_end..path_end])?;
            let meta = &bytes[path_end..head_len];
            Op::Unserved {
                is_meta_valid: validate_meta_bytes(meta, MAX_SQE_META_PAIRS, true).is_ok(),
            }
        }
    };
    Ok(Some(Request {
        head_len,
        body_len: header.body_len as usize,
        op,
    }))
}

fn read_path(bytes: &[u8]) -> Result<&str, Violation> {
    core::str::from_utf8(bytes)
        .ok()
        .filter(|path| path.starts_with('/'))
        .ok_or(Violation)
}

fn answer(op: &Op<'_>, catalog: &Catalog) -> Response {
    match op {
        Op::OpenApp { path } => match catalog.route(path) {
            Route::App(app) => Response::flight1(FLIGHT1_NAK_FOLLOWS, &app.slug, app.image.clone()),
            Route::Catalog => {
                Response::flight1(FLIGHT1_CATALOG_FOLLOWS, "", catalog.body().clone())
            }
            Route::NotFound => Response::flight1(FLIGHT1_NOT_FOUND, "", Bytes::new()),
        },
        Op::ListApps => Response::unary(CONTENT_BYTES, catalog.body().clone()),
        Op::FetchSym { slug } => match catalog.find_app(slug).and_then(|app| app.symbols.clone()) {
            Some(table) => Response::unary(CONTENT_UTF8, table),
            None => Response::gateway_error(TRANSPORT_ERR_NOT_FOUND),
        },
        Op::Unserved {
            is_meta_valid: true,
        } => Response::gateway_error(TRANSPORT_ERR_NOT_FOUND),
        Op::Unserved {
            is_meta_valid: false,
        } => Response::gateway_error(TRANSPORT_ERR_INVALID_ARG),
    }
}

fn forget_if_done<K: Eq + Hash>(exchanges: &mut HashMap<K, Exchange>, id: K) {
    if exchanges.get(&id).is_some_and(Exchange::is_done) {
        exchanges.remove(&id);
    }
}

#[cfg(test)]
mod tests;
