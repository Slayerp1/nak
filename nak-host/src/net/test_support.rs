use std::fs;
use std::net::{IpAddr, Ipv4Addr};
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use mio::{Poll, Token, Waker};
use sha2::{Digest, Sha256};

use nak_abi::delegation::DelegationSan;
use nak_abi::nak_file::NakHeader;
use nak_pack::{build_delegation, derive_pubkey, format_pubkey_hex};
use nak_transport::{Clock, SystemClock};
use nakd::{KeyFiles, ServeOptions, Server, ServerLimits, Site};

use super::job::JobKind;
use super::net_loop::Command;
use super::{
    CallRequest, LoadPayload, LoadResult, NetClient, RemoteAddress, Transports, WakeProxy, Worker,
};
use crate::data_dir::tests::TempDir;
use crate::pins::HostPin;

pub(crate) const LOAD_WAIT: Duration = Duration::from_secs(20);
pub(crate) const SECS_PER_DAY: u64 = 86_400;
const EXPIRED_SERVER_KEY: [u8; 32] = [0x5A; 32];

static NEXT_KEY_DIR: AtomicU32 = AtomicU32::new(0);

/// The commands a client sent, read by the row in the place of a network thread.
pub(crate) struct SentCommands {
    commands: Receiver<Command>,
    _poll: Poll,
}

impl SentCommands {
    /// The pin of the next command, which loads an image or a table of symbols as `is_symbols` asks.
    pub(crate) fn take_pin(&self, is_symbols: bool) -> Option<HostPin> {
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

    /// The tickets of the cancels the client sent since the last read.
    pub(crate) fn collect_cancels(&self) -> Vec<u64> {
        self.collect().cancels
    }

    /// The calls, the cancels and the dropped instances the client sent since the last read.
    pub(crate) fn collect(&self) -> SentRequests {
        let mut sent = SentRequests::default();
        for command in self.commands.try_iter() {
            match command {
                Command::Call {
                    ticket, request, ..
                } => sent.calls.push((ticket, *request)),
                Command::Cancel { ticket } => sent.cancels.push(ticket),
                Command::ReadStream { ticket, max_len } => {
                    sent.reads.push(SentRead { ticket, max_len });
                }
                Command::DropInstance { instance } => sent.drops.push(instance),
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
    pub(crate) calls    : Vec<(u64, CallRequest)>,
    pub(crate) pictures : Vec<(u64, CallRequest)>,
    pub(crate) cancels  : Vec<u64>,
    pub(crate) reads    : Vec<SentRead>,
    pub(crate) drops    : Vec<u64>,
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

    pub(crate) fn start_with_router(
        target: &Path,
        key: &[u8; 32],
        limits: ServerLimits,
        router: nakd::Router,
    ) -> Self {
        let keys = Self::create_key_dir();
        let key_path = keys.path.join("publisher.key");
        fs::write(&key_path, key).expect("write the publisher key");
        let now_secs = SystemClock.unix_secs().unwrap();
        let files = KeyFiles::Publisher(key_path);
        Self::launch(target, key, keys, files, now_secs, limits, router)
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

    fn create_key_dir() -> TempDir {
        let serial = NEXT_KEY_DIR.fetch_add(1, Ordering::Relaxed);
        TempDir::create(&format!("net-key-{serial}"))
    }

    fn launch(
        target: &Path,
        key: &[u8; 32],
        keys: TempDir,
        files: KeyFiles,
        now_secs: u64,
        limits: ServerLimits,
        router: nakd::Router,
    ) -> Self {
        let options = ServeOptions {
            target: target.to_owned(),
            binds: vec![IpAddr::V4(Ipv4Addr::LOCALHOST)],
            port: Some(0),
            keys: files,
            limits,
            upstreams: Vec::new(),
        };
        let site = Site::prepare(&options, now_secs).expect("nakd accepts the test folder");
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

pub(crate) fn connect_client(transports: Transports) -> (NetClient, Receiver<LoadResult>) {
    let (results, loads) = mpsc::channel();
    let net = NetClient::with_transports(results, WakeProxy::default(), transports);
    (net, loads)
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

pub(crate) fn wait_for_result(loads: &Receiver<LoadResult>) -> (u64, LoadPayload) {
    let result = loads
        .recv_timeout(LOAD_WAIT)
        .expect("the network thread reports");
    (result.ticket, result.payload)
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

pub(crate) fn build_pin(genesis: [u8; 32]) -> HostPin {
    HostPin {
        genesis,
        pinned_at: 0,
    }
}
