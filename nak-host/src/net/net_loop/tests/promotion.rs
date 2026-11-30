use std::collections::HashSet;
use std::io::{Read, Write};
use std::net::TcpStream as StdTcpStream;

use bytes::{Bytes, BytesMut};
use quinn_proto::crypto::rustls::QuicServerConfig;
use quinn_proto::{Connection, ConnectionHandle, Dir, Event, ServerConfig, StreamEvent, StreamId};
use rustls::ServerConnection;

use nak_abi::nak_file::NakHeader;
use nak_abi::wire::{FLIGHT1_NAK_FOLLOWS, Flight1ResponseHeader};
use nak_transport::{MuxEvent, ServerSessionStore, build_server_quic_config};

use super::*;

const QUIC_SERVER: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 9000);
const QUIC_CLIENT: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 50_000);
const SERVER_KEY: [u8; 32] = [0x44; 32];
const OTHER_PUBLISHER_KEY: [u8; 32] = [0x2a; 32];
const SLUG: &str = "app";
const SECS_PER_DAY: u64 = 86_400;
const WAIT_TURNS: usize = 1000;
const POLL_WAIT: Duration = Duration::from_millis(10);
const DEADLINE_TURNS: usize = 100;

#[test]
fn a_tcp_win_keeps_an_unanswered_quic_attempt_until_its_handshake_timeout_and_loads_on_tcp() {
    let mut rig = Rig::start(Some(derive_pubkey(&TEST_KEY)), build_quic_server(&TEST_KEY));
    let started = rig.now;
    rig.race(vec![rig.create_job(1)], rig.build_quic_client());
    rig.win_on_tcp();
    rig.tcp.answer_all();
    rig.run_until(|rig| rig.loads_len() == 1);
    assert_eq!(rig.take_results(), [(1, Ok(()))]);
    assert_eq!(
        rig.live_transports(),
        Some((Transport::Tcp, Some(Transport::Quic)))
    );
    for _ in 0..DEADLINE_TURNS {
        if rig.live_transports() == Some((Transport::Tcp, None)) {
            break;
        }
        let next = rig
            .net_loop
            .find_next_deadline()
            .expect("the loop holds a deadline");
        rig.now = rig.now.max(next);
        rig.turn();
    }
    assert_eq!(rig.live_transports(), Some((Transport::Tcp, None)));
    assert_eq!(rig.now, started + HANDSHAKE_TIMEOUT);
    assert!(rig.take_results().is_empty());
}

#[test]
fn a_quic_handshake_after_a_tcp_win_takes_the_next_job_while_the_job_in_flight_completes_on_tcp() {
    let mut rig = Rig::start(Some(derive_pubkey(&TEST_KEY)), build_quic_server(&TEST_KEY));
    rig.race(vec![rig.create_job(1)], rig.build_quic_client());
    rig.win_on_tcp();
    rig.run_until(|rig| rig.tcp.held_len() == 1);
    rig.exchange_quic();
    rig.turn();
    assert_eq!(
        rig.live_transports(),
        Some((Transport::Quic, Some(Transport::Tcp)))
    );
    rig.add_job(2);
    rig.turn();
    assert_eq!(rig.find_sent_transport(2), Some(Transport::Quic));
    rig.tcp.answer_all();
    rig.run_until(|rig| rig.loads_len() == 1);
    assert_eq!(rig.take_results(), [(1, Ok(()))]);
    assert_eq!(rig.live_transports(), Some((Transport::Quic, None)));
    assert_eq!(rig.find_sent_transport(2), Some(Transport::Quic));
}

#[test]
fn a_tcp_connection_without_a_job_leaves_in_the_turn_quic_takes_over() {
    let mut rig = Rig::start(Some(derive_pubkey(&TEST_KEY)), build_quic_server(&TEST_KEY));
    rig.race(vec![rig.create_job(1)], rig.build_quic_client());
    rig.win_on_tcp();
    rig.tcp.answer_all();
    rig.run_until(|rig| rig.loads_len() == 1);
    assert_eq!(rig.take_results(), [(1, Ok(()))]);
    rig.exchange_quic();
    rig.turn();
    assert_eq!(rig.live_transports(), Some((Transport::Quic, None)));
}

