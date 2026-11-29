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
    MUX_INITIAL_REQ_STREAM_CREDIT, MUX_MAX_STREAMS, OUTCOME_GATEWAY_ERROR, OUTCOME_OK,
    REQ_FLAG_0RTT, RequestHeader, ResponseHeader, TRANSPORT_ERR_INVALID_ARG,
    TRANSPORT_ERR_NOT_FOUND, WIRE_OP_FETCH_SYM, WIRE_OP_LIST_APPS, WIRE_OP_OPEN_APP, WIRE_OP_QUERY,
    is_valid_slug, validate_flight1_request_header, validate_meta_bytes, validate_request_header,
};
use nak_transport::{
    Clock, IDLE_TIMEOUT, MuxError, MuxEvent, ServerSessionStore, TLS_MUX_SCRATCH_SIZE, TlsMux,
    TlsMuxError, build_server_quic_config, build_server_tls_config,
};

use crate::catalog::{Catalog, Route};
use crate::limits::{
    HANDSHAKE_TIMEOUT, HEADER_TIMEOUT, IpKey, PeerGuard, QuicDecision, RejectionReason,
    SharedLimits,
};
use crate::startup::{ServerSizing, Site};
use crate::static_files::{DiskRequest, STATIC_CHUNK_SIZE, StaticDir, StaticReader};

const RESPONSE_CHUNK_SIZE: usize = 64 * 1024;
const TCP_WRITE_BUDGET: usize = 256 * 1024;
const MAX_ENDPOINT_REPLIES: usize = 512;
const TIMER_FLOOR: Duration = Duration::from_millis(1);
const FLIGHT1_REQUEST_SIZE: usize = size_of::<Flight1RequestHeader>();
const REQUEST_SIZE: usize = size_of::<RequestHeader>();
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

pub(crate) struct RequestHead {
    pub(crate) slug: Box<str>,
    pub(crate) route: Box<str>,
}

pub(crate) enum Job {
    Disk(DiskRequest),
}

pub(crate) enum Completion {
    Disk {
        target: ExchangeTarget,
        outcome: BodyOutcome,
    },
}

pub(crate) enum BodyOutcome {
    Head {
        content_type: u16,
        total_len: u32,
        chunk: Bytes,
        next: Option<StaticReader>,
    },
    Chunk {
        chunk: Bytes,
        next: Option<StaticReader>,
    },
    Failed(u32),
    Aborted,
}

/// Shared endpoint, QUIC, TLS, static root, and admission state across server I/O threads.
#[rustfmt::skip]
#[derive(Clone)]
pub(crate) struct ServerConfigs {
    pub(crate) endpoint   : Arc<EndpointConfig>,
    pub(crate) quic       : Arc<quinn_proto::ServerConfig>,
    pub(crate) tcp        : Arc<rustls::ServerConfig>,
    pub(crate) static_dir : Arc<StaticDir>,
    pub(crate) shared     : Arc<SharedLimits>,
}

impl ServerConfigs {
    pub(crate) fn build(
        site: &Site,
        sizing: &ServerSizing,
        clock: Arc<dyn Clock>,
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
            shared,
        })
    }
}

#[rustfmt::skip]
pub(crate) struct ServerCore {
    catalog            : Arc<Catalog>,
    tcp_config         : Arc<rustls::ServerConfig>,
    disk               : DiskQueues,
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
            catalog,
            tcp_config: configs.tcp.clone(),
            disk: DiskQueues {
                shared: configs.shared.clone(),
                worker,
                pending: VecDeque::new(),
                paused_reads: VecDeque::new(),
                paused_opens: VecDeque::new(),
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
        &self.disk.shared
    }

