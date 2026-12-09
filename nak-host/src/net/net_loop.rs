//! Non-blocking `mio` client loop managing per-family QUIC endpoints, TCP fallback sockets, and origin connection pools.
//! Races QUIC against TCP across resolved addresses for each `(host, port, pinned_key)` origin.

use std::collections::{HashMap, VecDeque};
use std::io::{self, ErrorKind};
use std::mem;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::thread;
use std::time::{Duration, Instant};

use mio::net::UdpSocket;
use mio::{Events, Interest, Poll, Token, Waker};
use quinn_proto::{ClientConfig, DatagramEvent, Endpoint, EndpointConfig, VarInt};
#[cfg(test)]
use quinn_proto::{Connection, ConnectionHandle, StreamId};
use rustls::ClientConnection;
use rustls_pki_types::ServerName;

use nak_abi::queue::{CQE_0RTT_USED, CQE_DEGRADED, CQE_MORE};
use nak_abi::wire::{
    ERR_BODY_IGNORED, ERR_BUSY, ERR_CANCELLED, ERR_PREFETCH_UNUSED, ERR_VIEW_CLOSED, MAX_STREAM_CHUNK_BYTES,
    MUX_MAX_STREAMS, TRANSPORT_ERR_OUT_OF_MEMORY, TRANSPORT_ERR_QUIC_UNAVAILABLE, TRANSPORT_ERR_TOO_MANY_OPS,
};
use nak_transport::{
    Clock, ConnectRacer, FALLBACK_DELAY, RacerAction, RefusedValidity, SystemClock, TLS_MUX_SCRATCH_BYTES, TlsMux,
    Transport, UDP_RECV_BATCH_SIZE, UDP_RECV_BUFFER_BYTES, UdpPort, UdpRecvOutcome, build_client_quic_config,
    build_client_tls_config, is_read_event, is_write_event,
};

use super::address::{Host, RemoteAddress, filter_resolved};
use super::catalog::spawn_catalog_check;
#[cfg(test)]
use super::connection::MemorySocket;
use super::connection::{
    AttemptError, Conn, HANDSHAKE_TIMEOUT, Link, QuicConn, Signal, StreamKey, TcpConn, UdpEndpoint,
};
use super::image_cache::CachedImage;
use super::job::{Job, JobKind, JobProgress, LOAD_TIMEOUT, PICTURE_BYTES_BUDGET, Reply, SEND_TIERS, Sent};
use super::{
    CallRequest, CallResult, Fetched, FetchedApp, KeySource, LoadError, LoadTimings, NetEvent, NetEventKind,
    PublisherChain, RemoteLoad, RouteClaim, Transports, WakeProxy, build_failure, notify,
};
use crate::os::socket::connect_tcp_socket;
use crate::pins::PinExpectation;
use crate::view::calculate_us_between;
use nak_abi::rotation::PublisherIdentity;

const WAKER: Token = Token(0);
const UDP_TOKENS: [Token; 2] = [Token(1), Token(2)];
const FIRST_TCP: usize = 16;
const EVENT_CAPACITY: usize = 64;
const UDP_RETRY_PAUSE: Duration = Duration::from_millis(100);
const MAX_CACHED_ORIGINS: usize = 64;
const TCP_READ_BUFFER_BYTES: usize = 64 * 1024;
const UDP_DATAGRAMS_PER_TURN: usize = 64;
const TURN_BUDGET: TurnBudget = TurnBudget {
    tcp_bytes: TCP_READ_BUFFER_BYTES,
    udp_datagrams: UDP_DATAGRAMS_PER_TURN,
};
const BUSY_BUCKET_HALVES: u32 = 64;
const BUSY_RETRY_FLOOR_HALVES: u32 = 32;
const BUSY_TOKEN_HALVES: u32 = 2;
const BUSY_ANSWER_HALVES: u32 = 1;
const MAX_BUSY_RETRIES: u32 = 3;
const BUSY_RETRY_BASE: Duration = Duration::from_millis(100);
const MAX_BUSY_RETRY_WAIT: Duration = Duration::from_secs(2);
const ORPHAN_ACTION_WAIT: Duration = Duration::from_secs(5);
const QUIC_RETRY_PAUSE: Duration = Duration::from_secs(10);
const MAX_EXPIRY_POLL_SECS: u64 = 365 * 24 * 60 * 60;
/// The calls and streams of the guests that one connection carries, orphans included, so 8 of its `MUX_MAX_STREAMS` stay
/// for loads and symbol tables.
const MAX_GUEST_CONN_JOBS: usize = MUX_MAX_STREAMS - 8;
/// Maximum concurrent guest streams per origin connection (`7/8` of `MUX_MAX_STREAMS`, matching `nakd`'s stream share so
/// `16` slots remain reserved for unary calls and loads).
const MAX_STREAM_JOBS: usize = MUX_MAX_STREAMS * 7 / 8;
/// Maximum total in-flight jobs on a connection before opening a picture, reserving 16 of `MUX_MAX_STREAMS` for calls
/// and loads behind a gallery.
const MAX_PICTURE_CONN_JOBS: usize = MUX_MAX_STREAMS - 16;
/// The orphan `ACTION` jobs an origin keeps, so the calls of the other Views keep most of the guest share.
const MAX_ORPHAN_ACTIONS: usize = 32;
const RETIRED_CONNECTION: &str = "connection closed because a pinned request expected a different publisher key";

pub(super) enum Command {
    Load {
        ticket: u64,
        remote: RemoteAddress,
        pin: Option<PinExpectation>,
        kind: JobKind,
        cached_image: Option<Arc<CachedImage>>,
    },
    Call {
        ticket: u64,
        remote: RemoteAddress,
        pin: Option<PinExpectation>,
        request: Box<CallRequest>,
    },
    ClaimRoute {
        ticket: u64,
        claim: RouteClaim,
    },
    Cancel {
        ticket: u64,
    },
    ReadStream {
        ticket: u64,
        max_len: u32,
    },
    CancelInstance {
        instance: u64,
    },
    Stop,
    #[cfg(test)]
    CloseConnections,
    #[cfg(test)]
    MapHost(String, IpAddr),
}

#[rustfmt::skip]
pub(crate) struct NetLoop {
    poll             : Poll,
    waker            : Arc<Waker>,
    commands         : Receiver<Command>,
    results          : Sender<NetEvent>,
    wake             : WakeProxy,
    /// Set once `Stop` arrives so the loop drains remaining orphaned `ACTION` streams and exits.
    is_stopping      : bool,

    lookups          : Receiver<Lookup>,
    lookup_sender    : Sender<Lookup>,

    transports       : Transports,
    udp              : [Option<UdpEndpoint>; 2],
    udp_paused_until : Option<Instant>,
    ready_udp        : VecDeque<usize>,
    configs          : ConfigCache,
    /// Wall-clock time of the delegation checks, which a simulated network moves by hand.
    clock            : Arc<dyn Clock>,

    origins          : HashMap<OriginKey, Origin>,
    closing          : Vec<QuicConn>,
    next_token       : usize,
    ready_reads      : VecDeque<Token>,
    buffers          : Buffers,
    /// Samples a `Busy` retry delay up to the given cap (overridden in deterministic tests).
    draw_wait        : fn(Duration) -> Duration,

    /// Set on a simulated network, whose races wait for the attempt a test hands in between turns.
    #[cfg(test)]
    is_simulated     : bool,
    /// Names a test reaches at a fixed address, past the lookup and `filter_resolved`, with the name kept for TLS.
    #[cfg(test)]
    mapped_hosts     : HashMap<String, IpAddr>,
}

impl NetLoop {
    pub(super) fn new(
        commands: Receiver<Command>,
        results: Sender<NetEvent>,
        wake: WakeProxy,
        transports: Transports,
    ) -> io::Result<Self> {
        let poll = Poll::new()?;
        let waker = Arc::new(Waker::new(poll.registry(), WAKER)?);
        let (lookup_sender, lookups) = mpsc::channel();
        let clock: Arc<dyn Clock> = Arc::new(SystemClock);
        Ok(Self {
            poll,
            waker,
            commands,
            results,
            wake,
            is_stopping: false,
            lookups,
            lookup_sender,
            transports,
            udp: [None, None],
            udp_paused_until: None,
            ready_udp: VecDeque::new(),
            configs: ConfigCache::new(Arc::clone(&clock)),
            clock,
            origins: HashMap::new(),
            closing: Vec::new(),
            next_token: FIRST_TCP,
            ready_reads: VecDeque::new(),
            buffers: Buffers {
                recv: vec![0; UDP_RECV_BUFFER_BYTES],
                send: Vec::new(),
                tcp_read: vec![0; TCP_READ_BUFFER_BYTES],
                scratch: vec![0; TLS_MUX_SCRATCH_BYTES],
            },
            draw_wait: draw_random_wait,
            #[cfg(test)]
            is_simulated: false,
            #[cfg(test)]
            mapped_hosts: HashMap::new(),
        })
    }

    pub(super) fn clone_waker(&self) -> Arc<Waker> {
        Arc::clone(&self.waker)
    }

    pub(super) fn run(mut self) {
        let mut events = Events::with_capacity(EVENT_CAPACITY);
        loop {
            let now = Instant::now();
            let timeout = if self.has_ready_reads() {
                Some(Duration::ZERO)
            } else {
                let unix_secs = self.clock.unix_secs().unwrap_or(u64::MAX);
                self.find_next_deadline(now, unix_secs)
                    .map(|at| at.saturating_duration_since(now))
            };
            if let Err(error) = self.poll.poll(&mut events, timeout)
                && error.kind() != ErrorKind::Interrupted
            {
                eprintln!("[nak] network poll failed: {error}");
                self.shut_down(&format!("network poll failed: {error}"));
                return;
            }
            if !self.run_turn(&events, Instant::now(), TURN_BUDGET) {
                return;
            }
        }
    }

    /// Reads up to `budget` per ready socket and re-queues sockets with unread bytes so `mio` edge events cannot starve
    /// commands, timeouts, or job expiry. Returns `false` after `Stop` once all orphaned `ACTION` streams have finished
    /// and the final stop frames have flushed.
    fn run_turn(&mut self, events: &Events, now: Instant, budget: TurnBudget) -> bool {
        if self.udp_paused_until.is_some_and(|at| now >= at) {
            self.udp_paused_until = None;
            let bound = self.udp.each_ref().map(Option::is_some);
            for (family, is_bound) in bound.into_iter().enumerate() {
                if is_bound {
                    self.enqueue_udp(family);
                }
            }
        }
        for event in events.iter() {
            let runs_read = is_read_event(event);
            let runs_write = is_write_event(event);
            match event.token() {
                WAKER => {}
                token if UDP_TOKENS.contains(&token) => {
                    self.serve_udp(token.0 - UDP_TOKENS[0].0, runs_read, runs_write);
                }
                token => self.serve_tcp(token, runs_read, runs_write, now),
            }
        }
        // A kernel batch holds one datagram on Windows and 32 on Linux, so both read the same count a turn
        self.drain_udp(now, budget.udp_datagrams.div_ceil(UDP_RECV_BATCH_SIZE));
        self.drain_reads(now, budget.tcp_bytes);
        self.take_commands(now);
        self.take_lookups(now);
        self.handle_timeouts(now);
        let mut origins = mem::take(&mut self.origins);
        origins.retain(|key, origin| self.step_origin(key, origin, now));
        self.origins = origins;
        self.flush(now);
        !self.is_stopping || self.origins.values().any(|origin| !origin.jobs.is_empty())
    }

    fn take_commands(&mut self, now: Instant) {
        loop {
            match self.commands.try_recv() {
                Ok(Command::Load {
                    ticket,
                    remote,
                    pin,
                    kind,
                    cached_image,
                }) => self.start_job(ticket, &remote, pin, kind, cached_image, now),
                Ok(Command::Call {
                    ticket,
                    remote,
                    pin,
                    request,
                }) => self.start_job(ticket, &remote, pin, JobKind::from_request(request), None, now),
                Ok(Command::ClaimRoute { ticket, claim }) => self.claim_route(ticket, claim, now),
                Ok(Command::Cancel { ticket }) => self.cancel_job(ticket),
                Ok(Command::ReadStream { ticket, max_len }) => {
                    self.read_stream(ticket, max_len, now);
                }
                Ok(Command::CancelInstance { instance }) => self.cancel_instance(instance, now),
                Ok(Command::Stop) | Err(TryRecvError::Disconnected) => {
                    if !self.is_stopping {
                        self.stop(now);
                    }
                    return;
                }
                Err(TryRecvError::Empty) => return,
                #[cfg(test)]
                Ok(Command::CloseConnections) => self.close_idle_connections(now),
                #[cfg(test)]
                Ok(Command::MapHost(name, ip)) => {
                    self.mapped_hosts.insert(name, ip);
                }
            }
        }
    }