#[test]
fn a_quic_attempt_that_fails_after_a_tcp_win_leaves_the_load_on_tcp_without_an_error() {
    let rows = [
        (
            "a crypto alert of the peer",
            build_quic_server_without_nak_1(),
        ),
        (
            "a key the pin refuses",
            build_quic_server(&OTHER_PUBLISHER_KEY),
        ),
    ];
    for (name, quic_server) in rows {
        let mut rig = Rig::start(Some(derive_pubkey(&TEST_KEY)), quic_server);
        rig.race(vec![rig.create_job(1)], rig.build_quic_client());
        rig.win_on_tcp();
        rig.run_until(|rig| rig.tcp.held_len() == 1);
        rig.exchange_quic();
        assert!(rig.is_quic_side_closed(), "{name}");
        rig.turn();
        assert_eq!(
            rig.live_transports(),
            Some((Transport::Tcp, None)),
            "{name}"
        );
        assert!(rig.take_results().is_empty(), "{name}");
        rig.tcp.answer_all();
        rig.run_until(|rig| rig.loads_len() == 1);
        assert_eq!(rig.take_results(), [(1, Ok(()))], "{name}");
    }
}

#[test]
fn a_quic_attempt_of_another_publisher_leaves_an_unpinned_origin_on_tcp() {
    let mut rig = Rig::start(None, build_quic_server(&OTHER_PUBLISHER_KEY));
    rig.race(vec![rig.create_job(1)], rig.build_quic_client());
    rig.win_on_tcp();
    rig.run_until(|rig| rig.tcp.held_len() == 1);
    rig.exchange_quic();
    rig.turn();
    assert_eq!(rig.live_transports(), Some((Transport::Tcp, None)));
    assert_eq!(rig.net_loop.closing.len(), 1);
    rig.tcp.answer_all();
    rig.run_until(|rig| rig.loads_len() == 1);
    assert_eq!(rig.take_results(), [(1, Ok(()))]);
}

#[test]
fn a_lost_quic_connection_hands_the_origin_back_to_the_draining_tcp_connection_with_its_job() {
    let mut rig = Rig::start(Some(derive_pubkey(&TEST_KEY)), build_quic_server(&TEST_KEY));
    rig.race(vec![rig.create_job(1)], rig.build_quic_client());
    rig.win_on_tcp();
    rig.run_until(|rig| rig.tcp.held_len() == 1);
    rig.take_over_on_quic(2);
    rig.quic.close_all(rig.now);
    rig.exchange_quic();
    rig.turn();
    assert_eq!(rig.live_transports(), Some((Transport::Tcp, None)));
    assert_eq!(rig.find_sent_transport(2), Some(Transport::Tcp));
    rig.tcp.answer_all();
    rig.run_until(|rig| rig.loads_len() == 2);
    let mut results = rig.take_results();
    results.sort_by_key(|(ticket, _)| *ticket);
    assert_eq!(results, [(1, Ok(())), (2, Ok(()))]);
}

