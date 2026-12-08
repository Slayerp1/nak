use std::collections::HashMap;
use std::fs;
use std::io::{self, ErrorKind, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use mio::{Poll, Token, Waker};
use sha2::{Digest, Sha256};
use socket2::SockRef;

use nak_abi::delegation::DelegationSan;
use nak_abi::nak_file::NakHeader;
use nak_pack::{PublisherKeyFile, build_delegation, derive_pubkey, format_pubkey_hex};
use nak_transport::{Clock, IDLE_TIMEOUT, SystemClock};
use nakd::{KeyFiles, ServeOptions, Server, ServerLimits, Site};

use super::job::JobKind;
use super::net_loop::Command;
use super::{CallRequest, NetClient, NetEvent, NetEventKind, RemoteAddress, RouteClaim, Transports, WakeProxy, Worker};
use crate::data_dir::tests::TempDir;
use crate::pins::{HostPin, PinExpectation};

pub(crate) const LOAD_WAIT: Duration = Duration::from_secs(20);
pub(crate) const SECS_PER_DAY: u64 = 86_400;
const EXPIRED_SERVER_KEY: [u8; 32] = [0x5A; 32];
const PROXY_ONE_WAY: Duration = Duration::from_millis(60);
const PROXY_READ_BYTES: usize = 64 * 1024;
const PROXY_SOCKET_BUFFER: usize = 8 << 20;
const PROXY_READ_TIMEOUT: Duration = Duration::from_secs(1);
const DYNAMIC_PORT_START: u16 = 49_152;
const SILENT_PORT_CANDIDATES: u16 = 64;
const RELAY_DATAGRAM_BYTES: usize = 65_536;

static NEXT_KEY_DIR: AtomicU32 = AtomicU32::new(0);
static NEXT_SILENT_PORT: AtomicU16 = AtomicU16::new(0);

/// The commands a client sent, read by the row in the place of a network thread.
pub(crate) struct SentCommands {
    commands: Receiver<Command>,
    _poll: Poll,
}

impl SentCommands {
    /// The pin of the next command, which loads an image or a table of symbols as `is_symbols` asks.
    pub(crate) fn take_pin(&self, is_symbols: bool) -> Option<PinExpectation> {
        let Ok(Command::Load { pin, kind, .. }) = self.commands.try_recv() else {
            panic!("the client sent a load");
        };
        let is_symbols_load = match kind {
            JobKind::Symbols { .. } => true,
            JobKind::Load => false,
            JobKind::Query(_) | JobKind::Action(_) | JobKind::Stream(_) | JobKind::Picture(_) => {
                panic!("the client sent a request of a guest where a load was due")
            }
        };
        assert_eq!(is_symbols_load, is_symbols);
        pin
    }

    pub(crate) fn take_cached_sha256(&self) -> Option<[u8; 32]> {
        let Ok(Command::Load { cached_image, .. }) = self.commands.try_recv() else {
            panic!("the client sent a load");
        };
        cached_image.map(|cached| cached.sha256)
    }

    /// Whether the client sent a command since the last read, which this read takes.
    pub(crate) fn has_command(&self) -> bool {
        self.commands.try_recv().is_ok()
    }

    /// The tickets of the cancels the client sent since the last read.
    pub(crate) fn collect_cancels(&self) -> Vec<u64> {
        self.collect().cancels
    }

    /// The calls, the claims, the cancels and the dropped instances the client sent since the last read.
    pub(crate) fn collect(&self) -> SentRequests {
        let mut sent = SentRequests::default();
        for command in self.commands.try_iter() {
            match command {
                Command::Call {
                    ticket, request, pin, ..
                } => {
                    sent.calls.push((ticket, *request));
                    sent.call_pins.push(pin);
                }
                Command::ClaimRoute { ticket, claim } => sent.claims.push((ticket, claim)),
                Command::Cancel { ticket } => sent.cancels.push(ticket),
                Command::ReadStream { ticket, max_len } => {
                    sent.reads.push(SentRead { ticket, max_len });
                }
                Command::CancelInstance { instance } => sent.drops.push(instance),
                Command::Load {
                    ticket,
                    kind: JobKind::Picture(picture),
                    ..
                } => sent.pictures.push((ticket, picture.call)),
                _ => {}
            }
        }
        sent
    }
}

#[rustfmt::skip]
#[derive(Default)]
pub(crate) struct SentRequests {
    pub(crate) calls     : Vec<(u64, CallRequest)>,
    pub(crate) call_pins : Vec<Option<PinExpectation>>,
    pub(crate) pictures  : Vec<(u64, CallRequest)>,
    pub(crate) claims    : Vec<(u64, RouteClaim)>,
    pub(crate) cancels   : Vec<u64>,
    pub(crate) reads     : Vec<SentRead>,
    pub(crate) drops     : Vec<u64>,
}

/// A read a client asked of the stream of `ticket`.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) struct SentRead {
    pub(crate) ticket: u64,
    pub(crate) max_len: u32,
}

