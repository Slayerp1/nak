//! Sans-IO `nak/1` server state machine driving `quinn-proto` QUIC and the TLS-over-TCP credit mux on one I/O thread.
//! Callers supply `now` on every event so tests can drive the core deterministically without sockets or timers.
#![forbid(unsafe_code)]

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::hash::Hash;
use std::io::{self, ErrorKind, Write};
use std::mem;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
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
    TRANSPORT_ERR_INVALID_ARG, TRANSPORT_ERR_NOT_FOUND, TRANSPORT_ERR_PROTOCOL_ERROR,
    TRANSPORT_ERR_TIMEOUT, TRANSPORT_ERR_UPSTREAM_UNAVAILABLE, WIRE_OP_ACTION, WIRE_OP_FETCH_SYM,
    WIRE_OP_LIST_APPS, WIRE_OP_OPEN_APP, WIRE_OP_QUERY, WIRE_OP_STREAM, is_valid_slug,
    validate_flight1_request_header, validate_meta_bytes, validate_request_header,
};
use nak_transport::{
    Clock, IDLE_TIMEOUT, MuxError, MuxEvent, ServerSessionStore, TLS_MUX_SCRATCH_SIZE, TlsMux,
    TlsMuxError, build_server_quic_config, build_server_tls_config,
};

use crate::catalog::{Catalog, Route};
use crate::limits::{
    BODY_TIMEOUT, HANDSHAKE_TIMEOUT, HEADER_TIMEOUT, IpKey, MemoryGuard, OpenFileGuard, PeerGuard,
    QuicDecision, RejectionReason, RouterJobSlot, SharedLimits, SocketAcquire, UPSTREAM_TIMEOUT,
    UpstreamSlot,
};
use crate::router::{LeaseHandle, RouteMatch, Router, RouterJob, RouterStart};
use crate::startup::{ServerSizing, Site};
use crate::static_files::{DiskRequest, STATIC_CHUNK_SIZE, StaticDir, StaticReader};
use crate::stream::StreamFeed;
use crate::upstream::{
    BodyStep, ForwardedHead, PAST_BODY_TEXT, ResponseReader, UpstreamAddress, Upstreams,
    encode_request,
};

pub(crate) const RESPONSE_CHUNK_SIZE: usize = 64 * 1024;
const TCP_WRITE_BUDGET: usize = 256 * 1024;
const MAX_ENDPOINT_REPLIES: usize = 512;
const TIMER_FLOOR: Duration = Duration::from_millis(1);
const FLIGHT1_REQUEST_SIZE: usize = size_of::<Flight1RequestHeader>();
const REQUEST_SIZE: usize = size_of::<RequestHeader>();
const RESPONSE_SIZE: usize = size_of::<ResponseHeader>();
/// The allocation of `Bytes::from_owner` and the slot that `quinn-proto` or `TcpMux` keeps for each tracked chunk.
const TRACKED_CHUNK_OVERHEAD: usize = 128;
const GATE_COUNT: usize = 4;
const FIRST_DIAL_RETRY_DELAY: Duration = Duration::from_millis(10);
const MAX_DIAL_RETRY_DELAY: Duration = Duration::from_millis(250);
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