#[test]
fn quic_and_the_draining_tcp_connection_failing_together_race_again_with_the_jobs_without_a_byte() {
    let mut rig = Rig::start(Some(derive_pubkey(&TEST_KEY)), build_quic_server(&TEST_KEY));
    rig.race(vec![rig.create_job(1)], rig.build_quic_client());
    rig.win_on_tcp();
    rig.run_until(|rig| rig.tcp.held_len() == 1);
    rig.tcp.answer_heads();
    rig.run_until(|rig| rig.find_job(1).first_byte_at.is_some());
    rig.add_job(3);
    rig.run_until(|rig| rig.tcp.held_len() == 2);
    rig.take_over_on_quic(2);
    rig.fail_tcp();
    rig.quic.close_all(rig.now);
    rig.exchange_quic();
    rig.turn();
    assert!(matches!(
        rig.net_loop.origins[&rig.key].phase,
        Phase::Racing(_)
    ));
    let results = rig.take_results();
    assert!(
        matches!(results[..], [(1, Err(LoadError::Io(_)))]),
        "{results:?}"
    );
    rig.tcp.answer_all();
    rig.run_until(|rig| rig.loads_len() == 2);
    let mut results = rig.take_results();
    results.sort_by_key(|(ticket, _)| *ticket);
    assert_eq!(results, [(2, Ok(())), (3, Ok(()))]);
    assert_eq!(rig.tcp.sessions.len(), 2);
}

#[test]
fn a_lost_tcp_connection_retires_the_quic_attempt_in_its_handshake_and_races_again() {
    let mut rig = Rig::start(Some(derive_pubkey(&TEST_KEY)), build_quic_server(&TEST_KEY));
    rig.race(vec![rig.create_job(1)], rig.build_quic_client());
    rig.win_on_tcp();
    rig.run_until(|rig| rig.tcp.held_len() == 1);
    rig.fail_tcp();
    rig.turn();
    assert!(matches!(
        rig.net_loop.origins[&rig.key].phase,
        Phase::Racing(_)
    ));
    assert_eq!(rig.net_loop.closing.len(), 1);
    assert!(rig.take_results().is_empty());
    rig.tcp.answer_all();
    rig.run_until(|rig| rig.loads_len() == 1);
    assert_eq!(rig.take_results(), [(1, Ok(()))]);
}

#[test]
fn an_early_quic_job_before_a_tcp_win_is_answered_once_from_tcp_and_its_quic_stream_is_stopped() {
    let mut rig = Rig::start(Some(derive_pubkey(&TEST_KEY)), build_quic_server(&TEST_KEY));
    let config = rig.build_quic_client();
    let mut first = rig.quic.connect(config.clone(), rig.now);
    rig.quic.exchange(vec![first.quic_mut().unwrap()], rig.now);
    assert!(!first.quic_mut().unwrap().connection.is_handshaking());
    rig.race(vec![rig.create_job(1)], config);
    rig.turn();
    let Some(Sent {
        stream: StreamKey::Quic(early),
        is_early: true,
    }) = rig.find_job(1).sent
    else {
        panic!("the job leaves in 0-RTT");
    };
    rig.win_on_tcp();
    assert_eq!(rig.find_sent_transport(1), Some(Transport::Tcp));
    rig.tcp.answer_all();
    rig.run_until(|rig| rig.loads_len() == 1);
    rig.exchange_quic();
    rig.turn();
    assert_eq!(rig.live_transports(), Some((Transport::Quic, None)));
    assert_eq!(rig.take_results(), [(1, Ok(()))]);
    assert!(rig.quic.stopped.contains(&early));
}

#[test]
fn a_cancelled_quic_job_clears_its_probe_while_a_job_drains_on_tcp() {
    let mut rig = Rig::start(Some(derive_pubkey(&TEST_KEY)), build_quic_server(&TEST_KEY));
    rig.race(vec![rig.create_job(1)], rig.build_quic_client());
    rig.win_on_tcp();
    rig.run_until(|rig| rig.tcp.held_len() == 1);
    rig.take_over_on_quic(2);
    let deadline = rig
        .find_live_conn(Transport::Quic)
        .find_probe_deadline()
        .expect("a job on a reused connection arms the probe");
    rig.net_loop.cancel_job(2);
    rig.now = deadline;
    rig.turn();
    assert_eq!(
        rig.live_transports(),
        Some((Transport::Quic, Some(Transport::Tcp)))
    );
    assert!(rig.take_results().is_empty());
}

