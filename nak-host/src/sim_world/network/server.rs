use std::collections::{BTreeMap, VecDeque};
use std::io::{Read, Write};
use std::mem;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::{Bytes, BytesMut};
use quinn_proto::{
    ClientConfig, Connection, ConnectionHandle, DatagramEvent, Dir, Endpoint, EndpointConfig,
    Event, ServerConfig, StreamEvent, VarInt,
};
use rustls::ServerConnection;

use super::request::{Answer, KILL_REASON, Request, RequestState, ServerStream};
use super::{SERVER_PORT, SimClock, SplitMix64};
use crate::net::MemorySocket;
use nak_abi::delegation::DelegationSan;
use nak_pack::{build_delegation, derive_pubkey};
use nak_transport::{
    Clock, MuxEvent, ServerSessionStore, TLS_MUX_SCRATCH_SIZE, TlsMux, build_server_quic_config,
    build_server_tls_config,
};

const SERVER_ADDRESS: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), SERVER_PORT);
const CLIENT_ADDRESS: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 50_000);
const SERVER_NAME: &str = "127.0.0.1";
const PUBLISHER_KEY: [u8; 32] = [0x15; 32];
const SERVER_KEY: [u8; 32] = [0x44; 32];
const DELEGATION_SECS: u64 = 86_400;
const DELEGATION_LEAD_SECS: u64 = 60;
const TICKET_CAPACITY: usize = 1024;
const TOKEN_USES: u64 = 1000;
const READ_BUFFER_SIZE: usize = 64 * 1024;
const SEED_SALTS: [u64; 2] = [0x0c11_e47e_d9e5_eed0, 0x05e7_7e75_eed0_0001];

/// A scripted `nak/1` server in memory, which answers each request by its script and counts the runs of its handlers.
/// A request is named by its path, or by `symbols/` and its slug for a symbol table.
#[rustfmt::skip]
pub(crate) struct SimServer {
    clock        : Arc<SimClock>,
    not_after    : u64,
    renewals     : u64,
    tcp_config   : Arc<rustls::ServerConfig>,
    /// The endpoint of the QUIC connections of the loop, which only routes their datagrams.
    client       : Endpoint,
    endpoint     : Endpoint,
    quic         : Vec<QuicSession>,
    tcp          : Vec<TcpSession>,
    requests     : Vec<Request>,
    scripts      : BTreeMap<String, VecDeque<Answer>>,
    unscripted   : Answer,
    handler_runs : BTreeMap<String, u32>,
    datagrams    : DatagramQueue,
    received     : u64,
    next_serial  : usize,
    round        : u64,
    events       : Vec<String>,
}

impl SimServer {
    /// Queues `answers` for the next requests named `name`, one answer for each run of its handler.
    pub(crate) fn script(&mut self, name: &str, answers: impl IntoIterator<Item = Answer>) {
        self.scripts
            .entry(name.to_owned())
            .or_default()
            .extend(answers);
    }

    /// The answer of every request whose name lacks a script or has used up its script.
    pub(crate) fn answer_unscripted(&mut self, answer: Answer) {
        self.unscripted = answer;
    }

    /// Answers every held request named `name` with `answer` and returns how many there were.
    pub(crate) fn answer_held(&mut self, name: &str, answer: Answer) -> usize {
        let mut count = 0;
        for request in &mut self.requests {
            if request.state == RequestState::Held && request.find_name() == Some(name) {
                request.start(&answer);
                count += 1;
            }
        }
        count
    }

    /// How many times the handler of the requests named `name` ran.
    pub(crate) fn count_handler_runs(&self, name: &str) -> u32 {
        self.handler_runs.get(name).copied().unwrap_or(0)
    }

    /// How many requests named `name` wait in a held handler.
    pub(crate) fn count_held(&self, name: &str) -> usize {
        (self.requests.iter())
            .filter(|request| request.state == RequestState::Held)
            .filter(|request| request.find_name() == Some(name))
            .count()
    }

