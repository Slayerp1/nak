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

use mio::net::{TcpStream, UdpSocket};
use mio::{Events, Interest, Poll, Token, Waker};
use quinn_proto::{ClientConfig, DatagramEvent, Endpoint, EndpointConfig, VarInt};
use rustls::ClientConnection;
use rustls_pki_types::ServerName;

use super::address::{Host, RemoteAddress, filter_resolved};
use super::catalog::spawn_catalog_check;
use super::connection::{
    AttemptError, Conn, HANDSHAKE_TIMEOUT, Link, QuicConn, Signal, StreamKey, TcpConn, UdpEndpoint,
};
use super::job::{Job, JobKind, JobProgress, Reply, Sent};
use super::{
    Fetched, FetchedBody, LoadError, LoadPayload, LoadResult, LoadTimings, RemoteLoad, Transports,
    WakeProxy, build_failure, notify,
};
use crate::pins::HostPin;
use nak_transport::{
    Clock, ConnectRacer, RacerAction, SystemClock, TLS_MUX_SCRATCH_SIZE, TlsMux, Transport,
    UDP_RECV_BATCH_SIZE, UDP_RECV_BUFFER_SIZE, UdpPort, UdpRecvOutcome, build_client_quic_config,
    build_client_tls_config, event_runs_read, event_runs_write,
};

const WAKER: Token = Token(0);
const UDP_TOKENS: [Token; 2] = [Token(1), Token(2)];
const FIRST_TCP: usize = 16;
const EVENT_CAPACITY: usize = 64;
const LOAD_TIMEOUT: Duration = Duration::from_secs(30);
const UDP_RETRY_PAUSE: Duration = Duration::from_millis(100);
const MAX_CACHED_ORIGINS: usize = 64;
const TCP_READ_BUFFER_SIZE: usize = 64 * 1024;
const UDP_DATAGRAMS_PER_TURN: usize = 64;
const TURN_BUDGET: TurnBudget = TurnBudget {
    tcp_bytes: TCP_READ_BUFFER_SIZE,
    udp_datagrams: UDP_DATAGRAMS_PER_TURN,
};
const MICROS_PER_SEC: f64 = 1e6;

pub(super) enum Command {
    Load {
        ticket: u64,
        remote: RemoteAddress,
        pin: Option<HostPin>,
        kind: JobKind,
    },
    Cancel {
        ticket: u64,
    },
    Stop,
    #[cfg(test)]
    CloseConnections,
}

#[rustfmt::skip]
pub(super) struct NetLoop {
    poll             : Poll,
    waker            : Arc<Waker>,
    commands         : Receiver<Command>,
    lookups          : Receiver<Lookup>,
    lookup_sender    : Sender<Lookup>,
    results          : Sender<LoadResult>,
    wake             : WakeProxy,
    transports       : Transports,
    udp              : [Option<UdpEndpoint>; 2],
    udp_paused_until : Option<Instant>,
    configs          : ConfigCache,
    origins          : HashMap<OriginKey, Origin>,
    closing          : Vec<QuicConn>,
    next_token       : usize,
    buffers          : Buffers,
    ready_reads      : VecDeque<Token>,
    ready_udp        : VecDeque<usize>,
}

impl NetLoop {
    pub(super) fn new(
        commands: Receiver<Command>,
        results: Sender<LoadResult>,
        wake: WakeProxy,
        transports: Transports,
    ) -> io::Result<Self> {
        let poll = Poll::new()?;
        let waker = Arc::new(Waker::new(poll.registry(), WAKER)?);
        let (lookup_sender, lookups) = mpsc::channel();
        Ok(Self {
            poll,
            waker,
            commands,
            lookups,
            lookup_sender,
            results,
            wake,
            transports,
            udp: [None, None],
            udp_paused_until: None,
            configs: ConfigCache::default(),
            origins: HashMap::new(),
            closing: Vec::new(),
            next_token: FIRST_TCP,
            buffers: Buffers {
                recv: vec![0; UDP_RECV_BUFFER_SIZE],
                send: Vec::new(),
                tcp_read: vec![0; TCP_READ_BUFFER_SIZE],
                scratch: vec![0; TLS_MUX_SCRATCH_SIZE],
            },
            ready_reads: VecDeque::new(),
            ready_udp: VecDeque::new(),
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
                self.find_next_deadline()
                    .map(|at| at.saturating_duration_since(now))
            };
            if let Err(error) = self.poll.poll(&mut events, timeout)
                && error.kind() != ErrorKind::Interrupted
            {
                eprintln!("[nak] network poll failed: {error}");
                self.shut_down(&LoadError::Io(format!("network poll failed: {error}")));
                return;
            }
            if !self.run_turn(&events, Instant::now(), TURN_BUDGET) {
                return;
            }
        }
    }