#[rustfmt::skip]
struct Rig {
    net_loop  : NetLoop,
    /// Held open so `take_commands` does not read a closed channel as `Stop`.
    _commands : Sender<Command>,
    loads     : Receiver<LoadResult>,
    results   : Vec<(u64, Result<(), LoadError>)>,
    key       : OriginKey,
    tcp       : TcpPeer,
    quic      : QuicPeer,
    now       : Instant,
}

impl Rig {
    fn start(expected: Option<[u8; 32]>, quic_server: Arc<ServerConfig>) -> Self {
        let (commands, received) = mpsc::channel();
        let (results, loads) = mpsc::channel();
        let net_loop = NetLoop::new(
            received,
            results,
            WakeProxy::default(),
            Transports::TCP_ONLY,
        )
        .unwrap();
        let tcp = TcpPeer::start();
        let key = OriginKey {
            host: Host::Ip(IpAddr::V4(Ipv4Addr::LOCALHOST)),
            port: tcp.address.port(),
            expected,
        };
        Self {
            net_loop,
            _commands: commands,
            loads,
            results: Vec::new(),
            key,
            tcp,
            quic: QuicPeer::new(quic_server),
            now: Instant::now(),
        }
    }

    fn build_quic_client(&self) -> ClientConfig {
        build_client_quic_config(self.key.expected, Arc::new(SystemClock)).unwrap()
    }

    fn create_job(&self, ticket: u64) -> Job {
        Job::new(ticket, JobKind::Image, "/", self.now)
    }

    fn add_job(&mut self, ticket: u64) {
        let job = self.create_job(ticket);
        self.net_loop
            .origins
            .get_mut(&self.key)
            .unwrap()
            .jobs
            .push(job);
    }

    fn race(&mut self, jobs: Vec<Job>, quic_config: ClientConfig) {
        let tcp_config = build_client_tls_config(self.key.expected, Arc::new(SystemClock)).unwrap();
        let race = Box::new(Race {
            address: self.tcp.address,
            remaining: VecDeque::new(),
            server_name: "127.0.0.1".to_owned(),
            racer: ConnectRacer::new(self.now),
            quic: Some(self.quic.connect(quic_config, self.now)),
            tcp: None,
            quic_error: None,
            tcp_error: None,
            last_error: None,
            tcp_config,
        });
        self.net_loop.origins.insert(
            self.key.clone(),
            Origin {
                jobs,
                phase: Phase::Racing(race),
            },
        );
    }

    fn win_on_tcp(&mut self) {
        self.now += FALLBACK_DELAY;
        self.run_until(|rig| rig.live_transports().is_some());
        assert_eq!(
            self.live_transports(),
            Some((Transport::Tcp, Some(Transport::Quic)))
        );
    }

    fn take_over_on_quic(&mut self, ticket: u64) {
        self.exchange_quic();
        self.turn();
        assert_eq!(
            self.live_transports(),
            Some((Transport::Quic, Some(Transport::Tcp)))
        );
        self.add_job(ticket);
        self.turn();
        assert_eq!(self.find_sent_transport(ticket), Some(Transport::Quic));
    }

    fn exchange_quic(&mut self) {
        let clients = self
            .net_loop
            .origins
            .values_mut()
            .flat_map(|origin| origin.phase.conns_mut())
            .filter_map(Conn::quic_mut)
            .collect();
        self.quic.exchange(clients, self.now);
    }

    fn fail_tcp(&mut self) {
        let tcp = self.find_live_conn(Transport::Tcp).tcp_mut().unwrap();
        tcp.fail(AttemptError::Connect(
            "the row drops the connection".to_owned(),
        ));
    }

    fn turn(&mut self) {
        self.tcp.serve();
        let mut events = Events::with_capacity(EVENT_CAPACITY);
        self.net_loop
            .poll
            .poll(&mut events, Some(Duration::ZERO))
            .unwrap();
        assert!(self.net_loop.run_turn(&events, self.now, TURN_BUDGET));
        self.collect_results();
    }

