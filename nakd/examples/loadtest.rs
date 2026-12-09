#![warn(clippy::indexing_slicing)]

//! Closed-loop load generator for `nakd`, in the model of `oha`. Each connection sends one request, waits for the whole
//! reply, rests for `--think-ms` and sends the next. `--new-conn` opens a fresh connection for every request, which
//! measures handshakes. A canary is a second run with `--conns 1` and a long `--think-ms`.

use std::error::Error;
use std::io::Read;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream};
use std::process::ExitCode;
use std::sync::{Arc, Barrier, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use bytes::Bytes;
use mio::net::UdpSocket;
use mio::{Events, Poll, Token};
use quinn_proto::{ClientConfig, ConnectionHandle, DatagramEvent, Dir, Endpoint, EndpointConfig, ReadError, StreamId};
use rustls::ClientConnection;
use rustls_pki_types::ServerName;
use sha2::{Digest, Sha256};
use socket2::{Domain, Socket, Type};

use nak_abi::ABI_VERSION;
use nak_abi::wire::{
    FLIGHT1_CATALOG_FOLLOWS, FLIGHT1_NAK_FOLLOWS, FLIGHT1_NAK_UP_TO_DATE, Flight1RequestHeader, Flight1ResponseHeader,
    MUX_FILE_INITIAL_CREDIT, NAK1_WIRE_VERSION, OUTCOME_OK, RequestHeader, ResponseHeader, WIRE_OP_ACTION,
    WIRE_OP_OPEN_APP, WIRE_OP_QUERY,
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
  --secs <s>                Length of the measured window, 10 by default
  --warm <s>                Seconds before the window, 1 by default
  --think-ms <ms>           Rest of a connection between two requests, 0 by default
  --timeout <s>             Limit of one request, 10 by default
  --op <open|query|action>  open by default
  --route <path>            Route of an open, / by default
  --cached                  Sends the SHA-256 of the image from the first open with every later open
  --slug <slug>             App of a query or an action
  --path <path>             Route of a query or an action
  --body-bytes <n>          Body of an action, 0 by default
  --body-hex <hex>          Body of an action, given in hex";
const USAGE_EXIT_CODE: u8 = 2;
const PORT: Token = Token(0);
const RECV_BUDGET: usize = 64;
const TCP_READ_BYTES: usize = 256 << 10;
const FLIGHT1_PREFIX_BYTES: usize = 8;
const RESPONSE_PREFIX_BYTES: usize = 12;
const BODY_FILL: u8 = 7;

type Failure = Box<dyn Error + Send + Sync>;

fn main() -> ExitCode {
    let options = match parse_options() {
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
    Open { route: String, is_cached: bool },
    Call { wire_op: u8, slug: String, path: String },
}

impl Job {
    fn build_head(&self, cached: Option<&[u8; 32]>) -> Vec<u8> {
        match &self.kind {
            JobKind::Open { route, .. } => {
                let header = Flight1RequestHeader {
                    wire_version: NAK1_WIRE_VERSION,
                    wire_op: WIRE_OP_OPEN_APP,
                    flags: 0,
                    path_len: route.len() as u16,
                    client_abi_version: ABI_VERSION,
                    cached_nak_sha256: cached.copied().unwrap_or([0; 32]),
                };
                [&header.to_le_bytes()[..], route.as_bytes()].concat()
            }
            JobKind::Call { wire_op, slug, path } => {
                let header = RequestHeader {
                    wire_version: NAK1_WIRE_VERSION,
                    wire_op: *wire_op,
                    slug_len: slug.len() as u16,
                    path_len: path.len() as u16,
                    body_len: self.body.len() as u32,
                    ..RequestHeader::default()
                };
                [&header.to_le_bytes()[..], slug.as_bytes(), path.as_bytes()].concat()
            }
        }
    }

    fn is_cached(&self) -> bool {
        matches!(self.kind, JobKind::Open { is_cached: true, .. })
    }

    fn find_status(&self, reply: &[u8]) -> Result<Status, String> {
        match self.kind {
            JobKind::Open { .. } => {
                let prefix = reply
                    .get(..FLIGHT1_PREFIX_BYTES)
                    .and_then(|bytes| bytes.try_into().ok());
                let header = Flight1ResponseHeader::from_le_bytes(prefix.ok_or("a reply shorter than its header")?);
                match header.status {
                    FLIGHT1_NAK_UP_TO_DATE => Ok(Status::UpToDate),
                    FLIGHT1_NAK_FOLLOWS | FLIGHT1_CATALOG_FOLLOWS => Ok(Status::Served),
                    status => Err(format!("open status {status}")),
                }
            }
            JobKind::Call { .. } => {
                let prefix = reply
                    .get(..RESPONSE_PREFIX_BYTES)
                    .and_then(|bytes| bytes.try_into().ok());
                let header = ResponseHeader::from_le_bytes(prefix.ok_or("a reply shorter than its header")?);
                if header.outcome == OUTCOME_OK {
                    Ok(Status::Served)
                } else {
                    Err(format!("outcome {} code {}", header.outcome, header.code))
                }
            }
        }
    }
}

enum Status {
    Served,
    UpToDate,
}

struct Reply {
    bytes: Vec<u8>,
    len: usize,
    keeps_all: bool,
}

impl Reply {
    fn new(keeps_all: bool) -> Self {
        Reply {
            bytes: Vec::new(),
            len: 0,
            keeps_all,
        }
    }

    fn take(&mut self, chunk: &[u8]) {
        self.len += chunk.len();
        let room = if self.keeps_all {
            chunk.len()
        } else {
            RESPONSE_PREFIX_BYTES.saturating_sub(self.bytes.len()).min(chunk.len())
        };
        self.bytes.extend_from_slice(chunk.get(..room).unwrap_or_default());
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

impl Outcome {
    fn record(&mut self, job: &Job, request_len: usize, result: &Result<Reply, Failure>, latency: Duration) {
        let reply = match result {
            Ok(reply) => reply,
            Err(error) => return self.fail(error.to_string()),
        };
        match job.find_status(&reply.bytes) {
            Ok(status) => {
                self.latencies.push(latency.as_secs_f64());
                self.bytes += (request_len + reply.len) as u64;
                if matches!(status, Status::UpToDate) {
                    self.up_to_date += 1;
                }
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

    fn connect(&self, options: &Options, deadline: Instant) -> Result<Box<dyn Link>, Failure> {
        let fresh;
        let connector = if options.resumes {
            self
        } else {
            fresh = Connector::build(options)?;
            &fresh
        };
        Ok(match connector {
            Connector::Quic(config) => Box::new(QuicLink::connect(options, config.clone(), deadline)?),
            Connector::Tcp(config) => Box::new(TcpLink::connect(options, config.clone(), deadline)?),
        })
    }
}

trait Link {
    fn exchange(
        &mut self,
        request: &[u8],
        head_len: usize,
        keeps_all: bool,
        deadline: Instant,
    ) -> Result<Reply, Failure>;
    fn rest(&mut self, pause: Duration);
    fn close(&mut self) -> Packets;
}

#[rustfmt::skip]
struct QuicLink {
    poll        : Poll,
    events      : Events,
    port        : UdpPort,
    endpoint    : Endpoint,
    handle      : ConnectionHandle,
    connection  : quinn_proto::Connection,
    recv_buffer : Vec<u8>,
    send_buffer : Vec<u8>,
    lost        : Option<String>,
    has_unread  : bool,
}

impl QuicLink {
    fn connect(options: &Options, config: ClientConfig, deadline: Instant) -> Result<Self, Failure> {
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
        };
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
            if let quinn_proto::Event::ConnectionLost { reason } = event {
                self.lost = Some(reason.to_string());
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

    fn read(&mut self, id: StreamId, reply: &mut Reply) -> Result<bool, Failure> {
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
        result
    }
}

impl Link for QuicLink {
    fn exchange(&mut self, request: &[u8], _: usize, keeps_all: bool, deadline: Instant) -> Result<Reply, Failure> {
        let id = self
            .connection
            .streams()
            .open(Dir::Bi)
            .ok_or("the server refused a new stream")?;
        let mut sent = 0;
        let mut is_finished = false;
        let mut reply = Reply::new(keeps_all);
        loop {
            if !is_finished {
                let mut stream = self.connection.send_stream(id);
                sent += stream.write(request.get(sent..).unwrap_or_default())?;
                if sent == request.len() {
                    is_finished = stream.finish().is_ok();
                }
            }
            if self.read(id, &mut reply)? {
                return Ok(reply);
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

    /// Keeps the connection served for `pause`, so its acknowledgements and timers run on time.
    fn rest(&mut self, pause: Duration) {
        let end = Instant::now() + pause;
        while Instant::now() < end {
            self.turn(end);
        }
    }

    fn close(&mut self) -> Packets {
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
    socket  : TcpStream,
    mux     : TlsMux,
    scratch : Vec<u8>,
    buffer  : Vec<u8>,
    events  : Vec<MuxEvent>,
}

impl TcpLink {
    fn connect(options: &Options, config: Arc<rustls::ClientConfig>, deadline: Instant) -> Result<Self, Failure> {
        let socket = Socket::new(Domain::for_address(options.server), Type::STREAM, None)?;
        if let Some(src) = options.src {
            socket.bind(&SocketAddr::new(src, 0).into())?;
        }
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
        };
        while !link.mux.is_ready() {
            link.write_and_read(deadline)?;
        }
        link.events.clear();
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
    fn exchange(
        &mut self,
        request: &[u8],
        head_len: usize,
        keeps_all: bool,
        deadline: Instant,
    ) -> Result<Reply, Failure> {
        let (head, body) = request
            .split_at_checked(head_len)
            .ok_or("request shorter than its head")?;
        let id = self
            .mux
            .mux_mut()
            .open_stream(head.to_vec(), MUX_FILE_INITIAL_CREDIT, body.is_empty())
            .ok_or("the server refused a new stream")?;
        if !body.is_empty() {
            self.mux.mux_mut().send_data(id, Bytes::copy_from_slice(body), true);
        }
        let mut reply = Reply::new(keeps_all);
        loop {
            self.write_and_read(deadline)?;
            for event in self.events.drain(..) {
                match event {
                    MuxEvent::Headers { stream_id, payload } | MuxEvent::Data { stream_id, payload }
                        if stream_id == id =>
                    {
                        reply.take(&payload);
                        let count = payload.len() as u32;
                        self.mux.mux_mut().handle_bytes_consumed(
                            id,
                            count,
                            MUX_FILE_INITIAL_CREDIT,
                            false,
                            Instant::now(),
                        );
                    }
                    MuxEvent::Fin { stream_id } if stream_id == id => return Ok(reply),
                    MuxEvent::Reset { stream_id, .. } if stream_id == id => return Err("stream reset".into()),
                    _ => {}
                }
            }
        }
    }

    fn rest(&mut self, pause: Duration) {
        thread::sleep(pause);
    }

    fn close(&mut self) -> Packets {
        self.mux.close();
        let _ = self.mux.write_tls(&mut self.scratch, &mut self.socket);
        Packets::default()
    }
}

fn parse_options() -> Result<Option<Options>, Failure> {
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
    let mut slug = String::new();
    let mut path = String::new();
    let mut body_bytes = 0;
    let mut body_hex = None;
    let mut args = std::env::args().skip(1);
    while let Some(flag) = args.next() {
        match flag.as_str() {
            "-h" | "--help" => return Ok(None),
            "--new-conn" => is_new_conn = true,
            "--cached" => is_cached = true,
            "--resume" => resumes = true,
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
    let kind = match op.as_str() {
        "open" => JobKind::Open { route, is_cached },
        "query" => JobKind::Call {
            wire_op: WIRE_OP_QUERY,
            slug,
            path,
        },
        "action" => JobKind::Call {
            wire_op: WIRE_OP_ACTION,
            slug,
            path,
        },
        other => return Err(format!("unknown op {other}").into()),
    };
    Ok(Some(Options {
        server,
        server_name: server_name.unwrap_or_else(|| server.ip().to_string()),
        publisher_key,
        src,
        is_quic,
        conns,
        is_new_conn,
        resumes,
        secs,
        warm,
        think: Duration::try_from_secs_f64(think_ms / 1e3)?,
        timeout: Duration::try_from_secs_f64(timeout_secs)?,
        job: Job {
            kind,
            body: Bytes::from(body_hex.unwrap_or_else(|| vec![BODY_FILL; body_bytes])),
        },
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
            .connect(options, Instant::now() + options.timeout)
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
        let keeps_all = options.job.is_cached() && cached.is_none();
        let head = options.job.build_head(cached.as_ref());
        let request = [&head[..], &options.job.body[..]].concat();
        let started = Instant::now();
        let result = exchange(
            &mut link,
            &mut outcome.packets,
            &connector,
            options,
            &request,
            head.len(),
            keeps_all,
            started + options.timeout,
        );
        if started >= window.start {
            outcome.record(&options.job, request.len(), &result, started.elapsed());
        }
        if keeps_all && let Ok(reply) = &result {
            cached = find_image_sha256(&reply.bytes);
        }
        rest(
            &mut link,
            pace.think.min(window.end.saturating_duration_since(Instant::now())),
        );
    }
    if let Some(mut link) = link {
        outcome.packets.add(link.close());
    }
    outcome
}

/// Sends one request on the open link, or on a new one when it is closed, and keeps the link open for the next request
/// unless `--new-conn` is given or the request failed. A new link counts toward the latency and the deadline of the
/// request it opens for.
fn exchange(
    link: &mut Option<Box<dyn Link>>,
    packets: &mut Packets,
    connector: &Connector,
    options: &Options,
    request: &[u8],
    head_len: usize,
    keeps_all: bool,
    deadline: Instant,
) -> Result<Reply, Failure> {
    let mut current = match link.take() {
        Some(current) => current,
        None => {
            let started = Instant::now();
            let current = connector.connect(options, deadline)?;
            packets.handshakes.push(started.elapsed().as_secs_f64());
            current
        }
    };
    let result = current.exchange(request, head_len, keeps_all, deadline);
    if result.is_ok() && !options.is_new_conn {
        *link = Some(current);
    } else {
        packets.add(current.close());
    }
    result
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

fn find_image_sha256(reply: &[u8]) -> Option<[u8; 32]> {
    let header = Flight1ResponseHeader::from_le_bytes(reply.get(..FLIGHT1_PREFIX_BYTES)?.try_into().ok()?);
    if header.status != FLIGHT1_NAK_FOLLOWS {
        return None;
    }
    let start = FLIGHT1_PREFIX_BYTES + usize::from(header.slug_len);
    let image = reply.get(start..start + header.nak_len as usize)?;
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

    use ed25519_dalek::{Signer, SigningKey};

    use nak_abi::nak_file::{
        MIN_FRAME_ARENA_BYTES, NAK_MAGIC, NakHeader, OS_PAGE_BYTES, SIG_DOMAIN, SIGNED_HEADER_BYTES,
    };
    use nak_transport::Clock;
    use nakd::{KeyFiles, Reply as RouteReply, Router, ServeOptions, Server, ServerLimits, Site};

    use super::*;

    const PUBLISHER_SEED: [u8; 32] = [0x15; 32];
    const NOP: [u8; 4] = [0x13, 0, 0, 0];
    const LARGE_REPLY_BYTES: usize = 16 << 20;
    const LARGE_REPLIES: usize = 4;
    const REQUEST_LIMIT: Duration = Duration::from_secs(20);

    #[test]
    fn replies_past_one_receive_budget_arrive_over_quic() {
        let folder = Folder(std::env::temp_dir().join(format!("nakd-loadtest-{}", process::id())));
        fs::create_dir_all(&folder.0).unwrap();
        let key_path = folder.0.join("publisher.key");
        fs::write(&key_path, PUBLISHER_SEED).unwrap();
        let site_path = folder.0.join("site");
        fs::create_dir_all(&site_path).unwrap();
        fs::write(site_path.join("index.nak"), build_image()).unwrap();
        let options = ServeOptions {
            target: site_path,
            binds: vec![IpAddr::V4(Ipv4Addr::LOCALHOST)],
            port: Some(0),
            keys: KeyFiles::Publisher(key_path),
            limits: ServerLimits::default(),
            upstreams: Vec::new(),
            statics: Vec::new(),
        };
        let unix_secs = SystemClock.unix_secs().unwrap();
        let site = Site::prepare(&options, unix_secs).unwrap();
        let body = Bytes::from(vec![BODY_FILL; LARGE_REPLY_BYTES]);
        let router = Router::new().query("/large", move |_| Ok(RouteReply::bytes(body.clone())));
        let server = Server::start(&site, router).unwrap();
        let options = Options {
            server: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), server.port()),
            server_name: Ipv4Addr::LOCALHOST.to_string(),
            publisher_key: None,
            src: None,
            is_quic: true,
            conns: 1,
            is_new_conn: false,
            resumes: false,
            secs: 1.0,
            warm: 0.0,
            think: Duration::ZERO,
            timeout: REQUEST_LIMIT,
            job: Job {
                kind: JobKind::Call {
                    wire_op: WIRE_OP_QUERY,
                    slug: String::new(),
                    path: "/large".to_owned(),
                },
                body: Bytes::new(),
            },
        };
        let connector = Connector::build(&options).unwrap();
        let mut link = connector.connect(&options, Instant::now() + REQUEST_LIMIT).unwrap();
        let head = options.job.build_head(None);
        for _ in 0..LARGE_REPLIES {
            let reply = link
                .exchange(&head, head.len(), false, Instant::now() + REQUEST_LIMIT)
                .unwrap();
            assert!(matches!(options.job.find_status(&reply.bytes), Ok(Status::Served)));
            assert_eq!(reply.len, RESPONSE_PREFIX_BYTES + LARGE_REPLY_BYTES);
        }
        link.close();
    }

    struct Folder(PathBuf);

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn build_image() -> Vec<u8> {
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
        let message = [&SIG_DOMAIN[..], signed_header, &Sha256::digest(NOP)].concat();
        header.signature = signing_key.sign(&message).to_bytes();
        [bytemuck::bytes_of(&header), &NOP[..]].concat()
    }
}