    /// One turn reads at most `budget` from each socket that holds bytes. A socket still readable after its budget waits
    /// in a ready list for the next turn, since `mio` reports it once, so the commands, the timeouts and the expiry of
    /// loads run between turns whatever a peer sends. Returns `false` on `Stop`.
    fn run_turn(&mut self, events: &Events, now: Instant, budget: TurnBudget) -> bool {
        if self.udp_paused_until.is_some_and(|at| now >= at) {
            self.udp_paused_until = None;
            for family in 0..self.udp.len() {
                if self.udp[family].is_some() {
                    self.enqueue_udp(family);
                }
            }
        }
        for event in events.iter() {
            let runs_read = event_runs_read(event);
            let runs_write = event_runs_write(event);
            match event.token() {
                WAKER => {}
                token if UDP_TOKENS.contains(&token) => {
                    self.serve_udp(token.0 - UDP_TOKENS[0].0, runs_read, runs_write);
                }
                token => self.serve_tcp(token, runs_read, runs_write),
            }
        }
        // A kernel batch holds one datagram on Windows and 32 on Linux, so both read the same count a turn
        self.drain_udp(now, budget.udp_datagrams.div_ceil(UDP_RECV_BATCH_SIZE));
        self.drain_reads(now, budget.tcp_bytes);
        if !self.take_commands(now) {
            return false;
        }
        self.take_lookups(now);
        self.handle_timeouts(now);
        let mut origins = mem::take(&mut self.origins);
        origins.retain(|key, origin| self.step_origin(key, origin, now));
        self.origins = origins;
        self.flush(now);
        true
    }

    fn take_commands(&mut self, now: Instant) -> bool {
        loop {
            match self.commands.try_recv() {
                Ok(Command::Load {
                    ticket,
                    remote,
                    pin,
                    kind,
                }) => self.start_job(ticket, &remote, pin, kind, now),
                Ok(Command::Cancel { ticket }) => self.cancel_job(ticket),
                Ok(Command::Stop) | Err(TryRecvError::Disconnected) => return false,
                Err(TryRecvError::Empty) => return true,
                #[cfg(test)]
                Ok(Command::CloseConnections) => self.close_idle_connections(now),
            }
        }
    }

    /// A job whose pin refuses the key the origin connected with retires that origin, so its jobs race again on a fresh
    /// handshake and a failure page shows the key of that handshake.
    fn start_job(
        &mut self,
        ticket: u64,
        remote: &RemoteAddress,
        pin: Option<HostPin>,
        kind: JobKind,
        now: Instant,
    ) {
        let key = OriginKey {
            host: remote.host().clone(),
            port: remote.port(),
            expected: remote.key().copied(),
        };
        let job = Job::new(ticket, kind, remote.route(), now);
        let is_other = pin.is_some_and(|pin| self.has_other_identity(&key, &pin.genesis));
        if is_other {
            self.configs.forget(&key);
        }
        let is_retired = is_other
            && (self.origins.get(&key))
                .is_some_and(|origin| !matches!(origin.phase, Phase::Resolving));
        let mut origin = if is_retired {
            let mut origin = self.origins.remove(&key).expect("checked above");
            let phase = mem::replace(&mut origin.phase, Phase::Resolving);
            self.retire_phase(&key, phase, now);
            origin.forget_sent(Transport::Quic);
            origin.forget_sent(Transport::Tcp);
            origin
        } else if let Some(origin) = self.origins.get_mut(&key) {
            origin.jobs.push(job);
            origin.pin = pin;
            return;
        } else {
            Origin {
                jobs: Vec::new(),
                phase: Phase::Resolving,
                pin,
            }
        };
        origin.jobs.push(job);
        origin.pin = pin;
        match self.start_lookup(&key, now) {
            Ok(phase) => {
                origin.phase = phase;
                self.origins.insert(key, origin);
            }
            Err(error) => origin.fail_jobs(&error, &self.results, &self.wake),
        }
    }

