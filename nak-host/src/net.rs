//! Background `nak/1` client running on a single `mio` thread over QUIC with TCP fallback, spawned on first remote load.
//! Delivers `NetEvent` items over an `mpsc` channel and wakes the `winit` event loop through `WakeProxy`.
#![forbid(unsafe_code)]
#![warn(clippy::indexing_slicing)]

use std::fmt;
use std::sync::mpsc::{self, SendError, Sender};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use bytes::Bytes;
use mio::Waker;
use winit::event_loop::EventLoopProxy;

use crate::crash_report::ignore_poison;
use crate::local_files::LocalFiles;
use crate::pins::{HostPin, PinExpectation, PinStoreError};
use crate::sandbox::NakVerifyError;
use image_cache::ImageCache;
use job::{JobKind, PictureFetch};
use nak_abi::queue::CQE_OUTCOME_TRANSPORT_ERROR;
use nak_abi::rotation::{PublisherIdentity, read_chain_key, validate_chain_signer};
use nak_abi::wire::{
    NAK1_WIRE_VERSION, TRANSPORT_ERR_BUSY, TRANSPORT_ERR_CONNECT_FAILED, TRANSPORT_ERR_INTEGRITY,
    TRANSPORT_ERR_NOT_FOUND, TRANSPORT_ERR_OVERSIZED, TRANSPORT_ERR_PROTOCOL_ERROR, TRANSPORT_ERR_RESET_OR_TRUNCATED,
    TRANSPORT_ERR_TIMEOUT, wire_version_from_reset,
};
use nak_pack::asset_index::AssetIndexError;
#[cfg(test)]
use nak_transport::Clock;
use nak_transport::ValidityRefusal;
use net_loop::Command;
#[cfg(not(test))]
use net_loop::NetLoop;

#[cfg(any(test, fuzzing))]
pub(crate) use address::fuzz as address_fuzz;
pub use address::{
    AppAddressEnds, Host, RemoteAddress, format_host_with_port, is_globally_reachable, is_nak_address,
    is_public_server_name, parse_authority,
};
#[cfg(test)]
pub(crate) use connection::MemorySocket;
#[cfg(any(test, fuzzing))]
pub(crate) use http::fuzz as http_fuzz;
pub use http::{HttpError, HttpsUrl, ResponseHead, ResponseLimits, ResponseReader};
#[cfg(test)]
pub(crate) use image_cache::MAX_IMAGES;
#[cfg(test)]
pub(crate) use job::PICTURE_BYTES_BUDGET;
#[cfg(any(test, fuzzing))]
pub(crate) use job::fuzz as job_fuzz;
#[cfg(test)]
pub(crate) use net_loop::{NetLoop, PictureProbe};
pub(crate) use utf8::{MAX_UTF8_BYTES, find_whole_len};

mod address;
mod catalog;
mod connection;
mod http;
mod image_cache;
mod job;
#[cfg(test)]
mod measure;
mod net_loop;
#[cfg(test)]
pub(crate) mod test_support;
#[cfg(test)]
mod tests;
mod utf8;

/// The queries of the asset index of an app in a row that end with a transient transport error before its View fails.
pub const MAX_INDEX_ATTEMPTS: usize = 5;
/// The timeout of a call whose `Sqe` gives none, and of the query of a route before a guest claims it.
pub const DEFAULT_CALL_TIMEOUT_MS: u32 = 15_000;

pub type WakeProxy = Arc<Mutex<Option<EventLoopProxy<()>>>>;

#[derive(Copy, Clone, Debug)]
pub struct LoadTimings {
    pub connect_us: f64,
    pub first_byte_us: f64,
    pub total_us: f64,
}

#[rustfmt::skip]
#[derive(Clone, Debug)]
pub struct RemoteLoad {
    pub slug      : String,
    pub tx_bytes  : usize,
    pub rx_bytes  : usize,
    pub timings   : LoadTimings,
    /// Connection round-trip time in microseconds, or `0` when unknown.
    pub rtt_us    : u64,
    /// True when the server answered `NakUpToDate` and the image came from the client cache.
    pub is_cached : bool,
}