    /// Retires the active origin when a load's pin rejects its key so remaining jobs re-race on a fresh handshake.
    /// Calls keep their pin on the `Job` without updating `Origin::pin` or retiring the origin.
    fn start_job(
        &mut self,
        ticket: u64,
        remote: &RemoteAddress,
        pin: Option<PinExpectation>,
        kind: JobKind,
        cached_image: Option<Arc<CachedImage>>,
        now: Instant,
    ) {
        let key = OriginKey {
            host: remote.host().clone(),
            port: remote.port(),
            expected: remote.key().copied(),
        };
        let mut job = Job::new(ticket, kind, remote.route(), now);
        job.pin = pin;
        job.cached_image = cached_image;
        let is_call = job.is_guest_request();
        let origin_pin = if is_call { None } else { pin };
        let is_other = origin_pin.is_some_and(|pin| self.has_other_identity(&key, &pin));
        if is_other {
            self.configs.forget(&key);
        }
        let is_retired =
            is_other && (self.origins.get(&key)).is_some_and(|origin| !matches!(origin.phase, Phase::Resolving));
        let retired = if is_retired { self.origins.remove(&key) } else { None };
        let mut origin = if let Some(mut origin) = retired {
            let phase = mem::replace(&mut origin.phase, Phase::Resolving);
            self.retire_phase(&key, phase, now);
            let lost = LoadError::Io(RETIRED_CONNECTION.to_owned());
            origin.keep_jobs_to_race_again(&lost, &self.results, &self.wake);
            origin
        } else if let Some(origin) = self.origins.get_mut(&key) {
            origin.jobs.push(job);
            if !is_call {
                origin.pin = pin;
            }
            return;
        } else {
            Origin {
                jobs: Vec::new(),
                phase: Phase::Resolving,
                pin: None,
                busy_tokens: BUSY_BUCKET_HALVES,
                quic_lost_at: None,
            }
        };
        origin.jobs.push(job);
        if !is_call {
            origin.pin = pin;
        }
        match self.start_lookup(&key, now) {
            Ok(phase) => {
                origin.phase = phase;
                self.origins.insert(key, origin);
            }
            Err(error) => origin.fail_jobs(&error, &self.results, &self.wake),
        }
    }

    /// The config of a later handover than the saved position counts as another identity, since the leaf of its
    /// ticket lacks the keys between, so a fresh handshake checks them.
    fn has_other_identity(&mut self, key: &OriginKey, pin: &PinExpectation) -> bool {
        let has_cached = self
            .configs
            .entries
            .get(key)
            .and_then(|entry| entry.last_identity)
            .is_some_and(|last| !pin.accepts_resumed(&last));
        has_cached
            || self.origins.get_mut(key).is_some_and(|origin| {
                origin.phase.conns_mut().any(|conn| {
                    (conn.publisher.as_ref()).is_some_and(|shown| pin.find_conflict(shown, KeySource::Server).is_some())
                })
            })
    }

    /// Starts racing immediately for IP literals, or spawns a DNS lookup thread that wakes the loop on completion.
    fn start_lookup(&mut self, key: &OriginKey, now: Instant) -> Result<Phase, LoadError> {
        let name = match &key.host {
            Host::Ip(ip) => {
                let address = SocketAddr::new(*ip, key.port);
                return self
                    .start_race(key, address, VecDeque::new(), None, now)
                    .map(Phase::Racing);
            }
            Host::Name(name) => name.clone(),
        };
        #[cfg(test)]
        if let Some(&ip) = self.mapped_hosts.get(&name) {
            let address = SocketAddr::new(ip, key.port);
            return self
                .start_race(key, address, VecDeque::new(), None, now)
                .map(Phase::Racing);
        }
        let sender = self.lookup_sender.clone();
        let waker = Arc::clone(&self.waker);
        let port = key.port;
        let lookup_key = key.clone();
        thread::Builder::new()
            .name("nak-dns".to_owned())
            .spawn(move || {
                let result = (name.as_str(), port)
                    .to_socket_addrs()
                    .map(|addresses| addresses.map(|address| address.ip()).collect())
                    .map_err(|error| error.to_string());
                let _ = sender.send(Lookup {
                    key: lookup_key,
                    result,
                });
                let _ = waker.wake();
            })
            .map(|_| Phase::Resolving)
            .map_err(|error| LoadError::Resolve(error.to_string()))
    }

    // The window of a claimed reply opens past the bytes it read, which a reply that waited at the window of its prefetch
    // needs to go on
    fn claim_route(&mut self, ticket: u64, claim: RouteClaim, now: Instant) {
        for origin in self.origins.values_mut() {
            let Some((at, job)) = (origin.jobs.iter_mut().enumerate()).find(|(_, job)| job.ticket == ticket) else {
                continue;
            };
            let progress = job.claim_route(claim);
            let Some(sent) = job.sent else {
                return;
            };
            let window = job.read_window(0, now);
            let mut phase = mem::replace(&mut origin.phase, Phase::Resolving);
            if let Some(conn) = phase.find_conn_mut(sent.stream) {
                match progress {
                    JobProgress::Waiting => conn.grant_claimed_window(sent.stream, window, now),
                    progress => origin.apply_progress(
                        at,
                        conn,
                        sent.stream,
                        0,
                        progress,
                        now,
                        &self.results,
                        &self.wake,
                        self.draw_wait,
                    ),
                }
            }
            origin.phase = phase;
            return;
        }
    }

    fn cancel_job(&mut self, ticket: u64) {
        for origin in self.origins.values_mut() {
            if let Some(at) = origin.jobs.iter().position(|job| job.ticket == ticket) {
                let job = origin.jobs.remove(at);
                if let Some(sent) = job.sent {
                    origin.phase.abandon(sent.stream, find_stop_code(&job));
                }
                origin.clear_idle_probe();
                return;
            }
        }
    }

    // Forwards the new read demand to the stream's connection immediately so QUIC drains buffered bytes and TCP hands off
    // data already buffered in `job`
    fn read_stream(&mut self, ticket: u64, max_len: u32, now: Instant) {
        for origin in self.origins.values_mut() {
            let Some(job) = origin.jobs.iter_mut().find(|job| job.ticket == ticket) else {
                continue;
            };
            let room = job.set_stream_demand(max_len);
            let Some(sent) = job.sent else {
                return;
            };
            let unix_secs = self.clock.unix_secs().unwrap_or(u64::MAX);
            let mut phase = mem::replace(&mut origin.phase, Phase::Resolving);
            if let Some(conn) = (phase.find_conn_mut(sent.stream)).filter(|conn| !conn.is_expired(unix_secs)) {
                for signal in conn.set_read_demand(sent.stream, room) {
                    origin.apply_signal(conn, signal, now, &self.results, &self.wake, self.draw_wait);
                }
                if let Some(at) = origin.jobs.iter().position(|job| job.ticket == ticket) {
                    origin.hand_off(at, conn, now, &self.results, &self.wake, self.draw_wait);
                }
            }
            origin.phase = phase;
            return;
        }
    }

    /// Cancels in-flight calls for a dropped guest instance without reporting completions. A fully sent `ACTION` that has
    /// not received response bytes stays open up to `ORPHAN_ACTION_WAIT` (bounded by its deadline) so a save submitted
    /// right before closing still executes, then stops with `ERR_BODY_IGNORED` once the response header arrives.
    fn cancel_instance(&mut self, instance: u64, now: Instant) {
        self.cancel_jobs(now, |job| job.instance() == Some(instance));
    }

    /// Cancels all loads and non-orphan calls on window close, retaining fully sent unanswered `ACTION` streams until
    /// their response starts or `ORPHAN_ACTION_WAIT` elapses.
    fn stop(&mut self, now: Instant) {
        self.is_stopping = true;
        self.cancel_jobs(now, |_| true);
    }

    /// Drops every matching load or call with `ERR_VIEW_CLOSED`, except fully sent unanswered `ACTION` calls, which stay
    /// open as orphans, `MAX_ORPHAN_ACTIONS` at most on an origin.
    fn cancel_jobs(&mut self, now: Instant, is_dropped: impl Fn(&Job) -> bool) {
        for origin in self.origins.values_mut() {
            let Origin { jobs, phase, .. } = origin;
            let mut orphans = jobs.iter().filter(|job| job.is_orphaned).count();
            let mut index = 0;
            while let Some(job) = jobs.get_mut(index) {
                if job.is_orphaned || !is_dropped(job) {
                    index += 1;
                    continue;
                }
                let is_whole = job.sent.is_some_and(|sent| phase.has_sent_whole(sent.stream));
                let is_unanswered = is_whole && job.first_byte_at.is_none();
                if job.outlives_its_instance() && is_unanswered && orphans < MAX_ORPHAN_ACTIONS {
                    job.is_orphaned = true;
                    job.deadline = job.deadline.map(|at| at.min(now + ORPHAN_ACTION_WAIT));
                    orphans += 1;
                    index += 1;
                    continue;
                }
                let job = jobs.remove(index);
                if let Some(sent) = job.sent {
                    phase.abandon(sent.stream, ERR_VIEW_CLOSED);
                }
            }
            origin.clear_idle_probe();
        }
    }

    fn take_lookups(&mut self, now: Instant) {
        while let Ok(lookup) = self.lookups.try_recv() {
            let is_resolving = self
                .origins
                .get(&lookup.key)
                .is_some_and(|origin| matches!(origin.phase, Phase::Resolving));
            if !is_resolving {
                continue;
            }
            let resolved = match lookup.result {
                Ok(resolved) => resolved,
                Err(error) => {
                    self.end_origin(&lookup.key, LoadError::Resolve(error), now);
                    continue;
                }
            };
            let mut addresses: VecDeque<SocketAddr> = match filter_resolved(&lookup.key.host, resolved) {
                Ok(addresses) => addresses
                    .into_iter()
                    .map(|ip| SocketAddr::new(ip, lookup.key.port))
                    .collect(),
                Err(error) => {
                    self.end_origin(&lookup.key, LoadError::Connect(error), now);
                    continue;
                }
            };
            let Some(first) = addresses.pop_front() else {
                let error = LoadError::Resolve("host resolved to zero addresses".to_owned());
                self.end_origin(&lookup.key, error, now);
                continue;
            };
            let Some(mut origin) = self.origins.remove(&lookup.key) else {
                continue;
            };
            match self.start_race(&lookup.key, first, addresses, None, now) {
                Ok(race) => {
                    origin.phase = Phase::Racing(race);
                    self.origins.insert(lookup.key, origin);
                }
                Err(error) => origin.fail_jobs(&error, &self.results, &self.wake),
            }
        }
    }

    fn start_race(
        &mut self,
        key: &OriginKey,
        address: SocketAddr,
        remaining: VecDeque<SocketAddr>,
        last_error: Option<LoadError>,
        now: Instant,
    ) -> Result<Box<Race>, LoadError> {
        let unix_secs = self.clock.unix_secs().unwrap_or(u64::MAX);
        let configs = self.configs.find_or_build(key, unix_secs)?;
        let mut race = Box::new(Race {
            address,
            remaining,
            server_name: key.host.format_server_name(),
            racer: ConnectRacer::new(now),
            quic: None,
            tcp: None,
            quic_error: None,
            tcp_error: None,
            last_error,
            tcp_config: configs.tcp,
            quic_refused: configs.quic_refused,
            tcp_refused: configs.tcp_refused,
        });
        race.quic_refused.take();
        race.tcp_refused.take();
        #[cfg(test)]
        if self.is_simulated {
            return Ok(race);
        }
        if !self.transports.quic {
            let action = race.racer.handle_quic_terminal_error();
            self.apply_racer_action(key, &mut race, action, now);
            return Ok(race);
        }
        match self.connect_quic(address, configs.quic, &race.server_name, now) {
            Ok(conn) => race.quic = Some(conn),
            Err(error) => {
                race.quic_error = Some(AttemptError::Connect(error));
                let action = race.racer.handle_quic_terminal_error();
                self.apply_racer_action(key, &mut race, action, now);
            }
        }
        Ok(race)
    }

    fn connect_quic(
        &mut self,
        address: SocketAddr,
        config: ClientConfig,
        server_name: &str,
        now: Instant,
    ) -> Result<Conn, String> {
        let family = usize::from(address.is_ipv6());
        let udp = self.bind_udp(family)?;
        let (handle, connection) = udp
            .endpoint
            .connect(now, config, address, server_name)
            .map_err(|error| error.to_string())?;
        Ok(Conn::new(Link::Quic(QuicConn::new(family, handle, connection)), now))
    }

