use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use mio::{Poll, Token, Waker};
use rustls::ClientConnection;
use rustls_pki_types::ServerName;

use nak_transport::{Clock, SystemClock, build_client_tls_config};

use crate::core::{Completion, CompletionSender, Job, ServerConfigs, ServerCore, TcpId, TcpState};
use crate::limits::CounterSnapshot;
use crate::router::{Reply, Router, install_panic_hook};
use crate::startup::{KeyFiles, ServeOptions, ServerLimits, Site};
use crate::test_support::{PUBLISHER_KEY, TempDir, build_image, build_symbols, build_test_sizing};

pub use crate::core::check_request_head;
pub use crate::upstream::fuzz::play_upstream_response;

const CLIENT_PORT: u16 = 50_000;
const SERVER_NAME: &str = "127.0.0.1";
const MAX_HANDSHAKE_ROUNDS: usize = 20;
const MAX_PUMP_ROUNDS: usize = 64;
const PLAINTEXT_READ_SIZE: usize = 64 * 1024;
const LARGE_FILE_LEN: usize = 300_000;
const CLOSE_AFTER: Duration = Duration::from_secs(120);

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
        let index = build_image(&PUBLISHER_KEY, None);
        dir.write("index.nak", &index);
        dir.write("index.sym", &build_symbols(&index));
        dir.write("hello.nak", &build_image(&PUBLISHER_KEY, Some("hello")));
        dir.write("a.txt", b"static file");
        dir.write("secret.key", b"k");
        std::fs::create_dir_all(dir.path().join("hello")).unwrap();
        dir.write("hello/b.txt", &[7; LARGE_FILE_LEN]);
        let keys = TempDir::create("fuzz-keys");
        let options = ServeOptions {
            target: dir.path().to_owned(),
            binds: vec![IpAddr::V4(Ipv4Addr::LOCALHOST)],
            port: None,
            keys: KeyFiles::Publisher(keys.write("publisher.key", &PUBLISHER_KEY)),
            limits: ServerLimits::default(),
            upstreams: Vec::new(),
            statics: Vec::new(),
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
            .action("/pay/:id", |request| {
                Ok(Reply::bytes(request.body().clone()))
            });
        let configs = ServerConfigs::build(
            &self.site,
            &build_test_sizing(&self.site.limits),
            Arc::new(SystemClock),
            Arc::new(router),
        )
        .unwrap();
        let mut run = CoreRun::new(&self.site, configs);
        let remote = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), CLIENT_PORT);
        let id = run
            .core
            .accept_tcp(remote, run.now)
            .expect("a first connection");
        let config = build_client_tls_config(None, Arc::new(SystemClock)).unwrap();
        let name = ServerName::try_from(SERVER_NAME).unwrap();
        let mut tls = ClientConnection::new(config, name).unwrap();
        let mut is_closed = false;
        for _ in 0..MAX_HANDSHAKE_ROUNDS {
            if !tls.is_handshaking() {
                break;
            }
            is_closed |= run.pump(id, &mut tls);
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
            is_closed |= run.pump(id, &mut tls);
        }
        run.core.handle_tcp_eof(id, run.now);
        run.drain_jobs();
        run.now += CLOSE_AFTER;
        run.core.handle_timeout(run.now);
        run.drain_jobs();
        assert_eq!(
            run.core.poll_tcp_bytes(id, &mut Vec::new(), run.now),
            TcpState::Closed
        );
        assert_eq!(
            run.configs.shared.collect_counters(),
            CounterSnapshot::default()
        );
    }
}

impl Default for TcpCore {
    fn default() -> Self {
        Self::new()
    }
}

#[rustfmt::skip]
struct CoreRun {
    configs  : ServerConfigs,
    core     : ServerCore,
    now      : Instant,
    ready    : CompletionSender,
    ready_rx : Receiver<Completion>,
    _poll    : Poll,
}

impl CoreRun {
    fn new(site: &Site, configs: ServerConfigs) -> Self {
        let core = ServerCore::new(site.catalog.clone(), &configs, 0, true);
        let poll = Poll::new().unwrap();
        let waker = Arc::new(Waker::new(poll.registry(), Token(0)).unwrap());
        let (ready_tx, ready_rx) = mpsc::channel();
        Self {
            configs,
            core,
            now: Instant::now(),
            ready: CompletionSender::new(ready_tx, waker),
            ready_rx,
            _poll: poll,
        }
    }

    fn pump(&mut self, id: TcpId, tls: &mut ClientConnection) -> bool {
        for _ in 0..MAX_PUMP_ROUNDS {
            let mut to_server = Vec::new();
            while tls.wants_write() {
                tls.write_tls(&mut to_server).unwrap();
            }
            if !to_server.is_empty() {
                self.core.handle_tcp_bytes(id, &to_server, self.now);
            }
            let ran_before = self.drain_jobs();
            let mut to_client = Vec::new();
            let state = self.core.poll_tcp_bytes(id, &mut to_client, self.now);
            let ran_after = self.drain_jobs();
            let mut reader = &to_client[..];
            while !reader.is_empty() {
                if tls.read_tls(&mut reader).is_err() || tls.process_new_packets().is_err() {
                    return true;
                }
            }
            let mut plaintext = [0; PLAINTEXT_READ_SIZE];
            while tls.reader().read(&mut plaintext).is_ok_and(|len| len > 0) {}
            if state == TcpState::Closed {
                return true;
            }
            if to_server.is_empty() && to_client.is_empty() && !ran_before && !ran_after {
                return false;
            }
        }
        false
    }

    fn drain_jobs(&mut self) -> bool {
        let mut ran = false;
        loop {
            let completion = match self.core.poll_job() {
                Some(Job::Disk(request)) => Some(request.execute(&self.configs.static_dir)),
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