/// Validated `QUERY`, `ACTION`, or `STREAM` request with Host-owned payload slices and `Sqe` limits.
#[rustfmt::skip]
#[derive(Clone, Debug)]
pub struct CallRequest {
    pub wire_op         : u8,
    /// Validated `SQE_*` bitmask.
    pub flags           : u16,
    /// Monotonic guest instance id matched by `NetClient::cancel_instance`.
    pub instance        : u64,
    pub slug            : String,
    /// Request path and query with any `#fragment` stripped.
    pub path            : Bytes,
    pub meta            : Vec<u8>,
    pub body            : Bytes,
    pub content_type    : u16,
    pub recv_len        : u32,
    /// Request timeout from `Sqe::timeout_ms`, which enables connection keep-alive pings above 30 s.
    pub timeout         : Duration,
    /// Submission deadline, including time spent waiting in the per-View byte-budget FIFO.
    pub deadline        : Instant,
    /// Whether the reader hashes the bytes of the answer into `CallResult::sha256` as they arrive, for an app whose image
    /// signs an asset index. A stream gives the hash of all its bytes with its last result.
    pub takes_digest    : bool,
    /// Whether each byte of the answer moves the deadline `timeout` past it, so a large answer on a slow link arrives.
    pub renews_deadline : bool,
}

/// The limits of the guest op that claims the reply of a route, given to the query of that route on the network thread.
#[rustfmt::skip]
#[derive(Copy, Clone, Debug)]
pub struct RouteClaim {
    pub instance : u64,
    pub flags    : u16,
    pub recv_len : u32,
    pub timeout  : Duration,
    pub deadline : Instant,
}

/// Network outcome, `Cqe` metadata, and response payload for a completed `CallRequest`.
#[rustfmt::skip]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CallResult {
    /// Completion outcome (`CQE_OUTCOME_*`).
    pub outcome       : u8,
    pub code          : u32,
    pub content_type  : u16,
    pub body_len_hint : u32,
    /// Bitmask of `CQE_*` flags computed on the network thread.
    pub flags         : u16,
    pub body          : Vec<u8>,
    /// Connection round-trip time in microseconds, or `0` without a connection.
    pub rtt_us        : u64,
    /// The SHA-256 of the body, or of every chunk of a stream on its last result, when the request takes a digest.
    pub sha256        : Option<[u8; 32]>,
}

impl CallResult {
    pub fn fail(code: u32) -> Self {
        Self {
            outcome: CQE_OUTCOME_TRANSPORT_ERROR,
            code,
            body_len_hint: u32::MAX,
            ..Self::default()
        }
    }
}

#[rustfmt::skip]
#[derive(Debug)]
pub struct FetchedApp {
    pub body              : Vec<u8>,
    pub publisher         : PublisherIdentity,
    /// True when the request was sent in 0-RTT early data and accepted by the server.
    pub sent_early        : bool,
    /// True when the reply of the route of the app follows the image on its stream, as a result of a call for the ticket
    /// of the load.
    pub has_route_payload : bool,
    pub was_tcp           : bool,
    pub load              : RemoteLoad,
}

#[derive(Debug)]
pub struct FetchedCatalog {
    pub apps: Vec<CatalogLink>,
    pub hidden_apps: u32,
    pub publisher: PublisherChain,
}

/// The publisher of a leaf or an app with the keys between its genesis key and its signing key, which the check of a
/// key position past the first handover reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PublisherChain {
    pub id: PublisherIdentity,
    intermediate: Vec<[u8; 32]>,
}

impl PublisherChain {
    /// `key_chain` was verified when its carrier was parsed, and a chain that does not end at `active` reads as none.
    pub fn from_chain(active: [u8; 32], key_chain: Option<&[u8]>) -> Self {
        let Some((chain, (genesis, chain_len))) =
            key_chain.and_then(|chain| Some((chain, validate_chain_signer(chain, &active).ok()?)))
        else {
            return Self {
                id: PublisherIdentity::unrotated(active),
                intermediate: Vec::new(),
            };
        };
        let intermediate = (1..usize::from(chain_len))
            .filter_map(|index| read_chain_key(chain, index))
            .collect();
        Self {
            id: PublisherIdentity {
                genesis,
                active,
                chain_len,
            },
            intermediate,
        }
    }