    /// Binds the UDP socket lazily per address family so IPv4-only machines only fail on IPv6 targets.
    fn bind_udp(&mut self, family: usize) -> Result<&mut UdpEndpoint, String> {
        let (slot, token, any): (_, _, SocketAddr) = match family {
            0 => (&mut self.udp[0], UDP_TOKENS[0], (Ipv4Addr::UNSPECIFIED, 0).into()),
            _ => (&mut self.udp[1], UDP_TOKENS[1], (Ipv6Addr::UNSPECIFIED, 0).into()),
        };
        let endpoint = match slot.take() {
            Some(endpoint) => endpoint,
            None => {
                let socket = UdpSocket::bind(any).map_err(|error| error.to_string())?;
                let port = UdpPort::new(socket, self.poll.registry(), token).map_err(|error| error.to_string())?;
                let allow_mtud = !port.may_fragment();
                let endpoint = Endpoint::new(Arc::new(EndpointConfig::default()), None, allow_mtud, None);
                UdpEndpoint::new(port, endpoint)
            }
        };
        Ok(slot.insert(endpoint))
    }

    fn apply_racer_action(&mut self, key: &OriginKey, race: &mut Race, action: Option<RacerAction>, now: Instant) {
        match action {
            Some(RacerAction::StartTcp) => self.start_tcp(race, now),
            Some(RacerAction::AbortTcp) => {
                if let Some(conn) = race.tcp.take() {
                    self.retire_conn(key, conn, now);
                }
            }
            None => {}
        }
    }

    fn start_tcp(&mut self, race: &mut Race, now: Instant) {
        if !self.transports.tcp {
            race.racer.handle_tcp_terminal_error();
            return;
        }
        match self.connect_tcp(race.address, race.tcp_config.clone(), &race.server_name, now) {
            Ok(conn) => race.tcp = Some(conn),
            Err(error) => {
                race.tcp_error = Some(AttemptError::Connect(error));
                race.racer.handle_tcp_terminal_error();
            }
        }
    }

    fn connect_tcp(
        &mut self,
        address: SocketAddr,
        config: Arc<rustls::ClientConfig>,
        server_name: &str,
        now: Instant,
    ) -> Result<Conn, String> {
        let name = ServerName::try_from(server_name.to_owned()).map_err(|error| error.to_string())?;
        let tls = ClientConnection::new(config, name).map_err(|error| error.to_string())?;
        let mut socket = connect_tcp_socket(address).map_err(|error| error.to_string())?;
        let token = Token(self.next_token);
        self.next_token += 1;
        self.poll
            .registry()
            .register(&mut socket, token, Interest::READABLE | Interest::WRITABLE)
            .map_err(|error| error.to_string())?;
        let tcp = TcpConn::new(token, socket, TlsMux::new(tls, now), now);
        Ok(Conn::new(Link::Tcp(Box::new(tcp)), now))
    }

    fn serve_udp(&mut self, family: usize, runs_read: bool, runs_write: bool) {
        if runs_read {
            self.enqueue_udp(family);
        }
        if runs_write && let Some(udp) = self.udp.get_mut(family).and_then(Option::as_mut) {
            udp.port.flush_blocked();
        }
    }

    fn enqueue_udp(&mut self, family: usize) {
        if !self.ready_udp.contains(&family) {
            self.ready_udp.push_back(family);
        }
    }

    fn drain_udp(&mut self, now: Instant, batches: usize) {
        if self.udp_paused_until.is_some() {
            return;
        }
        for _ in 0..self.ready_udp.len() {
            let Some(family) = self.ready_udp.pop_front() else {
                break;
            };
            match self.receive(family, now, batches) {
                UdpRecvOutcome::Drained => {}
                UdpRecvOutcome::BudgetReached => self.ready_udp.push_back(family),
                UdpRecvOutcome::Failed => {
                    self.udp_paused_until = Some(now + UDP_RETRY_PAUSE);
                    return;
                }
            }
        }
    }

    fn receive(&mut self, family: usize, now: Instant, batches: usize) -> UdpRecvOutcome {
        let Self {
            udp,
            origins,
            closing,
            buffers,
            ..
        } = self;
        let Some(udp) = udp.get_mut(family).and_then(Option::as_mut) else {
            return UdpRecvOutcome::Drained;
        };
        udp.port
            .receive_bounded(&mut buffers.recv, batches, |addr, dst_ip, ecn, datagram| {
                let event = udp.endpoint.handle(now, addr, dst_ip, ecn, datagram, &mut Vec::new());
                let Some(DatagramEvent::ConnectionEvent(handle, event)) = event else {
                    return;
                };
                let mut quic = origins
                    .values_mut()
                    .flat_map(|origin| origin.phase.conns_mut())
                    .filter_map(Conn::quic_mut)
                    .chain(closing.iter_mut());
                if let Some(conn) = quic.find(|conn| conn.family == family && conn.handle == handle) {
                    conn.connection.handle_event(event);
                }
            })
    }

    fn serve_tcp(&mut self, token: Token, runs_read: bool, runs_write: bool, now: Instant) {
        if runs_write {
            let Self { origins, buffers, .. } = self;
            if let Some(conn) = find_tcp(origins, token) {
                conn.serve_write(&mut buffers.scratch, now);
            }
        }
        if runs_read && !self.ready_reads.contains(&token) {
            self.ready_reads.push_back(token);
        }
    }

    fn drain_reads(&mut self, now: Instant, budget: usize) {
        for _ in 0..self.ready_reads.len() {
            let Some(token) = self.ready_reads.pop_front() else {
                break;
            };
            let Self { origins, buffers, .. } = self;
            let has_more =
                find_tcp(origins, token).is_some_and(|conn| conn.read_socket(&mut buffers.tcp_read, now, budget));
            if has_more {
                self.ready_reads.push_back(token);
            }
        }
    }

    fn has_ready_reads(&self) -> bool {
        !self.ready_reads.is_empty() || (!self.ready_udp.is_empty() && self.udp_paused_until.is_none())
    }

    fn handle_timeouts(&mut self, now: Instant) {
        let is_due = |at: Option<Instant>| at.is_some_and(|at| at <= now);
        for quic in &mut self.closing {
            if is_due(quic.connection.poll_timeout()) {
                quic.connection.handle_timeout(now);
            }
        }
        for conn in self.origins.values_mut().flat_map(|origin| origin.phase.conns_mut()) {
            conn.send_due_ping(now);
            match &mut conn.link {
                Link::Quic(quic) => {
                    if is_due(quic.connection.poll_timeout()) {
                        quic.connection.handle_timeout(now);
                    }
                }
                Link::Tcp(tcp) => {
                    let mux = tcp.mux_mut();
                    if is_due(mux.poll_timeout()) && mux.handle_timeout(now).is_err() {
                        tcp.fail(AttemptError::Connect("connection timed out while idle".to_owned()));
                    }
                }
            }
        }
    }

    fn step_origin(&mut self, key: &OriginKey, origin: &mut Origin, now: Instant) -> bool {
        let unix_secs = self.clock.unix_secs().unwrap_or(u64::MAX);
        origin.expire_jobs(now, &self.results, &self.wake);
        let phase = match mem::replace(&mut origin.phase, Phase::Resolving) {
            Phase::Resolving => Some(Phase::Resolving),
            Phase::Racing(race) => match self.step_race(key, origin, race, now, unix_secs) {
                RaceProgress::Racing(race) => Some(Phase::Racing(race)),
                RaceProgress::Won { main, side } => Some(Phase::Live { main, side }),
                RaceProgress::Lost(race) => self.race_next_address(key, origin, *race, now),
            },
            Phase::Live { main, side } => self.step_live(key, origin, main, side, now, unix_secs),
        };
        let Some(phase) = phase else {
            return false;
        };
        origin.phase = phase;
        // Arm the retry pause on the first turn the origin is live on TCP without a QUIC side, regardless of how QUIC ended
        let is_without_quic = matches!(
            &origin.phase,
            Phase::Live { main, side: None } if main.transport() == Transport::Tcp
        );
        origin.quic_lost_at = is_without_quic.then(|| origin.quic_lost_at.unwrap_or(now));
        origin.fail_other_key_calls(&self.results, &self.wake);
        if self.transports.quic && origin.needs_quic_side(now, unix_secs) {
            self.start_quic_side(key, origin, now, unix_secs);
        }
        origin.fail_quic_only_jobs(self.transports.quic, &self.results, &self.wake);
        origin.fail_crowded_streams(unix_secs, &self.results, &self.wake);
        origin.update_keep_alive(now);
        origin.clear_idle_probe();
        self.retire_idle_tcp_side(key, origin, now);
        if origin.jobs.is_empty() && !matches!(origin.phase, Phase::Live { .. }) {
            let phase = mem::replace(&mut origin.phase, Phase::Resolving);
            self.retire_phase(key, phase, now);
            return false;
        }
        true
    }