pub(crate) struct LocalServer {
    server: Option<Server>,
    _keys: TempDir,
    publisher: [u8; 32],
}

impl LocalServer {
    pub(crate) fn start(target: &Path, key: &[u8; 32]) -> Self {
        Self::start_with_limits(target, key, ServerLimits::default())
    }

    pub(crate) fn start_with_limits(target: &Path, key: &[u8; 32], limits: ServerLimits) -> Self {
        Self::start_with_router(target, key, limits, nakd::Router::new())
    }

    pub(crate) fn start_with_router(target: &Path, key: &[u8; 32], limits: ServerLimits, router: nakd::Router) -> Self {
        Self::start_with_publisher(target, key, limits, router, Vec::new())
    }

    pub(crate) fn start_with_upstream(
        target: &Path,
        key: &[u8; 32],
        limits: ServerLimits,
        upstream: SocketAddr,
    ) -> Self {
        Self::start_with_publisher(target, key, limits, nakd::Router::new(), vec![upstream.to_string()])
    }

    /// A server of `nakd --key` with a rotated key file, whose links name the genesis key.
    pub(crate) fn start_rotated(target: &Path, key: &PublisherKeyFile) -> Self {
        let keys = Self::create_key_dir();
        let key_path = keys.path.join("publisher.key");
        fs::write(&key_path, [&key.seed[..], &key.chain].concat()).expect("write the key file");
        let unix_secs = SystemClock.unix_secs().unwrap();
        let files = KeyFiles::Publisher(key_path);
        let limits = ServerLimits::default();
        let router = nakd::Router::new();
        let mut server = Self::launch(target, &key.seed, keys, files, unix_secs, limits, router, Vec::new());
        server.publisher = key.identity.genesis;
        server
    }

    pub(crate) fn start_expired(target: &Path, key: &[u8; 32]) -> Self {
        let started = SystemClock.unix_secs().unwrap() - 2 * SECS_PER_DAY;
        let cert = build_delegation(
            key,
            1,
            started,
            started + SECS_PER_DAY,
            derive_pubkey(&EXPIRED_SERVER_KEY),
            &[DelegationSan::Ipv4([127, 0, 0, 1])],
        )
        .expect("a test delegation");
        let keys = Self::create_key_dir();
        let cert_path = keys.path.join("cert.der");
        let server_key = keys.path.join("server.key");
        fs::write(&cert_path, cert).expect("write the delegation");
        fs::write(&server_key, EXPIRED_SERVER_KEY).expect("write the server key");
        let files = KeyFiles::Delegation {
            cert: cert_path,
            server_key,
        };
        let limits = ServerLimits::default();
        Self::launch(
            target,
            key,
            keys,
            files,
            started,
            limits,
            nakd::Router::new(),
            Vec::new(),
        )
    }

    pub(crate) fn port(&self) -> u16 {
        self.server.as_ref().expect("the server runs").port()
    }

    pub(crate) fn format_link(&self, route: &str, key: Option<&[u8; 32]>) -> String {
        format_link_at(self.port(), route, key)
    }

    pub(crate) fn parse_link(&self, route: &str) -> RemoteAddress {
        RemoteAddress::parse(&self.format_link(route, Some(&self.publisher))).expect("a test link")
    }

    pub(crate) fn stop(&mut self) {
        self.server = None;
    }

    pub(super) fn parse_link_at(&self, port: u16, route: &str) -> RemoteAddress {
        RemoteAddress::parse(&format_link_at(port, route, Some(&self.publisher))).expect("a test link")
    }

    fn create_key_dir() -> TempDir {
        let serial = NEXT_KEY_DIR.fetch_add(1, Ordering::Relaxed);
        TempDir::create(&format!("net-key-{serial}"))
    }