    pub fn key_at(&self, index: usize) -> Option<[u8; 32]> {
        match index {
            0 => Some(self.id.genesis),
            _ if index == usize::from(self.id.chain_len) => Some(self.id.active),
            _ => self.intermediate.get(index - 1).copied(),
        }
    }
}

#[rustfmt::skip]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CatalogLink {
    /// App slug, or percent-encoded file name of a document.
    pub path        : String,
    /// App title (or slug if unset), or a document's first heading (or file stem).
    pub title       : String,
    /// App description, or a document's decoded file name.
    pub description : String,
    pub size        : u32,
    /// Lowercase title, slug or decoded file name, and description joined by newlines for catalog filtering.
    pub search_key  : String,
}

impl CatalogLink {
    pub fn new(path: String, title: String, description: String, size: u32) -> Self {
        let search_key = [&title, &path, &description].map(|text| text.to_lowercase()).join("\n");
        Self {
            path,
            title,
            description,
            size,
            search_key,
        }
    }
}

#[derive(Debug)]
pub enum Fetched {
    App(FetchedApp),
    Catalog(FetchedCatalog),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LoadError {
    File(String),
    /// A folder opened from the disk that cannot be listed, with the error of the system.
    Folder(String),
    Resolve(String),
    Connect(String),
    Unanswered,
    Io(String),
    TimedOut,
    Truncated,
    /// The server remained busy after exhausting retry attempts or the origin retry budget.
    Busy,
    NotFound,
    Protocol(String),
    Tls(String),
    /// The server refused the TLS of nak with `HandshakeFailure`, as a web server does, since nak signs with Ed25519 only.
    NotNakServer,
    NoNakProtocol,
    WireVersion {
        server_version: u8,
    },
    Validity(ValidityRefusal),
    KeyMismatch,
    PublisherMismatch,
    Verify(NakVerifyError),
    Sandbox(String),
    PinStore(PinStoreError),
    PinMismatch {
        saved: HostPin,
        shown: [u8; 32],
        source: KeySource,
    },
    Rollback {
        floor: u32,
        version: u32,
    },
    /// The server showed a signing key of the saved publisher that does not follow the saved key position, an older
    /// one (`is_downgrade`) or another key at the saved place.
    KeyPositionConflict {
        saved_signing_key: [u8; 32],
        shown: PublisherIdentity,
        is_downgrade: bool,
    },
    /// The server does not serve the asset index that the image signs, which the View of the app fails on.
    AssetIndex(AssetIndexFailure),
    /// The `.nakidx` beside an image in a folder is missing or of another build, with the reason a server of the folder
    /// gives when it skips the image.
    AssetIndexFile(String),
    /// The address of a window in app mode answered with another app or with a list of apps.
    OtherApp,
}

/// Why the asset index that the server answered for an image is not the one the image signs.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum AssetIndexFailure {
    AppError(u32),
    Index(AssetIndexError),
    /// A transport error that a query sent again does not end, with its `TRANSPORT_ERR_*` code.
    Transport(u32),
    /// The query ended with a transient transport error `MAX_INDEX_ATTEMPTS` times in a row.
    Unreachable,
}

impl AssetIndexFailure {
    /// Whether the server may be serving a different build of the app than the image (a mismatched index, a longer
    /// index exceeding the queried length, or a missing index).
    pub(crate) fn is_of_another_build(self) -> bool {
        matches!(
            self,
            Self::Index(AssetIndexError::NotOfImage)
                | Self::Transport(TRANSPORT_ERR_OVERSIZED | TRANSPORT_ERR_NOT_FOUND)
        )
    }
}