    /// The bytes of every datagram and of every TCP read the server took from the client.
    pub(crate) fn count_received_bytes(&self) -> u64 {
        self.received
    }

    /// How many accepted connections ended, closed by either side.
    pub(crate) fn count_closed_connections(&self) -> usize {
        let quic = self.quic.iter().filter(|session| session.is_closed).count();
        let tcp = (self.tcp.iter())
            .filter(|session| session.socket.is_none())
            .count();
        quic + tcp
    }

    /// Holds every QUIC datagram of the server that leaves before `gap` passes, and lets them all arrive at its end.
    pub(crate) fn hold_datagrams(&mut self, gap: Duration) {
        self.datagrams.held_until = Some(self.clock.now() + gap);
    }

    /// Makes every later QUIC datagram of the server arrive `delay` after it leaves.
    pub(crate) fn delay_datagrams(&mut self, delay: Duration) {
        self.datagrams.delay = delay;
    }

    /// Drops the next `count` QUIC datagrams of the server.
    pub(crate) fn drop_datagrams(&mut self, count: usize) {
        self.datagrams.drops += count;
    }

    /// Closes every open connection at once.
    pub(crate) fn kill_connections(&mut self) {
        let now = self.clock.now();
        for session in &mut self.quic {
            let reason = Bytes::from_static(KILL_REASON);
            session.connection.close(now, VarInt::from_u32(0), reason);
            session.note_closed(&mut self.events);
        }
        for session in &mut self.tcp {
            session.close(&mut self.events);
        }
    }

    /// Forgets the tickets of earlier QUIC connections, so the next connection resumes without its early data.
    pub(crate) fn reject_next_early_data(&mut self) {
        self.rebuild_configs();
    }

    pub(super) fn new(clock: Arc<SimClock>, seed: u64) -> Self {
        let not_after = clock.unix_secs() + DELEGATION_SECS;
        let (quic_config, tcp_config) = build_configs(&clock, 1, not_after);
        let endpoint_config = Arc::new(EndpointConfig::default());
        let mut draws = SEED_SALTS.map(|salt| SplitMix64::new(seed ^ salt));
        let [client_seed, server_seed] = draws.each_mut().map(build_endpoint_seed);
        Self {
            client: Endpoint::new(Arc::clone(&endpoint_config), None, true, Some(client_seed)),
            endpoint: Endpoint::new(endpoint_config, Some(quic_config), true, Some(server_seed)),
            clock,
            not_after,
            renewals: 1,
            tcp_config,
            quic: Vec::new(),
            tcp: Vec::new(),
            requests: Vec::new(),
            scripts: BTreeMap::new(),
            unscripted: Answer::ok(b"ok"),
            handler_runs: BTreeMap::new(),
            datagrams: DatagramQueue::default(),
            received: 0,
            next_serial: 0,
            round: 0,
            events: Vec::new(),
        }
    }

    /// The end of the current delegation in Unix seconds.
    pub(super) fn find_not_after(&self) -> u64 {
        self.not_after
    }

    /// Signs a fresh delegation once the current one ended, as a server does before it takes new connections.
    pub(super) fn renew_expired_delegation(&mut self) {
        if self.clock.unix_secs() >= self.not_after {
            self.not_after = self.clock.unix_secs() + DELEGATION_SECS;
            self.rebuild_configs();
        }
    }

    /// A QUIC connection of the loop to this server, whose datagrams the server routes.
    pub(super) fn connect_quic(&mut self, config: ClientConfig) -> (ConnectionHandle, Connection) {
        let now = self.clock.now();
        let connection = self
            .client
            .connect(now, config, SERVER_ADDRESS, SERVER_NAME);
        connection.expect("a client endpoint in memory connects")
    }

    /// Takes the far end of a TCP connection of the loop.
    pub(super) fn accept_tcp(&mut self, socket: MemorySocket) {
        let serial = self.open_serial("TCP");
        let tls = ServerConnection::new(Arc::clone(&self.tcp_config));
        self.tcp.push(TcpSession {
            serial,
            socket: Some(socket),
            link: TlsMux::new(tls.expect("a TLS session starts"), self.clock.now()),
            moved: 0,
        });
    }