    fn step_race(
        &mut self,
        key: &OriginKey,
        origin: &mut Origin,
        mut race: Box<Race>,
        now: Instant,
        unix_secs: u64,
    ) -> RaceProgress {
        if race.racer.poll_timeout().is_some_and(|at| at <= now) {
            let action = race.racer.handle_timeout(now);
            self.apply_racer_action(key, &mut race, action, now);
        }
        for transport in [Transport::Quic, Transport::Tcp] {
            let Some(mut conn) = race.slot_mut(transport).take() else {
                continue;
            };
            if conn.started + HANDSHAKE_TIMEOUT <= now && conn.publisher.is_none() {
                let error = if conn.is_unanswered() {
                    AttemptError::Unanswered
                } else {
                    AttemptError::Connect("connection handshake timed out".to_owned())
                };
                self.lose(key, &mut race, transport, error, origin, conn, now);
                continue;
            }
            if conn.can_send_early() {
                let identity = self.configs.find_last_identity(key);
                origin.send_jobs(&mut conn, Some(identity), now, false);
            }
            let mut is_connected = false;
            let mut failure = None;
            // @SECURITY The key is judged and recorded where its signal stands in the batch, so a server that connects and
            // closes in one batch of datagrams cannot leave the ticket of an unjudged key in the config of the origin
            for signal in conn.take_signals(now, unix_secs) {
                match signal {
                    Signal::Connected { not_after } => {
                        #[expect(
                            clippy::expect_used,
                            reason = "a connection reads the key of its server before it signals"
                        )]
                        let shown = (conn.publisher.as_ref()).expect("a connection reads its key before it signals");
                        if let Some(error) =
                            (origin.pin.as_ref()).and_then(|pin| pin.find_conflict(shown, KeySource::Server))
                        {
                            failure = Some(AttemptError::PinRefused(error));
                            break;
                        }
                        self.configs.record_identity(key, shown.id, transport);
                        if transport == Transport::Quic {
                            self.configs.record_not_after(key, not_after);
                        }
                        is_connected = true;
                    }
                    Signal::Failed(error) => {
                        failure = Some(error);
                        break;
                    }
                    signal => origin.apply_signal(&mut conn, signal, now, &self.results, &self.wake, self.draw_wait),
                }
            }
            if let Some(error @ AttemptError::PinRefused(_)) = failure {
                return self.refuse_pin_mismatch(key, race, transport, error, conn, now);
            }
            if let Some(error) = failure {
                self.lose(key, &mut race, transport, error, origin, conn, now);
                continue;
            }
            origin.hand_off_streams(&mut conn, now, &self.results, &self.wake, self.draw_wait);
            if is_connected {
                if !conn.keeps_early_streams() {
                    origin.clear_sent(transport);
                    conn.clear_early();
                }
                match transport {
                    Transport::Quic => {
                        let action = race.racer.handle_quic_connected();
                        self.apply_racer_action(key, &mut race, action, now);
                    }
                    Transport::Tcp => race.racer.handle_tcp_connected(),
                }
            }
            *race.slot_mut(transport) = Some(conn);
        }
        match race.racer {
            ConnectRacer::Won(transport) => {
                #[expect(
                    clippy::expect_used,
                    reason = "the racer names a winner once its slot holds the connection"
                )]
                let mut main = race
                    .slot_mut(transport)
                    .take()
                    .expect("a transport wins with its connection");
                let mut side = race.quic.take();
                if let Some(conn) = race.tcp.take() {
                    self.retire_conn(key, conn, now);
                }
                if let Some(quic) = &mut side {
                    origin.restore_sent(quic);
                }
                origin.send_jobs(&mut main, None, now, false);
                RaceProgress::Won { main, side }
            }
            ConnectRacer::Lost => RaceProgress::Lost(race),
            _ => RaceProgress::Racing(race),
        }
    }

    /// A key the pin refuses ends the origin, so the other transport and the next address are not tried.
    fn refuse_pin_mismatch(
        &mut self,
        key: &OriginKey,
        mut race: Box<Race>,
        transport: Transport,
        error: AttemptError,
        conn: Conn,
        now: Instant,
    ) -> RaceProgress {
        for conn in [Some(conn), race.quic.take(), race.tcp.take()].into_iter().flatten() {
            self.retire_conn(key, conn, now);
        }
        self.configs.forget(key);
        match transport {
            Transport::Quic => race.quic_error = Some(error),
            Transport::Tcp => race.tcp_error = Some(error),
        }
        RaceProgress::Lost(race)
    }

    fn race_next_address(&mut self, key: &OriginKey, origin: &mut Origin, race: Race, now: Instant) -> Option<Phase> {
        let Race {
            mut remaining,
            quic_error,
            tcp_error,
            last_error,
            ..
        } = race;
        let last_error = match decide_after_lost(quic_error, tcp_error, last_error) {
            LossVerdict::Fail(error) => {
                origin.fail_jobs(&error, &self.results, &self.wake);
                return None;
            }
            LossVerdict::TryNext(last_error) => last_error,
        };
        let Some(next) = remaining.pop_front() else {
            origin.fail_jobs(&last_error, &self.results, &self.wake);
            return None;
        };
        match self.start_race(key, next, remaining, Some(last_error), now) {
            Ok(race) => Some(Phase::Racing(race)),
            Err(error) => {
                origin.fail_jobs(&error, &self.results, &self.wake);
                None
            }
        }
    }

    /// Steps the side first, so a TCP side that fails moves its jobs onto `main` before `main` is judged, and two
    /// connections that fail in one turn race again once.
    fn step_live(
        &mut self,
        key: &OriginKey,
        origin: &mut Origin,
        mut main: Conn,
        mut side: Option<Conn>,
        now: Instant,
        unix_secs: u64,
    ) -> Option<Phase> {
        if let Some(quic) = side.take_if(|conn| conn.transport() == Transport::Quic) {
            side = self.step_quic_side(key, origin, &mut main, quic, now, unix_secs);
        }
        if let Some(tcp) = side.take_if(|conn| conn.transport() == Transport::Tcp) {
            side = self.step_tcp_side(key, origin, tcp, now, unix_secs);
        }
        let mut failure = None;
        for signal in main.take_signals(now, unix_secs) {
            match signal {
                Signal::Failed(error) => {
                    failure = Some(error);
                    break;
                }
                signal => origin.apply_signal(&mut main, signal, now, &self.results, &self.wake, self.draw_wait),
            }
        }
        self.hand_off_streams(origin, &mut main, now, unix_secs);
        // A picture that ended on `main` in this turn frees the budget for a held picture of the side, whose admission
        // ran before it
        if let Some(side) = side.as_mut() {
            origin.admit_pictures(side, now, &self.results, &self.wake, self.draw_wait);
        }
        if !origin.has_jobs_on(main.transport()) {
            main.clear_probe();
        }
        let lost = match failure {
            Some(error) => Some(error.into_lost_error()),
            None if main.has_lost_server(now) => {
                Some(LoadError::Io("server stopped responding on connection".to_owned()))
            }
            None => None,
        };
        let Some(error) = lost else {
            return self.keep_live(key, origin, main, side, now, unix_secs);
        };
        self.retire_conn(key, main, now);
        if let Some(mut tcp) = side.take_if(|conn| conn.transport() == Transport::Tcp) {
            origin.keep_jobs_sent_on(Transport::Quic, &error, &self.results, &self.wake);
            origin.admit_pictures(&mut tcp, now, &self.results, &self.wake, self.draw_wait);
            return self.keep_live(key, origin, tcp, None, now, unix_secs);
        }
        if let Some(quic) = side {
            self.retire_conn(key, quic, now);
        }
        origin.keep_jobs_to_race_again(&error, &self.results, &self.wake);
        self.race_again(key, origin, now)
    }

    /// Swaps a QUIC side whose handshake completes with a TCP `main` of the same publisher. Every failure of the side
    /// retires it without an error, since TCP already checked the delegation and anyone on the path can forge the
    /// close of an Initial.
    fn step_quic_side(
        &mut self,
        key: &OriginKey,
        origin: &mut Origin,
        main: &mut Conn,
        mut side: Conn,
        now: Instant,
        unix_secs: u64,
    ) -> Option<Conn> {
        if side.started + HANDSHAKE_TIMEOUT <= now {
            self.retire_conn(key, side, now);
            return None;
        }
        let mut is_connected = false;
        for signal in side.take_signals(now, unix_secs) {
            match signal {
                Signal::Connected { not_after } => {
                    let Some(shown) = (side.publisher.as_ref())
                        .filter(|_| side.publisher == main.publisher)
                        .map(|shown| shown.id)
                    else {
                        self.configs.forget(key);
                        self.retire_conn(key, side, now);
                        return None;
                    };
                    self.configs.record_identity(key, shown, Transport::Quic);
                    self.configs.record_not_after(key, not_after);
                    is_connected = true;
                }
                Signal::Failed(_) => {
                    self.retire_conn(key, side, now);
                    return None;
                }
                Signal::Bytes { .. } | Signal::End { .. } | Signal::Reset { .. } => {}
            }
        }
        if !is_connected {
            return Some(side);
        }
        mem::swap(main, &mut side);
        origin.send_jobs(main, None, now, false);
        Some(side)
    }

    /// Starts a QUIC side attempt toward the live TCP peer, or records a loss at `now` so waiting `quic_only` jobs fail
    /// in this turn.
    fn start_quic_side(&mut self, key: &OriginKey, origin: &mut Origin, now: Instant, unix_secs: u64) {
        let address = match &mut origin.phase {
            Phase::Live { main, .. } => main.tcp_mut().and_then(|tcp| tcp.find_peer_address()),
            Phase::Resolving | Phase::Racing(_) => None,
        };
        let attempt = address.and_then(|address| {
            let configs = self.configs.find_or_build(key, unix_secs).ok()?;
            let server_name = key.host.format_server_name();
            self.connect_quic(address, configs.quic, &server_name, now).ok()
        });
        match attempt {
            Some(conn) => origin.install_quic_side(conn),
            None => origin.quic_lost_at = Some(now),
        }
    }

    fn step_tcp_side(
        &mut self,
        key: &OriginKey,
        origin: &mut Origin,
        mut side: Conn,
        now: Instant,
        unix_secs: u64,
    ) -> Option<Conn> {
        let mut failure = None;
        for signal in side.take_signals(now, unix_secs) {
            match signal {
                Signal::Failed(error) => {
                    failure = Some(error);
                    break;
                }
                signal => origin.apply_signal(&mut side, signal, now, &self.results, &self.wake, self.draw_wait),
            }
        }
        self.hand_off_streams(origin, &mut side, now, unix_secs);
        let Some(error) = failure else {
            return Some(side);
        };
        self.retire_conn(key, side, now);
        let error = error.into_lost_error();
        origin.keep_jobs_sent_on(Transport::Tcp, &error, &self.results, &self.wake);
        None
    }

    // The expiry ends the streams after the signals of a turn and ahead of their hand-off, so a head or bytes that came in
    // the turn of the expiry reach the guest only as the end of the stream
    fn hand_off_streams(&self, origin: &mut Origin, conn: &mut Conn, now: Instant, unix_secs: u64) {
        if conn.is_expired(unix_secs) {
            origin.end_streams(conn, &self.results, &self.wake);
        }
        origin.hand_off_streams(conn, now, &self.results, &self.wake, self.draw_wait);
    }

    fn keep_live(
        &mut self,
        key: &OriginKey,
        origin: &mut Origin,
        mut main: Conn,
        mut side: Option<Conn>,
        now: Instant,
        unix_secs: u64,
    ) -> Option<Phase> {
        // @INVARIANT An expired connection sends no new job and drains its sent jobs for `ORPHAN_ACTION_WAIT` at most, so
        // a slow call does not hold the loads of the origin. A job it still carries then races again or ends
        if main.is_expired(unix_secs) {
            for conn in [Some(&mut main), side.as_mut()].into_iter().flatten() {
                origin.end_streams(conn, &self.results, &self.wake);
            }
            let drain_ends_at = *main.expired_at.get_or_insert(now) + ORPHAN_ACTION_WAIT;
            if now < drain_ends_at && origin.jobs.iter().any(|job| job.sent.is_some()) {
                return Some(Phase::Live { main, side });
            }
            for conn in [Some(main), side].into_iter().flatten() {
                let transport = conn.transport();
                origin.keep_jobs_sent_on(transport, &LoadError::Truncated, &self.results, &self.wake);
                self.retire_conn(key, conn, now);
            }
            return self.race_again(key, origin, now);
        }
        origin.send_jobs(&mut main, None, now, true);
        Some(Phase::Live { main, side })
    }

    fn race_again(&mut self, key: &OriginKey, origin: &mut Origin, now: Instant) -> Option<Phase> {
        if origin.jobs.is_empty() {
            return None;
        }
        match self.start_lookup(key, now) {
            Ok(phase) => Some(phase),
            Err(error) => {
                origin.fail_jobs(&error, &self.results, &self.wake);
                None
            }
        }
    }

    fn retire_idle_tcp_side(&mut self, key: &OriginKey, origin: &mut Origin, now: Instant) {
        let has_tcp_side = matches!(
            &origin.phase,
            Phase::Live { side: Some(side), .. } if side.transport() == Transport::Tcp
        );
        if !has_tcp_side || origin.has_jobs_on(Transport::Tcp) {
            return;
        }
        if let Phase::Live { side, .. } = &mut origin.phase
            && let Some(tcp) = side.take()
        {
            self.retire_conn(key, tcp, now);
        }
    }

    fn lose(
        &mut self,
        key: &OriginKey,
        race: &mut Race,
        transport: Transport,
        error: AttemptError,
        origin: &mut Origin,
        conn: Conn,
        now: Instant,
    ) {
        origin.clear_sent(transport);
        self.retire_conn(key, conn, now);
        let refused = match transport {
            Transport::Quic => race.quic_refused.take(),
            Transport::Tcp => race.tcp_refused.take(),
        };
        let is_pinned = |genesis: [u8; 32]| {
            origin.pin.is_none_or(|pin| {
                pin.host.is_none_or(|host| host.genesis == genesis)
                    && pin.position.is_none_or(|position| position.genesis == genesis)
            })
        };
        let error = match (error, refused) {
            (AttemptError::Tls(_), Some(refused)) if is_pinned(refused.genesis) => {
                AttemptError::Validity(refused.refusal)
            }
            (error, _) => error,
        };
        match transport {
            Transport::Quic => {
                race.quic_error = Some(error);
                let action = race.racer.handle_quic_terminal_error();
                self.apply_racer_action(key, race, action, now);
            }
            Transport::Tcp => {
                let is_refused = matches!(error, AttemptError::Refused(_));
                race.tcp_error = Some(error);
                race.racer.handle_tcp_terminal_error();
                // If TCP is refused before QUIC receives any datagram, the port is closed so abort QUIC immediately too
                if is_refused
                    && race.quic.as_ref().is_some_and(Conn::is_unanswered)
                    && let Some(quic) = race.quic.take()
                {
                    origin.clear_sent(Transport::Quic);
                    self.retire_conn(key, quic, now);
                    let action = race.racer.handle_quic_terminal_error();
                    self.apply_racer_action(key, race, action, now);
                }
            }
        }
    }

    fn end_origin(&mut self, key: &OriginKey, error: LoadError, now: Instant) {
        if let Some(mut origin) = self.origins.remove(key) {
            origin.fail_jobs(&error, &self.results, &self.wake);
            self.retire_phase(key, origin.phase, now);
        }
    }

    fn retire_phase(&mut self, key: &OriginKey, phase: Phase, now: Instant) {
        match phase {
            Phase::Resolving => {}
            Phase::Racing(race) => {
                for conn in [race.quic, race.tcp].into_iter().flatten() {
                    self.retire_conn(key, conn, now);
                }
            }
            Phase::Live { main, side } => {
                for conn in [Some(main), side].into_iter().flatten() {
                    self.retire_conn(key, conn, now);
                }
            }
        }
    }

    fn retire_conn(&mut self, key: &OriginKey, conn: Conn, now: Instant) {
        let is_unjudged = conn.publisher.is_none();
        match conn.link {
            Link::Quic(mut quic) => {
                // @SECURITY rustls stores the ticket of a server as soon as its handshake ends, so a connection retired
                // before its key was judged takes the config of the origin with it
                if is_unjudged && !quic.connection.crypto_session().is_handshaking() {
                    self.configs.forget(key);
                }
                quic.connection.close(now, VarInt::from_u32(0), bytes::Bytes::new());
                self.closing.push(quic);
            }
            Link::Tcp(mut tcp) => tcp.deregister(self.poll.registry()),
        }
    }

    fn flush(&mut self, now: Instant) {
        let Self {
            poll,
            udp,
            origins,
            closing,
            buffers,
            ..
        } = self;
        for conn in origins.values_mut().flat_map(|origin| origin.phase.conns_mut()) {
            match &mut conn.link {
                Link::Quic(quic) => {
                    if let Some(udp) = udp.get_mut(quic.family).and_then(Option::as_mut) {
                        udp.flush(quic, now, &mut buffers.send);
                    }
                }
                Link::Tcp(tcp) => {
                    tcp.flush(&mut buffers.scratch);
                    tcp.rearm(poll.registry());
                }
            }
        }
        closing.retain_mut(|quic| {
            if let Some(udp) = udp.get_mut(quic.family).and_then(Option::as_mut) {
                udp.flush(quic, now, &mut buffers.send);
            }
            while quic.connection.poll().is_some() {}
            !quic.is_drained
        });
        for (udp, token) in udp.iter_mut().zip(UDP_TOKENS) {
            if let Some(udp) = udp {
                udp.port.rearm(poll.registry(), token);
            }
        }
    }

    fn find_next_deadline(&mut self, now: Instant, unix_secs: u64) -> Option<Instant> {
        let mut next: Option<Instant> = None;
        let mut take = |at: Option<Instant>| {
            if let Some(at) = at {
                next = Some(next.map_or(at, |next| next.min(at)));
            }
        };
        take(self.udp_paused_until);
        for quic in &mut self.closing {
            take(quic.connection.poll_timeout());
        }
        for origin in self.origins.values_mut() {
            for job in &origin.jobs {
                take(job.deadline);
                take(job.retry_at);
            }
            if let Phase::Racing(race) = &origin.phase {
                take(race.racer.poll_timeout());
            }
            for conn in origin.phase.conns_mut() {
                if conn.publisher.is_none() {
                    take(Some(conn.started + HANDSHAKE_TIMEOUT));
                }
                let transport = conn.transport();
                let carries_stream = origin
                    .jobs
                    .iter()
                    .any(|job| job.is_streaming() && job.sent.is_some_and(|sent| sent.stream.transport() == transport));
                if carries_stream && let Some(not_after) = conn.not_after {
                    let wait_secs = not_after.saturating_sub(unix_secs).min(MAX_EXPIRY_POLL_SECS);
                    take(now.checked_add(Duration::from_secs(wait_secs)));
                }
                take(conn.expired_at.map(|expired_at| expired_at + ORPHAN_ACTION_WAIT));
                take(conn.probe_deadline());
                take(conn.ping_deadline());
                match &mut conn.link {
                    Link::Quic(quic) => take(quic.connection.poll_timeout()),
                    Link::Tcp(tcp) => {
                        if tcp.has_failure() {
                            take(Some(conn.started));
                        } else {
                            take(tcp.mux_mut().poll_timeout());
                        }
                    }
                }
            }
        }
        next
    }

    /// Fails all queued and active jobs with `reason`, reporting unsent jobs as connect failures and sent jobs as lost
    /// connections.
    fn shut_down(&mut self, reason: &str) {
        let unsent = LoadError::Connect(reason.to_owned());
        let error = &LoadError::Io(reason.to_owned());
        while let Ok(command) = self.commands.try_recv() {
            let failure = match command {
                Command::Load { ticket, kind, .. } => build_failure(ticket, &kind, error),
                Command::Call { ticket, request, .. } => {
                    build_failure(ticket, &JobKind::from_request(request), &unsent)
                }
                _ => continue,
            };
            notify(&self.results, &self.wake, failure);
        }
        for (_, origin) in self.origins.drain() {
            for job in origin.jobs {
                let error = if job.sent.is_none() { &unsent } else { error };
                report_failure(&self.results, &self.wake, &job, error);
            }
        }
    }

    #[cfg(test)]
    fn close_idle_connections(&mut self, now: Instant) {
        let idle: Vec<OriginKey> = self
            .origins
            .iter()
            .filter(|(_, origin)| matches!(origin.phase, Phase::Live { .. }) && origin.jobs.is_empty())
            .map(|(key, _)| key.clone())
            .collect();
        for key in idle {
            if let Some(origin) = self.origins.remove(&key) {
                self.retire_phase(&key, origin.phase, now);
            }
        }
    }
}

