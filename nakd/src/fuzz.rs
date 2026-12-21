#![expect(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::unwrap_used,
    reason = "a fuzz harness reports a finding by panicking"
)]

use std::io::{self, ErrorKind, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use mio::{Poll, Token, Waker};
use rustls::ClientConnection;
use rustls_pki_types::ServerName;

use nak_abi::wire::{CONTENT_BYTES, WIRE_OP_ACTION, WIRE_OP_QUERY, WIRE_OP_STREAM};
use nak_transport::{Clock, SystemClock, build_client_tls_config};

use crate::catalog::Catalog;
use crate::core::{Completion, CompletionSender, Job, LinkState, ServerConfigs, ServerCore};
use crate::limits::CounterSnapshot;
use crate::router::{Reply, Router, install_panic_hook};
use crate::startup::{BackendOptions, KeyFiles, ServeOptions, ServerLimits, Site};
use crate::static_files::StaticFiles;
use crate::test_support::{
    LoopSocket, PUBLISHER_KEY, SYMBOL_TABLE, TempDir, build_image, build_image_with_symbols, build_test_backend,
    build_test_sizing, flush_ready_links,
};
use crate::upstream::{ForwardedHead, encode_request};

pub use crate::core::check_request_head;
pub use crate::upstream::fuzz::play_upstream_response;

const CLIENT_PORT: u16 = 50_000;
const SERVER_NAME: &str = "127.0.0.1";
const MAX_HANDSHAKE_ROUNDS: usize = 20;
const MAX_PUMP_ROUNDS: usize = 64;
const PLAINTEXT_READ_BYTES: usize = 64 * 1024;
const LARGE_FILE_BYTES: usize = 300_000;
const CLOSE_AFTER: Duration = Duration::from_secs(120);
const GATEWAY_PATHS: [&str; 5] = ["/feed", "/pay/7", "/live", "/absent", "/feed?n=1"];
const GATEWAY_OPS: [u8; 3] = [WIRE_OP_QUERY, WIRE_OP_ACTION, WIRE_OP_STREAM];
const MAX_GATEWAY_BODY: usize = 200_000;

pub fn check_flags_and_paths(data: &[u8]) {
    let Some((&mode, rest)) = data.split_first() else {
        return;
    };
    let Ok(text) = std::str::from_utf8(rest) else {
        return;
    };
    match mode % 3 {
        0 => crate::upstream::fuzz::check_upstream_flag(text),
        1 => crate::static_files::fuzz::check_static_path(text),
        _ => crate::router::fuzz::check_route(text),
    }
}

pub struct TcpCore {
    site: Site,
    _dir: TempDir,
    _keys: TempDir,
}

impl TcpCore {
    pub fn new() -> Self {
        let dir = TempDir::create("fuzz-site");
        let index = build_image_with_symbols(&PUBLISHER_KEY, None, SYMBOL_TABLE);
        dir.write("index.nak", &index);
        dir.write("index.sym", SYMBOL_TABLE.as_bytes());
        dir.write("hello.nak", &build_image(&PUBLISHER_KEY, Some("hello")));
        dir.write("a.txt", b"static file");
        dir.write("secret.key", b"k");
        std::fs::create_dir_all(dir.path().join("hello")).unwrap();
        dir.write("hello/b.txt", &[7; LARGE_FILE_BYTES]);
        let keys = TempDir::create("fuzz-keys");
        let options = ServeOptions {
            target: dir.path().to_owned(),
            binds: vec![IpAddr::V4(Ipv4Addr::LOCALHOST)],
            port: None,
            keys: KeyFiles::Publisher(keys.write("publisher.key", &PUBLISHER_KEY)),
            limits: ServerLimits::default(),
            upstreams: Vec::new(),
            statics: Vec::new(),
            log_requests: false,
        };
        let site = Site::prepare(&options, SystemClock.unix_secs().unwrap()).unwrap();
        install_panic_hook();
        Self {
            site,
            _dir: dir,
            _keys: keys,
        }
    }

    pub fn play(&self, data: &[u8]) {
        let router = Router::new()
            .query("/feed", |_| Ok(Reply::text("feed")))
            .action("/pay/:id", |request| Ok(Reply::bytes(request.body().clone())));
        let configs = ServerConfigs::build(
            &self.site,
            &build_test_sizing(&self.site.limits),
            Arc::new(SystemClock),
            Arc::new(router),
        )
        .unwrap();
        let mut run = CoreRun::new(&self.site, configs);
        let remote = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), CLIENT_PORT);
        let accepted = run.core.accept_link(Some(remote), run.now).expect("a first connection");
        let mut socket = LoopSocket::new(accepted);
        let config = build_client_tls_config(None, Arc::new(SystemClock), Arc::default()).unwrap();
        let name = ServerName::try_from(SERVER_NAME).unwrap();
        let mut tls = ClientConnection::new(config, name).unwrap();
        let mut is_closed = false;
        for _ in 0..MAX_HANDSHAKE_ROUNDS {
            if !tls.is_handshaking() {
                break;
            }
            is_closed |= run.pump(&mut socket, &mut tls);
        }
        assert!(!tls.is_handshaking());
        let mut rest = data;
        while !is_closed && !rest.is_empty() {
            let op = rest[0];
            let len = rest
                .get(1..3)
                .map_or(0, |len| usize::from(u16::from_le_bytes([len[0], len[1]])));
            rest = rest.get(3..).unwrap_or(&[]);
            let (chunk, after) = rest.split_at(len.min(rest.len()));
            rest = after;
            match op % 4 {
                0 | 1 => tls.writer().write_all(chunk).unwrap(),
                2 => {
                    let secs = chunk.first().copied().unwrap_or(1);
                    run.now += Duration::from_secs(u64::from(secs));
                    run.core.handle_timeout(run.now);
                }
                _ => {}
            }
            is_closed |= run.pump(&mut socket, &mut tls);
        }
        socket.reset();
        socket.read(&mut run.core, run.now);
        run.drain_jobs();
        run.now += CLOSE_AFTER;
        run.core.handle_timeout(run.now);
        run.drain_jobs();
        assert_eq!(
            run.core.poll_link_bytes(socket.id(), &mut Vec::new(), run.now),
            LinkState::Closed
        );
        assert_eq!(run.configs.shared.collect_counters(), CounterSnapshot::default());
    }
}

