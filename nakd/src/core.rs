//! Sans-IO `nak/1` server state machine driving `quinn-proto` QUIC and the TLS-over-TCP credit mux on one I/O thread.
//! Callers supply `now` on every event so tests can drive the core deterministically without sockets or timers.
#![forbid(unsafe_code)]

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::hash::Hash;
use std::io::{ErrorKind, Write};
use std::mem;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

use bytes::{Bytes, BytesMut};
use mio::Waker;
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
    MUX_INITIAL_REQ_STREAM_CREDIT, MUX_MAX_STREAMS, OUTCOME_GATEWAY_ERROR, OUTCOME_OK,
    OUTCOME_RETRY_1RTT, REQ_FLAG_0RTT, RequestHeader, ResponseHeader, TRANSPORT_ERR_BUSY,
    TRANSPORT_ERR_INVALID_ARG, TRANSPORT_ERR_NOT_FOUND, WIRE_OP_ACTION, WIRE_OP_FETCH_SYM,
    WIRE_OP_LIST_APPS, WIRE_OP_OPEN_APP, WIRE_OP_QUERY, is_valid_slug,
    validate_flight1_request_header, validate_meta_bytes, validate_request_header,
};
use nak_transport::{
    Clock, IDLE_TIMEOUT, MuxError, MuxEvent, ServerSessionStore, TLS_MUX_SCRATCH_SIZE, TlsMux,
    TlsMuxError, build_server_quic_config, build_server_tls_config,
};

use crate::catalog::{Catalog, Route};
use crate::limits::{
    BODY_TIMEOUT, HANDSHAKE_TIMEOUT, HEADER_TIMEOUT, IpKey, MemoryGuard, PeerGuard, QuicDecision,
    RejectionReason, SharedLimits,
};
use crate::router::{LeaseHandle, RouteMatch, Router, RouterJob, RouterStart};
use crate::startup::{ServerSizing, Site};
use crate::static_files::{DiskRequest, STATIC_CHUNK_SIZE, StaticDir, StaticReader};
use crate::stream::StreamFeed;

pub(crate) const RESPONSE_CHUNK_SIZE: usize = 64 * 1024;
const TCP_WRITE_BUDGET: usize = 256 * 1024;
const MAX_ENDPOINT_REPLIES: usize = 512;
const TIMER_FLOOR: Duration = Duration::from_millis(1);
const FLIGHT1_REQUEST_SIZE: usize = size_of::<Flight1RequestHeader>();
const REQUEST_SIZE: usize = size_of::<RequestHeader>();
const RESPONSE_SIZE: usize = size_of::<ResponseHeader>();
/// The allocation of `Bytes::from_owner` and the slot that `quinn-proto` or `TcpMux` keeps for each tracked chunk.
const TRACKED_CHUNK_OVERHEAD: usize = 128;
const QUIC_CRYPTO_ERROR_START: u64 = 0x0100;
const QUIC_CRYPTO_ERROR_END: u64 = 0x01FF;