/// Chooses the terminal error or next-address fallback once both transports fail on an address.
/// `KeyMismatch` takes priority over other TLS alerts, while connect errors advance to the next address. An address
/// that answered on neither transport yields `Unanswered`, and a connect error of any address goes first.
fn decide_after_lost(
    quic: Option<AttemptError>,
    tcp: Option<AttemptError>,
    last_error: Option<LoadError>,
) -> LossVerdict {
    let errors = [tcp, quic];
    if let Some(error) = errors
        .iter()
        .flatten()
        .find(|error| matches!(error, AttemptError::PinRefused(_)))
    {
        return LossVerdict::Fail(error.clone().into_load_error());
    }
    if errors.iter().flatten().any(|error| *error == AttemptError::KeyMismatch) {
        return LossVerdict::Fail(LoadError::KeyMismatch);
    }
    if let Some(error) = errors
        .iter()
        .flatten()
        .find(|error| matches!(error, AttemptError::Validity(_)))
        .or_else(|| {
            errors.iter().flatten().find(|error| {
                matches!(
                    error,
                    AttemptError::Tls(_) | AttemptError::NotNakServer | AttemptError::NoNakProtocol
                )
            })
        })
    {
        return LossVerdict::Fail(error.clone().into_load_error());
    }
    let is_unanswered = errors.iter().flatten().any(|error| *error == AttemptError::Unanswered);
    let connect = errors.into_iter().flatten().find_map(|error| match error {
        AttemptError::Connect(reason) | AttemptError::Refused(reason) => Some(LoadError::Connect(reason)),
        _ => None,
    });
    LossVerdict::TryNext(
        connect
            .or(last_error)
            .or(is_unanswered.then_some(LoadError::Unanswered))
            .unwrap_or_else(|| LoadError::Connect("server did not respond".to_owned())),
    )
}

fn find_tcp(origins: &mut HashMap<OriginKey, Origin>, token: Token) -> Option<&mut TcpConn> {
    origins
        .values_mut()
        .flat_map(|origin| origin.phase.conns_mut())
        .filter_map(Conn::tcp_mut)
        .find(|conn| conn.token == token)
}

/// A connection reads its key before it delivers an answer, and the zero key of the fallback matches no app.
fn read_shown_identity(conn: &Conn) -> PublisherIdentity {
    (conn.publisher.as_ref()).map_or(PublisherIdentity::unrotated([0; 32]), |chain| chain.id)
}

/// The chain of `read_shown_identity`, for the check of each entry of a catalog.
fn copy_shown_chain(conn: &Conn) -> PublisherChain {
    (conn.publisher.clone()).unwrap_or_else(|| PublisherChain::from_chain([0; 32], None))
}

fn draw_random_wait(cap: Duration) -> Duration {
    let cap_ns = cap.as_nanos() as u64;
    let random = getrandom::u64().unwrap_or(cap_ns / 2);
    Duration::from_nanos(random % (cap_ns + 1))
}

/// Upper bound (`min(2 s, 100 ms * 2^retry)`) on the jittered backoff before `Busy` retry attempt `retry`.
fn calculate_busy_wait_cap(retry: u32) -> Duration {
    (BUSY_RETRY_BASE * 2u32.pow(retry)).min(MAX_BUSY_RETRY_WAIT)
}

fn count_streams_on(jobs: &[Job], transport: Transport) -> usize {
    count_sent_on(jobs, transport, Job::opens_stream)
}

fn count_guest_jobs_on(jobs: &[Job], transport: Transport) -> usize {
    count_sent_on(jobs, transport, Job::is_guest_request)
}

fn count_sent_on(jobs: &[Job], transport: Transport, is_counted: fn(&Job) -> bool) -> usize {
    (jobs.iter())
        .filter(|job| is_counted(job))
        .filter(|job| job.sent.is_some_and(|sent| sent.stream.transport() == transport))
        .count()
}

fn collect_picture_bytes(jobs: &[Job]) -> HashMap<u64, InstancePictures> {
    let mut instances: HashMap<u64, InstancePictures> = HashMap::new();
    for job in jobs.iter().filter(|job| job.sent.is_some()) {
        let (Some(len), Some(instance)) = (job.find_picture_len(), job.instance()) else {
            continue;
        };
        let pictures = instances.entry(instance).or_default();
        pictures.bytes += len;
        pictures.count += 1;
    }
    instances
}

/// The first held picture on `transport` that the budget of its instance fits, where a picture fits when its instance
/// does not have an admitted picture or when the admitted ones and it stay under `PICTURE_BYTES_BUDGET`. The first held
/// picture of an instance that does not fit holds back the pictures of that instance after it, and a held picture of the
/// other transport that fits counts as admitted there.
fn find_admitted_picture(jobs: &[Job], transport: Transport) -> Option<usize> {
    let mut admitted: HashMap<u64, u64> = HashMap::new();
    for job in jobs.iter().filter(|job| job.is_admitted_picture()) {
        let (Some(len), Some(instance)) = (job.find_picture_len(), job.instance()) else {
            continue;
        };
        *admitted.entry(instance).or_default() += len;
    }
    let mut held_back: Vec<u64> = Vec::new();
    for (index, job) in jobs.iter().enumerate() {
        if !job.is_held_picture() {
            continue;
        }
        let (Some(len), Some(instance)) = (job.find_picture_len(), job.instance()) else {
            continue;
        };
        if held_back.contains(&instance) {
            continue;
        }
        let fits = (admitted.get(&instance)).is_none_or(|&bytes| bytes + len <= PICTURE_BYTES_BUDGET);
        if !fits {
            held_back.push(instance);
            continue;
        }
        if job.sent.is_some_and(|sent| sent.stream.transport() == transport) {
            return Some(index);
        }
        *admitted.entry(instance).or_default() += len;
    }
    None
}

/// An empty body comes only from `NakUpToDate`, since the image of `FLIGHT1_NAK_FOLLOWS` holds at least its header.
fn build_image_kind(
    job: &mut Job,
    conn: &Conn,
    body: Vec<u8>,
    slug: String,
    has_route_payload: bool,
    now: Instant,
) -> NetEventKind {
    let cached_image = job.cached_image.take().filter(|_| body.is_empty());
    let is_cached = cached_image.is_some();
    let body = cached_image.map_or(body, |cached| cached.image.to_vec());
    NetEventKind::Load(Ok(Fetched::App(FetchedApp {
        body,
        publisher: read_shown_identity(conn),
        sent_early: job.sent.is_some_and(|sent| sent.is_early),
        has_route_payload,
        was_tcp: conn.transport() == Transport::Tcp,
        load: RemoteLoad {
            slug,
            tx_bytes: job.tx_bytes,
            rx_bytes: job.rx_bytes,
            timings: LoadTimings {
                connect_us: calculate_us_between(job.started, conn.connected_at.unwrap_or(now)),
                first_byte_us: calculate_us_between(job.started, job.first_byte_at.unwrap_or(now)),
                total_us: calculate_us_between(job.started, now),
            },
            rtt_us: job.rtt_us,
            is_cached,
        },
    })))
}

fn find_stop_code(job: &Job) -> u32 {
    if job.is_prefetch {
        ERR_PREFETCH_UNUSED
    } else {
        ERR_CANCELLED
    }
}

/// Sends a terminal job failure unless `job` is an orphaned `ACTION` whose instance already dropped.
fn report_failure(results: &Sender<NetEvent>, wake: &WakeProxy, job: &Job, error: &LoadError) {
    if job.is_orphaned {
        return;
    }
    let mut failure = build_failure(job.ticket, &job.kind, error);
    if let NetEventKind::Call(result) = &mut failure.kind {
        mark_call_result(job, result);
    }
    notify(results, wake, failure);
}

