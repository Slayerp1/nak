//! Sans-IO `nak/1` server state machine driving `quinn-proto` QUIC and the TLS-over-TCP credit mux on one I/O thread.
//! Callers supply `now` on every event so tests can drive the core deterministically without sockets or timers.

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
    TRANSPORT_ERR_NOT_FOUND, TRANSPORT_ERR_OVERSIZED, WIRE_OP_FETCH_SYM, WIRE_OP_LIST_APPS,
    WIRE_OP_OPEN_APP, WIRE_OP_QUERY, is_valid_slug, validate_flight1_request_header,
    validate_meta_bytes, validate_request_header,
};
use nak_transport::{
    Clock, MuxError, MuxEvent, ServerSessionStore, TLS_MUX_SCRATCH_SIZE, TlsMux, TlsMuxError,
    build_server_quic_config, build_server_tls_config,
};

use crate::catalog::{Catalog, Route};
use crate::limits::{
    HANDSHAKE_TIMEOUT, HEADER_TIMEOUT, IpKey, PeerGuard, QuicDecision, RejectionReason,
    SharedLimits,
};
use crate::startup::Site;
use crate::static_files::{
    DiskCompletion, DiskOutcome, DiskRequest, DiskTarget, StaticDir, StaticOpenError, StaticReader,
};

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
enum PeerTarget {
    Quic(ConnectionHandle, u64),
    Tcp(TcpId),
}