    /// Runs turns at the same `now` on real readiness until `is_done` holds, whatever the moment the kernel delivers
    /// the bytes.
    fn run_until(&mut self, is_done: impl Fn(&Self) -> bool) {
        let mut events = Events::with_capacity(EVENT_CAPACITY);
        for _ in 0..WAIT_TURNS {
            self.tcp.serve();
            self.net_loop
                .poll
                .poll(&mut events, Some(POLL_WAIT))
                .unwrap();
            assert!(self.net_loop.run_turn(&events, self.now, TURN_BUDGET));
            self.collect_results();
            if is_done(self) {
                return;
            }
        }
        panic!("the loop reaches the state the row waits for");
    }

    fn live_transports(&self) -> Option<(Transport, Option<Transport>)> {
        match &self.net_loop.origins.get(&self.key)?.phase {
            Phase::Live { main, side } => {
                Some((main.transport(), side.as_ref().map(Conn::transport)))
            }
            Phase::Resolving | Phase::Racing(_) => None,
        }
    }

    fn find_live_conn(&mut self, transport: Transport) -> &mut Conn {
        self.net_loop
            .origins
            .get_mut(&self.key)
            .unwrap()
            .phase
            .conns_mut()
            .find(|conn| conn.transport() == transport)
            .expect("the origin holds a connection of this transport")
    }

    fn is_quic_side_closed(&mut self) -> bool {
        let conn = self.find_live_conn(Transport::Quic);
        conn.quic_mut().unwrap().connection.is_closed()
    }

    fn find_job(&self, ticket: u64) -> &Job {
        self.net_loop.origins[&self.key]
            .jobs
            .iter()
            .find(|job| job.ticket == ticket)
            .expect("the origin holds the job")
    }

    fn find_sent_transport(&self, ticket: u64) -> Option<Transport> {
        self.find_job(ticket)
            .sent
            .map(|sent| sent.stream.transport())
    }

    fn loads_len(&self) -> usize {
        self.results.len()
    }

    fn take_results(&mut self) -> Vec<(u64, Result<(), LoadError>)> {
        mem::take(&mut self.results)
    }

    fn collect_results(&mut self) {
        for result in self.loads.try_iter() {
            let outcome = match result.payload {
                LoadPayload::Image(outcome) => outcome.map(|_| ()),
                LoadPayload::Symbol(_) => unreachable!("the rows load images"),
            };
            self.results.push((result.ticket, outcome));
        }
    }
}

#[rustfmt::skip]
struct TcpPeer {
    address      : SocketAddr,
    listener     : TcpListener,
    config       : Arc<rustls::ServerConfig>,
    sessions     : Vec<TcpSession>,
    is_answering : bool,
}

impl TcpPeer {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let cert = build_test_delegation(&TEST_KEY);
        let config = build_server_tls_config(cert, &SERVER_KEY, Arc::new(SystemClock)).unwrap();
        Self {
            address: listener.local_addr().unwrap(),
            listener,
            config,
            sessions: Vec::new(),
            is_answering: false,
        }
    }

    fn serve(&mut self) {
        while let Ok((socket, _)) = self.listener.accept() {
            socket.set_nonblocking(true).unwrap();
            socket.set_nodelay(true).unwrap();
            let tls = ServerConnection::new(Arc::clone(&self.config)).unwrap();
            self.sessions.push(TcpSession {
                socket,
                link: TlsMux::new(tls, Instant::now()),
                held: Vec::new(),
            });
        }
        let is_answering = self.is_answering;
        for session in &mut self.sessions {
            session.read();
            if is_answering {
                session.answer_held(ResponsePart::Whole);
            }
            session.write();
        }
    }

    fn held_len(&self) -> usize {
        self.sessions.iter().map(|session| session.held.len()).sum()
    }

    fn answer_all(&mut self) {
        self.is_answering = true;
        for session in &mut self.sessions {
            session.answer_held(ResponsePart::Whole);
            session.write();
        }
    }

    fn answer_heads(&mut self) {
        for session in &mut self.sessions {
            session.answer_held(ResponsePart::Head);
            session.write();
        }
    }
}