/// Populates `CQE_DEGRADED` (when sent over TCP), `CQE_0RTT_USED` (when sent in early data), and `rtt_us` on `result`.
fn mark_call_result(job: &Job, result: &mut CallResult) {
    if job.last_transport == Some(Transport::Tcp) {
        result.flags |= CQE_DEGRADED;
    }
    if job.sent.is_some_and(|sent| sent.is_early) {
        result.flags |= CQE_0RTT_USED;
    }
    result.rtt_us = job.rtt_us;
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct OriginKey {
    host: Host,
    port: u16,
    expected: Option<[u8; 32]>,
}

struct Lookup {
    key: OriginKey,
    result: Result<Vec<IpAddr>, String>,
}

#[derive(Default)]
struct InstancePictures {
    bytes: u64,
    count: usize,
}

impl InstancePictures {
    fn has_room(&self, len: u64) -> bool {
        self.count == 0 || self.bytes + len <= PICTURE_BYTES_BUDGET
    }
}

struct Buffers {
    recv: Vec<u8>,
    send: Vec<u8>,
    tcp_read: Vec<u8>,
    scratch: Vec<u8>,
}

/// The most that one turn reads from one socket.
#[derive(Copy, Clone)]
struct TurnBudget {
    tcp_bytes: usize,
    udp_datagrams: usize,
}

#[derive(Debug, PartialEq, Eq)]
enum LossVerdict {
    Fail(LoadError),
    TryNext(LoadError),
}

enum RaceProgress {
    Racing(Box<Race>),
    Won { main: Conn, side: Option<Conn> },
    Lost(Box<Race>),
}

#[rustfmt::skip]
struct Origin {
    jobs         : Vec<Job>,
    phase        : Phase,
    /// Expected publisher key from the latest load on this origin, checked against every handshake.
    pin          : Option<PinExpectation>,
    /// Per-origin `Busy` retry budget in half-tokens. Each `Busy` spends one token, each answer refunds half a token
    /// (plus the token from the last `Busy` when a retried job succeeds), and retries require a balance above
    /// `BUSY_RETRY_FLOOR_HALVES`.
    busy_tokens  : u32,
    /// First turn the origin was live on a TCP `main` without a QUIC side, anchoring `QUIC_RETRY_PAUSE`.
    quic_lost_at : Option<Instant>,
}

impl Origin {
    /// Opens streams for ready unsent jobs on `conn`, loads and symbol tables first, then the calls of the guests up to
    /// `MAX_GUEST_CONN_JOBS`, then their streams up to `MAX_STREAM_JOBS`, then the pictures while the connection carries
    /// fewer than `MAX_PICTURE_CONN_JOBS` jobs, and starts a liveness probe when it reuses a QUIC connection that did not
    /// carry a job. Pinned jobs enter `0-RTT` only when `pin` accepts `early` as resumed, and calls require `pin` to
    /// accept `conn.publisher`. Jobs in `Busy` backoff, `1-RTT`-only jobs during `0-RTT`, `quic_only` jobs on TCP, and a
    /// picture of a known length that the budget of its instance does not fit wait.
    fn send_jobs(&mut self, conn: &mut Conn, early: Option<Option<PublisherIdentity>>, now: Instant, is_reused: bool) {
        let transport = conn.transport();
        let was_idle = !self.has_jobs_on(transport);
        let mut has_sent = false;
        let is_early = early.is_some();
        let is_tcp = transport == Transport::Tcp;
        let rtt_us = conn.rtt().map(|rtt| rtt.as_micros() as u64);
        let mut guest_jobs = count_guest_jobs_on(&self.jobs, transport);
        let mut streams = count_streams_on(&self.jobs, transport);
        let mut sent_jobs = count_sent_on(&self.jobs, transport, |_| true);
        let mut picture_bytes = (self.jobs.iter())
            .any(|job| job.sent.is_none() && job.find_picture_len().is_some())
            .then(|| collect_picture_bytes(&self.jobs));
        'tiers: for tier in 0..SEND_TIERS {
            let waiting = (self.jobs.iter_mut()).filter(|job| job.sent.is_none() && job.send_tier() == tier);
            for job in waiting {
                let is_guest = job.is_guest_request();
                let is_stream = job.opens_stream();
                let is_picture = job.is_picture();
                if (is_guest && guest_jobs >= MAX_GUEST_CONN_JOBS)
                    || (is_stream && streams >= MAX_STREAM_JOBS)
                    || (is_picture && sent_jobs >= MAX_PICTURE_CONN_JOBS)
                {
                    continue;
                }
                let known = (job.find_picture_len()).zip(job.instance());
                if let (Some((len, instance)), Some(bytes)) = (known, &picture_bytes)
                    && !(bytes.get(&instance)).is_none_or(|held| held.has_room(len))
                {
                    continue;
                }
                let is_waiting = job.retry_at.is_some();
                let is_key_shown = match (job.pin, early) {
                    (None, _) => true,
                    (Some(pin), Some(identity)) => identity.is_some_and(|identity| pin.accepts_resumed(&identity)),
                    (Some(pin), None) => {
                        !is_guest
                            || (conn.publisher.as_ref())
                                .is_some_and(|shown| pin.find_conflict(shown, KeySource::Server).is_none())
                    }
                };
                if is_waiting || !is_key_shown || (is_early && !job.can_send_early()) || (is_tcp && job.is_quic_only())
                {
                    continue;
                }
                let head = job.build_request_head(is_early);
                let body = job.request_body();
                let len = head.len() + body.len();
                let credit = job.calculate_response_credit();
                let Some(stream) = conn.open(head, body, credit, job.calculate_quic_window()) else {
                    break 'tiers;
                };
                job.mark_sent(Sent { stream, is_early }, len, now);
                job.rtt_us = rtt_us.unwrap_or(job.rtt_us);
                job.start_reads(conn, stream, now);
                if is_picture {
                    job.deadline = Some(now + LOAD_TIMEOUT);
                }
                if let (Some((len, instance)), Some(bytes)) = (known, &mut picture_bytes) {
                    let pictures = bytes.entry(instance).or_default();
                    pictures.bytes += len;
                    pictures.count += 1;
                }
                has_sent = true;
                guest_jobs += usize::from(is_guest);
                streams += usize::from(is_stream);
                sent_jobs += 1;
            }
        }
        // @INVARIANT The fast idle-reuse probe (`FALLBACK_DELAY` floor) starts only on a connection that carried no job,
        // since a busy connection carrying a stream or slow call uses the 5 s `HANDSHAKE_TIMEOUT` probe on its 15 s
        // keep-alive PING instead so brief ACK gaps never tear down an active stream
        if has_sent && is_reused && was_idle {
            conn.start_probe(now, FALLBACK_DELAY);
        }
    }

    fn has_jobs_on(&self, transport: Transport) -> bool {
        self.jobs
            .iter()
            .any(|job| job.sent.is_some_and(|sent| sent.stream.transport() == transport))
    }

    /// Clears the probe of a live `main` while its transport does not carry a job, so a job that drains on a TCP side
    /// does not leave a stale probe armed on QUIC.
    fn clear_idle_probe(&mut self) {
        let is_idle = match &self.phase {
            Phase::Live { main, .. } => main.probe_deadline().is_some() && !self.has_jobs_on(main.transport()),
            Phase::Resolving | Phase::Racing(_) => false,
        };
        if is_idle && let Phase::Live { main, .. } = &mut self.phase {
            main.clear_probe();
        }
    }

    fn restore_sent(&mut self, conn: &mut Conn) {
        for job in &mut self.jobs {
            if let Some(sent) = job.sent
                && sent.stream.transport() == conn.transport()
            {
                conn.abandon(sent.stream, ERR_CANCELLED);
                job.sent = None;
            }
        }
    }

    /// Fails the streams that wait while the live connection carries `MAX_STREAM_JOBS` streams, so the calls and loads of
    /// every View on the origin keep the other slots of the connection.
    fn fail_crowded_streams(&mut self, unix_secs: u64, results: &Sender<NetEvent>, wake: &WakeProxy) {
        let Phase::Live { main, .. } = &self.phase else {
            return;
        };
        let transport = main.transport();
        if main.is_expired(unix_secs) || count_streams_on(&self.jobs, transport) < MAX_STREAM_JOBS {
            return;
        }
        self.jobs.retain(|job| {
            let waits_for_quic = transport == Transport::Tcp && job.is_quic_only();
            if job.sent.is_some() || !job.opens_stream() || waits_for_quic {
                return true;
            }
            let mut result = CallResult::fail(TRANSPORT_ERR_TOO_MANY_OPS);
            mark_call_result(job, &mut result);
            let kind = NetEventKind::Call(result);
            notify(
                results,
                wake,
                NetEvent {
                    ticket: job.ticket,
                    kind,
                },
            );
            false
        });
    }

    fn needs_quic_side(&self, now: Instant, unix_secs: u64) -> bool {
        let Phase::Live { main, side: None } = &self.phase else {
            return false;
        };
        main.transport() == Transport::Tcp
            && !main.is_expired(unix_secs)
            && self
                .quic_lost_at
                .is_some_and(|lost_at| now >= lost_at + QUIC_RETRY_PAUSE)
            && (self.jobs.iter()).any(|job| job.sent.is_none() && job.is_quic_only())
    }

    /// Installs a QUIC attempt as the live `side` and clears `quic_lost_at` so a next-turn failure starts a fresh pause.
    fn install_quic_side(&mut self, conn: Conn) {
        if let Phase::Live { side, .. } = &mut self.phase {
            *side = Some(conn);
        }
        self.quic_lost_at = None;
    }

    /// Immediately fails unsent `quic_only` jobs when QUIC is disabled or the origin has neither a live QUIC connection
    /// nor a QUIC handshake in progress.
    fn fail_quic_only_jobs(&mut self, has_quic: bool, results: &Sender<NetEvent>, wake: &WakeProxy) {
        let has_quic_conn = |conn: &Conn| conn.transport() == Transport::Quic;
        let can_reach_quic = has_quic
            && match &self.phase {
                Phase::Resolving => true,
                Phase::Racing(race) => race.quic.is_some(),
                Phase::Live { main, side } => has_quic_conn(main) || side.as_ref().is_some_and(has_quic_conn),
            };
        if can_reach_quic {
            return;
        }
        self.jobs.retain(|job| {
            if job.sent.is_some() || !job.is_quic_only() {
                return true;
            }
            let mut result = CallResult::fail(TRANSPORT_ERR_QUIC_UNAVAILABLE);
            mark_call_result(job, &mut result);
            let kind = NetEventKind::Call(result);
            let ticket = job.ticket;
            notify(results, wake, NetEvent { ticket, kind });
            false
        });
    }

    /// Fails unsent calls whose pinned guest key differs from the live `main` connection's publisher key (`step_quic_side`
    /// retires any `side` connection that presents a different key).
    fn fail_other_key_calls(&mut self, results: &Sender<NetEvent>, wake: &WakeProxy) {
        let Origin { jobs, phase, .. } = self;
        let Phase::Live { main, .. } = phase else {
            return;
        };
        let Some(shown) = &main.publisher else {
            return;
        };
        jobs.retain(|job| {
            let is_waiting_call = job.sent.is_none() && job.is_guest_request();
            let Some(pin) = job.pin.filter(|_| is_waiting_call) else {
                return true;
            };
            if pin.find_conflict(shown, KeySource::Server).is_none() {
                return true;
            }
            report_failure(results, wake, job, &LoadError::KeyMismatch);
            false
        });
    }

    /// Enables keep-alive pings on each transport that currently carries a call past `LONG_CALL_TIMEOUT`.
    fn update_keep_alive(&mut self, now: Instant) {
        let carries_long_call = |transport: Transport| {
            self.jobs
                .iter()
                .any(|job| job.needs_keep_alive() && job.sent.is_some_and(|sent| sent.stream.transport() == transport))
        };
        let wants = [Transport::Quic, Transport::Tcp].map(carries_long_call);
        for conn in self.phase.conns_mut() {
            let is_active = match conn.transport() {
                Transport::Quic => wants[0],
                Transport::Tcp => wants[1],
            };
            conn.set_keep_alive(is_active, now);
        }
    }

    /// Schedules a jittered retry for `jobs[index]` after `Busy`, or fails it with `LoadError::Busy` when the origin
    /// retry budget is depleted, `MAX_BUSY_RETRIES` is reached, or the backoff exceeds `job.deadline`.
    fn retry_busy(
        &mut self,
        index: usize,
        now: Instant,
        results: &Sender<NetEvent>,
        wake: &WakeProxy,
        draw_wait: fn(Duration) -> Duration,
    ) {
        let Some(job) = self.jobs.get_mut(index) else {
            return;
        };
        if !job.retries_busy() {
            let job = self.jobs.remove(index);
            report_failure(results, wake, &job, &LoadError::Busy);
            return;
        }
        let uses_bucket = job.uses_busy_bucket();
        let may_retry = !uses_bucket || self.busy_tokens > BUSY_RETRY_FLOOR_HALVES;
        if uses_bucket {
            self.busy_tokens = self.busy_tokens.saturating_sub(BUSY_TOKEN_HALVES);
            #[cfg(test)]
            LOWEST_BUSY_TOKEN_HALVES.fetch_min(self.busy_tokens, std::sync::atomic::Ordering::Relaxed);
        }
        if may_retry && job.busy_retries < MAX_BUSY_RETRIES {
            let retry_at = now + draw_wait(calculate_busy_wait_cap(job.busy_retries));
            if job.deadline.is_none_or(|deadline| retry_at <= deadline) {
                #[cfg(test)]
                BUSY_RETRIES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                job.busy_retries += 1;
                job.sent = None;
                job.retry_at = Some(retry_at);
                return;
            }
        }
        let job = self.jobs.remove(index);
        report_failure(results, wake, &job, &LoadError::Busy);
    }

    fn clear_sent(&mut self, transport: Transport) {
        for job in &mut self.jobs {
            if job.sent.is_some_and(|sent| sent.stream.transport() == transport) {
                job.sent = None;
            }
        }
    }

    fn apply_signal(
        &mut self,
        conn: &mut Conn,
        signal: Signal,
        now: Instant,
        results: &Sender<NetEvent>,
        wake: &WakeProxy,
        draw_wait: fn(Duration) -> Duration,
    ) {
        let (stream, bytes_len) = match &signal {
            Signal::Bytes { stream, bytes } => (*stream, bytes.len()),
            Signal::End { stream } | Signal::Reset { stream, .. } => (*stream, 0),
            Signal::Connected { .. } | Signal::Failed(_) => return,
        };
        let Some((index, job)) =
            (self.jobs.iter_mut().enumerate()).find(|(_, job)| job.sent.is_some_and(|sent| sent.stream == stream))
        else {
            return;
        };
        if job.is_orphaned {
            conn.abandon(stream, ERR_BODY_IGNORED);
            self.jobs.remove(index);
            return;
        }
        let progress = match signal {
            Signal::Bytes { bytes, .. } => job.feed_bytes(&bytes, now),
            Signal::End { .. } => job.handle_fin(),
            Signal::Reset { code, .. } if code == u64::from(ERR_BUSY) && job.retries_busy_reset() => JobProgress::Busy,
            Signal::Reset { code, .. } => JobProgress::Failed(LoadError::from_reset(code)),
            Signal::Connected { .. } | Signal::Failed(_) => return,
        };
        if let Some(rtt) = conn.rtt() {
            job.rtt_us = rtt.as_micros() as u64;
        }
        self.apply_progress(index, conn, stream, bytes_len, progress, now, results, wake, draw_wait);
    }

    #[allow(clippy::too_many_lines)]
    fn apply_progress(
        &mut self,
        index: usize,
        conn: &mut Conn,
        stream: StreamKey,
        bytes_len: usize,
        progress: JobProgress,
        now: Instant,
        results: &Sender<NetEvent>,
        wake: &WakeProxy,
        draw_wait: fn(Duration) -> Duration,
    ) {
        let Some(job) = self.jobs.get_mut(index) else {
            return;
        };
        match progress {
            JobProgress::Waiting if job.is_streaming() => {}
            JobProgress::Waiting => {
                // @INVARIANT A picture the budget did not admit leaves its TCP credit where its open put it, so the server
                // waits with at most one window, and its admission consumes what it took
                if bytes_len > 0 && !job.waits_for_admission() {
                    conn.consume(stream, bytes_len, job.read_window(bytes_len, now), now);
                }
                if let Some(prefix) = job.take_picture_prefix() {
                    let kind = NetEventKind::PicturePrefix(prefix);
                    let ticket = job.ticket;
                    notify(results, wake, NetEvent { ticket, kind });
                }
            }
            JobProgress::Resend => {
                conn.abandon(stream, ERR_CANCELLED);
                job.has_retried = true;
                job.sent = None;
                self.send_jobs(conn, None, now, false);
            }
            JobProgress::Busy => {
                conn.abandon(stream, ERR_CANCELLED);
                self.retry_busy(index, now, results, wake, draw_wait);
            }
            JobProgress::Done(Reply::Image {
                body,
                slug,
                route: Some(route),
            }) => {
                let kind = build_image_kind(job, conn, body, slug.clone(), true, now);
                let ticket = job.ticket;
                notify(results, wake, NetEvent { ticket, kind });
                let pin = (conn.publisher.as_ref()).and_then(|chain| PinExpectation::new(None, Some(chain.id)));
                job.start_route_query(slug, pin, now);
                let progress = job.feed_bytes(&route, now);
                self.apply_progress(index, conn, stream, bytes_len, progress, now, results, wake, draw_wait);
            }
            JobProgress::Done(reply) => {
                conn.abandon(stream, reply.stop_code());
                let mut job = self.jobs.remove(index);
                if reply.is_answer() && job.uses_busy_bucket() {
                    let returned = if job.busy_retries > 0 { BUSY_TOKEN_HALVES } else { 0 };
                    self.busy_tokens = (self.busy_tokens + BUSY_ANSWER_HALVES + returned).min(BUSY_BUCKET_HALVES);
                }
                let kind = match reply {
                    Reply::Image { body, slug, .. } => build_image_kind(&mut job, conn, body, slug, false, now),
                    Reply::Catalog { body } => {
                        let publisher = copy_shown_chain(conn);
                        match spawn_catalog_check(job.ticket, body, publisher, results, wake) {
                            Ok(()) => return,
                            Err(error) => NetEventKind::Load(Err(error)),
                        }
                    }
                    Reply::Symbols(table) => NetEventKind::Symbols(table),
                    Reply::Call { mut result, .. } => {
                        mark_call_result(&job, &mut result);
                        NetEventKind::Call(result)
                    }
                };
                notify(
                    results,
                    wake,
                    NetEvent {
                        ticket: job.ticket,
                        kind,
                    },
                );
            }
            JobProgress::Failed(error) => {
                conn.abandon(stream, ERR_CANCELLED);
                let job = self.jobs.remove(index);
                report_failure(results, wake, &job, &error);
            }
        }
    }

    // Delivers due stream chunks once per signal batch so a single read collects all packets received in the turn
    fn hand_off_streams(
        &mut self,
        conn: &mut Conn,
        now: Instant,
        results: &Sender<NetEvent>,
        wake: &WakeProxy,
        draw_wait: fn(Duration) -> Duration,
    ) {
        let transport = conn.transport();
        let mut index = 0;
        while let Some(job) = self.jobs.get(index) {
            let ticket = job.ticket;
            let is_on_conn = (job.sent).is_some_and(|sent| sent.stream.transport() == transport);
            if job.is_streaming() && is_on_conn {
                self.hand_off(index, conn, now, results, wake, draw_wait);
            }
            if self.jobs.get(index).is_some_and(|job| job.ticket == ticket) {
                index += 1;
            }
        }
        self.admit_pictures(conn, now, results, wake, draw_wait);
    }

    /// Admits in the order of the jobs. The signals of the read of an admitted picture may end it, so the walk runs again
    /// after each one.
    fn admit_pictures(
        &mut self,
        conn: &mut Conn,
        now: Instant,
        results: &Sender<NetEvent>,
        wake: &WakeProxy,
        draw_wait: fn(Duration) -> Duration,
    ) {
        if !self.jobs.iter().any(Job::is_held_picture) {
            return;
        }
        while let Some(index) = find_admitted_picture(&self.jobs, conn.transport()) {
            let Some(job) = self.jobs.get_mut(index) else {
                break;
            };
            #[expect(
                clippy::expect_used,
                reason = "find_admitted_picture returns held pictures, each of them sent"
            )]
            let sent = job.sent.expect("a held picture is sent");
            if !job.admit_picture(now) {
                conn.abandon(sent.stream, ERR_CANCELLED);
                let job = self.jobs.remove(index);
                let mut result = CallResult::fail(TRANSPORT_ERR_OUT_OF_MEMORY);
                mark_call_result(&job, &mut result);
                let kind = NetEventKind::Call(result);
                notify(
                    results,
                    wake,
                    NetEvent {
                        ticket: job.ticket,
                        kind,
                    },
                );
                continue;
            }
            conn.consume(sent.stream, job.rx_bytes, job.read_window(job.rx_bytes, now), now);
            for signal in conn.clear_read_demand(sent.stream) {
                self.apply_signal(conn, signal, now, results, wake, draw_wait);
            }
        }
    }

    // Delivers due results for a stream past its head (each requested chunk and the final empty completion), replenishing
    // TCP stream credit on delivery, pausing QUIC reads until the next demand, and crediting the `Busy` bucket on `OK` head
    fn hand_off(
        &mut self,
        index: usize,
        conn: &mut Conn,
        now: Instant,
        results: &Sender<NetEvent>,
        wake: &WakeProxy,
        draw_wait: fn(Duration) -> Duration,
    ) {
        let Some(job) = self.jobs.get_mut(index) else {
            return;
        };
        let Some(sent) = job.sent else {
            return;
        };
        let mut is_head = !job.has_handed_stream_head();
        let mut has_handed = false;
        while let Some(mut result) = job.take_stream_result() {
            if is_head {
                is_head = false;
                let returned = if job.busy_retries > 0 { BUSY_TOKEN_HALVES } else { 0 };
                self.busy_tokens = (self.busy_tokens + BUSY_ANSWER_HALVES + returned).min(BUSY_BUCKET_HALVES);
            }
            conn.consume(sent.stream, result.body.len(), MAX_STREAM_CHUNK_BYTES, now);
            mark_call_result(job, &mut result);
            let has_more = result.flags & CQE_MORE != 0;
            let kind = NetEventKind::Call(result);
            notify(
                results,
                wake,
                NetEvent {
                    ticket: job.ticket,
                    kind,
                },
            );
            if !has_more {
                conn.abandon(sent.stream, ERR_CANCELLED);
                self.jobs.remove(index);
                return;
            }
            has_handed = true;
        }
        if has_handed {
            self.pause_read(sent.stream, conn, now, results, wake, draw_wait);
        }
    }

    // A pause reads the reset that a server sent to the stream, which QUIC keeps unread at a demand of 0
    fn pause_read(
        &mut self,
        stream: StreamKey,
        conn: &mut Conn,
        now: Instant,
        results: &Sender<NetEvent>,
        wake: &WakeProxy,
        draw_wait: fn(Duration) -> Duration,
    ) {
        for signal in conn.set_read_demand(stream, 0) {
            self.apply_signal(conn, signal, now, results, wake, draw_wait);
        }
    }

    // A connection that retires or expires ends the streams past their head on it with `ResetOrTruncated`, so it waits
    // on none of them, and the guest opens them again on the next connection
    fn end_streams(&mut self, conn: &mut Conn, results: &Sender<NetEvent>, wake: &WakeProxy) {
        let transport = conn.transport();
        self.jobs.retain(|job| {
            let Some(sent) = job.sent.filter(|sent| sent.stream.transport() == transport) else {
                return true;
            };
            if !job.is_streaming() {
                return true;
            }
            conn.abandon(sent.stream, ERR_CANCELLED);
            report_failure(results, wake, job, &LoadError::Truncated);
            false
        });
    }

    /// Fails expired jobs and clears due `Busy` backoff timestamps so jobs waiting for a connection do not leave stale
    /// retry deadlines in `find_next_deadline`.
    fn expire_jobs(&mut self, now: Instant, results: &Sender<NetEvent>, wake: &WakeProxy) {
        let mut index = 0;
        while let Some(job) = self.jobs.get_mut(index) {
            let is_due = job.deadline.is_some_and(|deadline| deadline <= now);
            if is_due
                && job.is_held_picture()
                && let Some(sent) = job.sent
            {
                self.phase.abandon(sent.stream, ERR_CANCELLED);
                job.return_held_picture(now);
                index += 1;
            } else if is_due {
                let job = self.jobs.remove(index);
                if let Some(sent) = job.sent {
                    let code = if job.is_orphaned {
                        ERR_VIEW_CLOSED
                    } else {
                        find_stop_code(&job)
                    };
                    self.phase.abandon(sent.stream, code);
                }
                report_failure(results, wake, &job, &LoadError::TimedOut);
            } else {
                if job.retry_at.is_some_and(|at| at <= now) {
                    job.retry_at = None;
                }
                index += 1;
            }
        }
    }

    fn keep_jobs_to_race_again(&mut self, error: &LoadError, results: &Sender<NetEvent>, wake: &WakeProxy) {
        for mut job in mem::take(&mut self.jobs) {
            if job.spend_retry() {
                self.jobs.push(job);
            } else {
                report_failure(results, wake, &job, error);
            }
        }
    }

    fn keep_jobs_sent_on(
        &mut self,
        transport: Transport,
        error: &LoadError,
        results: &Sender<NetEvent>,
        wake: &WakeProxy,
    ) {
        for mut job in mem::take(&mut self.jobs) {
            let is_sent_on = job.sent.is_some_and(|sent| sent.stream.transport() == transport);
            if !is_sent_on || job.spend_retry() {
                self.jobs.push(job);
            } else {
                report_failure(results, wake, &job, error);
            }
        }
    }

    fn fail_jobs(&mut self, error: &LoadError, results: &Sender<NetEvent>, wake: &WakeProxy) {
        for job in self.jobs.drain(..) {
            report_failure(results, wake, &job, error);
        }
    }
}

