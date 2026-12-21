//! Sans-IO `nak/1` server state machine driving `quinn-proto` QUIC, the TLS-over-TCP credit mux and the plain sockets of
//! an `nakd --upstream` in front of a `Router` on one I/O thread.
//! Callers supply `now` on every event so tests can drive the core deterministically without sockets or timers.
#![forbid(unsafe_code)]

mod exchange;
mod gates;
mod gateway;
mod upstream_table;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::hash::{BuildHasherDefault, Hash};
use std::io::{self, ErrorKind, Write};
use std::mem;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use bytes::{Bytes, BytesMut};
use quinn_proto::{
    Connection, ConnectionError, ConnectionHandle, DatagramEvent, Dir, EcnCodepoint, Endpoint, EndpointConfig, Event,
    FinishError, Incoming, ReadError, StreamEvent, StreamId, Transmit, VarInt, WriteError,
};
use rustls::ServerConnection;

use nak_abi::delegation::NO_EXPIRATION_SECS;
use nak_abi::wire::{
    ERR_BODY_IGNORED, ERR_BUSY, ERR_CANCELLED, ERR_PROTOCOL, MAX_0RTT_REPLAY_BYTES, MUX_INITIAL_REQ_STREAM_CREDIT,
    MUX_MAX_STREAMS, OUTCOME_GATEWAY_ERROR, OUTCOME_OK, OUTCOME_RETRY_1RTT, ResponseHeader, TRANSPORT_ERR_BUSY,
    TRANSPORT_ERR_PROTOCOL_ERROR, TRANSPORT_ERR_TIMEOUT, TRANSPORT_ERR_UPSTREAM_UNAVAILABLE,
};
use nak_transport::{
    Clock, IDLE_TIMEOUT, MIN_SERVER_SEND_WINDOW, MuxError, MuxEvent, ServerSessionStore, TLS_MUX_SCRATCH_BYTES, TlsMux,
    TlsMuxError, build_server_quic_config, build_server_tls_config,
};

use crate::catalog::Catalog;
use crate::limits::clock::{WINDOW_LEN, calculate_boundary, calculate_window};
use crate::limits::{
    AddressValidation, AskId, BusyReason, GatePass, Grant, HANDSHAKE_TIMEOUT, HEADER_TIMEOUT, IpCounters, IpKey,
    LineTicket, MemoryGuard, PeerGuard, QuicDecision, Refusal, RejectionReason, RouterJobSlot, SharedLimits,
    TicketPlace, UPSTREAM_TIMEOUT,
};
use crate::request_log::{RequestLog, SendEnd};
use crate::router::{LeaseHandle, ReadyRouterRequest, Router, RouterJob};
use crate::startup::{BackendLimits, ServerSizing, Site};
use crate::static_files::{DiskRequest, StaticReader};
use crate::stream::StreamFeed;
use crate::sync::{AtomicBool, Receiver, Sender, TryRecvError, Waker};
use crate::upstream::{BodyProgress, PAST_BODY_TEXT, UpstreamAddress, Upstreams};

use exchange::{
    BodyFlow, Exchange, ExchangeMap, FeedError, IdHasher, Origin, PaceJudge, Violation, WireResponse,
    answer_gate_timeouts, calculate_counted_bytes, calculate_wire_version_reset, can_park_body, find_body_deadline,
    find_header_deadline, find_next_deadline, find_send_deadline, remove_if_done,
};
pub(crate) use gates::{Ask, Gate, PerGate};
use gates::{AskTest, PeerGates, try_pass, try_take_grant};
use gateway::GatewayPeer;
use upstream_table::{ConnPhase, DialState, Park, UpstreamConn, UpstreamEnd, UpstreamTable};

#[cfg(any(test, fuzzing))]
pub use exchange::fuzz::check_request_head;

pub(crate) const RESPONSE_CHUNK_BYTES: usize = 64 * 1024;
const LINK_WRITE_BUDGET: usize = 256 * 1024;
const MAX_ENDPOINT_REPLIES: usize = 512;
const INCOMING_BUFFER_BYTES: u64 = 2 * MAX_0RTT_REPLAY_BYTES as u64;
const INCOMING_MEMORY_DIVISOR: usize = 16;
const TIMER_FLOOR: Duration = Duration::from_millis(1);
const RESPONSE_BYTES: usize = size_of::<ResponseHeader>();
/// The allocation of `Bytes::from_owner` and the slot that `quinn-proto` or `TcpMux` keeps for each tracked chunk.
const TRACKED_CHUNK_OVERHEAD: usize = 128;
const MAX_DIAL_RETRY_DELAY: Duration = Duration::from_millis(250);
const QUIC_CRYPTO_ERROR_START: u64 = 0x0100;
const QUIC_CRYPTO_ERROR_END: u64 = 0x01FF;
/// The smallest upload window past `MUX_INITIAL_REQ_STREAM_CREDIT` whose `MAX_STREAM_DATA` `quinn-proto` sends at once,
/// since it sends one only for a raise of an eighth of the new window.
const MIN_RAISED_REQ_WINDOW: usize = (MUX_INITIAL_REQ_STREAM_CREDIT + MUX_INITIAL_REQ_STREAM_CREDIT / 7) as usize;
/// The bytes `quinn-proto` keeps for one packet in flight, its `SentPacket` with its share of the B-tree.
const SENT_PACKET_RECORD_BYTES: usize = 208;
/// The payload of a packet in flight that the charge of the records counts by, the smallest QUIC datagram.
const SENT_PACKET_PAYLOAD_BYTES: usize = 1200;

/// A stream socket of one I/O thread, a TLS mux of a client or a socket of the gateway, numbered by a counter that
/// does not reuse a value.
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct LinkId(pub(crate) usize);

/// A link that `accept_link` admitted, with the room of its first read.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) struct AcceptedLink {
    pub(crate) id: LinkId,
    pub(crate) read_room: usize,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum LinkState {
    Open(LinkRead),
    /// The socket blocked before the link wrote all it holds, so the link waits for its writable readiness.
    Blocked(LinkRead),
    /// The link was removed from the core and its socket closes.
    Closed,
}

/// The next read of a link that stays after a flush.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) struct LinkRead {
    /// The bytes the next read takes, `usize::MAX` on a TLS mux.
    pub(crate) room: usize,
    /// The room grew from zero, so the loop reads the link without waiting for its readiness.
    pub(crate) needs_read: bool,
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
pub(crate) enum ExchangeId {
    Quic {
        handle: ConnectionHandle,
        generation: u64,
        stream_id: StreamId,
    },
    /// A stream of a TLS mux, or a request of a socket of the gateway by its number, so a completion of an earlier
    /// request finds no exchange. Link ids only grow, so a late completion does not reach another socket.
    Link { id: LinkId, stream_id: u32 },
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum CallOp {
    Query,
    Action,
    Stream,
}

impl CallOp {
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Query => "QUERY",
            Self::Action => "ACTION",
            Self::Stream => "STREAM",
        }
    }
}

#[rustfmt::skip]
pub(crate) struct RequestHead {
    pub(crate) slug         : Box<str>,
    pub(crate) route        : Box<str>,
    pub(crate) meta         : Box<[u8]>,
    pub(crate) content_type : u16,
    pub(crate) is_0rtt      : bool,
    pub(crate) peer_ip      : IpAddr,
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
        exchange_id: ExchangeId,
        outcome: BodyOutcome,
    },
    Router {
        exchange_id: ExchangeId,
        outcome: BodyOutcome,
        reply: MemoryGuard,
    },
    /// The queue of an open stream took bytes after a drain to empty, or lost its writer.
    StreamReady(ExchangeId),
}

/// The channel of the I/O thread that handed out a job, with the `Waker` of its loop.
#[derive(Clone)]
pub(crate) struct CompletionSender {
    tx: Sender<Completion>,
    waker: Arc<Waker>,
    is_waiting: Option<Arc<AtomicBool>>,
}

impl CompletionSender {
    /// A sender that wakes its loop only while `is_waiting` is up, which the loop raises before it blocks.
    pub(crate) fn with_wait_flag(tx: Sender<Completion>, waker: Arc<Waker>, is_waiting: Arc<AtomicBool>) -> Self {
        Self {
            tx,
            waker,
            is_waiting: Some(is_waiting),
        }
    }

    pub(crate) fn send(&self, completion: Completion) {
        if self.tx.send(completion).is_err() {
            return;
        }
        let wakes = self
            .is_waiting
            .as_ref()
            .is_none_or(|is_waiting| is_waiting.swap(false, Ordering::SeqCst));
        if wakes {
            let _ = self.waker.wake();
        }
    }

    /// A sender that wakes its loop on every send, for the harness and the fuzz target.
    #[cfg(any(test, fuzzing))]
    pub(crate) fn new(tx: Sender<Completion>, waker: Arc<Waker>) -> Self {
        Self {
            tx,
            waker,
            is_waiting: None,
        }
    }
}

pub(crate) struct CompletionReceiver {
    rx: Receiver<Completion>,
    is_waiting: Arc<AtomicBool>,
}

impl CompletionReceiver {
    pub(crate) fn new(rx: Receiver<Completion>, is_waiting: Arc<AtomicBool>) -> Self {
        Self { rx, is_waiting }
    }

    /// Raises the wait flag and then hands `handle` what came before it went up, since those sends found the flag down
    /// and did not write a wake. Returns `true` when a completion came, with the flag down, so the next poll does not
    /// wait.
    pub(crate) fn take_before_wait(&self, mut handle: impl FnMut(Completion)) -> bool {
        self.is_waiting.swap(true, Ordering::SeqCst);
        let mut has_completed = false;
        while let Ok(completion) = self.rx.try_recv() {
            handle(completion);
            has_completed = true;
        }
        if has_completed {
            self.is_waiting.swap(false, Ordering::SeqCst);
        }
        has_completed
    }

    pub(crate) fn end_wait(&self) {
        // @INVARIANT Every write of the wait flag is a swap, so each one reads the write before it and a send that
        // found the flag down is ordered before the next `try_recv` whatever orderings the channel uses inside
        self.is_waiting.swap(false, Ordering::SeqCst);
    }