    fn start_with_publisher(
        target: &Path,
        key: &[u8; 32],
        limits: ServerLimits,
        router: nakd::Router,
        upstreams: Vec<String>,
    ) -> Self {
        let keys = Self::create_key_dir();
        let key_path = keys.path.join("publisher.key");
        fs::write(&key_path, key).expect("write the publisher key");
        let unix_secs = SystemClock.unix_secs().unwrap();
        let files = KeyFiles::Publisher(key_path);
        Self::launch(target, key, keys, files, unix_secs, limits, router, upstreams)
    }

    fn launch(
        target: &Path,
        key: &[u8; 32],
        keys: TempDir,
        files: KeyFiles,
        unix_secs: u64,
        limits: ServerLimits,
        router: nakd::Router,
        upstreams: Vec<String>,
    ) -> Self {
        let options = ServeOptions {
            target: target.to_owned(),
            binds: vec![IpAddr::V4(Ipv4Addr::LOCALHOST)],
            port: Some(0),
            keys: files,
            limits,
            upstreams,
            statics: Vec::new(),
        };
        let site = Site::prepare(&options, unix_secs).expect("nakd accepts the test folder");
        let server = Server::start(&site, router).expect("nakd binds a loopback port");
        Self {
            server: Some(server),
            _keys: keys,
            publisher: derive_pubkey(key),
        }
    }
}

pub(crate) fn format_link_at(port: u16, route: &str, key: Option<&[u8; 32]>) -> String {
    let link = format!("nak://127.0.0.1:{port}{route}");
    match key {
        None => link,
        Some(key) => {
            let separator = if route.contains('?') { '&' } else { '?' };
            format!("{link}{separator}nak-key={}", format_pubkey_hex(key))
        }
    }
}

pub(crate) fn connect_client(transports: Transports) -> (NetClient, Receiver<NetEvent>) {
    let (results, loads) = mpsc::channel();
    let net = NetClient::with_transports(results, WakeProxy::default(), transports);
    (net, loads)
}

/// Sends the commands of `client` to a network thread that reaches the port of each address on 127.0.0.1, so the store
/// keeps the pins of a public name while its server runs on this computer.
pub(crate) fn redirect_to_loopback(client: &mut NetClient) {
    let loopback = NetClient::with_transports(client.results.clone(), Arc::clone(&client.wake), client.transports);
    let (commands, received) = mpsc::channel();
    let poll = Poll::new().unwrap();
    let waker = Arc::new(Waker::new(poll.registry(), Token(0)).unwrap());
    thread::spawn(move || {
        let _poll = poll;
        for command in received {
            match command {
                Command::Stop => return,
                command => loopback.send(point_at_loopback(command)),
            }
        }
    });
    client.worker = Arc::new(OnceLock::from(Some(Worker {
        commands,
        waker,
        thread: None,
    })));
}

pub(crate) fn create_folder(label: &str, files: &[(&str, &[u8])]) -> TempDir {
    let folder = TempDir::create(&format!("net-{label}"));
    for (name, bytes) in files {
        fs::write(folder.path.join(name), bytes).unwrap();
    }
    folder
}

pub(crate) fn build_idle_client() -> NetClient {
    let (results, _) = mpsc::channel();
    NetClient::idle(results, WakeProxy::default())
}

pub(crate) fn wait_for_event(loads: &Receiver<NetEvent>) -> (u64, NetEventKind) {
    let result = loads.recv_timeout(LOAD_WAIT).expect("the network thread reports");
    (result.ticket, result.kind)
}

pub(crate) fn build_recording_client() -> (NetClient, SentCommands) {
    let (results, _) = mpsc::channel();
    let (commands, received) = mpsc::channel();
    let poll = Poll::new().unwrap();
    let waker = Arc::new(Waker::new(poll.registry(), Token(0)).unwrap());
    let client = NetClient {
        results,
        wake: WakeProxy::default(),
        transports: Transports::BOTH,
        worker: Arc::new(OnceLock::from(Some(Worker {
            commands,
            waker,
            thread: None,
        }))),
        images: Arc::default(),
    };
    let sent = SentCommands {
        commands: received,
        _poll: poll,
    };
    (client, sent)
}