enum Phase {
    Resolving,
    Racing(Box<Race>),
    /// A QUIC `side` is the attempt still in its handshake after a TCP win, and a TCP `side` is the connection that
    /// drains after QUIC took over.
    Live {
        main: Conn,
        side: Option<Conn>,
    },
}

impl Phase {
    fn conns_mut(&mut self) -> impl Iterator<Item = &mut Conn> {
        let (first, second) = match self {
            Self::Resolving => (None, None),
            Self::Racing(race) => (race.quic.as_mut(), race.tcp.as_mut()),
            Self::Live { main, side } => (Some(main), side.as_mut()),
        };
        first.into_iter().chain(second)
    }

    fn abandon(&mut self, stream: StreamKey, code: u32) {
        if let Some(conn) = self.find_conn_mut(stream) {
            conn.abandon(stream, code);
        }
    }

    fn has_sent_whole(&mut self, stream: StreamKey) -> bool {
        self.find_conn_mut(stream)
            .is_some_and(|conn| conn.has_sent_whole(stream))
    }

    fn find_conn_mut(&mut self, stream: StreamKey) -> Option<&mut Conn> {
        let transport = stream.transport();
        match self {
            Self::Resolving => None,
            Self::Racing(race) => race.slot_mut(transport).as_mut(),
            Self::Live { main, side } => [Some(main), side.as_mut()]
                .into_iter()
                .flatten()
                .find(|conn| conn.transport() == transport),
        }
    }
}