#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct TcpId(pub(crate) usize);

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum TcpState {
    Open,
    Blocked,
    /// Connection was removed from the core and its socket should close.
    Closed,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum ExchangeTarget {
    Quic {
        handle: ConnectionHandle,
        generation: u64,
        stream_id: StreamId,
    },
    Tcp {
        id: TcpId,
        stream_id: u32,
    },
}

impl ExchangeTarget {
    fn peer(self) -> PeerTarget {
        match self {
            Self::Quic {
                handle, generation, ..
            } => PeerTarget::Quic(handle, generation),
            Self::Tcp { id, .. } => PeerTarget::Tcp(id),
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum CallOp {
    Query,
    Action,
    Stream,
}

#[rustfmt::skip]
pub(crate) struct RequestHead {
    pub(crate) slug         : Box<str>,
    pub(crate) route        : Box<str>,
    pub(crate) meta         : Box<[u8]>,
    pub(crate) content_type : u16,
    pub(crate) is_0rtt      : bool,
}

impl RequestHead {
    fn heap_len(&self) -> usize {
        self.slug.len() + self.route.len() + self.meta.len()
    }
}

pub(crate) enum Job {
    Disk(DiskRequest),
    Router(RouterJob),
}

pub(crate) enum Completion {
    Disk {
        target: ExchangeTarget,
        outcome: BodyOutcome,
    },
    Router {
        target: ExchangeTarget,
        outcome: BodyOutcome,
        reply: MemoryGuard,
    },
    /// The queue of an open stream took bytes after a drain to empty, or lost its writer.
    StreamReady(ExchangeTarget),
}

/// The channel of the I/O thread that handed out a job, with the `Waker` of its loop.
#[derive(Clone)]
pub(crate) struct CompletionSender {
    tx: Sender<Completion>,
    waker: Arc<Waker>,
}

impl CompletionSender {
    pub(crate) fn new(tx: Sender<Completion>, waker: Arc<Waker>) -> Self {
        Self { tx, waker }
    }

    pub(crate) fn send(&self, completion: Completion) {
        if self.tx.send(completion).is_ok() {
            let _ = self.waker.wake();
        }
    }
}

pub(crate) enum BodyOutcome {
    Head {
        outcome: u8,
        content_type: u16,
        code: u32,
        total_len: u32,
        chunk: Bytes,
        next: Option<StaticReader>,
    },
    Chunk {
        chunk: Bytes,
        next: Option<StaticReader>,
    },
    Stream {
        content_type: u16,
        feed: StreamFeed,
    },
    Failed(u32),
    Aborted,
}

impl BodyOutcome {
    pub(crate) fn chunk_len(&self) -> usize {
        match self {
            Self::Head { chunk, .. } | Self::Chunk { chunk, .. } => chunk.len(),
            Self::Stream { .. } | Self::Failed(_) | Self::Aborted => 0,
        }
    }

    fn is_retry_1rtt(&self) -> bool {
        matches!(
            self,
            Self::Head {
                outcome: OUTCOME_RETRY_1RTT,
                ..
            }
        )
    }
}

/// Shared endpoint, QUIC, TLS, static root, routes, and admission state across server I/O threads.
#[rustfmt::skip]
#[derive(Clone)]
pub(crate) struct ServerConfigs {
    pub(crate) endpoint   : Arc<EndpointConfig>,
    pub(crate) quic       : Arc<quinn_proto::ServerConfig>,
    pub(crate) tcp        : Arc<rustls::ServerConfig>,
    pub(crate) static_dir : Arc<StaticDir>,
    pub(crate) router     : Arc<Router>,
    pub(crate) shared     : Arc<SharedLimits>,
}

impl ServerConfigs {
    pub(crate) fn build(
        site: &Site,
        sizing: &ServerSizing,
        clock: Arc<dyn Clock>,
        router: Arc<Router>,
    ) -> Result<Self, String> {
        let sessions = Arc::new(ServerSessionStore::new(
            site.not_after,
            sizing.ticket_capacity,
            clock.clone(),
        ));
        let quic = build_server_quic_config(
            site.cert_der.clone(),
            &site.server_seed,
            sessions,
            sizing.expected_token_uses,
            clock.clone(),
        )
        .map_err(|error| format!("failed to build QUIC config: {error}"))?;
        let tcp = build_server_tls_config(site.cert_der.clone(), &site.server_seed, clock)
            .map_err(|error| format!("failed to build TLS config: {error}"))?;
        let shared = SharedLimits::new(site.limits, sizing, site.not_after, site.startup_secs);
        Ok(Self {
            endpoint: Arc::new(EndpointConfig::default()),
            quic,
            tcp,
            static_dir: site.static_dir.clone(),
            router,
            shared,
        })
    }
}

#[rustfmt::skip]
pub(crate) struct ServerCore {
    backends           : Backends,
    tcp_config         : Arc<rustls::ServerConfig>,
    jobs               : JobQueues,
    endpoint           : Endpoint,
    quic               : HashMap<ConnectionHandle, QuicPeer>,
    next_quic_gen      : u64,
    /// Active QUIC connections with pending transmits, rotated one batch per `poll_transmit` call for fairness.
    ready_quic         : VecDeque<(ConnectionHandle, u64)>,
    tcp                : HashMap<TcpId, TcpPeer>,
    next_tcp_id        : usize,
    ready_tcp          : VecDeque<TcpId>,
    paused_peers       : VecDeque<PeerTarget>,
    timers             : BTreeSet<(Instant, PeerTarget)>,
    endpoint_replies   : VecDeque<(Transmit, Vec<u8>)>,
    next_from_endpoint : bool,
    scratch            : Box<[u8]>,
}

impl ServerCore {
    pub(crate) fn new(catalog: Arc<Catalog>, configs: &ServerConfigs, worker: usize) -> Self {
        Self {
            backends: Backends {
                catalog,
                router: configs.router.clone(),
            },
            tcp_config: configs.tcp.clone(),
            jobs: JobQueues {
                shared: configs.shared.clone(),
                worker,
                pending: VecDeque::new(),
                paused_reads: VecDeque::new(),
                paused_opens: VecDeque::new(),
                paused_starts: VecDeque::new(),
            },
            endpoint: Endpoint::new(
                configs.endpoint.clone(),
                Some(configs.quic.clone()),
                true,
                None,
            ),
            quic: HashMap::new(),
            next_quic_gen: 0,
            ready_quic: VecDeque::new(),
            tcp: HashMap::new(),
            next_tcp_id: 0,
            ready_tcp: VecDeque::new(),
            paused_peers: VecDeque::new(),
            timers: BTreeSet::new(),
            endpoint_replies: VecDeque::new(),
            next_from_endpoint: true,
            scratch: vec![0; TLS_MUX_SCRATCH_SIZE].into_boxed_slice(),
        }
    }

    pub(crate) fn shared(&self) -> &Arc<SharedLimits> {
        &self.jobs.shared
    }

    pub(crate) fn poll_job(&mut self) -> Option<Job> {
        self.jobs.pending.pop_front()
    }

    pub(crate) fn ready_tcp_len(&self) -> usize {
        self.ready_tcp.len()
    }

    pub(crate) fn has_ready_tcp(&self) -> bool {
        !self.ready_tcp.is_empty()
    }

    pub(crate) fn schedule_tcp_flush(&mut self, id: TcpId) {
        self.enqueue_tcp(id);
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
                match self.jobs.shared.admit_quic(ip_key, is_validated, now) {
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
                                        gates: PeerGates::default(),
                                        tracked_send: Arc::new(AtomicUsize::new(0)),
                                        ip_key,
                                        guard,
                                        handshake_deadline: Some(now + HANDSHAKE_TIMEOUT),
                                        generation,
                                        queued_tx: false,
                                        is_mem_paused: false,
                                        armed_deadline: None,
                                    },
                                );
                                self.drive_quic_and_resume(handle, now);
                            }
                            Err(error) => {
                                drop(guard);
                                self.jobs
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
                    QuicDecision::Refuse(reason) => {
                        self.jobs.record_rejection(reason, now);
                        let transmit = self.endpoint.refuse(incoming, &mut reply);
                        self.push_endpoint_reply(transmit, reply);
                    }
                    QuicDecision::Ignore(reason) => {
                        self.jobs.record_rejection(reason, now);
                        self.endpoint.ignore(incoming);
                    }
                }
            }
            Some(DatagramEvent::ConnectionEvent(handle, event)) => {
                if let Some(peer) = self.quic.get_mut(&handle) {
                    peer.connection.handle_event(event);
                    self.drive_quic_and_resume(handle, now);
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
        let guard = match self.jobs.shared.admit_tcp(ip_key, now) {
            Ok(guard) => guard,
            Err(reason) => {
                self.jobs.record_rejection(reason, now);
                return None;
            }
        };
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
                gates: PeerGates::default(),
                tracked_send: Arc::new(AtomicUsize::new(0)),
                guard,
                remote_ip: remote.ip(),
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
        let is_open = {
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
                if peer
                    .handle_event(id, event, &self.backends, &mut self.jobs, now)
                    .is_err()
                {
                    peer.close();
                    self.jobs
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
                        self.jobs.record_rejection(RejectionReason::TlsOrAlpn, now);
                    }
                    Err(TlsMuxError::NoApplicationProtocol) => {
                        peer.close();
                        self.jobs.record_rejection(RejectionReason::TlsOrAlpn, now);
                    }
                    Err(TlsMuxError::Mux(MuxError::Protocol(_))) => {
                        peer.close();
                        self.jobs
                            .record_rejection(RejectionReason::ProtocolError, now);
                    }
                    Err(_) => peer.close(),
                }
            }
            peer.sync_memory();
            !peer.link.is_closing()
        };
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
        let mut hit_budget = false;
        // The drained parts of a stream that the peer could not take over drop after the peer counts their bytes
        let mut parts = Vec::new();
        let state = {
            let Some(peer) = self.tcp.get_mut(&id) else {
                return TcpState::Closed;
            };
            peer.queued_flush = false;
            if !peer.link.is_closing() {
                peer.refill_responses(id, &mut self.jobs, &mut parts);
                peer.sync_memory();
            }
            let mut budget_left = TCP_WRITE_BUDGET;
            let written = loop {
                match peer
                    .link
                    .write_tls_bounded(&mut self.scratch, socket, now, &mut budget_left)
                {
                    Ok(true) => {
                        hit_budget = true;
                        break Ok(());
                    }
                    Ok(false) => {
                        peer.sync_memory();
                        if peer.link.is_closing()
                            || !peer.refill_responses(id, &mut self.jobs, &mut parts)
                        {
                            break Ok(());
                        }
                        peer.sync_memory();
                        if budget_left == 0 {
                            hit_budget = true;
                            break Ok(());
                        }
                    }
                    Err(error) => break Err(error),
                }
            };
            // @SECURITY Drop closing connections immediately if the socket blocks or errors so a stalled peer cannot pin state
            match written {
                Ok(()) if !peer.link.is_closing() => TcpState::Open,
                Err(error) if error.kind() == ErrorKind::WouldBlock && !peer.link.is_closing() => {
                    TcpState::Blocked
                }
                _ => TcpState::Closed,
            }
        };
        if state == TcpState::Closed {
            self.remove_tcp(id);
        } else {
            if let Some(peer) = self.tcp.get_mut(&id) {
                peer.sync_memory();
            }
            if hit_budget && state == TcpState::Open {
                self.enqueue_tcp(id);
            }
            self.sync_tcp_timer(id);
            self.pause_tcp_credit(id);
        }
        self.resume_memory_paused(now);
        state
    }

    pub(crate) fn handle_completion(&mut self, completion: Completion, now: Instant) {
        match completion {
            Completion::Disk { target, outcome } => self.finish_body(target, outcome, None, now),
            Completion::Router {
                target,
                outcome,
                reply,
            } => self.finish_body(target, outcome, Some(reply), now),
            Completion::StreamReady(target) => self.resume_stream(target, now),
        }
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
                PeerTarget::Quic(handle, generation) => {
                    if let Some(peer) = self.quic.get_mut(&handle)
                        && peer.generation == generation
                    {
                        peer.armed_deadline = None;
                        if !peer.connection.is_closed() {
                            if peer.handshake_deadline.is_some_and(|due| now >= due) {
                                peer.close_connection(now, ERR_PROTOCOL);
                                self.jobs
                                    .record_rejection(RejectionReason::HandshakeTimeout, now);
                            } else if find_header_deadline(&peer.exchanges)
                                .is_some_and(|due| now >= due)
                            {
                                peer.close_connection(now, ERR_PROTOCOL);
                                self.jobs
                                    .record_rejection(RejectionReason::HeaderTimeout, now);
                            } else if find_body_deadline(&peer.exchanges)
                                .is_some_and(|due| now >= due)
                            {
                                peer.close_connection(now, ERR_PROTOCOL);
                            } else if find_send_deadline(&peer.exchanges)
                                .is_some_and(|due| now >= due)
                            {
                                peer.close_connection(now, ERR_CANCELLED);
                            }
                        }
                        peer.connection.handle_timeout(now);
                        self.drive_quic(handle, now, floor);
                    }
                }
                PeerTarget::Tcp(id) => {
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
                    } else if find_body_deadline(&peer.exchanges).is_some_and(|due| now >= due)
                        || peer
                            .link
                            .write_stall_deadline()
                            .is_some_and(|due| now >= due)
                        || peer.link.mux_mut().handle_timeout(now).is_err()
                    {
                        Some(None)
                    } else {
                        None
                    };
                    if let Some(reason) = timeout_reason {
                        self.tcp.remove(&id);
                        self.ready_tcp.push_back(id);
                        if let Some(reason) = reason {
                            self.jobs.record_rejection(reason, now);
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

    /// Applies a completion to its exchange. The peer takes over the count of a reply before it counts the reply, so
    /// the bytes count once and stay counted across the hand from the router thread.
    fn finish_body(
        &mut self,
        target: ExchangeTarget,
        outcome: BodyOutcome,
        mut reply: Option<MemoryGuard>,
        now: Instant,
    ) {
        match target {
            ExchangeTarget::Quic {
                handle,
                generation,
                stream_id,
            } => {
                let is_live = match self.quic.get_mut(&handle) {
                    Some(peer) if peer.generation == generation && !peer.connection.is_closed() => {
                        if let Some(reply) = &mut reply {
                            peer.guard.absorb(reply);
                        }
                        let _ = peer.finish_body(handle, stream_id, outcome, &mut self.jobs, now);
                        peer.sync_memory();
                        drop(reply);
                        true
                    }
                    _ => {
                        drop(outcome);
                        drop(reply);
                        false
                    }
                };
                if is_live {
                    self.drive_quic_and_resume(handle, now);
                } else {
                    self.resume_memory_paused(now);
                }
            }
            ExchangeTarget::Tcp { id, stream_id } => {
                let is_live = match self.tcp.get_mut(&id) {
                    Some(peer) if !peer.link.is_closing() => {
                        if let Some(reply) = &mut reply {
                            peer.guard.absorb(reply);
                        }
                        peer.finish_body(stream_id, outcome);
                        peer.sync_memory();
                        drop(reply);
                        true
                    }
                    _ => {
                        drop(outcome);
                        drop(reply);
                        false
                    }
                };
                if is_live {
                    self.enqueue_tcp(id);
                }
                self.resume_memory_paused(now);
            }
        }
    }

    fn resume_stream(&mut self, target: ExchangeTarget, now: Instant) {
        match target {
            ExchangeTarget::Quic {
                handle,
                generation,
                stream_id,
            } => {
                let Some(peer) = self.quic.get_mut(&handle) else {
                    return;
                };
                if peer.generation != generation || peer.connection.is_closed() {
                    return;
                }
                peer.write_stream(handle, stream_id, &mut self.jobs, now, false);
                self.drive_quic_and_resume(handle, now);
            }
            ExchangeTarget::Tcp { id, .. } => self.enqueue_tcp(id),
        }
    }

    fn resume_memory_paused_with_floor(&mut self, now: Instant, floor: Option<Instant>) {
        self.compact_paused_peers();
        self.resume_paused_disk_reads();
        let mut ip_blocked = Vec::new();
        while let Some(target) = self.paused_peers.pop_front() {
            if self.jobs.shared.should_pause_for_memory(None) {
                self.paused_peers.push_front(target);
                break;
            }
            match target {
                PeerTarget::Quic(handle, generation) => {
                    let should_resume = match self.quic.get_mut(&handle) {
                        Some(peer) if peer.generation == generation => {
                            if peer.connection.is_closed() {
                                peer.is_mem_paused = false;
                                false
                            } else if peer.guard.should_pause_for_memory() {
                                ip_blocked.push(target);
                                false
                            } else {
                                peer.is_mem_paused = false;
                                !peer.paused_reads.is_empty()
                            }
                        }
                        _ => false,
                    };
                    if should_resume {
                        self.resume_quic_reads(handle, now, floor);
                    }
                }
                PeerTarget::Tcp(id) => {
                    let needs_flush = match self.tcp.get_mut(&id) {
                        Some(peer) if !peer.link.is_closing() => {
                            if peer.guard.should_pause_for_memory() {
                                ip_blocked.push(target);
                                false
                            } else {
                                peer.link.mux_mut().set_credit_paused(false);
                                peer.link.mux().has_pending_write()
                            }
                        }
                        _ => false,
                    };
                    if needs_flush {
                        self.enqueue_tcp(id);
                    }
                }
            }
        }
        self.paused_peers.extend(ip_blocked);
        self.resume_paused_disk_opens();
        self.resume_paused_starts();
    }

    fn compact_paused_peers(&mut self) {
        let peer_cap = (self.quic.len() + self.tcp.len())
            .saturating_mul(2)
            .max(MUX_MAX_STREAMS);
        if self.paused_peers.len() > peer_cap {
            let (quic, tcp) = (&self.quic, &self.tcp);
            self.paused_peers.retain(|&target| match target {
                PeerTarget::Quic(handle, generation) => quic.get(&handle).is_some_and(|peer| {
                    peer.generation == generation
                        && !peer.connection.is_closed()
                        && peer.is_mem_paused
                }),
                PeerTarget::Tcp(id) => tcp.get(&id).is_some_and(|peer| {
                    !peer.link.is_closing() && peer.link.mux().is_credit_paused()
                }),
            });
        }
        if self.jobs.paused_reads.len() > peer_cap {
            let (quic, tcp) = (&self.quic, &self.tcp);
            self.jobs.paused_reads.retain(|&target| match target {
                PeerTarget::Quic(handle, generation) => quic.get(&handle).is_some_and(|peer| {
                    peer.generation == generation
                        && !peer.connection.is_closed()
                        && peer.gates.is_read_paused
                }),
                PeerTarget::Tcp(id) => tcp
                    .get(&id)
                    .is_some_and(|peer| !peer.link.is_closing() && peer.gates.is_read_paused),
            });
        }
        if self.jobs.paused_opens.len() > peer_cap {
            let (quic, tcp) = (&self.quic, &self.tcp);
            self.jobs.paused_opens.retain(|&target| match target {
                PeerTarget::Quic(handle, generation) => quic.get(&handle).is_some_and(|peer| {
                    peer.generation == generation
                        && !peer.connection.is_closed()
                        && peer.gates.is_open_paused
                }),
                PeerTarget::Tcp(id) => tcp
                    .get(&id)
                    .is_some_and(|peer| !peer.link.is_closing() && peer.gates.is_open_paused),
            });
        }
        if self.jobs.paused_starts.len() > peer_cap {
            let (quic, tcp) = (&self.quic, &self.tcp);
            self.jobs.paused_starts.retain(|&target| match target {
                PeerTarget::Quic(handle, generation) => quic.get(&handle).is_some_and(|peer| {
                    peer.generation == generation
                        && !peer.connection.is_closed()
                        && peer.gates.is_start_paused
                }),
                PeerTarget::Tcp(id) => tcp
                    .get(&id)
                    .is_some_and(|peer| !peer.link.is_closing() && peer.gates.is_start_paused),
            });
        }
    }

    // @INVARIANT The next static chunk reads the rule of the gates, since a read on the whole counter closes a cycle
    // with the waiting opens that hold the counter at the cap while the open files wait for it
    fn resume_paused_disk_reads(&mut self) {
        let mut ip_blocked = Vec::new();
        while let Some(target) = self.jobs.paused_reads.pop_front() {
            if !self.jobs.shared.passes_memory_gates(None) {
                self.jobs.paused_reads.push_front(target);
                break;
            }
            let is_ip_blocked = match target {
                PeerTarget::Quic(handle, generation) => {
                    let Some(peer) = self.quic.get_mut(&handle) else {
                        continue;
                    };
                    if peer.generation != generation {
                        continue;
                    }
                    if peer.connection.is_closed() {
                        peer.gates.clear();
                        continue;
                    }
                    if !peer.guard.passes_memory_gates() {
                        true
                    } else {
                        peer.gates.step_paused_read(
                            &mut peer.exchanges,
                            &mut self.jobs,
                            |stream_id| ExchangeTarget::Quic {
                                handle,
                                generation,
                                stream_id,
                            },
                        );
                        peer.sync_memory();
                        false
                    }
                }
                PeerTarget::Tcp(id) => {
                    let Some(peer) = self.tcp.get_mut(&id) else {
                        continue;
                    };
                    if peer.link.is_closing() {
                        peer.gates.clear();
                        continue;
                    }
                    if !peer.guard.passes_memory_gates() {
                        true
                    } else {
                        peer.gates.step_paused_read(
                            &mut peer.exchanges,
                            &mut self.jobs,
                            |stream_id| ExchangeTarget::Tcp { id, stream_id },
                        );
                        peer.sync_memory();
                        false
                    }
                }
            };
            if is_ip_blocked {
                ip_blocked.push(target);
            }
        }
        self.jobs.paused_reads.extend(ip_blocked);
    }

    fn resume_paused_disk_opens(&mut self) {
        let mut ip_blocked = Vec::new();
        while let Some(target) = self.jobs.paused_opens.pop_front() {
            if self.jobs.shared.is_globally_open_blocked() {
                self.jobs.paused_opens.push_front(target);
                break;
            }
            let step = match target {
                PeerTarget::Quic(handle, generation) => {
                    let Some(peer) = self.quic.get_mut(&handle) else {
                        continue;
                    };
                    if peer.generation != generation {
                        continue;
                    }
                    if peer.connection.is_closed() {
                        peer.gates.clear();
                        continue;
                    }
                    let outcome = peer.gates.step_paused_open(
                        &mut peer.exchanges,
                        &peer.guard,
                        &mut self.jobs,
                        |stream_id| ExchangeTarget::Quic {
                            handle,
                            generation,
                            stream_id,
                        },
                    );
                    if outcome == GateStep::Dispatched {
                        peer.sync_memory();
                    }
                    outcome
                }
                PeerTarget::Tcp(id) => {
                    let Some(peer) = self.tcp.get_mut(&id) else {
                        continue;
                    };
                    if peer.link.is_closing() {
                        peer.gates.clear();
                        continue;
                    }
                    let outcome = peer.gates.step_paused_open(
                        &mut peer.exchanges,
                        &peer.guard,
                        &mut self.jobs,
                        |stream_id| ExchangeTarget::Tcp { id, stream_id },
                    );
                    if outcome == GateStep::Dispatched {
                        peer.sync_memory();
                    }
                    outcome
                }
            };
            if step == GateStep::Blocked {
                if self.jobs.shared.is_globally_open_blocked() {
                    self.jobs.paused_opens.push_front(target);
                    break;
                }
                ip_blocked.push(target);
            }
        }
        self.jobs.paused_opens.extend(ip_blocked);
    }

    fn resume_paused_starts(&mut self) {
        let mut ip_blocked = Vec::new();
        while let Some(target) = self.jobs.paused_starts.pop_front() {
            if self.jobs.shared.is_globally_start_blocked() {
                self.jobs.paused_starts.push_front(target);
                break;
            }
            let step = match target {
                PeerTarget::Quic(handle, generation) => {
                    let Some(peer) = self.quic.get_mut(&handle) else {
                        continue;
                    };
                    if peer.generation != generation {
                        continue;
                    }
                    if peer.connection.is_closed() {
                        peer.gates.clear();
                        continue;
                    }
                    let peer_ip = peer.connection.remote_address().ip();
                    peer.gates.step_paused_start(
                        &mut peer.exchanges,
                        &peer.guard,
                        &mut self.jobs,
                        peer_ip,
                        |stream_id| ExchangeTarget::Quic {
                            handle,
                            generation,
                            stream_id,
                        },
                    )
                }
                PeerTarget::Tcp(id) => {
                    let Some(peer) = self.tcp.get_mut(&id) else {
                        continue;
                    };
                    if peer.link.is_closing() {
                        peer.gates.clear();
                        continue;
                    }
                    peer.gates.step_paused_start(
                        &mut peer.exchanges,
                        &peer.guard,
                        &mut self.jobs,
                        peer.remote_ip,
                        |stream_id| ExchangeTarget::Tcp { id, stream_id },
                    )
                }
            };
            if step == GateStep::Blocked {
                if self.jobs.shared.is_globally_start_blocked() {
                    self.jobs.paused_starts.push_front(target);
                    break;
                }
                ip_blocked.push(target);
            }
        }
        self.jobs.paused_starts.extend(ip_blocked);
    }

    fn resume_quic_reads(
        &mut self,
        handle: ConnectionHandle,
        now: Instant,
        floor: Option<Instant>,
    ) {
        loop {
            let Some(peer) = self.quic.get_mut(&handle) else {
                return;
            };
            if peer.connection.is_closed() {
                peer.paused_reads.clear();
                break;
            }
            if peer.paused_reads.is_empty() || peer.guard.should_pause_for_memory() {
                break;
            }
            let Some(stream_id) = peer.paused_reads.pop_front() else {
                break;
            };
            if let Some(exchange) = peer.exchanges.get_mut(&stream_id) {
                exchange.is_read_paused = false;
                if exchange.header_deadline.is_some() {
                    exchange.header_deadline = Some(now + HEADER_TIMEOUT);
                }
            }
            if peer
                .read_stream(handle, stream_id, &self.backends, &mut self.jobs, now)
                .is_err()
            {
                peer.close_connection(now, ERR_PROTOCOL);
                self.jobs
                    .record_rejection(RejectionReason::ProtocolError, now);
                break;
            }
            peer.sync_memory();
        }
        self.drive_quic(handle, now, floor);
    }

    fn pause_tcp_credit(&mut self, id: TcpId) {
        if let Some(peer) = self.tcp.get_mut(&id)
            && !peer.link.is_closing()
            && !peer.link.mux().is_credit_paused()
            && peer.guard.should_pause_for_memory()
        {
            peer.link.mux_mut().set_credit_paused(true);
            self.paused_peers.push_back(PeerTarget::Tcp(id));
        }
    }

    fn push_endpoint_reply(&mut self, transmit: Transmit, bytes: Vec<u8>) {
        if self.endpoint_replies.len() < MAX_ENDPOINT_REPLIES {
            self.endpoint_replies.push_back((transmit, bytes));
        }
    }

    fn drive_quic_and_resume(&mut self, handle: ConnectionHandle, now: Instant) {
        self.drive_quic(handle, now, None);
        self.resume_memory_paused(now);
    }

    fn drive_quic(&mut self, handle: ConnectionHandle, now: Instant, floor: Option<Instant>) {
        loop {
            {
                let Some(peer) = self.quic.get_mut(&handle) else {
                    return;
                };
                peer.refresh_send_deadlines(now);
                while !peer.connection.is_closed() {
                    let Some(event) = peer.connection.poll() else {
                        break;
                    };
                    if peer
                        .handle_event(handle, event, &self.backends, &mut self.jobs, now)
                        .is_err()
                    {
                        peer.close_connection(now, ERR_PROTOCOL);
                        self.jobs
                            .record_rejection(RejectionReason::ProtocolError, now);
                        break;
                    }
                }
                if peer.connection.is_closed() {
                    // @INVARIANT `quinn-proto 0.11.19` marks `is_closed()` true before `poll()` yields `ConnectionLost`
                    while let Some(event) = peer.connection.poll() {
                        if let Event::ConnectionLost { reason } = event {
                            if peer.guard.is_handshaking() {
                                self.jobs
                                    .record_rejection(classify_quic_error(&reason), now);
                            }
                            peer.clear_state();
                        }
                    }
                }
                if !peer.paused_reads.is_empty()
                    && !peer.is_mem_paused
                    && !peer.connection.is_closed()
                {
                    peer.is_mem_paused = true;
                    self.paused_peers
                        .push_back(PeerTarget::Quic(handle, peer.generation));
                }
                peer.refresh_send_deadlines(now);
                peer.sync_memory();
            }
            let Some(peer) = self.quic.get_mut(&handle) else {
                return;
            };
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
                        self.timers
                            .remove(&(at, PeerTarget::Quic(handle, removed.generation)));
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
            self.timers.remove(&(at, PeerTarget::Tcp(id)));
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
            is_open
                .then(|| find_body_deadline(&peer.exchanges))
                .flatten(),
            is_open
                .then(|| find_send_deadline(&peer.exchanges))
                .flatten(),
        ]
        .into_iter()
        .flatten()
        .min();
        update_timer(
            &mut self.timers,
            &mut peer.armed_deadline,
            next,
            PeerTarget::Quic(handle, peer.generation),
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
                    peer.link.write_stall_deadline(),
                    peer.handshake_deadline,
                    peer.find_header_deadline(),
                    find_body_deadline(&peer.exchanges),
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
            PeerTarget::Tcp(id),
        );
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum PeerTarget {
    Quic(ConnectionHandle, u64),
    Tcp(TcpId),
}

#[rustfmt::skip]
struct JobQueues {
    shared        : Arc<SharedLimits>,
    worker        : usize,
    pending       : VecDeque<Job>,
    paused_reads  : VecDeque<PeerTarget>,
    paused_opens  : VecDeque<PeerTarget>,
    paused_starts : VecDeque<PeerTarget>,
}

impl JobQueues {
    fn record_rejection(&self, reason: RejectionReason, now: Instant) {
        self.shared.record_rejection(self.worker, reason, now);
    }
}

struct Backends {
    catalog: Arc<Catalog>,
    router: Arc<Router>,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum GateStep {
    Dispatched,
    Blocked,
    Empty,
}

#[derive(Default)]
struct PeerGates {
    is_read_paused: bool,
    is_open_paused: bool,
    is_start_paused: bool,
}

impl PeerGates {
    fn clear(&mut self) {
        self.is_read_paused = false;
        self.is_open_paused = false;
        self.is_start_paused = false;
    }

    fn start_job<S: Copy + Eq + Hash>(
        &mut self,
        exchanges: &mut HashMap<S, Exchange>,
        guard: &PeerGuard,
        target: ExchangeTarget,
        stream_id: S,
        start: Box<RouterStart>,
        peer_ip: IpAddr,
        jobs: &mut JobQueues,
    ) {
        let Some(exchange) = exchanges.get_mut(&stream_id) else {
            return;
        };
        if let Some(slot) = jobs.shared.try_acquire_router_job(guard.ip_counters()) {
            let (job, lease) = start.into_job(target, slot, peer_ip);
            exchange.body_flow = BodyFlow::InRouter(lease, None);
            jobs.pending.push_back(Job::Router(job));
        } else {
            exchange.body_flow = BodyFlow::PausedStart(start);
            if !self.is_start_paused {
                self.is_start_paused = true;
                jobs.paused_starts.push_back(target.peer());
            }
        }
    }

    fn step_paused_start<S: Copy + Eq + Hash>(
        &mut self,
        exchanges: &mut HashMap<S, Exchange>,
        guard: &PeerGuard,
        jobs: &mut JobQueues,
        peer_ip: IpAddr,
        make_target: impl FnOnce(S) -> ExchangeTarget,
    ) -> GateStep {
        let mut candidate = None;
        let mut has_more = false;
        for (&stream_id, exchange) in exchanges.iter() {
            if matches!(exchange.body_flow, BodyFlow::PausedStart(_)) {
                if candidate.is_none() {
                    candidate = Some(stream_id);
                } else {
                    has_more = true;
                    break;
                }
            }
        }
        let Some(stream_id) = candidate else {
            self.is_start_paused = false;
            return GateStep::Empty;
        };
        let Some(slot) = jobs.shared.try_acquire_router_job(guard.ip_counters()) else {
            return GateStep::Blocked;
        };
        if let Some(exchange) = exchanges.get_mut(&stream_id)
            && let BodyFlow::PausedStart(start) =
                mem::replace(&mut exchange.body_flow, BodyFlow::None)
        {
            let target = make_target(stream_id);
            let peer = target.peer();
            let (job, lease) = start.into_job(target, slot, peer_ip);
            exchange.body_flow = BodyFlow::InRouter(lease, None);
            jobs.pending.push_back(Job::Router(job));
            if has_more {
                jobs.paused_starts.push_back(peer);
            } else {
                self.is_start_paused = false;
            }
        } else {
            self.is_start_paused = false;
        }
        GateStep::Dispatched
    }

    fn start_open<S: Copy + Eq + Hash>(
        &mut self,
        exchanges: &mut HashMap<S, Exchange>,
        guard: &PeerGuard,
        target: ExchangeTarget,
        stream_id: S,
        head: RequestHead,
        jobs: &mut JobQueues,
    ) {
        let Some(exchange) = exchanges.get_mut(&stream_id) else {
            return;
        };
        if let Some(file_guard) = jobs.shared.try_acquire_file(guard.ip_counters()) {
            exchange.body_flow = BodyFlow::InFlight(None);
            jobs.pending.push_back(Job::Disk(DiskRequest::Open {
                target,
                head,
                guard: file_guard,
            }));
        } else {
            exchange.body_flow = BodyFlow::PausedOpen(head);
            if !self.is_open_paused {
                self.is_open_paused = true;
                jobs.paused_opens.push_back(target.peer());
            }
        }
    }

    fn schedule_next_chunk<S: Copy + Eq + Hash>(
        &mut self,
        exchanges: &mut HashMap<S, Exchange>,
        guard: &PeerGuard,
        target: ExchangeTarget,
        stream_id: S,
        jobs: &mut JobQueues,
    ) {
        let Some(exchange) = exchanges.get_mut(&stream_id) else {
            return;
        };
        // A write runs on every flow, so the flow leaves its place only when it is a reader that waits for its next chunk
        if exchange.response.is_some() || !matches!(exchange.body_flow, BodyFlow::Idle(_)) {
            return;
        }
        let BodyFlow::Idle(reader) = mem::replace(&mut exchange.body_flow, BodyFlow::None) else {
            return;
        };
        if guard.passes_memory_gates() {
            exchange.body_flow = BodyFlow::InFlight(None);
            jobs.pending
                .push_back(Job::Disk(DiskRequest::ReadChunk { target, reader }));
        } else {
            exchange.body_flow = BodyFlow::PausedRead(reader);
            if !self.is_read_paused {
                self.is_read_paused = true;
                jobs.paused_reads.push_back(target.peer());
            }
        }
    }

    fn step_paused_read<S: Copy>(
        &mut self,
        exchanges: &mut HashMap<S, Exchange>,
        jobs: &mut JobQueues,
        make_target: impl FnOnce(S) -> ExchangeTarget,
    ) {
        let mut dispatched = None;
        let mut has_more = false;
        for (&stream_id, exchange) in exchanges.iter_mut() {
            if matches!(exchange.body_flow, BodyFlow::PausedRead(_)) {
                if dispatched.is_none() {
                    if let BodyFlow::PausedRead(reader) =
                        mem::replace(&mut exchange.body_flow, BodyFlow::InFlight(None))
                    {
                        dispatched = Some((stream_id, reader));
                    }
                } else {
                    has_more = true;
                    break;
                }
            }
        }
        if let Some((stream_id, reader)) = dispatched {
            let target = make_target(stream_id);
            let peer = target.peer();
            jobs.pending
                .push_back(Job::Disk(DiskRequest::ReadChunk { target, reader }));
            if has_more {
                jobs.paused_reads.push_back(peer);
            } else {
                self.is_read_paused = false;
            }
        } else {
            self.is_read_paused = false;
        }
    }

    fn step_paused_open<S: Copy + Eq + Hash>(
        &mut self,
        exchanges: &mut HashMap<S, Exchange>,
        guard: &PeerGuard,
        jobs: &mut JobQueues,
        make_target: impl FnOnce(S) -> ExchangeTarget,
    ) -> GateStep {
        let mut candidate = None;
        let mut has_more = false;
        for (&stream_id, exchange) in exchanges.iter() {
            if matches!(exchange.body_flow, BodyFlow::PausedOpen(_)) {
                if candidate.is_none() {
                    candidate = Some(stream_id);
                } else {
                    has_more = true;
                    break;
                }
            }
        }
        let Some(stream_id) = candidate else {
            self.is_open_paused = false;
            return GateStep::Empty;
        };
        let Some(file_guard) = jobs.shared.try_acquire_file(guard.ip_counters()) else {
            return GateStep::Blocked;
        };
        if let Some(exchange) = exchanges.get_mut(&stream_id)
            && let BodyFlow::PausedOpen(head) =
                mem::replace(&mut exchange.body_flow, BodyFlow::InFlight(None))
        {
            let target = make_target(stream_id);
            let peer = target.peer();
            jobs.pending.push_back(Job::Disk(DiskRequest::Open {
                target,
                head,
                guard: file_guard,
            }));
            if has_more {
                jobs.paused_opens.push_back(peer);
            } else {
                self.is_open_paused = false;
            }
        } else {
            self.is_open_paused = false;
        }
        GateStep::Dispatched
    }
}

struct TrackedBytes {
    bytes: Bytes,
    memory: Option<Arc<AtomicUsize>>,
    unacked_chunks: Option<Arc<AtomicUsize>>,
}

impl AsRef<[u8]> for TrackedBytes {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}

impl Drop for TrackedBytes {
    fn drop(&mut self) {
        if let Some(memory) = &self.memory {
            memory.fetch_sub(self.bytes.len() + TRACKED_CHUNK_OVERHEAD, Ordering::Relaxed);
        }
        if let Some(chunks) = &self.unacked_chunks {
            chunks.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

// @SECURITY Charge `memory_used` strictly on heap-owned headers and dynamic bodies so zero-copy `Catalog` slices cannot
// trip the memory cap, while counting unacknowledged QUIC body chunks on every stream to bound withheld-ACK stalls
fn track_bytes(
    bytes: Bytes,
    memory: Option<&Arc<AtomicUsize>>,
    unacked_chunks: Option<&Arc<AtomicUsize>>,
) -> Bytes {
    if bytes.is_empty() || (memory.is_none() && unacked_chunks.is_none()) {
        return bytes;
    }
    if let Some(counter) = memory {
        counter.fetch_add(bytes.len() + TRACKED_CHUNK_OVERHEAD, Ordering::Relaxed);
    }
    if let Some(chunks) = unacked_chunks {
        chunks.fetch_add(1, Ordering::Relaxed);
    }
    Bytes::from_owner(TrackedBytes {
        bytes,
        memory: memory.cloned(),
        unacked_chunks: unacked_chunks.cloned(),
    })
}

#[rustfmt::skip]
struct QuicPeer {
    connection         : Connection,
    exchanges          : HashMap<StreamId, Exchange>,
    paused_reads       : VecDeque<StreamId>,
    gates              : PeerGates,
    tracked_send       : Arc<AtomicUsize>,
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
        self.gates.clear();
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
        if self.connection.is_closed() {
            self.guard.sync_memory(0, 0);
            return;
        }
        let mut stream_bytes = 0usize;
        let mut waiting_bytes = 0usize;
        for exchange in self.exchanges.values() {
            stream_bytes += exchange.heap_bytes();
            waiting_bytes += exchange.waiting_bytes();
        }
        self.guard.sync_memory(
            stream_bytes + self.tracked_send.load(Ordering::Relaxed),
            waiting_bytes,
        );
    }

    fn finish_body(
        &mut self,
        handle: ConnectionHandle,
        id: StreamId,
        outcome: BodyOutcome,
        jobs: &mut JobQueues,
        now: Instant,
    ) -> Option<()> {
        let is_retry = outcome.is_retry_1rtt();
        let exchange = self.exchanges.get_mut(&id)?;
        match exchange.finish_body(outcome) {
            Ok(true) => {
                if is_retry && !exchange.is_recv_done {
                    let _ = self
                        .connection
                        .recv_stream(id)
                        .stop(VarInt::from_u32(ERR_BODY_IGNORED));
                    exchange.is_recv_done = true;
                }
                self.write_stream(handle, id, jobs, now, false);
            }
            Ok(false) => {}
            Err(code) => {
                let _ = self.connection.send_stream(id).reset(code);
                forget_if_done(&mut self.exchanges, id);
            }
        }
        Some(())
    }

    fn handle_event(
        &mut self,
        handle: ConnectionHandle,
        event: Event,
        backends: &Backends,
        jobs: &mut JobQueues,
        now: Instant,
    ) -> Result<(), Violation> {
        match event {
            Event::Connected => {
                self.handshake_deadline = None;
                self.guard.finish_handshake();
                if let Err(reason) = self.guard.admit_ip(self.ip_key, now) {
                    jobs.record_rejection(reason, now);
                    self.close_connection(now, ERR_PROTOCOL);
                }
            }
            Event::ConnectionLost { reason } => {
                if self.guard.is_handshaking() {
                    jobs.record_rejection(classify_quic_error(&reason), now);
                }
                self.clear_state();
            }
            Event::Stream(StreamEvent::Opened { dir: Dir::Bi }) => {
                while let Some(id) = self.connection.streams().accept(Dir::Bi) {
                    // @SECURITY Server connections drop 1-RTT packets during the handshake, so streams opened while
                    // handshaking arrived in 0-RTT
                    let is_early = self.connection.is_handshaking();
                    if is_early {
                        self.guard.bind_early_ip(self.ip_key, now);
                    }
                    self.exchanges.insert(id, Exchange::new(is_early));
                    if self.guard.should_pause_for_memory() {
                        self.pause_stream_read(id);
                    } else {
                        self.read_stream(handle, id, backends, jobs, now)?;
                    }
                }
            }
            Event::Stream(StreamEvent::Readable { id }) => {
                // The bytes of a reserved body fill memory counted before they arrived, so its reads skip the pause
                let is_uploading = self.exchanges.get(&id).is_some_and(Exchange::is_uploading);
                if !is_uploading && self.guard.should_pause_for_memory() {
                    self.pause_stream_read(id);
                } else {
                    self.read_stream(handle, id, backends, jobs, now)?;
                }
            }
            Event::Stream(StreamEvent::Writable { id }) => {
                self.write_stream(handle, id, jobs, now, true);
            }
            Event::Stream(StreamEvent::Finished { id }) => {
                if let Some(exchange) = self.exchanges.get_mut(&id) {
                    exchange.end_send();
                }
                forget_if_done(&mut self.exchanges, id);
            }
            Event::Stream(StreamEvent::Stopped { id, error_code }) => {
                if let Some(exchange) = self.exchanges.get_mut(&id) {
                    if exchange.defer_stop(error_code) {
                        return Ok(());
                    }
                    if exchange.is_uploading() && !exchange.is_recv_done {
                        let _ = self
                            .connection
                            .recv_stream(id)
                            .stop(VarInt::from_u32(ERR_BODY_IGNORED));
                        exchange.is_recv_done = true;
                    }
                    exchange.end_send();
                }
                let _ = self.connection.send_stream(id).reset(error_code);
                forget_if_done(&mut self.exchanges, id);
            }
            _ => {}
        }
        Ok(())
    }

    fn read_stream(
        &mut self,
        handle: ConnectionHandle,
        id: StreamId,
        backends: &Backends,
        jobs: &mut JobQueues,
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
        let mut send_reset = None;
        loop {
            match chunks.next(usize::MAX) {
                Ok(Some(chunk)) => {
                    match exchange.take(&chunk.bytes, false, backends, &self.guard, now) {
                        // An upload returns a second `Taken` when its body completes, after a first one without a start
                        Ok(Some(taken)) => parsed = Some(taken),
                        Ok(None) => {}
                        Err(violation) => {
                            outcome = Err(violation);
                            break;
                        }
                    }
                }
                Ok(None) => {
                    outcome = exchange.on_recv_fin();
                    break;
                }
                Err(ReadError::Blocked) => break,
                Err(ReadError::Reset(_)) => {
                    send_reset = exchange.on_recv_reset();
                    break;
                }
            }
        }
        let _ = chunks.finalize();
        outcome?;
        if let Some(code) = send_reset {
            let _ = self
                .connection
                .send_stream(id)
                .reset(VarInt::from_u32(code));
        } else if !exchange.is_recv_done && exchange.expected_len.is_none() {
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
            let target = ExchangeTarget::Quic {
                handle,
                generation: self.generation,
                stream_id: id,
            };
            match parsed.start {
                Some(Start::Static(head)) => {
                    self.gates
                        .start_open(&mut self.exchanges, &self.guard, target, id, head, jobs);
                }
                Some(Start::Router(start)) => {
                    let peer_ip = self.connection.remote_address().ip();
                    self.gates.start_job(
                        &mut self.exchanges,
                        &self.guard,
                        target,
                        id,
                        start,
                        peer_ip,
                        jobs,
                    );
                }
                None => self.write_stream(handle, id, jobs, now, false),
            }
        }
        forget_if_done(&mut self.exchanges, id);
        Ok(())
    }

    fn refresh_send_deadlines(&mut self, now: Instant) {
        if self.connection.is_closed() {
            return;
        }
        for exchange in self.exchanges.values_mut() {
            let live = exchange.unacked_chunks.load(Ordering::Relaxed);
            if live < exchange.last_unacked_chunks {
                exchange.send_deadline = Some(now + IDLE_TIMEOUT);
            }
            exchange.last_unacked_chunks = live;
            let is_holding_send = !exchange.is_send_done
                && (live > 0
                    || !exchange.outgoing[0].is_empty()
                    || !exchange.outgoing[1].is_empty()
                    || exchange.awaiting_fin_ack);
            if is_holding_send {
                exchange.send_deadline.get_or_insert(now + IDLE_TIMEOUT);
            } else {
                exchange.send_deadline = None;
            }
        }
    }

    fn write_stream(
        &mut self,
        handle: ConnectionHandle,
        id: StreamId,
        jobs: &mut JobQueues,
        now: Instant,
        is_from_writable: bool,
    ) {
        // The drained parts of a stream that the peer could not take over drop after the peer counts their bytes
        let mut parts = Vec::new();
        if let Some(exchange) = self.exchanges.get_mut(&id) {
            let mut send = self.connection.send_stream(id);
            // @INVARIANT `quinn-proto 0.11.19` emits `Writable` only after returning `Blocked`, so partial writes
            // loop until `Blocked`
            loop {
                if let Some(mut part) = exchange.take_stream_chunk() {
                    self.guard.absorb(&mut part);
                    parts.push(part);
                }
                if exchange.outgoing[0].is_empty()
                    && exchange.outgoing[1].is_empty()
                    && let Some(response) = &mut exchange.response
                {
                    if !response.head.is_empty() {
                        exchange.outgoing[0] = track_bytes(
                            mem::take(&mut response.head),
                            Some(&self.tracked_send),
                            None,
                        );
                    }
                    let len = response.body.len().min(RESPONSE_CHUNK_SIZE);
                    if len > 0 {
                        let chunk = response.body.split_to(len);
                        let mem_counter = response.is_heap.then_some(&self.tracked_send);
                        exchange.outgoing[1] =
                            track_bytes(chunk, mem_counter, Some(&exchange.unacked_chunks));
                        exchange.last_unacked_chunks += 1;
                    }
                }
                if exchange.outgoing[0].is_empty() && exchange.outgoing[1].is_empty() {
                    let Some(response) = exchange.response.take() else {
                        break;
                    };
                    if response.is_fin {
                        match send.finish() {
                            Ok(()) => exchange.awaiting_fin_ack = true,
                            Err(FinishError::Stopped(code)) => {
                                let _ = send.reset(code);
                                exchange.end_send();
                            }
                            Err(FinishError::ClosedStream) => exchange.end_send(),
                        }
                    }
                    continue;
                }
                // Track whether `outgoing[1]` (body `DATA`) shrinks on a peer `Writable` grant
                let body_before = exchange.outgoing[1].len();
                match send.write_chunks(&mut exchange.outgoing) {
                    Ok(_) => {
                        if is_from_writable && exchange.outgoing[1].len() < body_before {
                            exchange.send_deadline = Some(now + IDLE_TIMEOUT);
                        }
                    }
                    Err(WriteError::Blocked) => {
                        exchange.send_deadline.get_or_insert(now + IDLE_TIMEOUT);
                        self.sync_memory();
                        return;
                    }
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
        }
        let target = ExchangeTarget::Quic {
            handle,
            generation: self.generation,
            stream_id: id,
        };
        self.gates
            .schedule_next_chunk(&mut self.exchanges, &self.guard, target, id, jobs);
        self.sync_memory();
        forget_if_done(&mut self.exchanges, id);
    }
}

#[rustfmt::skip]
struct TcpPeer {
    link               : TlsMux,
    exchanges          : HashMap<u32, Exchange>,
    gates              : PeerGates,
    tracked_send       : Arc<AtomicUsize>,
    guard              : PeerGuard,
    remote_ip          : IpAddr,
    handshake_deadline : Option<Instant>,
    queued_flush       : bool,
    armed_deadline     : Option<Instant>,
}

impl TcpPeer {
    fn close(&mut self) {
        self.link.close();
        self.handshake_deadline = None;
        self.exchanges.clear();
        self.gates.clear();
    }

    fn sync_memory(&mut self) {
        let mut extra_bytes = 0usize;
        let mut waiting_bytes = 0usize;
        for exchange in self.exchanges.values() {
            extra_bytes += exchange.heap_bytes();
            waiting_bytes += exchange.waiting_bytes();
        }
        self.guard.sync_memory(
            self.link.buffered_bytes() + extra_bytes + self.tracked_send.load(Ordering::Relaxed),
            waiting_bytes,
        );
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

    fn finish_body(&mut self, stream_id: u32, outcome: BodyOutcome) {
        let Some(exchange) = self.exchanges.get_mut(&stream_id) else {
            return;
        };
        let is_retry = outcome.is_retry_1rtt();
        match exchange.finish_body(outcome) {
            Ok(true) if is_retry && !exchange.is_recv_done => {
                self.link.mux_mut().stop_recv(stream_id, ERR_BODY_IGNORED);
                exchange.is_recv_done = true;
            }
            Ok(_) => {}
            Err(code) => {
                self.link
                    .mux_mut()
                    .reset_send(stream_id, code.into_inner() as u32);
                forget_if_done(&mut self.exchanges, stream_id);
            }
        }
    }

    // @INVARIANT Partial request headers stay unconsumed in `TcpMux` against the 512 KB window until parsed
    fn handle_event(
        &mut self,
        id: TcpId,
        event: MuxEvent,
        backends: &Backends,
        jobs: &mut JobQueues,
        now: Instant,
    ) -> Result<(), Violation> {
        match event {
            MuxEvent::Headers { stream_id, payload } => {
                self.exchanges.insert(stream_id, Exchange::new(false));
                self.take(id, stream_id, &payload, backends, jobs, now)?;
            }
            MuxEvent::Data { stream_id, payload } => {
                self.take(id, stream_id, &payload, backends, jobs, now)?;
            }
            MuxEvent::Fin { stream_id } => {
                let Some(exchange) = self.exchanges.get_mut(&stream_id) else {
                    return Ok(());
                };
                exchange.on_recv_fin()?;
                forget_if_done(&mut self.exchanges, stream_id);
            }
            MuxEvent::Reset { stream_id, .. } => {
                let Some(exchange) = self.exchanges.get_mut(&stream_id) else {
                    return Ok(());
                };
                if let Some(code) = exchange.on_recv_reset() {
                    self.link.mux_mut().reset_send(stream_id, code);
                }
                forget_if_done(&mut self.exchanges, stream_id);
            }
            MuxEvent::Stopped { stream_id, code } => {
                if let Some(exchange) = self.exchanges.get_mut(&stream_id) {
                    if exchange.defer_stop(VarInt::from_u32(code)) {
                        return Ok(());
                    }
                    if exchange.is_uploading() && !exchange.is_recv_done {
                        self.link.mux_mut().stop_recv(stream_id, ERR_BODY_IGNORED);
                        exchange.is_recv_done = true;
                    }
                    exchange.end_send();
                }
                self.link.mux_mut().reset_send(stream_id, code);
                forget_if_done(&mut self.exchanges, stream_id);
            }
        }
        Ok(())
    }

    fn take(
        &mut self,
        id: TcpId,
        stream_id: u32,
        bytes: &[u8],
        backends: &Backends,
        jobs: &mut JobQueues,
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
        let taken = exchange.take(bytes, true, backends, &self.guard, now)?;
        if was_parsed || taken.is_some() {
            let consumed = if was_parsed {
                bytes.len()
            } else {
                exchange.received
            };
            mux.on_bytes_consumed(
                stream_id,
                consumed as u32,
                MUX_INITIAL_REQ_STREAM_CREDIT,
                false,
            );
        } else if !exchange.is_recv_done {
            exchange.header_deadline.get_or_insert(now + HEADER_TIMEOUT);
        }
        if exchange.is_uploading() {
            // The head stays parked with the other heads, and the body bytes after it return their credit at once
            mux.skip_credit_pause(stream_id);
        }
        let mut start = None;
        if let Some(taken) = taken {
            if taken.stops_body && !exchange.is_recv_done {
                mux.stop_recv(stream_id, ERR_BODY_IGNORED);
                exchange.is_recv_done = true;
            }
            start = taken.start;
        }
        let target = ExchangeTarget::Tcp { id, stream_id };
        match start {
            Some(Start::Static(head)) => {
                self.gates.start_open(
                    &mut self.exchanges,
                    &self.guard,
                    target,
                    stream_id,
                    head,
                    jobs,
                );
            }
            Some(Start::Router(start)) => {
                self.gates.start_job(
                    &mut self.exchanges,
                    &self.guard,
                    target,
                    stream_id,
                    start,
                    self.remote_ip,
                    jobs,
                );
            }
            None => {}
        }
        forget_if_done(&mut self.exchanges, stream_id);
        Ok(())
    }

    fn refill_responses(
        &mut self,
        id: TcpId,
        jobs: &mut JobQueues,
        parts: &mut Vec<MemoryGuard>,
    ) -> bool {
        let mux = self.link.mux_mut();
        let mut has_queued = false;
        let mut ready_streams = Vec::new();
        for (&stream_id, exchange) in &mut self.exchanges {
            loop {
                // A stream chunk leaves the queue once the mux holds at most the head of the stream, so a stream without
                // credit keeps its pushes in its queue, and the drain of the mux runs this refill again
                if mux.queued_send_len(stream_id) <= RESPONSE_SIZE
                    && let Some(mut part) = exchange.take_stream_chunk()
                {
                    self.guard.absorb(&mut part);
                    parts.push(part);
                }
                let Some(response) = &mut exchange.response else {
                    break;
                };
                if !response.head.is_empty() {
                    mux.send_headers(stream_id, mem::take(&mut response.head).to_vec());
                    has_queued = true;
                }
                while mux.queued_send_len(stream_id) < RESPONSE_CHUNK_SIZE {
                    let len = response.body.len().min(RESPONSE_CHUNK_SIZE);
                    let chunk = response.body.split_to(len);
                    let send_fin = response.body.is_empty() && response.is_fin;
                    if !chunk.is_empty() || send_fin {
                        let tracked = if response.is_heap {
                            track_bytes(chunk, Some(&self.tracked_send), None)
                        } else {
                            chunk
                        };
                        mux.send_data(stream_id, tracked, send_fin);
                        has_queued = true;
                    }
                    if response.body.is_empty() {
                        if response.is_fin {
                            exchange.end_send();
                        } else {
                            exchange.response = None;
                        }
                        break;
                    }
                }
                if exchange.response.is_some() {
                    break;
                }
            }
            if exchange.response.is_none()
                && mux.queued_send_len(stream_id) == 0
                && matches!(exchange.body_flow, BodyFlow::Idle(_))
            {
                ready_streams.push(stream_id);
            }
        }
        for stream_id in ready_streams {
            self.gates.schedule_next_chunk(
                &mut self.exchanges,
                &self.guard,
                ExchangeTarget::Tcp { id, stream_id },
                stream_id,
                jobs,
            );
        }
        self.exchanges.retain(|_, exchange| !exchange.is_done());
        has_queued
    }
}

enum BodyFlow {
    None,
    Uploading(Box<Upload>),
    /// A complete request to a route that waits at the router gate, freed whole by the I/O thread.
    PausedStart(Box<RouterStart>),
    /// A job handed to the router threads, with the code of a `STOP` that waits for its completion.
    InRouter(LeaseHandle, Option<VarInt>),
    PausedOpen(RequestHead),
    InFlight(Option<VarInt>),
    Idle(StaticReader),
    PausedRead(StaticReader),
    Streaming(StreamFeed),
}

#[rustfmt::skip]
struct Upload {
    head     : RequestHead,
    route    : RouteMatch,
    body     : Vec<u8>,
    body_len : usize,
    guard    : MemoryGuard,
}

#[rustfmt::skip]
struct Exchange {
    request             : Vec<u8>,
    received            : usize,
    expected_len        : Option<usize>,
    header_deadline     : Option<Instant>,
    body_deadline       : Option<Instant>,
    send_deadline       : Option<Instant>,
    outgoing            : [Bytes; 2],
    unacked_chunks      : Arc<AtomicUsize>,
    last_unacked_chunks : usize,
    awaiting_fin_ack    : bool,
    is_early            : bool,
    is_read_paused      : bool,
    response            : Option<Response>,
    body_flow           : BodyFlow,
    is_recv_done        : bool,
    is_send_done        : bool,
}

impl Exchange {
    fn new(is_early: bool) -> Self {
        Self {
            request: Vec::new(),
            received: 0,
            expected_len: None,
            header_deadline: None,
            body_deadline: None,
            send_deadline: None,
            outgoing: [Bytes::new(), Bytes::new()],
            unacked_chunks: Arc::new(AtomicUsize::new(0)),
            last_unacked_chunks: 0,
            awaiting_fin_ack: false,
            is_early,
            is_read_paused: false,
            response: None,
            body_flow: BodyFlow::None,
            is_recv_done: false,
            is_send_done: false,
        }
    }

    fn heap_response_bytes(&self) -> usize {
        self.response.as_ref().map_or(0, Response::heap_len)
    }

    // @INVARIANT `InFlight` charges the chunk a disk thread reads, while the bytes of an upload and of a router job sit
    // in their `MemoryGuard`, so those states do not add to this sum and their bytes count once
    fn heap_bytes(&self) -> usize {
        let flow = match &self.body_flow {
            BodyFlow::InFlight(_) => STATIC_CHUNK_SIZE,
            BodyFlow::PausedOpen(head) => head.heap_len(),
            _ => 0,
        };
        self.request.capacity() + self.heap_response_bytes() + flow
    }

    fn waiting_bytes(&self) -> usize {
        match &self.body_flow {
            BodyFlow::PausedOpen(head) => head.heap_len(),
            _ => 0,
        }
    }

    fn is_uploading(&self) -> bool {
        matches!(self.body_flow, BodyFlow::Uploading(_))
    }

    fn defer_stop(&mut self, code: VarInt) -> bool {
        let stopped = match &mut self.body_flow {
            BodyFlow::InFlight(stopped) => stopped,
            // A job still queued is cancelled, so its stream slot frees at once
            BodyFlow::InRouter(lease, stopped) if !lease.try_cancel() => stopped,
            _ => return false,
        };
        // Hold the stream slot until the in-flight job finishes
        *stopped = Some(code);
        self.response = None;
        self.outgoing = [Bytes::new(), Bytes::new()];
        self.last_unacked_chunks = self.unacked_chunks.load(Ordering::Relaxed);
        self.awaiting_fin_ack = false;
        self.send_deadline = None;
        true
    }

    fn finish_body(&mut self, outcome: BodyOutcome) -> Result<bool, VarInt> {
        if self.is_send_done {
            return Ok(false);
        }
        if let BodyFlow::InFlight(Some(code)) | BodyFlow::InRouter(_, Some(code)) = self.body_flow {
            drop(outcome);
            self.end_send();
            return Err(code);
        }
        if !self.apply_body_outcome(outcome) {
            self.end_send();
            return Err(VarInt::from_u32(ERR_CANCELLED));
        }
        Ok(true)
    }

    fn apply_body_outcome(&mut self, outcome: BodyOutcome) -> bool {
        match outcome {
            BodyOutcome::Head {
                outcome,
                content_type,
                code,
                total_len,
                chunk,
                next,
            } => {
                let is_fin = next.is_none();
                self.body_flow = next.map_or(BodyFlow::None, BodyFlow::Idle);
                let head = Response::header_bytes(outcome, content_type, code, total_len);
                self.response = Some(Response::body_head(head, chunk, is_fin));
                true
            }
            BodyOutcome::Chunk { chunk, next } => {
                let is_fin = next.is_none();
                self.body_flow = next.map_or(BodyFlow::None, BodyFlow::Idle);
                self.response = Some(Response::body_chunk(chunk, is_fin));
                true
            }
            BodyOutcome::Stream { content_type, feed } => {
                self.body_flow = BodyFlow::Streaming(feed);
                let head = Response::header_bytes(OUTCOME_OK, content_type, 0, u32::MAX);
                self.response = Some(Response::body_head(head, Bytes::new(), false));
                true
            }
            BodyOutcome::Failed(code) => {
                self.body_flow = BodyFlow::None;
                self.response = Some(Response::gateway_error(code));
                true
            }
            BodyOutcome::Aborted => false,
        }
    }

    /// Takes the bytes of a request. Returns a `Taken` when its head parses and again when the body of an upload
    /// completes, and the handler of a route starts there without a wait for the `FIN`.
    fn take(
        &mut self,
        bytes: &[u8],
        is_tcp: bool,
        backends: &Backends,
        guard: &PeerGuard,
        now: Instant,
    ) -> Result<Option<Taken>, Violation> {
        self.received += bytes.len();
        if let Some(expected) = self.expected_len {
            if self.received > expected {
                return Err(Violation);
            }
            self.append_upload(bytes, now);
            return Ok(self.finish_upload().map(|start| Taken {
                stops_body: false,
                start: Some(start),
            }));
        }
        let max_head = MAX_REQUEST_HEADERS_BYTES as usize;
        let slice_len = bytes.len().min(max_head - self.request.len());
        let needed = self.request.len() + slice_len;
        if needed > self.request.capacity() {
            let target = needed
                .max(self.request.capacity().saturating_mul(2))
                .min(max_head);
            self.request.reserve_exact(target - self.request.len());
        }
        self.request.extend_from_slice(&bytes[..slice_len]);
        let Some(request) = parse_request(&self.request, self.is_early, is_tcp)? else {
            return Ok(None);
        };
        let head_len = request.head_len;
        let expected = head_len + request.body_len;
        if self.received > expected {
            return Err(Violation);
        }
        self.expected_len = Some(expected);
        self.header_deadline = None;
        let mut taken = Taken {
            stops_body: request.body_len > 0,
            start: None,
        };
        if !self.is_send_done {
            match answer(&request.op, backends) {
                Answer::Immediate(response) => self.response = Some(response),
                Answer::Static(head) => taken.start = Some(Start::Static(head)),
                Answer::Router(head, route) => {
                    // The head is already in memory, so it is charged without a refusal and waits at its gate
                    let mut memory = guard.charge_waiting(head.heap_len());
                    if request.body_len == 0 {
                        taken.start = Some(Start::Router(Box::new(RouterStart {
                            head,
                            route,
                            body: Bytes::new(),
                            guard: memory,
                        })));
                    } else if guard.try_reserve_body(&mut memory, request.body_len) {
                        taken.stops_body = false;
                        self.body_deadline = Some(now + BODY_TIMEOUT);
                        self.body_flow = BodyFlow::Uploading(Box::new(Upload {
                            head,
                            route,
                            body: Vec::new(),
                            body_len: request.body_len,
                            guard: memory,
                        }));
                    } else {
                        self.response = Some(Response::gateway_error(TRANSPORT_ERR_BUSY));
                    }
                }
            }
        }
        let head_buffer = mem::take(&mut self.request);
        self.append_upload(&head_buffer[head_len..], now);
        self.append_upload(&bytes[slice_len..], now);
        if let Some(start) = self.finish_upload() {
            taken.start = Some(start);
        }
        Ok(Some(taken))
    }

    fn on_recv_fin(&mut self) -> Result<(), Violation> {
        if self.expected_len != Some(self.received) {
            return Err(Violation);
        }
        self.is_recv_done = true;
        self.header_deadline = None;
        Ok(())
    }

    fn on_recv_reset(&mut self) -> Option<u32> {
        self.is_recv_done = true;
        self.header_deadline = None;
        self.body_deadline = None;
        // A reset before the last byte cancels an upload, and a start that waits at its gate goes whole with it
        let is_cancelled = matches!(
            self.body_flow,
            BodyFlow::Uploading(_) | BodyFlow::PausedStart(_)
        );
        if self.expected_len.is_some() && !is_cancelled {
            return None;
        }
        self.end_send();
        Some(ERR_CANCELLED)
    }

    fn end_send(&mut self) {
        self.response = None;
        self.outgoing = [Bytes::new(), Bytes::new()];
        self.last_unacked_chunks = 0;
        self.awaiting_fin_ack = false;
        self.send_deadline = None;
        self.body_deadline = None;
        self.body_flow = BodyFlow::None;
        self.is_send_done = true;
    }

    fn is_done(&self) -> bool {
        self.is_send_done && self.is_recv_done
    }

    fn take_stream_chunk(&mut self) -> Option<MemoryGuard> {
        if self.response.is_some() || self.is_send_done {
            return None;
        }
        let BodyFlow::Streaming(feed) = &self.body_flow else {
            return None;
        };
        let chunk = feed.take_chunk()?;
        if chunk.is_last {
            self.body_flow = BodyFlow::None;
        }
        self.response = Some(Response::body_chunk(chunk.bytes, chunk.is_last));
        Some(chunk.memory)
    }

    /// Grows the body of an upload with the bytes that arrive, so a head that claims `16 MB` holds `0 B` until bytes
    /// come. The buffer stays inside the reservation of its `MemoryGuard`.
    fn append_upload(&mut self, part: &[u8], now: Instant) {
        let BodyFlow::Uploading(upload) = &mut self.body_flow else {
            return;
        };
        if part.is_empty() {
            return;
        }
        let needed = upload.body.len() + part.len();
        if needed > upload.body.capacity() {
            let target = needed
                .max(upload.body.capacity().saturating_mul(2))
                .min(upload.body_len);
            upload.body.reserve_exact(target - upload.body.len());
        }
        upload.body.extend_from_slice(part);
        self.body_deadline = Some(now + BODY_TIMEOUT);
    }

    fn finish_upload(&mut self) -> Option<Start> {
        if !self.is_uploading() || self.expected_len != Some(self.received) {
            return None;
        }
        self.body_deadline = None;
        let BodyFlow::Uploading(upload) = mem::replace(&mut self.body_flow, BodyFlow::None) else {
            return None;
        };
        let Upload {
            head,
            route,
            body,
            guard,
            ..
        } = *upload;
        Some(Start::Router(Box::new(RouterStart {
            head,
            route,
            body: Bytes::from(body),
            guard,
        })))
    }
}

struct Taken {
    stops_body: bool,
    start: Option<Start>,
}

enum Start {
    Static(RequestHead),
    Router(Box<RouterStart>),
}

enum Answer {
    Immediate(Response),
    Static(RequestHead),
    Router(RequestHead, RouteMatch),
}

struct Response {
    head: Bytes,
    body: Bytes,
    is_heap: bool,
    is_fin: bool,
}

impl Response {
    fn header_bytes(outcome: u8, content_type: u16, code: u32, body_len_hint: u32) -> Bytes {
        ResponseHeader {
            outcome,
            reserved: 0,
            content_type,
            code,
            body_len_hint,
        }
        .to_le_bytes()
        .to_vec()
        .into()
    }

    fn heap_len(&self) -> usize {
        if self.is_heap { self.body.len() } else { 0 }
    }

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
            is_heap: false,
            is_fin: true,
        }
    }

    fn unary(content_type: u16, body: Bytes) -> Self {
        Self {
            head: Self::header_bytes(OUTCOME_OK, content_type, 0, body.len() as u32),
            body,
            is_heap: false,
            is_fin: true,
        }
    }

    fn body_head(head: Bytes, chunk: Bytes, is_fin: bool) -> Self {
        Self {
            head,
            body: chunk,
            is_heap: true,
            is_fin,
        }
    }

    fn body_chunk(chunk: Bytes, is_fin: bool) -> Self {
        Self {
            head: Bytes::new(),
            body: chunk,
            is_heap: true,
            is_fin,
        }
    }

    fn gateway_error(code: u32) -> Self {
        Self {
            head: Self::header_bytes(OUTCOME_GATEWAY_ERROR, CONTENT_BYTES, code, 0),
            body: Bytes::new(),
            is_heap: false,
            is_fin: true,
        }
    }
}

#[derive(Debug)]
struct Violation;

fn find_header_deadline<K>(exchanges: &HashMap<K, Exchange>) -> Option<Instant> {
    exchanges
        .values()
        .filter(|exchange| !exchange.is_read_paused)
        .filter_map(|exchange| exchange.header_deadline)
        .min()
}

fn find_body_deadline<K>(exchanges: &HashMap<K, Exchange>) -> Option<Instant> {
    exchanges
        .values()
        .filter_map(|exchange| exchange.body_deadline)
        .min()
}

fn find_send_deadline<K>(exchanges: &HashMap<K, Exchange>) -> Option<Instant> {
    exchanges
        .values()
        .filter_map(|exchange| exchange.send_deadline)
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
    timers: &mut BTreeSet<(Instant, PeerTarget)>,
    armed: &mut Option<Instant>,
    next: Option<Instant>,
    target: PeerTarget,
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

struct Request<'a> {
    head_len: usize,
    body_len: usize,
    op: Op<'a>,
}

enum Op<'a> {
    OpenApp { path: &'a str },
    ListApps,
    FetchSym { slug: &'a [u8] },
    Query(Call<'a>),
    Action(Call<'a>),
    Stream(Call<'a>),
    InvalidMeta,
}

#[rustfmt::skip]
struct Call<'a> {
    slug         : &'a str,
    path         : &'a str,
    meta         : &'a [u8],
    content_type : u16,
    is_0rtt      : bool,
}

/// Parses a stream's opening request once its header, slug, route, and metadata have arrived.
fn parse_request(
    bytes: &[u8],
    is_early: bool,
    is_tcp: bool,
) -> Result<Option<Request<'_>>, Violation> {
    let Some(&op) = bytes.get(1) else {
        return Ok(None);
    };
    if op == WIRE_OP_OPEN_APP {
        let Some(head) = bytes.first_chunk::<FLIGHT1_REQUEST_SIZE>() else {
            return Ok(None);
        };
        let header = Flight1RequestHeader::from_le_bytes(head);
        check_early_flag(header.flags, is_early, is_tcp)?;
        validate_flight1_request_header(&header).map_err(|_| Violation)?;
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
    check_early_flag(header.flags, is_early, is_tcp)?;
    validate_request_header(&header).map_err(|_| Violation)?;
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
        wire_op => {
            let slug_str = core::str::from_utf8(slug).map_err(|_| Violation)?;
            let path = read_path(&bytes[slug_end..path_end])?;
            let meta = &bytes[path_end..head_len];
            let call = Call {
                slug: slug_str,
                path,
                meta,
                content_type: header.content_type,
                is_0rtt: header.flags & REQ_FLAG_0RTT != 0,
            };
            if validate_meta_bytes(meta, MAX_SQE_META_PAIRS, true).is_err() {
                Op::InvalidMeta
            } else if wire_op == WIRE_OP_QUERY {
                Op::Query(call)
            } else if wire_op == WIRE_OP_ACTION {
                Op::Action(call)
            } else {
                Op::Stream(call)
            }
        }
    };
    Ok(Some(Request {
        head_len,
        body_len: header.body_len as usize,
        op,
    }))
}

// @SECURITY On QUIC a stream opened while handshaking arrived in 0-RTT, so a header there without `REQ_FLAG_0RTT` is
// a `Violation` and the validators check the flag the client sent. A flagged stream after the handshake stays legal,
// since `quinn-proto 0.11.19` still decrypts 0-RTT packets after `Finished`. TCP does not carry early data.
fn check_early_flag(flags: u16, is_early: bool, is_tcp: bool) -> Result<(), Violation> {
    let is_flagged = flags & REQ_FLAG_0RTT != 0;
    if (is_tcp && is_flagged) || (is_early && !is_flagged) {
        return Err(Violation);
    }
    Ok(())
}

fn read_path(bytes: &[u8]) -> Result<&str, Violation> {
    core::str::from_utf8(bytes)
        .ok()
        .filter(|path| path.starts_with('/'))
        .ok_or(Violation)
}

fn answer(op: &Op<'_>, backends: &Backends) -> Answer {
    let catalog = &backends.catalog;
    match op {
        Op::OpenApp { path } => match catalog.route(path) {
            Route::App(app) => Answer::Immediate(Response::flight1(
                FLIGHT1_NAK_FOLLOWS,
                &app.slug,
                app.image.clone(),
            )),
            Route::Catalog => Answer::Immediate(Response::flight1(
                FLIGHT1_CATALOG_FOLLOWS,
                "",
                catalog.body().clone(),
            )),
            Route::NotFound => {
                Answer::Immediate(Response::flight1(FLIGHT1_NOT_FOUND, "", Bytes::new()))
            }
        },
        Op::ListApps => Answer::Immediate(Response::unary(CONTENT_BYTES, catalog.body().clone())),
        Op::FetchSym { slug } => match catalog.find_app(slug).and_then(|app| app.symbols.clone()) {
            Some(table) => Answer::Immediate(Response::unary(CONTENT_UTF8, table)),
            None => Answer::Immediate(Response::gateway_error(TRANSPORT_ERR_NOT_FOUND)),
        },
        Op::Query(call) | Op::Action(call) | Op::Stream(call) => {
            let op = match op {
                Op::Action(_) => CallOp::Action,
                Op::Stream(_) => CallOp::Stream,
                _ => CallOp::Query,
            };
            let build_head = |meta: &[u8]| RequestHead {
                slug: call.slug.into(),
                route: call.path.into(),
                meta: meta.into(),
                content_type: call.content_type,
                is_0rtt: call.is_0rtt,
            };
            match backends.router.find_route(op, call.slug, call.path) {
                Some(route) => Answer::Router(build_head(call.meta), route),
                // A static open reads the slug and the route, so it does not hold the metadata
                None if op == CallOp::Query && catalog.find_app(call.slug.as_bytes()).is_some() => {
                    Answer::Static(build_head(&[]))
                }
                None => Answer::Immediate(Response::gateway_error(TRANSPORT_ERR_NOT_FOUND)),
            }
        }
        Op::InvalidMeta => Answer::Immediate(Response::gateway_error(TRANSPORT_ERR_INVALID_ARG)),
    }
}

fn forget_if_done<K: Eq + Hash>(exchanges: &mut HashMap<K, Exchange>, id: K) {
    if exchanges.get(&id).is_some_and(Exchange::is_done) {
        exchanges.remove(&id);
    }
}

#[cfg(test)]
mod tests;
