use std::io::{Read, Write};
use std::net::TcpStream as StdTcpStream;

use bytes::Bytes;
use rustls::ServerConnection;

use nak_abi::nak_file::NakHeader;
use nak_abi::wire::{FLIGHT1_NAK_FOLLOWS, Flight1ResponseHeader};
use nak_transport::MuxEvent;

use super::*;

pub(super) const SERVER_KEY: [u8; 32] = [0x44; 32];
pub(super) const SECS_PER_DAY: u64 = 86_400;
pub(super) const RESPONSE_HEAD_LEN: usize = size_of::<Flight1ResponseHeader>() + SLUG.len();
pub(super) const WAIT_TURNS: usize = 1000;
pub(super) const POLL_WAIT: Duration = Duration::from_millis(10);
const SLUG: &str = "app";
const IMAGE_LEN: usize = size_of::<NakHeader>();

#[rustfmt::skip]
pub(super) struct TcpPeer {
    pub(super) address : SocketAddr,
    listener           : TcpListener,
    config             : Arc<rustls::ServerConfig>,
    sessions           : Vec<TcpSession>,
    is_answering       : bool,
}

impl TcpPeer {
    pub(super) fn start() -> Self {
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

    pub(super) fn serve(&mut self) {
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
                session.answer_held(ResponsePart::WHOLE);
            }
            session.write();
        }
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
            nak_len: IMAGE_LEN as u32,
        });
    }

    /// A request without its head gets the head of an image of `IMAGE_LEN` before a body.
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
        len: IMAGE_LEN,
        is_fin: false,
    };
    const WHOLE: Self = Self::Body {
        len: IMAGE_LEN,
        is_fin: true,
    };
}

#[rustfmt::skip]
pub(super) struct ClientRig {
    pub(super) net_loop : NetLoop,
    /// Held open so `take_commands` does not read a closed channel as `Stop`.
    _commands           : Sender<Command>,
    loads               : Receiver<LoadResult>,
    pub(super) results  : Vec<(u64, Result<(), LoadError>)>,
    pub(super) tcp      : TcpPeer,
    pub(super) now      : Instant,
}

impl ClientRig {
    pub(super) fn start(now: Instant) -> Self {
        let (net_loop, commands, loads) = build_loop();
        Self {
            net_loop,
            _commands: commands,
            loads,
            results: Vec::new(),
            tcp: TcpPeer::start(),
            now,
        }
    }

    pub(super) fn create_job(&self, ticket: u64) -> Job {
        Job::new(ticket, JobKind::Image, "/", self.now)
    }

    pub(super) fn add_job(&mut self, ticket: u64) {
        let job = self.create_job(ticket);
        self.find_origin().jobs.push(job);
    }

    pub(super) fn turn(&mut self) {
        self.tcp.serve();
        let mut events = Events::with_capacity(EVENT_CAPACITY);
        self.net_loop
            .poll
            .poll(&mut events, Some(Duration::ZERO))
            .unwrap();
        assert!(self.net_loop.run_turn(&events, self.now, TURN_BUDGET));
        self.collect_results();
    }

    pub(super) fn run_until(&mut self, is_done: impl Fn(&Self) -> bool) {
        let mut events = Events::with_capacity(EVENT_CAPACITY);
        for _ in 0..WAIT_TURNS {
            self.tcp.serve();
            if is_done(self) {
                return;
            }
            self.net_loop
                .poll
                .poll(&mut events, Some(POLL_WAIT))
                .unwrap();
            assert!(self.net_loop.run_turn(&events, self.now, TURN_BUDGET));
            self.collect_results();
        }
        panic!("the loop reaches the state the row waits for");
    }

    pub(super) fn set_cached_identity(&mut self, key: &OriginKey, identity: Option<[u8; 32]>) {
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
            Phase::Live { main, side } => {
                Some((main.transport(), side.as_ref().map(Conn::transport)))
            }
            Phase::Resolving | Phase::Racing(_) => None,
        }
    }

    pub(super) fn loads_len(&self) -> usize {
        self.results.len()
    }

    pub(super) fn take_results(&mut self) -> Vec<(u64, Result<(), LoadError>)> {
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

pub(super) fn build_test_delegation(publisher_key: &[u8; 32]) -> Vec<u8> {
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
            if let MuxEvent::Headers { stream_id, payload } = event {
                self.held.push(HeldRequest {
                    stream: stream_id,
                    has_head: false,
                    payload,
                });
            }
        }
    }

    fn answer_held(&mut self, part: ResponsePart) {
        let mux = self.link.mux_mut();
        for request in &mut self.held {
            if !request.has_head {
                let nak_len = match part {
                    ResponsePart::Head { nak_len } => nak_len,
                    ResponsePart::Body { .. } => IMAGE_LEN as u32,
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
        let mut scratch = vec![0; TLS_MUX_SCRATCH_SIZE];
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