/// An upstream socket of one I/O thread, numbered by a counter that does not reuse a value.
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct UpstreamId(pub(crate) usize);

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum UpstreamState {
    Open,
    Blocked,
    /// The write failed, and the loop reads the socket once more for a response the upstream already sent.
    ReadOnce,
    Closed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum UpstreamReady {
    /// The id has a conn, and the loop reads its socket or gives it one. That socket is an idle socket of `address`
    /// while `may_reuse` holds, and a dial otherwise.
    Open {
        id: UpstreamId,
        address: UpstreamAddress,
        may_reuse: bool,
    },
    /// The conn ended with its socket in step, which may idle for the next request to `address`.
    Idle {
        id: UpstreamId,
        address: UpstreamAddress,
    },
    Close(UpstreamId),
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
    pub(crate) upstreams  : Arc<Upstreams>,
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
            upstreams: site.upstreams.clone(),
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
                upstreams: configs.upstreams.clone(),
            },
            tcp_config: configs.tcp.clone(),
            jobs: JobQueues {
                shared: configs.shared.clone(),
                worker,
                pending: VecDeque::new(),
                paused: Default::default(),
                upstreams: UpstreamTable::default(),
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
                peer.refill_responses(id, &mut self.jobs, &mut parts, now);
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
                            || !peer.refill_responses(id, &mut self.jobs, &mut parts, now)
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

    /// A handle dropped after the last drain of a turn, as by a QUIC close inside `flush_links`, asks for a turn too.
    pub(crate) fn has_ready_upstreams(&self) -> bool {
        !self.jobs.upstreams.ready.is_empty()
            || !self.jobs.upstreams.idle.is_empty()
            || self.jobs.upstreams.has_dropped()
    }

    /// The sockets that may idle come first, so a request opened in the same turn takes the socket that the request
    /// before it left.
    pub(crate) fn poll_ready_upstream(&mut self, now: Instant) -> Option<UpstreamReady> {
        self.jobs.upstreams.drain_dropped(now);
        let table = &mut self.jobs.upstreams;
        if let Some(idle) = table.idle.pop_front() {
            let address = self.backends.upstreams.address(idle.upstream).clone();
            return Some(UpstreamReady::Idle {
                id: idle.id,
                address,
            });
        }
        let id = table.ready.pop_front()?;
        Some(match table.conns.get(&id) {
            Some(conn) => UpstreamReady::Open {
                id,
                address: self.backends.upstreams.address(conn.upstream).clone(),
                may_reuse: conn.may_reuse(),
            },
            None => UpstreamReady::Close(id),
        })
    }

    pub(crate) fn handle_upstream_connected(
        &mut self,
        id: UpstreamId,
        is_reused: bool,
        now: Instant,
    ) {
        self.jobs.upstreams.drain_dropped(now);
        if let Some(conn) = self.jobs.upstreams.conns.get_mut(&id) {
            conn.dial_state = DialState::Connected { is_reused };
            conn.restart_clock(now);
            self.jobs.upstreams.sync_deadline(id);
        }
    }

    /// Ends `id` on a failed dial or a failed read, or moves a request on a reused socket to a fresh dial. A
    /// `WouldBlock` on a pending dial is the full backlog of a `unix:` socket, which dials again after a delay that
    /// doubles. On a connected socket it comes from the read after a failed write, and it ends the socket only while
    /// zero response bytes arrived.
    pub(crate) fn handle_upstream_failed(
        &mut self,
        id: UpstreamId,
        error: &io::Error,
        now: Instant,
    ) {
        self.jobs.upstreams.drain_dropped(now);
        let Some(conn) = self.jobs.upstreams.conns.get_mut(&id) else {
            return;
        };
        if error.kind() == ErrorKind::WouldBlock
            && let DialState::Pending { end, retry_delay } = &mut conn.dial_state
            && now < *end
        {
            conn.deadline = Some((now + *retry_delay).min(*end));
            *retry_delay = (*retry_delay * 2).min(MAX_DIAL_RETRY_DELAY);
            self.jobs.upstreams.sync_deadline(id);
            return;
        }
        let text = if error.kind() == ErrorKind::WouldBlock {
            if conn.response.has_bytes() {
                return;
            }
            conn.write_error
                .clone()
                .unwrap_or_else(|| error.to_string())
        } else {
            error.to_string()
        };
        if conn.may_retry() {
            self.retry_upstream(id, now);
        } else {
            self.fail_upstream(id, TRANSPORT_ERR_UPSTREAM_UNAVAILABLE, text, now);
        }
        self.resume_memory_paused(now);
    }

    /// The head reads without a gate, since it frees the request that the gate counts. After the head a socket parks
    /// where its read is refused, on its client or at `Gate::Read`, and returns where the refusal clears.
    pub(crate) fn poll_upstream_read(&mut self, id: UpstreamId, now: Instant) -> usize {
        self.jobs.upstreams.drain_dropped(now);
        let Some(conn) = self.jobs.upstreams.conns.get(&id) else {
            return 0;
        };
        if !conn.is_connected() {
            return 0;
        }
        if !conn.response.has_head() {
            return conn.response.read_len();
        }
        let target = conn.target;
        let park = self.find_client_park(target);
        let Some(conn) = self.jobs.upstreams.conns.get_mut(&id) else {
            return 0;
        };
        match park {
            Some(park) => {
                conn.park = Some(park);
                conn.restart_clock(now);
                self.jobs.upstreams.sync_deadline(id);
                0
            }
            None => conn.response.read_len(),
        }
    }

    /// Takes the bytes that a read of at most `poll_upstream_read` returned, and syncs the memory of the peer before it
    /// returns, so the next socket of the same turn reads a counter that holds the chunk.
    pub(crate) fn handle_upstream_bytes(&mut self, id: UpstreamId, bytes: &[u8], now: Instant) {
        self.jobs.upstreams.drain_dropped(now);
        let Some(conn) = self.jobs.upstreams.conns.get_mut(&id) else {
            return;
        };
        conn.restart_clock(now);
        let target = conn.target;
        if !conn.response.has_head() {
            if !conn.response.has_bytes()
                && conn
                    .request
                    .as_ref()
                    .is_some_and(|request| request.find_unsent().is_some())
            {
                conn.is_answered_mid_request = true;
            }
            let header = conn.response.take_head(bytes);
            conn.free_written_request();
            self.jobs.upstreams.sync_deadline(id);
            match header {
                None => {}
                Some(Err(error)) => self.fail_upstream(
                    id,
                    TRANSPORT_ERR_PROTOCOL_ERROR,
                    format!("a response head that fails its check ({error:?})"),
                    now,
                ),
                Some(Ok(header)) => self.answer_upstream_head(id, &header, now),
            }
        } else {
            let step = conn.response.take_body(bytes.len());
            self.jobs.upstreams.sync_deadline(id);
            match step {
                BodyStep::Chunk { len, is_end } => {
                    self.deliver_upstream(target, &bytes[..len], is_end);
                    if is_end {
                        self.end_upstream(id, UpstreamEnd::Exact, now);
                    } else {
                        self.flush_client(target, now, None);
                    }
                }
                BodyStep::PastEnd { len } => {
                    self.deliver_upstream(target, &bytes[..len], true);
                    self.record_upstream_failure(id, PAST_BODY_TEXT, now);
                    self.end_upstream(id, UpstreamEnd::Done, now);
                }
                BodyStep::PastCap => {
                    self.record_upstream_failure(id, "a response body past 16 MiB", now);
                    self.end_upstream(id, UpstreamEnd::Cancelled, now);
                }
            }
        }
        self.resume_memory_paused(now);
    }

    pub(crate) fn handle_upstream_eof(&mut self, id: UpstreamId, now: Instant) {
        self.jobs.upstreams.drain_dropped(now);
        let Some(conn) = self.jobs.upstreams.conns.get(&id) else {
            return;
        };
        if !conn.response.has_head() {
            if conn.may_retry() {
                self.retry_upstream(id, now);
            } else {
                let text = "an EOF before the response head".to_owned();
                self.fail_upstream(id, TRANSPORT_ERR_UPSTREAM_UNAVAILABLE, text, now);
            }
        } else if conn.response.ends_on_eof() {
            let target = conn.target;
            self.deliver_upstream(target, &[], true);
            self.end_upstream(id, UpstreamEnd::Done, now);
        } else {
            let text = "an EOF before the end of the response body".to_owned();
            self.fail_upstream(id, TRANSPORT_ERR_UPSTREAM_UNAVAILABLE, text, now);
        }
        self.resume_memory_paused(now);
    }

    pub(crate) fn poll_upstream_bytes(
        &mut self,
        id: UpstreamId,
        socket: &mut dyn Write,
        now: Instant,
    ) -> UpstreamState {
        self.jobs.upstreams.drain_dropped(now);
        let Some(conn) = self.jobs.upstreams.conns.get_mut(&id) else {
            return UpstreamState::Closed;
        };
        if !conn.is_connected() {
            return UpstreamState::Blocked;
        }
        let Some(request) = &mut conn.request else {
            return UpstreamState::Open;
        };
        let mut has_written = false;
        let written = loop {
            let Some(unsent) = request.find_unsent() else {
                break Ok(UpstreamState::Open);
            };
            match socket.write(unsent) {
                Ok(0) => break Err(io::Error::from(ErrorKind::WriteZero)),
                Ok(len) => {
                    request.sent += len;
                    has_written = true;
                }
                Err(error) if error.kind() == ErrorKind::WouldBlock => {
                    break Ok(UpstreamState::Blocked);
                }
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(error) => break Err(error),
            }
        };
        if has_written && conn.phase == ConnPhase::Unsent {
            conn.phase = ConnPhase::Sent;
        }
        let state = match written {
            Ok(state) => {
                conn.free_written_request();
                state
            }
            Err(error) => {
                conn.write_error = Some(error.to_string());
                if !conn.may_retry() {
                    conn.request = None;
                }
                UpstreamState::ReadOnce
            }
        };
        if has_written || conn.request.is_none() {
            conn.restart_clock(now);
        }
        self.jobs.upstreams.sync_deadline(id);
        self.resume_memory_paused(now);
        state
    }

    pub(crate) fn poll_timeout(&self) -> Option<Instant> {
        let peers = self.timers.first().map(|&(at, _)| at);
        let upstreams = self.jobs.upstreams.deadlines.first().map(|&(at, _)| at);
        peers.into_iter().chain(upstreams).min()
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
                            for stream_id in answer_gate_timeouts(&mut peer.exchanges, now) {
                                peer.write_stream(handle, stream_id, &mut self.jobs, now, false);
                            }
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
                    let has_answers = !answer_gate_timeouts(&mut peer.exchanges, now).is_empty();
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
                        if has_answers {
                            self.enqueue_tcp(id);
                        }
                        self.sync_tcp_timer(id);
                    }
                }
            }
        }
        while let Some(&(at, id)) = self.jobs.upstreams.deadlines.first() {
            if at > now {
                break;
            }
            self.jobs.upstreams.deadlines.pop_first();
            if let Some(conn) = self.jobs.upstreams.conns.get_mut(&id) {
                conn.armed_deadline = None;
                self.expire_upstream(id, now);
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
        self.jobs.upstreams.drain_dropped(now);
        self.compact_paused_peers();
        // @INVARIANT The next static chunk reads the rule of the gates, since a read on the whole counter closes a
        // cycle with the waiting opens that hold the counter at the cap while the open files wait for it
        self.resume_gate(Gate::Read, now, floor);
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
        self.resume_gate(Gate::Open, now, floor);
        self.resume_gate(Gate::Start, now, floor);
        self.resume_gate(Gate::Upstream, now, floor);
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
        for gate in Gate::ALL {
            let paused = &mut self.jobs.paused[gate as usize];
            if paused.len() <= peer_cap {
                continue;
            }
            let (quic, tcp) = (&self.quic, &self.tcp);
            paused.retain(|&target| match target {
                PeerTarget::Quic(handle, generation) => quic.get(&handle).is_some_and(|peer| {
                    peer.generation == generation
                        && !peer.connection.is_closed()
                        && peer.gates.is_paused(gate)
                }),
                PeerTarget::Tcp(id) => tcp
                    .get(&id)
                    .is_some_and(|peer| !peer.link.is_closing() && peer.gates.is_paused(gate)),
            });
        }
    }

    fn resume_gate(&mut self, gate: Gate, now: Instant, floor: Option<Instant>) {
        let mut ip_blocked = Vec::new();
        let mut answered = Vec::new();
        while let Some(target) = self.jobs.paused[gate as usize].pop_front() {
            if self.jobs.is_globally_blocked(gate) {
                self.jobs.paused[gate as usize].push_front(target);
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
                    let step = peer.gates.step(
                        gate,
                        &mut peer.exchanges,
                        &peer.guard,
                        &mut self.jobs,
                        peer_ip,
                        |stream_id| ExchangeTarget::Quic {
                            handle,
                            generation,
                            stream_id,
                        },
                        now,
                    );
                    if step != GateStep::Blocked && step != GateStep::Empty {
                        peer.sync_memory();
                    }
                    step
                }
                PeerTarget::Tcp(id) => {
                    let Some(peer) = self.tcp.get_mut(&id) else {
                        continue;
                    };
                    if peer.link.is_closing() {
                        peer.gates.clear();
                        continue;
                    }
                    let step = peer.gates.step(
                        gate,
                        &mut peer.exchanges,
                        &peer.guard,
                        &mut self.jobs,
                        peer.remote_ip,
                        |stream_id| ExchangeTarget::Tcp { id, stream_id },
                        now,
                    );
                    if step != GateStep::Blocked && step != GateStep::Empty {
                        peer.sync_memory();
                    }
                    step
                }
            };
            if let GateStep::Answered(target) = step {
                answered.push(target);
            }
            if step == GateStep::Blocked {
                if self.jobs.is_globally_blocked(gate) {
                    self.jobs.paused[gate as usize].push_front(target);
                    break;
                }
                ip_blocked.push(target);
            }
        }
        self.jobs.paused[gate as usize].extend(ip_blocked);
        for target in answered {
            self.flush_client(target, now, floor);
        }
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

    fn find_client_park(&mut self, target: ExchangeTarget) -> Option<Park> {
        let (exchange, guard, gates) = match target {
            ExchangeTarget::Quic {
                handle,
                generation,
                stream_id,
            } => {
                let Some(peer) = self.quic.get_mut(&handle) else {
                    return Some(Park::Client);
                };
                if peer.generation != generation || peer.connection.is_closed() {
                    return Some(Park::Client);
                }
                let exchange = peer.exchanges.get(&stream_id);
                (exchange, &peer.guard, &mut peer.gates)
            }
            ExchangeTarget::Tcp { id, stream_id } => {
                let Some(peer) = self.tcp.get_mut(&id) else {
                    return Some(Park::Client);
                };
                if peer.link.is_closing()
                    || peer.link.mux().queued_send_len(stream_id) > RESPONSE_SIZE
                {
                    return Some(Park::Client);
                }
                let exchange = peer.exchanges.get(&stream_id);
                (exchange, &peer.guard, &mut peer.gates)
            }
        };
        if exchange.is_none_or(Exchange::holds_response) {
            return Some(Park::Client);
        }
        if !guard.passes_memory_gates() {
            gates.pause(Gate::Read, target.peer(), &mut self.jobs);
            return Some(Park::Gate);
        }
        None
    }

    fn answer_upstream_head(&mut self, id: UpstreamId, header: &ResponseHeader, now: Instant) {
        let Some(conn) = self.jobs.upstreams.conns.get_mut(&id) else {
            return;
        };
        if header.outcome == OUTCOME_RETRY_1RTT && !conn.is_early {
            let text = "OUTCOME_RETRY_1RTT to a request that was not early".to_owned();
            self.fail_upstream(id, TRANSPORT_ERR_PROTOCOL_ERROR, text, now);
            return;
        }
        if conn.phase != ConnPhase::Sent && conn.phase != ConnPhase::Unsent {
            self.end_upstream(id, UpstreamEnd::Done, now);
            return;
        }
        conn.phase = ConnPhase::Answered;
        conn.is_live_stream = conn.op == CallOp::Stream && header.outcome == OUTCOME_OK;
        if conn.is_live_stream {
            conn.response.lift_cap();
        }
        conn.restart_clock(now);
        let target = conn.target;
        let head = Bytes::copy_from_slice(conn.response.head_bytes());
        let is_end = conn.response.is_body_done();
        self.jobs.upstreams.sync_deadline(id);
        if let Some(exchange) = self.find_exchange(target) {
            exchange.response = Some(Response::body_head(head, Bytes::new(), is_end));
        }
        if is_end {
            self.end_upstream(id, UpstreamEnd::Exact, now);
        } else {
            self.flush_client(target, now, None);
        }
    }

    fn deliver_upstream(&mut self, target: ExchangeTarget, chunk: &[u8], is_fin: bool) {
        if let Some(exchange) = self.find_exchange(target)
            && !exchange.is_send_done
        {
            debug_assert!(
                exchange.response.is_none(),
                "a read past a chunk the exchange holds"
            );
            exchange.response = Some(Response::body_chunk(Bytes::copy_from_slice(chunk), is_fin));
        }
    }

    fn find_exchange(&mut self, target: ExchangeTarget) -> Option<&mut Exchange> {
        match target {
            ExchangeTarget::Quic {
                handle,
                generation,
                stream_id,
            } => self
                .quic
                .get_mut(&handle)
                .filter(|peer| peer.generation == generation && !peer.connection.is_closed())?
                .exchanges
                .get_mut(&stream_id),
            ExchangeTarget::Tcp { id, stream_id } => self
                .tcp
                .get_mut(&id)
                .filter(|peer| !peer.link.is_closing())?
                .exchanges
                .get_mut(&stream_id),
        }
    }

    fn expire_upstream(&mut self, id: UpstreamId, now: Instant) {
        let Some(conn) = self.jobs.upstreams.conns.get(&id) else {
            return;
        };
        let (code, text) = match conn.dial_state {
            DialState::Pending { end, .. } if now < end => {
                self.jobs.upstreams.redial(id, end);
                return;
            }
            DialState::Pending { .. } => (
                TRANSPORT_ERR_UPSTREAM_UNAVAILABLE,
                format!(
                    "a dial without a connection in {}s",
                    HANDSHAKE_TIMEOUT.as_secs()
                ),
            ),
            DialState::Connected { .. } if conn.is_frozen() => (
                TRANSPORT_ERR_TIMEOUT,
                format!(
                    "a response head later than {}s after its client cancelled",
                    UPSTREAM_TIMEOUT.as_secs()
                ),
            ),
            DialState::Connected { .. } => (
                TRANSPORT_ERR_TIMEOUT,
                format!("{}s without progress", UPSTREAM_TIMEOUT.as_secs()),
            ),
        };
        self.fail_upstream(id, code, text, now);
    }

    fn record_upstream_failure(&self, id: UpstreamId, text: &str, now: Instant) {
        if let Some(conn) = self.jobs.upstreams.conns.get(&id) {
            let address = self.backends.upstreams.address(conn.upstream).to_string();
            self.jobs
                .shared
                .record_upstream_failure(address, text.to_owned(), now);
        }
    }

    fn fail_upstream(&mut self, id: UpstreamId, code: u32, text: String, now: Instant) {
        let Some(conn) = self.jobs.upstreams.conns.get(&id) else {
            return;
        };
        let end = if conn.phase == ConnPhase::Answered {
            UpstreamEnd::Cancelled
        } else {
            UpstreamEnd::Error(code)
        };
        self.record_upstream_failure(id, &text, now);
        self.end_upstream(id, end, now);
    }

    /// Moves a request whose reused socket failed before a response byte to a fresh id that dials, with its slot and its
    /// request. The loop closes the dead socket under the old id, and the drop of the old handle finds an id without
    /// a conn.
    fn retry_upstream(&mut self, id: UpstreamId, now: Instant) {
        let Some(mut conn) = self.jobs.upstreams.close(id, false) else {
            return;
        };
        conn.retry(now);
        let target = conn.target;
        let handle = self.jobs.upstreams.insert(conn);
        if let Some(exchange) = self.find_exchange(target)
            && matches!(&exchange.body_flow, BodyFlow::Upstream(old) if old.id == id)
        {
            exchange.body_flow = BodyFlow::Upstream(handle);
        }
    }

    fn end_upstream(&mut self, id: UpstreamId, end: UpstreamEnd, now: Instant) {
        let may_idle = end == UpstreamEnd::Exact
            && self
                .jobs
                .upstreams
                .conns
                .get(&id)
                .is_some_and(UpstreamConn::is_read_in_step);
        let Some(conn) = self.jobs.upstreams.close(id, may_idle) else {
            return;
        };
        let reset = match (conn.phase, end) {
            (ConnPhase::Orphaned, _) => return,
            (ConnPhase::Stopped(code), _) => Some(code),
            (_, UpstreamEnd::Cancelled) => Some(VarInt::from_u32(ERR_CANCELLED)),
            _ => None,
        };
        let target = conn.target;
        let Some(exchange) = self.find_exchange(target) else {
            return;
        };
        if matches!(&exchange.body_flow, BodyFlow::Upstream(handle) if handle.id == id) {
            exchange.body_flow = BodyFlow::None;
        }
        match (reset, end) {
            (Some(_), _) => exchange.end_send(),
            (None, UpstreamEnd::Error(code)) if !exchange.is_send_done => {
                exchange.response = Some(Response::gateway_error(code));
            }
            _ => {}
        }
        match target {
            ExchangeTarget::Quic {
                handle, stream_id, ..
            } => {
                if let Some(peer) = self.quic.get_mut(&handle) {
                    if let Some(code) = reset {
                        let _ = peer.connection.send_stream(stream_id).reset(code);
                        forget_if_done(&mut peer.exchanges, stream_id);
                    } else {
                        peer.write_stream(handle, stream_id, &mut self.jobs, now, false);
                    }
                }
                self.drive_quic(handle, now, None);
            }
            ExchangeTarget::Tcp { id, stream_id } => {
                if let Some(peer) = self.tcp.get_mut(&id) {
                    if let Some(code) = reset {
                        peer.link
                            .mux_mut()
                            .reset_send(stream_id, code.into_inner() as u32);
                        forget_if_done(&mut peer.exchanges, stream_id);
                    }
                    peer.sync_memory();
                }
                self.enqueue_tcp(id);
            }
        }
    }

    fn flush_client(&mut self, target: ExchangeTarget, now: Instant, floor: Option<Instant>) {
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
                self.drive_quic(handle, now, floor);
            }
            ExchangeTarget::Tcp { id, .. } => {
                if let Some(peer) = self.tcp.get_mut(&id) {
                    peer.sync_memory();
                }
                self.enqueue_tcp(id);
            }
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
            is_open
                .then(|| find_gate_deadline(&peer.exchanges))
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
                    find_gate_deadline(&peer.exchanges),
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
    shared    : Arc<SharedLimits>,
    worker    : usize,
    pending   : VecDeque<Job>,
    paused    : [VecDeque<PeerTarget>; GATE_COUNT],
    upstreams : UpstreamTable,
}

