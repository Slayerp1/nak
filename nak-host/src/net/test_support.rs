use std::fs;
use std::net::{IpAddr, Ipv4Addr};
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

use nak_pack::{derive_pubkey, format_pubkey_hex};
use nak_transport::{Clock, SystemClock};
use nakd::{KeyFiles, ServeOptions, Server, ServerLimits, Site};

use super::{LoadPayload, LoadResult, NetClient, RemoteAddress, Transports, WakeProxy};
use crate::data_dir::tests::TempDir;

pub(crate) const LOAD_WAIT: Duration = Duration::from_secs(20);

static NEXT_KEY_DIR: AtomicU32 = AtomicU32::new(0);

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
        Self::launch(target, key, SystemClock.unix_secs().unwrap(), limits)
    }

    pub(crate) fn start_at(target: &Path, key: &[u8; 32], now_secs: u64) -> Self {
        Self::launch(target, key, now_secs, ServerLimits::default())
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

    fn launch(target: &Path, key: &[u8; 32], now_secs: u64, limits: ServerLimits) -> Self {
        let serial = NEXT_KEY_DIR.fetch_add(1, Ordering::Relaxed);
        let keys = TempDir::create(&format!("net-key-{serial}"));
        let key_path = keys.path.join("publisher.key");
        fs::write(&key_path, key).expect("write the publisher key");
        let options = ServeOptions {
            target: target.to_owned(),
            binds: vec![IpAddr::V4(Ipv4Addr::LOCALHOST)],
            port: Some(0),
            keys: KeyFiles::Publisher(key_path),
            limits,
            upstreams: Vec::new(),
        };
        let site = Site::prepare(&options, now_secs).expect("nakd accepts the test folder");
        let server = Server::start(&site, nakd::Router::new()).expect("nakd binds a loopback port");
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