pub(crate) fn build_catalog_body(apps: &[(&str, &[u8])]) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(&(apps.len() as u32).to_le_bytes());
    body.extend_from_slice(&0u32.to_le_bytes());
    for (slug, image) in apps {
        let (header_bytes, rest) = image.split_at(size_of::<NakHeader>());
        let header: NakHeader = bytemuck::pod_read_unaligned(header_bytes);
        let sections = (header.code_size + header.rodata_size + header.data_size) as usize;
        let (payload, tlv) = rest.split_at(sections);
        body.extend_from_slice(&(slug.len() as u16).to_le_bytes());
        body.extend_from_slice(&0u16.to_le_bytes());
        body.extend_from_slice(&(tlv.len() as u32).to_le_bytes());
        body.extend_from_slice(header_bytes);
        body.extend_from_slice(&Sha256::digest(payload));
        body.extend_from_slice(slug.as_bytes());
        body.extend_from_slice(tlv);
    }
    body
}

pub(crate) fn build_pin(genesis: [u8; 32]) -> PinExpectation {
    PinExpectation {
        host: Some(build_host_pin(genesis)),
        position: None,
    }
}

pub(crate) fn build_host_pin(genesis: [u8; 32]) -> HostPin {
    HostPin { genesis, pinned_at: 0 }
}

pub(crate) fn bind_silent_port() -> (UdpSocket, TcpListener) {
    bind_port_pair(|port| TcpListener::bind(("127.0.0.1", port)))
}

// A bind to port 0 takes the next free UDP port, so a block that Windows reserves for TCP holds every pick in a row. Each
// call takes the next candidate, so a port that one test closes stays closed while the tests beside it bind theirs.
pub(crate) fn bind_port_pair<T>(bind_tcp: impl Fn(u16) -> io::Result<T>) -> (UdpSocket, T) {
    let stride = (u16::MAX - DYNAMIC_PORT_START) / SILENT_PORT_CANDIDATES;
    for _ in 0..SILENT_PORT_CANDIDATES {
        let index = NEXT_SILENT_PORT.fetch_add(1, Ordering::Relaxed) % SILENT_PORT_CANDIDATES;
        let port = DYNAMIC_PORT_START + index * stride;
        let Ok(udp) = UdpSocket::bind(("127.0.0.1", port)) else {
            continue;
        };
        if let Ok(tcp) = bind_tcp(port) {
            return (udp, tcp);
        }
    }
    panic!("a free port on both UDP and TCP");
}

pub(crate) fn pipe_tcp(client: TcpStream, server: TcpStream) {
    let copy = |mut from: TcpStream, mut to: TcpStream| {
        thread::spawn(move || {
            let _ = io::copy(&mut from, &mut to);
            let _ = to.shutdown(Shutdown::Write);
        });
    };
    if let (Ok(client_reader), Ok(server_reader)) = (client.try_clone(), server.try_clone()) {
        copy(client_reader, server);
        copy(server_reader, client);
    }
}

pub(crate) struct Relay {
    socket: Arc<UdpSocket>,
    target: Arc<Mutex<SocketAddr>>,
    is_stopped: Arc<AtomicBool>,
    threads: Vec<JoinHandle<()>>,
}

impl Relay {
    pub(crate) fn start(server_port: u16) -> Self {
        let (socket, listener) = bind_silent_port();
        let socket = Arc::new(socket);
        let target = Arc::new(Mutex::new(SocketAddr::from((Ipv4Addr::LOCALHOST, server_port))));
        let is_stopped = Arc::new(AtomicBool::new(false));
        let (relayed, shared_target, stopped) = (Arc::clone(&socket), Arc::clone(&target), Arc::clone(&is_stopped));
        let datagrams = thread::spawn(move || {
            let mut client = None;
            let mut datagram = vec![0; RELAY_DATAGRAM_BYTES];
            loop {
                let (len, from) = match relayed.recv_from(&mut datagram) {
                    Ok(received) => received,
                    Err(error) if error.kind() == ErrorKind::ConnectionReset => continue,
                    Err(_) => return,
                };
                if stopped.load(Ordering::Relaxed) {
                    return;
                }
                let to = match client {
                    Some(client) if client != from => client,
                    _ => {
                        client = Some(from);
                        *shared_target.lock().unwrap()
                    }
                };
                let _ = relayed.send_to(&datagram[..len], to);
            }
        });
        let (shared_target, stopped) = (Arc::clone(&target), Arc::clone(&is_stopped));
        let connections = thread::spawn(move || {
            for client in listener.incoming() {
                if stopped.load(Ordering::Relaxed) {
                    return;
                }
                let server = *shared_target.lock().unwrap();
                if let (Ok(client), Ok(server)) = (client, TcpStream::connect(server)) {
                    pipe_tcp(client, server);
                }
            }
        });
        Self {
            socket,
            target,
            is_stopped,
            threads: vec![datagrams, connections],
        }
    }