impl JobQueues {
    fn record_rejection(&self, reason: RejectionReason, now: Instant) {
        self.shared.record_rejection(self.worker, reason, now);
    }

    fn is_globally_blocked(&self, gate: Gate) -> bool {
        match gate {
            Gate::Read => !self.shared.passes_memory_gates(None),
            Gate::Open => self.shared.is_globally_open_blocked(),
            Gate::Start => self.shared.is_globally_start_blocked(),
            Gate::Upstream => self.shared.is_globally_upstream_blocked(),
        }
    }
}

struct Backends {
    catalog: Arc<Catalog>,
    router: Arc<Router>,
    upstreams: Arc<Upstreams>,
}

#[derive(Default)]
#[rustfmt::skip]
struct UpstreamTable {
    conns     : HashMap<UpstreamId, UpstreamConn>,
    next_id   : usize,
    ready     : VecDeque<UpstreamId>,
    idle      : VecDeque<IdleReturn>,
    deadlines : BTreeSet<(Instant, UpstreamId)>,
    dropped   : Arc<Mutex<Vec<UpstreamId>>>,
}

impl UpstreamTable {
    fn open(
        &mut self,
        start: UpstreamStart,
        target: ExchangeTarget,
        slot: UpstreamSlot,
        now: Instant,
    ) -> UpstreamHandle {
        let UpstreamStart {
            call,
            body,
            mut guard,
        } = start;
        guard.pass_gate();
        self.insert(UpstreamConn {
            upstream: call.upstream,
            target,
            op: call.op,
            request: Some(ForwardedRequest {
                head: call.head,
                body,
                sent: 0,
                _guard: guard,
            }),
            response: ResponseReader::new(),
            phase: ConnPhase::Unsent,
            park: None,
            deadline: Some(now + HANDSHAKE_TIMEOUT),
            armed_deadline: None,
            write_error: None,
            dial_state: DialState::Pending {
                end: now + HANDSHAKE_TIMEOUT,
                retry_delay: FIRST_DIAL_RETRY_DELAY,
            },
            is_early: call.is_early,
            is_live_stream: false,
            is_retry: false,
            is_answered_mid_request: false,
            _slot: slot,
        })
    }

