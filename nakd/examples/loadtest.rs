#![warn(clippy::indexing_slicing)]

//! Closed-loop load generator for `nakd`, in the model of `oha`. Each connection sends one request, waits for the whole
//! reply, rests for `--think-ms` and sends the next. `--new-conn` opens a fresh connection for every request, which
//! measures handshakes. A canary is a second run with `--conns 1` and a long `--think-ms`.

use std::error::Error;
use std::io::Read;
use std::mem;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream};
use std::process::ExitCode;
use std::sync::{Arc, Barrier, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use bytes::Bytes;
use mio::net::UdpSocket;
use mio::{Events, Poll, Token};
use quinn_proto::{
    ClientConfig, ConnectionHandle, DatagramEvent, Dir, Endpoint, EndpointConfig, ReadError, StreamId, VarInt,
};
use rustls::ClientConnection;
use rustls_pki_types::ServerName;
use sha2::{Digest, Sha256};
use socket2::{Domain, Socket, Type};

use nak_abi::ABI_VERSION;
use nak_abi::wire::{
    FLIGHT1_CATALOG_FOLLOWS, FLIGHT1_HAS_ROUTE_PAYLOAD, FLIGHT1_NAK_FOLLOWS, FLIGHT1_NAK_UP_TO_DATE,
    FLIGHT1_RETRY_1RTT, Flight1RequestHeader, Flight1ResponseHeader, MAX_0RTT_REPLAY_BYTES, MAX_SQE_RECV_BYTES,
    MAX_STREAM_CHUNK_BYTES, MUX_FILE_INITIAL_CREDIT, NAK1_WIRE_VERSION, OUTCOME_OK, OUTCOME_RETRY_1RTT, REQ_FLAG_0RTT,
    RequestHeader, ResponseHeader, WIRE_OP_ACTION, WIRE_OP_OPEN_APP, WIRE_OP_QUERY, WIRE_OP_STREAM,
};
use nak_transport::{
    MuxEvent, RefusedValidity, SystemClock, TLS_MUX_SCRATCH_BYTES, TlsMux, UDP_RECV_BUFFER_BYTES, UdpPort,
    UdpRecvOutcome, build_client_quic_config, build_client_tls_config,
};

const USAGE: &str = "\
Usage: loadtest --server <ip:port> [options]

  --server <ip:port>        Address of the nakd to load
  --server-name <name>      Name checked against the delegation, the IP of --server by default
  --publisher-key <hex>     Publisher key the delegation must chain to
  --src <ip>                Local address to send from
  --transport <quic|tcp>    quic by default
  --conns <n>               Connections, each with one request in flight, 1 by default
  --new-conn                Opens a fresh connection for every request
  --resume                  Resumes the TLS session and sends the token of the last QUIC connection
  --0rtt                    Resumes as --resume does and sends each request in 0-RTT, takes --new-conn
  --secs <s>                Length of the measured window, 10 by default
  --warm <s>                Seconds before the window, 1 by default
  --think-ms <ms>           Rest of a connection between two requests, 0 by default
  --timeout <s>             Limit of one request, 10 by default
  --op <op>                 open, query, action or stream, open by default
  --route <path>            Route of an open, / by default
  --cached                  Sends the SHA-256 of the image from the first open with every later open
  --slug <slug>             App of a query, an action or a stream
  --path <path>             Route of a query, an action or a stream
  --reply-bytes <n>         Opens a query or an action with the window of a reply of n bytes
  --chunk-bytes <n>         Bytes of one read of a stream up to 524288, 65536 by default
  --body-bytes <n>          Body of an action, 0 by default
  --body-hex <hex>          Body of an action, given in hex";
const USAGE_EXIT_CODE: u8 = 2;
const PORT: Token = Token(0);
const RECV_BUDGET: usize = 64;
const TCP_READ_BYTES: usize = 256 << 10;
const FLIGHT1_PREFIX_BYTES: usize = 8;
const RESPONSE_PREFIX_BYTES: usize = 12;
const BODY_FILL: u8 = 7;
const DEFAULT_CHUNK_BYTES: u32 = 64 << 10;
/// The smallest stream window past `MAX_STREAM_CHUNK_BYTES` whose `MAX_STREAM_DATA` `quinn-proto` sends at once, since
/// it sends one only for a raise of an eighth of the new window.
const MIN_RAISED_STREAM_WINDOW: u32 = MAX_STREAM_CHUNK_BYTES + MAX_STREAM_CHUNK_BYTES / 7;

type Failure = Box<dyn Error + Send + Sync>;

fn main() -> ExitCode {
    let options = match parse_options(std::env::args().skip(1)) {
        Ok(Some(options)) => options,
        Ok(None) => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Err(error) => {
            eprintln!("loadtest: {error}\n\n{USAGE}");
            return ExitCode::from(USAGE_EXIT_CODE);
        }
    };
    match run(options) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("loadtest: {error}");
            ExitCode::FAILURE
        }
    }
}

#[rustfmt::skip]
struct Options {
    server        : SocketAddr,
    server_name   : String,
    publisher_key : Option<[u8; 32]>,
    src           : Option<IpAddr>,
    is_quic       : bool,
    conns         : usize,
    is_new_conn   : bool,
    resumes       : bool,
    sends_early   : bool,
    secs          : f64,
    warm          : f64,
    think         : Duration,
    timeout       : Duration,
    job           : Job,
}

struct Job {
    kind: JobKind,
    body: Bytes,
}

enum JobKind {
    Open {
        route: String,
        is_cached: bool,
    },
    Call {
        wire_op: u8,
        slug: String,
        path: String,
        reply_bytes: Option<u32>,
    },
    Stream {
        slug: String,
        path: String,
        chunk_bytes: u32,
    },
}

/// The bytes of one request and the length of its head, which TCP sends as one `HEADERS` frame.
struct Request {
    bytes: Vec<u8>,
    head_len: usize,
}

impl Job {
    fn build_request(&self, cached: Option<&[u8; 32]>, is_early: bool) -> Request {
        let flags = if is_early { REQ_FLAG_0RTT } else { 0 };
        let head = match &self.kind {
            JobKind::Open { route, .. } => {
                let header = Flight1RequestHeader {
                    wire_version: NAK1_WIRE_VERSION,
                    wire_op: WIRE_OP_OPEN_APP,
                    flags,
                    path_len: route.len() as u16,
                    client_abi_version: ABI_VERSION,
                    cached_nak_sha256: cached.copied().unwrap_or([0; 32]),
                };
                [&header.to_le_bytes()[..], route.as_bytes()].concat()
            }
            JobKind::Call {
                wire_op, slug, path, ..
            } => self.build_call_head(*wire_op, slug, path, flags),
            JobKind::Stream { slug, path, .. } => self.build_call_head(WIRE_OP_STREAM, slug, path, flags),
        };
        Request {
            head_len: head.len(),
            bytes: [&head[..], &self.body[..]].concat(),
        }
    }

    fn keeps_all(&self, cached: Option<&[u8; 32]>) -> bool {
        matches!(self.kind, JobKind::Open { is_cached: true, .. }) && cached.is_none()
    }

    /// The end of the window of a call that reads its whole reply, as `nak` opens it. It holds the head, the reply bytes
    /// and the byte past them, which shows a longer reply.
    fn find_call_window(&self) -> Option<u32> {
        match self.kind {
            JobKind::Call {
                reply_bytes: Some(bytes),
                ..
            } => Some(RESPONSE_PREFIX_BYTES as u32 + bytes + 1),
            JobKind::Open { .. } | JobKind::Call { .. } | JobKind::Stream { .. } => None,
        }
    }

    /// TCP credit of the reply past its head at the open, as `nak` grants it.
    fn calculate_response_credit(&self) -> u32 {
        match self.kind {
            JobKind::Call {
                reply_bytes: Some(bytes),
                ..
            } => bytes + 1,
            JobKind::Stream { .. } => MAX_STREAM_CHUNK_BYTES,
            JobKind::Open { .. } | JobKind::Call { .. } => MUX_FILE_INITIAL_CREDIT,
        }
    }