impl Default for TcpCore {
    fn default() -> Self {
        Self::new()
    }
}

/// Plays the bytes of the `nakd --upstream` in front into the core of a `Router` served as a backend. An op adds
/// raw bytes or a forwarded request of a client address to the bytes the gateway sends, delivers a count of them to
/// the socket, moves the clock, gives the socket room to write, or closes the socket and opens the next. Each op ends
/// with a turn that reads and flushes the socket as `IoLoop` does. Every run ends with zero counters.
pub struct GatewayCore;

impl GatewayCore {
    pub fn new() -> Self {
        install_panic_hook();
        Self
    }

    pub fn play(&self, data: &[u8]) {
        let router = Router::new()
            .query("/feed", |_| Ok(Reply::text("feed")))
            .action("/pay/:id", |request| Ok(Reply::bytes(request.body().clone())))
            .stream("/live", CONTENT_BYTES, |_, writer| {
                let _ = writer.try_send_chunk(&b"open"[..]);
                Ok(())
            });
        let configs = build_test_backend(&BackendOptions::new("127.0.0.1:0"), None, router).configs;
        let mut run = CoreRun::from_configs(configs, Arc::default(), None);
        let mut socket = run.accept_gateway_socket();
        let mut sent = Vec::new();
        let mut rest = data;
        while !rest.is_empty() {
            let op = rest[0];
            let len = rest
                .get(1..3)
                .map_or(0, |len| usize::from(u16::from_le_bytes([len[0], len[1]])));
            rest = rest.get(3..).unwrap_or(&[]);
            let (chunk, after) = rest.split_at(len.min(rest.len()));
            rest = after;
            let mut room = 0;
            match op % 6 {
                0 => sent.extend_from_slice(chunk),
                1 => sent.extend(build_forwarded(chunk)),
                2 => {
                    let count = len.min(sent.len());
                    socket.deliver(&sent[..count]);
                    sent.drain(..count);
                }
                3 => {
                    let secs = chunk.first().copied().unwrap_or(1);
                    run.now += Duration::from_secs(u64::from(secs));
                    run.core.handle_timeout(run.now);
                }
                4 => {
                    room = len;
                    socket.wake_writable(&mut run.core);
                }
                _ => {
                    socket.reset();
                    socket.read(&mut run.core, run.now);
                    sent.clear();
                    socket = run.accept_gateway_socket();
                }
            }
            run.run_turn(&mut socket, room);
        }
        socket.reset();
        socket.read(&mut run.core, run.now);
        run.drain_jobs();
        run.now += CLOSE_AFTER;
        run.core.handle_timeout(run.now);
        run.drain_jobs();
        assert_eq!(
            run.core.poll_link_bytes(socket.id(), &mut Vec::new(), run.now),
            LinkState::Closed
        );
        assert_eq!(run.configs.shared.collect_counters(), CounterSnapshot::default());
    }
}

impl Default for GatewayCore {
    fn default() -> Self {
        Self::new()
    }
}

#[rustfmt::skip]
struct CoreRun {
    configs      : ServerConfigs,
    static_files : Option<Arc<StaticFiles>>,
    core         : ServerCore,
    now          : Instant,
    ready        : CompletionSender,
    ready_rx     : Receiver<Completion>,
    _poll        : Poll,
}

impl CoreRun {
    fn new(site: &Site, configs: ServerConfigs) -> Self {
        Self::from_configs(configs, site.catalog.clone(), Some(site.static_files.clone()))
    }