    pub(crate) fn port(&self) -> u16 {
        self.socket.local_addr().unwrap().port()
    }

    pub(crate) fn forward_to(&self, server_port: u16) {
        *self.target.lock().unwrap() = SocketAddr::from((Ipv4Addr::LOCALHOST, server_port));
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.is_stopped.store(true, Ordering::Relaxed);
        let front = (Ipv4Addr::LOCALHOST, self.port());
        let _ = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).and_then(|waker| waker.send_to(&[], front));
        let _ = TcpStream::connect(front);
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
    }
}

/// A path of 120 ms round trip between a client and a local server, on UDP and TCP at one port, without a cap of
/// bandwidth and without loss. A TCP connection also waits the round trip of its handshake, which the loopback connect
/// to the proxy skips.
pub(super) struct DelayProxy {
    port: u16,
    is_stopped: Arc<AtomicBool>,
    threads: Vec<JoinHandle<()>>,
}

impl DelayProxy {
    pub(super) fn start(server_port: u16) -> Self {
        let server = SocketAddr::from((Ipv4Addr::LOCALHOST, server_port));
        let (front, listener) = bind_silent_port();
        size_proxy_buffers(&front).unwrap();
        let port = listener.local_addr().unwrap().port();
        let is_stopped = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&is_stopped);
        let relay = thread::spawn(move || relay_datagrams(front, server, &stopped));
        let stopped = Arc::clone(&is_stopped);
        let accept = thread::spawn(move || {
            for client in listener.incoming() {
                let accepted_at = Instant::now();
                if stopped.load(Ordering::Relaxed) {
                    return;
                }
                let (Ok(client), Ok(upstream)) = (client, TcpStream::connect(server)) else {
                    continue;
                };
                let toward_server = accepted_at + 3 * PROXY_ONE_WAY;
                pump_bytes(&client, &upstream, toward_server, Arc::clone(&stopped));
                pump_bytes(&upstream, &client, accepted_at, Arc::clone(&stopped));
            }
        });
        Self {
            port,
            is_stopped,
            threads: vec![relay, accept],
        }
    }

    pub(super) fn port(&self) -> u16 {
        self.port
    }
}

impl Drop for DelayProxy {
    fn drop(&mut self) {
        self.is_stopped.store(true, Ordering::Relaxed);
        let front = (Ipv4Addr::LOCALHOST, self.port);
        let _ = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).and_then(|waker| waker.send_to(&[], front));
        let _ = TcpStream::connect(front);
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
    }
}

struct Delayed<T> {
    release_at: Instant,
    item: T,
}

struct Forward {
    upstream: Arc<UdpSocket>,
    bytes: Vec<u8>,
}

/// The socket toward the server of one client address, retired once the address stays silent for `IDLE_TIMEOUT`,
/// after which a QUIC connection of that address is closed anyway.
struct Upstream {
    socket: Arc<UdpSocket>,
    last_at: Instant,
}

struct Reply {
    client: SocketAddr,
    bytes: Vec<u8>,
}

fn size_proxy_buffers(socket: &UdpSocket) -> io::Result<()> {
    SockRef::from(socket).set_recv_buffer_size(PROXY_SOCKET_BUFFER)?;
    SockRef::from(socket).set_send_buffer_size(PROXY_SOCKET_BUFFER)
}

fn relay_datagrams(front: UdpSocket, server: SocketAddr, is_stopped: &Arc<AtomicBool>) {
    let front = Arc::new(front);
    let replies = Arc::clone(&front);
    let to_client = spawn_delay_line(move |reply: Reply| {
        let _ = replies.send_to(&reply.bytes, reply.client);
    });
    let to_server = spawn_delay_line(|forward: Forward| {
        let _ = forward.upstream.send(&forward.bytes);
    });
    let mut upstreams: HashMap<SocketAddr, Upstream> = HashMap::new();
    let mut datagram = vec![0; PROXY_READ_BYTES];
    loop {
        let (len, client) = match front.recv_from(&mut datagram) {
            Ok(received) => received,
            Err(error) if is_proxy_read_retry(error.kind()) => continue,
            Err(_) => return,
        };
        if is_stopped.load(Ordering::Relaxed) {
            return;
        }
        let now = Instant::now();
        upstreams.retain(|_, upstream| now - upstream.last_at < IDLE_TIMEOUT);
        let upstream = upstreams.entry(client).or_insert_with(|| Upstream {
            socket: open_upstream(server, client, to_client.clone(), Arc::clone(is_stopped)),
            last_at: now,
        });
        upstream.last_at = now;
        let forward = Forward {
            upstream: Arc::clone(&upstream.socket),
            bytes: datagram[..len].to_vec(),
        };
        let release_at = Instant::now() + PROXY_ONE_WAY;
        let _ = to_server.send(Delayed {
            release_at,
            item: forward,
        });
    }
}