    pub(crate) fn try_recv(&self) -> Result<Completion, TryRecvError> {
        self.rx.try_recv()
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
    /// Unreadable static file or directory, reported as `NotFound` to the client and `file_error` in the request log.
    FileError,
    Aborted,
}

impl BodyOutcome {
    pub(crate) fn chunk_len(&self) -> usize {
        match self {
            Self::Head { chunk, .. } | Self::Chunk { chunk, .. } => chunk.len(),
            Self::Stream { .. } | Self::Failed(_) | Self::FileError | Self::Aborted => 0,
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

/// Shared endpoint, QUIC, TLS, routes, and admission state across server I/O threads.
#[rustfmt::skip]
#[derive(Clone)]
pub(crate) struct ServerConfigs {
    pub(crate) endpoint    : Arc<EndpointConfig>,
    pub(crate) public      : Option<PublicConfigs>,
    pub(crate) router      : Arc<Router>,
    pub(crate) upstreams   : Arc<Upstreams>,
    pub(crate) shared      : Arc<SharedLimits>,
    pub(crate) request_log : Option<Arc<RequestLog>>,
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
        let mut quic = build_server_quic_config(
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
        // @SECURITY Queued `Incoming` hold half-open slots, so `admit_quic` answers before `quinn` drops one with no
        // reply, and the bytes `quinn` buffers for them stay inside one sixteenth of `--max-memory` across the threads,
        // since its defaults of 10 MiB and 100 MiB sit outside it
        let retried_cap = shared.retried_cap();
        let memory_share = site.limits.max_memory_bytes / INCOMING_MEMORY_DIVISOR / sizing.io_workers.max(1);
        Arc::make_mut(&mut quic)
            .max_incoming(retried_cap + 1)
            .incoming_buffer_size(INCOMING_BUFFER_BYTES)
            .incoming_buffer_size_total(
                (retried_cap as u64 * INCOMING_BUFFER_BYTES)
                    .min(memory_share as u64)
                    .max(INCOMING_BUFFER_BYTES),
            );
        Ok(Self {
            endpoint: Arc::new(EndpointConfig::default()),
            public: Some(PublicConfigs { quic, tcp }),
            router,
            upstreams: site.upstreams.clone(),
            shared,
            request_log: None,
        })
    }

    /// The configs of a `Router` served as a backend, whose limits do not expire with a delegation, with the sizing
    /// that `ServerSizing::calculate_backend` gives its counts.
    pub(crate) fn build_backend(
        limits: BackendLimits,
        io_workers: usize,
        open_file_limit: Option<u64>,
        router_workers: usize,
        startup_secs: u64,
        router: Router,
    ) -> Result<BackendSetup, String> {
        router.validate_backend()?;
        let sizing = ServerSizing::calculate_backend(&limits, io_workers, open_file_limit, router_workers)?;
        let configs = Self {
            endpoint: Arc::new(EndpointConfig::default()),
            public: None,
            router: Arc::new(router),
            upstreams: Arc::default(),
            shared: SharedLimits::new(limits.server, &sizing, NO_EXPIRATION_SECS, startup_secs),
            request_log: None,
        };
        Ok(BackendSetup { configs, sizing })
    }
}

/// The configs of a `Router` served as a backend and the sizing they were built from.
pub(crate) struct BackendSetup {
    pub(crate) configs: ServerConfigs,
    pub(crate) sizing: ServerSizing,
}

/// The configs of a server that faces clients over QUIC and over a TLS mux on TCP. A server without them serves a
/// `Router` behind `nakd --upstream`, whose links are the sockets of the gateway.
#[derive(Clone)]
pub(crate) struct PublicConfigs {
    pub(crate) quic: Arc<quinn_proto::ServerConfig>,
    pub(crate) tcp: Arc<rustls::ServerConfig>,
}

#[rustfmt::skip]
pub(crate) struct ServerCore {
    backends           : Backends,
    public             : Option<PublicConfigs>,
    jobs               : JobQueues,

    endpoint           : Endpoint,
    quic               : HashMap<ConnectionHandle, QuicPeer, BuildHasherDefault<IdHasher>>,
    next_quic_gen      : u64,
    /// Active QUIC connections with pending transmits, rotated one batch per `poll_transmit` call for fairness.
    ready_quic         : VecDeque<(ConnectionHandle, u64)>,
    received_quic      : Vec<ConnectionHandle>,
    accept_queue       : VecDeque<QueuedIncoming>,

    links              : HashMap<LinkId, LinkPeer>,
    next_link_id       : usize,
    ready_links        : VecDeque<LinkId>,
    credit_paused      : BTreeSet<LinkId>,

    timers             : BTreeSet<(Instant, PeerId)>,
    endpoint_replies   : VecDeque<(Transmit, Vec<u8>)>,
    next_from_endpoint : bool,
    scratch            : Box<[u8]>,

    #[cfg(test)]
    quic_drives        : usize,
}

impl ServerCore {
    /// `allow_mtud` turns on MTU discovery, which needs UDP ports whose datagrams the kernel does not fragment.
    pub(crate) fn new(catalog: Arc<Catalog>, configs: &ServerConfigs, worker: usize, allow_mtud: bool) -> Self {
        Self {
            backends: Backends {
                catalog,
                router: configs.router.clone(),
                upstreams: configs.upstreams.clone(),
            },
            public: configs.public.clone(),
            jobs: JobQueues {
                shared: configs.shared.clone(),
                request_log: configs.request_log.clone(),
                worker,
                pending: VecDeque::new(),
                upstreams: UpstreamTable::default(),
                addresses: HashMap::new(),
                next_seq: 0,
                next_tick: None,
                last_tick_window: 0,
                last_look_window: 0,
                last_look_epoch: 0,
                router_jobs_out: Arc::new(AtomicUsize::new(0)),
                #[cfg(test)]
                tries: 0,
            },
            endpoint: Endpoint::new(
                configs.endpoint.clone(),
                configs.public.as_ref().map(|public| public.quic.clone()),
                allow_mtud,
                None,
            ),
            quic: HashMap::default(),
            next_quic_gen: 0,
            ready_quic: VecDeque::new(),
            received_quic: Vec::new(),
            accept_queue: VecDeque::new(),
            links: HashMap::new(),
            next_link_id: 0,
            ready_links: VecDeque::new(),
            credit_paused: BTreeSet::new(),
            timers: BTreeSet::new(),
            endpoint_replies: VecDeque::new(),
            next_from_endpoint: true,
            scratch: vec![0; TLS_MUX_SCRATCH_BYTES].into_boxed_slice(),
            #[cfg(test)]
            quic_drives: 0,
        }
    }

    pub(crate) fn shared(&self) -> &Arc<SharedLimits> {
        &self.jobs.shared
    }

    pub(crate) fn replace_catalog(&mut self, catalog: Arc<Catalog>) -> Arc<Catalog> {
        mem::replace(&mut self.backends.catalog, catalog)
    }

    pub(crate) fn poll_job(&mut self) -> Option<Job> {
        self.jobs.pending.pop_front()
    }

    pub(crate) fn has_router_jobs_out(&self) -> bool {
        self.jobs.router_jobs_out.load(Ordering::Relaxed) > 0
    }

    pub(crate) fn ready_links_len(&self) -> usize {
        self.ready_links.len()
    }

    pub(crate) fn has_ready_links(&self) -> bool {
        !self.ready_links.is_empty()
    }

    pub(crate) fn enqueue_link(&mut self, id: LinkId) {
        if let Some(link) = self.links.get_mut(&id)
            && !link.queued_flush
        {
            link.queued_flush = true;
            self.ready_links.push_back(id);
        }
    }

    /// Asserts after a flush that each link a loop holds keeps its peer here or its id on the ready queue, so the loop
    /// flushes a link whose peer went, reads `LinkState::Closed` and closes its socket.
    #[cfg(any(test, fuzzing))]
    pub(crate) fn check_links(&self, held: impl IntoIterator<Item = LinkId>) {
        for id in held {
            assert!(
                self.links.contains_key(&id) || self.ready_links.contains(&id),
                "{id:?} lost its peer and holds no place on the ready queue, so its socket stays in the loop"
            );
        }
    }

    /// Hands one datagram of a receive batch to its connection and marks that connection, so `drive_received` drives
    /// each connection of the batch once after its last datagram.
    pub(crate) fn receive_datagram(
        &mut self,
        now: Instant,
        remote: SocketAddr,
        local_ip: Option<IpAddr>,
        ecn: Option<EcnCodepoint>,
        data: BytesMut,
    ) {
        let mut buffer = Vec::new();
        match self.endpoint.handle(now, remote, local_ip, ecn, data, &mut buffer) {
            Some(DatagramEvent::NewConnection(incoming)) => {
                let ip_key = IpKey::from_ip(incoming.remote_address().ip());
                let validation = if !incoming.may_retry() {
                    AddressValidation::Retry
                } else if incoming.remote_address_validated() {
                    AddressValidation::Token
                } else {
                    AddressValidation::Unvalidated
                };
                let mut reply = Vec::new();
                match self.jobs.shared.admit_quic(ip_key, validation, now) {
                    QuicDecision::Accept(guard) => self.accept_queue.push_back(QueuedIncoming {
                        incoming,
                        guard,
                        ip_key,
                        handshake_deadline: now + HANDSHAKE_TIMEOUT,
                    }),
                    QuicDecision::Retry => {
                        if let Ok(transmit) = self.endpoint.retry(incoming, &mut reply) {
                            self.push_endpoint_reply(transmit, reply);
                        }
                    }
                    QuicDecision::Refuse(reason) => {
                        // A banked token from an earlier connection can be replayed from a spoofed source address
                        let ip = (validation == AddressValidation::Retry).then_some(ip_key);
                        self.jobs.record_rejection(reason, ip, now);
                        let transmit = self.endpoint.refuse(incoming, &mut reply);
                        self.push_endpoint_reply(transmit, reply);
                    }
                    QuicDecision::Ignore(reason) => {
                        self.jobs.record_rejection(reason, None, now);
                        self.endpoint.ignore(incoming);
                    }
                }
            }
            Some(DatagramEvent::ConnectionEvent(handle, event)) => {
                if let Some(peer) = self.quic.get_mut(&handle) {
                    peer.connection.handle_event(event);
                    self.enqueue_received(handle);
                }
            }
            Some(DatagramEvent::Response(transmit)) => {
                self.push_endpoint_reply(transmit, buffer);
            }
            None => {}
        }
    }

    pub(crate) fn drive_received(&mut self, now: Instant) {
        if self.received_quic.is_empty() {
            return;
        }
        let mut received = mem::take(&mut self.received_quic);
        for handle in received.drain(..) {
            if let Some(peer) = self.quic.get_mut(&handle) {
                peer.is_received = false;
            }
            self.drive_quic(handle, now, None);
        }
        self.received_quic = received;
        self.resume_memory_paused(now);
    }

    pub(crate) fn accept_queued(&mut self, now: Instant) {
        let Some(queued) = self.accept_queue.pop_front() else {
            return;
        };
        if now >= queued.handshake_deadline {
            drop(queued.guard);
            self.endpoint.ignore(queued.incoming);
            // The server held the connection in its queue, so its address did not cause the timeout
            self.jobs.record_rejection(RejectionReason::HandshakeTimeout, None, now);
        } else {
            self.accept_incoming(queued, now);
        }
    }

    pub(crate) fn has_queued_incoming(&self) -> bool {
        !self.accept_queue.is_empty()
    }

    #[cfg(test)]
    pub(crate) fn queued_incoming_len(&self) -> usize {
        self.accept_queue.len()
    }

    #[cfg(test)]
    pub(crate) fn handle_datagram(
        &mut self,
        now: Instant,
        remote: SocketAddr,
        local_ip: Option<IpAddr>,
        ecn: Option<EcnCodepoint>,
        data: BytesMut,
    ) {
        self.receive_datagram(now, remote, local_ip, ecn, data);
        while self.has_queued_incoming() {
            self.accept_queued(now);
        }
        self.drive_received(now);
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

    /// Admits the socket of a listener, a TLS connection of a client on a server that faces clients and a socket of the
    /// gateway on a `Router` served as a backend. A socket of a Unix listener comes without `remote`, and a server that
    /// faces clients drops a socket without `remote`.
    pub(crate) fn accept_link(&mut self, remote: Option<SocketAddr>, now: Instant) -> Option<AcceptedLink> {
        let admitted = match &self.public {
            Some(public) => {
                let remote = remote?;
                let tcp_config = public.tcp.clone();
                (self.jobs.shared.admit_tcp(IpKey::from_ip(remote.ip()), now))
                    .map(|guard| LinkKind::Mux(MuxPeer::new(tcp_config, guard, remote.ip(), now)))
            }
            None => (self.jobs.shared.admit_gateway()).map(|guard| LinkKind::Gateway(GatewayPeer::new(guard))),
        };
        let kind = match admitted {
            Ok(kind) => kind,
            Err(reason) => {
                let ip = remote.map(|remote| IpKey::from_ip(remote.ip()));
                self.jobs.record_rejection(reason, ip, now);
                return None;
            }
        };
        let id = LinkId(self.next_link_id);
        self.next_link_id += 1;
        let read_room = kind.calculate_read_room();
        self.links.insert(
            id,
            LinkPeer {
                queued_flush: false,
                armed_deadline: None,
                kind,
            },
        );
        self.sync_link_timer(id);
        Some(AcceptedLink { id, read_room })
    }

    /// Takes the bytes of a read of the link. Returns the room of its next read, or `None` once the link closes or
    /// waits for its flush to close.
    pub(crate) fn handle_link_bytes(&mut self, id: LinkId, bytes: &[u8], now: Instant) -> Option<usize> {
        let link = self.links.get_mut(&id)?;
        let taken = match &mut link.kind {
            LinkKind::Mux(peer) => {
                let is_open = peer.feed_tls(id, bytes, &self.backends, &mut self.jobs, &mut self.credit_paused, now);
                Ok(is_open.then_some(usize::MAX))
            }
            LinkKind::Gateway(peer) => peer
                .feed_bytes(id, bytes, &self.backends, &mut self.jobs, now)
                .map(|()| {
                    peer.sync_memory();
                    Some(peer.calculate_read_room())
                }),
        };
        let Ok(read_room) = taken else {
            self.jobs.record_rejection(RejectionReason::ProtocolError, None, now);
            self.close_link(id);
            self.resume_memory_paused(now);
            return None;
        };
        self.resume_memory_paused(now);
        self.sync_link_timer(id);
        self.enqueue_link(id);
        read_room
    }

    pub(crate) fn handle_link_eof(&mut self, id: LinkId, now: Instant) {
        self.remove_link(id);
        self.resume_memory_paused(now);
    }

    pub(crate) fn poll_ready_link(&mut self) -> Option<LinkId> {
        while let Some(id) = self.ready_links.pop_front() {
            match self.links.get_mut(&id) {
                Some(link) if link.queued_flush => {
                    link.queued_flush = false;
                    return Some(id);
                }
                Some(_) => {}
                // Yield the links that `close_link` removed so `IoLoop` closes and deregisters their socket
                None => return Some(id),
            }
        }
        None
    }

    /// Writes the pending bytes of the link into `socket`. A link that stays carries the room of its next read.
    pub(crate) fn poll_link_bytes(&mut self, id: LinkId, socket: &mut dyn Write, now: Instant) -> LinkState {
        let Some(link) = self.links.get_mut(&id) else {
            return LinkState::Closed;
        };
        link.queued_flush = false;
        // The drained parts of a stream that the peer could not take over drop after the peer counts their bytes
        let mut parts = Vec::new();
        let flush = match &mut link.kind {
            LinkKind::Mux(peer) => peer.flush_tls(
                id,
                socket,
                &mut self.scratch,
                &mut self.jobs,
                &mut self.credit_paused,
                &mut parts,
                now,
            ),
            LinkKind::Gateway(peer) => peer.flush(socket, &mut parts),
        };
        if flush.state == LinkState::Closed {
            self.remove_link(id);
        } else {
            if flush.needs_flush {
                self.enqueue_link(id);
            }
            self.sync_link_timer(id);
        }
        drop(parts);
        self.resume_memory_paused(now);
        flush.state
    }

    pub(crate) fn handle_completion(&mut self, completion: Completion, now: Instant) {
        match completion {
            Completion::Disk { exchange_id, outcome } => self.apply_completion(exchange_id, outcome, None, now),
            Completion::Router {
                exchange_id,
                outcome,
                reply,
            } => {
                let out = self.jobs.router_jobs_out.fetch_sub(1, Ordering::Relaxed);
                debug_assert!(out > 0, "a router completion without a job out");
                self.apply_completion(exchange_id, outcome, Some(reply), now)
            }
            Completion::StreamReady(exchange_id) => self.resume_stream(exchange_id, now),
        }
    }

    /// Returns `true` while queued upstream work or dropped exchange handles need a turn, including handles dropped
    /// during `flush_links` or `flush_udp`.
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
            return Some(UpstreamReady::Idle { id: idle.id, address });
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

    pub(crate) fn handle_upstream_connected(&mut self, id: UpstreamId, is_reused: bool, now: Instant) {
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
    pub(crate) fn handle_upstream_failed(&mut self, id: UpstreamId, error: &io::Error, now: Instant) {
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
            conn.write_error.clone().unwrap_or_else(|| error.to_string())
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
        if conn.is_parked_at_gate() {
            return 0;
        }
        let (exchange_id, has_read_pass) = (conn.exchange_id, conn.has_read_pass);
        let park = self.find_client_park(exchange_id, has_read_pass, now);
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
        let exchange_id = conn.exchange_id;
        if !conn.response.has_head() {
            if !conn.response.has_bytes()
                && conn
                    .request
                    .as_ref()
                    .is_some_and(|request| request.find_unsent().is_some())
            {
                conn.is_answered_mid_request = true;
            }
            let header = conn.response.feed_head(bytes);
            conn.free_written_request();
            self.jobs.upstreams.sync_deadline(id);
            match header {
                None => {}
                Some(Err(error)) => self.fail_upstream(
                    id,
                    TRANSPORT_ERR_PROTOCOL_ERROR,
                    format!("a response head with {error}"),
                    now,
                ),
                Some(Ok(header)) => self.answer_upstream_head(id, &header, now),
            }
        } else {
            conn.has_read_pass = false;
            let progress = conn.response.feed_body(bytes.len());
            self.jobs.upstreams.sync_deadline(id);
            match progress {
                BodyProgress::Chunk { len, is_end } => {
                    #[expect(clippy::indexing_slicing, reason = "feed_body returns at most bytes.len()")]
                    self.deliver_upstream(exchange_id, &bytes[..len], is_end);
                    if is_end {
                        self.end_upstream(id, UpstreamEnd::Exact, now);
                    } else {
                        self.flush_client(exchange_id, now, None);
                    }
                }
                BodyProgress::PastEnd { len } => {
                    #[expect(clippy::indexing_slicing, reason = "feed_body returns at most bytes.len()")]
                    self.deliver_upstream(exchange_id, &bytes[..len], true);
                    self.record_upstream_failure(id, PAST_BODY_TEXT, now);
                    self.end_upstream(id, UpstreamEnd::Done, now);
                }
                BodyProgress::PastCap => {
                    self.record_upstream_failure(id, "a response body past 512 MiB", now);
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
            let exchange_id = conn.exchange_id;
            self.deliver_upstream(exchange_id, &[], true);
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
        [peers, upstreams, self.jobs.next_tick].into_iter().flatten().min()
    }

    pub(crate) fn handle_timeout(&mut self, now: Instant) {
        // @INVARIANT `quinn-proto` advances `last_ack_eliciting` inside `poll_transmit`, so floor post-timeout deadlines
        // to `now + 1 ms` so each peer runs at most once per tick and blocked UDP sockets sleep between retries
        let floor = now.checked_add(TIMER_FLOOR);
        while let Some(&(at, peer_id)) = self.timers.first() {
            if at > now {
                break;
            }
            self.timers.pop_first();
            match peer_id {
                PeerId::Quic(handle, generation) => {
                    if let Some(peer) = self.quic.get_mut(&handle)
                        && peer.generation == generation
                    {
                        peer.armed_deadline = None;
                        if !peer.connection.is_closed() {
                            for timeout in answer_gate_timeouts(&mut peer.exchanges, &self.jobs.shared, now) {
                                if timeout.stops_body
                                    && let Some(exchange) = peer.exchanges.get_mut(&timeout.key)
                                    && !exchange.is_recv_done
                                {
                                    let _ = peer
                                        .connection
                                        .recv_stream(timeout.key)
                                        .stop(VarInt::from_u32(ERR_BODY_IGNORED));
                                    exchange.end_recv();
                                }
                                peer.write_stream(handle, timeout.key, &mut self.jobs, now, false);
                            }
                            if peer.handshake_deadline.is_some_and(|due| now >= due) {
                                peer.close_connection(now, ERR_PROTOCOL);
                                let ip = peer.guard.find_proven_ip();
                                self.jobs.record_rejection(RejectionReason::HandshakeTimeout, ip, now);
                            } else if find_header_deadline(&peer.exchanges).is_some_and(|due| now >= due) {
                                peer.close_connection(now, ERR_PROTOCOL);
                                let ip = peer.guard.find_proven_ip();
                                self.jobs.record_rejection(RejectionReason::HeaderTimeout, ip, now);
                            } else if find_body_deadline(&peer.exchanges).is_some_and(|due| now >= due) {
                                peer.close_connection(now, ERR_PROTOCOL);
                            } else if find_send_deadline(&peer.exchanges).is_some_and(|due| now >= due) {
                                peer.reset_stalled_sends(now);
                            }
                        }
                        peer.connection.handle_timeout(now);
                        self.drive_quic(handle, now, floor);
                    }
                }
                PeerId::Link(id) => self.handle_link_timeout(id, now),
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
        self.handle_tick(now, floor);
        self.resume_memory_paused_with_floor(now, floor);
    }

    pub(crate) fn resume_memory_paused(&mut self, now: Instant) {
        self.resume_memory_paused_with_floor(now, None);
    }

    pub(crate) fn apply_grants(&mut self, now: Instant) {
        self.apply_grants_with_floor(now, None);
    }

    fn handle_link_timeout(&mut self, id: LinkId, now: Instant) {
        let Some(link) = self.links.get_mut(&id) else {
            return;
        };
        link.armed_deadline = None;
        let timeout = match &mut link.kind {
            LinkKind::Mux(peer) => peer.handle_timeout(&self.jobs.shared, now),
            LinkKind::Gateway(peer) => peer.handle_timeout(&self.jobs.shared, now),
        };
        self.settle_link_timeout(id, timeout, now);
    }

    fn settle_link_timeout(&mut self, id: LinkId, timeout: LinkTimeout, now: Instant) {
        match timeout {
            LinkTimeout::Open { needs_flush } => {
                if needs_flush {
                    self.enqueue_link(id);
                }
                self.sync_link_timer(id);
            }
            LinkTimeout::Close(reason) => {
                if let Some(reason) = reason {
                    let ip = (self.links.get(&id)).and_then(|link| link.guard().find_proven_ip());
                    self.jobs.record_rejection(reason, ip, now);
                }
                self.close_link(id);
            }
        }
    }

    /// Applies a completion to its exchange. The peer takes over the count of a reply before it counts the reply, so
    /// the bytes count once and stay counted across the hand from the router thread.
    fn apply_completion(
        &mut self,
        exchange_id: ExchangeId,
        outcome: BodyOutcome,
        mut reply: Option<MemoryGuard>,
        now: Instant,
    ) {
        match exchange_id {
            ExchangeId::Quic {
                handle,
                generation,
                stream_id,
            } => {
                let is_live = match self.quic.get_mut(&handle) {
                    Some(peer) if peer.generation == generation && !peer.connection.is_closed() => {
                        if let Some(reply) = &mut reply {
                            peer.guard.absorb(reply);
                        }
                        peer.apply_body_outcome(handle, stream_id, outcome, &mut self.jobs, now);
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
            ExchangeId::Link { id, stream_id } => {
                let closes = match self.links.get_mut(&id).filter(|link| link.is_live()) {
                    Some(link) => {
                        if let Some(reply) = &mut reply {
                            link.guard_mut().absorb(reply);
                        }
                        let closes = match &mut link.kind {
                            LinkKind::Mux(peer) => {
                                peer.apply_body_outcome(stream_id, outcome);
                                false
                            }
                            LinkKind::Gateway(peer) => peer.apply_body_outcome(stream_id, outcome),
                        };
                        link.sync_memory();
                        drop(reply);
                        Some(closes)
                    }
                    None => {
                        drop(outcome);
                        drop(reply);
                        None
                    }
                };
                match closes {
                    Some(true) => self.close_link(id),
                    Some(false) => self.enqueue_link(id),
                    None => {}
                }
                self.resume_memory_paused(now);
            }
        }
    }

    fn resume_stream(&mut self, exchange_id: ExchangeId, now: Instant) {
        match exchange_id {
            ExchangeId::Quic {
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
            ExchangeId::Link { id, .. } => self.enqueue_link(id),
        }
    }

    /// Drains the passes that walks of other threads took for this thread, the asks that left the lines of their
    /// addresses and the addresses that a release let go, then walks the lines of the gates whose head belongs to this
    /// thread, again while a walk serves an ask, since a pass can start an ask at a gate walked before it.
    fn resume_memory_paused_with_floor(&mut self, now: Instant, floor: Option<Instant>) {
        loop {
            let has_granted = self.apply_grants_with_floor(now, floor);
            self.jobs.upstreams.drain_dropped(now);
            self.resume_addresses(now, floor);
            // @INVARIANT The next static chunk reads the rule of the gates, since a read on the whole counter closes a
            // cycle with the waiting opens that hold the counter at the cap while the open files wait for it
            let mut has_served = has_granted | self.walk_line(Gate::Read, now, floor);
            self.resume_credit_paused();
            for gate in [Gate::Open, Gate::Start, Gate::Upstream, Gate::Body] {
                has_served |= self.walk_line(gate, now, floor);
            }
            if !has_served {
                break;
            }
        }
    }

    /// Serves the heads of the line at `gate` while they pass, whatever their thread, from a head of this thread. A head
    /// of another thread passes into the mailbox of its thread, which is woken once after the walk. The walk collects
    /// what it serves and what its address holds under the lock and acts on them after it, and it installs the head it
    /// leaves. A head of another thread that its address refuses stays for its thread. Returns whether it served an ask.
    fn walk_line(&mut self, gate: Gate, now: Instant, floor: Option<Instant>) -> bool {
        let worker = self.jobs.worker;
        if self.jobs.shared.head_worker(gate) != worker {
            return false;
        }
        let shared = self.jobs.shared.clone();
        let mut passes = Vec::new();
        let mut held: Vec<Ask> = Vec::new();
        let mut owners: Vec<usize> = Vec::new();
        // @INVARIANT A large ask that this walk holds raises `idle_waiters` only after the lock drops, so the small asks
        // of its address on other threads stay in the line for their threads until then
        let mut idle_keys: Vec<IpKey> = Vec::new();
        let passing = {
            let mut line = shared.lock_line(gate);
            loop {
                let Some(head) = line.head() else {
                    break shared.install_head(gate, &line);
                };
                let ask = &head.payload;
                let (key, owner, id, exchange_id) = (head.key, ask.worker, ask.id, ask.exchange_id);
                if owner != worker && idle_keys.contains(&key) {
                    break shared.install_head(gate, &line);
                }
                self.jobs.count_try();
                debug_assert!(
                    owner != worker || !self.jobs.has_older_address_ask(key, gate, id.seq),
                    "a head of the line behind an older ask of its thread at its address"
                );
                let is_idle_ask = shared.needs_idle_address(gate, ask.test.read_need());
                let result = try_take_grant(&shared, &ask.test, ask.ip_counters.as_ref());
                if result.is_err()
                    && let Some(ip) = ask.ip_counters.clone()
                {
                    // A refused acquire took its count back without the lock, which the walk holds
                    shared.clear_stale_flag(&mut line, gate, &ip);
                }
                match result {
                    Ok(kind) => {
                        #[expect(clippy::expect_used, reason = "the head took its grant under the lock of its line")]
                        let ask = line
                            .pass_head(|ask| shared.read_in_flight(gate, ask))
                            .expect("a head that passed");
                        let ip_counters = ask.ip_counters;
                        let grant = Grant {
                            id,
                            exchange_id,
                            kind,
                            ip_counters,
                        };
                        if owner == worker {
                            passes.push(grant);
                            continue;
                        }
                        shared.post_grant(owner, grant);
                        if !owners.contains(&owner) {
                            owners.push(owner);
                        }
                    }
                    Err(Refusal::Address) if owner != worker => break shared.install_head(gate, &line),
                    Err(Refusal::Address) => {
                        if is_idle_ask {
                            idle_keys.push(key);
                        }
                        // Every ask of this thread at the address goes there with the head, in the order of arrival,
                        // so a younger one left in the line does not pass ahead of it once the address frees
                        let mut asks = line.remove_asks(key, |ask| ask.worker == worker);
                        asks.sort_by_key(|ask| ask.id.seq);
                        held.extend(asks);
                    }
                    Err(Refusal::Server) => match shared.install_head(gate, &line) {
                        Some(passing) if passing == worker => {}
                        passing => break passing,
                    },
                }
            }
        };
        if let Some(passing) = passing
            && passing != worker
            && !owners.contains(&passing)
        {
            shared.wake_worker(passing);
        }
        for owner in owners {
            shared.wake_worker(owner);
        }
        let has_served = !passes.is_empty();
        for grant in passes {
            self.apply_grant(grant, now, floor);
        }
        for ask in held {
            self.hold_at_address(ask);
        }
        has_served
    }

    fn apply_grants_with_floor(&mut self, now: Instant, floor: Option<Instant>) -> bool {
        let grants = self.jobs.shared.take_grants(self.jobs.worker);
        let has_served = !grants.is_empty();
        for grant in grants {
            self.apply_grant(grant, now, floor);
        }
        has_served
    }

    /// Serves a pass of the ask of `grant` when the ticket of its exchange still carries that ask, and releases its
    /// counts otherwise.
    fn apply_grant(&mut self, grant: Grant, now: Instant, floor: Option<Instant>) {
        let Grant {
            id,
            exchange_id,
            kind,
            ip_counters,
        } = grant;
        let pass = self.jobs.shared.create_pass(kind, ip_counters);
        if self
            .find_ticket_mut(exchange_id, id.gate)
            .is_some_and(|ticket| ticket.id() == id)
        {
            self.apply_pass(exchange_id, pass, now, floor);
        }
    }

    /// Applies a pass to the flow of its exchange, which defuses its ticket, and sends an answer or reads a promoted
    /// body in the same turn.
    fn apply_pass(&mut self, exchange_id: ExchangeId, pass: GatePass, now: Instant, floor: Option<Instant>) {
        let is_answer = matches!(pass, GatePass::StreamShareFull);
        let is_body = matches!(pass, GatePass::Body(_));
        match exchange_id {
            ExchangeId::Quic {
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
                if let Some(exchange) = peer.exchanges.get_mut(&stream_id) {
                    exchange.apply_gate_pass(pass, exchange_id, &mut self.jobs, now);
                }
                peer.sync_memory();
            }
            ExchangeId::Link { id, stream_id } => {
                let Some(link) = self.links.get_mut(&id).filter(|link| link.is_live()) else {
                    return;
                };
                if let Some(exchange) = link.exchanges_mut().get_mut(&stream_id) {
                    exchange.apply_gate_pass(pass, exchange_id, &mut self.jobs, now);
                }
                link.sync_memory();
            }
        }
        if is_answer {
            self.flush_client(exchange_id, now, floor);
        } else if is_body {
            self.resume_promoted_body(exchange_id, now, floor);
        }
    }

    /// Moves an ask of the head of the line of the server that its address refused, or that waits behind an older ask
    /// of its address, to the line of its address, with its `last_finish` kept, or back into the line of the server
    /// when the address lets it go on the second read. The `AskId` of an ask in the line is the id of its ticket.
    fn hold_at_address(&mut self, ask: Ask) {
        let Ask {
            id,
            exchange_id,
            test,
            ip_counters,
            ..
        } = ask;
        if self
            .find_ticket_mut(exchange_id, id.gate)
            .is_none_or(|ticket| ticket.id() != id)
        {
            return;
        }
        let place = self
            .jobs
            .place_ask(id, exchange_id, test, ip_counters.as_ref(), Refusal::Address);
        if let Some(ticket) = self.find_ticket_mut(exchange_id, id.gate) {
            ticket.move_to(place);
        }
    }

    /// Takes the asks that left the lines of addresses first, then tries each address that a release let go.
    fn resume_addresses(&mut self, now: Instant, floor: Option<Instant>) {
        let worker = self.jobs.worker;
        let mut keys = self.jobs.shared.take_ready_addresses(worker);
        if !self.jobs.addresses.is_empty() {
            for id in self.jobs.shared.take_dropped_asks(worker) {
                if self.jobs.remove_address_ask(id.key, id.gate, id.seq) {
                    keys.push(id.key);
                }
            }
        }
        keys.sort_unstable();
        keys.dedup();
        for key in keys {
            self.drain_address(key, now, floor);
        }
    }

    /// Tries the asks of one address per gate in order of arrival until the first that the address refuses again,
    /// with the bit of this thread set before that last read, and steps its paused TCP connections.
    fn drain_address(&mut self, key: IpKey, now: Instant, floor: Option<Instant>) {
        for gate in Gate::ALL {
            while let Some((seq, exchange_id)) = self.jobs.find_front_address_ask(key, gate) {
                let AddressTry::Held { is_behind_idle_waiter } =
                    self.try_address_ask(key, gate, seq, exchange_id, now, floor)
                else {
                    continue;
                };
                // @INVARIANT A small ask that its address refuses while a large ask of that address waits for it to go
                // idle passes only after that large ask, which passes only from here, so the large ask goes first
                let next = is_behind_idle_waiter
                    .then(|| self.find_idle_waiting_ask(key, gate))
                    .flatten();
                let Some((seq, exchange_id)) = next else {
                    break;
                };
                if matches!(
                    self.try_address_ask(key, gate, seq, exchange_id, now, floor),
                    AddressTry::Held { .. }
                ) {
                    break;
                }
            }
        }
        let paused = self
            .jobs
            .addresses
            .get_mut(&key)
            .map(|entry| mem::take(&mut entry.paused_mux))
            .unwrap_or_default();
        for id in paused {
            self.settle_mux_credit(id);
        }
        if self.jobs.addresses.get(&key).is_some_and(AddressEntry::is_empty) {
            self.jobs.addresses.remove(&key);
        }
    }

    fn try_address_ask(
        &mut self,
        key: IpKey,
        gate: Gate,
        seq: u64,
        exchange_id: ExchangeId,
        now: Instant,
        floor: Option<Instant>,
    ) -> AddressTry {
        let Some(Ask {
            id,
            test,
            ip_counters: Some(ip),
            ..
        }) = self.find_parked_ask(exchange_id, gate)
        else {
            self.jobs.remove_address_ask(key, gate, seq);
            return AddressTry::Moved;
        };
        self.jobs.count_try();
        let shared = self.jobs.shared.clone();
        let need = test.read_need();
        if !shared.has_ip_room(gate, need, &ip, Ordering::Relaxed) {
            let is_marked = self
                .find_ticket_mut(exchange_id, gate)
                .is_none_or(|ticket| ticket.place().waits_for_idle());
            if let Some(is_raised) = self.jobs.try_hold(gate, need, &ip, is_marked) {
                if is_raised && let Some(ticket) = self.find_ticket_mut(exchange_id, gate) {
                    ticket.move_to(TicketPlace::Address { waits_for_idle: true });
                }
                return AddressTry::Held {
                    is_behind_idle_waiter: !is_marked && !is_raised && shared.has_idle_waiters(&ip),
                };
            }
        }
        self.jobs.remove_address_ask(key, gate, seq);
        let refusal = if shared.line_count(gate) == 0 {
            match try_pass(&shared, &test, Some(&ip)) {
                Ok(pass) => {
                    self.apply_pass(exchange_id, pass, now, floor);
                    return AddressTry::Moved;
                }
                Err(refusal) => {
                    shared.settle_in_flight(gate, Some(&ip));
                    refusal
                }
            }
        } else {
            Refusal::Server
        };
        let place = self.jobs.place_ask(id, exchange_id, test, Some(&ip), refusal);
        if let Some(ticket) = self.find_ticket_mut(exchange_id, gate) {
            ticket.move_to(place);
        }
        if place.is_held() {
            return AddressTry::Held {
                is_behind_idle_waiter: !place.waits_for_idle() && shared.has_idle_waiters(&ip),
            };
        }
        AddressTry::Moved
    }

    fn find_idle_waiting_ask(&mut self, key: IpKey, gate: Gate) -> Option<(u64, ExchangeId)> {
        if gate != Gate::Start {
            return None;
        }
        let asks: Vec<(u64, ExchangeId)> = (self.jobs.addresses.get(&key)?.asks[gate].iter())
            .skip(1)
            .map(|(&seq, &exchange_id)| (seq, exchange_id))
            .collect();
        asks.into_iter().find(|&(_, exchange_id)| {
            self.find_ticket_mut(exchange_id, gate)
                .is_some_and(|ticket| ticket.place().waits_for_idle())
        })
    }

    /// Frees the connections in the credit pause once the counter is under the cap, the bit of this thread set before
    /// the read, and moves a connection still at the share of its address to the entry of its address.
    fn resume_credit_paused(&mut self) {
        if self.credit_paused.is_empty() {
            return;
        }
        self.jobs.shared.arm_credit_wait(self.jobs.worker);
        if self.jobs.shared.is_over_memory_cap() {
            return;
        }
        for id in mem::take(&mut self.credit_paused) {
            self.settle_mux_credit(id);
        }
    }

    fn settle_mux_credit(&mut self, id: LinkId) {
        if let Some(peer) = self.links.get_mut(&id).and_then(LinkPeer::mux_mut)
            && peer.settle_credit(id, &mut self.jobs, &mut self.credit_paused)
        {
            self.enqueue_link(id);
        }
    }

    /// At a new window it steps the clocks, asserts the aged asks and checks the heads of their gates, then looks at
    /// the exchanges while a clock runs, so the resume after it in `handle_timeout` serves in the same turn the asks
    /// that the look let pass.
    fn handle_tick(&mut self, now: Instant, floor: Option<Instant>) {
        let shared = &self.jobs.shared;
        let is_due = self.jobs.next_tick.is_some_and(|at| at <= now);
        let is_watching = shared.has_running_clock() && self.has_peer();
        if !is_due && !is_watching {
            return;
        }
        let started = shared.started();
        let window = calculate_window(started, now);
        let epoch = shared.clock_epoch();
        let needs_tick = window > self.jobs.last_tick_window;
        let needs_look = is_watching && (window > self.jobs.last_look_window || epoch != self.jobs.last_look_epoch);
        if !needs_tick && !needs_look && self.jobs.next_tick.is_some() {
            return;
        }
        let shared = shared.clone();
        let worker = self.jobs.worker;
        if needs_tick {
            shared.step_clocks(window);
            let parked = PerGate::from_fn(|gate| shared.parked_count(worker, gate) > 0);
            if parked.iter().any(|&is_parked| is_parked) {
                let demands = self.check_parked_asks(&parked, now, window);
                for gate in Gate::ALL {
                    if parked[gate]
                        && let Some(passing) = shared.check_head(gate, window, demands[gate])
                        && passing != worker
                    {
                        shared.wake_worker(passing);
                    }
                }
            }
            self.jobs.last_tick_window = window;
        }
        let is_watching = shared.has_running_clock() && self.has_peer();
        let epoch = shared.clock_epoch();
        if is_watching && (window > self.jobs.last_look_window || epoch != self.jobs.last_look_epoch) {
            self.judge_exchanges(now, floor, epoch != self.jobs.last_look_epoch);
            self.jobs.last_look_window = window;
            self.jobs.last_look_epoch = epoch;
        }
        let is_parked = Gate::ALL.into_iter().any(|gate| shared.parked_count(worker, gate) > 0);
        self.jobs.next_tick = (is_parked || is_watching).then(|| calculate_boundary(started, window));
    }

    fn has_peer(&self) -> bool {
        !self.quic.is_empty() || !self.links.is_empty()
    }

    fn check_parked_asks(&self, parked: &PerGate<bool>, now: Instant, window: u64) -> PerGate<Option<usize>> {
        let rules = self.jobs.shared.rules();
        let mut demands: PerGate<Option<usize>> = PerGate::default();
        let quic = self
            .quic
            .values()
            .filter(|peer| !peer.connection.is_closed())
            .flat_map(|peer| peer.exchanges.values().map(|exchange| (exchange, &peer.guard)));
        let links = self
            .links
            .values()
            .filter(|link| link.is_live())
            .flat_map(|link| link.exchanges().values().map(|exchange| (exchange, link.guard())));
        for (exchange, guard) in quic.chain(links) {
            let Some(ticket) = self.find_flow_ticket(exchange) else {
                continue;
            };
            let gate = ticket.id().gate;
            if !parked[gate] {
                continue;
            }
            let is_aged = now.saturating_duration_since(ticket.parked_at()) >= WINDOW_LEN;
            match ticket.place() {
                TicketPlace::Server(_) if is_aged => {
                    let need = exchange
                        .find_ask_test()
                        .map_or(0, |test| rules.calculate_server_need(gate, test.read_need()));
                    let demand = &mut demands[gate];
                    *demand = Some(demand.unwrap_or(0).saturating_add(need));
                }
                TicketPlace::Address { .. } => {
                    if let Some(test) = exchange.find_ask_test()
                        && let Some(ip) = guard.ip_counters()
                        && self
                            .jobs
                            .shared
                            .assert_address(gate, test.read_need(), ip, window, is_aged)
                    {
                        self.jobs.shared.add_ready_address(self.jobs.worker, ip.key);
                    }
                }
                TicketPlace::Server(_) | TicketPlace::Left => {}
            }
        }
        demands
    }

    fn judge_exchanges(&mut self, now: Instant, floor: Option<Instant>, is_fresh: bool) {
        let handles: Vec<ConnectionHandle> = self.quic.keys().copied().collect();
        for handle in handles {
            let Some(peer) = self.quic.get_mut(&handle) else {
                continue;
            };
            if peer.judge_exchanges(handle, &mut self.jobs, now, is_fresh) {
                self.drive_quic(handle, now, floor);
            }
        }
        let ids: Vec<LinkId> = self.links.keys().copied().collect();
        for id in ids {
            let Some(link) = self.links.get_mut(&id) else {
                continue;
            };
            let verdict = match &mut link.kind {
                LinkKind::Mux(peer) => peer.judge_exchanges(&self.jobs.shared, now, is_fresh),
                LinkKind::Gateway(peer) => peer.judge_exchanges(&self.jobs.shared, now, is_fresh),
            };
            if !matches!(verdict, LinkTimeout::Open { needs_flush: false }) {
                self.settle_link_timeout(id, verdict, now);
            }
        }
    }

    /// The ask of an exchange that waits at `gate`, read in one lookup of its exchange, or `None` when its peer or its
    /// exchange is gone.
    fn find_parked_ask(&self, exchange_id: ExchangeId, gate: Gate) -> Option<Ask> {
        let (exchange, guard) = match exchange_id {
            ExchangeId::Quic {
                handle,
                generation,
                stream_id,
            } => {
                let peer = self
                    .quic
                    .get(&handle)
                    .filter(|peer| peer.generation == generation && !peer.connection.is_closed())?;
                (peer.exchanges.get(&stream_id)?, &peer.guard)
            }
            ExchangeId::Link { id, stream_id } => {
                let link = self.links.get(&id).filter(|link| link.is_live())?;
                (link.exchanges().get(&stream_id)?, link.guard())
            }
        };
        let id = self.find_flow_ticket(exchange)?.id();
        (id.gate == gate).then_some(())?;
        Some(Ask {
            worker: self.jobs.worker,
            id,
            exchange_id,
            test: exchange.find_ask_test()?,
            ip_counters: guard.ip_counters().cloned(),
        })
    }

    fn find_flow_ticket<'a>(&'a self, exchange: &'a Exchange) -> Option<&'a LineTicket> {
        match &exchange.body_flow {
            BodyFlow::Upstream(handle) => match &self.jobs.upstreams.conns.get(&handle.id)?.park {
                Some(Park::Gate(ticket)) => Some(ticket),
                _ => None,
            },
            _ => exchange.ticket(),
        }
    }

    /// The ticket of an ask that waits at `gate`, inside the flow of its exchange or on its upstream socket at `Read`.
    fn find_ticket_mut(&mut self, exchange_id: ExchangeId, gate: Gate) -> Option<&mut LineTicket> {
        let exchange = match exchange_id {
            ExchangeId::Quic {
                handle,
                generation,
                stream_id,
            } => self
                .quic
                .get_mut(&handle)
                .filter(|peer| peer.generation == generation)?
                .exchanges
                .get_mut(&stream_id)?,
            ExchangeId::Link { id, stream_id } => self.links.get_mut(&id)?.exchanges_mut().get_mut(&stream_id)?,
        };
        if let BodyFlow::Upstream(handle) = &exchange.body_flow {
            let conn = self.jobs.upstreams.conns.get_mut(&handle.id)?;
            return match &mut conn.park {
                Some(Park::Gate(ticket)) if gate == Gate::Read => Some(ticket),
                _ => None,
            };
        }
        exchange.ticket_mut().filter(|ticket| ticket.id().gate == gate)
    }

    /// Resumes a body that the gate of bodies promoted. QUIC reads the bytes that `quinn-proto` held and drives the
    /// connection, so their window leaves in the same turn, and TCP returns the credit of the bytes it buffered.
    fn resume_promoted_body(&mut self, exchange_id: ExchangeId, now: Instant, floor: Option<Instant>) {
        match exchange_id {
            ExchangeId::Quic {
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
                if peer
                    .read_stream(handle, stream_id, &self.backends, &mut self.jobs, now)
                    .is_err()
                {
                    peer.close_connection(now, ERR_PROTOCOL);
                    let ip = peer.guard.find_proven_ip();
                    self.jobs.record_rejection(RejectionReason::ProtocolError, ip, now);
                }
                self.drive_quic(handle, now, floor);
            }
            ExchangeId::Link { id, stream_id } => {
                match self.links.get_mut(&id).map(|link| &mut link.kind) {
                    Some(LinkKind::Mux(peer)) if !peer.link.is_closing() => {
                        peer.resume_promoted_body(id, stream_id, &mut self.jobs, now);
                    }
                    Some(LinkKind::Gateway(peer)) => peer.resume_promoted_body(id, stream_id, &mut self.jobs, now),
                    Some(LinkKind::Mux(_)) | None => return,
                }
                self.sync_link_timer(id);
                self.enqueue_link(id);
            }
        }
    }

    fn accept_incoming(&mut self, queued: QueuedIncoming, now: Instant) {
        let QueuedIncoming {
            incoming,
            guard,
            ip_key,
            handshake_deadline,
        } = queued;
        let mut reply = Vec::new();
        match self.endpoint.accept(incoming, now, &mut reply, None) {
            Ok((handle, connection)) => {
                let generation = self.next_quic_gen;
                self.next_quic_gen += 1;
                self.quic.insert(
                    handle,
                    QuicPeer {
                        connection,
                        exchanges: ExchangeMap::default(),
                        gates: PeerGates::new(ip_key),
                        tracked_send: Arc::new(AtomicUsize::new(0)),
                        guard,
                        handshake_deadline: Some(handshake_deadline),
                        generation,
                        queued_tx: false,
                        is_received: false,
                        armed_deadline: None,
                        reset_in_flight: ResetInFlight::default(),
                    },
                );
                self.enqueue_received(handle);
            }
            Err(error) => {
                let ip = guard.find_proven_ip();
                drop(guard);
                self.jobs.record_rejection(classify_quic_error(&error.cause), ip, now);
                if let Some(transmit) = error.response {
                    self.push_endpoint_reply(transmit, reply);
                }
            }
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
        #[cfg(test)]
        {
            self.quic_drives += 1;
        }
        let max_send_window = self.jobs.shared.max_send_window();
        loop {
            {
                let Some(peer) = self.quic.get_mut(&handle) else {
                    return;
                };
                peer.size_send_window(max_send_window);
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
                        let ip = peer.guard.find_proven_ip();
                        self.jobs.record_rejection(RejectionReason::ProtocolError, ip, now);
                        break;
                    }
                }
                if peer.connection.is_closed() {
                    // @INVARIANT `quinn-proto 0.11.19` marks `is_closed()` true before `poll()` yields `ConnectionLost`
                    while let Some(event) = peer.connection.poll() {
                        match event {
                            // A client can acknowledge or stop a reply and close the connection in one UDP batch
                            Event::Stream(StreamEvent::Finished { id }) => peer.end_send(id, SendEnd::Finished),
                            Event::Stream(StreamEvent::Stopped { id, error_code }) => {
                                peer.end_send(id, SendEnd::Cancelled(error_code));
                            }
                            Event::ConnectionLost { reason } => {
                                if peer.guard.is_handshaking() {
                                    let ip = peer.guard.find_proven_ip();
                                    self.jobs.record_rejection(classify_quic_error(&reason), ip, now);
                                }
                                peer.clear_state();
                            }
                            _ => {}
                        }
                    }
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
                        self.timers.remove(&(at, PeerId::Quic(handle, removed.generation)));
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

    fn enqueue_received(&mut self, handle: ConnectionHandle) {
        if let Some(peer) = self.quic.get_mut(&handle)
            && !peer.is_received
        {
            peer.is_received = true;
            self.received_quic.push(handle);
        }
    }

    /// Closes a link that has no bytes left to write, outside the flush. Its peer goes at once and its id joins the
    /// ready queue, so the loop flushes it, reads `LinkState::Closed` and deregisters its socket.
    fn close_link(&mut self, id: LinkId) {
        if let Some(removed) = self.remove_link(id)
            && !removed.queued_flush
        {
            self.ready_links.push_back(id);
        }
    }

    /// Removes a link with its timer and the places of a TLS mux in the credit pause, so both lose the link when its
    /// peer goes.
    fn remove_link(&mut self, id: LinkId) -> Option<LinkPeer> {
        let removed = self.links.remove(&id)?;
        if let Some(at) = removed.armed_deadline {
            self.timers.remove(&(at, PeerId::Link(id)));
        }
        if let LinkKind::Mux(peer) = &removed.kind {
            self.credit_paused.remove(&id);
            let key = peer.gates.ip_key();
            if let Some(entry) = self.jobs.addresses.get_mut(&key) {
                entry.paused_mux.remove(&id);
                if entry.is_empty() {
                    self.jobs.addresses.remove(&key);
                }
            }
        }
        Some(removed)
    }

    /// Reads where a socket after its head waits for its read. A socket with the pass of `Read` reads one chunk
    /// without an ask, and every other read asks `Read` as a new arrival.
    fn find_client_park(&mut self, exchange_id: ExchangeId, has_read_pass: bool, now: Instant) -> Option<Park> {
        let (exchange, guard, gates) = match exchange_id {
            ExchangeId::Quic {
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
                (exchange, &peer.guard, &peer.gates)
            }
            ExchangeId::Link { id, stream_id } => {
                let Some(peer) = self.links.get_mut(&id).and_then(LinkPeer::mux_mut) else {
                    return Some(Park::Client);
                };
                if peer.link.is_closing() || peer.link.mux().queued_send_len(stream_id) > RESPONSE_BYTES {
                    return Some(Park::Client);
                }
                let exchange = peer.exchanges.get(&stream_id);
                (exchange, &peer.guard, &peer.gates)
            }
        };
        if exchange.is_none_or(Exchange::holds_response) {
            return Some(Park::Client);
        }
        if has_read_pass {
            return None;
        }
        let arrival = gates.arrive(AskTest::Read, exchange_id, guard, &mut self.jobs, now, |shared, ip| {
            shared.passes_memory_gates(ip)
        });
        arrival.err().map(Park::Gate)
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
        if conn.op == CallOp::Stream && header.outcome == OUTCOME_OK {
            conn.response.lift_cap();
        }
        conn.restart_clock(now);
        let exchange_id = conn.exchange_id;
        // Rewrite upstream `Busy` on an `ACTION` to `UpstreamUnavailable` so clients do not retry an action the upstream
        // may already have started
        let head = if conn.op == CallOp::Action
            && header.outcome == OUTCOME_GATEWAY_ERROR
            && header.code == TRANSPORT_ERR_BUSY
        {
            let relayed = ResponseHeader {
                code: TRANSPORT_ERR_UPSTREAM_UNAVAILABLE,
                ..*header
            };
            Bytes::copy_from_slice(&relayed.to_le_bytes())
        } else {
            Bytes::copy_from_slice(conn.response.head_bytes())
        };
        let is_end = conn.response.is_body_done();
        self.jobs.upstreams.sync_deadline(id);
        if let Some(exchange) = self.find_exchange(exchange_id) {
            exchange.install_counted_body(WireResponse::body_head(head, Bytes::new(), is_end));
        }
        if is_end {
            self.end_upstream(id, UpstreamEnd::Exact, now);
        } else {
            self.flush_client(exchange_id, now, None);
        }
    }

    fn deliver_upstream(&mut self, exchange_id: ExchangeId, chunk: &[u8], is_fin: bool) {
        if let Some(exchange) = self.find_exchange(exchange_id)
            && !exchange.is_send_done
        {
            debug_assert!(exchange.response.is_none(), "a read past a chunk the exchange holds");
            exchange.install_counted_body(WireResponse::body_chunk(Bytes::copy_from_slice(chunk), is_fin));
        }
    }

    fn find_exchange(&mut self, exchange_id: ExchangeId) -> Option<&mut Exchange> {
        match exchange_id {
            ExchangeId::Quic {
                handle,
                generation,
                stream_id,
            } => self
                .quic
                .get_mut(&handle)
                .filter(|peer| peer.generation == generation && !peer.connection.is_closed())?
                .exchanges
                .get_mut(&stream_id),
            ExchangeId::Link { id, stream_id } => self
                .links
                .get_mut(&id)
                .filter(|link| link.is_live())?
                .exchanges_mut()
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
                format!("a dial without a connection in {}s", HANDSHAKE_TIMEOUT.as_secs()),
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
            self.jobs.shared.record_upstream_failure(address, text.to_owned(), now);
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
        let exchange_id = conn.exchange_id;
        let handle = self.jobs.upstreams.insert(conn);
        if let Some(exchange) = self.find_exchange(exchange_id)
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
        let exchange_id = conn.exchange_id;
        let Some(exchange) = self.find_exchange(exchange_id) else {
            return;
        };
        if matches!(&exchange.body_flow, BodyFlow::Upstream(handle) if handle.id == id) {
            exchange.body_flow = BodyFlow::None;
        }
        match (reset, end) {
            (Some(_), _) => exchange.end_send(SendEnd::UpstreamLost),
            (None, UpstreamEnd::Error(code)) if !exchange.is_send_done => {
                exchange.response = Some(WireResponse::gateway_error(code));
            }
            _ => {}
        }
        match exchange_id {
            ExchangeId::Quic { handle, stream_id, .. } => {
                if let Some(peer) = self.quic.get_mut(&handle) {
                    if let Some(code) = reset {
                        let in_flight = (peer.exchanges.get(&stream_id)).map_or(0, Exchange::in_flight_len);
                        (peer.reset_in_flight).reset(&mut peer.connection, stream_id, code, in_flight);
                        remove_if_done(&mut peer.exchanges, stream_id);
                    } else {
                        peer.write_stream(handle, stream_id, &mut self.jobs, now, false);
                    }
                }
                self.drive_quic(handle, now, None);
            }
            ExchangeId::Link { id, stream_id } => {
                if let Some(link) = self.links.get_mut(&id) {
                    if let (Some(code), LinkKind::Mux(peer)) = (reset, &mut link.kind) {
                        peer.link.mux_mut().reset_send(stream_id, code.into_inner() as u32);
                        remove_if_done(&mut peer.exchanges, stream_id);
                    }
                    link.sync_memory();
                }
                self.enqueue_link(id);
            }
        }
    }

    fn flush_client(&mut self, exchange_id: ExchangeId, now: Instant, floor: Option<Instant>) {
        match exchange_id {
            ExchangeId::Quic {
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
            ExchangeId::Link { id, .. } => {
                if let Some(link) = self.links.get_mut(&id) {
                    link.sync_memory();
                }
                self.enqueue_link(id);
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
            is_open.then(|| find_next_deadline(&peer.exchanges)).flatten(),
        ]
        .into_iter()
        .flatten()
        .min();
        update_timer(
            &mut self.timers,
            &mut peer.armed_deadline,
            next,
            PeerId::Quic(handle, peer.generation),
        );
    }

    fn sync_link_timer(&mut self, id: LinkId) {
        let Some(link) = self.links.get_mut(&id) else {
            return;
        };
        let next = link.find_next_deadline();
        update_timer(&mut self.timers, &mut link.armed_deadline, next, PeerId::Link(id));
    }
}

impl Drop for ServerCore {
    /// Hands each queued attempt back to its `Endpoint`, since `quinn` warns of a leak for an `Incoming` that is dropped.
    fn drop(&mut self) {
        for queued in self.accept_queue.drain(..) {
            self.endpoint.ignore(queued.incoming);
        }
    }
}

struct QueuedIncoming {
    incoming: Incoming,
    guard: PeerGuard,
    ip_key: IpKey,
    handshake_deadline: Instant,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum PeerId {
    Quic(ConnectionHandle, u64),
    Link(LinkId),
}

/// The work of one I/O thread, with the lines of the addresses whose share holds its asks. `next_seq` numbers the
/// asks of the thread in order of arrival, and `next_tick` is the next boundary of `G` while an ask stays parked or a
/// clock runs.
#[rustfmt::skip]
struct JobQueues {
    shared           : Arc<SharedLimits>,
    request_log      : Option<Arc<RequestLog>>,
    worker           : usize,
    pending          : VecDeque<Job>,
    upstreams        : UpstreamTable,
    addresses        : HashMap<IpKey, AddressEntry>,
    next_seq         : u64,
    next_tick        : Option<Instant>,
    last_tick_window : u64,
    last_look_window : u64,
    last_look_epoch  : u64,
    router_jobs_out  : Arc<AtomicUsize>,
    #[cfg(test)]
    tries            : usize,
}

impl JobQueues {
    fn record_rejection(&self, reason: RejectionReason, ip: Option<IpKey>, now: Instant) {
        self.shared.record_rejection(self.worker, reason, ip, now);
    }

    fn count_request(&self) {
        self.shared.count_request(self.worker);
    }

    fn count_sent_bytes(&self, len: usize) {
        self.shared.count_sent_bytes(self.worker, len);
    }

    /// Numbers a new ask of this thread in order of arrival.
    fn create_ask_id(&mut self, gate: Gate, key: IpKey) -> AskId {
        let seq = self.next_seq;
        self.next_seq += 1;
        AskId { gate, key, seq }
    }

    fn enqueue_router_job(
        &mut self,
        start: ReadyRouterRequest,
        exchange_id: ExchangeId,
        slot: RouterJobSlot,
    ) -> LeaseHandle {
        let (job, lease) = start.into_job(exchange_id, slot, &self.router_jobs_out);
        self.pending.push_back(Job::Router(job));
        lease
    }

    /// Whether this thread holds an ask at `gate` of the address `key` that arrived before the ask `seq`, one
    /// `is_empty` of the map while the thread holds no ask at an address.
    fn has_older_address_ask(&self, key: IpKey, gate: Gate, seq: u64) -> bool {
        !self.addresses.is_empty()
            && self.addresses.get(&key).is_some_and(|entry| {
                entry.asks[gate]
                    .first_key_value()
                    .is_some_and(|(&oldest, _)| oldest < seq)
            })
    }

    /// Parks an ask that its arrival did not pass, and starts the tick of `G` with the first parked ask.
    fn park(
        &mut self,
        id: AskId,
        exchange_id: ExchangeId,
        test: AskTest,
        ip: Option<&Arc<IpCounters>>,
        refusal: Refusal,
        now: Instant,
    ) -> LineTicket {
        let started = self.shared.started();
        self.next_tick
            .get_or_insert_with(|| calculate_boundary(started, calculate_window(started, now)));
        let place = self.place_ask(id, exchange_id, test, ip, refusal);
        self.shared.create_ticket(self.worker, id, place, ip, now)
    }

    /// The place of an ask that its arrival or its try did not pass. An ask whose address holds an older ask at its
    /// gate waits behind it, whose front ask keeps the bit of the address set or its key in the list of ready
    /// addresses. An ask that its address refused and holds on the second read waits in the line of its address, and
    /// every other ask enters the line of the server.
    fn place_ask(
        &mut self,
        id: AskId,
        exchange_id: ExchangeId,
        test: AskTest,
        ip: Option<&Arc<IpCounters>>,
        refusal: Refusal,
    ) -> TicketPlace {
        if self.has_older_address_ask(id.key, id.gate, id.seq) {
            self.addresses.entry(id.key).or_default().asks[id.gate].insert(id.seq, exchange_id);
            return TicketPlace::Address { waits_for_idle: false };
        }
        let held = match ip {
            Some(ip) if refusal == Refusal::Address => self.try_hold_at_address(id, exchange_id, test.read_need(), ip),
            _ => None,
        };
        if let Some(waits_for_idle) = held {
            return TicketPlace::Address { waits_for_idle };
        }
        TicketPlace::Server(self.shared.enter_line(Ask {
            worker: self.worker,
            id,
            exchange_id,
            test,
            ip_counters: ip.cloned(),
        }))
    }

    /// Puts an ask in the line of its address and holds it there. Returns whether it waits for the address to go idle,
    /// and `None`, with the ask taken back, when the address lets it go.
    fn try_hold_at_address(
        &mut self,
        id: AskId,
        exchange_id: ExchangeId,
        need: usize,
        ip: &IpCounters,
    ) -> Option<bool> {
        self.addresses.entry(id.key).or_default().asks[id.gate].insert(id.seq, exchange_id);
        let held = self.try_hold(id.gate, need, ip, false);
        if held.is_none() {
            self.remove_address_ask(id.key, id.gate, id.seq);
        }
        held
    }

    /// Raises `idle_waiters` before the bit of this thread goes on the mask of the address, and both come before the
    /// second read, so a release between them wakes this thread.
    fn try_hold(&self, gate: Gate, need: usize, ip: &IpCounters, is_marked: bool) -> Option<bool> {
        let is_raised = !is_marked && self.shared.try_raise_idle_waiters(gate, need, ip);
        self.shared.arm_address_wait(ip, self.worker);
        if self.shared.has_ip_room(gate, need, ip, Ordering::SeqCst) {
            if is_raised {
                self.shared.drop_idle_waiter(ip);
            }
            return None;
        }
        Some(is_raised)
    }

    fn find_front_address_ask(&self, key: IpKey, gate: Gate) -> Option<(u64, ExchangeId)> {
        let (&seq, &exchange_id) = self.addresses.get(&key)?.asks[gate].first_key_value()?;
        Some((seq, exchange_id))
    }

    /// Takes one ask out of the line of its address, and the entry of the address once it is empty. Returns whether
    /// the entry still holds an ask.
    fn remove_address_ask(&mut self, key: IpKey, gate: Gate, seq: u64) -> bool {
        let Some(entry) = self.addresses.get_mut(&key) else {
            return false;
        };
        entry.asks[gate].remove(&seq);
        if entry.is_empty() {
            self.addresses.remove(&key);
            return false;
        }
        true
    }

    /// Counts a try of an ask for the rows that read how many asks a resume tries.
    fn count_try(&mut self) {
        #[cfg(test)]
        {
            self.tries += 1;
        }
    }
}

/// The asks this thread holds at one address per gate in order of arrival, and its TLS muxes whose credit is paused at
/// the share of that address.
#[derive(Default)]
struct AddressEntry {
    asks: PerGate<BTreeMap<u64, ExchangeId>>,
    paused_mux: BTreeSet<LinkId>,
}

impl AddressEntry {
    fn is_empty(&self) -> bool {
        self.paused_mux.is_empty() && self.asks.iter().all(BTreeMap::is_empty)
    }
}

enum AddressTry {
    Moved,
    Held { is_behind_idle_waiter: bool },
}

struct Backends {
    catalog: Arc<Catalog>,
    router: Arc<Router>,
    upstreams: Arc<Upstreams>,
}

// @WORKAROUND `quinn-proto 0.11.19` does not tell how many bytes of a stream wait for an acknowledgement, so each chunk
// counts itself until `quinn-proto` drops it. Remove `unacked_bytes` once it does.
// Breaks if `quinn-proto` copies the chunks it is given, which ends the counts early, so a peer that withholds its
// acknowledgements passes the memory limit and the send deadline.
// Could try `send_buffered` of quinn-rs/quinn#3036 for the memory, which counts the slices of the catalog too
struct TrackedBytes {
    bytes: Bytes,
    memory: Option<Arc<AtomicUsize>>,
    unacked_bytes: Option<Arc<AtomicUsize>>,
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
        if let Some(unacked) = &self.unacked_bytes {
            unacked.fetch_sub(self.bytes.len(), Ordering::Relaxed);
        }
    }
}

// @SECURITY Charge `memory_used` strictly on heap-owned headers and dynamic bodies so zero-copy `Catalog` slices cannot
// trip the memory cap, while counting the unacknowledged bytes of QUIC bodies on every stream to bound withheld-ACK stalls
fn track_bytes(bytes: Bytes, memory: Option<&Arc<AtomicUsize>>, unacked_bytes: Option<&Arc<AtomicUsize>>) -> Bytes {
    if bytes.is_empty() || (memory.is_none() && unacked_bytes.is_none()) {
        return bytes;
    }
    if let Some(counter) = memory {
        counter.fetch_add(bytes.len() + TRACKED_CHUNK_OVERHEAD, Ordering::Relaxed);
    }
    if let Some(unacked) = unacked_bytes {
        unacked.fetch_add(bytes.len(), Ordering::Relaxed);
    }
    Bytes::from_owner(TrackedBytes {
        bytes,
        memory: memory.cloned(),
        unacked_bytes: unacked_bytes.cloned(),
    })
}

#[rustfmt::skip]
struct QuicPeer {
    connection         : Connection,
    exchanges          : ExchangeMap<StreamId>,
    gates              : PeerGates,
    tracked_send       : Arc<AtomicUsize>,
    guard              : PeerGuard,
    handshake_deadline : Option<Instant>,
    generation         : u64,
    queued_tx          : bool,
    is_received        : bool,
    armed_deadline     : Option<Instant>,
    reset_in_flight    : ResetInFlight,
}

impl QuicPeer {
    fn close_connection(&mut self, now: Instant, code: u32) {
        self.connection.close(now, VarInt::from_u32(code), Bytes::new());
        self.clear_state();
    }

    fn clear_state(&mut self) {
        self.handshake_deadline = None;
        self.guard.finish_handshake();
        self.exchanges.clear();
        self.reset_in_flight.streams.clear();
    }

    /// A closed connection keeps the unacked chunks of its send buffers until `Drained`, so they stay counted through
    /// `tracked_send` after `clear_state` emptied the exchanges.
    fn sync_memory(&mut self) {
        let counted = calculate_counted_bytes(&self.exchanges);
        let send = (self.tracked_send.load(Ordering::Relaxed)).max(self.calculate_record_bytes());
        self.guard.sync_memory(counted.live + send, counted.waiting);
    }

    /// @SECURITY `quinn-proto` keeps a record of each packet in flight, which a zero-copy reply does not count, so a peer
    /// that grew its congestion window and stops acknowledging holds them past its send window. The records of the
    /// bytes past `MIN_SERVER_SEND_WINDOW` count, those of a stream the server reset included until the peer acknowledges
    /// the reset. An idle or acknowledged connection counts 0, since Cubic keeps its congestion window after a transfer.
    fn calculate_record_bytes(&mut self) -> usize {
        let live: usize = (self.exchanges.values()).map(Exchange::in_flight_len).sum();
        let reset = self.reset_in_flight.calculate_len(&mut self.connection);
        let window = self.connection.congestion_state().window() as usize;
        let in_flight = (live + reset).min(window);
        in_flight.saturating_sub(MIN_SERVER_SEND_WINDOW as usize) / SENT_PACKET_PAYLOAD_BYTES * SENT_PACKET_RECORD_BYTES
    }

    fn apply_body_outcome(
        &mut self,
        handle: ConnectionHandle,
        id: StreamId,
        outcome: BodyOutcome,
        jobs: &mut JobQueues,
        now: Instant,
    ) {
        let is_retry = outcome.is_retry_1rtt();
        let Some(exchange) = self.exchanges.get_mut(&id) else {
            return;
        };
        match exchange.apply_body_outcome(outcome) {
            Ok(true) => {
                if is_retry && !exchange.is_recv_done {
                    let _ = self.connection.recv_stream(id).stop(VarInt::from_u32(ERR_BODY_IGNORED));
                    exchange.end_recv();
                }
                self.write_stream(handle, id, jobs, now, false);
            }
            Ok(false) => {}
            Err(code) => {
                let in_flight = exchange.in_flight_len();
                (self.reset_in_flight).reset(&mut self.connection, id, code, in_flight);
                remove_if_done(&mut self.exchanges, id);
            }
        }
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
                if let Err(reason) = self.guard.admit_ip(self.gates.ip_key(), now) {
                    // The handshake proved the address that the guard could not claim
                    jobs.record_rejection(reason, Some(self.gates.ip_key()), now);
                    self.close_connection(now, ERR_PROTOCOL);
                }
            }
            Event::ConnectionLost { reason } => {
                if self.guard.is_handshaking() {
                    jobs.record_rejection(classify_quic_error(&reason), self.guard.find_proven_ip(), now);
                }
                self.clear_state();
            }
            Event::Stream(StreamEvent::Opened { dir: Dir::Bi }) => {
                while let Some(id) = self.connection.streams().accept(Dir::Bi) {
                    // @SECURITY Server connections drop 1-RTT packets during the handshake, so streams opened while
                    // handshaking arrived in 0-RTT
                    let is_early = self.connection.is_handshaking();
                    if is_early {
                        self.guard.bind_ip(self.gates.ip_key(), now);
                    }
                    // @SECURITY The window of a request half is granted at its open, so an address past its slots gets
                    // `Busy` before a byte of the stream is read
                    let Some(slot) = self.guard.try_take_request_window() else {
                        let _ = (self.connection.recv_stream(id)).stop(VarInt::from_u32(ERR_BODY_IGNORED));
                        let code = VarInt::from_u32(ERR_BUSY);
                        (self.reset_in_flight).reset(&mut self.connection, id, code, 0);
                        self.guard.record_busy(BusyReason::RequestWindow, now);
                        continue;
                    };
                    self.exchanges.insert(id, Exchange::new(is_early, slot));
                    self.read_stream(handle, id, backends, jobs, now)?;
                }
            }
            Event::Stream(StreamEvent::Readable { id }) => {
                self.read_stream(handle, id, backends, jobs, now)?;
            }
            Event::Stream(StreamEvent::Writable { id }) => {
                self.write_stream(handle, id, jobs, now, true);
            }
            Event::Stream(StreamEvent::Finished { id }) => {
                self.end_send(id, SendEnd::Finished);
                remove_if_done(&mut self.exchanges, id);
            }
            Event::Stream(StreamEvent::Stopped { id, error_code }) => {
                let mut in_flight = 0;
                if let Some(exchange) = self.exchanges.get_mut(&id) {
                    if exchange.defer_stop(error_code, &mut jobs.upstreams, now) {
                        return Ok(());
                    }
                    if exchange.is_receiving_body() && !exchange.is_recv_done {
                        let _ = self.connection.recv_stream(id).stop(VarInt::from_u32(ERR_BODY_IGNORED));
                        exchange.end_recv();
                    }
                    in_flight = exchange.in_flight_len();
                    exchange.end_send(SendEnd::Cancelled(error_code));
                }
                (self.reset_in_flight).reset(&mut self.connection, id, error_code, in_flight);
                // A `HEADERS` after the `STOP` in the same packet finds the socket slot of a stopped stream free
                jobs.upstreams.drain_dropped(now);
                remove_if_done(&mut self.exchanges, id);
            }
            _ => {}
        }
        Ok(())
    }

    fn end_send(&mut self, id: StreamId, end: SendEnd) {
        if let Some(exchange) = self.exchanges.get_mut(&id) {
            exchange.end_send(end);
        }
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
        let can_park = can_park_body(&self.exchanges, &id);
        if self.holds_parked_stream(id) {
            return Ok(());
        }
        let Some(exchange) = self.exchanges.get_mut(&id) else {
            return Ok(());
        };
        // `quinn-proto` gives `Opened` before `Stopped`, so a `STOP` in the packet of the head is read off the send half
        if exchange.expected_len.is_none() && matches!(self.connection.send_stream(id).stopped(), Ok(Some(_))) {
            exchange.is_send_done = true;
        }
        let exchange_id = ExchangeId::Quic {
            handle,
            generation: self.generation,
            stream_id: id,
        };
        let mut recv = self.connection.recv_stream(id);
        let Ok(mut chunks) = recv.read(true) else {
            return Ok(());
        };
        let mut parsed = None;
        let mut outcome = Ok(());
        let mut send_reset = None;
        loop {
            // @SECURITY A read stops at the end of the head, so a body byte leaves `quinn-proto` only after
            // `feed_bytes` reserved the body, and a body without room parks on both transports alike. A stream with a
            // parked body is not read until its promotion, since `Readable` fires for each later frame and a read there
            // would take the body without a reservation and return its credit
            match chunks.next(exchange.calculate_read_limit()) {
                Ok(Some(chunk)) => {
                    match exchange.feed_bytes(
                        &chunk.bytes,
                        Origin::Quic(peer_ip),
                        can_park,
                        backends,
                        &mut self.gates,
                        &mut self.guard,
                        exchange_id,
                        jobs,
                        now,
                    ) {
                        Ok(Some(taken)) if taken.stops_body || taken.is_parked => {
                            parsed = Some(taken);
                            break;
                        }
                        // An upload returns a second `Taken` when its body completes, after a first one without a start
                        Ok(Some(taken)) => parsed = Some(taken),
                        Ok(None) => {}
                        Err(error) => {
                            outcome = Err(error);
                            break;
                        }
                    }
                }
                Ok(None) => {
                    outcome = exchange.handle_recv_fin().map_err(FeedError::from);
                    break;
                }
                Err(ReadError::Blocked) => break,
                Err(ReadError::Reset(_)) => {
                    send_reset = exchange.handle_recv_reset();
                    break;
                }
            }
        }
        let _ = chunks.finalize();
        match outcome {
            Ok(()) => {}
            Err(FeedError::WireVersion) => {
                let _ = self.connection.recv_stream(id).stop(VarInt::from_u32(ERR_BODY_IGNORED));
                let code = VarInt::from_u32(calculate_wire_version_reset());
                (self.reset_in_flight).reset(&mut self.connection, id, code, 0);
                self.exchanges.remove(&id);
                self.guard.record_wire_version_refusal(now);
                return Ok(());
            }
            Err(FeedError::Violation) => return Err(Violation),
        }
        // @SECURITY `quinn-proto` rolls the window ahead of each read, so every read sets it to the credit of the exchange
        // less its bytes read, and `MAX_STREAM_DATA` stays at that credit from byte 0
        if !exchange.is_recv_done {
            let window = VarInt::from_u32(exchange.raise_request_window(MIN_RAISED_REQ_WINDOW));
            let _ = self.connection.recv_stream(id).set_window(window);
        }
        if let Some(code) = send_reset {
            let code = VarInt::from_u32(code);
            let in_flight = exchange.in_flight_len();
            (self.reset_in_flight).reset(&mut self.connection, id, code, in_flight);
        } else {
            exchange.arm_header_deadline(now);
        }
        if let Some(parsed) = parsed {
            if parsed.stops_body && !exchange.is_recv_done {
                let _ = self.connection.recv_stream(id).stop(VarInt::from_u32(ERR_BODY_IGNORED));
                exchange.end_recv();
            }
            let has_answer = self.gates.dispatch_start(
                &mut self.exchanges,
                &self.guard,
                exchange_id,
                id,
                parsed.start,
                jobs,
                now,
            );
            // The image of a Flight-1 leaves while the backend of its route runs
            if has_answer || parsed.has_lead {
                self.write_stream(handle, id, jobs, now, false);
            }
        }
        remove_if_done(&mut self.exchanges, id);
        Ok(())
    }

    /// Leaves the bytes of a stream with a parked body in `quinn-proto` and takes its reset only, since `Readable` fires
    /// for each later frame. Returns whether the stream holds a parked body.
    fn holds_parked_stream(&mut self, id: StreamId) -> bool {
        let Some(exchange) = self.exchanges.get_mut(&id) else {
            return false;
        };
        if !exchange.is_body_parked() {
            return false;
        }
        if let Ok(Some(_)) = self.connection.recv_stream(id).received_reset() {
            if let Some(code) = exchange.handle_recv_reset() {
                let code = VarInt::from_u32(code);
                let in_flight = exchange.in_flight_len();
                (self.reset_in_flight).reset(&mut self.connection, id, code, in_flight);
            }
            remove_if_done(&mut self.exchanges, id);
        }
        true
    }

    fn judge_exchanges(
        &mut self,
        handle: ConnectionHandle,
        jobs: &mut JobQueues,
        now: Instant,
        is_fresh: bool,
    ) -> bool {
        if self.connection.is_closed() {
            return false;
        }
        let ip = self.guard.ip_counters().cloned();
        let Some(mut judge) = PaceJudge::start(&mut self.exchanges, &jobs.shared, ip, now, is_fresh, |_, exchange| {
            exchange.unacked_len()
        }) else {
            return false;
        };
        let mut has_reset = false;
        while let Some(id) = judge.find_next_reset(&mut self.exchanges, &jobs.shared) {
            let Some(exchange) = self.exchanges.get_mut(&id) else {
                continue;
            };
            has_reset = true;
            let is_upload = exchange.is_uploading();
            if is_upload {
                exchange.answer_gate(TRANSPORT_ERR_BUSY);
            } else {
                let code = VarInt::from_u32(ERR_BUSY);
                let in_flight = exchange.in_flight_len();
                (self.reset_in_flight).reset(&mut self.connection, id, code, in_flight);
                if !exchange.defer_reset_in_flight(code) {
                    exchange.end_send(SendEnd::TooSlow);
                }
            }
            if !exchange.is_recv_done {
                let _ = self.connection.recv_stream(id).stop(VarInt::from_u32(ERR_BODY_IGNORED));
                exchange.end_recv();
            }
            if is_upload {
                self.write_stream(handle, id, jobs, now, false);
            }
            remove_if_done(&mut self.exchanges, id);
            self.sync_memory();
        }
        has_reset
    }

    /// Resets with `ERR_BUSY` each exchange whose send half stalled for `IDLE_TIMEOUT` while keeping the connection open
    /// for remaining exchanges.
    #[cold]
    fn reset_stalled_sends(&mut self, now: Instant) {
        let stalled: Vec<StreamId> = self
            .exchanges
            .iter()
            .filter(|(_, exchange)| exchange.send_deadline.is_some_and(|due| now >= due))
            .map(|(&id, _)| id)
            .collect();
        let code = VarInt::from_u32(ERR_BUSY);
        for id in stalled {
            let Some(exchange) = self.exchanges.get_mut(&id) else {
                continue;
            };
            let in_flight = exchange.in_flight_len();
            (self.reset_in_flight).reset(&mut self.connection, id, code, in_flight);
            if !exchange.defer_reset_in_flight(code) {
                exchange.end_send(SendEnd::TooSlow);
            }
            if !exchange.is_recv_done {
                let _ = self.connection.recv_stream(id).stop(VarInt::from_u32(ERR_BODY_IGNORED));
                exchange.end_recv();
            }
            remove_if_done(&mut self.exchanges, id);
        }
        self.sync_memory();
    }

    /// @SECURITY The send window is the one bound `quinn-proto` puts on the replies a connection buffers, so it follows
    /// twice the congestion window of the path. A half-open connection stays at `MIN_SERVER_SEND_WINDOW` at the most.
    /// Its congestion window grows by the ACKs of its handshake flight, a few KiB, since `quinn-proto` drops 1-RTT packets
    /// until the handshake completes. A peer that does not pass its memory gates keeps the floor.
    fn size_send_window(&mut self, max: u64) {
        let window = if self.guard.passes_memory_gates() {
            2 * self.connection.congestion_state().window()
        } else {
            0
        };
        let window = window.max(MIN_SERVER_SEND_WINDOW).min(max);
        self.connection.set_send_window(window);
    }

    fn refresh_send_deadlines(&mut self, now: Instant) {
        if self.connection.is_closed() {
            return;
        }
        for exchange in self.exchanges.values_mut() {
            let live = exchange.unacked_len();
            if live < exchange.last_unacked_bytes {
                exchange.send_deadline = Some(now + IDLE_TIMEOUT);
            }
            exchange.last_unacked_bytes = live;
            let is_holding_send = !exchange.is_send_done
                && (live > 0
                    || !exchange.outgoing[0].is_empty()
                    || !exchange.outgoing[1].is_empty()
                    || exchange.is_fin_queued);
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
            let mut reset = None;
            {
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
                        && let Some(response) = exchange.lead.as_mut().or(exchange.response.as_mut())
                    {
                        if !response.head.is_empty() {
                            if let Some(record) = &mut exchange.record {
                                record.record_head(&response.head, now);
                            }
                            exchange.outgoing[0] =
                                track_bytes(mem::take(&mut response.head), Some(&self.tracked_send), None);
                        }
                        if !response.body.is_empty() {
                            let unacked = exchange
                                .unacked_bytes
                                .get_or_insert_with(|| Arc::new(AtomicUsize::new(0)));
                            let chunk = response.split_chunk(&self.tracked_send, Some(unacked));
                            jobs.count_sent_bytes(chunk.len());
                            if let Some(record) = &mut exchange.record {
                                record.record_sent_bytes(chunk.len());
                            }
                            exchange.last_unacked_bytes += chunk.len();
                            exchange.handed_len += chunk.len();
                            exchange.outgoing[1] = chunk;
                        }
                    }
                    if exchange.outgoing[0].is_empty() && exchange.outgoing[1].is_empty() {
                        // A lead that ends without `FIN` gives its stream to the reply behind it
                        let Some(response) = exchange.lead.take().or_else(|| exchange.response.take()) else {
                            exchange.resume_upstream(&mut jobs.upstreams, now);
                            break;
                        };
                        if response.is_fin {
                            match send.finish() {
                                Ok(()) => exchange.is_fin_queued = true,
                                Err(FinishError::Stopped(code)) => {
                                    reset = Some((code, exchange.in_flight_len()));
                                    exchange.end_send(SendEnd::Cancelled(code));
                                    break;
                                }
                                Err(FinishError::ClosedStream) => {
                                    exchange.end_send(SendEnd::Lost);
                                    break;
                                }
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
                            reset = Some((code, exchange.in_flight_len()));
                            exchange.end_send(SendEnd::Cancelled(code));
                            break;
                        }
                        Err(WriteError::ClosedStream) => {
                            exchange.end_send(SendEnd::Lost);
                            break;
                        }
                    }
                }
            }
            if let Some((code, in_flight)) = reset {
                (self.reset_in_flight).reset(&mut self.connection, id, code, in_flight);
            }
        }
        let exchange_id = ExchangeId::Quic {
            handle,
            generation: self.generation,
            stream_id: id,
        };
        self.gates
            .schedule_next_chunk(&mut self.exchanges, &self.guard, exchange_id, id, jobs, now);
        self.sync_memory();
        remove_if_done(&mut self.exchanges, id);
    }
}

/// The streams the server reset with bytes in flight, with those bytes, until the peer acknowledges each reset.
#[derive(Default)]
struct ResetInFlight {
    streams: Vec<ResetStream>,
}

struct ResetStream {
    id: StreamId,
    in_flight: usize,
}

impl ResetInFlight {
    /// Resets the send half of `id` with `code` and keeps its `in_flight` bytes, up to `MUX_MAX_STREAMS` streams.
    fn reset(&mut self, connection: &mut Connection, id: StreamId, code: VarInt, in_flight: usize) {
        let is_reset = connection.send_stream(id).reset(code).is_ok();
        if is_reset && in_flight > 0 && self.streams.len() < MUX_MAX_STREAMS {
            self.streams.push(ResetStream { id, in_flight });
        }
    }

    /// The bytes in flight of the resets the peer has not acknowledged, since `quinn-proto` keeps a reset stream until
    /// then.
    fn calculate_len(&mut self, connection: &mut Connection) -> usize {
        (self.streams).retain(|stream| connection.send_stream(stream.id).priority().is_ok());
        self.streams.iter().map(|stream| stream.in_flight).sum()
    }
}

/// A stream socket in the core, with the flush flag and the armed deadline that every kind of link keeps.
struct LinkPeer {
    queued_flush: bool,
    armed_deadline: Option<Instant>,
    kind: LinkKind,
}

impl LinkPeer {
    /// Whether the link serves its exchanges, which a TLS mux stops once it closes and drains its alert or
    /// `close_notify`.
    fn is_live(&self) -> bool {
        match &self.kind {
            LinkKind::Mux(peer) => !peer.link.is_closing(),
            LinkKind::Gateway(_) => true,
        }
    }

    fn mux_mut(&mut self) -> Option<&mut MuxPeer> {
        match &mut self.kind {
            LinkKind::Mux(peer) => Some(peer),
            LinkKind::Gateway(_) => None,
        }
    }

    fn exchanges(&self) -> &ExchangeMap<u32> {
        match &self.kind {
            LinkKind::Mux(peer) => &peer.exchanges,
            LinkKind::Gateway(peer) => &peer.exchanges,
        }
    }

    fn exchanges_mut(&mut self) -> &mut ExchangeMap<u32> {
        match &mut self.kind {
            LinkKind::Mux(peer) => &mut peer.exchanges,
            LinkKind::Gateway(peer) => &mut peer.exchanges,
        }
    }

    fn guard(&self) -> &PeerGuard {
        match &self.kind {
            LinkKind::Mux(peer) => &peer.guard,
            LinkKind::Gateway(peer) => &peer.guard,
        }
    }

    fn guard_mut(&mut self) -> &mut PeerGuard {
        match &mut self.kind {
            LinkKind::Mux(peer) => &mut peer.guard,
            LinkKind::Gateway(peer) => &mut peer.guard,
        }
    }

    fn sync_memory(&mut self) {
        match &mut self.kind {
            LinkKind::Mux(peer) => peer.sync_memory(),
            LinkKind::Gateway(peer) => peer.sync_memory(),
        }
    }

    fn find_next_deadline(&self) -> Option<Instant> {
        match &self.kind {
            LinkKind::Mux(peer) => peer.find_next_deadline(),
            LinkKind::Gateway(peer) => peer.find_next_deadline(),
        }
    }
}

/// The kind of a link, chosen once in `accept_link` from the configs of the core. The state that only a TLS mux has,
/// its credit pause and its streams, is reached only through `Mux`.
enum LinkKind {
    Mux(MuxPeer),
    Gateway(GatewayPeer),
}

impl LinkKind {
    fn calculate_read_room(&self) -> usize {
        match self {
            Self::Mux(_) => usize::MAX,
            Self::Gateway(peer) => peer.calculate_read_room(),
        }
    }
}

/// What a write of a link leaves to the core.
struct LinkFlush {
    state: LinkState,
    /// The link joins the ready queue again, past its write budget or with records that a freed credit let out.
    needs_flush: bool,
}

impl LinkFlush {
    const CLOSED: Self = Self {
        state: LinkState::Closed,
        needs_flush: false,
    };
}

/// What a deadline of a link or a look of the pace judge leaves to the core.
enum LinkTimeout {
    /// The link stays, and joins the ready queue when `needs_flush` holds.
    Open { needs_flush: bool },
    /// The link closes through `close_link`, with the rejection it counts.
    Close(Option<RejectionReason>),
}

#[rustfmt::skip]
struct MuxPeer {
    link               : TlsMux,
    exchanges          : ExchangeMap<u32>,
    gates              : PeerGates,
    tracked_send       : Arc<AtomicUsize>,
    guard              : PeerGuard,
    remote_ip          : IpAddr,
    handshake_deadline : Option<Instant>,
}

impl MuxPeer {
    fn new(tcp_config: Arc<rustls::ServerConfig>, guard: PeerGuard, remote_ip: IpAddr, now: Instant) -> Self {
        #[expect(
            clippy::expect_used,
            reason = "build_server_tls_config builds a config that rustls accepts for a server connection"
        )]
        let tls =
            ServerConnection::new(tcp_config).expect("a config built by build_server_tls_config opens a connection");
        Self {
            link: TlsMux::new(tls, now),
            exchanges: ExchangeMap::default(),
            gates: PeerGates::new(IpKey::from_ip(remote_ip)),
            tracked_send: Arc::new(AtomicUsize::new(0)),
            guard,
            remote_ip,
            handshake_deadline: Some(now + HANDSHAKE_TIMEOUT),
        }
    }

    fn close(&mut self) {
        self.link.close();
        self.handshake_deadline = None;
        self.exchanges.clear();
    }

    fn sync_memory(&mut self) {
        let counted = calculate_counted_bytes(&self.exchanges);
        self.guard.sync_memory(
            self.link.buffered_bytes() + counted.live + self.tracked_send.load(Ordering::Relaxed),
            counted.waiting,
        );
    }

    fn find_header_deadline(&self) -> Option<Instant> {
        [self.find_partial_deadline(), find_header_deadline(&self.exchanges)]
            .into_iter()
            .flatten()
            .min()
    }

    /// The header deadline of request bytes that `TcpMux` holds before their stream has a whole head.
    fn find_partial_deadline(&self) -> Option<Instant> {
        self.link.partial_since().map(|since| since + HEADER_TIMEOUT)
    }

    fn find_next_deadline(&self) -> Option<Instant> {
        if self.link.is_closing() {
            return None;
        }
        [
            self.link.mux().poll_timeout(),
            self.link.write_stall_deadline(),
            self.handshake_deadline,
            self.find_partial_deadline(),
            find_next_deadline(&self.exchanges),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    /// Answers the gate timeouts and closes the link at a deadline of the handshake, a head, a body or a stalled
    /// write, or at a failed timeout of the mux. A closing mux waits for its flush.
    fn handle_timeout(&mut self, shared: &SharedLimits, now: Instant) -> LinkTimeout {
        if self.link.is_closing() {
            return LinkTimeout::Open { needs_flush: false };
        }
        let answered = answer_gate_timeouts(&mut self.exchanges, shared, now);
        for timeout in &answered {
            if timeout.stops_body
                && let Some(exchange) = self.exchanges.get_mut(&timeout.key)
                && !exchange.is_recv_done
            {
                self.link.mux_mut().stop_recv(timeout.key, ERR_BODY_IGNORED);
                exchange.end_recv();
            }
        }
        if self.handshake_deadline.is_some_and(|due| now >= due) {
            return LinkTimeout::Close(Some(RejectionReason::HandshakeTimeout));
        }
        if self.find_header_deadline().is_some_and(|due| now >= due) {
            return LinkTimeout::Close(Some(RejectionReason::HeaderTimeout));
        }
        if find_body_deadline(&self.exchanges).is_some_and(|due| now >= due)
            || self.link.write_stall_deadline().is_some_and(|due| now >= due)
        {
            return LinkTimeout::Close(None);
        }
        let Ok(has_stalled) = self.link.mux_mut().handle_timeout(now) else {
            return LinkTimeout::Close(None);
        };
        if has_stalled {
            self.end_stalled_sends();
        }
        LinkTimeout::Open {
            needs_flush: !answered.is_empty() || has_stalled,
        }
    }

    /// Feeds the TLS bytes of a read into the mux and takes the events they complete, with the credit paused before
    /// and after them while memory is over a share. Returns whether the mux stays open.
    fn feed_tls(
        &mut self,
        id: LinkId,
        bytes: &[u8],
        backends: &Backends,
        jobs: &mut JobQueues,
        credit_paused: &mut BTreeSet<LinkId>,
        now: Instant,
    ) -> bool {
        self.pause_credit(id, jobs, credit_paused);
        let mut events = Vec::new();
        let fed = self.link.feed_tls(bytes, now, &mut events);
        if self.link.is_ready() {
            self.handshake_deadline = None;
        }
        // @SECURITY A stream stopped in the batch that opened it or completed its head costs the parse of its head
        // and no start, as on QUIC, where the reset and the `STOP` reach the core before the head
        let stopped: Option<HashSet<u32>> = events
            .iter()
            .any(|event| matches!(event, MuxEvent::Stopped { .. }))
            .then(|| {
                events
                    .iter()
                    .filter_map(|event| match event {
                        MuxEvent::Stopped { stream_id, .. } => Some(*stream_id),
                        _ => None,
                    })
                    .collect()
            });
        let mut has_violation = false;
        for event in events {
            if self
                .handle_event(id, event, stopped.as_ref(), backends, jobs, now)
                .is_err()
            {
                self.close();
                jobs.record_rejection(RejectionReason::ProtocolError, self.guard.find_proven_ip(), now);
                has_violation = true;
                break;
            }
        }
        if !has_violation {
            match fed {
                Ok(()) => {}
                // rustls already queued the fatal alert record, which flushes on the next poll without sending close_notify
                Err(TlsMuxError::Tls(_)) => {
                    self.exchanges.clear();
                    jobs.record_rejection(RejectionReason::TlsOrAlpn, self.guard.find_proven_ip(), now);
                }
                Err(TlsMuxError::NoApplicationProtocol) => {
                    self.close();
                    jobs.record_rejection(RejectionReason::TlsOrAlpn, self.guard.find_proven_ip(), now);
                }
                Err(TlsMuxError::Mux(MuxError::Protocol(_))) => {
                    self.close();
                    jobs.record_rejection(RejectionReason::ProtocolError, self.guard.find_proven_ip(), now);
                }
                Err(_) => self.close(),
            }
        }
        self.sync_memory();
        self.pause_credit(id, jobs, credit_paused);
        !self.link.is_closing()
    }

    /// Writes the TLS records of the responses until the socket blocks, the responses run out or the write budget is
    /// spent.
    fn flush_tls(
        &mut self,
        id: LinkId,
        socket: &mut dyn Write,
        scratch: &mut [u8],
        jobs: &mut JobQueues,
        credit_paused: &mut BTreeSet<LinkId>,
        parts: &mut Vec<MemoryGuard>,
        now: Instant,
    ) -> LinkFlush {
        if !self.link.is_closing() {
            self.refill_responses(id, jobs, parts, now);
            self.sync_memory();
        }
        let mut hit_budget = false;
        let mut budget_left = LINK_WRITE_BUDGET;
        let written = loop {
            match self.link.write_tls_bounded(scratch, socket, now, &mut budget_left) {
                Ok(true) => {
                    hit_budget = true;
                    break Ok(());
                }
                Ok(false) => {
                    self.sync_memory();
                    if self.link.is_closing() || !self.refill_responses(id, jobs, parts, now) {
                        break Ok(());
                    }
                    self.sync_memory();
                    if budget_left == 0 {
                        hit_budget = true;
                        break Ok(());
                    }
                }
                Err(error) => break Err(error),
            }
        };
        let read = LinkRead {
            room: usize::MAX,
            needs_read: false,
        };
        // @SECURITY Drop closing connections immediately if the socket blocks or errors so a stalled peer cannot pin state
        let state = match written {
            Ok(()) if !self.link.is_closing() => LinkState::Open(read),
            Err(error) if error.kind() == ErrorKind::WouldBlock && !self.link.is_closing() => LinkState::Blocked(read),
            _ => return LinkFlush::CLOSED,
        };
        self.sync_memory();
        let needs_settle = self.pause_credit(id, jobs, credit_paused);
        LinkFlush {
            state,
            needs_flush: (hit_budget && matches!(state, LinkState::Open(_))) || needs_settle,
        }
    }

    /// Pauses the credit of the mux while memory is over a share and settles where it waits. Returns whether the mux
    /// holds bytes to write once its credit is free again.
    fn pause_credit(&mut self, id: LinkId, jobs: &mut JobQueues, credit_paused: &mut BTreeSet<LinkId>) -> bool {
        if self.link.is_closing() || self.link.mux().is_credit_paused() || !self.guard.should_pause_for_memory() {
            return false;
        }
        self.link.mux_mut().set_credit_paused(true);
        self.settle_credit(id, jobs, credit_paused)
    }

    /// Puts a TCP connection whose credit is paused where it waits, in `credit_paused` at the cap or in the entry of
    /// its address at its share, each after the bit of this thread and a second read, and frees it otherwise. Returns
    /// whether the freed mux holds bytes to write.
    fn settle_credit(&mut self, id: LinkId, jobs: &mut JobQueues, credit_paused: &mut BTreeSet<LinkId>) -> bool {
        if self.link.is_closing() || !self.link.mux().is_credit_paused() {
            return false;
        }
        let worker = jobs.worker;
        jobs.count_try();
        let shared = &jobs.shared;
        if shared.is_over_memory_cap() {
            shared.arm_credit_wait(worker);
            if shared.is_over_memory_cap() {
                credit_paused.insert(id);
                return false;
            }
        }
        if let Some(ip) = self.guard.ip_counters()
            && shared.is_ip_over_memory(ip)
        {
            shared.arm_address_wait(ip, worker);
            if shared.is_ip_over_memory(ip) {
                let key = self.gates.ip_key();
                jobs.addresses.entry(key).or_default().paused_mux.insert(id);
                return false;
            }
        }
        let mux = self.link.mux_mut();
        mux.set_credit_paused(false);
        let now = mux.last_activity();
        for (&stream_id, exchange) in &mut self.exchanges {
            if exchange.expected_len.is_some() && !exchange.is_recv_done && !exchange.is_body_parked() {
                let window = exchange.raise_request_window(0);
                mux.handle_bytes_consumed(stream_id, 0, window, false, now);
            }
        }
        self.link.mux().has_pending_write()
    }

    fn apply_body_outcome(&mut self, stream_id: u32, outcome: BodyOutcome) {
        let Some(exchange) = self.exchanges.get_mut(&stream_id) else {
            return;
        };
        let is_retry = outcome.is_retry_1rtt();
        match exchange.apply_body_outcome(outcome) {
            Ok(true) if is_retry && !exchange.is_recv_done => {
                self.link.mux_mut().stop_recv(stream_id, ERR_BODY_IGNORED);
                exchange.end_recv();
            }
            Ok(_) => {}
            Err(code) => {
                self.link.mux_mut().reset_send(stream_id, code.into_inner() as u32);
                remove_if_done(&mut self.exchanges, stream_id);
            }
        }
    }

    // @INVARIANT Partial request headers stay unconsumed in `TcpMux` against the initial window of their stream until parsed
    fn handle_event(
        &mut self,
        id: LinkId,
        event: MuxEvent,
        stopped: Option<&HashSet<u32>>,
        backends: &Backends,
        jobs: &mut JobQueues,
        now: Instant,
    ) -> Result<(), Violation> {
        match event {
            MuxEvent::Headers { stream_id, payload } => {
                let Some(slot) = self.guard.try_take_request_window() else {
                    let mux = self.link.mux_mut();
                    mux.stop_recv(stream_id, ERR_BODY_IGNORED);
                    mux.reset_send(stream_id, ERR_BUSY);
                    self.guard.record_busy(BusyReason::RequestWindow, now);
                    return Ok(());
                };
                let mut exchange = Exchange::new(false, slot);
                exchange.is_send_done = stopped.is_some_and(|ids| ids.contains(&stream_id));
                self.exchanges.insert(stream_id, exchange);
                self.feed_bytes(id, stream_id, &payload, backends, jobs, now)?;
            }
            MuxEvent::Data { stream_id, payload } => {
                if let Some(exchange) = self.exchanges.get_mut(&stream_id)
                    && exchange.expected_len.is_none()
                    && stopped.is_some_and(|ids| ids.contains(&stream_id))
                {
                    exchange.is_send_done = true;
                }
                self.feed_bytes(id, stream_id, &payload, backends, jobs, now)?;
            }
            MuxEvent::Fin { stream_id } => {
                let Some(exchange) = self
                    .exchanges
                    .get_mut(&stream_id)
                    .filter(|exchange| !exchange.is_recv_done)
                else {
                    return Ok(());
                };
                exchange.handle_recv_fin()?;
                remove_if_done(&mut self.exchanges, stream_id);
            }
            MuxEvent::Reset { stream_id, .. } => {
                let Some(exchange) = self.exchanges.get_mut(&stream_id) else {
                    return Ok(());
                };
                if let Some(code) = exchange.handle_recv_reset() {
                    self.link.mux_mut().reset_send(stream_id, code);
                }
                remove_if_done(&mut self.exchanges, stream_id);
            }
            MuxEvent::Stopped { stream_id, code } => {
                if let Some(exchange) = self.exchanges.get_mut(&stream_id) {
                    if exchange.defer_stop(VarInt::from_u32(code), &mut jobs.upstreams, now) {
                        return Ok(());
                    }
                    if exchange.is_receiving_body() && !exchange.is_recv_done {
                        self.link.mux_mut().stop_recv(stream_id, ERR_BODY_IGNORED);
                        exchange.end_recv();
                    }
                    exchange.end_send(SendEnd::Cancelled(VarInt::from_u32(code)));
                }
                self.link.mux_mut().reset_send(stream_id, code);
                jobs.upstreams.drain_dropped(now);
                remove_if_done(&mut self.exchanges, stream_id);
            }
        }
        Ok(())
    }

    fn feed_bytes(
        &mut self,
        id: LinkId,
        stream_id: u32,
        bytes: &[u8],
        backends: &Backends,
        jobs: &mut JobQueues,
        now: Instant,
    ) -> Result<(), Violation> {
        let can_park = can_park_body(&self.exchanges, &stream_id);
        let mux = self.link.mux_mut();
        // A refused head keeps its exchange until its answer leaves, so its later bytes in the batch read as on a
        // forgotten stream
        let Some(exchange) = self
            .exchanges
            .get_mut(&stream_id)
            .filter(|exchange| !exchange.is_recv_done)
        else {
            mux.handle_bytes_consumed(stream_id, bytes.len() as u32, MUX_INITIAL_REQ_STREAM_CREDIT, false, now);
            return Ok(());
        };
        let was_parsed = exchange.expected_len.is_some();
        let fed = exchange.feed_bytes(
            bytes,
            Origin::Tcp(self.remote_ip),
            can_park,
            backends,
            &mut self.gates,
            &mut self.guard,
            ExchangeId::Link { id, stream_id },
            jobs,
            now,
        );
        let taken = match fed {
            Ok(taken) => taken,
            Err(FeedError::WireVersion) => {
                mux.stop_recv(stream_id, ERR_BODY_IGNORED);
                mux.reset_send(stream_id, calculate_wire_version_reset());
                self.exchanges.remove(&stream_id);
                self.guard.record_wire_version_refusal(now);
                return Ok(());
            }
            Err(FeedError::Violation) => return Err(Violation),
        };
        if exchange.is_uploading() {
            // The head stays parked with the other heads, and the body bytes after it return their credit at once. The
            // mark comes before the consume, which a paused credit holds for a stream without it
            mux.skip_credit_pause(stream_id);
        }
        let window = exchange.raise_request_window(0);
        if was_parsed || taken.is_some() {
            let consumed = if was_parsed { bytes.len() } else { exchange.received };
            if !exchange.is_body_parked() {
                let is_admission = !was_parsed && exchange.is_uploading();
                mux.handle_bytes_consumed(stream_id, consumed as u32, window, is_admission, now);
            }
        }
        exchange.arm_header_deadline(now);
        let mut start = None;
        if let Some(taken) = taken {
            if taken.stops_body && !exchange.is_recv_done {
                mux.stop_recv(stream_id, ERR_BODY_IGNORED);
                exchange.end_recv();
            }
            start = taken.start;
        }
        // An answer that the exchange holds at once leaves on the refill of the next poll
        self.gates.dispatch_start(
            &mut self.exchanges,
            &self.guard,
            ExchangeId::Link { id, stream_id },
            stream_id,
            start,
            jobs,
            now,
        );
        remove_if_done(&mut self.exchanges, stream_id);
        Ok(())
    }

    /// Returns the credit of a promoted body, the stream marked to skip the credit pause first, since a paused credit of
    /// the connection does not return stream credit, and dispatches its start when the buffered bytes hold the whole body.
    fn resume_promoted_body(&mut self, id: LinkId, stream_id: u32, jobs: &mut JobQueues, now: Instant) {
        let Some(exchange) = self.exchanges.get_mut(&stream_id) else {
            return;
        };
        let mux = self.link.mux_mut();
        mux.skip_credit_pause(stream_id);
        let window = exchange.raise_request_window(0);
        mux.handle_bytes_consumed(stream_id, exchange.received as u32, window, true, now);
        let start = exchange.finish_upload(now);
        self.gates.dispatch_start(
            &mut self.exchanges,
            &self.guard,
            ExchangeId::Link { id, stream_id },
            stream_id,
            start,
            jobs,
            now,
        );
        remove_if_done(&mut self.exchanges, stream_id);
        self.sync_memory();
    }

    fn judge_exchanges(&mut self, shared: &SharedLimits, now: Instant, is_fresh: bool) -> LinkTimeout {
        if self.link.is_closing() {
            return LinkTimeout::Open { needs_flush: false };
        }
        let ip = self.guard.ip_counters().cloned();
        let mux = self.link.mux();
        let Some(mut judge) = PaceJudge::start(&mut self.exchanges, shared, ip, now, is_fresh, |stream_id, _| {
            mux.queued_send_len(stream_id)
        }) else {
            return LinkTimeout::Open { needs_flush: false };
        };
        let mut has_reset = false;
        while let Some(stream_id) = judge.find_next_reset(&mut self.exchanges, shared) {
            let Some(exchange) = self.exchanges.get_mut(&stream_id) else {
                continue;
            };
            has_reset = true;
            let is_upload = exchange.is_uploading();
            let mux = self.link.mux_mut();
            if is_upload {
                exchange.answer_gate(TRANSPORT_ERR_BUSY);
            } else {
                mux.reset_send(stream_id, ERR_BUSY);
                exchange.end_send(SendEnd::TooSlow);
            }
            if !exchange.is_recv_done {
                mux.stop_recv(stream_id, ERR_BODY_IGNORED);
                exchange.end_recv();
            }
            remove_if_done(&mut self.exchanges, stream_id);
            self.sync_memory();
        }
        LinkTimeout::Open { needs_flush: has_reset }
    }

    /// Finalizes the exchanges whose send half `TcpMux` reset with `ERR_BUSY` after stalling for `IDLE_TIMEOUT`.
    #[cold]
    fn end_stalled_sends(&mut self) {
        let stream_ids = self.link.mux_mut().reset_sends().to_vec();
        for stream_id in stream_ids {
            let Some(exchange) = self.exchanges.get_mut(&stream_id) else {
                continue;
            };
            exchange.end_send(SendEnd::TooSlow);
            if !exchange.is_recv_done {
                self.link.mux_mut().stop_recv(stream_id, ERR_BODY_IGNORED);
                exchange.end_recv();
            }
            remove_if_done(&mut self.exchanges, stream_id);
        }
        self.sync_memory();
    }

    fn refill_responses(
        &mut self,
        id: LinkId,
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
                if mux.queued_send_len(stream_id) <= RESPONSE_BYTES {
                    if let Some(mut part) = exchange.take_stream_chunk() {
                        self.guard.absorb(&mut part);
                        parts.push(part);
                    } else if exchange.lead.is_none() && exchange.response.is_none() {
                        exchange.resume_upstream(&mut jobs.upstreams, now);
                    }
                }
                // The head and the image of a Flight-1 leave first, and the reply of its route as the second `HEADERS`
                let is_lead = exchange.lead.is_some();
                let slot = if is_lead {
                    &mut exchange.lead
                } else {
                    &mut exchange.response
                };
                let Some(response) = slot else {
                    break;
                };
                if !response.head.is_empty() {
                    let head = mem::take(&mut response.head);
                    if let Some(record) = &mut exchange.record {
                        record.record_head(&head, now);
                    }
                    exchange.handed_len += head.len();
                    mux.send_headers(stream_id, head.to_vec());
                    has_queued = true;
                }
                while mux.queued_send_len(stream_id) < RESPONSE_CHUNK_BYTES {
                    let chunk = response.split_chunk(&self.tracked_send, None);
                    let send_fin = response.body.is_empty() && response.is_fin;
                    if !chunk.is_empty() || send_fin {
                        jobs.count_sent_bytes(chunk.len());
                        if let Some(record) = &mut exchange.record {
                            record.record_sent_bytes(chunk.len());
                        }
                        exchange.handed_len += chunk.len();
                        mux.send_data(stream_id, chunk, send_fin);
                        has_queued = true;
                    }
                    if response.body.is_empty() {
                        exchange.is_fin_queued = response.is_fin;
                        *slot = None;
                        break;
                    }
                }
                if slot.is_some() {
                    break;
                }
            }
            if exchange.is_fin_queued && mux.queued_send_len(stream_id) == 0 {
                exchange.end_send(SendEnd::Finished);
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
                ExchangeId::Link { id, stream_id },
                stream_id,
                jobs,
                now,
            );
        }
        self.exchanges.retain(|_, exchange| !exchange.is_done());
        has_queued
    }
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
            if (QUIC_CRYPTO_ERROR_START..=QUIC_CRYPTO_ERROR_END).contains(&u64::from(close.error_code)) =>
        {
            RejectionReason::TlsOrAlpn
        }
        ConnectionError::TransportError(_) | ConnectionError::VersionMismatch => RejectionReason::ProtocolError,
        _ => RejectionReason::TlsOrAlpn,
    }
}

fn update_timer<K: Copy + Ord>(
    timers: &mut BTreeSet<(Instant, K)>,
    armed: &mut Option<Instant>,
    next: Option<Instant>,
    key: K,
) {
    if *armed == next {
        return;
    }
    if let Some(old) = *armed {
        timers.remove(&(old, key));
    }
    if let Some(at) = next {
        timers.insert((at, key));
    }
    *armed = next;
}

#[cfg(test)]
#[cfg(not(loom))]
mod tests;