    pub(crate) fn poll_job(&mut self) -> Option<Job> {
        self.disk.pending.pop_front()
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
                match self.disk.shared.admit_quic(ip_key, is_validated, now) {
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
                                        disk_state: PeerDiskState::default(),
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
                                self.disk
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
                        self.disk.record_rejection(reason, now);
                        let transmit = self.endpoint.refuse(incoming, &mut reply);
                        self.push_endpoint_reply(transmit, reply);
                    }
                    QuicDecision::Ignore(reason) => {
                        self.disk.record_rejection(reason, now);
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
        let guard = match self.disk.shared.admit_tcp(ip_key, now) {
            Ok(guard) => guard,
            Err(reason) => {
                self.disk.record_rejection(reason, now);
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
                disk_state: PeerDiskState::default(),
                tracked_send: Arc::new(AtomicUsize::new(0)),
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
                    .handle_event(id, event, &self.catalog, &mut self.disk, now)
                    .is_err()
                {
                    peer.close();
                    self.disk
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
                        self.disk.record_rejection(RejectionReason::TlsOrAlpn, now);
                    }
                    Err(TlsMuxError::NoApplicationProtocol) => {
                        peer.close();
                        self.disk.record_rejection(RejectionReason::TlsOrAlpn, now);
                    }
                    Err(TlsMuxError::Mux(MuxError::Protocol(_))) => {
                        peer.close();
                        self.disk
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
        let state = {
            let Some(peer) = self.tcp.get_mut(&id) else {
                return TcpState::Closed;
            };
            peer.queued_flush = false;
            if !peer.link.is_closing() {
                peer.refill_responses(id, &mut self.disk);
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
                        if peer.link.is_closing() || !peer.refill_responses(id, &mut self.disk) {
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
            Completion::Disk { target, outcome } => self.finish_body(target, outcome, now),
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
                                self.disk
                                    .record_rejection(RejectionReason::HandshakeTimeout, now);
                            } else if find_header_deadline(&peer.exchanges)
                                .is_some_and(|due| now >= due)
                            {
                                peer.close_connection(now, ERR_PROTOCOL);
                                self.disk
                                    .record_rejection(RejectionReason::HeaderTimeout, now);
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
                    } else if peer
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
                            self.disk.record_rejection(reason, now);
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

    fn finish_body(&mut self, target: ExchangeTarget, outcome: BodyOutcome, now: Instant) {
        match target {
            ExchangeTarget::Quic {
                handle,
                generation,
                stream_id,
            } => {
                let is_live = match self.quic.get_mut(&handle) {
                    Some(peer) if peer.generation == generation && !peer.connection.is_closed() => {
                        let _ = peer.finish_body(handle, stream_id, outcome, &mut self.disk, now);
                        peer.sync_memory();
                        true
                    }
                    _ => {
                        drop(outcome);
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
                        peer.finish_body(stream_id, outcome);
                        peer.sync_memory();
                        true
                    }
                    _ => {
                        drop(outcome);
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

    fn resume_memory_paused_with_floor(&mut self, now: Instant, floor: Option<Instant>) {
        self.compact_paused_peers();
        self.resume_paused_disk_reads();
        let mut ip_blocked = Vec::new();
        while let Some(target) = self.paused_peers.pop_front() {
            if self.disk.shared.should_pause_for_memory(None) {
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
        if self.disk.paused_reads.len() > peer_cap {
            let (quic, tcp) = (&self.quic, &self.tcp);
            self.disk.paused_reads.retain(|&target| match target {
                PeerTarget::Quic(handle, generation) => quic.get(&handle).is_some_and(|peer| {
                    peer.generation == generation
                        && !peer.connection.is_closed()
                        && peer.disk_state.is_read_paused
                }),
                PeerTarget::Tcp(id) => tcp
                    .get(&id)
                    .is_some_and(|peer| !peer.link.is_closing() && peer.disk_state.is_read_paused),
            });
        }
        if self.disk.paused_opens.len() > peer_cap {
            let (quic, tcp) = (&self.quic, &self.tcp);
            self.disk.paused_opens.retain(|&target| match target {
                PeerTarget::Quic(handle, generation) => quic.get(&handle).is_some_and(|peer| {
                    peer.generation == generation
                        && !peer.connection.is_closed()
                        && peer.disk_state.is_open_paused
                }),
                PeerTarget::Tcp(id) => tcp
                    .get(&id)
                    .is_some_and(|peer| !peer.link.is_closing() && peer.disk_state.is_open_paused),
            });
        }
    }

    fn resume_paused_disk_reads(&mut self) {
        let mut ip_blocked = Vec::new();
        while let Some(target) = self.disk.paused_reads.pop_front() {
            if self.disk.shared.should_pause_for_memory(None) {
                self.disk.paused_reads.push_front(target);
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
                        peer.disk_state.clear();
                        continue;
                    }
                    if peer.guard.should_pause_for_memory() {
                        true
                    } else {
                        peer.disk_state.step_paused_read(
                            &mut peer.exchanges,
                            &mut self.disk,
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
                        peer.disk_state.clear();
                        continue;
                    }
                    if peer.guard.should_pause_for_memory() {
                        true
                    } else {
                        peer.disk_state.step_paused_read(
                            &mut peer.exchanges,
                            &mut self.disk,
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
        self.disk.paused_reads.extend(ip_blocked);
    }

    fn resume_paused_disk_opens(&mut self) {
        let mut ip_blocked = Vec::new();
        while let Some(target) = self.disk.paused_opens.pop_front() {
            if self.disk.shared.is_globally_open_blocked() {
                self.disk.paused_opens.push_front(target);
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
                        peer.disk_state.clear();
                        continue;
                    }
                    let outcome = peer.disk_state.step_paused_open(
                        &mut peer.exchanges,
                        &peer.guard,
                        &mut self.disk,
                        |stream_id| ExchangeTarget::Quic {
                            handle,
                            generation,
                            stream_id,
                        },
                    );
                    if outcome == OpenStep::Dispatched {
                        peer.sync_memory();
                    }
                    outcome
                }
                PeerTarget::Tcp(id) => {
                    let Some(peer) = self.tcp.get_mut(&id) else {
                        continue;
                    };
                    if peer.link.is_closing() {
                        peer.disk_state.clear();
                        continue;
                    }
                    let outcome = peer.disk_state.step_paused_open(
                        &mut peer.exchanges,
                        &peer.guard,
                        &mut self.disk,
                        |stream_id| ExchangeTarget::Tcp { id, stream_id },
                    );
                    if outcome == OpenStep::Dispatched {
                        peer.sync_memory();
                    }
                    outcome
                }
            };
            if step == OpenStep::Blocked {
                if self.disk.shared.is_globally_open_blocked() {
                    self.disk.paused_opens.push_front(target);
                    break;
                }
                ip_blocked.push(target);
            }
        }
        self.disk.paused_opens.extend(ip_blocked);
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
                .read_stream(handle, stream_id, &self.catalog, &mut self.disk, now)
                .is_err()
            {
                peer.close_connection(now, ERR_PROTOCOL);
                self.disk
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
                        .handle_event(handle, event, &self.catalog, &mut self.disk, now)
                        .is_err()
                    {
                        peer.close_connection(now, ERR_PROTOCOL);
                        self.disk
                            .record_rejection(RejectionReason::ProtocolError, now);
                        break;
                    }
                }
                if peer.connection.is_closed() {
                    // @INVARIANT `quinn-proto 0.11.19` marks `is_closed()` true before `poll()` yields `ConnectionLost`
                    while let Some(event) = peer.connection.poll() {
                        if let Event::ConnectionLost { reason } = event {
                            if peer.guard.is_handshaking() {
                                self.disk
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
struct DiskQueues {
    shared       : Arc<SharedLimits>,
    worker       : usize,
    pending      : VecDeque<Job>,
    paused_reads : VecDeque<PeerTarget>,
    paused_opens : VecDeque<PeerTarget>,
}

impl DiskQueues {
    fn record_rejection(&self, reason: RejectionReason, now: Instant) {
        self.shared.record_rejection(self.worker, reason, now);
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum OpenStep {
    Dispatched,
    Blocked,
    Empty,
}

#[derive(Default)]
struct PeerDiskState {
    is_read_paused: bool,
    is_open_paused: bool,
}

impl PeerDiskState {
    fn clear(&mut self) {
        self.is_read_paused = false;
        self.is_open_paused = false;
    }

    fn start_open<S: Copy + Eq + Hash>(
        &mut self,
        exchanges: &mut HashMap<S, Exchange>,
        guard: &PeerGuard,
        target: ExchangeTarget,
        stream_id: S,
        head: RequestHead,
        disk: &mut DiskQueues,
    ) {
        let Some(exchange) = exchanges.get_mut(&stream_id) else {
            return;
        };
        if let Some(file_guard) = disk.shared.try_acquire_file(guard.ip_counters()) {
            exchange.body_flow = BodyFlow::InFlight(None);
            disk.pending.push_back(Job::Disk(DiskRequest::Open {
                target,
                head,
                guard: file_guard,
            }));
        } else {
            exchange.body_flow = BodyFlow::PausedOpen(head);
            if !self.is_open_paused {
                self.is_open_paused = true;
                disk.paused_opens.push_back(target.peer());
            }
        }
    }

    fn schedule_next_chunk<S: Copy + Eq + Hash>(
        &mut self,
        exchanges: &mut HashMap<S, Exchange>,
        guard: &PeerGuard,
        target: ExchangeTarget,
        stream_id: S,
        disk: &mut DiskQueues,
    ) {
        let Some(exchange) = exchanges.get_mut(&stream_id) else {
            return;
        };
        if exchange.response.is_some() {
            return;
        }
        let BodyFlow::Idle(reader) = mem::replace(&mut exchange.body_flow, BodyFlow::None) else {
            return;
        };
        if !guard.should_pause_for_memory() {
            exchange.body_flow = BodyFlow::InFlight(None);
            disk.pending
                .push_back(Job::Disk(DiskRequest::ReadChunk { target, reader }));
        } else {
            exchange.body_flow = BodyFlow::PausedRead(reader);
            if !self.is_read_paused {
                self.is_read_paused = true;
                disk.paused_reads.push_back(target.peer());
            }
        }
    }

    fn step_paused_read<S: Copy>(
        &mut self,
        exchanges: &mut HashMap<S, Exchange>,
        disk: &mut DiskQueues,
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
            disk.pending
                .push_back(Job::Disk(DiskRequest::ReadChunk { target, reader }));
            if has_more {
                disk.paused_reads.push_back(peer);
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
        disk: &mut DiskQueues,
        make_target: impl FnOnce(S) -> ExchangeTarget,
    ) -> OpenStep {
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
            return OpenStep::Empty;
        };
        let Some(file_guard) = disk.shared.try_acquire_file(guard.ip_counters()) else {
            return OpenStep::Blocked;
        };
        if let Some(exchange) = exchanges.get_mut(&stream_id)
            && let BodyFlow::PausedOpen(head) =
                mem::replace(&mut exchange.body_flow, BodyFlow::InFlight(None))
        {
            let target = make_target(stream_id);
            let peer = target.peer();
            disk.pending.push_back(Job::Disk(DiskRequest::Open {
                target,
                head,
                guard: file_guard,
            }));
            if has_more {
                disk.paused_opens.push_back(peer);
            } else {
                self.is_open_paused = false;
            }
        } else {
            self.is_open_paused = false;
        }
        OpenStep::Dispatched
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
            memory.fetch_sub(self.bytes.len(), Ordering::Relaxed);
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
        counter.fetch_add(bytes.len(), Ordering::Relaxed);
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
    disk_state         : PeerDiskState,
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
        self.disk_state.clear();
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
            self.guard.sync_memory(0);
            return;
        }
        let mut stream_bytes = 0usize;
        for exchange in self.exchanges.values() {
            stream_bytes += exchange.heap_bytes();
        }
        self.guard
            .sync_memory(stream_bytes + self.tracked_send.load(Ordering::Relaxed));
    }

    fn finish_body(
        &mut self,
        handle: ConnectionHandle,
        id: StreamId,
        outcome: BodyOutcome,
        disk: &mut DiskQueues,
        now: Instant,
    ) -> Option<()> {
        match self.exchanges.get_mut(&id)?.finish_body(outcome) {
            Ok(true) => self.write_stream(handle, id, disk, now, false),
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
        catalog: &Catalog,
        disk: &mut DiskQueues,
        now: Instant,
    ) -> Result<(), Violation> {
        match event {
            Event::Connected => {
                self.handshake_deadline = None;
                self.guard.finish_handshake();
                if let Err(reason) = self.guard.admit_ip(self.ip_key, now) {
                    disk.record_rejection(reason, now);
                    self.close_connection(now, ERR_PROTOCOL);
                }
            }
            Event::ConnectionLost { reason } => {
                if self.guard.is_handshaking() {
                    disk.record_rejection(classify_quic_error(&reason), now);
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
                        self.read_stream(handle, id, catalog, disk, now)?;
                    }
                }
            }
            Event::Stream(StreamEvent::Readable { id }) => {
                if self.guard.should_pause_for_memory() {
                    self.pause_stream_read(id);
                } else {
                    self.read_stream(handle, id, catalog, disk, now)?;
                }
            }
            Event::Stream(StreamEvent::Writable { id }) => {
                self.write_stream(handle, id, disk, now, true);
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
        catalog: &Catalog,
        disk: &mut DiskQueues,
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
                Ok(Some(chunk)) => match exchange.take(&chunk.bytes, false, catalog) {
                    Ok(Some(taken)) => parsed = Some(taken),
                    Ok(None) => {}
                    Err(violation) => {
                        outcome = Err(violation);
                        break;
                    }
                },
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
            if let Some(head) = parsed.static_query {
                let target = ExchangeTarget::Quic {
                    handle,
                    generation: self.generation,
                    stream_id: id,
                };
                self.disk_state.start_open(
                    &mut self.exchanges,
                    &self.guard,
                    target,
                    id,
                    head,
                    disk,
                );
            } else {
                self.write_stream(handle, id, disk, now, false);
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
        disk: &mut DiskQueues,
        now: Instant,
        is_from_writable: bool,
    ) {
        if let Some(exchange) = self.exchanges.get_mut(&id) {
            let mut send = self.connection.send_stream(id);
            // @INVARIANT `quinn-proto 0.11.19` emits `Writable` only after returning `Blocked`, so partial writes
            // loop until `Blocked`
            loop {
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
                    break;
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
        self.disk_state
            .schedule_next_chunk(&mut self.exchanges, &self.guard, target, id, disk);
        self.sync_memory();
        forget_if_done(&mut self.exchanges, id);
    }
}

#[rustfmt::skip]
struct TcpPeer {
    link               : TlsMux,
    exchanges          : HashMap<u32, Exchange>,
    disk_state         : PeerDiskState,
    tracked_send       : Arc<AtomicUsize>,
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
        self.disk_state.clear();
    }

    fn sync_memory(&mut self) {
        let mut extra_bytes = 0usize;
        for exchange in self.exchanges.values() {
            extra_bytes += exchange.heap_bytes();
        }
        self.guard.sync_memory(
            self.link.buffered_bytes() + extra_bytes + self.tracked_send.load(Ordering::Relaxed),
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
        if let Err(code) = exchange.finish_body(outcome) {
            self.link
                .mux_mut()
                .reset_send(stream_id, code.into_inner() as u32);
            forget_if_done(&mut self.exchanges, stream_id);
        }
    }

    // @INVARIANT Partial request headers stay unconsumed in `TcpMux` against the 512 KB window until parsed
    fn handle_event(
        &mut self,
        id: TcpId,
        event: MuxEvent,
        catalog: &Catalog,
        disk: &mut DiskQueues,
        now: Instant,
    ) -> Result<(), Violation> {
        match event {
            MuxEvent::Headers { stream_id, payload } => {
                self.exchanges.insert(stream_id, Exchange::new(false));
                self.take(id, stream_id, &payload, catalog, disk, now)?;
            }
            MuxEvent::Data { stream_id, payload } => {
                self.take(id, stream_id, &payload, catalog, disk, now)?;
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
        catalog: &Catalog,
        disk: &mut DiskQueues,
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
        let mut static_open = None;
        if let Some(parsed) = exchange.take(bytes, true, catalog)? {
            mux.on_bytes_consumed(
                stream_id,
                exchange.received as u32,
                MUX_INITIAL_REQ_STREAM_CREDIT,
                false,
            );
            if parsed.stops_body && !exchange.is_recv_done {
                mux.stop_recv(stream_id, ERR_BODY_IGNORED);
                exchange.is_recv_done = true;
            }
            static_open = parsed.static_query;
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
        if let Some(head) = static_open {
            self.disk_state.start_open(
                &mut self.exchanges,
                &self.guard,
                ExchangeTarget::Tcp { id, stream_id },
                stream_id,
                head,
                disk,
            );
        }
        forget_if_done(&mut self.exchanges, stream_id);
        Ok(())
    }

    fn refill_responses(&mut self, id: TcpId, disk: &mut DiskQueues) -> bool {
        let mux = self.link.mux_mut();
        let mut has_queued = false;
        let mut ready_streams = Vec::new();
        for (&stream_id, exchange) in &mut self.exchanges {
            if let Some(response) = &mut exchange.response {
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
            }
            if exchange.response.is_none()
                && mux.queued_send_len(stream_id) == 0
                && matches!(exchange.body_flow, BodyFlow::Idle(_))
            {
                ready_streams.push(stream_id);
            }
        }
        for stream_id in ready_streams {
            self.disk_state.schedule_next_chunk(
                &mut self.exchanges,
                &self.guard,
                ExchangeTarget::Tcp { id, stream_id },
                stream_id,
                disk,
            );
        }
        self.exchanges.retain(|_, exchange| !exchange.is_done());
        has_queued
    }
}

enum BodyFlow {
    None,
    PausedOpen(RequestHead),
    InFlight(Option<VarInt>),
    Idle(StaticReader),
    PausedRead(StaticReader),
}

#[rustfmt::skip]
struct Exchange {
    request             : Vec<u8>,
    received            : usize,
    expected_len        : Option<usize>,
    header_deadline     : Option<Instant>,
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

    fn heap_bytes(&self) -> usize {
        let inflight = if matches!(self.body_flow, BodyFlow::InFlight(_)) {
            STATIC_CHUNK_SIZE
        } else {
            0
        };
        self.request.capacity() + self.heap_response_bytes() + inflight
    }

    fn defer_stop(&mut self, code: VarInt) -> bool {
        let BodyFlow::InFlight(stopped) = &mut self.body_flow else {
            return false;
        };
        // Hold the stream slot until the in-flight job finishes
        self.response = None;
        self.outgoing = [Bytes::new(), Bytes::new()];
        self.last_unacked_chunks = self.unacked_chunks.load(Ordering::Relaxed);
        self.awaiting_fin_ack = false;
        self.send_deadline = None;
        *stopped = Some(code);
        true
    }

    fn finish_body(&mut self, outcome: BodyOutcome) -> Result<bool, VarInt> {
        if self.is_send_done {
            return Ok(false);
        }
        if let BodyFlow::InFlight(Some(code)) = self.body_flow {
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
                content_type,
                total_len,
                chunk,
                next,
            } => {
                let is_fin = next.is_none();
                self.body_flow = next.map_or(BodyFlow::None, BodyFlow::Idle);
                self.response = Some(Response::body_head(content_type, total_len, chunk, is_fin));
                true
            }
            BodyOutcome::Chunk { chunk, next } => {
                let is_fin = next.is_none();
                self.body_flow = next.map_or(BodyFlow::None, BodyFlow::Idle);
                self.response = Some(Response::body_chunk(chunk, is_fin));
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
        let mut static_query = None;
        if !self.is_send_done {
            match answer(&request.op, catalog) {
                Answer::Immediate(response) => self.response = Some(response),
                Answer::Static(head) => static_query = Some(head),
            }
        }
        let parsed = Parsed {
            stops_body: request.body_len > 0,
            static_query,
        };
        self.request = Vec::new();
        Ok(Some(parsed))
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
        if self.expected_len.is_some() {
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
        self.body_flow = BodyFlow::None;
        self.is_send_done = true;
    }

    fn is_done(&self) -> bool {
        self.is_send_done && self.is_recv_done
    }
}

struct Parsed {
    stops_body: bool,
    static_query: Option<RequestHead>,
}

enum Answer {
    Immediate(Response),
    Static(RequestHead),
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

    fn body_head(content_type: u16, total_len: u32, chunk: Bytes, is_fin: bool) -> Self {
        Self {
            head: Self::header_bytes(OUTCOME_OK, content_type, 0, total_len),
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
    Query { slug: &'a str, path: &'a str },
    InvalidMeta,
    Unserved,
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
            let slug_str = core::str::from_utf8(slug).map_err(|_| Violation)?;
            let path = read_path(&bytes[slug_end..path_end])?;
            let meta = &bytes[path_end..head_len];
            if validate_meta_bytes(meta, MAX_SQE_META_PAIRS, true).is_err() {
                Op::InvalidMeta
            } else if header.wire_op == WIRE_OP_QUERY {
                Op::Query {
                    slug: slug_str,
                    path,
                }
            } else {
                Op::Unserved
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

fn answer(op: &Op<'_>, catalog: &Catalog) -> Answer {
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
        Op::Query { slug, path } => match catalog.find_app(slug.as_bytes()) {
            Some(_) => Answer::Static(RequestHead {
                slug: (*slug).into(),
                route: (*path).into(),
            }),
            None => Answer::Immediate(Response::gateway_error(TRANSPORT_ERR_NOT_FOUND)),
        },
        Op::InvalidMeta => Answer::Immediate(Response::gateway_error(TRANSPORT_ERR_INVALID_ARG)),
        Op::Unserved => Answer::Immediate(Response::gateway_error(TRANSPORT_ERR_NOT_FOUND)),
    }
}

fn forget_if_done<K: Eq + Hash>(exchanges: &mut HashMap<K, Exchange>, id: K) {
    if exchanges.get(&id).is_some_and(Exchange::is_done) {
        exchanges.remove(&id);
    }
}

#[cfg(test)]
mod tests;