    /// The next time a session times out or a held datagram arrives.
    pub(super) fn find_next_deadline(&mut self) -> Option<Instant> {
        let quic = (self.quic.iter_mut()).filter_map(|session| session.connection.poll_timeout());
        let tcp = (self.tcp.iter())
            .filter(|session| session.socket.is_some())
            .filter_map(|session| session.link.mux().poll_timeout());
        let datagrams = (self.datagrams.items.iter()).map(|datagram| datagram.deliver_at);
        quic.chain(tcp).chain(datagrams).min()
    }

    /// Moves the datagrams of `connections` to the server, serves every request, and hands the due datagrams of the
    /// server to `connections`. Returns how much moved.
    pub(super) fn step(
        &mut self,
        mut connections: Vec<(ConnectionHandle, &mut Connection)>,
    ) -> usize {
        self.round += 1;
        let now = self.clock.now();
        let mut moved = self.take_client_datagrams(&mut connections, now);
        moved += self.read_quic_sessions(now);
        moved += self.read_tcp_sessions(now);
        moved += self.serve_requests(now);
        moved += self.flush_quic_sessions(now);
        self.flush_tcp_sessions();
        moved += self.deliver_datagrams(&mut connections, now);
        moved + self.count_tcp_moved()
    }

    /// The events since the last take, which name connections, handler runs and answers.
    pub(super) fn take_events(&mut self) -> Vec<String> {
        mem::take(&mut self.events)
    }

    fn rebuild_configs(&mut self) {
        self.renewals += 1;
        let (quic_config, tcp_config) = build_configs(&self.clock, self.renewals, self.not_after);
        self.endpoint.set_server_config(Some(quic_config));
        self.tcp_config = tcp_config;
    }

    fn open_serial(&mut self, transport: &str) -> usize {
        let serial = self.next_serial;
        self.next_serial += 1;
        let event = format!("connection {serial} opens over {transport}");
        self.events.push(event);
        serial
    }

    fn take_client_datagrams(
        &mut self,
        connections: &mut [(ConnectionHandle, &mut Connection)],
        now: Instant,
    ) -> usize {
        let mut moved = 0;
        let mut buffer = Vec::new();
        for (handle, connection) in connections.iter_mut() {
            while let Some(event) = connection.poll_endpoint_events() {
                if let Some(reply) = self.client.handle_event(*handle, event) {
                    connection.handle_event(reply);
                }
            }
            while let Some(transmit) = connection.poll_transmit(now, 1, &mut buffer) {
                let datagram = BytesMut::from(&buffer[..transmit.size]);
                buffer.clear();
                self.received += datagram.len() as u64;
                self.receive_datagram(datagram, now);
                moved += 1;
            }
        }
        moved
    }

    fn receive_datagram(&mut self, datagram: BytesMut, now: Instant) {
        let mut buffer = Vec::new();
        let event = (self.endpoint).handle(now, CLIENT_ADDRESS, None, None, datagram, &mut buffer);
        match event {
            Some(DatagramEvent::NewConnection(incoming)) => {
                match self.endpoint.accept(incoming, now, &mut buffer, None) {
                    Ok((handle, connection)) => {
                        let serial = self.open_serial("QUIC");
                        self.quic.push(QuicSession {
                            serial,
                            handle,
                            connection,
                            is_closed: false,
                        });
                    }
                    Err(error) => {
                        if let Some(reply) = error.response {
                            self.datagrams.push(&buffer[..reply.size], now);
                        }
                    }
                }
            }
            Some(DatagramEvent::ConnectionEvent(handle, event)) => {
                // An endpoint hands the handle of a drained connection to the next one
                let session = (self.quic.iter_mut())
                    .find(|session| session.handle == handle && !session.connection.is_drained());
                if let Some(session) = session {
                    session.connection.handle_event(event);
                }
            }
            Some(DatagramEvent::Response(reply)) => {
                self.datagrams.push(&buffer[..reply.size], now);
            }
            None => {}
        }
    }