    /// The TCP window ahead of `len` bytes read. A call keeps the end of the window its open granted.
    fn calculate_read_window(&self, len: usize) -> u32 {
        match (self.find_call_window(), &self.kind) {
            (Some(window), _) => (window as usize).saturating_sub(len) as u32,
            (None, JobKind::Stream { .. }) => MAX_STREAM_CHUNK_BYTES,
            (None, JobKind::Open { .. } | JobKind::Call { .. }) => MUX_FILE_INITIAL_CREDIT,
        }
    }

    /// Judges a reply as `nak` does. A reply of a known length ends at that length, the reply of the route behind an image
    /// included, and a stream ends at its FIN whatever its `body_len_hint`.
    fn find_status(&self, reply: &Reply) -> Result<Status, String> {
        match self.kind {
            JobKind::Open { .. } => {
                let header = read_flight1_header(&reply.bytes).ok_or("a reply shorter than its header")?;
                let status = match header.status {
                    FLIGHT1_NAK_UP_TO_DATE => Status::UpToDate,
                    FLIGHT1_NAK_FOLLOWS | FLIGHT1_CATALOG_FOLLOWS => Status::Served,
                    status => return Err(format!("open status {status}")),
                };
                let image_end = find_image_end(&header);
                if header.flags & FLIGHT1_HAS_ROUTE_PAYLOAD == 0 {
                    check_reply_len(reply.len, image_end)?;
                    return Ok(status);
                }
                let route = read_response_header(&reply.route_head).ok_or("a route reply shorter than its header")?;
                if route.body_len_hint != u32::MAX {
                    check_reply_len(
                        reply.len,
                        image_end + RESPONSE_PREFIX_BYTES + route.body_len_hint as usize,
                    )?;
                }
                Ok(status)
            }
            JobKind::Call { .. } | JobKind::Stream { .. } => {
                let header = read_response_header(&reply.bytes).ok_or("a reply shorter than its header")?;
                if header.outcome != OUTCOME_OK {
                    return Err(format!("outcome {} code {}", header.outcome, header.code));
                }
                if matches!(self.kind, JobKind::Call { .. }) && header.body_len_hint != u32::MAX {
                    check_reply_len(reply.len, RESPONSE_PREFIX_BYTES + header.body_len_hint as usize)?;
                }
                Ok(Status::Served)
            }
        }
    }

    fn is_retry_1rtt(&self, reply: &[u8]) -> bool {
        match self.kind {
            JobKind::Open { .. } => {
                read_flight1_header(reply).is_some_and(|header| header.status == FLIGHT1_RETRY_1RTT)
            }
            JobKind::Call { .. } | JobKind::Stream { .. } => {
                read_response_header(reply).is_some_and(|header| header.outcome == OUTCOME_RETRY_1RTT)
            }
        }
    }

    fn build_call_head(&self, wire_op: u8, slug: &str, path: &str, flags: u16) -> Vec<u8> {
        let header = RequestHeader {
            wire_version: NAK1_WIRE_VERSION,
            wire_op,
            flags,
            slug_len: slug.len() as u16,
            path_len: path.len() as u16,
            body_len: self.body.len() as u32,
            ..RequestHeader::default()
        };
        [&header.to_le_bytes()[..], slug.as_bytes(), path.as_bytes()].concat()
    }
}

enum Status {
    Served,
    UpToDate,
}

/// The 0-RTT send of the first request of a connection with `--0rtt`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Early {
    /// The request went on a connection past its first request, or the run does not send early data.
    Unsent,
    /// The connection held no session to resume, so the request went in 1-RTT.
    Unavailable,
    Accepted,
    /// The server refused the early data of the connection, so the request went again in 1-RTT.
    Rejected,
    /// The server answered `OUTCOME_RETRY_1RTT`, so the request went again in 1-RTT.
    Retried,
}

#[rustfmt::skip]
struct Reply {
    bytes      : Vec<u8>,
    /// The head of the reply of the route behind the image of an open with `FLIGHT1_HAS_ROUTE_PAYLOAD`.
    route_head : Vec<u8>,
    len        : usize,
    is_open    : bool,
    keeps_all  : bool,
    chunks     : Option<Chunks>,
    sent       : usize,
    early      : Early,
    latency    : Duration,
}

impl Reply {
    fn new(job: &Job, cached: Option<&[u8; 32]>) -> Self {
        let chunk_bytes = match job.kind {
            JobKind::Stream { chunk_bytes, .. } => Some(chunk_bytes as usize),
            JobKind::Open { .. } | JobKind::Call { .. } => None,
        };
        Reply {
            bytes: Vec::new(),
            route_head: Vec::new(),
            len: 0,
            is_open: matches!(job.kind, JobKind::Open { .. }),
            keeps_all: job.keeps_all(cached),
            chunks: chunk_bytes.map(Chunks::new),
            sent: 0,
            early: Early::Unsent,
            latency: Duration::ZERO,
        }
    }

    fn take(&mut self, chunk: &[u8]) {
        let at = self.len;
        let head_left = RESPONSE_PREFIX_BYTES.saturating_sub(self.len);
        self.len += chunk.len();
        if let Some(chunks) = &mut self.chunks {
            chunks.add(chunk.len().saturating_sub(head_left));
        }
        let room = if self.keeps_all {
            chunk.len()
        } else {
            RESPONSE_PREFIX_BYTES.saturating_sub(self.bytes.len()).min(chunk.len())
        };
        self.bytes.extend_from_slice(chunk.get(..room).unwrap_or_default());
        // The header that places the route reply arrives at the latest with the chunk that holds the route reply
        let route_at = read_flight1_header(&self.bytes)
            .filter(|header| self.is_open && header.flags & FLIGHT1_HAS_ROUTE_PAYLOAD != 0)
            .map(|header| find_image_end(&header));
        if let Some(route_at) = route_at {
            let start = route_at + self.route_head.len();
            let end = (route_at + RESPONSE_PREFIX_BYTES).min(self.len);
            let bytes = chunk.get(start.saturating_sub(at)..end.saturating_sub(at));
            self.route_head.extend_from_slice(bytes.unwrap_or_default());
        }
    }

    /// Ends one read of the bytes that arrived, as `Stream::next_chunk` of `nak_sdk` takes them.
    fn end_read(&mut self) {
        if let Some(chunks) = &mut self.chunks {
            chunks.close();
        }
    }

    fn exceeds_call_window(&self, job: &Job) -> bool {
        job.find_call_window().is_some_and(|window| self.len >= window as usize)
    }
}

/// The chunks of a stream, each one read of at most `--chunk-bytes` of the bytes that arrived.
struct Chunks {
    limit: usize,
    pending: usize,
    count: u64,
}

impl Chunks {
    fn new(limit: usize) -> Self {
        Chunks {
            limit: limit.max(1),
            pending: 0,
            count: 0,
        }
    }

    fn add(&mut self, len: usize) {
        self.pending += len;
        self.count += (self.pending / self.limit) as u64;
        self.pending %= self.limit;
    }

    fn close(&mut self) {
        if self.pending > 0 {
            self.count += 1;
            self.pending = 0;
        }
    }
}

#[derive(Clone, Copy)]
struct Window {
    start: Instant,
    end: Instant,
}

/// The rest of one connection between two requests, and its first rest, which spreads the connections over one period.
#[derive(Clone, Copy)]
struct Pace {
    think: Duration,
    offset: Duration,
}

#[rustfmt::skip]
#[derive(Default)]
struct Outcome {
    latencies   : Vec<f64>,
    bytes       : u64,
    failures    : u64,
    up_to_date  : u64,
    chunks      : u64,
    early       : EarlyCounts,
    first_error : Option<String>,
    setup_error : Option<String>,
    packets     : Packets,
}

/// The packets that the closed QUIC connections of a worker sent and lost, from the path stats of `quinn`, and the
/// handshake time of each connection it opened.
#[derive(Default)]
struct Packets {
    sent: u64,
    lost: u64,
    handshakes: Vec<f64>,
}

impl Packets {
    fn add(&mut self, other: Packets) {
        self.sent += other.sent;
        self.lost += other.lost;
        self.handshakes.extend(other.handshakes);
    }
}

/// The served requests that went in 0-RTT and the ends of the others that tried.
#[derive(Default)]
struct EarlyCounts {
    accepted: u64,
    rejected: u64,
    retried: u64,
    unavailable: u64,
}