    fn from_configs(configs: ServerConfigs, catalog: Arc<Catalog>, static_files: Option<Arc<StaticFiles>>) -> Self {
        let core = ServerCore::new(catalog, &configs, 0, true);
        let poll = Poll::new().unwrap();
        let waker = Arc::new(Waker::new(poll.registry(), Token(0)).unwrap());
        let (ready_tx, ready_rx) = mpsc::channel();
        Self {
            configs,
            static_files,
            core,
            now: Instant::now(),
            ready: CompletionSender::new(ready_tx, waker),
            ready_rx,
            _poll: poll,
        }
    }

    fn accept_gateway_socket(&mut self) -> LoopSocket {
        LoopSocket::new(self.core.accept_link(None, self.now).expect("a socket of the gateway"))
    }

    /// Moves the bytes of the TLS client and of the core until both stop, with a writable socket in each flush.
    /// Returns whether the connection closed.
    fn pump(&mut self, socket: &mut LoopSocket, tls: &mut ClientConnection) -> bool {
        for _ in 0..MAX_PUMP_ROUNDS {
            if !socket.is_held() {
                return true;
            }
            let mut to_server = Vec::new();
            while tls.wants_write() {
                tls.write_tls(&mut to_server).unwrap();
            }
            socket.deliver(&to_server);
            socket.read(&mut self.core, self.now);
            let ran_before = self.drain_jobs();
            let mut to_client = Vec::new();
            self.core.enqueue_link(socket.id());
            self.flush_links(socket, &mut to_client);
            let ran_after = self.drain_jobs();
            let mut reader = &to_client[..];
            while !reader.is_empty() {
                if tls.read_tls(&mut reader).is_err() || tls.process_new_packets().is_err() {
                    return true;
                }
            }
            let mut plaintext = [0; PLAINTEXT_READ_BYTES];
            while tls.reader().read(&mut plaintext).is_ok_and(|len| len > 0) {}
            if !socket.is_held() {
                return true;
            }
            if to_server.is_empty() && to_client.is_empty() && !ran_before && !ran_after {
                return false;
            }
        }
        false
    }

    /// Runs one turn of the loop for the socket of the gateway. The read it waits for comes first, then the jobs, then
    /// a flush into a socket that takes `room` bytes.
    fn run_turn(&mut self, socket: &mut LoopSocket, room: usize) {
        socket.read(&mut self.core, self.now);
        self.drain_jobs();
        self.flush_links(socket, &mut CappedOutput { room });
    }

    /// Flushes the ready links as the loop does, writing the link of `socket` into `out`, and checks that the link
    /// keeps its peer or its place on the queue while the loop holds its socket.
    fn flush_links(&mut self, socket: &mut LoopSocket, out: &mut dyn Write) {
        let now = self.now;
        flush_ready_links(&mut self.core, |core, id| {
            if id == socket.id() && socket.is_held() {
                socket.flush(core, out, now);
            }
        });
        self.core.check_links(socket.is_held().then(|| socket.id()));
    }

    fn drain_jobs(&mut self) -> bool {
        let mut ran = false;
        loop {
            let completion = match self.core.poll_job() {
                Some(Job::Disk(request)) => {
                    Some(request.execute(self.static_files.as_ref().expect("a disk job without a folder")))
                }
                Some(Job::Router(job)) => job.start().map(|job| job.run(self.now, &self.ready)),
                None => match self.ready_rx.try_recv() {
                    Ok(completion) => Some(completion),
                    Err(_) => return ran,
                },
            };
            if let Some(completion) = completion {
                self.core.handle_completion(completion, self.now);
            }
            ran = true;
        }
    }
}

#[cfg(test)]
mod tests;

struct CappedOutput {
    room: usize,
}

impl Write for CappedOutput {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.room == 0 {
            return Err(ErrorKind::WouldBlock.into());
        }
        let len = bytes.len().min(self.room);
        self.room -= len;
        Ok(len)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn build_forwarded(chunk: &[u8]) -> Vec<u8> {
    let field = |index: usize| chunk.get(index).copied().unwrap_or(0);
    let wire_op = GATEWAY_OPS[usize::from(field(0)) % GATEWAY_OPS.len()];
    let body_len = (usize::from(field(4)) << 10 | usize::from(field(5))).min(MAX_GATEWAY_BODY);
    let head = encode_request(&ForwardedHead {
        wire_op,
        content_type: CONTENT_BYTES,
        path: GATEWAY_PATHS[usize::from(field(1)) % GATEWAY_PATHS.len()],
        meta: b"",
        body_len: body_len as u32,
        peer_ip: IpAddr::V4(Ipv4Addr::new(10, 0, field(2) % 4, 1)),
        is_early: field(3) % 2 == 1,
    });
    let body = (0..body_len).map(|index| index as u8);
    head.iter().copied().chain(body).collect()
}
