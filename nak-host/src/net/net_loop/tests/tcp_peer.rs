use std::io::{Read, Write};
use std::net::TcpStream as StdTcpStream;

use bytes::Bytes;
use rustls::ServerConnection;

use nak_abi::nak_file::NakHeader;
use nak_abi::wire::{FLIGHT1_HAS_ROUTE_PAYLOAD, FLIGHT1_NAK_FOLLOWS, Flight1ResponseHeader, ResponseHeader};
use nak_transport::MuxEvent;

use super::*;

pub(super) const SERVER_KEY: [u8; 32] = [0x44; 32];
pub(super) const SECS_PER_DAY: u64 = 86_400;
pub(super) const RESPONSE_HEAD_BYTES: usize = size_of::<Flight1ResponseHeader>() + SLUG.len();
pub(super) const WAIT_TURNS: usize = 1000;
pub(super) const POLL_WAIT: Duration = Duration::from_millis(10);
const SLUG: &str = "app";
const IMAGE_BYTES: usize = size_of::<NakHeader>();

#[rustfmt::skip]
pub(super) struct TcpPeer {
    pub(super) address : SocketAddr,
    listener           : TcpListener,
    /// Holds the UDP port of the listener, so the QUIC Initials a row sends to the address of the peer reach no server.
    _silent_udp        : StdUdpSocket,
    config             : Arc<rustls::ServerConfig>,
    sessions           : Vec<TcpSession>,
    is_answering       : bool,
}

impl TcpPeer {
    pub(super) fn start() -> Self {
        let unix_secs = SystemClock.unix_secs().unwrap();
        Self::start_valid_within(unix_secs - 60, unix_secs + SECS_PER_DAY)
    }

    /// A peer whose delegation holds from `not_before` until `not_after` in Unix seconds.
    pub(super) fn start_valid_within(not_before: u64, not_after: u64) -> Self {
        let (silent_udp, listener) = bind_silent_port();
        listener.set_nonblocking(true).unwrap();
        let cert = build_dated_delegation(&TEST_KEY, not_before, not_after);
        let config = build_server_tls_config(cert, &SERVER_KEY, Arc::new(SystemClock)).unwrap();
        Self {
            address: listener.local_addr().unwrap(),
            listener,
            _silent_udp: silent_udp,
            config,
            sessions: Vec::new(),
            is_answering: false,
        }
    }

    pub(super) fn serve(&mut self) {
        while let Ok((socket, _)) = self.listener.accept() {
            socket.set_nonblocking(true).unwrap();
            socket.set_nodelay(true).unwrap();
            let tls = ServerConnection::new(Arc::clone(&self.config)).unwrap();
            self.sessions.push(TcpSession {
                socket,
                link: TlsMux::new(tls, Instant::now()),
                held: Vec::new(),
                stop_codes: Vec::new(),
            });
        }
        let is_answering = self.is_answering;
        for session in &mut self.sessions {
            session.read();
            if is_answering {
                session.answer_held(ResponsePart::WHOLE);
            }
            session.write();
        }
    }

    /// Sorted `STOP` error codes received from the client across sessions.
    pub(super) fn collect_stop_codes(&self) -> Vec<u32> {
        let mut codes: Vec<u32> = (self.sessions.iter())
            .flat_map(|session| session.stop_codes.iter().copied())
            .collect();
        codes.sort_unstable();
        codes
    }

    /// The bytes of the held calls that wait in the mux of the peer for credit of the client.
    pub(super) fn count_queued_bytes(&self) -> usize {
        (self.sessions.iter())
            .flat_map(|session| {
                let mux = session.link.mux();
                session.held.iter().map(|request| mux.queued_send_len(request.stream))
            })
            .sum()
    }

    pub(super) fn held_len(&self) -> usize {
        self.sessions.iter().map(|session| session.held.len()).sum()
    }

    pub(super) fn collect_held_payloads(&self) -> Vec<&[u8]> {
        self.sessions
            .iter()
            .flat_map(|session| &session.held)
            .map(|request| request.payload.as_slice())
            .collect()
    }

    pub(super) fn session_count(&self) -> usize {
        self.sessions.len()
    }

    pub(super) fn has_sent_server_flight(&self) -> bool {
        self.sessions
            .iter()
            .any(|session| session.link.tls().alpn_protocol().is_some())
    }