    fn has_other_identity(&mut self, key: &OriginKey, genesis: &[u8; 32]) -> bool {
        let is_other = |identity: [u8; 32]| identity != *genesis;
        let has_cached = self
            .configs
            .entries
            .get(key)
            .and_then(|entry| entry.last_identity)
            .is_some_and(is_other);
        has_cached
            || self.origins.get_mut(key).is_some_and(|origin| {
                origin
                    .phase
                    .conns_mut()
                    .any(|conn| conn.publisher.is_some_and(is_other))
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

    fn cancel_job(&mut self, ticket: u64) {
        for origin in self.origins.values_mut() {
            if let Some(at) = origin.jobs.iter().position(|job| job.ticket == ticket) {
                let job = origin.jobs.remove(at);
                if let Some(sent) = job.sent {
                    origin.phase.abandon(sent.stream);
                }
                origin.clear_idle_probe();
                return;
            }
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
            let mut addresses: VecDeque<SocketAddr> =
                match filter_resolved(&lookup.key.host, resolved) {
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
        let now_secs = SystemClock.unix_secs().unwrap_or(u64::MAX);
        let configs = self.configs.find_or_build(key, now_secs)?;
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
        });
        if !self.transports.quic {
            let action = race.racer.on_quic_terminal_error();
            self.act_on(key, &mut race, action, now);
            return Ok(race);
        }
        match self.connect_quic(address, configs.quic, &race.server_name, now) {
            Ok(conn) => race.quic = Some(conn),
            Err(error) => {
                race.quic_error = Some(AttemptError::Connect(error));
                let action = race.racer.on_quic_terminal_error();
                self.act_on(key, &mut race, action, now);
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
        Ok(Conn::new(
            Link::Quic(QuicConn::new(family, handle, connection)),
            now,
        ))
    }

    /// Binds the UDP socket lazily per address family so IPv4-only machines only fail on IPv6 targets.
    fn bind_udp(&mut self, family: usize) -> Result<&mut UdpEndpoint, String> {
        if self.udp[family].is_none() {
            let any: SocketAddr = if family == 0 {
                (Ipv4Addr::UNSPECIFIED, 0).into()
            } else {
                (Ipv6Addr::UNSPECIFIED, 0).into()
            };
            let socket = UdpSocket::bind(any).map_err(|error| error.to_string())?;
            let port = UdpPort::new(socket, self.poll.registry(), UDP_TOKENS[family])
                .map_err(|error| error.to_string())?;
            let endpoint = Endpoint::new(Arc::new(EndpointConfig::default()), None, true, None);
            self.udp[family] = Some(UdpEndpoint::new(port, endpoint));
        }
        Ok(self.udp[family].as_mut().expect("bound above"))
    }

    fn act_on(
        &mut self,
        key: &OriginKey,
        race: &mut Race,
        action: Option<RacerAction>,
        now: Instant,
    ) {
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
            race.racer.on_tcp_terminal_error();
            return;
        }
        match self.connect_tcp(
            race.address,
            race.tcp_config.clone(),
            &race.server_name,
            now,
        ) {
            Ok(conn) => race.tcp = Some(conn),
            Err(error) => {
                race.tcp_error = Some(AttemptError::Connect(error));
                race.racer.on_tcp_terminal_error();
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
        let name =
            ServerName::try_from(server_name.to_owned()).map_err(|error| error.to_string())?;
        let tls = ClientConnection::new(config, name).map_err(|error| error.to_string())?;
        let mut socket = TcpStream::connect(address).map_err(|error| error.to_string())?;
        let token = Token(self.next_token);
        self.next_token += 1;
        self.poll
            .registry()
            .register(&mut socket, token, Interest::READABLE | Interest::WRITABLE)
            .map_err(|error| error.to_string())?;
        let tcp = TcpConn::new(token, socket, TlsMux::new(tls, now));
        Ok(Conn::new(Link::Tcp(Box::new(tcp)), now))
    }

    fn serve_udp(&mut self, family: usize, runs_read: bool, runs_write: bool) {
        if runs_read {
            self.enqueue_udp(family);
        }
        if runs_write && let Some(udp) = &mut self.udp[family] {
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
        let Some(udp) = &mut udp[family] else {
            return UdpRecvOutcome::Drained;
        };
        udp.port
            .receive_bounded(&mut buffers.recv, batches, |addr, dst_ip, ecn, datagram| {
                let event = udp
                    .endpoint
                    .handle(now, addr, dst_ip, ecn, datagram, &mut Vec::new());
                let Some(DatagramEvent::ConnectionEvent(handle, event)) = event else {
                    return;
                };
                let mut quic = origins
                    .values_mut()
                    .flat_map(|origin| origin.phase.conns_mut())
                    .filter_map(Conn::quic_mut)
                    .chain(closing.iter_mut());
                if let Some(conn) = quic.find(|conn| conn.family == family && conn.handle == handle)
                {
                    conn.connection.handle_event(event);
                }
            })
    }

    fn serve_tcp(&mut self, token: Token, runs_read: bool, runs_write: bool) {
        if runs_write {
            let Self {
                origins, buffers, ..
            } = self;
            if let Some(conn) = find_tcp(origins, token) {
                conn.serve_write(&mut buffers.scratch);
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
            let Self {
                origins, buffers, ..
            } = self;
            let has_more = find_tcp(origins, token)
                .is_some_and(|conn| conn.read_socket(&mut buffers.tcp_read, now, budget));
            if has_more {
                self.ready_reads.push_back(token);
            }
        }
    }

    fn has_ready_reads(&self) -> bool {
        !self.ready_reads.is_empty()
            || (!self.ready_udp.is_empty() && self.udp_paused_until.is_none())
    }

    fn handle_timeouts(&mut self, now: Instant) {
        let is_due = |at: Option<Instant>| at.is_some_and(|at| at <= now);
        for quic in &mut self.closing {
            if is_due(quic.connection.poll_timeout()) {
                quic.connection.handle_timeout(now);
            }
        }
        for conn in self
            .origins
            .values_mut()
            .flat_map(|origin| origin.phase.conns_mut())
        {
            match &mut conn.link {
                Link::Quic(quic) => {
                    if is_due(quic.connection.poll_timeout()) {
                        quic.connection.handle_timeout(now);
                    }
                }
                Link::Tcp(tcp) => {
                    let mux = tcp.mux_mut();
                    if is_due(mux.poll_timeout()) && mux.handle_timeout(now).is_err() {
                        tcp.fail(AttemptError::Connect(
                            "connection timed out while idle".to_owned(),
                        ));
                    }
                }
            }
        }
    }

    fn step_origin(&mut self, key: &OriginKey, origin: &mut Origin, now: Instant) -> bool {
        let now_secs = SystemClock.unix_secs().unwrap_or(u64::MAX);
        origin.expire_jobs(now, &self.results, &self.wake);
        let phase = match mem::replace(&mut origin.phase, Phase::Resolving) {
            Phase::Resolving => Some(Phase::Resolving),
            Phase::Racing(race) => match self.step_race(key, origin, race, now, now_secs) {
                RaceStep::Racing(race) => Some(Phase::Racing(race)),
                RaceStep::Won { main, side } => Some(Phase::Live { main, side }),
                RaceStep::Lost(race) => self.race_next_address(key, origin, *race, now),
            },
            Phase::Live { main, side } => self.step_live(key, origin, main, side, now, now_secs),
        };
        let Some(phase) = phase else {
            return false;
        };
        origin.phase = phase;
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
        now_secs: u64,
    ) -> RaceStep {
        if race.racer.poll_timeout().is_some_and(|at| at <= now) {
            let action = race.racer.handle_timeout(now);
            self.act_on(key, &mut race, action, now);
        }
        for transport in [Transport::Quic, Transport::Tcp] {
            let Some(mut conn) = race.slot_mut(transport).take() else {
                continue;
            };
            if conn.started + HANDSHAKE_TIMEOUT <= now && conn.publisher.is_none() {
                let error = AttemptError::Connect("connection handshake timed out".to_owned());
                self.lose(key, &mut race, transport, error, origin, conn, now);
                continue;
            }
            if conn.can_send_early() && self.configs.allows_early(key, origin.pin.as_ref()) {
                origin.send_jobs(&mut conn, true, now, false);
            }
            let mut is_connected = false;
            let mut failure = None;
            // @SECURITY The key is judged and recorded where its signal stands in the batch, so a server that connects and
            // closes in one batch of datagrams cannot leave the ticket of an unjudged key in the config of the origin
            for signal in conn.take_signals(now, now_secs) {
                match signal {
                    Signal::Connected { not_after } => {
                        let shown = conn
                            .publisher
                            .expect("a connection reads its key before it signals");
                        if let Some(saved) = origin.pin
                            && saved.genesis != shown
                        {
                            failure = Some(AttemptError::PinMismatch { saved, shown });
                            break;
                        }
                        self.configs.record_identity(key, shown, transport);
                        if transport == Transport::Quic {
                            self.configs.record_not_after(key, not_after);
                        }
                        is_connected = true;
                    }
                    Signal::Failed(error) => {
                        failure = Some(error);
                        break;
                    }
                    signal => origin.deliver(&mut conn, signal, now, &self.results, &self.wake),
                }
            }
            if let Some(error @ AttemptError::PinMismatch { .. }) = failure {
                return self.refuse_pin_mismatch(key, race, transport, error, conn, now);
            }
            if let Some(error) = failure {
                self.lose(key, &mut race, transport, error, origin, conn, now);
                continue;
            }
            if is_connected {
                if !conn.keeps_early_streams() {
                    origin.forget_sent(transport);
                }
                match transport {
                    Transport::Quic => {
                        let action = race.racer.on_quic_connected();
                        self.act_on(key, &mut race, action, now);
                    }
                    Transport::Tcp => race.racer.on_tcp_connected(),
                }
            }
            *race.slot_mut(transport) = Some(conn);
        }
        match race.racer {
            ConnectRacer::Won(transport) => {
                let mut main = race
                    .slot_mut(transport)
                    .take()
                    .expect("a transport wins with its connection");
                let mut side = race.quic.take();
                if let Some(conn) = race.tcp.take() {
                    self.retire_conn(key, conn, now);
                }
                if let Some(quic) = &mut side {
                    origin.take_back_sent(quic);
                }
                origin.send_jobs(&mut main, false, now, false);
                RaceStep::Won { main, side }
            }
            ConnectRacer::Lost => RaceStep::Lost(race),
            _ => RaceStep::Racing(race),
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
    ) -> RaceStep {
        for conn in [Some(conn), race.quic.take(), race.tcp.take()]
            .into_iter()
            .flatten()
        {
            self.retire_conn(key, conn, now);
        }
        self.configs.forget(key);
        match transport {
            Transport::Quic => race.quic_error = Some(error),
            Transport::Tcp => race.tcp_error = Some(error),
        }
        RaceStep::Lost(race)
    }

    fn race_next_address(
        &mut self,
        key: &OriginKey,
        origin: &mut Origin,
        race: Race,
        now: Instant,
    ) -> Option<Phase> {
        let Race {
            mut remaining,
            quic_error,
            tcp_error,
            last_error,
            ..
        } = race;
        let last_error = match decide_after_lost(quic_error, tcp_error, last_error) {
            LostStep::Fail(error) => {
                origin.fail_jobs(&error, &self.results, &self.wake);
                return None;
            }
            LostStep::TryNext(last_error) => last_error,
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
        now_secs: u64,
    ) -> Option<Phase> {
        if let Some(quic) = side.take_if(|conn| conn.transport() == Transport::Quic) {
            side = self.step_quic_side(key, origin, &mut main, quic, now, now_secs);
        }
        if let Some(tcp) = side.take_if(|conn| conn.transport() == Transport::Tcp) {
            side = self.step_tcp_side(key, origin, tcp, now, now_secs);
        }
        let mut failure = None;
        for signal in main.take_signals(now, now_secs) {
            match signal {
                Signal::Failed(error) => {
                    failure = Some(error);
                    break;
                }
                signal => origin.deliver(&mut main, signal, now, &self.results, &self.wake),
            }
        }
        if !origin.has_jobs_on(main.transport()) {
            main.clear_probe();
        }
        let lost = match failure {
            Some(error) => Some(error.into_lost_error()),
            None if main.has_lost_server(now) => Some(LoadError::Io(
                "server stopped responding on connection".to_owned(),
            )),
            None => None,
        };
        let Some(error) = lost else {
            return self.keep_live(key, origin, main, side, now, now_secs);
        };
        self.retire_conn(key, main, now);
        if let Some(tcp) = side.take_if(|conn| conn.transport() == Transport::Tcp) {
            origin.keep_jobs_sent_on(Transport::Quic, &error, &self.results, &self.wake);
            return self.keep_live(key, origin, tcp, None, now, now_secs);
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
        now_secs: u64,
    ) -> Option<Conn> {
        if side.started + HANDSHAKE_TIMEOUT <= now {
            self.retire_conn(key, side, now);
            return None;
        }
        let mut is_connected = false;
        for signal in side.take_signals(now, now_secs) {
            match signal {
                Signal::Connected { not_after } => {
                    let Some(shown) = side.publisher.filter(|_| side.publisher == main.publisher)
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
        origin.send_jobs(main, false, now, false);
        Some(side)
    }

    fn step_tcp_side(
        &mut self,
        key: &OriginKey,
        origin: &mut Origin,
        mut side: Conn,
        now: Instant,
        now_secs: u64,
    ) -> Option<Conn> {
        for signal in side.take_signals(now, now_secs) {
            match signal {
                Signal::Failed(error) => {
                    self.retire_conn(key, side, now);
                    let error = error.into_lost_error();
                    origin.keep_jobs_sent_on(Transport::Tcp, &error, &self.results, &self.wake);
                    return None;
                }
                signal => origin.deliver(&mut side, signal, now, &self.results, &self.wake),
            }
        }
        Some(side)
    }

    fn keep_live(
        &mut self,
        key: &OriginKey,
        origin: &mut Origin,
        mut main: Conn,
        side: Option<Conn>,
        now: Instant,
        now_secs: u64,
    ) -> Option<Phase> {
        if main.is_expired(now_secs) {
            if origin.jobs.iter().any(|job| job.sent.is_some()) {
                return Some(Phase::Live { main, side });
            }
            for conn in [Some(main), side].into_iter().flatten() {
                self.retire_conn(key, conn, now);
            }
            return self.race_again(key, origin, now);
        }
        origin.send_jobs(&mut main, false, now, true);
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
        origin.forget_sent(transport);
        self.retire_conn(key, conn, now);
        match transport {
            Transport::Quic => {
                race.quic_error = Some(error);
                let action = race.racer.on_quic_terminal_error();
                self.act_on(key, race, action, now);
            }
            Transport::Tcp => {
                let is_refused = matches!(error, AttemptError::Refused(_));
                race.tcp_error = Some(error);
                race.racer.on_tcp_terminal_error();
                // If TCP is refused before QUIC receives any datagram, the port is closed so abort QUIC immediately too
                if is_refused
                    && race.quic.as_ref().is_some_and(Conn::is_unanswered)
                    && let Some(quic) = race.quic.take()
                {
                    origin.forget_sent(Transport::Quic);
                    self.retire_conn(key, quic, now);
                    let action = race.racer.on_quic_terminal_error();
                    self.act_on(key, race, action, now);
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
                quic.connection
                    .close(now, VarInt::from_u32(0), bytes::Bytes::new());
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
        for conn in origins
            .values_mut()
            .flat_map(|origin| origin.phase.conns_mut())
        {
            match &mut conn.link {
                Link::Quic(quic) => {
                    if let Some(udp) = &mut udp[quic.family] {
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
            if let Some(udp) = &mut udp[quic.family] {
                udp.flush(quic, now, &mut buffers.send);
            }
            while quic.connection.poll().is_some() {}
            !quic.is_drained
        });
        for (family, udp) in udp.iter_mut().enumerate() {
            if let Some(udp) = udp {
                udp.port.rearm(poll.registry(), UDP_TOKENS[family]);
            }
        }
    }

    fn find_next_deadline(&mut self) -> Option<Instant> {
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
                take(Some(job.started + LOAD_TIMEOUT));
            }
            if let Phase::Racing(race) = &origin.phase {
                take(race.racer.poll_timeout());
            }
            for conn in origin.phase.conns_mut() {
                if conn.publisher.is_none() {
                    take(Some(conn.started + HANDSHAKE_TIMEOUT));
                }
                take(conn.find_probe_deadline());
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

    fn shut_down(&mut self, error: &LoadError) {
        while let Ok(command) = self.commands.try_recv() {
            if let Command::Load { ticket, kind, .. } = command {
                notify(
                    &self.results,
                    &self.wake,
                    build_failure(ticket, &kind, error),
                );
            }
        }
        for (_, mut origin) in self.origins.drain() {
            origin.fail_jobs(error, &self.results, &self.wake);
        }
    }

    #[cfg(test)]
    fn close_idle_connections(&mut self, now: Instant) {
        let idle: Vec<OriginKey> = self
            .origins
            .iter()
            .filter(|(_, origin)| {
                matches!(origin.phase, Phase::Live { .. }) && origin.jobs.is_empty()
            })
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
/// `KeyMismatch` takes priority over other TLS alerts, while connect errors advance to the next address.
fn decide_after_lost(
    quic: Option<AttemptError>,
    tcp: Option<AttemptError>,
    last_error: Option<LoadError>,
) -> LostStep {
    let errors = [tcp, quic];
    if let Some(error) = errors
        .iter()
        .flatten()
        .find(|error| matches!(error, AttemptError::PinMismatch { .. }))
    {
        return LostStep::Fail(error.clone().into_load_error());
    }
    if errors
        .iter()
        .flatten()
        .any(|error| *error == AttemptError::KeyMismatch)
    {
        return LostStep::Fail(LoadError::KeyMismatch);
    }
    if let Some(AttemptError::Tls(alert)) = errors
        .iter()
        .flatten()
        .find(|error| matches!(error, AttemptError::Tls(_)))
    {
        return LostStep::Fail(LoadError::Tls(alert.clone()));
    }
    let connect = errors.into_iter().flatten().find_map(|error| match error {
        AttemptError::Connect(reason) | AttemptError::Refused(reason) => {
            Some(LoadError::Connect(reason))
        }
        _ => None,
    });
    LostStep::TryNext(
        connect
            .or(last_error)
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

fn calculate_us(from: Instant, to: Instant) -> f64 {
    to.saturating_duration_since(from).as_secs_f64() * MICROS_PER_SEC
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
enum LostStep {
    Fail(LoadError),
    TryNext(LoadError),
}

enum RaceStep {
    Racing(Box<Race>),
    Won { main: Conn, side: Option<Conn> },
    Lost(Box<Race>),
}

struct Origin {
    jobs: Vec<Job>,
    phase: Phase,
    /// The pin the newest job of the origin brought, which every connection of the origin is judged by.
    pin: Option<HostPin>,
}

impl Origin {
    /// Starts a liveness probe whenever new requests are sent over an existing idle QUIC connection.
    fn send_jobs(&mut self, conn: &mut Conn, is_early: bool, now: Instant, is_reused: bool) {
        let mut has_sent = false;
        for job in self.jobs.iter_mut().filter(|job| job.sent.is_none()) {
            let request = job.build_request(is_early);
            let len = request.len();
            let Some(stream) = conn.open(request) else {
                break;
            };
            job.mark_sent(Sent { stream, is_early }, len);
            has_sent = true;
        }
        if has_sent && is_reused {
            conn.start_probe(now);
        }
    }

    fn has_jobs_on(&self, transport: Transport) -> bool {
        self.jobs.iter().any(|job| {
            job.sent
                .is_some_and(|sent| sent.stream.transport() == transport)
        })
    }

    /// Clears the probe of a live `main` while its transport does not carry a job, so a job that drains on a TCP side
    /// does not leave a stale probe armed on QUIC.
    fn clear_idle_probe(&mut self) {
        let is_idle = match &self.phase {
            Phase::Live { main, .. } => {
                main.find_probe_deadline().is_some() && !self.has_jobs_on(main.transport())
            }
            Phase::Resolving | Phase::Racing(_) => false,
        };
        if is_idle && let Phase::Live { main, .. } = &mut self.phase {
            main.clear_probe();
        }
    }

    fn take_back_sent(&mut self, conn: &mut Conn) {
        for job in &mut self.jobs {
            if let Some(sent) = job.sent
                && sent.stream.transport() == conn.transport()
            {
                conn.abandon(sent.stream);
                job.sent = None;
            }
        }
    }

    fn forget_sent(&mut self, transport: Transport) {
        for job in &mut self.jobs {
            if job
                .sent
                .is_some_and(|sent| sent.stream.transport() == transport)
            {
                job.sent = None;
            }
        }
    }

    fn deliver(
        &mut self,
        conn: &mut Conn,
        signal: Signal,
        now: Instant,
        results: &Sender<LoadResult>,
        wake: &WakeProxy,
    ) {
        let (stream, bytes_len) = match &signal {
            Signal::Bytes { stream, bytes } => (*stream, bytes.len()),
            Signal::End { stream } | Signal::Reset { stream } => (*stream, 0),
            Signal::Connected { .. } | Signal::Failed(_) => return,
        };
        let Some(index) = self
            .jobs
            .iter()
            .position(|job| job.sent.is_some_and(|sent| sent.stream == stream))
        else {
            return;
        };
        let job = &mut self.jobs[index];
        let progress = match signal {
            Signal::Bytes { bytes, .. } => job.take(&bytes, now),
            Signal::End { .. } => job.end(),
            _ => JobProgress::Failed(LoadError::Truncated),
        };
        match progress {
            JobProgress::Waiting => {
                if bytes_len > 0 {
                    conn.consume(stream, bytes_len, now);
                }
            }
            JobProgress::Resend => {
                conn.abandon(stream);
                job.has_retried = true;
                job.sent = None;
                self.send_jobs(conn, false, now, false);
            }
            JobProgress::Done(reply) => {
                conn.abandon(stream);
                let job = self.jobs.remove(index);
                let payload = match reply {
                    Reply::Image { body, slug } => {
                        LoadPayload::Load(Ok(Fetched::App(FetchedBody {
                            body,
                            publisher: conn.publisher.unwrap_or_default(),
                            sent_early: job.sent.is_some_and(|sent| sent.is_early),
                            load: RemoteLoad {
                                slug,
                                tx_bytes: job.tx_bytes,
                                rx_bytes: job.rx_bytes,
                                timings: LoadTimings {
                                    connect_us: calculate_us(
                                        job.started,
                                        conn.connected_at.unwrap_or(now),
                                    ),
                                    first_byte_us: calculate_us(
                                        job.started,
                                        job.first_byte_at.unwrap_or(now),
                                    ),
                                    total_us: calculate_us(job.started, now),
                                },
                            },
                        })))
                    }
                    Reply::Catalog { body } => {
                        let publisher = conn.publisher.unwrap_or_default();
                        match spawn_catalog_check(job.ticket, body, publisher, results, wake) {
                            Ok(()) => return,
                            Err(error) => LoadPayload::Load(Err(error)),
                        }
                    }
                    Reply::Symbols(table) => LoadPayload::Symbol(table),
                };
                notify(
                    results,
                    wake,
                    LoadResult {
                        ticket: job.ticket,
                        payload,
                    },
                );
            }
            JobProgress::Failed(error) => {
                conn.abandon(stream);
                let job = self.jobs.remove(index);
                notify(results, wake, build_failure(job.ticket, &job.kind, &error));
            }
        }
    }

    fn expire_jobs(&mut self, now: Instant, results: &Sender<LoadResult>, wake: &WakeProxy) {
        let mut index = 0;
        while index < self.jobs.len() {
            if self.jobs[index].started + LOAD_TIMEOUT <= now {
                let job = self.jobs.remove(index);
                if let Some(sent) = job.sent {
                    self.phase.abandon(sent.stream);
                }
                notify(
                    results,
                    wake,
                    build_failure(job.ticket, &job.kind, &LoadError::TimedOut),
                );
            } else {
                index += 1;
            }
        }
    }

    fn keep_jobs_to_race_again(
        &mut self,
        error: &LoadError,
        results: &Sender<LoadResult>,
        wake: &WakeProxy,
    ) {
        for mut job in mem::take(&mut self.jobs) {
            if job.spend_retry() {
                self.jobs.push(job);
            } else {
                notify(results, wake, build_failure(job.ticket, &job.kind, error));
            }
        }
    }

    fn keep_jobs_sent_on(
        &mut self,
        transport: Transport,
        error: &LoadError,
        results: &Sender<LoadResult>,
        wake: &WakeProxy,
    ) {
        for mut job in mem::take(&mut self.jobs) {
            let is_sent_on = job
                .sent
                .is_some_and(|sent| sent.stream.transport() == transport);
            if !is_sent_on || job.spend_retry() {
                self.jobs.push(job);
            } else {
                notify(results, wake, build_failure(job.ticket, &job.kind, error));
            }
        }
    }

    fn fail_jobs(&mut self, error: &LoadError, results: &Sender<LoadResult>, wake: &WakeProxy) {
        for job in self.jobs.drain(..) {
            notify(results, wake, build_failure(job.ticket, &job.kind, error));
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

    fn abandon(&mut self, stream: StreamKey) {
        let transport = stream.transport();
        let conn = match self {
            Self::Resolving => None,
            Self::Racing(race) => race.slot_mut(transport).as_mut(),
            Self::Live { main, side } => [Some(main), side.as_mut()]
                .into_iter()
                .flatten()
                .find(|conn| conn.transport() == transport),
        };
        if let Some(conn) = conn {
            conn.abandon(stream);
        }
    }
}

#[rustfmt::skip]
struct Race {
    address     : SocketAddr,
    remaining   : VecDeque<SocketAddr>,
    server_name : String,
    racer       : ConnectRacer,
    quic        : Option<Conn>,
    tcp         : Option<Conn>,
    quic_error  : Option<AttemptError>,
    tcp_error   : Option<AttemptError>,
    last_error  : Option<LoadError>,
    tcp_config  : Arc<rustls::ClientConfig>,
}

impl Race {
    fn slot_mut(&mut self, transport: Transport) -> &mut Option<Conn> {
        match transport {
            Transport::Quic => &mut self.quic,
            Transport::Tcp => &mut self.tcp,
        }
    }
}

#[derive(Default)]
struct ConfigCache {
    entries: HashMap<OriginKey, CachedConfig>,
    uses: u64,
}

impl ConfigCache {
    fn find_or_build(&mut self, key: &OriginKey, now_secs: u64) -> Result<Configs, LoadError> {
        // @SECURITY Evict configs once their last seen delegation expires so expired tickets cannot send 0-RTT data
        self.entries
            .retain(|_, entry| entry.not_after.is_none_or(|not_after| now_secs < not_after));
        self.uses += 1;
        if !self.entries.contains_key(key) {
            if self.entries.len() >= MAX_CACHED_ORIGINS
                && let Some(oldest) = self
                    .entries
                    .iter()
                    .min_by_key(|(_, entry)| entry.last_use)
                    .map(|(key, _)| key.clone())
            {
                self.entries.remove(&oldest);
            }
            let clock = Arc::new(SystemClock);
            let quic = build_client_quic_config(key.expected, clock.clone())
                .map_err(|error| LoadError::Tls(error.to_string()))?;
            let tcp = build_client_tls_config(key.expected, clock)
                .map_err(|error| LoadError::Tls(error.to_string()))?;
            self.entries.insert(
                key.clone(),
                CachedConfig {
                    configs: Configs { quic, tcp },
                    not_after: None,
                    last_use: 0,
                    last_identity: None,
                },
            );
        }
        let entry = self.entries.get_mut(key).expect("inserted above");
        entry.last_use = self.uses;
        Ok(entry.configs.clone())
    }

    fn record_not_after(&mut self, key: &OriginKey, not_after: u64) {
        if let Some(entry) = self.entries.get_mut(key) {
            entry.not_after = Some(not_after);
        }
    }

    /// Keeps the config of an origin to the tickets of one key. Only QUIC records the key, since the TCP config does not
    /// hold a ticket.
    fn record_identity(&mut self, key: &OriginKey, identity: [u8; 32], transport: Transport) {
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

    /// A request leaves in 0-RTT for a pinned origin only on a ticket of the pinned key.
    fn allows_early(&self, key: &OriginKey, pin: Option<&HostPin>) -> bool {
        pin.is_none_or(|pin| {
            self.entries
                .get(key)
                .is_some_and(|entry| entry.last_identity == Some(pin.genesis))
        })
    }
}

/// Per-origin client configs cached across connections so subsequent QUIC handshakes can resume in 0-RTT.
struct CachedConfig {
    configs: Configs,
    not_after: Option<u64>,
    last_use: u64,
    last_identity: Option<[u8; 32]>,
}

#[derive(Clone)]
struct Configs {
    quic: ClientConfig,
    tcp: Arc<rustls::ClientConfig>,
}

#[cfg(test)]
mod tests;