struct TcpSession {
    socket: StdTcpStream,
    link: TlsMux,
    held: Vec<HeldRequest>,
}

impl TcpSession {
    fn read(&mut self) {
        let mut buffer = vec![0; TCP_READ_BUFFER_SIZE];
        let mut events = Vec::new();
        while let Ok(len) = self.socket.read(&mut buffer) {
            if len == 0
                || self
                    .link
                    .feed_tls(&buffer[..len], Instant::now(), &mut events)
                    .is_err()
            {
                break;
            }
        }
        for event in events {
            if let MuxEvent::Headers { stream_id, .. } = event {
                self.held.push(HeldRequest {
                    stream: stream_id,
                    has_head: false,
                });
            }
        }
    }

    fn answer_held(&mut self, part: ResponsePart) {
        let mux = self.link.mux_mut();
        for request in &mut self.held {
            if !request.has_head {
                mux.send_headers(request.stream, build_response_head());
                request.has_head = true;
            }
            if part == ResponsePart::Whole {
                let body = Bytes::from(vec![0; size_of::<NakHeader>()]);
                mux.send_data(request.stream, body, true);
            }
        }
        if part == ResponsePart::Whole {
            self.held.clear();
        }
    }

    fn write(&mut self) {
        let mut scratch = vec![0; TLS_MUX_SCRATCH_SIZE];
        let _ = self.link.write_tls(&mut scratch, &mut self.socket);
        let _ = self.socket.flush();
    }
}

struct HeldRequest {
    stream: u32,
    has_head: bool,
}

#[derive(Copy, Clone, PartialEq, Eq)]
enum ResponsePart {
    Head,
    Whole,
}

/// A QUIC server in memory whose datagrams move only when the row calls `exchange`, so a handshake completes in the
/// turn the row picks.
struct QuicPeer {
    client: Endpoint,
    server: Endpoint,
    conns: Vec<(ConnectionHandle, Connection)>,
    stopped: HashSet<StreamId>,
}

impl QuicPeer {
    fn new(server_config: Arc<ServerConfig>) -> Self {
        let config = Arc::new(EndpointConfig::default());
        Self {
            client: Endpoint::new(Arc::clone(&config), None, true, None),
            server: Endpoint::new(config, Some(server_config), true, None),
            conns: Vec::new(),
            stopped: HashSet::new(),
        }
    }

    fn connect(&mut self, config: ClientConfig, now: Instant) -> Conn {
        let (handle, connection) = self
            .client
            .connect(now, config, QUIC_SERVER, "127.0.0.1")
            .unwrap();
        Conn::new(Link::Quic(QuicConn::new(0, handle, connection)), now)
    }