    /// Answers every held request whole, and every later one as it arrives.
    pub(super) fn answer_all(&mut self) {
        self.is_answering = true;
        self.answer(ResponsePart::WHOLE);
    }

    pub(super) fn answer_heads(&mut self) {
        self.answer(ResponsePart::Head {
            nak_len: IMAGE_BYTES as u32,
        });
    }

    /// Answers every held call with `header` as its `HEADERS` and `body`, and lets go of the calls when `is_fin`.
    pub(super) fn answer_calls(&mut self, header: ResponseHeader, body: &[u8], is_fin: bool) {
        for session in &mut self.sessions {
            let mux = session.link.mux_mut();
            for request in &mut session.held {
                if !request.has_head {
                    mux.send_headers(request.stream, header.to_le_bytes().to_vec());
                    request.has_head = true;
                }
                mux.send_data(request.stream, Bytes::copy_from_slice(body), is_fin);
            }
            if is_fin {
                session.held.clear();
            }
            session.write();
        }
    }

    /// Answers every held load with an image whose head carries `FLIGHT1_HAS_ROUTE_PAYLOAD`, then `header` as the second
    /// `HEADERS` and `body` with its `FIN` when `is_fin`, and keeps the loads held.
    pub(super) fn answer_route_loads(&mut self, header: ResponseHeader, body: &[u8], is_fin: bool) {
        for session in &mut self.sessions {
            let mux = session.link.mux_mut();
            for request in &mut session.held {
                let mut head = build_response_head(IMAGE_BYTES as u32);
                head[1] = FLIGHT1_HAS_ROUTE_PAYLOAD;
                mux.send_headers(request.stream, head);
                mux.send_data(request.stream, Bytes::from(vec![0; IMAGE_BYTES]), false);
                mux.send_headers(request.stream, header.to_le_bytes().to_vec());
                mux.send_data(request.stream, Bytes::copy_from_slice(body), is_fin);
                request.has_head = true;
            }
            session.write();
        }
    }

    /// Resets the answer of every held request with `code` and lets go of the requests.
    pub(super) fn reset_held(&mut self, code: u32) {
        for session in &mut self.sessions {
            let mux = session.link.mux_mut();
            for request in session.held.drain(..) {
                mux.reset_send(request.stream, code);
            }
            session.write();
        }
    }

    /// Closes every connection the peer accepted.
    pub(super) fn close_sessions(&mut self) {
        self.sessions.clear();
    }

    /// A request without its head gets the head of an image of `IMAGE_BYTES` before a body.
    pub(super) fn answer(&mut self, part: ResponsePart) {
        for session in &mut self.sessions {
            session.answer_held(part);
            session.write();
        }
    }
}

#[derive(Copy, Clone, PartialEq, Eq)]
pub(super) enum ResponsePart {
    Head { nak_len: u32 },
    Body { len: usize, is_fin: bool },
}

impl ResponsePart {
    pub(super) const WHOLE_WITHOUT_FIN: Self = Self::Body {
        len: IMAGE_BYTES,
        is_fin: false,
    };
    const WHOLE: Self = Self::Body {
        len: IMAGE_BYTES,
        is_fin: true,
    };
}

#[rustfmt::skip]
pub(super) struct ClientRig {
    pub(super) net_loop : NetLoop,
    /// Open command sender preventing premature channel-disconnect `Stop`, also used to inject `Command::Stop`.
    pub(super) commands : Sender<Command>,
    loads               : Receiver<NetEvent>,
    pub(super) results  : Vec<(u64, Result<(), LoadError>)>,
    pub(super) calls    : Vec<(u64, CallResult)>,
    pub(super) tcp      : TcpPeer,
    pub(super) now      : Instant,
}

impl ClientRig {
    pub(super) fn start(now: Instant) -> Self {
        let (net_loop, commands, loads) = build_loop();
        Self {
            net_loop,
            commands,
            loads,
            results: Vec::new(),
            calls: Vec::new(),
            tcp: TcpPeer::start(),
            now,
        }
    }

    pub(super) fn create_job(&self, ticket: u64) -> Job {
        Job::new(ticket, JobKind::Load, "/", self.now)
    }