impl fmt::Display for AssetIndexFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AppError(code) => write!(f, "the server answered the asset index query with error {code}"),
            Self::Index(error) => write!(f, "the server sent a malformed asset index ({error})"),
            Self::Transport(TRANSPORT_ERR_NOT_FOUND) => {
                f.write_str("the server does not serve the asset index that the app signs")
            }
            Self::Transport(code) => write!(f, "the asset index query ended with transport error {code}"),
            Self::Unreachable => write!(
                f,
                "the server did not answer the asset index query in {MAX_INDEX_ATTEMPTS} attempts"
            ),
        }
    }
}

impl LoadError {
    /// A reset that names the wire version of this nak is a protocol error, since a server refuses only another version.
    pub fn from_reset(code: u64) -> Self {
        match wire_version_from_reset(code) {
            Some(server_version) if server_version != NAK1_WIRE_VERSION => Self::WireVersion { server_version },
            Some(server) => Self::Protocol(format!(
                "a reset that refuses wire version {server}, the version of this nak"
            )),
            None => Self::Truncated,
        }
    }

    pub fn needs_newer_nak(&self) -> bool {
        match self {
            Self::WireVersion { server_version } => *server_version > NAK1_WIRE_VERSION,
            Self::Verify(error) => error.needs_newer_nak(),
            _ => false,
        }
    }

    pub fn is_pin_failure(&self) -> bool {
        matches!(
            self,
            Self::PinStore(_) | Self::PinMismatch { .. } | Self::Rollback { .. } | Self::KeyPositionConflict { .. }
        )
    }

    /// Maps this failure to the `TRANSPORT_ERR_*` code reported in `Cqe::code`.
    pub fn to_transport_code(&self) -> u32 {
        match self {
            Self::TimedOut => TRANSPORT_ERR_TIMEOUT,
            Self::Io(_) | Self::Truncated => TRANSPORT_ERR_RESET_OR_TRUNCATED,
            Self::Busy => TRANSPORT_ERR_BUSY,
            Self::NotFound => TRANSPORT_ERR_NOT_FOUND,
            Self::Protocol(_) | Self::WireVersion { .. } => TRANSPORT_ERR_PROTOCOL_ERROR,
            Self::AssetIndex(_) | Self::AssetIndexFile(_) => TRANSPORT_ERR_INTEGRITY,
            Self::File(_)
            | Self::Folder(_)
            | Self::Resolve(_)
            | Self::Connect(_)
            | Self::Unanswered
            | Self::Tls(_)
            | Self::NotNakServer
            | Self::NoNakProtocol
            | Self::Validity(_)
            | Self::KeyMismatch
            | Self::PublisherMismatch
            | Self::Verify(_)
            | Self::Sandbox(_)
            | Self::PinStore(_)
            | Self::PinMismatch { .. }
            | Self::Rollback { .. }
            | Self::KeyPositionConflict { .. }
            | Self::OtherApp => TRANSPORT_ERR_CONNECT_FAILED,
        }
    }
}