#[cfg(test)]
#[rustfmt::skip]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) struct PictureProbe {
    pub(crate) ticket      : u64,
    pub(crate) is_sent     : bool,
    pub(crate) is_held     : bool,
    pub(crate) is_admitted : bool,
    pub(crate) rx_bytes    : usize,
}

#[rustfmt::skip]
struct Race {
    address      : SocketAddr,
    remaining    : VecDeque<SocketAddr>,
    server_name  : String,
    racer        : ConnectRacer,
    quic         : Option<Conn>,
    tcp          : Option<Conn>,
    quic_error   : Option<AttemptError>,
    tcp_error    : Option<AttemptError>,
    last_error   : Option<LoadError>,
    tcp_config   : Arc<rustls::ClientConfig>,
    quic_refused : Arc<RefusedValidity>,
    tcp_refused  : Arc<RefusedValidity>,
}

impl Race {
    fn slot_mut(&mut self, transport: Transport) -> &mut Option<Conn> {
        match transport {
            Transport::Quic => &mut self.quic,
            Transport::Tcp => &mut self.tcp,
        }
    }
}

struct ConfigCache {
    entries: HashMap<OriginKey, CachedConfig>,
    uses: u64,
    clock: Arc<dyn Clock>,
}

impl ConfigCache {
    fn new(clock: Arc<dyn Clock>) -> Self {
        Self {
            entries: HashMap::new(),
            uses: 0,
            clock,
        }
    }

    fn find_or_build(&mut self, key: &OriginKey, unix_secs: u64) -> Result<Configs, LoadError> {
        // @SECURITY Evict configs once their last seen delegation expires so expired tickets cannot send 0-RTT data
        self.entries
            .retain(|_, entry| entry.not_after.is_none_or(|not_after| unix_secs < not_after));
        self.uses += 1;
        if let Some(entry) = self.entries.get_mut(key) {
            entry.last_use = self.uses;
            return Ok(entry.configs.clone());
        }
        if self.entries.len() >= MAX_CACHED_ORIGINS
            && let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.last_use)
                .map(|(key, _)| key.clone())
        {
            self.entries.remove(&oldest);
        }
        let quic_refused = Arc::new(RefusedValidity::default());
        let tcp_refused = Arc::new(RefusedValidity::default());
        let quic = build_client_quic_config(key.expected, Arc::clone(&self.clock), Arc::clone(&quic_refused))
            .map_err(|error| LoadError::Tls(error.to_string()))?;
        let tcp = build_client_tls_config(key.expected, Arc::clone(&self.clock), Arc::clone(&tcp_refused))
            .map_err(|error| LoadError::Tls(error.to_string()))?;
        let configs = Configs {
            quic,
            tcp,
            quic_refused,
            tcp_refused,
        };
        self.entries.insert(
            key.clone(),
            CachedConfig {
                configs: configs.clone(),
                not_after: None,
                last_use: self.uses,
                last_identity: None,
            },
        );
        Ok(configs)
    }

    fn record_not_after(&mut self, key: &OriginKey, not_after: u64) {
        if let Some(entry) = self.entries.get_mut(key) {
            entry.not_after = Some(not_after);
        }
    }

    /// Keeps the config of an origin to the tickets of one key. Only QUIC records the key, since the TCP config does not
    /// hold a ticket.
    fn record_identity(&mut self, key: &OriginKey, identity: PublisherIdentity, transport: Transport) {
        let Some(entry) = self.entries.get_mut(key) else {
            return;
        };
        if entry.last_identity.is_some_and(|last| last != identity) {
            self.entries.remove(key);
        } else if transport == Transport::Quic {
            entry.last_identity = Some(identity);
        }
    }

    fn forget(&mut self, key: &OriginKey) {
        self.entries.remove(key);
    }

    /// Publisher key presented on the latest QUIC connection, used to gate `0-RTT` early sends.
    fn find_last_identity(&self, key: &OriginKey) -> Option<PublisherIdentity> {
        self.entries.get(key).and_then(|entry| entry.last_identity)
    }
}

/// Per-origin client configs cached across connections so subsequent QUIC handshakes can resume in 0-RTT.
struct CachedConfig {
    configs: Configs,
    not_after: Option<u64>,
    last_use: u64,
    last_identity: Option<PublisherIdentity>,
}

#[derive(Clone)]
struct Configs {
    quic: ClientConfig,
    tcp: Arc<rustls::ClientConfig>,
    quic_refused: Arc<RefusedValidity>,
    tcp_refused: Arc<RefusedValidity>,
}

/// The seam of a simulated network, whose test hands in each connection attempt and moves time by hand.
#[cfg(test)]
impl NetLoop {
    /// A loop that reads wall-clock time from `clock` and draws its `Busy` waits from `draw_wait`. Its races open
    /// without a socket and wait for the attempt the test hands in.
    pub(super) fn new_simulated(
        commands: Receiver<Command>,
        results: Sender<NetEvent>,
        clock: Arc<dyn Clock>,
        draw_wait: fn(Duration) -> Duration,
        transports: Transports,
    ) -> io::Result<Self> {
        let mut net_loop = Self::new(commands, results, WakeProxy::default(), transports)?;
        net_loop.configs = ConfigCache::new(Arc::clone(&clock));
        net_loop.clock = clock;
        net_loop.draw_wait = draw_wait;
        net_loop.is_simulated = true;
        Ok(net_loop)
    }

    /// Whether the origin of `remote` holds a race that waits for its first attempt.
    pub(crate) fn needs_attempt(&self, remote: &RemoteAddress) -> bool {
        let phase = self.origins.get(&build_origin_key(remote)).map(|origin| &origin.phase);
        matches!(
            phase,
            Some(Phase::Racing(race))
                if race.quic.is_none()
                    && race.tcp.is_none()
                    && matches!(race.racer, ConnectRacer::QuicOnly { .. })
        )
    }

    /// The QUIC client config the origin of `remote` keeps, whose tickets a later connection resumes with.
    pub(crate) fn find_quic_config(&mut self, remote: &RemoteAddress) -> ClientConfig {
        let unix_secs = self.clock.unix_secs().unwrap_or(u64::MAX);
        let configs = self.configs.find_or_build(&build_origin_key(remote), unix_secs);
        configs.expect("a simulated origin builds its configs").quic
    }

    /// Hands the waiting race of the origin of `remote` its QUIC attempt.
    pub(crate) fn attach_quic_attempt(
        &mut self,
        remote: &RemoteAddress,
        handle: ConnectionHandle,
        connection: Connection,
        now: Instant,
    ) {
        let quic = QuicConn::new(0, handle, connection);
        self.find_waiting_race(remote).quic = Some(Conn::new(Link::Quic(quic), now));
    }

    /// Hands the waiting race of the origin of `remote` a TCP attempt over `socket`, as after a QUIC attempt that failed.
    pub(crate) fn attach_tcp_attempt(&mut self, remote: &RemoteAddress, socket: MemorySocket, now: Instant) {
        let token = Token(self.next_token);
        self.next_token += 1;
        let race = self.find_waiting_race(remote);
        let name = ServerName::try_from(race.server_name.clone()).expect("an IP literal names it");
        let tls = ClientConnection::new(Arc::clone(&race.tcp_config), name);
        let link = TlsMux::new(tls.expect("the cached TLS config builds"), now);
        let tcp = TcpConn::new_in_memory(token, socket, link, now);
        race.tcp = Some(Conn::new(Link::Tcp(Box::new(tcp)), now));
        race.racer = ConnectRacer::WaitingOn(Transport::Tcp);
    }

    /// Runs one turn that reads every TCP connection in memory, since a simulated network does not raise readiness events.
    pub(crate) fn run_simulated_turn(&mut self, now: Instant) -> bool {
        let tokens: Vec<Token> = (self.origins.values_mut())
            .flat_map(|origin| origin.phase.conns_mut())
            .filter_map(Conn::tcp_mut)
            .map(|tcp| tcp.token)
            .collect();
        for token in tokens {
            if !self.ready_reads.contains(&token) {
                self.ready_reads.push_back(token);
            }
        }
        self.run_turn(&Events::with_capacity(1), now, TURN_BUDGET)
    }

    /// The next time the loop has work, with its wall-clock time read on the clock of the simulation.
    pub(crate) fn find_simulated_deadline(&mut self, now: Instant) -> Option<Instant> {
        let unix_secs = self.clock.unix_secs().unwrap_or(u64::MAX);
        self.find_next_deadline(now, unix_secs)
    }

    /// The QUIC connections of the loop, racing, live and closing, which a server in memory trades datagrams with.
    pub(crate) fn collect_quic_connections(&mut self) -> Vec<(ConnectionHandle, &mut Connection)> {
        let Self { origins, closing, .. } = self;
        (origins.values_mut())
            .flat_map(|origin| origin.phase.conns_mut())
            .filter_map(Conn::quic_mut)
            .chain(closing.iter_mut())
            .map(|quic| (quic.handle, &mut quic.connection))
            .collect()
    }

    /// The unsent request bytes and read allowances that the QUIC connections of the origins keep for streams outside
    /// every job of their origin.
    pub(crate) fn count_stray_stream_entries(&mut self) -> usize {
        let mut count = 0;
        for origin in self.origins.values_mut() {
            let Origin { jobs, phase, .. } = origin;
            let is_held = |id: &StreamId| {
                (jobs.iter()).any(|job| job.sent.is_some_and(|sent| sent.stream == StreamKey::Quic(*id)))
            };
            for quic in phase.conns_mut().filter_map(Conn::quic_mut) {
                let kept = quic.collect_kept_streams();
                count += kept.iter().filter(|id| !is_held(id)).count();
            }
        }
        count
    }

    pub(crate) fn collect_pictures(&self) -> Vec<PictureProbe> {
        (self.origins.values())
            .flat_map(|origin| &origin.jobs)
            .filter(|job| job.is_picture())
            .map(|job| PictureProbe {
                ticket: job.ticket,
                is_sent: job.sent.is_some(),
                is_held: job.is_held_picture(),
                is_admitted: job.is_admitted_picture(),
                rx_bytes: job.rx_bytes,
            })
            .collect()
    }

    fn find_waiting_race(&mut self, remote: &RemoteAddress) -> &mut Race {
        match self.origins.get_mut(&build_origin_key(remote)) {
            Some(Origin {
                phase: Phase::Racing(race),
                ..
            }) => race,
            _ => panic!("the origin races and waits for an attempt"),
        }
    }
}

#[cfg(test)]
fn build_origin_key(remote: &RemoteAddress) -> OriginKey {
    OriginKey {
        host: remote.host().clone(),
        port: remote.port(),
        expected: remote.key().copied(),
    }
}

/// Total `Busy` retries scheduled across network threads in test builds.
#[cfg(test)]
pub(super) static BUSY_RETRIES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Minimum `Busy` retry bucket balance (in half-tokens) observed across origins in test builds.
#[cfg(test)]
pub(super) static LOWEST_BUSY_TOKEN_HALVES: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(u32::MAX);

#[cfg(test)]
mod tests;