impl EarlyCounts {
    fn record(&mut self, early: Early) {
        match early {
            Early::Unsent => {}
            Early::Unavailable => self.unavailable += 1,
            Early::Accepted => self.accepted += 1,
            Early::Rejected => self.rejected += 1,
            Early::Retried => self.retried += 1,
        }
    }

    fn add(&mut self, other: &EarlyCounts) {
        self.accepted += other.accepted;
        self.rejected += other.rejected;
        self.retried += other.retried;
        self.unavailable += other.unavailable;
    }
}

impl Outcome {
    fn record(&mut self, job: &Job, result: &Result<Reply, Failure>) {
        let reply = match result {
            Ok(reply) => reply,
            Err(error) => return self.fail(error.to_string()),
        };
        match job.find_status(reply) {
            Ok(status) => {
                self.latencies.push(reply.latency.as_secs_f64());
                self.bytes += (reply.sent + reply.len) as u64;
                if matches!(status, Status::UpToDate) {
                    self.up_to_date += 1;
                }
                self.chunks += reply.chunks.as_ref().map_or(0, |chunks| chunks.count);
                self.early.record(reply.early);
            }
            Err(refusal) => self.fail(format!("refused by the server, {refusal}")),
        }
    }

    fn fail(&mut self, error: String) {
        self.failures += 1;
        self.first_error.get_or_insert(error);
    }

    fn add(&mut self, other: Outcome) {
        self.latencies.extend(other.latencies);
        self.bytes += other.bytes;
        self.failures += other.failures;
        self.up_to_date += other.up_to_date;
        self.chunks += other.chunks;
        self.early.add(&other.early);
        self.packets.add(other.packets);
        if self.first_error.is_none() {
            self.first_error = other.first_error;
        }
        if self.setup_error.is_none() {
            self.setup_error = other.setup_error;
        }
    }
}

enum Connector {
    Quic(ClientConfig),
    Tcp(Arc<rustls::ClientConfig>),
}

impl Connector {
    fn build(options: &Options) -> Result<Self, Failure> {
        let refused = Arc::new(RefusedValidity::default());
        Ok(if options.is_quic {
            Connector::Quic(build_client_quic_config(
                options.publisher_key,
                Arc::new(SystemClock),
                refused,
            )?)
        } else {
            Connector::Tcp(build_client_tls_config(
                options.publisher_key,
                Arc::new(SystemClock),
                refused,
            )?)
        })
    }

    /// Opens a link whose handshake time counts from `started`. A QUIC link that holds a session to resume with
    /// `--0rtt` returns before its handshake ends, so its first request goes in 0-RTT.
    fn connect(&self, options: &Options, started: Instant, deadline: Instant) -> Result<Box<dyn Link>, Failure> {
        let fresh;
        let connector = if options.resumes {
            self
        } else {
            fresh = Connector::build(options)?;
            &fresh
        };
        Ok(match connector {
            Connector::Quic(config) => Box::new(QuicLink::connect(options, config.clone(), started, deadline)?),
            Connector::Tcp(config) => Box::new(TcpLink::connect(options, config.clone(), started, deadline)?),
        })
    }
}

trait Link {
    fn exchange(&mut self, job: &Job, cached: Option<&[u8; 32]>, deadline: Instant) -> Result<Reply, Failure>;
    fn handshake(&self) -> Option<Duration>;
    fn rest(&mut self, pause: Duration);
    fn close(&mut self, deadline: Instant) -> Packets;
}

#[rustfmt::skip]
struct QuicLink {
    poll         : Poll,
    events       : Events,
    port         : UdpPort,
    endpoint     : Endpoint,
    handle       : ConnectionHandle,
    connection   : quinn_proto::Connection,
    recv_buffer  : Vec<u8>,
    send_buffer  : Vec<u8>,
    lost         : Option<String>,
    has_unread   : bool,
    started      : Instant,
    connected_at : Option<Instant>,
    is_fresh     : bool,
    sends_early  : bool,
    keeps_ticket : bool,
}

impl QuicLink {
    fn connect(options: &Options, config: ClientConfig, started: Instant, deadline: Instant) -> Result<Self, Failure> {
        let poll = Poll::new()?;
        let socket = UdpSocket::bind(SocketAddr::new(find_local_ip(options), 0))?;
        let port = UdpPort::new(socket, poll.registry(), PORT)?;
        let mut endpoint = Endpoint::new(Arc::new(EndpointConfig::default()), None, true, None);
        let (handle, connection) = endpoint.connect(Instant::now(), config, options.server, &options.server_name)?;
        let mut link = QuicLink {
            poll,
            events: Events::with_capacity(16),
            port,
            endpoint,
            handle,
            connection,
            recv_buffer: vec![0; UDP_RECV_BUFFER_BYTES],
            send_buffer: Vec::new(),
            lost: None,
            has_unread: false,
            started,
            connected_at: None,
            is_fresh: true,
            sends_early: options.sends_early,
            keeps_ticket: options.resumes,
        };
        if options.sends_early && link.connection.has_0rtt() {
            return Ok(link);
        }
        while link.connection.is_handshaking() {
            if let Some(reason) = link.lost.take() {
                return Err(reason.into());
            }
            if Instant::now() >= deadline {
                return Err("QUIC handshake timed out".into());
            }
            link.turn(deadline);
        }
        if let Some(reason) = link.lost.take() {
            return Err(reason.into());
        }
        Ok(link)
    }

    fn turn(&mut self, limit: Instant) {
        self.transmit();
        let wake = self.connection.poll_timeout().map_or(limit, |at| at.min(limit));
        let wait = if self.has_unread {
            Duration::ZERO
        } else {
            wake.saturating_duration_since(Instant::now())
        };
        let _ = self.poll.poll(&mut self.events, Some(wait));
        let now = Instant::now();
        let QuicLink {
            port,
            endpoint,
            connection,
            recv_buffer,
            ..
        } = self;
        let mut response = Vec::new();
        let outcome = port.receive_bounded(recv_buffer, RECV_BUDGET, |addr, dst_ip, ecn, datagram| {
            response.clear();
            if let Some(DatagramEvent::ConnectionEvent(_, event)) =
                endpoint.handle(now, addr, dst_ip, ecn, datagram, &mut response)
            {
                connection.handle_event(event);
            }
        });
        self.has_unread = outcome == UdpRecvOutcome::BudgetReached;
        if self.connection.poll_timeout().is_some_and(|at| at <= now) {
            self.connection.handle_timeout(now);
        }
        while let Some(event) = self.connection.poll_endpoint_events() {
            if let Some(event) = self.endpoint.handle_event(self.handle, event) {
                self.connection.handle_event(event);
            }
        }
        while let Some(event) = self.connection.poll() {
            match event {
                quinn_proto::Event::ConnectionLost { reason } => self.lost = Some(reason.to_string()),
                quinn_proto::Event::Connected => self.connected_at = Some(now),
                _ => {}
            }
        }
    }

    fn transmit(&mut self) {
        loop {
            self.port.flush_blocked();
            if self.port.has_blocked() {
                break;
            }
            self.send_buffer.clear();
            let max_datagrams = self.port.max_datagrams();
            let Some(transmit) = self
                .connection
                .poll_transmit(Instant::now(), max_datagrams, &mut self.send_buffer)
            else {
                break;
            };
            let bytes = self.send_buffer.get(..transmit.size).unwrap_or_default();
            if !self.port.send(transmit, bytes) {
                break;
            }
        }
        self.port.rearm(self.poll.registry(), PORT);
    }

    /// Opens the stream of a request. A call whose window passes `MAX_STREAM_CHUNK_BYTES` raises it before the request
    /// leaves, as `nak` does.
    fn open_stream(&mut self, job: &Job) -> Result<StreamId, Failure> {
        let id = self
            .connection
            .streams()
            .open(Dir::Bi)
            .ok_or("the server refused a new stream")?;
        if let Some(window) = job.find_call_window().filter(|&window| window > MAX_STREAM_CHUNK_BYTES) {
            let window = window.max(MIN_RAISED_STREAM_WINDOW);
            let _ = self.connection.recv_stream(id).set_window(VarInt::from_u32(window));
        }
        Ok(id)
    }