impl fmt::Display for LoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::File(error) => write!(f, "failed to read file: {error}"),
            Self::Folder(error) => write!(f, "failed to read folder: {error}"),
            Self::Resolve(error) => write!(f, "failed to resolve host: {error}"),
            Self::Connect(error) => write!(f, "failed to connect to server: {error}"),
            Self::Unanswered => f.write_str(
                "the server did not answer over QUIC or TCP, so it is not running or a firewall blocks its port",
            ),
            Self::Io(error) => write!(f, "connection error: {error}"),
            Self::TimedOut => f.write_str("the server did not answer in time"),
            Self::Truncated => f.write_str("the server closed the stream before the whole answer"),
            Self::Busy => f.write_str("server is too busy to handle the request"),
            Self::NotFound => f.write_str("app was not found at this path"),
            Self::OtherApp => f.write_str(
                "this address opens another app or a list of apps, and app mode keeps the window on its app",
            ),
            Self::Protocol(error) => write!(f, "nak/1 protocol error: {error}"),
            Self::Tls(alert) => write!(f, "TLS handshake failed ({alert})"),
            Self::NotNakServer => f.write_str("this server does not accept the TLS of nak, it is likely a web server"),
            Self::NoNakProtocol => f.write_str("either this is not a nak server or it requires a newer version of nak"),
            Self::WireVersion { server_version } if *server_version > NAK1_WIRE_VERSION => {
                f.write_str("this server requires a newer version of nak")
            }
            Self::WireVersion { .. } => f.write_str("this server uses an older protocol and needs an update"),
            Self::Validity(refusal) => refusal.fmt(f),
            Self::KeyMismatch => f.write_str("server delegation key does not match the pinned nak-key in the URL"),
            Self::PublisherMismatch => f.write_str("app signature key does not match the server's publisher key"),
            Self::Verify(error) if error.needs_newer_nak() => f.write_str("this app requires a newer version of nak"),
            Self::Verify(error) => error.fmt(f),
            Self::Sandbox(error) => write!(f, "failed to initialize guest sandbox: {error}"),
            Self::PinStore(PinStoreError::Damaged(reason)) => {
                write!(f, "the saved keys cannot be read: {reason}")
            }
            Self::PinStore(PinStoreError::Newer) => f.write_str("the saved keys were written by a newer nak"),
            Self::PinMismatch {
                source: KeySource::Server,
                ..
            } => f.write_str("the server showed another key than the one saved for this host"),
            Self::PinMismatch {
                source: KeySource::Link,
                ..
            } => f.write_str("the link names another key than the one saved for this host"),
            Self::Rollback { floor, version } => write!(
                f,
                "app version {version} is older than version {floor}, which this computer already ran"
            ),
            Self::KeyPositionConflict { is_downgrade: true, .. } => {
                f.write_str("the server showed a signing key that this publisher retired")
            }
            Self::KeyPositionConflict {
                is_downgrade: false, ..
            } => f.write_str("the server showed a signing key that conflicts with the saved one"),
            Self::AssetIndex(failure) => failure.fmt(f),
            Self::AssetIndexFile(reason) => f.write_str(reason),
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum KeySource {
    Link,
    Server,
}

pub struct NetEvent {
    pub ticket: u64,
    pub kind: NetEventKind,
}

pub enum NetEventKind {
    Load(Result<Fetched, LoadError>),
    Symbols(Option<Vec<u8>>),
    Call(CallResult),
    /// Leading bytes of an in-flight path picture, emitted once past 64 KiB and again past 512 KiB so the main thread
    /// can read its dimensions early.
    PicturePrefix(Vec<u8>),
    /// Request paths whose files in an opened folder changed on disk, targeting the View with matching
    /// `GuestNet::instance`.
    FilesChanged {
        instance: u64,
        paths: Vec<String>,
    },
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Transports {
    pub quic: bool,
    pub tcp: bool,
}

impl Transports {
    pub const BOTH: Self = Self { quic: true, tcp: true };
    #[cfg(any(test, feature = "e2e-test"))]
    pub const QUIC_ONLY: Self = Self { quic: true, tcp: false };
    #[cfg(any(test, feature = "e2e-test"))]
    pub const TCP_ONLY: Self = Self { quic: false, tcp: true };
}

/// Shared handle to the background network thread, which stops when the last clone drops.
#[rustfmt::skip]
#[derive(Clone)]
pub struct NetClient {
    results     : Sender<NetEvent>,
    wake        : WakeProxy,
    transports  : Transports,
    worker      : Arc<OnceLock<Option<Worker>>>,
    images      : Arc<Mutex<ImageCache>>,
    local_files : LocalFiles,
}

impl NetClient {
    pub fn new(results: Sender<NetEvent>, wake: WakeProxy) -> Self {
        #[cfg(feature = "e2e-test")]
        let transports = crate::e2e::read_transports().unwrap_or(Transports::BOTH);
        #[cfg(not(feature = "e2e-test"))]
        let transports = Transports::BOTH;
        Self::with_transports(results, wake, transports)
    }