struct DiskCtx<'a> {
    shared: &'a Arc<SharedLimits>,
    pending: &'a mut VecDeque<DiskRequest>,
    paused_reads: &'a mut VecDeque<PeerTarget>,
    paused_opens: &'a mut VecDeque<PeerTarget>,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum TcpState {
    Open,
    Blocked,
    /// Connection was removed from the core and its socket should close.
    Closed,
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
            static_dir: site.static_dir.clone(),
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
    pending_disk       : VecDeque<DiskRequest>,
    paused_disk_reads  : VecDeque<PeerTarget>,
    paused_disk_opens  : VecDeque<PeerTarget>,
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
            pending_disk: VecDeque::new(),
            paused_disk_reads: VecDeque::new(),
            paused_disk_opens: VecDeque::new(),
            timers: BTreeSet::new(),
            endpoint_replies: VecDeque::new(),
            next_from_endpoint: true,
            scratch: vec![0; TLS_MUX_SCRATCH_SIZE].into_boxed_slice(),
        }
    }

    pub(crate) fn shared(&self) -> &Arc<SharedLimits> {
        &self.shared
    }

    pub(crate) fn poll_disk_request(&mut self) -> Option<DiskRequest> {
        self.pending_disk.pop_front()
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
                                        disk_queue: PeerDiskQueue::new(),
                                        unacked_send: Arc::new(AtomicUsize::new(0)),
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
                disk_queue: PeerDiskQueue::new(),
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
            let Self {
                catalog,
                shared,
                tcp,
                pending_disk,
                paused_disk_reads,
                paused_disk_opens,
                ..
            } = self;
            let Some(peer) = tcp.get_mut(&id) else {
                return false;
            };
            let mut events = Vec::new();
            let fed = peer.link.feed_tls(bytes, now, &mut events);
            if peer.link.is_ready() {
                peer.handshake_deadline = None;
            }
            let mut disk = DiskCtx {
                shared,
                pending: pending_disk,
                paused_reads: paused_disk_reads,
                paused_opens: paused_disk_opens,
            };
            let mut has_violation = false;
            for event in events {
                if peer
                    .handle_event(id, event, catalog, &mut disk, now)
                    .is_err()
                {
                    peer.close();
                    shared.record_rejection(RejectionReason::ProtocolError, now);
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
                        shared.record_rejection(RejectionReason::TlsOrAlpn, now);
                    }
                    Err(TlsMuxError::NoApplicationProtocol) => {
                        peer.close();
                        shared.record_rejection(RejectionReason::TlsOrAlpn, now);
                    }
                    Err(TlsMuxError::Mux(MuxError::Protocol(_))) => {
                        peer.close();
                        shared.record_rejection(RejectionReason::ProtocolError, now);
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
        let state = {
            let Self {
                shared,
                tcp,
                pending_disk,
                paused_disk_reads,
                paused_disk_opens,
                scratch,
                ..
            } = self;
            let Some(peer) = tcp.get_mut(&id) else {
                return TcpState::Closed;
            };
            peer.queued_flush = false;
            let mut disk = DiskCtx {
                shared,
                pending: pending_disk,
                paused_reads: paused_disk_reads,
                paused_opens: paused_disk_opens,
            };
            let written = loop {
                if !peer.link.is_closing() {
                    peer.refill_responses(id, &mut disk);
                }
                match peer.link.write_tls(scratch, socket) {
                    Ok(()) => {
                        peer.sync_memory();
                        if peer.link.is_closing() || !peer.refill_responses(id, &mut disk) {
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
            self.sync_tcp_timer(id);
            self.pause_tcp_credit(id);
        }
        self.resume_memory_paused(now);
        state
    }

    pub(crate) fn handle_disk_completion(&mut self, completion: DiskCompletion, now: Instant) {
        let DiskCompletion { target, outcome } = completion;
        match target {
            DiskTarget::Quic {
                handle,
                generation,
                stream_id,
            } => {
                let is_live = {
                    let Self {
                        shared,
                        quic,
                        pending_disk,
                        paused_disk_reads,
                        paused_disk_opens,
                        ..
                    } = self;
                    match quic.get_mut(&handle) {
                        Some(peer)
                            if peer.generation == generation && !peer.connection.is_closed() =>
                        {
                            let mut disk = DiskCtx {
                                shared,
                                pending: pending_disk,
                                paused_reads: paused_disk_reads,
                                paused_opens: paused_disk_opens,
                            };
                            peer.finish_disk(handle, stream_id, outcome, &mut disk);
                            peer.sync_memory();
                            true
                        }
                        _ => {
                            drop(outcome);
                            false
                        }
                    }
                };
                if is_live {
                    self.drive_quic(handle, now);
                } else {
                    self.resume_memory_paused(now);
                }
            }
            DiskTarget::Tcp { id, stream_id } => {
                let is_live = match self.tcp.get_mut(&id) {
                    Some(peer) if !peer.link.is_closing() => {
                        peer.finish_disk(stream_id, outcome);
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
        self.compact_paused_peers();
        self.resume_paused_disk_reads();
        let mut prefer_quic = true;
        while !self.paused_quic.is_empty() || !self.paused_tcp.is_empty() {
            if self.shared.should_pause_for_memory() {
                break;
            }
            let run_quic =
                (prefer_quic && !self.paused_quic.is_empty()) || self.paused_tcp.is_empty();
            prefer_quic = !prefer_quic;
            if run_quic {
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
        self.resume_paused_disk_opens();
    }

    fn compact_paused_peers(&mut self) {
        let peer_cap = (self.quic.len() + self.tcp.len())
            .saturating_mul(2)
            .max(MUX_MAX_STREAMS);
        if self.paused_quic.len() > peer_cap {
            let quic = &self.quic;
            self.paused_quic.retain(|&(handle, generation)| {
                quic.get(&handle).is_some_and(|peer| {
                    peer.generation == generation
                        && !peer.connection.is_closed()
                        && peer.is_mem_paused
                })
            });
        }
        if self.paused_tcp.len() > peer_cap {
            let tcp = &self.tcp;
            self.paused_tcp.retain(|id| {
                tcp.get(id).is_some_and(|peer| {
                    !peer.link.is_closing() && peer.link.mux().is_credit_paused()
                })
            });
        }
        if self.paused_disk_reads.len() > peer_cap {
            let (quic, tcp) = (&self.quic, &self.tcp);
            self.paused_disk_reads.retain(|&target| match target {
                PeerTarget::Quic(handle, generation) => quic.get(&handle).is_some_and(|peer| {
                    peer.generation == generation
                        && !peer.connection.is_closed()
                        && peer.disk_queue.is_read_paused
                }),
                PeerTarget::Tcp(id) => tcp
                    .get(&id)
                    .is_some_and(|peer| !peer.link.is_closing() && peer.disk_queue.is_read_paused),
            });
        }
        if self.paused_disk_opens.len() > peer_cap {
            let (quic, tcp) = (&self.quic, &self.tcp);
            self.paused_disk_opens.retain(|&target| match target {
                PeerTarget::Quic(handle, generation) => quic.get(&handle).is_some_and(|peer| {
                    peer.generation == generation
                        && !peer.connection.is_closed()
                        && peer.disk_queue.is_open_paused
                }),
                PeerTarget::Tcp(id) => tcp
                    .get(&id)
                    .is_some_and(|peer| !peer.link.is_closing() && peer.disk_queue.is_open_paused),
            });
        }
    }

    fn resume_paused_disk_reads(&mut self) {
        while let Some(target) = self.paused_disk_reads.pop_front() {
            if self.shared.should_pause_for_memory() {
                self.paused_disk_reads.push_front(target);
                break;
            }
            match target {
                PeerTarget::Quic(handle, generation) => {
                    let Some(peer) = self.quic.get_mut(&handle) else {
                        continue;
                    };
                    if peer.generation != generation {
                        continue;
                    }
                    if peer.connection.is_closed() {
                        peer.disk_queue.clear();
                        continue;
                    }
                    peer.disk_queue.step_paused_read(
                        &mut peer.exchanges,
                        target,
                        &mut self.pending_disk,
                        &mut self.paused_disk_reads,
                        |stream_id| DiskTarget::Quic {
                            handle,
                            generation,
                            stream_id,
                        },
                    );
                }
                PeerTarget::Tcp(id) => {
                    let Some(peer) = self.tcp.get_mut(&id) else {
                        continue;
                    };
                    if peer.link.is_closing() {
                        peer.disk_queue.clear();
                        continue;
                    }
                    peer.disk_queue.step_paused_read(
                        &mut peer.exchanges,
                        target,
                        &mut self.pending_disk,
                        &mut self.paused_disk_reads,
                        |stream_id| DiskTarget::Tcp { id, stream_id },
                    );
                }
            }
        }
    }

    fn resume_paused_disk_opens(&mut self) {
        while let Some(target) = self.paused_disk_opens.pop_front() {
            let keep_going = match target {
                PeerTarget::Quic(handle, generation) => {
                    let Some(peer) = self.quic.get_mut(&handle) else {
                        continue;
                    };
                    if peer.generation != generation {
                        continue;
                    }
                    if peer.connection.is_closed() {
                        peer.disk_queue.clear();
                        continue;
                    }
                    peer.disk_queue.step_paused_open(
                        &mut peer.exchanges,
                        target,
                        &self.shared,
                        &mut self.pending_disk,
                        &mut self.paused_disk_opens,
                        |stream_id| DiskTarget::Quic {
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
                        peer.disk_queue.clear();
                        continue;
                    }
                    peer.disk_queue.step_paused_open(
                        &mut peer.exchanges,
                        target,
                        &self.shared,
                        &mut self.pending_disk,
                        &mut self.paused_disk_opens,
                        |stream_id| DiskTarget::Tcp { id, stream_id },
                    )
                }
            };
            if !keep_going {
                break;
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
            let Self {
                catalog,
                shared,
                quic,
                pending_disk,
                paused_disk_reads,
                paused_disk_opens,
                ..
            } = self;
            let Some(peer) = quic.get_mut(&handle) else {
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
            let mut disk = DiskCtx {
                shared,
                pending: pending_disk,
                paused_reads: paused_disk_reads,
                paused_opens: paused_disk_opens,
            };
            if peer
                .read_stream(handle, stream_id, catalog, &mut disk, now)
                .is_err()
            {
                peer.close_connection(now, ERR_PROTOCOL);
                shared.record_rejection(RejectionReason::ProtocolError, now);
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
            {
                let Self {
                    catalog,
                    shared,
                    quic,
                    paused_quic,
                    pending_disk,
                    paused_disk_reads,
                    paused_disk_opens,
                    ..
                } = self;
                let Some(peer) = quic.get_mut(&handle) else {
                    return;
                };
                let mut disk = DiskCtx {
                    shared,
                    pending: pending_disk,
                    paused_reads: paused_disk_reads,
                    paused_opens: paused_disk_opens,
                };
                while !peer.connection.is_closed() {
                    let Some(event) = peer.connection.poll() else {
                        break;
                    };
                    if peer
                        .handle_event(handle, event, catalog, &mut disk, now)
                        .is_err()
                    {
                        peer.close_connection(now, ERR_PROTOCOL);
                        shared.record_rejection(RejectionReason::ProtocolError, now);
                        break;
                    }
                }
                if !peer.paused_reads.is_empty()
                    && !peer.is_mem_paused
                    && !peer.connection.is_closed()
                {
                    peer.is_mem_paused = true;
                    paused_quic.push_back((handle, peer.generation));
                }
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

struct TrackedBytes {
    bytes: Bytes,
    counter: Arc<AtomicUsize>,
}

impl AsRef<[u8]> for TrackedBytes {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}

impl Drop for TrackedBytes {
    fn drop(&mut self) {
        self.counter.fetch_sub(self.bytes.len(), Ordering::Relaxed);
    }
}

fn track_quic_bytes(bytes: Bytes, counter: &Arc<AtomicUsize>) -> Bytes {
    if bytes.is_empty() {
        return bytes;
    }
    counter.fetch_add(bytes.len(), Ordering::Relaxed);
    Bytes::from_owner(TrackedBytes {
        bytes,
        counter: counter.clone(),
    })
}

struct PeerDiskQueue<S> {
    paused_reads: VecDeque<S>,
    paused_opens: VecDeque<S>,
    is_read_paused: bool,
    is_open_paused: bool,
}

impl<S: Copy + Eq + Hash> PeerDiskQueue<S> {
    fn new() -> Self {
        Self {
            paused_reads: VecDeque::new(),
            paused_opens: VecDeque::new(),
            is_read_paused: false,
            is_open_paused: false,
        }
    }

    fn clear(&mut self) {
        self.paused_reads.clear();
        self.paused_opens.clear();
        self.is_read_paused = false;
        self.is_open_paused = false;
    }

    fn enqueue_read(
        &mut self,
        exchanges: &HashMap<S, Exchange>,
        peer: PeerTarget,
        stream_id: S,
        disk: &mut DiskCtx<'_>,
    ) {
        if self.paused_reads.len() >= MUX_MAX_STREAMS {
            self.paused_reads.retain(|sid| {
                exchanges
                    .get(sid)
                    .is_some_and(|ex| matches!(ex.static_flow, StaticFlow::PausedRead(_)))
            });
        }
        self.paused_reads.push_back(stream_id);
        if !self.is_read_paused {
            self.is_read_paused = true;
            disk.paused_reads.push_back(peer);
        }
    }

    fn enqueue_open(
        &mut self,
        exchanges: &HashMap<S, Exchange>,
        peer: PeerTarget,
        stream_id: S,
        disk: &mut DiskCtx<'_>,
    ) {
        if self.paused_opens.len() >= MUX_MAX_STREAMS {
            self.paused_opens.retain(|sid| {
                exchanges
                    .get(sid)
                    .is_some_and(|ex| matches!(ex.static_flow, StaticFlow::PausedOpen { .. }))
            });
        }
        self.paused_opens.push_back(stream_id);
        if !self.is_open_paused {
            self.is_open_paused = true;
            disk.paused_opens.push_back(peer);
        }
    }

    fn start_open(
        &mut self,
        exchanges: &mut HashMap<S, Exchange>,
        peer: PeerTarget,
        target: DiskTarget,
        stream_id: S,
        slug: Box<str>,
        route: Box<str>,
        disk: &mut DiskCtx<'_>,
    ) {
        let Some(exchange) = exchanges.get_mut(&stream_id) else {
            return;
        };
        if let Some(guard) = disk.shared.try_acquire_file() {
            exchange.static_flow = StaticFlow::InFlight;
            disk.pending.push_back(DiskRequest::Open {
                target,
                slug,
                route,
                guard,
            });
        } else {
            exchange.static_flow = StaticFlow::PausedOpen { slug, route };
            self.enqueue_open(exchanges, peer, stream_id, disk);
        }
    }

    fn schedule_next_chunk(
        &mut self,
        exchanges: &mut HashMap<S, Exchange>,
        peer: PeerTarget,
        target: DiskTarget,
        stream_id: S,
        disk: &mut DiskCtx<'_>,
    ) {
        let Some(exchange) = exchanges.get_mut(&stream_id) else {
            return;
        };
        if exchange.response.is_some() || !matches!(exchange.static_flow, StaticFlow::Idle(_)) {
            return;
        }
        if !disk.shared.should_pause_for_memory() {
            let StaticFlow::Idle(reader) =
                mem::replace(&mut exchange.static_flow, StaticFlow::InFlight)
            else {
                return;
            };
            disk.pending
                .push_back(DiskRequest::ReadChunk { target, reader });
        } else {
            let StaticFlow::Idle(reader) =
                mem::replace(&mut exchange.static_flow, StaticFlow::None)
            else {
                return;
            };
            exchange.static_flow = StaticFlow::PausedRead(reader);
            self.enqueue_read(exchanges, peer, stream_id, disk);
        }
    }

    fn step_paused_read(
        &mut self,
        exchanges: &mut HashMap<S, Exchange>,
        peer: PeerTarget,
        pending: &mut VecDeque<DiskRequest>,
        paused_peers: &mut VecDeque<PeerTarget>,
        make_target: impl FnOnce(S) -> DiskTarget,
    ) {
        while let Some(stream_id) = self.paused_reads.pop_front() {
            let Some(exchange) = exchanges.get_mut(&stream_id) else {
                continue;
            };
            if let StaticFlow::PausedRead(reader) =
                mem::replace(&mut exchange.static_flow, StaticFlow::None)
            {
                exchange.static_flow = StaticFlow::InFlight;
                pending.push_back(DiskRequest::ReadChunk {
                    target: make_target(stream_id),
                    reader,
                });
                break;
            }
        }
        if self.paused_reads.is_empty() {
            self.is_read_paused = false;
        } else {
            paused_peers.push_back(peer);
        }
    }

    fn step_paused_open(
        &mut self,
        exchanges: &mut HashMap<S, Exchange>,
        peer: PeerTarget,
        shared: &Arc<SharedLimits>,
        pending: &mut VecDeque<DiskRequest>,
        paused_peers: &mut VecDeque<PeerTarget>,
        make_target: impl FnOnce(S) -> DiskTarget,
    ) -> bool {
        let stream_id = loop {
            let Some(&sid) = self.paused_opens.front() else {
                self.is_open_paused = false;
                return true;
            };
            if exchanges
                .get(&sid)
                .is_some_and(|ex| matches!(ex.static_flow, StaticFlow::PausedOpen { .. }))
            {
                break sid;
            }
            self.paused_opens.pop_front();
        };
        let Some(guard) = shared.try_acquire_file() else {
            paused_peers.push_front(peer);
            return false;
        };
        self.paused_opens.pop_front();
        if let Some(exchange) = exchanges.get_mut(&stream_id)
            && let StaticFlow::PausedOpen { slug, route } =
                mem::replace(&mut exchange.static_flow, StaticFlow::InFlight)
        {
            pending.push_back(DiskRequest::Open {
                target: make_target(stream_id),
                slug,
                route,
                guard,
            });
        }
        if self.paused_opens.is_empty() {
            self.is_open_paused = false;
        } else {
            paused_peers.push_back(peer);
        }
        true
    }
}

#[rustfmt::skip]
struct QuicPeer {
    connection         : Connection,
    exchanges          : HashMap<StreamId, Exchange>,
    paused_reads       : VecDeque<StreamId>,
    disk_queue         : PeerDiskQueue<StreamId>,
    unacked_send       : Arc<AtomicUsize>,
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
        self.disk_queue.clear();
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
            stream_bytes += exchange.request.capacity() + exchange.heap_response_bytes();
        }
        self.guard
            .sync_memory(stream_bytes + self.unacked_send.load(Ordering::Relaxed));
    }

    fn finish_disk(
        &mut self,
        handle: ConnectionHandle,
        id: StreamId,
        outcome: DiskOutcome,
        disk: &mut DiskCtx<'_>,
    ) {
        let Some(exchange) = self.exchanges.get_mut(&id) else {
            return;
        };
        match exchange.finish_disk(outcome) {
            Ok(true) => self.write_stream(handle, id, disk),
            Ok(false) => {}
            Err(code) => {
                let _ = self.connection.send_stream(id).reset(code);
                forget_if_done(&mut self.exchanges, id);
            }
        }
    }

    fn handle_event(
        &mut self,
        handle: ConnectionHandle,
        event: Event,
        catalog: &Catalog,
        disk: &mut DiskCtx<'_>,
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
                    disk.shared
                        .record_rejection(classify_quic_error(&reason), now);
                }
                self.clear_state();
            }
            Event::Stream(StreamEvent::Opened { dir: Dir::Bi }) => {
                while let Some(id) = self.connection.streams().accept(Dir::Bi) {
                    // @SECURITY Server connections drop 1-RTT packets during the handshake, so streams opened while
                    // handshaking arrived in 0-RTT
                    let is_early = self.connection.is_handshaking();
                    self.exchanges.insert(id, Exchange::new(is_early));
                    if disk.shared.should_pause_for_memory() {
                        self.pause_stream_read(id);
                    } else {
                        self.read_stream(handle, id, catalog, disk, now)?;
                    }
                }
            }
            Event::Stream(StreamEvent::Readable { id }) => {
                if disk.shared.should_pause_for_memory() {
                    self.pause_stream_read(id);
                } else {
                    self.read_stream(handle, id, catalog, disk, now)?;
                }
            }
            Event::Stream(StreamEvent::Writable { id }) => self.write_stream(handle, id, disk),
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
        disk: &mut DiskCtx<'_>,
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
            if let Some((slug, route)) = parsed.static_query {
                let peer = PeerTarget::Quic(handle, self.generation);
                let target = DiskTarget::Quic {
                    handle,
                    generation: self.generation,
                    stream_id: id,
                };
                self.disk_queue.start_open(
                    &mut self.exchanges,
                    peer,
                    target,
                    id,
                    slug,
                    route,
                    disk,
                );
            } else {
                self.write_stream(handle, id, disk);
            }
        }
        forget_if_done(&mut self.exchanges, id);
        Ok(())
    }

    fn write_stream(&mut self, handle: ConnectionHandle, id: StreamId, disk: &mut DiskCtx<'_>) {
        if let Some(exchange) = self.exchanges.get_mut(&id) {
            let mut send = self.connection.send_stream(id);
            // @INVARIANT `quinn-proto` emits `Writable` only after returning `Blocked`, so partial writes loop until `Blocked`
            loop {
                if exchange.outgoing[0].is_empty()
                    && exchange.outgoing[1].is_empty()
                    && let Some(response) = &mut exchange.response
                {
                    if !response.head.is_empty() {
                        exchange.outgoing[0] =
                            track_quic_bytes(mem::take(&mut response.head), &self.unacked_send);
                    }
                    let len = response.body.len().min(RESPONSE_CHUNK_SIZE);
                    if len > 0 {
                        exchange.outgoing[1] =
                            track_quic_bytes(response.body.split_to(len), &self.unacked_send);
                    }
                }
                if exchange.outgoing[0].is_empty() && exchange.outgoing[1].is_empty() {
                    let Some(response) = exchange.response.take() else {
                        break;
                    };
                    if response.is_fin {
                        match send.finish() {
                            Ok(()) => {}
                            Err(FinishError::Stopped(code)) => {
                                let _ = send.reset(code);
                                exchange.end_send();
                            }
                            Err(FinishError::ClosedStream) => exchange.end_send(),
                        }
                    }
                    break;
                }
                match send.write_chunks(&mut exchange.outgoing) {
                    Ok(_) => {}
                    Err(WriteError::Blocked) => {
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
        self.sync_memory();
        let peer = PeerTarget::Quic(handle, self.generation);
        let target = DiskTarget::Quic {
            handle,
            generation: self.generation,
            stream_id: id,
        };
        self.disk_queue
            .schedule_next_chunk(&mut self.exchanges, peer, target, id, disk);
        forget_if_done(&mut self.exchanges, id);
    }
}

#[rustfmt::skip]
struct TcpPeer {
    link               : TlsMux,
    exchanges          : HashMap<u32, Exchange>,
    disk_queue         : PeerDiskQueue<u32>,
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
        self.disk_queue.clear();
    }

    fn sync_memory(&mut self) {
        let mut extra_bytes = 0usize;
        for exchange in self.exchanges.values() {
            extra_bytes += exchange.request.capacity() + exchange.heap_response_bytes();
        }
        self.guard
            .sync_memory(self.link.buffered_bytes() + extra_bytes);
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

    fn finish_disk(&mut self, stream_id: u32, outcome: DiskOutcome) {
        let Some(exchange) = self.exchanges.get_mut(&stream_id) else {
            return;
        };
        if let Err(code) = exchange.finish_disk(outcome) {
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
        disk: &mut DiskCtx<'_>,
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
        disk: &mut DiskCtx<'_>,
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
        if let Some((slug, route)) = static_open {
            self.disk_queue.start_open(
                &mut self.exchanges,
                PeerTarget::Tcp(id),
                DiskTarget::Tcp { id, stream_id },
                stream_id,
                slug,
                route,
                disk,
            );
        }
        forget_if_done(&mut self.exchanges, stream_id);
        Ok(())
    }

    fn refill_responses(&mut self, id: TcpId, disk: &mut DiskCtx<'_>) -> bool {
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
                        mux.send_data(stream_id, chunk, send_fin);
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
                && matches!(exchange.static_flow, StaticFlow::Idle(_))
            {
                ready_streams.push(stream_id);
            }
        }
        for stream_id in ready_streams {
            self.disk_queue.schedule_next_chunk(
                &mut self.exchanges,
                PeerTarget::Tcp(id),
                DiskTarget::Tcp { id, stream_id },
                stream_id,
                disk,
            );
        }
        self.exchanges.retain(|_, exchange| !exchange.is_done());
        has_queued
    }
}

enum StaticFlow {
    None,
    PausedOpen { slug: Box<str>, route: Box<str> },
    InFlight,
    Idle(StaticReader),
    PausedRead(StaticReader),
}

#[rustfmt::skip]
struct Exchange {
    request         : Vec<u8>,
    received        : usize,
    expected_len    : Option<usize>,
    header_deadline : Option<Instant>,
    outgoing        : [Bytes; 2],
    is_early        : bool,
    is_read_paused  : bool,
    response        : Option<Response>,
    static_flow     : StaticFlow,
    stopped_code    : Option<VarInt>,
    is_recv_done    : bool,
    is_send_done    : bool,
}

impl Exchange {
    fn new(is_early: bool) -> Self {
        Self {
            request: Vec::new(),
            received: 0,
            expected_len: None,
            header_deadline: None,
            outgoing: [Bytes::new(), Bytes::new()],
            is_early,
            is_read_paused: false,
            response: None,
            static_flow: StaticFlow::None,
            stopped_code: None,
            is_recv_done: false,
            is_send_done: false,
        }
    }

    fn heap_response_bytes(&self) -> usize {
        self.response.as_ref().map_or(0, Response::heap_len)
    }

    fn defer_stop(&mut self, code: VarInt) -> bool {
        if !matches!(self.static_flow, StaticFlow::InFlight) {
            return false;
        }
        // Hold the stream slot until the in-flight disk operation finishes
        self.response = None;
        self.outgoing = [Bytes::new(), Bytes::new()];
        self.stopped_code = Some(code);
        true
    }

    fn finish_disk(&mut self, outcome: DiskOutcome) -> Result<bool, VarInt> {
        if self.is_send_done {
            return Ok(false);
        }
        if let Some(code) = self.stopped_code.take() {
            drop(outcome);
            self.end_send();
            return Err(code);
        }
        if !self.apply_disk_outcome(outcome) {
            self.end_send();
            return Err(VarInt::from_u32(ERR_CANCELLED));
        }
        Ok(true)
    }

    fn apply_disk_outcome(&mut self, outcome: DiskOutcome) -> bool {
        match outcome {
            DiskOutcome::Opened(Ok(opened)) => {
                let is_fin = opened.reader.is_none();
                self.static_flow = opened.reader.map_or(StaticFlow::None, StaticFlow::Idle);
                self.response = Some(Response::static_head(
                    opened.total_len,
                    opened.first_chunk,
                    is_fin,
                ));
                true
            }
            DiskOutcome::Opened(Err(StaticOpenError::NotFound)) => {
                self.static_flow = StaticFlow::None;
                self.response = Some(Response::gateway_error(TRANSPORT_ERR_NOT_FOUND));
                true
            }
            DiskOutcome::Opened(Err(StaticOpenError::Oversized)) => {
                self.static_flow = StaticFlow::None;
                self.response = Some(Response::gateway_error(TRANSPORT_ERR_OVERSIZED));
                true
            }
            DiskOutcome::Chunk(Ok((chunk, next_reader))) => {
                let is_fin = next_reader.is_none();
                self.static_flow = next_reader.map_or(StaticFlow::None, StaticFlow::Idle);
                self.response = Some(Response::static_chunk(chunk, is_fin));
                true
            }
            DiskOutcome::Chunk(Err(())) => false,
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
                Answer::Static { slug, route } => static_query = Some((slug, route)),
            }
        }
        let parsed = Parsed {
            stops_body: request.body_len > 0,
            static_query,
        };
        self.request = Vec::new();
        Ok(Some(parsed))
    }

    fn end_send(&mut self) {
        self.response = None;
        self.outgoing = [Bytes::new(), Bytes::new()];
        self.static_flow = StaticFlow::None;
        self.stopped_code = None;
        self.is_send_done = true;
    }

    fn is_done(&self) -> bool {
        self.is_send_done && self.is_recv_done
    }
}

struct Parsed {
    stops_body: bool,
    static_query: Option<(Box<str>, Box<str>)>,
}

enum Answer {
    Immediate(Response),
    Static { slug: Box<str>, route: Box<str> },
}

struct Response {
    head: Bytes,
    body: Bytes,
    is_heap: bool,
    is_fin: bool,
}

impl Response {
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
            is_heap: false,
            is_fin: true,
        }
    }

    fn static_head(total_len: u32, first_chunk: Bytes, is_fin: bool) -> Self {
        let header = ResponseHeader {
            outcome: OUTCOME_OK,
            reserved: 0,
            content_type: CONTENT_BYTES,
            code: 0,
            body_len_hint: total_len,
        };
        Self {
            head: header.to_le_bytes().to_vec().into(),
            body: first_chunk,
            is_heap: true,
            is_fin,
        }
    }

    fn static_chunk(chunk: Bytes, is_fin: bool) -> Self {
        Self {
            head: Bytes::new(),
            body: chunk,
            is_heap: true,
            is_fin,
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
            is_heap: false,
            is_fin: true,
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
            Some(_) => Answer::Static {
                slug: (*slug).into(),
                route: (*path).into(),
            },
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