    fn read(&mut self, id: StreamId, job: &Job, reply: &mut Reply) -> Result<bool, Failure> {
        let mut recv = self.connection.recv_stream(id);
        let mut chunks = recv.read(true)?;
        let mut result = Ok(false);
        loop {
            match chunks.next(usize::MAX) {
                Ok(Some(chunk)) => reply.take(&chunk.bytes),
                Ok(None) => {
                    result = Ok(true);
                    break;
                }
                Err(ReadError::Blocked) => break,
                Err(error) => {
                    result = Err(error.into());
                    break;
                }
            }
        }
        let _ = chunks.finalize();
        reply.end_read();
        // `quinn-proto` rolls the window ahead of each read, so a call sets it to the bytes left before the next packet
        if let Some(window) = job.find_call_window() {
            let left = (window as usize).saturating_sub(reply.len) as u32;
            let _ = self.connection.recv_stream(id).set_window(VarInt::from_u32(left));
        }
        result
    }
}

impl Link for QuicLink {
    /// Sends the first request of a fresh link in 0-RTT while its handshake runs. A request the server refused in 0-RTT
    /// goes again in 1-RTT on a new stream once the handshake ends.
    fn exchange(&mut self, job: &Job, cached: Option<&[u8; 32]>, deadline: Instant) -> Result<Reply, Failure> {
        let tries_early = mem::take(&mut self.is_fresh) && self.sends_early;
        let mut is_early = tries_early && self.connection.is_handshaking();
        let mut early = match (tries_early, is_early) {
            (false, _) => Early::Unsent,
            (true, false) => Early::Unavailable,
            (true, true) => Early::Accepted,
        };
        let mut request = job.build_request(cached, is_early);
        let mut id = self.open_stream(job)?;
        let mut sent = 0;
        let mut sent_before = 0;
        let mut is_finished = false;
        let mut resends = false;
        let mut reply = Reply::new(job, cached);
        loop {
            if is_early && !self.connection.is_handshaking() && !self.connection.accepted_0rtt() {
                (is_early, resends, early) = (false, true, Early::Rejected);
            }
            if resends && !self.connection.is_handshaking() {
                resends = false;
                sent_before += sent;
                request = job.build_request(cached, false);
                id = self.open_stream(job)?;
                (sent, is_finished) = (0, false);
                reply = Reply::new(job, cached);
            }
            if !resends {
                if !is_finished {
                    let mut stream = self.connection.send_stream(id);
                    sent += stream.write(request.bytes.get(sent..).unwrap_or_default())?;
                    if sent == request.bytes.len() {
                        is_finished = stream.finish().is_ok();
                    }
                }
                let is_done = self.read(id, job, &mut reply)?;
                if reply.exceeds_call_window(job) {
                    return Err("a reply past --reply-bytes".into());
                }
                if is_done && is_early && job.is_retry_1rtt(&reply.bytes) {
                    (is_early, resends, early) = (false, true, Early::Retried);
                    continue;
                }
                if is_done {
                    reply.sent = sent_before + sent;
                    reply.early = early;
                    return Ok(reply);
                }
            }
            if let Some(reason) = self.lost.take() {
                return Err(reason.into());
            }
            if Instant::now() >= deadline {
                return Err("request timed out".into());
            }
            self.turn(deadline);
        }
    }

    fn handshake(&self) -> Option<Duration> {
        self.connected_at.map(|at| at.saturating_duration_since(self.started))
    }

    /// Keeps the connection served for `pause`, so its acknowledgements and timers run on time.
    fn rest(&mut self, pause: Duration) {
        let end = Instant::now() + pause;
        while Instant::now() < end {
            self.turn(end);
        }
    }

    /// A resumed link waits for `HANDSHAKE_DONE`, which the server sends with its session ticket, so the next link holds
    /// a session to resume.
    fn close(&mut self, deadline: Instant) -> Packets {
        while self.keeps_ticket
            && self.connection.stats().frame_rx.handshake_done == 0
            && self.lost.is_none()
            && Instant::now() < deadline
        {
            self.turn(deadline);
        }
        self.connection.close(Instant::now(), 0u32.into(), Bytes::new());
        self.transmit();
        let path = self.connection.stats().path;
        Packets {
            sent: path.sent_packets,
            lost: path.lost_packets,
            handshakes: Vec::new(),
        }
    }
}

#[rustfmt::skip]
struct TcpLink {
    socket    : TcpStream,
    mux       : TlsMux,
    scratch   : Vec<u8>,
    buffer    : Vec<u8>,
    events    : Vec<MuxEvent>,
    handshake : Duration,
}

impl TcpLink {
    fn connect(
        options: &Options,
        config: Arc<rustls::ClientConfig>,
        started: Instant,
        deadline: Instant,
    ) -> Result<Self, Failure> {
        let socket = Socket::new(Domain::for_address(options.server), Type::STREAM, None)?;
        if let Some(src) = options.src {
            socket.bind(&SocketAddr::new(src, 0).into())?;
        }
        // Set before the SYN so its window scale reaches it, as `nak` sizes it on Windows, while Linux autotunes it
        #[cfg(windows)]
        let _ = socket.set_recv_buffer_size(nak_abi::wire::CLIENT_MAX_STREAM_WINDOW as usize);
        socket.connect_timeout(&options.server.into(), find_remaining(deadline)?)?;
        let socket: TcpStream = socket.into();
        socket.set_nodelay(true)?;
        let name = ServerName::try_from(options.server_name.clone())?;
        let mut link = TcpLink {
            socket,
            mux: TlsMux::new(ClientConnection::new(config, name)?, Instant::now()),
            scratch: vec![0; TLS_MUX_SCRATCH_BYTES],
            buffer: vec![0; TCP_READ_BYTES],
            events: Vec::new(),
            handshake: Duration::ZERO,
        };
        while !link.mux.is_ready() {
            link.write_and_read(deadline)?;
        }
        // The read that made the link ready queued the client `Finished`, which the server waits for until its handshake
        // timeout while a long `--think-ms` holds the first request back
        link.mux.write_tls(&mut link.scratch, &mut link.socket)?;
        link.events.clear();
        link.handshake = started.elapsed();
        Ok(link)
    }

    fn write_and_read(&mut self, deadline: Instant) -> Result<(), Failure> {
        let remaining = find_remaining(deadline)?;
        self.socket.set_read_timeout(Some(remaining))?;
        self.socket.set_write_timeout(Some(remaining))?;
        self.mux.write_tls(&mut self.scratch, &mut self.socket)?;
        let n = self.socket.read(&mut self.buffer)?;
        if n == 0 {
            return Err("TCP connection closed".into());
        }
        let bytes = self.buffer.get(..n).unwrap_or_default();
        self.mux
            .feed_tls(bytes, Instant::now(), &mut self.events)
            .map_err(|error| format!("{error:?}"))?;
        Ok(())
    }
}

impl Link for TcpLink {
    fn exchange(&mut self, job: &Job, cached: Option<&[u8; 32]>, deadline: Instant) -> Result<Reply, Failure> {
        let request = job.build_request(cached, false);
        let (head, body) = request
            .bytes
            .split_at_checked(request.head_len)
            .ok_or("request shorter than its head")?;
        let id = self
            .mux
            .mux_mut()
            .open_stream(head.to_vec(), job.calculate_response_credit(), body.is_empty())
            .ok_or("the server refused a new stream")?;
        if !body.is_empty() {
            self.mux.mux_mut().send_data(id, Bytes::copy_from_slice(body), true);
        }
        let mut reply = Reply::new(job, cached);
        reply.sent = request.bytes.len();
        loop {
            self.write_and_read(deadline)?;
            for event in self.events.drain(..) {
                match event {
                    MuxEvent::Headers { stream_id, payload } | MuxEvent::Data { stream_id, payload }
                        if stream_id == id =>
                    {
                        reply.take(&payload);
                        if reply.exceeds_call_window(job) {
                            return Err("a reply past --reply-bytes".into());
                        }
                        let count = payload.len() as u32;
                        let window = job.calculate_read_window(reply.len);
                        self.mux
                            .mux_mut()
                            .handle_bytes_consumed(id, count, window, false, Instant::now());
                    }
                    MuxEvent::Fin { stream_id } if stream_id == id => {
                        reply.end_read();
                        return Ok(reply);
                    }
                    MuxEvent::Reset { stream_id, .. } if stream_id == id => return Err("stream reset".into()),
                    _ => {}
                }
            }
            reply.end_read();
        }
    }