    fn exchange(&mut self, mut clients: Vec<&mut QuicConn>, now: Instant) {
        let Self {
            client: client_endpoint,
            server: server_endpoint,
            conns,
            stopped,
        } = self;
        let mut buffer = Vec::new();
        loop {
            let mut has_moved = false;
            let mut to_client = Vec::new();
            for client in &mut clients {
                while let Some(event) = client.connection.poll_endpoint_events() {
                    if let Some(reply) = client_endpoint.handle_event(client.handle, event) {
                        client.connection.handle_event(reply);
                    }
                }
                while let Some(transmit) = client.connection.poll_transmit(now, 1, &mut buffer) {
                    let datagram = BytesMut::from(&buffer[..transmit.size]);
                    buffer.clear();
                    has_moved = true;
                    let event =
                        server_endpoint.handle(now, QUIC_CLIENT, None, None, datagram, &mut buffer);
                    match event {
                        Some(DatagramEvent::NewConnection(incoming)) => {
                            match server_endpoint.accept(incoming, now, &mut buffer, None) {
                                Ok(accepted) => conns.push(accepted),
                                Err(error) => to_client.extend(
                                    error
                                        .response
                                        .map(|reply| BytesMut::from(&buffer[..reply.size])),
                                ),
                            }
                        }
                        Some(DatagramEvent::ConnectionEvent(handle, event)) => {
                            if let Some((_, server)) =
                                conns.iter_mut().find(|(at, _)| *at == handle)
                            {
                                server.handle_event(event);
                            }
                        }
                        Some(DatagramEvent::Response(reply)) => {
                            to_client.push(BytesMut::from(&buffer[..reply.size]));
                        }
                        None => {}
                    }
                    buffer.clear();
                }
            }
            for (handle, server) in conns.iter_mut() {
                while let Some(event) = server.poll() {
                    match event {
                        Event::Stream(StreamEvent::Opened { dir: Dir::Bi }) => {
                            while server.streams().accept(Dir::Bi).is_some() {}
                        }
                        Event::Stream(StreamEvent::Stopped { id, .. }) => {
                            stopped.insert(id);
                        }
                        _ => {}
                    }
                }
                while let Some(event) = server.poll_endpoint_events() {
                    if let Some(reply) = server_endpoint.handle_event(*handle, event) {
                        server.handle_event(reply);
                    }
                }
                while let Some(transmit) = server.poll_transmit(now, 1, &mut buffer) {
                    to_client.push(BytesMut::from(&buffer[..transmit.size]));
                    buffer.clear();
                }
            }
            has_moved |= !to_client.is_empty();
            for datagram in to_client {
                let event =
                    client_endpoint.handle(now, QUIC_SERVER, None, None, datagram, &mut buffer);
                buffer.clear();
                if let Some(DatagramEvent::ConnectionEvent(handle, event)) = event
                    && let Some(client) = clients.iter_mut().find(|client| client.handle == handle)
                {
                    client.connection.handle_event(event);
                }
            }
            if !has_moved {
                return;
            }
        }
    }

    fn close_all(&mut self, now: Instant) {
        for (_, server) in &mut self.conns {
            server.close(now, VarInt::from_u32(0), Bytes::new());
        }
    }
}

fn build_quic_server(publisher_key: &[u8; 32]) -> Arc<ServerConfig> {
    let clock: Arc<dyn Clock> = Arc::new(SystemClock);
    let not_after = clock.unix_secs().unwrap() + SECS_PER_DAY;
    let sessions = Arc::new(ServerSessionStore::new(not_after, 1024, Arc::clone(&clock)));
    let cert = build_test_delegation(publisher_key);
    build_server_quic_config(cert, &SERVER_KEY, sessions, 1000, clock).unwrap()
}

/// A QUIC server whose TLS offers another protocol, so its handshake ends with the crypto alert of a missing ALPN.
fn build_quic_server_without_nak_1() -> Arc<ServerConfig> {
    let cert = build_test_delegation(&TEST_KEY);
    let tls = build_server_tls_config(cert, &SERVER_KEY, Arc::new(SystemClock)).unwrap();
    let mut tls = (*tls).clone();
    tls.alpn_protocols = vec![b"nak/0".to_vec()];
    let crypto = QuicServerConfig::try_from(Arc::new(tls)).unwrap();
    Arc::new(ServerConfig::with_crypto(Arc::new(crypto)))
}

fn build_test_delegation(publisher_key: &[u8; 32]) -> Vec<u8> {
    let now_secs = SystemClock.unix_secs().unwrap();
    build_delegation(
        publisher_key,
        9,
        now_secs - 60,
        now_secs + SECS_PER_DAY,
        derive_pubkey(&SERVER_KEY),
        &[DelegationSan::Ipv4([127, 0, 0, 1])],
    )
    .unwrap()
}

fn build_response_head() -> Vec<u8> {
    let header = Flight1ResponseHeader {
        status: FLIGHT1_NAK_FOLLOWS,
        flags: 0,
        slug_len: SLUG.len() as u16,
        nak_len: size_of::<NakHeader>() as u32,
    };
    [&header.to_le_bytes()[..], SLUG.as_bytes()].concat()
}