    fn read_quic_sessions(&mut self, now: Instant) -> usize {
        let Self {
            quic,
            requests,
            events,
            ..
        } = self;
        let mut moved = 0;
        for session in quic.iter_mut() {
            let connection = &mut session.connection;
            if connection.poll_timeout().is_some_and(|at| at <= now) {
                connection.handle_timeout(now);
            }
            while let Some(event) = connection.poll() {
                match event {
                    Event::Stream(StreamEvent::Opened { dir: Dir::Bi }) => {
                        while let Some(id) = connection.streams().accept(Dir::Bi) {
                            let stream = ServerStream::Quic(id);
                            requests.push(Request::new(session.serial, stream));
                        }
                    }
                    Event::Stream(StreamEvent::Stopped { id, .. }) => {
                        let stream = ServerStream::Quic(id);
                        end_request(requests, session.serial, stream);
                    }
                    _ => {}
                }
                moved += 1;
            }
            if session.connection.is_closed() {
                session.note_closed(events);
            }
            let serial = session.serial;
            let reading = (requests.iter_mut()).filter(|request| {
                request.serial == serial && request.state == RequestState::Reading
            });
            for request in reading {
                if let ServerStream::Quic(id) = request.stream {
                    moved += request.read_quic(&mut session.connection, id);
                }
            }
            if session.is_closed {
                (requests.iter_mut())
                    .filter(|request| request.serial == serial)
                    .for_each(Request::end);
            }
        }
        moved
    }