    fn insert(&mut self, conn: UpstreamConn) -> UpstreamHandle {
        let id = UpstreamId(self.next_id);
        self.next_id += 1;
        self.conns.insert(id, conn);
        self.sync_deadline(id);
        self.ready.push_back(id);
        UpstreamHandle {
            id,
            dropped: self.dropped.clone(),
        }
    }

    fn drain_dropped(&mut self, now: Instant) {
        let ids = {
            let mut dropped = self.dropped.lock().expect("upstream reports poisoned");
            if dropped.is_empty() {
                return;
            }
            mem::take(&mut *dropped)
        };
        for id in ids {
            let Some(conn) = self.conns.get_mut(&id) else {
                continue;
            };
            if matches!(conn.phase, ConnPhase::Sent | ConnPhase::Stopped(_)) {
                conn.phase = ConnPhase::Orphaned;
                conn.freeze(now);
                self.sync_deadline(id);
            } else {
                let may_idle = conn.phase == ConnPhase::Unsent
                    && conn.is_connected()
                    && !conn.response.has_bytes()
                    && conn.write_error.is_none();
                self.close(id, may_idle);
            }
        }
    }

    fn has_dropped(&self) -> bool {
        !self
            .dropped
            .lock()
            .expect("upstream reports poisoned")
            .is_empty()
    }