    pub(super) fn add_job(&mut self, ticket: u64) {
        let job = self.create_job(ticket);
        self.find_origin().jobs.push(job);
    }

    pub(super) fn turn(&mut self) {
        assert!(self.try_turn());
    }

    /// Runs one `NetLoop` turn and returns `false` once the loop exits.
    pub(super) fn try_turn(&mut self) -> bool {
        self.tcp.serve();
        let mut events = Events::with_capacity(EVENT_CAPACITY);
        self.net_loop.poll.poll(&mut events, Some(Duration::ZERO)).unwrap();
        let is_running = self.net_loop.run_turn(&events, self.now, TURN_BUDGET);
        self.collect_results();
        is_running
    }

    /// Drives `NetLoop` turns until `run_turn` exits after `Stop`.
    pub(super) fn run_until_stopped(&mut self) {
        let mut events = Events::with_capacity(EVENT_CAPACITY);
        for _ in 0..WAIT_TURNS {
            self.tcp.serve();
            self.net_loop.poll.poll(&mut events, Some(POLL_WAIT)).unwrap();
            let is_running = self.net_loop.run_turn(&events, self.now, TURN_BUDGET);
            self.collect_results();
            if !is_running {
                return;
            }
        }
        panic!("the loop ends after its Stop");
    }

    pub(super) fn find_next_deadline(&mut self) -> Option<Instant> {
        let unix_secs = SystemClock.unix_secs().unwrap();
        self.net_loop.find_next_deadline(self.now, unix_secs)
    }

    pub(super) fn run_until(&mut self, is_done: impl Fn(&Self) -> bool) {
        let mut events = Events::with_capacity(EVENT_CAPACITY);
        for _ in 0..WAIT_TURNS {
            self.tcp.serve();
            if is_done(self) {
                return;
            }
            self.net_loop.poll.poll(&mut events, Some(POLL_WAIT)).unwrap();
            assert!(self.net_loop.run_turn(&events, self.now, TURN_BUDGET));
            self.collect_results();
        }
        panic!("the loop reaches the state the row waits for");
    }

    /// Runs turns on the events of the poll with the peer left mute, which accepts TCP in the kernel and does not speak
    /// TLS.
    pub(super) fn run_mute_until(&mut self, is_done: impl Fn(&mut Self) -> bool) {
        let mut events = Events::with_capacity(EVENT_CAPACITY);
        for _ in 0..WAIT_TURNS {
            if is_done(self) {
                return;
            }
            self.net_loop.poll.poll(&mut events, Some(POLL_WAIT)).unwrap();
            assert!(self.net_loop.run_turn(&events, self.now, TURN_BUDGET));
            self.collect_results();
        }
        panic!("the loop reaches the state the row waits for");
    }

    /// Runs one turn without the events of the poll, so the loop does not see a TCP connect the kernel finished.
    pub(super) fn turn_without_events(&mut self) {
        let events = Events::with_capacity(EVENT_CAPACITY);
        assert!(self.net_loop.run_turn(&events, self.now, TURN_BUDGET));
        self.collect_results();
    }

    pub(super) fn race_to_peer(&mut self) {
        self.net_loop.transports = Transports::BOTH;
        let key = OriginKey {
            host: Host::Ip(self.tcp.address.ip()),
            port: self.tcp.address.port(),
            expected: None,
        };
        let race = (self.net_loop)
            .start_race(&key, self.tcp.address, VecDeque::new(), None, self.now)
            .unwrap();
        let origin = Origin {
            jobs: vec![self.create_job(1)],
            phase: Phase::Racing(race),
            pin: None,
            busy_tokens: BUSY_BUCKET_HALVES,
            quic_lost_at: None,
        };
        self.net_loop.origins.insert(key, origin);
    }

    pub(super) fn set_cached_identity(&mut self, key: &OriginKey, identity: Option<[u8; 32]>) {
        let identity = identity.map(PublisherIdentity::unrotated);
        let entry = self.net_loop.configs.entries.get_mut(key);
        entry.unwrap().last_identity = identity;
    }

    pub(super) fn find_origin(&mut self) -> &mut Origin {
        self.net_loop.origins.values_mut().next().unwrap()
    }

    pub(super) fn find_job(&self, ticket: u64) -> &Job {
        let origin = self.net_loop.origins.values().next().unwrap();
        origin
            .jobs
            .iter()
            .find(|job| job.ticket == ticket)
            .expect("the origin holds the job")
    }