    /// The requests of the apps of folders and one files opened from the disk, answered on a thread apart from the
    /// network thread.
    pub fn local_files(&self) -> &LocalFiles {
        &self.local_files
    }

    pub fn load(&self, remote: &RemoteAddress, pin: Option<PinExpectation>, ticket: u64) {
        // @SECURITY Prevent a pinned load from sending the hash of another publisher's cached image at the same host and port
        let genesis_keys = [
            remote.key().copied(),
            pin.and_then(|pin| pin.host).map(|host| host.genesis),
        ];
        let cached_image = (self.lock_images()).find(remote.host(), remote.port(), remote.route(), &genesis_keys);
        self.send(Command::Load {
            ticket,
            remote: remote.clone(),
            pin,
            kind: JobKind::Load,
            cached_image,
        });
    }

    pub fn insert_image(&self, remote: &RemoteAddress, slug: &str, genesis: [u8; 32], image: &[u8]) {
        (self.lock_images()).insert(remote.host(), remote.port(), remote.route(), slug, genesis, image);
    }

    pub fn fetch_symbols(&self, remote: &RemoteAddress, pin: Option<PinExpectation>, slug: &str, ticket: u64) {
        self.send(Command::Load {
            ticket,
            remote: remote.clone(),
            pin,
            kind: JobKind::Symbols { slug: slug.to_owned() },
            cached_image: None,
        });
    }

    /// Fetches a picture by path for a guest, delivering any early `NetEventKind::PicturePrefix` before the final
    /// `NetEventKind::Call`.
    pub fn fetch_picture(
        &self,
        remote: &RemoteAddress,
        pin: Option<PinExpectation>,
        request: CallRequest,
        ticket: u64,
    ) {
        self.send(Command::Load {
            ticket,
            remote: remote.clone(),
            pin,
            kind: JobKind::Picture(Box::new(PictureFetch::new(request))),
            cached_image: None,
        });
    }

    pub fn call(&self, remote: &RemoteAddress, pin: Option<PinExpectation>, request: CallRequest, ticket: u64) {
        self.send(Command::Call {
            ticket,
            remote: remote.clone(),
            pin,
            request: Box::new(request),
        });
    }

    /// Gives the query of the route of the load `ticket` the limits of the op that claims it. A finished query keeps its
    /// result, which is on its way to the main thread.
    pub fn claim_route(&self, ticket: u64, claim: RouteClaim) {
        self.send_if_running(Command::ClaimRoute { ticket, claim });
    }

    /// Cancels an in-flight load or call without spawning the network thread if it has not started.
    pub fn cancel(&self, ticket: u64) {
        self.send_if_running(Command::Cancel { ticket });
    }

    /// Requests up to `max_len` bytes for the next chunk of `ticket`, or pauses reading when `max_len` is `0`.
    pub fn read_stream(&self, ticket: u64, max_len: u32) {
        self.send_if_running(Command::ReadStream { ticket, max_len });
    }

    /// Cancels in-flight calls for `instance` without emitting results. Any `ACTION` whose full request already left stays
    /// open briefly until its response header arrives so the server handler is not aborted.
    pub fn cancel_instance(&self, instance: u64) {
        self.send_if_running(Command::CancelInstance { instance });
    }

    fn lock_images(&self) -> MutexGuard<'_, ImageCache> {
        ignore_poison(self.images.lock())
    }

    fn send_if_running(&self, command: Command) {
        if let Some(Some(worker)) = self.worker.get()
            && worker.commands.send(command).is_ok()
        {
            let _ = worker.waker.wake();
        }
    }

    fn send(&self, command: Command) {
        let worker = self
            .worker
            .get_or_init(|| Worker::spawn(self.results.clone(), Arc::clone(&self.wake), self.transports));
        let refused = match worker {
            Some(worker) => match worker.commands.send(command) {
                Ok(()) => {
                    let _ = worker.waker.wake();
                    return;
                }
                Err(SendError(command)) => command,
            },
            None => command,
        };
        let failure = match refused {
            Command::Load { ticket, kind, .. } => {
                let error = LoadError::Io("network thread is unavailable".to_owned());
                build_failure(ticket, &kind, &error)
            }
            Command::Call { ticket, request, .. } => {
                let error = LoadError::Connect("network thread is unavailable".to_owned());
                build_failure(ticket, &JobKind::from_request(request), &error)
            }
            _ => return,
        };
        notify(&self.results, &self.wake, failure);
    }