    fn defer_stop(&mut self, id: UpstreamId, code: VarInt, now: Instant) -> bool {
        let Some(conn) = self.conns.get_mut(&id) else {
            return false;
        };
        if conn.phase != ConnPhase::Sent {
            return false;
        }
        conn.phase = ConnPhase::Stopped(code);
        conn.freeze(now);
        self.sync_deadline(id);
        true
    }

    fn is_parked_at_gate(&self, id: UpstreamId) -> bool {
        self.conns
            .get(&id)
            .is_some_and(|conn| conn.park == Some(Park::Gate))
    }

    fn resume_from_client(&mut self, id: UpstreamId, now: Instant) {
        self.resume(id, Park::Client, now);
    }

    fn resume_from_gate(&mut self, id: UpstreamId, now: Instant) {
        self.resume(id, Park::Gate, now);
    }

    fn resume(&mut self, id: UpstreamId, park: Park, now: Instant) {
        let Some(conn) = self.conns.get_mut(&id) else {
            return;
        };
        if conn.park != Some(park) {
            return;
        }
        conn.park = None;
        conn.restart_clock(now);
        self.sync_deadline(id);
        self.ready.push_back(id);
    }

    fn redial(&mut self, id: UpstreamId, end: Instant) {
        if let Some(conn) = self.conns.get_mut(&id) {
            conn.deadline = Some(end);
            self.sync_deadline(id);
            self.ready.push_back(id);
        }
    }

    fn close(&mut self, id: UpstreamId, may_idle: bool) -> Option<UpstreamConn> {
        let conn = self.conns.remove(&id)?;
        if let Some(at) = conn.armed_deadline {
            self.deadlines.remove(&(at, id));
        }
        if may_idle {
            self.idle.push_back(IdleReturn {
                id,
                upstream: conn.upstream,
            });
        } else {
            self.ready.push_back(id);
        }
        Some(conn)
    }

    fn sync_deadline(&mut self, id: UpstreamId) {
        let Some(conn) = self.conns.get_mut(&id) else {
            return;
        };
        if conn.armed_deadline == conn.deadline {
            return;
        }
        if let Some(old) = conn.armed_deadline {
            self.deadlines.remove(&(old, id));
        }
        if let Some(at) = conn.deadline {
            self.deadlines.insert((at, id));
        }
        conn.armed_deadline = conn.deadline;
    }
}

#[rustfmt::skip]
struct UpstreamConn {
    upstream                : usize,
    target                  : ExchangeTarget,
    op                      : CallOp,
    request                 : Option<ForwardedRequest>,
    response                : ResponseReader,
    phase                   : ConnPhase,
    park                    : Option<Park>,
    deadline                : Option<Instant>,
    armed_deadline          : Option<Instant>,
    write_error             : Option<String>,
    dial_state              : DialState,
    is_early                : bool,
    is_live_stream          : bool,
    is_retry                : bool,
    is_answered_mid_request : bool,
    _slot                   : UpstreamSlot,
}

impl UpstreamConn {
    fn is_connected(&self) -> bool {
        matches!(self.dial_state, DialState::Connected { .. })
    }

    /// Only a `QUERY` takes a reused socket, since the FIN of an upstream that closes after its response can reach the
    /// socket after the 1-byte read, and only a `QUERY` goes once more. A retry dials.
    fn may_reuse(&self) -> bool {
        self.op == CallOp::Query && !self.is_retry
    }

    /// A request on a reused socket goes once more over a fresh dial while zero response bytes arrived and its client
    /// neither stopped it nor left.
    fn may_retry(&self) -> bool {
        self.dial_state == (DialState::Connected { is_reused: true })
            && !self.response.has_bytes()
            && matches!(self.phase, ConnPhase::Unsent | ConnPhase::Sent)
            && self.request.is_some()
    }

    /// A unary response read to its exact end leaves the socket in step when it started after the last request byte,
    /// since an upstream that answers early may leave the rest of the body unread.
    fn is_read_in_step(&self) -> bool {
        self.op != CallOp::Stream && !self.is_answered_mid_request && self.write_error.is_none()
    }

    fn is_frozen(&self) -> bool {
        matches!(self.phase, ConnPhase::Stopped(_) | ConnPhase::Orphaned)
    }

    fn restart_clock(&mut self, now: Instant) {
        if self.is_frozen() || !self.is_connected() {
            return;
        }
        let is_waiting = self.phase == ConnPhase::Answered
            && self.request.is_none()
            && (self.park.is_some() || self.is_live_stream);
        self.deadline = (!is_waiting).then_some(now + UPSTREAM_TIMEOUT);
    }

    fn freeze(&mut self, now: Instant) {
        let cap = now + UPSTREAM_TIMEOUT;
        self.deadline = Some(self.deadline.map_or(cap, |due| due.min(cap)));
    }

    fn retry(&mut self, now: Instant) {
        self.dial_state = DialState::Pending {
            end: now + HANDSHAKE_TIMEOUT,
            retry_delay: FIRST_DIAL_RETRY_DELAY,
        };
        self.phase = ConnPhase::Unsent;
        self.deadline = Some(now + HANDSHAKE_TIMEOUT);
        self.armed_deadline = None;
        self.write_error = None;
        self.is_retry = true;
        if let Some(request) = &mut self.request {
            request.sent = 0;
        }
    }