    fn handshake(&self) -> Option<Duration> {
        Some(self.handshake)
    }

    fn rest(&mut self, pause: Duration) {
        thread::sleep(pause);
    }

    fn close(&mut self, _: Instant) -> Packets {
        self.mux.close();
        let _ = self.mux.write_tls(&mut self.scratch, &mut self.socket);
        Packets::default()
    }
}

fn parse_options(mut args: impl Iterator<Item = String>) -> Result<Option<Options>, Failure> {
    let mut server = None;
    let mut server_name = None;
    let mut publisher_key = None;
    let mut src = None;
    let mut is_quic = true;
    let mut conns = 1;
    let mut is_new_conn = false;
    let mut secs: f64 = 10.0;
    let mut warm = 1.0;
    let mut think_ms = 0.0;
    let mut timeout_secs = 10.0;
    let mut op = String::from("open");
    let mut route = String::from("/");
    let mut is_cached = false;
    let mut resumes = false;
    let mut sends_early = false;
    let mut slug = String::new();
    let mut path = String::new();
    let mut reply_bytes = None;
    let mut chunk_bytes = None;
    let mut body_bytes = 0;
    let mut body_hex = None;
    while let Some(flag) = args.next() {
        match flag.as_str() {
            "-h" | "--help" => return Ok(None),
            "--new-conn" => is_new_conn = true,
            "--cached" => is_cached = true,
            "--resume" => resumes = true,
            "--0rtt" => sends_early = true,
            _ => {
                let value = args.next().ok_or_else(|| format!("{flag} takes a value"))?;
                match flag.as_str() {
                    "--server" => server = Some(value.parse::<SocketAddr>()?),
                    "--server-name" => server_name = Some(value),
                    "--publisher-key" => {
                        let key = parse_hex(&value)?.try_into();
                        publisher_key = Some(key.map_err(|_| "--publisher-key takes 64 hex digits")?);
                    }
                    "--src" => src = Some(value.parse::<IpAddr>()?),
                    "--transport" => {
                        is_quic = match value.as_str() {
                            "quic" => true,
                            "tcp" => false,
                            other => return Err(format!("unknown transport {other}").into()),
                        }
                    }
                    "--conns" => conns = value.parse::<usize>()?.max(1),
                    "--secs" => secs = value.parse()?,
                    "--warm" => warm = value.parse()?,
                    "--think-ms" => think_ms = value.parse()?,
                    "--timeout" => timeout_secs = value.parse()?,
                    "--op" => op = value,
                    "--route" => route = value,
                    "--slug" => slug = value,
                    "--path" => path = value,
                    "--reply-bytes" => reply_bytes = Some(value.parse::<u32>()?),
                    "--chunk-bytes" => chunk_bytes = Some(value.parse::<u32>()?),
                    "--body-bytes" => body_bytes = value.parse()?,
                    "--body-hex" => body_hex = Some(parse_hex(&value)?),
                    other => return Err(format!("unknown flag {other}").into()),
                }
            }
        }
    }
    let server: SocketAddr = server.ok_or("--server is required")?;
    if !secs.is_finite() || secs <= 0.0 {
        return Err("--secs takes a number above 0".into());
    }
    if reply_bytes.is_some_and(|bytes| bytes > MAX_SQE_RECV_BYTES) {
        return Err(format!("--reply-bytes takes at most {MAX_SQE_RECV_BYTES}").into());
    }
    if chunk_bytes.is_some_and(|bytes| !(1..=MAX_STREAM_CHUNK_BYTES).contains(&bytes)) {
        return Err(format!("--chunk-bytes takes 1 to {MAX_STREAM_CHUNK_BYTES}").into());
    }
    let kind = match op.as_str() {
        "open" => JobKind::Open { route, is_cached },
        "query" => JobKind::Call {
            wire_op: WIRE_OP_QUERY,
            slug,
            path,
            reply_bytes: reply_bytes.take(),
        },
        "action" => JobKind::Call {
            wire_op: WIRE_OP_ACTION,
            slug,
            path,
            reply_bytes: reply_bytes.take(),
        },
        "stream" => JobKind::Stream {
            slug,
            path,
            chunk_bytes: chunk_bytes.take().unwrap_or(DEFAULT_CHUNK_BYTES),
        },
        other => return Err(format!("unknown op {other}").into()),
    };
    if reply_bytes.is_some() {
        return Err("--reply-bytes takes --op query or --op action".into());
    }
    if chunk_bytes.is_some() {
        return Err("--chunk-bytes takes --op stream".into());
    }
    let job = Job {
        kind,
        body: Bytes::from(body_hex.unwrap_or_else(|| vec![BODY_FILL; body_bytes])),
    };
    if sends_early {
        if !is_quic {
            return Err("--0rtt takes --transport quic".into());
        }
        if !is_new_conn {
            return Err("--0rtt takes --new-conn".into());
        }
        match job.kind {
            JobKind::Open { .. } => {}
            JobKind::Call {
                wire_op: WIRE_OP_QUERY, ..
            } if job.build_request(None, true).bytes.len() <= MAX_0RTT_REPLAY_BYTES => {}
            JobKind::Call {
                wire_op: WIRE_OP_QUERY, ..
            } => return Err(format!("a query in 0-RTT takes at most {MAX_0RTT_REPLAY_BYTES} bytes").into()),
            JobKind::Call { .. } | JobKind::Stream { .. } => {
                return Err("--0rtt takes --op open or --op query".into());
            }
        }
    }
    Ok(Some(Options {
        server,
        server_name: server_name.unwrap_or_else(|| server.ip().to_string()),
        publisher_key,
        src,
        is_quic,
        conns,
        is_new_conn,
        resumes: resumes || sends_early,
        sends_early,
        secs,
        warm,
        think: Duration::try_from_secs_f64(think_ms / 1e3)?,
        timeout: Duration::try_from_secs_f64(timeout_secs)?,
        job,
    }))
}

fn parse_hex(hex: &str) -> Result<Vec<u8>, Failure> {
    if !hex.len().is_multiple_of(2) {
        return Err(format!("{hex} has an odd count of hex digits").into());
    }
    (0..hex.len() / 2)
        .map(|index| {
            let digits = hex
                .get(index * 2..index * 2 + 2)
                .ok_or("a hex value takes ASCII digits")?;
            Ok(u8::from_str_radix(digits, 16)?)
        })
        .collect()
}

fn run(options: Options) -> Result<(), Failure> {
    raise_timer_resolution();
    let options = Arc::new(options);
    let barrier = Arc::new(Barrier::new(options.conns + 1));
    let window = Arc::new(Mutex::new(None::<Window>));
    let mut workers = Vec::with_capacity(options.conns);
    for index in 0..options.conns {
        let pace = Pace {
            think: options.think,
            offset: options.think.mul_f64(index as f64 / options.conns as f64),
        };
        let (options, barrier, window) = (options.clone(), barrier.clone(), window.clone());
        workers.push(thread::spawn(move || run_worker(&options, pace, &barrier, &window)));
    }
    barrier.wait();
    let start = Instant::now() + Duration::try_from_secs_f64(options.warm)?;
    let end = start + Duration::try_from_secs_f64(options.secs)?;
    *window.lock().unwrap_or_else(PoisonError::into_inner) = Some(Window { start, end });
    barrier.wait();
    let mut total = Outcome::default();
    for worker in workers {
        total.add(worker.join().map_err(|_| "a worker panicked")?);
    }
    println!("{}", format_summary(&options, &mut total));
    Ok(())
}

fn run_worker(options: &Options, pace: Pace, barrier: &Barrier, window: &Mutex<Option<Window>>) -> Outcome {
    let mut outcome = Outcome::default();
    let connector = Connector::build(options);
    let mut link = match &connector {
        Ok(connector) if !options.is_new_conn => connector
            .connect(options, Instant::now(), Instant::now() + options.timeout)
            .inspect_err(|error| outcome.setup_error = Some(error.to_string()))
            .ok(),
        _ => None,
    };
    barrier.wait();
    barrier.wait();
    let window = window.lock().unwrap_or_else(PoisonError::into_inner).unwrap_or(Window {
        start: Instant::now(),
        end: Instant::now(),
    });
    let connector = match connector {
        Ok(connector) => connector,
        Err(error) => {
            outcome.fail(error.to_string());
            return outcome;
        }
    };
    rest(&mut link, pace.offset);
    let mut cached = None;
    while Instant::now() < window.end {
        let started = Instant::now();
        let result = exchange(
            &mut link,
            &mut outcome.packets,
            &connector,
            options,
            cached.as_ref(),
            started + options.timeout,
        );
        if started >= window.start {
            outcome.record(&options.job, &result);
        }
        if options.job.keeps_all(cached.as_ref())
            && let Ok(reply) = &result
        {
            cached = find_image_sha256(&reply.bytes);
        }
        rest(
            &mut link,
            pace.think.min(window.end.saturating_duration_since(Instant::now())),
        );
    }
    if let Some(mut link) = link {
        outcome.packets.add(link.close(Instant::now() + options.timeout));
    }
    outcome
}