fn open_upstream(
    server: SocketAddr,
    client: SocketAddr,
    to_client: Sender<Delayed<Reply>>,
    is_stopped: Arc<AtomicBool>,
) -> Arc<UdpSocket> {
    let upstream = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).expect("a UDP socket toward the server");
    size_proxy_buffers(&upstream).unwrap();
    let upstream = Arc::new(upstream);
    upstream.connect(server).unwrap();
    upstream.set_read_timeout(Some(PROXY_READ_TIMEOUT)).unwrap();
    let received = Arc::clone(&upstream);
    thread::spawn(move || {
        let mut datagram = vec![0; PROXY_READ_BYTES];
        while !is_stopped.load(Ordering::Relaxed) && Arc::strong_count(&received) > 1 {
            let len = match received.recv(&mut datagram) {
                Ok(len) => len,
                Err(error) if is_proxy_read_retry(error.kind()) => continue,
                Err(_) => return,
            };
            let reply = Reply {
                client,
                bytes: datagram[..len].to_vec(),
            };
            let release_at = Instant::now() + PROXY_ONE_WAY;
            if to_client
                .send(Delayed {
                    release_at,
                    item: reply,
                })
                .is_err()
            {
                return;
            }
        }
    });
    upstream
}

fn is_proxy_read_retry(kind: ErrorKind) -> bool {
    matches!(
        kind,
        ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::ConnectionReset | ErrorKind::Interrupted
    )
}

fn is_pump_retry(kind: ErrorKind) -> bool {
    matches!(
        kind,
        ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
    )
}

fn pump_bytes(from: &TcpStream, to: &TcpStream, earliest: Instant, is_stopped: Arc<AtomicBool>) {
    let (Ok(mut from), Ok(mut to)) = (from.try_clone(), to.try_clone()) else {
        return;
    };
    let _ = to.set_nodelay(true);
    let _ = from.set_read_timeout(Some(PROXY_READ_TIMEOUT));
    let line = spawn_delay_line(move |chunk: Vec<u8>| {
        let _ = if chunk.is_empty() {
            to.shutdown(Shutdown::Write)
        } else {
            to.write_all(&chunk)
        };
    });
    thread::spawn(move || {
        let mut buffer = vec![0; PROXY_READ_BYTES];
        loop {
            let len = match from.read(&mut buffer) {
                _ if is_stopped.load(Ordering::Relaxed) => 0,
                Ok(len) => len,
                Err(error) if is_pump_retry(error.kind()) => continue,
                Err(_) => 0,
            };
            let release_at = earliest.max(Instant::now() + PROXY_ONE_WAY);
            let item = buffer[..len].to_vec();
            if line.send(Delayed { release_at, item }).is_err() || len == 0 {
                return;
            }
        }
    });
}

fn point_at_loopback(command: Command) -> Command {
    let redirect = |remote: RemoteAddress| {
        RemoteAddress::parse(&format_link_at(remote.port(), remote.route(), remote.key())).expect("a loopback address")
    };
    match command {
        Command::Load {
            ticket,
            remote,
            pin,
            kind,
            cached_image,
        } => Command::Load {
            ticket,
            remote: redirect(remote),
            pin,
            kind,
            cached_image,
        },
        Command::Call {
            ticket,
            remote,
            pin,
            request,
        } => Command::Call {
            ticket,
            remote: redirect(remote),
            pin,
            request,
        },
        command => command,
    }
}

fn spawn_delay_line<T: Send + 'static>(mut deliver: impl FnMut(T) + Send + 'static) -> Sender<Delayed<T>> {
    let (sender, items) = mpsc::channel::<Delayed<T>>();
    thread::spawn(move || {
        for delayed in items {
            if let Some(wait) = delayed.release_at.checked_duration_since(Instant::now()) {
                thread::sleep(wait);
            }
            deliver(delayed.item);
        }
    });
    sender
}