    /// Drops the request with its memory once a response byte arrived after its write finished or failed.
    fn free_written_request(&mut self) {
        let is_written = self.write_error.is_some()
            || self
                .request
                .as_ref()
                .is_some_and(|request| request.find_unsent().is_none());
        if self.response.has_bytes() && is_written {
            self.request = None;
        }
    }
}

struct ForwardedRequest {
    head: Bytes,
    body: Bytes,
    sent: usize,
    _guard: MemoryGuard,
}

impl ForwardedRequest {
    fn find_unsent(&self) -> Option<&[u8]> {
        let head_len = self.head.len();
        if self.sent < head_len {
            Some(&self.head[self.sent..])
        } else if self.sent < head_len + self.body.len() {
            Some(&self.body[self.sent - head_len..])
        } else {
            None
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum ConnPhase {
    Unsent,
    Sent,
    Stopped(VarInt),
    Orphaned,
    Answered,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum DialState {
    Pending { end: Instant, retry_delay: Duration },
    Connected { is_reused: bool },
}

struct IdleReturn {
    id: UpstreamId,
    upstream: usize,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Park {
    Client,
    Gate,
}

/// `Exact` is a body read to its hint, which may leave the socket in step for the next request.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum UpstreamEnd {
    Exact,
    Done,
    Error(u32),
    Cancelled,
}

/// The hold of an exchange on its upstream socket. Its drop reports the id to the table, whichever code drops the
/// flow, so a socket does not outlive its exchange by a missed path.
struct UpstreamHandle {
    id: UpstreamId,
    dropped: Arc<Mutex<Vec<UpstreamId>>>,
}

impl Drop for UpstreamHandle {
    fn drop(&mut self) {
        self.dropped
            .lock()
            .expect("upstream reports poisoned")
            .push(self.id);
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Gate {
    Read,
    Open,
    Start,
    Upstream,
}

impl Gate {
    const ALL: [Self; GATE_COUNT] = [Self::Read, Self::Open, Self::Start, Self::Upstream];
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum GateStep {
    Dispatched,
    Answered(ExchangeTarget),
    Blocked,
    Empty,
}

enum GatePass {
    Read,
    File(OpenFileGuard),
    Job(RouterJobSlot),
    Socket(UpstreamSlot),
    StreamShareFull,
}

#[derive(Default)]
struct PeerGates {
    is_paused: [bool; GATE_COUNT],
}

impl PeerGates {
    fn clear(&mut self) {
        self.is_paused = [false; GATE_COUNT];
    }

    fn is_paused(&self, gate: Gate) -> bool {
        self.is_paused[gate as usize]
    }

    fn pause(&mut self, gate: Gate, peer: PeerTarget, jobs: &mut JobQueues) {
        if !self.is_paused[gate as usize] {
            self.is_paused[gate as usize] = true;
            jobs.paused[gate as usize].push_back(peer);
        }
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
            self.pause(Gate::Start, target.peer(), jobs);
        }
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
            self.pause(Gate::Open, target.peer(), jobs);
        }
    }

    fn start_upstream<S: Copy + Eq + Hash>(
        &mut self,
        exchanges: &mut HashMap<S, Exchange>,
        guard: &PeerGuard,
        target: ExchangeTarget,
        stream_id: S,
        start: Box<UpstreamStart>,
        jobs: &mut JobQueues,
        now: Instant,
    ) -> bool {
        let Some(exchange) = exchanges.get_mut(&stream_id) else {
            return false;
        };
        let is_stream = start.call.op == CallOp::Stream;
        match jobs
            .shared
            .try_acquire_upstream_socket(guard.ip_counters(), is_stream)
        {
            SocketAcquire::Acquired(slot) => {
                exchange.body_flow =
                    BodyFlow::Upstream(jobs.upstreams.open(*start, target, slot, now));
                false
            }
            SocketAcquire::Blocked => {
                exchange.body_flow = BodyFlow::PausedUpstream(start);
                exchange.gate_deadline = Some(now + UPSTREAM_TIMEOUT);
                self.pause(Gate::Upstream, target.peer(), jobs);
                false
            }
            SocketAcquire::StreamShareFull => {
                jobs.shared.record_refused_stream(now);
                exchange.answer_gate(TRANSPORT_ERR_BUSY);
                true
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
            self.pause(Gate::Read, target.peer(), jobs);
        }
    }

    fn step<S: Copy + Eq + Hash>(
        &mut self,
        gate: Gate,
        exchanges: &mut HashMap<S, Exchange>,
        guard: &PeerGuard,
        jobs: &mut JobQueues,
        peer_ip: IpAddr,
        make_target: impl FnOnce(S) -> ExchangeTarget,
        now: Instant,
    ) -> GateStep {
        let mut candidate = None;
        let mut has_more = false;
        for (&stream_id, exchange) in exchanges.iter() {
            if exchange.waits_at(gate, &jobs.upstreams) {
                if candidate.is_none() {
                    candidate = Some(stream_id);
                } else {
                    has_more = true;
                    break;
                }
            }
        }
        let Some(stream_id) = candidate else {
            self.is_paused[gate as usize] = false;
            return GateStep::Empty;
        };
        let pass = match gate {
            Gate::Read => guard.passes_memory_gates().then_some(GatePass::Read),
            Gate::Open => jobs
                .shared
                .try_acquire_file(guard.ip_counters())
                .map(GatePass::File),
            Gate::Start => jobs
                .shared
                .try_acquire_router_job(guard.ip_counters())
                .map(GatePass::Job),
            Gate::Upstream => {
                let is_stream = exchanges
                    .get(&stream_id)
                    .is_some_and(Exchange::is_upstream_stream);
                match jobs
                    .shared
                    .try_acquire_upstream_socket(guard.ip_counters(), is_stream)
                {
                    SocketAcquire::Acquired(slot) => Some(GatePass::Socket(slot)),
                    SocketAcquire::Blocked => None,
                    SocketAcquire::StreamShareFull => Some(GatePass::StreamShareFull),
                }
            }
        };
        let Some(pass) = pass else {
            return GateStep::Blocked;
        };
        let target = make_target(stream_id);
        let is_answered = matches!(pass, GatePass::StreamShareFull);
        if let Some(exchange) = exchanges.get_mut(&stream_id) {
            exchange.pass_gate(pass, target, peer_ip, jobs, now);
        }
        if has_more {
            jobs.paused[gate as usize].push_back(target.peer());
        } else {
            self.is_paused[gate as usize] = false;
        }
        if is_answered {
            GateStep::Answered(target)
        } else {
            GateStep::Dispatched
        }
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

    /// A closed connection keeps the unacked chunks of its send buffers until `Drained`, so they stay counted through
    /// `tracked_send` after `clear_state` emptied the exchanges.
    fn sync_memory(&mut self) {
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
                    if exchange.defer_stop(error_code, &mut jobs.upstreams, now) {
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
                // A `HEADERS` after the `STOP` in the same packet finds the socket slot of a stopped stream free
                jobs.upstreams.drain_dropped(now);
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
        let peer_ip = self.connection.remote_address().ip();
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
                    match exchange.take(&chunk.bytes, false, backends, &self.guard, peer_ip, now) {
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
                Some(Start::Upstream(start)) => {
                    let is_answered = self.gates.start_upstream(
                        &mut self.exchanges,
                        &self.guard,
                        target,
                        id,
                        start,
                        jobs,
                        now,
                    );
                    if is_answered {
                        self.write_stream(handle, id, jobs, now, false);
                    }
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
                    response.track_whole_body(&self.tracked_send);
                    let len = response.body.len().min(RESPONSE_CHUNK_SIZE);
                    if len > 0 {
                        let chunk = response.body.split_to(len);
                        let mem_counter = response.needs_count.then_some(&self.tracked_send);
                        exchange.outgoing[1] =
                            track_bytes(chunk, mem_counter, Some(&exchange.unacked_chunks));
                        exchange.last_unacked_chunks += 1;
                    }
                }
                if exchange.outgoing[0].is_empty() && exchange.outgoing[1].is_empty() {
                    let Some(response) = exchange.response.take() else {
                        exchange.resume_upstream(&mut jobs.upstreams, now);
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
                    if exchange.defer_stop(VarInt::from_u32(code), &mut jobs.upstreams, now) {
                        return Ok(());
                    }
                    if exchange.is_uploading() && !exchange.is_recv_done {
                        self.link.mux_mut().stop_recv(stream_id, ERR_BODY_IGNORED);
                        exchange.is_recv_done = true;
                    }
                    exchange.end_send();
                }
                self.link.mux_mut().reset_send(stream_id, code);
                jobs.upstreams.drain_dropped(now);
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
        let taken = exchange.take(bytes, true, backends, &self.guard, self.remote_ip, now)?;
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
            Some(Start::Upstream(start)) => {
                self.gates.start_upstream(
                    &mut self.exchanges,
                    &self.guard,
                    target,
                    stream_id,
                    start,
                    jobs,
                    now,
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
        now: Instant,
    ) -> bool {
        let mux = self.link.mux_mut();
        let mut has_queued = false;
        let mut ready_streams = Vec::new();
        for (&stream_id, exchange) in &mut self.exchanges {
            loop {
                // A stream chunk leaves the queue once the mux holds at most the head of the stream, so a stream without
                // credit keeps its pushes in its queue, and the drain of the mux runs this refill again. An upstream
                // read resumes under the same guard.
                if mux.queued_send_len(stream_id) <= RESPONSE_SIZE {
                    if let Some(mut part) = exchange.take_stream_chunk() {
                        self.guard.absorb(&mut part);
                        parts.push(part);
                    } else if exchange.response.is_none() {
                        exchange.resume_upstream(&mut jobs.upstreams, now);
                    }
                }
                let Some(response) = &mut exchange.response else {
                    break;
                };
                if !response.head.is_empty() {
                    mux.send_headers(stream_id, mem::take(&mut response.head).to_vec());
                    has_queued = true;
                }
                while mux.queued_send_len(stream_id) < RESPONSE_CHUNK_SIZE {
                    response.track_whole_body(&self.tracked_send);
                    let len = response.body.len().min(RESPONSE_CHUNK_SIZE);
                    let chunk = response.body.split_to(len);
                    let send_fin = response.body.is_empty() && response.is_fin;
                    if !chunk.is_empty() || send_fin {
                        let tracked = if response.needs_count {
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
    PausedUpstream(Box<UpstreamStart>),
    Upstream(UpstreamHandle),
    PausedOpen(RequestHead),
    InFlight(Option<VarInt>),
    Idle(StaticReader),
    PausedRead(StaticReader),
    Streaming(StreamFeed),
}

struct Upload {
    destination: Destination,
    body: Vec<u8>,
    body_len: usize,
    guard: MemoryGuard,
}

#[rustfmt::skip]
struct Exchange {
    request             : Vec<u8>,
    received            : usize,
    expected_len        : Option<usize>,
    header_deadline     : Option<Instant>,
    body_deadline       : Option<Instant>,
    send_deadline       : Option<Instant>,
    gate_deadline       : Option<Instant>,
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
            gate_deadline: None,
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

    fn is_upstream_stream(&self) -> bool {
        matches!(&self.body_flow, BodyFlow::PausedUpstream(start) if start.call.op == CallOp::Stream)
    }

    fn holds_response(&self) -> bool {
        self.response.is_some() || !self.outgoing[0].is_empty() || !self.outgoing[1].is_empty()
    }

    fn waits_at(&self, gate: Gate, upstreams: &UpstreamTable) -> bool {
        match (&self.body_flow, gate) {
            (BodyFlow::PausedRead(_), Gate::Read)
            | (BodyFlow::PausedOpen(_), Gate::Open)
            | (BodyFlow::PausedStart(_), Gate::Start)
            | (BodyFlow::PausedUpstream(_), Gate::Upstream) => true,
            (BodyFlow::Upstream(handle), Gate::Read) => upstreams.is_parked_at_gate(handle.id),
            _ => false,
        }
    }

    fn answer_gate(&mut self, code: u32) {
        self.body_flow = BodyFlow::None;
        self.gate_deadline = None;
        self.response = Some(Response::gateway_error(code));
    }

    fn resume_upstream(&self, upstreams: &mut UpstreamTable, now: Instant) {
        if let BodyFlow::Upstream(handle) = &self.body_flow {
            upstreams.resume_from_client(handle.id, now);
        }
    }

    fn pass_gate(
        &mut self,
        pass: GatePass,
        target: ExchangeTarget,
        peer_ip: IpAddr,
        jobs: &mut JobQueues,
        now: Instant,
    ) {
        match (mem::replace(&mut self.body_flow, BodyFlow::None), pass) {
            (BodyFlow::PausedRead(reader), GatePass::Read) => {
                self.body_flow = BodyFlow::InFlight(None);
                jobs.pending
                    .push_back(Job::Disk(DiskRequest::ReadChunk { target, reader }));
            }
            (BodyFlow::PausedOpen(head), GatePass::File(guard)) => {
                self.body_flow = BodyFlow::InFlight(None);
                jobs.pending.push_back(Job::Disk(DiskRequest::Open {
                    target,
                    head,
                    guard,
                }));
            }
            (BodyFlow::PausedStart(start), GatePass::Job(slot)) => {
                let (job, lease) = start.into_job(target, slot, peer_ip);
                self.body_flow = BodyFlow::InRouter(lease, None);
                jobs.pending.push_back(Job::Router(job));
            }
            (BodyFlow::PausedUpstream(start), GatePass::Socket(slot)) => {
                self.gate_deadline = None;
                self.body_flow = BodyFlow::Upstream(jobs.upstreams.open(*start, target, slot, now));
            }
            (BodyFlow::PausedUpstream(_), GatePass::StreamShareFull) => {
                jobs.shared.record_refused_stream(now);
                self.answer_gate(TRANSPORT_ERR_BUSY);
            }
            (BodyFlow::Upstream(handle), GatePass::Read) => {
                jobs.upstreams.resume_from_gate(handle.id, now);
                self.body_flow = BodyFlow::Upstream(handle);
            }
            (flow, _) => self.body_flow = flow,
        }
    }

    fn defer_stop(&mut self, code: VarInt, upstreams: &mut UpstreamTable, now: Instant) -> bool {
        match &mut self.body_flow {
            BodyFlow::InFlight(stopped) => *stopped = Some(code),
            // A job still queued is cancelled, so its stream slot frees at once
            BodyFlow::InRouter(lease, stopped) if !lease.try_cancel() => *stopped = Some(code),
            // An upstream that saw a request byte holds the slot until its head, so a cancelled request costs it
            // work for one stream slot at a time
            BodyFlow::Upstream(handle) if upstreams.defer_stop(handle.id, code, now) => {}
            _ => return false,
        }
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
        peer_ip: IpAddr,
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
            let destination = match answer(&request.op, backends, peer_ip) {
                Answer::Immediate(response) => {
                    self.response = Some(response);
                    None
                }
                Answer::Static(head) => {
                    taken.start = Some(Start::Static(head));
                    None
                }
                Answer::Router(head, route) => Some(Destination::Router(head, route)),
                // A refused stream answers before its body uploads
                Answer::Upstream(call)
                    if call.op == CallOp::Stream && guard.is_stream_share_full() =>
                {
                    guard.record_refused_stream(now);
                    self.response = Some(Response::gateway_error(TRANSPORT_ERR_BUSY));
                    None
                }
                Answer::Upstream(call) => Some(Destination::Upstream(call)),
            };
            if let Some(destination) = destination {
                // The head is already in memory, so it is charged without a refusal and waits at its gate
                let mut memory = guard.charge_waiting(destination.head_len());
                if request.body_len == 0 {
                    taken.start = Some(destination.into_start(Bytes::new(), memory));
                } else if guard.try_reserve_body(&mut memory, request.body_len) {
                    taken.stops_body = false;
                    self.body_deadline = Some(now + BODY_TIMEOUT);
                    self.body_flow = BodyFlow::Uploading(Box::new(Upload {
                        destination,
                        body: Vec::new(),
                        body_len: request.body_len,
                        guard: memory,
                    }));
                } else {
                    self.response = Some(Response::gateway_error(TRANSPORT_ERR_BUSY));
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
            BodyFlow::Uploading(_) | BodyFlow::PausedStart(_) | BodyFlow::PausedUpstream(_)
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
        self.gate_deadline = None;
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
            destination,
            body,
            guard,
            ..
        } = *upload;
        Some(destination.into_start(Bytes::from(body), guard))
    }
}

enum Destination {
    Router(RequestHead, RouteMatch),
    Upstream(UpstreamCall),
}

impl Destination {
    fn head_len(&self) -> usize {
        match self {
            Self::Router(head, _) => head.heap_len(),
            Self::Upstream(call) => call.head.len(),
        }
    }

    fn into_start(self, body: Bytes, guard: MemoryGuard) -> Start {
        match self {
            Self::Router(head, route) => Start::Router(Box::new(RouterStart {
                head,
                route,
                body,
                guard,
            })),
            Self::Upstream(call) => Start::Upstream(Box::new(UpstreamStart { call, body, guard })),
        }
    }
}

struct Taken {
    stops_body: bool,
    start: Option<Start>,
}

enum Start {
    Static(RequestHead),
    Router(Box<RouterStart>),
    Upstream(Box<UpstreamStart>),
}

enum Answer {
    Immediate(Response),
    Static(RequestHead),
    Router(RequestHead, RouteMatch),
    Upstream(UpstreamCall),
}

struct UpstreamCall {
    op: CallOp,
    upstream: usize,
    head: Bytes,
    is_early: bool,
}

struct UpstreamStart {
    call: UpstreamCall,
    body: Bytes,
    guard: MemoryGuard,
}

struct Response {
    head: Bytes,
    body: Bytes,
    /// The exchange counts the body, through `heap_len` while it holds it and through each slice as it leaves. A
    /// catalog slice and a body that `track_whole_body` wrapped read `false`.
    needs_count: bool,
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
        if self.needs_count { self.body.len() } else { 0 }
    }

    /// Wraps a counted body past one chunk in one owner on `tracked_send` before its first slice. Every slice shares
    /// the allocation of the whole body, so the whole length stays counted until the last slice drops.
    fn track_whole_body(&mut self, tracked_send: &Arc<AtomicUsize>) {
        if self.needs_count && self.body.len() > RESPONSE_CHUNK_SIZE {
            self.body = track_bytes(mem::take(&mut self.body), Some(tracked_send), None);
            self.needs_count = false;
        }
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
            needs_count: false,
            is_fin: true,
        }
    }

    fn unary(content_type: u16, body: Bytes) -> Self {
        Self {
            head: Self::header_bytes(OUTCOME_OK, content_type, 0, body.len() as u32),
            body,
            needs_count: false,
            is_fin: true,
        }
    }

    fn body_head(head: Bytes, chunk: Bytes, is_fin: bool) -> Self {
        Self {
            head,
            body: chunk,
            needs_count: true,
            is_fin,
        }
    }

    fn body_chunk(chunk: Bytes, is_fin: bool) -> Self {
        Self {
            head: Bytes::new(),
            body: chunk,
            needs_count: true,
            is_fin,
        }
    }

    fn gateway_error(code: u32) -> Self {
        Self {
            head: Self::header_bytes(OUTCOME_GATEWAY_ERROR, CONTENT_BYTES, code, 0),
            body: Bytes::new(),
            needs_count: false,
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

fn find_gate_deadline<K>(exchanges: &HashMap<K, Exchange>) -> Option<Instant> {
    exchanges
        .values()
        .filter_map(|exchange| exchange.gate_deadline)
        .min()
}

fn answer_gate_timeouts<K: Copy>(exchanges: &mut HashMap<K, Exchange>, now: Instant) -> Vec<K> {
    let mut answered = Vec::new();
    for (&key, exchange) in exchanges.iter_mut() {
        if exchange.gate_deadline.is_some_and(|due| now >= due) {
            exchange.answer_gate(TRANSPORT_ERR_TIMEOUT);
            answered.push(key);
        }
    }
    answered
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
    body_len     : u32,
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
                body_len: header.body_len,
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

fn answer(op: &Op<'_>, backends: &Backends, peer_ip: IpAddr) -> Answer {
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
            let (op, wire_op) = match op {
                Op::Action(_) => (CallOp::Action, WIRE_OP_ACTION),
                Op::Stream(_) => (CallOp::Stream, WIRE_OP_STREAM),
                _ => (CallOp::Query, WIRE_OP_QUERY),
            };
            // A slug has one dynamic backend, so its upstream answers before the routes and the files
            if let Some(upstream) = backends.upstreams.find(call.slug, call.path) {
                let head = encode_request(&ForwardedHead {
                    wire_op,
                    content_type: call.content_type,
                    path: call.path,
                    meta: call.meta,
                    body_len: call.body_len,
                    peer_ip,
                    is_early: call.is_0rtt,
                });
                return Answer::Upstream(UpstreamCall {
                    op,
                    upstream,
                    head,
                    is_early: call.is_0rtt,
                });
            }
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