/// Sends one request on the open link, or on a new one when it is closed, and keeps the link open for the next request
/// unless `--new-conn` is given or the request failed. A new link counts toward the latency and the deadline of the
/// request it opens for, and its close does not.
fn exchange(
    link: &mut Option<Box<dyn Link>>,
    packets: &mut Packets,
    connector: &Connector,
    options: &Options,
    cached: Option<&[u8; 32]>,
    deadline: Instant,
) -> Result<Reply, Failure> {
    let started = Instant::now();
    let (mut current, is_new) = match link.take() {
        Some(current) => (current, false),
        None => (connector.connect(options, started, deadline)?, true),
    };
    let result = current.exchange(&options.job, cached, deadline);
    let latency = started.elapsed();
    if is_new && let Some(handshake) = current.handshake() {
        packets.handshakes.push(handshake.as_secs_f64());
    }
    if result.is_ok() && !options.is_new_conn {
        *link = Some(current);
    } else {
        packets.add(current.close(deadline));
    }
    result.map(|reply| Reply { latency, ..reply })
}

fn rest(link: &mut Option<Box<dyn Link>>, pause: Duration) {
    match link {
        Some(link) => link.rest(pause),
        None => thread::sleep(pause),
    }
}

fn find_remaining(deadline: Instant) -> Result<Duration, Failure> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err("request timed out".into());
    }
    Ok(remaining)
}

fn find_local_ip(options: &Options) -> IpAddr {
    match (options.src, options.server) {
        (Some(src), _) => src,
        (None, SocketAddr::V4(_)) => IpAddr::V4(Ipv4Addr::UNSPECIFIED),
        (None, SocketAddr::V6(_)) => IpAddr::V6(Ipv6Addr::UNSPECIFIED),
    }
}

fn read_flight1_header(reply: &[u8]) -> Option<Flight1ResponseHeader> {
    Some(Flight1ResponseHeader::from_le_bytes(
        reply.get(..FLIGHT1_PREFIX_BYTES)?.try_into().ok()?,
    ))
}

fn read_response_header(reply: &[u8]) -> Option<ResponseHeader> {
    Some(ResponseHeader::from_le_bytes(
        reply.get(..RESPONSE_PREFIX_BYTES)?.try_into().ok()?,
    ))
}

/// The end of the image, or of the catalog, that an open reply announces after its header and its slug.
fn find_image_end(header: &Flight1ResponseHeader) -> usize {
    FLIGHT1_PREFIX_BYTES + usize::from(header.slug_len) + header.nak_len as usize
}

/// Refuses a reply that ends before its announced length, which `nak` fails as truncated, or runs past it, which `nak`
/// fails as a protocol error.
fn check_reply_len(len: usize, announced: usize) -> Result<(), String> {
    if len == announced {
        Ok(())
    } else {
        Err(format!("a reply of {len} bytes where its headers announce {announced}"))
    }
}

fn find_image_sha256(reply: &[u8]) -> Option<[u8; 32]> {
    let header = read_flight1_header(reply)?;
    if header.status != FLIGHT1_NAK_FOLLOWS {
        return None;
    }
    let start = FLIGHT1_PREFIX_BYTES + usize::from(header.slug_len);
    let image = reply.get(start..find_image_end(&header))?;
    Some(Sha256::digest(image).into())
}

fn format_summary(options: &Options, total: &mut Outcome) -> String {
    total.latencies.sort_by(f64::total_cmp);
    let done = total.latencies.len();
    let pick = |quantile: f64| {
        let index = ((done as f64 * quantile) as usize).min(done.saturating_sub(1));
        total.latencies.get(index).copied().unwrap_or(0.0) * 1e3
    };
    let mut line = format!(
        "loadtest transport={} conns={} new_conn={} resume={} secs={} done={done} failures={} up_to_date={} \
         rps={:.1} mib_s={:.2} p50_ms={:.3} p95_ms={:.3} p99_ms={:.3} max_ms={:.3}",
        if options.is_quic { "quic" } else { "tcp" },
        options.conns,
        options.is_new_conn,
        options.resumes,
        options.secs,
        total.failures,
        total.up_to_date,
        done as f64 / options.secs,
        total.bytes as f64 / f64::from(1 << 20) / options.secs,
        pick(0.5),
        pick(0.95),
        pick(0.99),
        total.latencies.last().copied().unwrap_or(0.0) * 1e3,
    );
    if options.is_quic {
        line.push_str(&format!(
            " quic_sent={} quic_lost={}",
            total.packets.sent, total.packets.lost
        ));
    }
    if options.sends_early {
        let early = &total.early;
        line.push_str(&format!(
            " early_accepted={} early_rejected={} retry_1rtt={} early_unavailable={}",
            early.accepted, early.rejected, early.retried, early.unavailable
        ));
    }
    if matches!(options.job.kind, JobKind::Stream { .. }) {
        line.push_str(&format!(
            " chunks={} chunks_s={:.1}",
            total.chunks,
            total.chunks as f64 / options.secs
        ));
    }
    let handshakes = &mut total.packets.handshakes;
    handshakes.sort_by(f64::total_cmp);
    let pick_handshake = |quantile: f64| {
        let index = ((handshakes.len() as f64 * quantile) as usize).min(handshakes.len().saturating_sub(1));
        handshakes.get(index).copied().unwrap_or(0.0) * 1e3
    };
    line.push_str(&format!(
        " handshakes={} handshake_p50_ms={:.3} handshake_p95_ms={:.3}",
        handshakes.len(),
        pick_handshake(0.5),
        pick_handshake(0.95)
    ));
    if let Some(error) = &total.first_error {
        line.push_str(&format!(" first_error=\"{error}\""));
    }
    if let Some(error) = &total.setup_error {
        line.push_str(&format!(" setup_error=\"{error}\""));
    }
    line
}

#[cfg(windows)]
fn raise_timer_resolution() {
    #[link(name = "winmm")]
    unsafe extern "system" {
        fn timeBeginPeriod(period: u32) -> u32;
    }
    // The waits of a QUIC connection between two packets are shorter than the default 15.6 ms tick of Windows.
    unsafe {
        timeBeginPeriod(1);
    }
}