    pub(super) fn live_transports(&self) -> Option<(Transport, Option<Transport>)> {
        match &self.net_loop.origins.values().next()?.phase {
            Phase::Live { main, side } => Some((main.transport(), side.as_ref().map(Conn::transport))),
            Phase::Resolving | Phase::Racing(_) => None,
        }
    }

    pub(super) fn loads_len(&self) -> usize {
        self.results.len()
    }

    pub(super) fn take_results(&mut self) -> Vec<(u64, Result<(), LoadError>)> {
        mem::take(&mut self.results)
    }

    pub(super) fn collect_ended_calls(&self) -> Vec<(u64, u32)> {
        (self.calls.iter())
            .map(|(ticket, result)| (*ticket, result.code))
            .collect()
    }

    fn collect_results(&mut self) {
        for result in self.loads.try_iter() {
            let outcome = match result.kind {
                NetEventKind::Load(outcome) => outcome.map(|_| ()),
                NetEventKind::Call(call) => {
                    self.calls.push((result.ticket, call));
                    continue;
                }
                NetEventKind::Symbols(_) | NetEventKind::PicturePrefix(_) => {
                    panic!("the rows load images")
                }
            };
            self.results.push((result.ticket, outcome));
        }
    }
}

pub(super) fn build_test_delegation(publisher_key: &[u8; 32]) -> Vec<u8> {
    let unix_secs = SystemClock.unix_secs().unwrap();
    build_dated_delegation(publisher_key, unix_secs - 60, unix_secs + SECS_PER_DAY)
}

pub(super) fn build_dated_delegation(publisher_key: &[u8; 32], not_before: u64, not_after: u64) -> Vec<u8> {
    build_delegation(
        publisher_key,
        9,
        not_before,
        not_after,
        derive_pubkey(&SERVER_KEY),
        &[DelegationSan::Ipv4([127, 0, 0, 1])],
    )
    .unwrap()
}

struct TcpSession {
    socket: StdTcpStream,
    link: TlsMux,
    held: Vec<HeldRequest>,
    stop_codes: Vec<u32>,
}

impl TcpSession {
    fn read(&mut self) {
        let mut buffer = vec![0; TCP_READ_BUFFER_BYTES];
        let mut events = Vec::new();
        while let Ok(len) = self.socket.read(&mut buffer) {
            if len == 0 || self.link.feed_tls(&buffer[..len], Instant::now(), &mut events).is_err() {
                break;
            }
        }
        for event in events {
            match event {
                MuxEvent::Headers { stream_id, payload } => self.held.push(HeldRequest {
                    stream: stream_id,
                    has_head: false,
                    payload,
                }),
                MuxEvent::Stopped { code, .. } => self.stop_codes.push(code),
                _ => {}
            }
        }
    }

    fn answer_held(&mut self, part: ResponsePart) {
        let mux = self.link.mux_mut();
        for request in &mut self.held {
            if !request.has_head {
                let nak_len = match part {
                    ResponsePart::Head { nak_len } => nak_len,
                    ResponsePart::Body { .. } => IMAGE_BYTES as u32,
                };
                mux.send_headers(request.stream, build_response_head(nak_len));
                request.has_head = true;
            }
            if let ResponsePart::Body { len, is_fin } = part {
                mux.send_data(request.stream, Bytes::from(vec![0; len]), is_fin);
            }
        }
        if matches!(part, ResponsePart::Body { is_fin: true, .. }) {
            self.held.clear();
        }
    }

    fn write(&mut self) {
        let mut scratch = vec![0; TLS_MUX_SCRATCH_BYTES];
        let _ = self.link.write_tls(&mut scratch, &mut self.socket);
        let _ = self.socket.flush();
    }
}

struct HeldRequest {
    stream: u32,
    has_head: bool,
    payload: Vec<u8>,
}

fn build_response_head(nak_len: u32) -> Vec<u8> {
    let header = Flight1ResponseHeader {
        status: FLIGHT1_NAK_FOLLOWS,
        flags: 0,
        slug_len: SLUG.len() as u16,
        nak_len,
    };
    [&header.to_le_bytes()[..], SLUG.as_bytes()].concat()
}