    fn read_tcp_sessions(&mut self, now: Instant) -> usize {
        let Self {
            tcp,
            requests,
            events,
            received,
            ..
        } = self;
        let mut moved = 0;
        let mut buffer = vec![0; READ_BUFFER_SIZE];
        for session in tcp.iter_mut() {
            let Some(socket) = &mut session.socket else {
                continue;
            };
            let mut mux_events = Vec::new();
            let mut has_ended = false;
            loop {
                match socket.read(&mut buffer) {
                    Ok(0) => {
                        has_ended = true;
                        break;
                    }
                    Ok(len) => {
                        *received += len as u64;
                        let fed = session.link.feed_tls(&buffer[..len], now, &mut mux_events);
                        if fed.is_err() {
                            has_ended = true;
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
            let mux = session.link.mux_mut();
            if mux.poll_timeout().is_some_and(|at| at <= now) {
                match mux.handle_timeout(now) {
                    Err(_) => has_ended = true,
                    Ok(true) => {
                        for &stream_id in mux.reset_sends() {
                            end_request(requests, session.serial, ServerStream::Tcp(stream_id));
                        }
                    }
                    Ok(false) => {}
                }
            }
            moved += mux_events.len();
            for event in mux_events {
                read_mux_event(session, requests, event);
            }
            if has_ended {
                session.close(events);
                (requests.iter_mut())
                    .filter(|request| request.serial == session.serial)
                    .for_each(Request::end);
            }
        }
        moved
    }

    fn serve_requests(&mut self, now: Instant) -> usize {
        let Self {
            quic,
            tcp,
            requests,
            scripts,
            unscripted,
            handler_runs,
            events,
            round,
            ..
        } = self;
        let mut moved = 0;
        for request in requests.iter_mut() {
            if request.state == RequestState::Reading && request.is_whole() {
                let name = request.find_name().expect("a whole request has a name");
                let script = scripts.get_mut(name).and_then(VecDeque::pop_front);
                let answer = script.unwrap_or_else(|| unscripted.clone());
                if answer.runs_handler() {
                    *handler_runs.entry(name.to_owned()).or_default() += 1;
                }
                let label = answer.format_label();
                events.push(format!("request {name} on {} gets {label}", request.serial));
                request.start(&answer);
                moved += 1;
            }
            if request.state != RequestState::Writing {
                continue;
            }
            let serial = request.serial;
            match request.stream {
                ServerStream::Quic(id) => {
                    let session = quic.iter_mut().find(|session| session.serial == serial);
                    let Some(session) = session.filter(|session| !session.is_closed) else {
                        request.end();
                        continue;
                    };
                    moved += request.write_quic(&mut session.connection, id, *round, now);
                    if session.connection.is_closed() {
                        session.note_closed(events);
                    }
                }
                ServerStream::Tcp(id) => {
                    let session = tcp.iter_mut().find(|session| session.serial == serial);
                    let Some(session) = session.filter(|session| session.socket.is_some()) else {
                        request.end();
                        continue;
                    };
                    let (written, kills) = request.write_tcp(session.link.mux_mut(), id, *round);
                    moved += written;
                    if kills {
                        session.flush();
                        session.close(events);
                    }
                }
            }
        }
        requests.retain(|request| request.state != RequestState::Done);
        moved
    }

    fn flush_quic_sessions(&mut self, now: Instant) -> usize {
        let mut moved = 0;
        let mut buffer = Vec::new();
        for session in &mut self.quic {
            while let Some(event) = session.connection.poll_endpoint_events() {
                if let Some(reply) = self.endpoint.handle_event(session.handle, event) {
                    session.connection.handle_event(reply);
                }
            }
            while let Some(transmit) = session.connection.poll_transmit(now, 1, &mut buffer) {
                self.datagrams.push(&buffer[..transmit.size], now);
                buffer.clear();
                moved += 1;
            }
        }
        moved
    }

    fn flush_tcp_sessions(&mut self) {
        for session in &mut self.tcp {
            if !session.flush() {
                session.close(&mut self.events);
            }
        }
    }

    fn deliver_datagrams(
        &mut self,
        connections: &mut [(ConnectionHandle, &mut Connection)],
        now: Instant,
    ) -> usize {
        let due = self.datagrams.take_due(now);
        let mut buffer = Vec::new();
        for datagram in &due {
            let datagram = BytesMut::from(&datagram[..]);
            let event =
                (self.client).handle(now, SERVER_ADDRESS, None, None, datagram, &mut buffer);
            buffer.clear();
            let Some(DatagramEvent::ConnectionEvent(handle, event)) = event else {
                continue;
            };
            let connection = (connections.iter_mut())
                .find(|(at, connection)| *at == handle && !connection.is_drained());
            if let Some((_, connection)) = connection {
                connection.handle_event(event);
            }
        }
        due.len()
    }

    fn count_tcp_moved(&mut self) -> usize {
        let mut moved = 0;
        for session in &mut self.tcp {
            if let Some(socket) = &session.socket {
                let total = socket.count_moved();
                moved += (total - session.moved) as usize;
                session.moved = total;
            }
        }
        moved
    }
}

#[derive(Default)]
struct DatagramQueue {
    items: Vec<Datagram>,
    held_until: Option<Instant>,
    delay: Duration,
    drops: usize,
}

impl DatagramQueue {
    fn push(&mut self, bytes: &[u8], now: Instant) {
        if self.drops > 0 {
            self.drops -= 1;
            return;
        }
        let deliver_at = match self.held_until {
            Some(until) if until > now => until.max(now + self.delay),
            _ => now + self.delay,
        };
        self.items.push(Datagram {
            deliver_at,
            bytes: Bytes::copy_from_slice(bytes),
        });
    }

    /// The datagrams due at `now` in the order they left.
    fn take_due(&mut self, now: Instant) -> Vec<Bytes> {
        let (due, later): (Vec<Datagram>, Vec<Datagram>) = mem::take(&mut self.items)
            .into_iter()
            .partition(|datagram| datagram.deliver_at <= now);
        self.items = later;
        due.into_iter().map(|datagram| datagram.bytes).collect()
    }
}

struct Datagram {
    deliver_at: Instant,
    bytes: Bytes,
}

struct QuicSession {
    serial: usize,
    handle: ConnectionHandle,
    connection: Connection,
    is_closed: bool,
}

impl QuicSession {
    fn note_closed(&mut self, events: &mut Vec<String>) {
        if !self.is_closed {
            self.is_closed = true;
            events.push(format!("connection {} closes", self.serial));
        }
    }
}

struct TcpSession {
    serial: usize,
    /// The far end of the connection, which the session drops to close it.
    socket: Option<MemorySocket>,
    link: TlsMux,
    moved: u64,
}

impl TcpSession {
    /// Writes the queued records to the socket and returns whether the socket took them.
    fn flush(&mut self) -> bool {
        let Some(socket) = &mut self.socket else {
            return true;
        };
        let mut scratch = vec![0; TLS_MUX_SCRATCH_SIZE];
        let is_written = self.link.write_tls(&mut scratch, socket).is_ok();
        is_written && socket.flush().is_ok()
    }

    fn close(&mut self, events: &mut Vec<String>) {
        if self.socket.take().is_some() {
            events.push(format!("connection {} closes", self.serial));
        }
    }
}

fn build_configs(
    clock: &Arc<SimClock>,
    serial: u64,
    not_after: u64,
) -> (Arc<ServerConfig>, Arc<rustls::ServerConfig>) {
    let clock: Arc<dyn Clock> = Arc::clone(clock) as Arc<dyn Clock>;
    let not_before = clock.unix_secs().unwrap_or(0) - DELEGATION_LEAD_SECS;
    let cert = build_delegation(
        &PUBLISHER_KEY,
        serial,
        not_before,
        not_after,
        derive_pubkey(&SERVER_KEY),
        &[DelegationSan::Ipv4([127, 0, 0, 1])],
    )
    .expect("a test delegation signs");
    let sessions = ServerSessionStore::new(not_after, TICKET_CAPACITY, Arc::clone(&clock));
    let quic = build_server_quic_config(
        cert.clone(),
        &SERVER_KEY,
        Arc::new(sessions),
        TOKEN_USES,
        Arc::clone(&clock),
    );
    let tcp = build_server_tls_config(cert, &SERVER_KEY, clock);
    (
        quic.expect("the QUIC server config builds"),
        tcp.expect("the TLS server config builds"),
    )
}

fn build_endpoint_seed(draws: &mut SplitMix64) -> [u8; 32] {
    let mut seed = [0; 32];
    for chunk in seed.as_chunks_mut::<8>().0 {
        *chunk = draws.next_u64().to_le_bytes();
    }
    seed
}

fn find_request(
    requests: &mut [Request],
    serial: usize,
    stream: ServerStream,
) -> Option<&mut Request> {
    (requests.iter_mut()).find(|request| {
        request.serial == serial && request.stream == stream && request.state != RequestState::Done
    })
}

fn end_request(requests: &mut [Request], serial: usize, stream: ServerStream) {
    if let Some(request) = find_request(requests, serial, stream) {
        request.end();
    }
}

fn read_mux_event(session: &mut TcpSession, requests: &mut Vec<Request>, event: MuxEvent) {
    match event {
        MuxEvent::Headers { stream_id, payload } => {
            let stream = ServerStream::Tcp(stream_id);
            let mut request = Request::new(session.serial, stream);
            request.take_bytes(&payload);
            requests.push(request);
        }
        MuxEvent::Data { stream_id, payload } => {
            let stream = ServerStream::Tcp(stream_id);
            if let Some(request) = find_request(requests, session.serial, stream) {
                request.take_bytes(&payload);
            }
        }
        MuxEvent::Fin { .. } => {}
        MuxEvent::Reset { stream_id, .. } => {
            end_request(requests, session.serial, ServerStream::Tcp(stream_id));
        }
        MuxEvent::Stopped { stream_id, code } => {
            session.link.mux_mut().reset_send(stream_id, code);
            end_request(requests, session.serial, ServerStream::Tcp(stream_id));
        }
    }
}