#[cfg(not(windows))]
fn raise_timer_resolution() {}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::net::Ipv4Addr;
    use std::path::PathBuf;
    use std::process;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use ed25519_dalek::{Signer, SigningKey};

    use nak_abi::nak_file::{
        MIN_FRAME_ARENA_BYTES, NAK_MAGIC, NakHeader, OS_PAGE_BYTES, SIG_DOMAIN, SIGNED_HEADER_BYTES,
        TLV_TAG_PREFETCH_ROUTE,
    };
    use nak_transport::Clock;
    use nakd::{
        BackendOptions, CONTENT_BYTES, KeyFiles, Reply as RouteReply, Router, ServeOptions, Server, ServerLimits, Site,
    };

    use super::*;

    const PUBLISHER_SEED: [u8; 32] = [0x15; 32];
    const NOP: [u8; 4] = [0x13, 0, 0, 0];
    const LARGE_REPLY_BYTES: usize = 16 << 20;
    const LARGE_REPLIES: usize = 4;
    const REQUEST_LIMIT: Duration = Duration::from_secs(20);
    const CALL_REPLY_BYTES: u32 = (1 << 20) + 5;
    const STATIC_STREAM_BYTES: usize = (3 << 19) + 123;
    const FEED_CHUNK_BYTES: usize = 48 << 10;
    const FEED_CHUNKS: usize = 8;
    const READ_CHUNK_BYTES: u32 = 1 << 10;
    const EARLY_BODY: &[u8] = b"early";
    const ROUTE_BODY: &[u8] = b"reply of the route";
    const REPLAY_CHUNK_BYTES: usize = 5;
    const PARSED_SERVER: &str = "127.0.0.1:9000";

    #[test]
    fn replies_past_one_receive_budget_arrive_over_quic() {
        let body = Bytes::from(vec![BODY_FILL; LARGE_REPLY_BYTES]);
        let router = Router::new().query("/large", move |_| Ok(RouteReply::bytes(body.clone())));
        let served = Served::start("budget", router, &[], None);
        let options = build_options(&served, true, build_query("/large", None));
        let connector = Connector::build(&options).unwrap();
        let mut link = connector
            .connect(&options, Instant::now(), Instant::now() + REQUEST_LIMIT)
            .unwrap();
        for _ in 0..LARGE_REPLIES {
            let reply = link
                .exchange(&options.job, None, Instant::now() + REQUEST_LIMIT)
                .unwrap();
            assert!(matches!(options.job.find_status(&reply), Ok(Status::Served)));
            assert_eq!(reply.len, RESPONSE_PREFIX_BYTES + LARGE_REPLY_BYTES);
        }
        link.close(Instant::now());
    }

    // Catches a resumed connection whose first request waits for the handshake, a request refused in 0-RTT that does not
    // go again in 1-RTT, a refusal counted as accepted early data, and a closed link that leaves the next one without a
    // session to resume
    #[test]
    fn early_requests_are_accepted_refused_and_retried_over_quic() {
        let build_router = |seen: Arc<AtomicUsize>| {
            Router::new()
                .query("/early", move |request| {
                    if request.is_0rtt() {
                        seen.fetch_add(1, Ordering::Relaxed);
                    }
                    Ok(RouteReply::bytes(Bytes::from_static(EARLY_BODY)))
                })
                .query("/retry", |request| {
                    Ok(if request.is_0rtt() {
                        RouteReply::retry_1rtt()
                    } else {
                        RouteReply::bytes(Bytes::from_static(EARLY_BODY))
                    })
                })
        };
        let seen = [Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0))];
        let first = Served::start("early-first", build_router(seen[0].clone()), &[], None);
        let second = Served::start("early-second", build_router(seen[1].clone()), &[], None);
        let build_early = |served: &Served, path: &str| Options {
            is_new_conn: true,
            resumes: true,
            sends_early: true,
            ..build_options(served, true, build_query(path, None))
        };
        let steps = [
            (&first, "/early", Early::Unavailable),
            (&first, "/early", Early::Accepted),
            (&first, "/retry", Early::Retried),
            (&second, "/early", Early::Rejected),
            (&second, "/early", Early::Accepted),
        ];
        let connector = Connector::build(&build_early(&first, "/early")).unwrap();
        let mut link = None;
        let mut outcome = Outcome::default();
        for (step, (served, path, wanted)) in steps.into_iter().enumerate() {
            let options = build_early(served, path);
            let deadline = Instant::now() + REQUEST_LIMIT;
            let result = exchange(&mut link, &mut outcome.packets, &connector, &options, None, deadline);
            let early = result.as_ref().map(|reply| reply.early).map_err(ToString::to_string);
            assert_eq!(early, Ok(wanted), "step {step}");
            outcome.record(&options.job, &result);
        }
        let counts = &outcome.early;
        assert_eq!((outcome.failures, outcome.latencies.len()), (0, steps.len()));
        assert_eq!(
            (counts.accepted, counts.rejected, counts.retried, counts.unavailable),
            (2, 1, 1, 1)
        );
        assert_eq!(seen.map(|seen| seen.load(Ordering::Relaxed)), [1, 1]);
    }

    // Catches a call that opens with the window of a file and so reads a reply past --reply-bytes whole, and a window
    // that ends before the whole reply, on either transport
    #[test]
    fn a_call_with_reply_bytes_reads_its_whole_reply_and_refuses_a_longer_one() {
        let body = Bytes::from(vec![BODY_FILL; CALL_REPLY_BYTES as usize]);
        let router = Router::new().query("/large", move |_| Ok(RouteReply::bytes(body.clone())));
        let served = Served::start("reply-bytes", router, &[], None);
        for is_quic in [true, false] {
            let whole = build_options(&served, is_quic, build_query("/large", Some(CALL_REPLY_BYTES)));
            let short = build_options(&served, is_quic, build_query("/large", Some(CALL_REPLY_BYTES - 1)));
            let connector = Connector::build(&whole).unwrap();
            let mut link = None;
            let mut packets = Packets::default();
            for _ in 0..2 {
                let deadline = Instant::now() + REQUEST_LIMIT;
                let reply = exchange(&mut link, &mut packets, &connector, &whole, None, deadline).unwrap();
                assert!(matches!(whole.job.find_status(&reply), Ok(Status::Served)));
                assert_eq!(
                    reply.len,
                    RESPONSE_PREFIX_BYTES + CALL_REPLY_BYTES as usize,
                    "quic {is_quic}"
                );
            }
            let deadline = Instant::now() + REQUEST_LIMIT;
            let refused = exchange(&mut link, &mut packets, &connector, &short, None, deadline);
            assert_eq!(
                refused.err().map(|error| error.to_string()).as_deref(),
                Some("a reply past --reply-bytes"),
                "quic {is_quic}"
            );
        }
    }

    // Catches a stream of a file or of an upstream that ends early or reads past its end, a stream sent as a query, which
    // the upstream refuses, and chunks that are not counted per read
    #[test]
    fn streams_of_a_static_file_and_of_an_upstream_read_to_their_ends() {
        let feed = Router::new().stream("/feed", CONTENT_BYTES, |_, writer| {
            for index in 0..FEED_CHUNKS {
                let _ = writer.try_send_chunk(vec![index as u8; FEED_CHUNK_BYTES]);
            }
            Ok(())
        });
        let backend = Server::start_backend(&BackendOptions::new("127.0.0.1:0"), feed).unwrap();
        let file: Vec<u8> = (0..STATIC_STREAM_BYTES).map(|at| (at * 7 + at / 251) as u8).collect();
        let files: [(&str, &[u8]); 1] = [("data/world.bin", &file)];
        let served = Served::start("stream", Router::new(), &files, Some(backend.port()));
        let rows = [
            ("/data/world.bin", STATIC_STREAM_BYTES),
            ("/feed", FEED_CHUNKS * FEED_CHUNK_BYTES),
        ];
        for is_quic in [true, false] {
            for (path, len) in rows {
                let kind = JobKind::Stream {
                    slug: String::new(),
                    path: path.to_owned(),
                    chunk_bytes: READ_CHUNK_BYTES,
                };
                let options = build_options(&served, is_quic, kind);
                let connector = Connector::build(&options).unwrap();
                let mut outcome = Outcome::default();
                let deadline = Instant::now() + REQUEST_LIMIT;
                let result = exchange(&mut None, &mut outcome.packets, &connector, &options, None, deadline);
                outcome.record(&options.job, &result);
                let reply = result.unwrap();
                assert_eq!(reply.len, RESPONSE_PREFIX_BYTES + len, "quic {is_quic} {path}");
                assert_eq!(outcome.failures, 0, "quic {is_quic} {path} {:?}", outcome.first_error);
                let reads = len.div_ceil(READ_CHUNK_BYTES as usize) as u64;
                assert!((reads..=len as u64).contains(&outcome.chunks), "quic {is_quic} {path}");
            }
        }
    }

    // Catches an image or a call that ends before the length its headers announce or runs past it counted as served, an
    // open that skips the reply of its route behind its image, and an up to date open with a route reply refused
    #[test]
    fn replies_shorter_or_longer_than_their_headers_announce_fail() {
        let build_router = || Router::new().query("/page", |_| Ok(RouteReply::bytes(Bytes::from_static(ROUTE_BODY))));
        let build_open = || JobKind::Open {
            route: "/page".to_owned(),
            is_cached: true,
        };
        let prefetching = build_image(&[&TLV_TAG_PREFETCH_ROUTE.to_le_bytes()[..], &0u32.to_le_bytes()].concat());
        let plain = Served::start("lengths-plain", build_router(), &[], None);
        let routed = Served::start("lengths-routed", build_router(), &[("index.nak", &prefetching)], None);
        for is_quic in [true, false] {
            for (served, has_route) in [(&plain, false), (&routed, true)] {
                let row = format!("quic {is_quic} route {has_route}");
                let options = build_options(served, is_quic, build_open());
                let connector = Connector::build(&options).unwrap();
                let (mut link, mut packets) = (None, Packets::default());
                let deadline = Instant::now() + REQUEST_LIMIT;
                let first = exchange(&mut link, &mut packets, &connector, &options, None, deadline).unwrap();
                let header = read_flight1_header(&first.bytes).unwrap();
                assert_eq!(header.flags & FLIGHT1_HAS_ROUTE_PAYLOAD != 0, has_route, "{row}");
                assert!(matches!(options.job.find_status(&first), Ok(Status::Served)), "{row}");
                let cached = find_image_sha256(&first.bytes).unwrap();
                let deadline = Instant::now() + REQUEST_LIMIT;
                let again = exchange(&mut link, &mut packets, &connector, &options, Some(&cached), deadline).unwrap();
                assert!(matches!(options.job.find_status(&again), Ok(Status::UpToDate)), "{row}");
                let full = &first.bytes;
                assert_eq!(replay(&options.job, full), Ok(()), "{row}");
                let image_end = find_image_end(&header);
                for cut in [image_end - 1, image_end, full.len() - 1]
                    .into_iter()
                    .filter(|&cut| cut < full.len())
                {
                    assert!(replay(&options.job, &full[..cut]).is_err(), "{row} cut {cut}");
                }
                assert!(replay(&options.job, &[&full[..], &[0]].concat()).is_err(), "{row}");
            }
            let options = build_options(&plain, is_quic, build_query("/page", None));
            let connector = Connector::build(&options).unwrap();
            let deadline = Instant::now() + REQUEST_LIMIT;
            let reply = exchange(&mut None, &mut Packets::default(), &connector, &options, None, deadline).unwrap();
            let full = [&reply.bytes[..], ROUTE_BODY].concat();
            assert_eq!(full.len(), reply.len);
            assert_eq!(replay(&options.job, &full), Ok(()), "quic {is_quic}");
            assert!(replay(&options.job, &full[..full.len() - 1]).is_err(), "quic {is_quic}");
            assert!(
                replay(&options.job, &[&full[..], &[0]].concat()).is_err(),
                "quic {is_quic}"
            );
        }
    }

    // Catches a TCP link that leaves the client `Finished` queued after its handshake, which the server waits for until
    // its handshake timeout, and on Windows a receive buffer below the largest stream window of `nak`
    #[test]
    fn a_tcp_link_finishes_its_handshake_before_its_first_request() {
        let served = Served::start("tcp-handshake", Router::new(), &[], None);
        let options = build_options(&served, false, build_query("/", None));
        let Ok(Connector::Tcp(config)) = Connector::build(&options) else {
            panic!("a TCP connector");
        };
        let deadline = Instant::now() + REQUEST_LIMIT;
        let link = TcpLink::connect(&options, config, Instant::now(), deadline).unwrap();
        assert!(
            !link.mux.has_unsent(),
            "the client Finished waits for the first request"
        );
        #[cfg(windows)]
        assert_eq!(
            socket2::SockRef::from(&link.socket).recv_buffer_size().unwrap(),
            nak_abi::wire::CLIENT_MAX_STREAM_WINDOW as usize
        );
    }

    // Catches a read of a stream past the largest chunk that `nak` reads, and a 0-RTT run over one reused connection,
    // which sends early data once
    #[test]
    fn chunk_bytes_past_one_read_of_nak_and_0rtt_on_a_reused_connection_are_usage_errors() {
        let parse = |flags: &[&str]| {
            let args = ["--server", PARSED_SERVER]
                .iter()
                .chain(flags)
                .map(|arg| arg.to_string());
            parse_options(args)
                .map(|options| options.is_some())
                .map_err(|error| error.to_string())
        };
        let largest = MAX_STREAM_CHUNK_BYTES.to_string();
        let past = (MAX_STREAM_CHUNK_BYTES + 1).to_string();
        assert_eq!(parse(&["--op", "stream", "--chunk-bytes", &largest]), Ok(true));
        assert_eq!(
            parse(&["--op", "stream", "--chunk-bytes", &past]),
            Err(format!("--chunk-bytes takes 1 to {MAX_STREAM_CHUNK_BYTES}"))
        );
        assert_eq!(parse(&["--0rtt", "--new-conn"]), Ok(true));
        assert_eq!(parse(&["--0rtt"]), Err("--0rtt takes --new-conn".to_owned()));
    }

    struct Served {
        server: Server,
        _folder: Folder,
    }

    impl Served {
        /// Serves `index.nak` and `files` from a fresh folder with `router`, and with `upstream` the paths of the app
        /// outside `/data`.
        fn start(name: &str, router: Router, files: &[(&str, &[u8])], upstream: Option<u16>) -> Self {
            let folder = Folder(std::env::temp_dir().join(format!("nakd-loadtest-{}-{name}", process::id())));
            let site_path = folder.0.join("site");
            fs::create_dir_all(&site_path).unwrap();
            let key_path = folder.0.join("publisher.key");
            fs::write(&key_path, PUBLISHER_SEED).unwrap();
            fs::write(site_path.join("index.nak"), build_image(&[])).unwrap();
            for (path, bytes) in files {
                let path = site_path.join(path);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, bytes).unwrap();
            }
            let (upstreams, statics) = match upstream {
                Some(port) => (vec![format!("127.0.0.1:{port}")], vec!["/data".to_owned()]),
                None => (Vec::new(), Vec::new()),
            };
            let options = ServeOptions {
                target: site_path,
                binds: vec![IpAddr::V4(Ipv4Addr::LOCALHOST)],
                port: Some(0),
                keys: KeyFiles::Publisher(key_path),
                limits: ServerLimits::default(),
                upstreams,
                statics,
                log_requests: false,
            };
            let site = Site::prepare(&options, SystemClock.unix_secs().unwrap()).unwrap();
            Served {
                server: Server::start(&site, router).unwrap(),
                _folder: folder,
            }
        }
    }

    struct Folder(PathBuf);

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn build_options(served: &Served, is_quic: bool, kind: JobKind) -> Options {
        Options {
            server: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), served.server.port()),
            server_name: Ipv4Addr::LOCALHOST.to_string(),
            publisher_key: None,
            src: None,
            is_quic,
            conns: 1,
            is_new_conn: false,
            resumes: false,
            sends_early: false,
            secs: 1.0,
            warm: 0.0,
            think: Duration::ZERO,
            timeout: REQUEST_LIMIT,
            job: Job {
                kind,
                body: Bytes::new(),
            },
        }
    }

    fn build_query(path: &str, reply_bytes: Option<u32>) -> JobKind {
        JobKind::Call {
            wire_op: WIRE_OP_QUERY,
            slug: String::new(),
            path: path.to_owned(),
            reply_bytes,
        }
    }

    /// Judges `bytes` of a reply that arrive in small chunks, so the head of a route reply spans several of them.
    fn replay(job: &Job, bytes: &[u8]) -> Result<(), String> {
        let mut reply = Reply::new(job, None);
        for chunk in bytes.chunks(REPLAY_CHUNK_BYTES) {
            reply.take(chunk);
        }
        job.find_status(&reply).map(|_| ())
    }

    fn build_image(tlv: &[u8]) -> Vec<u8> {
        let signing_key = SigningKey::from_bytes(&PUBLISHER_SEED);
        let mut header = NakHeader {
            magic: NAK_MAGIC,
            abi_version: ABI_VERSION,
            code_size: NOP.len() as u32,
            stack_size: OS_PAGE_BYTES,
            frame_arena_size: MIN_FRAME_ARENA_BYTES,
            pubkey: signing_key.verifying_key().to_bytes(),
            ..bytemuck::Zeroable::zeroed()
        };
        let signed_header = bytemuck::bytes_of(&header).get(..SIGNED_HEADER_BYTES).unwrap();
        let message = [&SIG_DOMAIN[..], signed_header, &Sha256::digest(NOP), tlv].concat();
        header.signature = signing_key.sign(&message).to_bytes();
        [bytemuck::bytes_of(&header), &NOP[..], tlv].concat()
    }
}