    pub fn with_transports(results: Sender<NetEvent>, wake: WakeProxy, transports: Transports) -> Self {
        Self {
            local_files: LocalFiles::new(results.clone(), Arc::clone(&wake)),
            results,
            wake,
            transports,
            worker: Arc::new(OnceLock::new()),
            images: Arc::default(),
        }
    }

    /// A client whose commands wait in the channel of the returned loop until a test runs its turns, without a thread
    /// or a socket.
    #[cfg(test)]
    pub(crate) fn with_simulated_loop(
        results: Sender<NetEvent>,
        clock: Arc<dyn Clock>,
        draw_wait: fn(Duration) -> Duration,
        transports: Transports,
    ) -> (Self, NetLoop) {
        let (commands, received) = mpsc::channel();
        let net_loop = NetLoop::new_simulated(received, results.clone(), clock, draw_wait, transports)
            .expect("a poll opens for the waker");
        let worker = Worker {
            commands,
            waker: net_loop.clone_waker(),
            thread: None,
        };
        let wake = WakeProxy::default();
        let client = Self {
            local_files: LocalFiles::new(results.clone(), Arc::clone(&wake)),
            results,
            wake,
            transports,
            worker: Arc::new(OnceLock::from(Some(worker))),
            images: Arc::default(),
        };
        (client, net_loop)
    }

    #[cfg(test)]
    pub fn idle(results: Sender<NetEvent>, wake: WakeProxy) -> Self {
        let client = Self::new(results, wake);
        let _ = client.worker.set(None);
        client
    }

    #[cfg(test)]
    pub fn close_connections(&self) {
        self.send(Command::CloseConnections);
    }

    #[cfg(test)]
    pub fn map_host(&self, name: &str, ip: std::net::IpAddr) {
        self.send(Command::MapHost(name.to_owned(), ip));
    }
}

pub(crate) fn notify(results: &Sender<NetEvent>, wake: &WakeProxy, result: NetEvent) {
    let _ = results.send(result);
    if let Some(proxy) = &*ignore_poison(wake.lock()) {
        let _ = proxy.send_event(());
    }
}

struct Worker {
    commands: Sender<Command>,
    waker: Arc<Waker>,
    thread: Option<JoinHandle<()>>,
}

impl Worker {
    fn spawn(results: Sender<NetEvent>, wake: WakeProxy, transports: Transports) -> Option<Self> {
        let (commands, received) = mpsc::channel();
        let net_loop = match NetLoop::new(received, results, wake, transports) {
            Ok(net_loop) => net_loop,
            Err(error) => {
                eprintln!("[nak] failed to start network thread: {error}");
                return None;
            }
        };
        let waker = net_loop.clone_waker();
        let thread = thread::Builder::new()
            .name("nak-net".to_owned())
            .spawn(move || net_loop.run())
            .ok()?;
        Some(Self {
            commands,
            waker,
            thread: Some(thread),
        })
    }

    fn stop(&mut self) {
        let _ = self.commands.send(Command::Stop);
        let _ = self.waker.wake();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.stop();
    }
}

fn build_failure(ticket: u64, job_kind: &JobKind, error: &LoadError) -> NetEvent {
    let kind = match job_kind {
        JobKind::Load => NetEventKind::Load(Err(error.clone())),
        JobKind::Symbols { .. } => NetEventKind::Symbols(None),
        JobKind::Query(_) | JobKind::Action(_) | JobKind::Stream(_) | JobKind::Picture(_) => {
            NetEventKind::Call(CallResult::fail(error.to_transport_code()))
        }
    };
    NetEvent { ticket, kind }
}
