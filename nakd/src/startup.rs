//! Startup validation for `nakd` bind addresses, delegation certificates, and app catalogs, and the sizing of the server.
//! Local dev binds sign an ephemeral in-memory delegation, while public or wildcard binds load a pre-signed delegation.
#![forbid(unsafe_code)]

use std::fmt;
use std::fmt::Write as _;
use std::fs;
use std::io::ErrorKind;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use nak_abi::delegation::{DelegationSan, MAX_DELEGATION_CERT_BYTES, MAX_DELEGATION_SANS, NO_EXPIRATION_SECS};
use nak_abi::nak_file::NAK_FILE_SUFFIX;
use nak_abi::rotation::{PublisherIdentity, has_chain_key};
use nak_abi::wire::{DEFAULT_DEV_PORT, DEFAULT_PORT};
use nak_pack::site::ROOT_STEM;
use nak_pack::{
    PublisherKeyFile, build_delegation_with_chain, derive_pubkey, format_pubkey_hex, generate_seed,
    parse_publisher_key_file,
};
use nak_transport::{DelegationCheckError, VerifiedDelegation, format_utc, verify_delegation};

use crate::catalog::{Catalog, read_single_file_stem};
use crate::limits::{MIN_IP_MEMORY, calculate_memory_split};
use crate::os::raise_open_file_limit;
use crate::router::Router;
use crate::static_files::StaticFiles;
use crate::upstream::{Upstreams, find_skip_reason};

pub(crate) const DEFAULT_MAX_MEMORY_MIB: usize = 512;
pub(crate) const DEFAULT_MAX_CONNECTIONS: usize = 4096;
pub(crate) const DEFAULT_MAX_CONNECTIONS_PER_IP: usize = 64;
pub(crate) const DEFAULT_MAX_HANDSHAKES_PER_IP: u32 = 128;
pub(crate) const SECS_PER_DAY: u64 = 86_400;
pub(crate) const BASE_UPSTREAM_SOCKETS: usize = 1024;
const EXPIRY_WARNING_DAYS: u64 = 14;
const MIB: usize = 1 << 20;
const KEY_BYTES: usize = 32;
const LOOPBACK_SANS: [DelegationSan<'static>; 3] = [
    DelegationSan::Dns("localhost"),
    DelegationSan::Ipv4([127, 0, 0, 1]),
    DelegationSan::Ipv6([0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1]),
];
const DELEGATE_COMMAND: &str =
    "nak-pack delegate --key <publisher.key> --server-key <server.key> --san <name> --out <cert.der>";
const BASE_SESSION_TICKETS: usize = 16_384;
const BASE_TOKEN_USES: u64 = 200_000;
const BASE_OPEN_FILES: usize = 1024;
const CONNECTIONS_PER_OPEN_FILE: usize = 4;
const MIN_DISK_WORKERS: usize = 2;
const MAX_DISK_WORKERS: usize = 16;
const SPARE_FDS: usize = 64;
const FDS_PER_IO_WORKER: usize = 4;
const FDS_PER_BIND: usize = 2;
// A reload opens the new catalog's one-file apps while the old catalog is still held.
const FDS_PER_ONE_FILE: usize = 2;
const MIN_LINKS: usize = 16;
const MIN_OPEN_FILES: usize = 16;
const MIN_UPSTREAM_SOCKETS: usize = 16;
const IDLE_UPSTREAM_SOCKETS: usize = 64;
const MIN_IDLE_UPSTREAM_SOCKETS: usize = 2;
const IP_SHARE_MULTIPLIER: usize = 8;
const SPARE_ROUTER_JOB_DIVISOR: usize = 2;
const BACKEND_ADDRESS_SHARE: AddressShare = AddressShare { num: 1, den: 8 };
const NOFILE_HINT: &str = "LimitNOFILE= in a systemd unit, ulimit -n in a shell";

/// Resource limits enforced across the server and per canonical client IP (`/32` IPv4, `/56` IPv6).
/// `Default` uses `512 MiB` of buffer memory, `4096` connections, `64` connections per IP, `128` handshakes per 10 s
/// per IP, and an upstream socket cap derived from `max_connections`. `Site::prepare` validates every field.
#[rustfmt::skip]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct ServerLimits {
    /// Maximum memory in bytes of the counted buffers of the server with the unread bytes of its request windows,
    /// which take one eighth of it.
    pub max_memory_bytes       : usize,
    /// Maximum concurrent QUIC and TCP connections across the server.
    pub max_connections        : usize,
    /// Maximum concurrent connections from one client IP or `/56` prefix.
    pub max_connections_per_ip : usize,
    /// Maximum completed handshakes per 10 s window from one client IP or `/56` prefix.
    pub max_handshakes_per_ip  : u32,
    /// Maximum concurrent sockets toward configured upstreams, at least 16. `None` sizes it as the larger of
    /// `max_connections` and 1024, and a server without an upstream refuses `Some`.
    pub max_upstream_sockets   : Option<usize>,
}

impl Default for ServerLimits {
    fn default() -> Self {
        Self {
            max_memory_bytes: DEFAULT_MAX_MEMORY_MIB << 20,
            max_connections: DEFAULT_MAX_CONNECTIONS,
            max_connections_per_ip: DEFAULT_MAX_CONNECTIONS_PER_IP,
            max_handshakes_per_ip: DEFAULT_MAX_HANDSHAKES_PER_IP,
            max_upstream_sockets: None,
        }
    }
}

impl ServerLimits {
    pub(crate) fn validate(&self) -> Result<(), String> {
        if self.max_memory_bytes == 0 {
            return Err("--max-memory must be greater than 0".to_owned());
        }
        if self.max_connections == 0 {
            return Err("--max-connections must be greater than 0".to_owned());
        }
        if self.max_connections_per_ip == 0 {
            return Err("--max-connections-per-ip must be greater than 0".to_owned());
        }
        if self.max_handshakes_per_ip == 0 {
            return Err("--max-handshakes-per-ip must be greater than 0".to_owned());
        }
        match self.max_upstream_sockets {
            Some(0) => Err("--max-upstream-sockets must be greater than 0".to_owned()),
            Some(count) if count < MIN_UPSTREAM_SOCKETS => Err(format!(
                "--max-upstream-sockets must be at least {MIN_UPSTREAM_SOCKETS}"
            )),
            _ => Ok(()),
        }
    }
}

/// Configuration passed to `Site::prepare` when embedding `nakd` as a library.
#[rustfmt::skip]
#[derive(Debug)]
pub struct ServeOptions {
    /// Served folder containing `.nak` apps and static assets, or a single `.nak` file served as the root app.
    pub target       : PathBuf,
    /// Local IP addresses to bind on both UDP (QUIC) and TCP (TLS 1.3 mux). At least one address is required.
    pub binds        : Vec<IpAddr>,
    /// Port to bind. Defaults to `9000` when every bind is loopback, or with `--key` a private LAN, ULA or Tailscale
    /// address, and to `443` otherwise, while `Some(0)` binds an OS-assigned ephemeral port.
    pub port         : Option<u16>,
    /// Key material for dev or production mode.
    pub keys         : KeyFiles,
    /// Server and per-IP resource limits.
    pub limits       : ServerLimits,
    /// Raw `--upstream` specs (`addr`, `/prefix=addr`, `slug=addr`, or `slug:/prefix=addr`) parsed by `Site::prepare`.
    pub upstreams    : Vec<String>,
    /// Raw static specs parsed by `Site::prepare`. Each names a prefix of an app whose upstream has no prefix, and
    /// `nakd` serves that prefix from the folder of the app.
    pub statics      : Vec<String>,
    /// Logs one line per parsed request (`--log-requests`), including the client address and the path without its
    /// query string. Keep `false` unless needed because client addresses and paths can carry personal data.
    pub log_requests : bool,
}

/// Key material selecting dev mode or production delegation mode in `Site::prepare`.
#[derive(Debug)]
pub enum KeyFiles {
    /// Publisher key for loopback, private LAN, or Tailscale dev binds, signing an ephemeral in-memory delegation.
    Publisher(PathBuf),
    /// Pre-signed delegation certificate and matching online server key for production or wildcard binds.
    Delegation {
        /// Path to the DER-encoded publisher delegation certificate (`--delegation`).
        cert: PathBuf,
        /// Path to the online Ed25519 server private key matching the delegation (`--server-key`).
        server_key: PathBuf,
    },
}

/// Configuration passed to `Server::start_backend` to serve a `Router` as an isolated backend behind
/// `nakd --upstream`.
///
/// The listener speaks plain `nak/1` without TLS or the TCP multiplexer header. Because `Request::peer_ip()` trusts
/// the `nak-client-ip` metadata pair sent by `nakd`, `Server::start_backend` accepts only loopback IP addresses or
/// absolute `unix:` paths and rejects any other bind address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackendOptions {
    /// Listener address in the same form as `--upstream`, either a loopback IP with its port (`127.0.0.1:9001`,
    /// `[::1]:9001`, or port `0` for an OS-assigned ephemeral port) or `unix:/absolute/path` on Unix.
    pub listen: String,
    /// Maximum memory in bytes of the counted buffers of the backend with the unread bytes of its request windows,
    /// which take one eighth of it.
    pub max_memory_bytes: usize,
    /// Maximum counted heap buffer memory in bytes per `nak-client-ip` (or IPv6 `/56` prefix). `None` gives each
    /// address one eighth of `max_memory_bytes`, floored at `16 MiB + 64 KiB` (clamped to `max_memory_bytes`).
    /// `Some(bytes)` must sit between that floor and `max_memory_bytes`.
    pub max_memory_per_ip_bytes: Option<usize>,
    /// Maximum concurrent gateway sockets accepted from `nakd`, clamped to the process open-file limit when lower.
    pub max_connections: usize,
}

impl BackendOptions {
    /// Creates `BackendOptions` for `listen` with the default memory (`512 MiB`), per-IP memory (`None`), and
    /// connection (`4096`) limits from `ServerLimits::default()`.
    pub fn new(listen: impl Into<String>) -> Self {
        let defaults = ServerLimits::default();
        Self {
            listen: listen.into(),
            max_memory_bytes: defaults.max_memory_bytes,
            max_memory_per_ip_bytes: None,
            max_connections: defaults.max_connections,
        }
    }

    /// Builds and validates `ServerLimits` for a backend server and the memory of one `nak-client-ip`.
    ///
    /// Per-IP connection and handshake caps stay at their defaults because gateway sockets do not claim a client IP,
    /// while `ServerSizing::calculate_backend` sets the per-IP share from `ip_memory_bytes`.
    pub(crate) fn build_limits(&self) -> Result<BackendLimits, String> {
        let limits = ServerLimits {
            max_memory_bytes: self.max_memory_bytes,
            max_connections: self.max_connections,
            ..ServerLimits::default()
        };
        limits.validate()?;
        let cap = limits.max_memory_bytes;
        // The same floor as `MemoryRules::new`, so a cap under one request body still runs one address at 1/1
        let floor = MIN_IP_MEMORY.min(cap);
        let ip_memory_bytes = match self.max_memory_per_ip_bytes {
            None => BACKEND_ADDRESS_SHARE.calculate_part(cap),
            Some(0) => return Err("--max-memory-per-ip must be greater than 0".to_owned()),
            Some(bytes) if bytes > cap => return Err("--max-memory-per-ip must be at most --max-memory".to_owned()),
            Some(bytes) if bytes < floor && cap.is_multiple_of(MIB) => {
                return Err(format!(
                    "--max-memory-per-ip must be at least {} MiB",
                    floor.div_ceil(MIB)
                ));
            }
            // A cap in bytes gets its floor in bytes, so the smallest value named stays within the cap
            Some(bytes) if bytes < floor => {
                return Err(format!("--max-memory-per-ip must be at least {floor} bytes"));
            }
            Some(bytes) => bytes,
        };
        Ok(BackendLimits {
            server: limits,
            ip_memory_bytes,
        })
    }
}

/// Validated startup configuration, delegation, preloaded app catalog, static root, and upstreams ready for
/// `Server::start`.
#[rustfmt::skip]
pub struct Site {
    pub(crate) catalog      : Arc<Catalog>,
    pub(crate) source       : Arc<CatalogSource>,
    pub(crate) static_files : Arc<StaticFiles>,
    pub(crate) cert_der     : Vec<u8>,
    pub(crate) server_seed  : [u8; KEY_BYTES],
    pub(crate) not_after    : u64,
    pub(crate) startup_secs : u64,
    pub(crate) binds        : Vec<IpAddr>,
    pub(crate) port         : u16,
    pub(crate) limits       : ServerLimits,
    pub(crate) upstreams    : Arc<Upstreams>,
    pub(crate) log_requests : bool,
    is_dev    : bool,
    link_host : String,
    notices   : Vec<String>,
}

impl Site {
    /// Validates `options`, loads the delegation and `.nak` catalog, and checks `--upstream` and `--static` specs
    /// against `unix_secs` (Unix epoch seconds).
    pub fn prepare(options: &ServeOptions, unix_secs: u64) -> Result<Self, String> {
        let _ = raise_open_file_limit();
        options.limits.validate()?;
        let Some(&first_bind) = options.binds.first() else {
            return Err("at least one --bind address is required".to_owned());
        };
        let is_dev = match options.keys {
            KeyFiles::Publisher(_) => true,
            KeyFiles::Delegation { .. } => options.binds.iter().all(|ip| ip.to_canonical().is_loopback()),
        };
        let port = options
            .port
            .unwrap_or(if is_dev { DEFAULT_DEV_PORT } else { DEFAULT_PORT });
        let target = &options.target;
        let metadata = fs::metadata(target).map_err(|error| format!("cannot read {}: {error}", target.display()))?;
        let files_folder = if metadata.is_dir() {
            target.clone()
        } else {
            let stem = read_single_file_stem(target)?;
            target.with_file_name(stem)
        };
        let abs_files_folder = std::path::absolute(&files_folder)
            .map_err(|error| format!("cannot resolve {}: {error}", files_folder.display()))?;
        let secret_key_path = match &options.keys {
            KeyFiles::Publisher(key_path) => key_path,
            KeyFiles::Delegation { server_key, .. } => server_key,
        };
        let abs_secret_key = std::path::absolute(secret_key_path)
            .map_err(|error| format!("cannot resolve {}: {error}", secret_key_path.display()))?;
        let mut notices = Vec::new();
        let (cert_der, server_seed) = match &options.keys {
            KeyFiles::Publisher(key_path) => {
                if let Some(&public) = options.binds.iter().find(|&&ip| !is_local_network_address(ip)) {
                    return Err(format!(
                        "--key is only allowed on loopback or LAN binds, and {public} is a wildcard or public address. \
                         For local testing, bind a specific LAN IP (--bind 192.168.x.y --key dev.key). \
                         For public servers, sign a delegation with 'nak-pack delegate' and pass \
                         --delegation <cert.der> with --server-key <server.key> so the publisher key stays offline"
                    ));
                }
                let publisher_key = read_publisher_key(key_path)?;
                if is_inside(key_path, &files_folder) {
                    notices.push(format!(
                        "warning: --key {} is inside the served folder (excluded from the served files, move it outside to be safe)",
                        key_path.display()
                    ));
                }
                let server_seed = generate_seed();
                let sans = build_dev_sans(&options.binds)?;
                let [b0, b1, b2, b3, b4, b5, b6, b7, ..] = generate_seed();
                let serial = u64::from_le_bytes([b0, b1, b2, b3, b4, b5, b6, b7]) | 1;
                let cert = build_delegation_with_chain(
                    &publisher_key.seed,
                    serial,
                    0,
                    NO_EXPIRATION_SECS,
                    derive_pubkey(&server_seed),
                    &sans,
                    publisher_key.key_chain(),
                )
                .map_err(|error| format!("failed to sign dev delegation, {error}"))?;
                (cert, server_seed)
            }
            KeyFiles::Delegation { cert, server_key } => {
                let cert_der = read_delegation(cert)?;
                let server_seed = read_key(server_key)?;
                if is_inside(server_key, &files_folder) {
                    return Err(format!(
                        "--server-key {} is inside the served folder, where every file is public",
                        server_key.display()
                    ));
                }
                (cert_der, server_seed)
            }
        };
        let VerifiedDelegation {
            delegation,
            identity: publisher,
        } = verify_delegation(&cert_der, unix_secs).map_err(|error| describe_delegation_error(error, &options.keys))?;
        let is_publisher_key = match delegation.key_chain {
            Some(chain) => has_chain_key(chain, &delegation.server_pubkey),
            None => delegation.server_pubkey == delegation.publisher_pubkey,
        };
        if is_publisher_key {
            return Err(
                "delegation uses the publisher key as the server key (generate a separate server key so the publisher key stays offline)"
                    .to_owned(),
            );
        }
        if derive_pubkey(&server_seed) != delegation.server_pubkey {
            return Err("--server-key does not match the public key in the delegation certificate".to_owned());
        }
        if unix_secs >= first_expiry_warning_secs(delegation.not_after) {
            notices.push(format_expiry_warning(delegation.not_after, unix_secs));
        }
        let link_host = if is_dev {
            format_host(first_bind)
        } else {
            match delegation.sans().first() {
                Some(DelegationSan::Dns(name)) => (*name).to_owned(),
                Some(DelegationSan::Ipv4(octets)) => format_host(IpAddr::from(*octets)),
                Some(DelegationSan::Ipv6(octets)) => format_host(IpAddr::from(*octets)),
                None => format_host(first_bind),
            }
        };
        let not_after = delegation.not_after;
        let source = CatalogSource {
            target: std::path::absolute(target)
                .map_err(|error| format!("cannot resolve {}: {error}", target.display()))?,
            is_folder: metadata.is_dir(),
            publisher,
            upstreams: options.upstreams.clone(),
            statics: options.statics.clone(),
        };
        let (catalog, upstreams) = source.load(&mut notices)?;
        if options.limits.max_upstream_sockets.is_some() && upstreams.count_addresses() == 0 {
            return Err("--max-upstream-sockets needs at least one --upstream".to_owned());
        }
        let hidden_folders = upstreams.collect_hidden_folders(&abs_files_folder);
        let static_folders = upstreams.collect_static_folders(&abs_files_folder);
        let static_files = Arc::new(StaticFiles::new(
            abs_files_folder,
            abs_secret_key,
            hidden_folders,
            static_folders,
        ));
        Ok(Self {
            catalog: Arc::new(catalog),
            source: Arc::new(source),
            static_files,
            cert_der,
            server_seed,
            not_after,
            startup_secs: unix_secs,
            binds: options.binds.clone(),
            port,
            limits: options.limits,
            upstreams: Arc::new(upstreams),
            log_requests: options.log_requests,
            is_dev,
            link_host,
            notices,
        })
    }

    /// The apps served from a one file, each of which holds its file open while the server runs.
    pub(crate) fn count_one_files(&self) -> usize {
        (self.catalog.apps().iter())
            .filter(|app| app.files.is_one_file())
            .count()
    }

    /// Startup warnings from validation and catalog loading (such as expiring delegations, skipped `.nak` files, or a
    /// dev key inside the served folder). Sizing notices come from `Server::notices`.
    pub fn notices(&self) -> &[String] {
        &self.notices
    }

    /// Returns `true` when every bind is loopback, or with `--key` a loopback, private LAN, ULA or Tailscale address.
    pub fn is_dev(&self) -> bool {
        self.is_dev
    }

    /// Formats a `nak://` link with `?nak-key=<64-hex>` for every preloaded app on `port`.
    pub fn format_links(&self, port: u16) -> Vec<String> {
        let key = format_pubkey_hex(&self.source.publisher.genesis);
        self.catalog
            .apps()
            .iter()
            .map(|app| format!("nak://{}:{port}/{}?nak-key={key}", self.link_host, app.slug))
            .collect()
    }
}

/// Leaves out the server seed, the certificate and the loaded apps.
impl fmt::Debug for Site {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Site")
            .field("binds", &self.binds)
            .field("port", &self.port)
            .field("is_dev", &self.is_dev)
            .field("link_host", &self.link_host)
            .field("not_after", &self.not_after)
            .field("limits", &self.limits)
            .field("single_file", &self.source.single_file())
            .finish_non_exhaustive()
    }
}

#[rustfmt::skip]
pub(crate) struct CatalogSource {
    target    : PathBuf,
    is_folder : bool,
    publisher : PublisherIdentity,
    upstreams : Vec<String>,
    statics   : Vec<String>,
}

impl CatalogSource {
    pub(crate) fn single_file(&self) -> Option<&Path> {
        (!self.is_folder).then_some(&self.target)
    }

    pub(crate) fn reload(&self, served: &Catalog, router: &Router) -> Result<(Catalog, Vec<String>), String> {
        let mut notices = Vec::new();
        let (catalog, _) = self.load(&mut notices)?;
        for app in served.apps() {
            if catalog.find_app(app.slug.as_bytes()).is_none() {
                self.check_removed(&app.slug, &notices)?;
            }
        }
        router.validate(&catalog, self.single_file(), &notices)?;
        notices.insert(0, format_reload(served, &catalog));
        Ok((catalog, notices))
    }

    fn load(&self, notices: &mut Vec<String>) -> Result<(Catalog, Upstreams), String> {
        let catalog = if self.is_folder {
            Catalog::load_folder(&self.target, &self.publisher, notices)?
        } else {
            Catalog::load_file(&self.target, &self.publisher, notices)?
        };
        if catalog.apps().is_empty() {
            notices.push(format!("warning: {} holds no app to serve", self.target.display()));
        }
        let upstreams = Upstreams::parse(&self.upstreams, &self.statics, &catalog, self.single_file(), notices)?;
        Ok((catalog, upstreams))
    }

    /// Refuses a reload when a served app dropped out of the catalog while its file still exists in the folder (for
    /// example, half-copied or a broken symlink), so an incomplete deploy does not take the app offline.
    fn check_removed(&self, slug: &str, notices: &[String]) -> Result<(), String> {
        let stem = if slug.is_empty() { ROOT_STEM } else { slug };
        let file = format!("{stem}{NAK_FILE_SUFFIX}");
        let reason = match fs::symlink_metadata(self.target.join(&file)) {
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
            Err(error) => error.to_string(),
            Ok(_) => find_skip_reason(notices, &file)
                .unwrap_or("it is a directory or a broken symlink")
                .to_owned(),
        };
        Err(format!(
            "{file} is currently served and its new version failed to load: {reason}"
        ))
    }
}

#[derive(Copy, Clone, Debug)]
pub(crate) struct BackendLimits {
    pub(crate) server: ServerLimits,
    pub(crate) ip_memory_bytes: usize,
}

#[rustfmt::skip]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) struct ServerSizing {
    pub(crate) io_workers            : usize,
    pub(crate) disk_workers          : usize,
    pub(crate) router_workers        : usize,

    pub(crate) max_router_jobs       : usize,
    pub(crate) max_links             : usize,
    pub(crate) max_open_files        : usize,
    pub(crate) max_upstream_sockets  : usize,
    /// The idle sockets that one I/O thread keeps for each upstream address.
    pub(crate) idle_upstream_sockets : usize,
    pub(crate) address_share         : AddressShare,

    pub(crate) ticket_capacity       : usize,
    pub(crate) expected_token_uses   : u64,

    role                    : ServerRole,
    max_connections         : usize,

    open_file_limit         : Option<u64>,
    wanted_fds              : usize,
    wanted_upstream_sockets : usize,
    idle_fds                : usize,
}

impl ServerSizing {
    /// Sizes a server from its flags, its cores, its open file limit, the `router_workers` of its `Router`, `0` for a
    /// `Router` without routes, and the count of its distinct upstream addresses. Without an upstream the server holds
    /// zero upstream sockets.
    pub(crate) fn calculate(
        limits: &ServerLimits,
        bind_count: usize,
        io_workers: usize,
        parallelism: usize,
        open_file_limit: Option<u64>,
        router_workers: usize,
        upstream_addresses: usize,
        one_files: usize,
    ) -> Result<Self, String> {
        let wanted_files = (limits.max_connections / CONNECTIONS_PER_OPEN_FILE).max(BASE_OPEN_FILES);
        // @SECURITY An address holds the share of the server that its connections hold (1/8 at defaults, up to 1/1 for
        // single-IP load tests)
        let address_share = AddressShare {
            num: limits
                .max_connections_per_ip
                .saturating_mul(IP_SHARE_MULTIPLIER)
                .min(limits.max_connections),
            den: limits.max_connections.max(1),
        };
        Self::build(
            limits,
            ServerRole::Front,
            bind_count,
            io_workers,
            parallelism.clamp(MIN_DISK_WORKERS, MAX_DISK_WORKERS),
            open_file_limit,
            router_workers,
            upstream_addresses,
            one_files,
            wanted_files,
            address_share,
        )
    }

    /// Sizes a `Router` served behind `nakd --upstream`. Its links are the sockets of the gateway, it reads no files
    /// and dials no upstream, and each client address that the gateway names takes its share from `ip_memory_bytes`.
    pub(crate) fn calculate_backend(
        limits: &BackendLimits,
        io_workers: usize,
        open_file_limit: Option<u64>,
        router_workers: usize,
    ) -> Result<Self, String> {
        // The share is a part of the counter, so an address of a backend holds `ip_memory_bytes` up to the counter
        let address_share = AddressShare {
            num: limits.ip_memory_bytes,
            den: calculate_memory_split(limits.server.max_memory_bytes)
                .counter_cap
                .max(1),
        };
        Self::build(
            &limits.server,
            ServerRole::Backend,
            1,
            io_workers,
            0,
            open_file_limit,
            router_workers,
            0,
            0,
            0,
            address_share,
        )
    }

    pub(crate) fn format_warning(&self) -> Option<String> {
        let mut cuts = Vec::new();
        if self.max_links < self.max_connections {
            cuts.push(match self.role {
                ServerRole::Front => format!(
                    "{} of the {} connections over TCP",
                    self.max_links, self.max_connections
                ),
                ServerRole::Backend => format!(
                    "{} of the {} sockets of the gateway",
                    self.max_links, self.max_connections
                ),
            });
        }
        if self.max_upstream_sockets < self.wanted_upstream_sockets {
            cuts.push(format!(
                "{} of the {} upstream sockets",
                self.max_upstream_sockets, self.wanted_upstream_sockets
            ));
        }
        let limit = self.open_file_limit.filter(|_| !cuts.is_empty())?;
        Some(format!(
            "warning: the open file limit of {limit} leaves room for {}, raise it to {} ({NOFILE_HINT})",
            cuts.join(" and "),
            self.wanted_fds
        ))
    }

    pub(crate) fn format_notices(&self) -> Vec<String> {
        let mut line = match self.role {
            ServerRole::Front => self.format_front_notice(),
            ServerRole::Backend => format!(
                "{} and {}, up to {} of the gateway",
                format_count(self.io_workers, "I/O thread"),
                format_count(self.router_workers, "router thread"),
                format_count(self.max_links, "socket"),
            ),
        };
        if let Some(limit) = self.open_file_limit {
            let _ = write!(line, ", open file limit {limit}");
        }
        [line].into_iter().chain(self.format_warning()).collect()
    }

    fn format_front_notice(&self) -> String {
        let threads = if self.router_workers > 0 {
            format!(
                "{}, {} and {}",
                format_count(self.io_workers, "I/O thread"),
                format_count(self.disk_workers, "disk thread"),
                format_count(self.router_workers, "router thread"),
            )
        } else {
            format!(
                "{} and {}",
                format_count(self.io_workers, "I/O thread"),
                format_count(self.disk_workers, "disk thread"),
            )
        };
        let sockets = if self.max_upstream_sockets > 0 {
            format!(
                ", {} ({} idle)",
                format_count(self.max_upstream_sockets, "upstream socket"),
                self.idle_fds
            )
        } else {
            String::new()
        };
        format!(
            "{threads}, up to {} ({} over TCP), {}{sockets} and {}",
            format_count(self.max_connections, "connection"),
            self.max_links,
            format_count(self.max_open_files, "open static file"),
            format_count(self.ticket_capacity, "resumption ticket"),
        )
    }

    /// Fits the counts that a constructor computed to the open file limit. `role` names the links in the notices.
    fn build(
        limits: &ServerLimits,
        role: ServerRole,
        bind_count: usize,
        io_workers: usize,
        disk_workers: usize,
        open_file_limit: Option<u64>,
        router_workers: usize,
        upstream_addresses: usize,
        one_files: usize,
        wanted_files: usize,
        address_share: AddressShare,
    ) -> Result<Self, String> {
        let memory_scale = (limits.max_memory_bytes / (DEFAULT_MAX_MEMORY_MIB << 20)).max(1);
        let idle_upstream_sockets = if upstream_addresses > 0 {
            (IDLE_UPSTREAM_SOCKETS / io_workers.max(1)).max(MIN_IDLE_UPSTREAM_SOCKETS)
        } else {
            0
        };
        let idle_fds = upstream_addresses
            .saturating_mul(io_workers)
            .saturating_mul(idle_upstream_sockets);
        let fixed_fds = SPARE_FDS
            .saturating_add(io_workers.saturating_mul(FDS_PER_IO_WORKER + FDS_PER_BIND * bind_count))
            .saturating_add(idle_fds)
            .saturating_add(one_files.saturating_mul(FDS_PER_ONE_FILE));
        let wanted_sockets = if upstream_addresses > 0 {
            limits
                .max_upstream_sockets
                .unwrap_or_else(|| limits.max_connections.max(BASE_UPSTREAM_SOCKETS))
        } else {
            0
        };
        let wanted_fds = fixed_fds
            .saturating_add(limits.max_connections)
            .saturating_add(wanted_files)
            .saturating_add(wanted_sockets);
        let wanted = FdCounts {
            links: limits.max_connections,
            open_files: wanted_files,
            upstream_sockets: wanted_sockets,
        };
        let fitted = match open_file_limit {
            Some(limit) => fit_open_file_limit(limit, fixed_fds, wanted, role)?,
            None => wanted,
        };
        Ok(Self {
            io_workers,
            disk_workers,
            router_workers,
            max_router_jobs: calculate_max_router_jobs(router_workers),
            max_links: fitted.links,
            max_open_files: fitted.open_files,
            max_upstream_sockets: fitted.upstream_sockets,
            idle_upstream_sockets,
            address_share,
            ticket_capacity: BASE_SESSION_TICKETS.saturating_mul(memory_scale),
            expected_token_uses: BASE_TOKEN_USES.saturating_mul(memory_scale as u64),
            role,
            max_connections: limits.max_connections,
            open_file_limit,
            wanted_fds,
            wanted_upstream_sockets: wanted_sockets,
            idle_fds,
        })
    }
}

/// The part of each shared cap that one client address holds, `num` of every `den`.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) struct AddressShare {
    pub(crate) num: usize,
    pub(crate) den: usize,
}

impl AddressShare {
    /// A count without an open file limit to fit it can reach `usize::MAX`, so the product goes through `u128`, and with
    /// `num <= den` the part fits a `usize`.
    pub(crate) fn calculate_part(self, count: usize) -> usize {
        (count as u128 * self.num as u128 / self.den as u128) as usize
    }
}

pub(crate) fn format_count(count: usize, noun: &str) -> String {
    if count == 1 {
        format!("1 {noun}")
    } else {
        format!("{count} {noun}s")
    }
}

fn format_reload(served: &Catalog, loaded: &Catalog) -> String {
    let (mut changed, mut added) = (0, 0);
    for app in loaded.apps() {
        match served.find_app(app.slug.as_bytes()) {
            None => added += 1,
            Some(old) if old.sha256 != app.sha256 => changed += 1,
            Some(_) => {}
        }
    }
    let removed = served.apps().len() + added - loaded.apps().len();
    let mut line = format!("Reloaded {}", format_count(loaded.apps().len(), "app"));
    for (count, change) in [(changed, "changed"), (added, "added"), (removed, "removed")] {
        if count > 0 {
            let _ = write!(line, ", {count} {change}");
        }
    }
    line
}

pub(crate) fn first_expiry_warning_secs(not_after: u64) -> u64 {
    not_after.saturating_sub(EXPIRY_WARNING_DAYS * SECS_PER_DAY - 1)
}

pub(crate) fn format_expiry_warning(not_after: u64, unix_secs: u64) -> String {
    if unix_secs >= not_after {
        return format!(
            "warning: delegation expired at {}, renew it with '{DELEGATE_COMMAND}'",
            format_utc(not_after)
        );
    }
    let time_left = match (not_after - unix_secs) / SECS_PER_DAY {
        0 => "under a day".to_owned(),
        days => format_count(days as usize, "day"),
    };
    format!(
        "warning: delegation expires at {} (in {time_left}), renew it with '{DELEGATE_COMMAND}'",
        format_utc(not_after)
    )
}

/// Loopback, RFC 1918, IPv6 ULA and `100.64.0.0/10` (CGNAT/Tailscale) addresses, the binds that `--key` accepts.
fn is_local_network_address(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(v4) => {
            let [first, second, ..] = v4.octets();
            v4.is_loopback() || v4.is_private() || (first == 100 && second & 0xC0 == 64)
        }
        IpAddr::V6(v6) => v6.is_loopback() || v6.segments()[0] & 0xFE00 == 0xFC00,
    }
}

fn format_host(ip: IpAddr) -> String {
    match ip {
        IpAddr::V4(v4) => v4.to_string(),
        IpAddr::V6(v6) => format!("[{v6}]"),
    }
}

fn build_dev_sans(binds: &[IpAddr]) -> Result<Vec<DelegationSan<'static>>, String> {
    let mut sans = Vec::new();
    if binds.iter().any(IpAddr::is_loopback) {
        sans.extend(LOOPBACK_SANS);
    }
    for &bind in binds {
        let san = match bind {
            IpAddr::V4(v4) => DelegationSan::Ipv4(v4.octets()),
            IpAddr::V6(v6) => DelegationSan::Ipv6(v6.octets()),
        };
        if !sans.contains(&san) {
            sans.push(san);
        }
    }
    if sans.len() > MAX_DELEGATION_SANS {
        return Err(format!(
            "dev delegation includes {} SAN entries, exceeding the maximum of {MAX_DELEGATION_SANS}",
            sans.len()
        ));
    }
    Ok(sans)
}

fn describe_delegation_error(error: DelegationCheckError, keys: &KeyFiles) -> String {
    let name = match keys {
        KeyFiles::Publisher(_) => "dev delegation".to_owned(),
        KeyFiles::Delegation { cert, .. } => format!("delegation {}", cert.display()),
    };
    match error {
        DelegationCheckError::Malformed(error) => format!("{name} {error}, write it with '{DELEGATE_COMMAND}'"),
        DelegationCheckError::InvalidPublisherKey => {
            format!("{name} contains an invalid Ed25519 publisher public key")
        }
        DelegationCheckError::BadSignature => {
            format!("{name} has an invalid publisher signature")
        }
        DelegationCheckError::NotYetValid { not_before } => format!(
            "{name} is not valid until {} (check the system clock)",
            format_utc(not_before)
        ),
        DelegationCheckError::Expired { not_after } => format!(
            "{name} expired at {}, renew it with '{DELEGATE_COMMAND}'",
            format_utc(not_after)
        ),
        DelegationCheckError::InvalidKeyChain(error) => {
            format!("{name} holds a key chain that {error}")
        }
        DelegationCheckError::LocalViewerKey => format!(
            "{name} is signed with the public key of the viewer inside nak, so create a key with 'nak-pack keygen'"
        ),
    }
}

fn read_key(path: &Path) -> Result<[u8; KEY_BYTES], String> {
    let bytes = fs::read(path).map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    bytes.as_slice().try_into().map_err(|_| {
        format!(
            "invalid key {}: expected {KEY_BYTES} bytes, got {}",
            path.display(),
            bytes.len()
        )
    })
}

fn read_publisher_key(path: &Path) -> Result<PublisherKeyFile, String> {
    let bytes = fs::read(path).map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    parse_publisher_key_file(&bytes).map_err(|reason| format!("invalid key {}: {reason}", path.display()))
}

fn read_delegation(path: &Path) -> Result<Vec<u8>, String> {
    let bytes = fs::read(path).map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    if bytes.len() > MAX_DELEGATION_CERT_BYTES {
        return Err(format!(
            "delegation {} is {} bytes (maximum {MAX_DELEGATION_CERT_BYTES} bytes)",
            path.display(),
            bytes.len()
        ));
    }
    Ok(bytes)
}

/// Returns `false` if either path cannot be canonicalized (such as a single-app asset folder that does not exist yet).
fn is_inside(path: &Path, dir: &Path) -> bool {
    match (fs::canonicalize(path), fs::canonicalize(dir)) {
        (Ok(path), Ok(dir)) => path.starts_with(dir),
        _ => false,
    }
}

/// A slot above the threads keeps a job in the queue of the pool for the next thread that frees. Twice the threads
/// make a job of another address wait one more handler in that queue, which has no order of address.
fn calculate_max_router_jobs(router_workers: usize) -> usize {
    if router_workers == 0 {
        return 0;
    }
    router_workers + (router_workers / SPARE_ROUTER_JOB_DIVISOR).max(1)
}

fn fit_open_file_limit(limit: u64, fixed_fds: usize, wanted: FdCounts, role: ServerRole) -> Result<FdCounts, String> {
    let room = usize::try_from(limit).unwrap_or(usize::MAX).saturating_sub(fixed_fds);
    let total = wanted
        .links
        .saturating_add(wanted.open_files)
        .saturating_add(wanted.upstream_sockets);
    let min_sockets = if wanted.upstream_sockets > 0 {
        MIN_UPSTREAM_SOCKETS
    } else {
        0
    };
    let min_files = if wanted.open_files > 0 { MIN_OPEN_FILES } else { 0 };
    if room < MIN_LINKS + min_files + min_sockets {
        let others = [
            (min_files > 0).then(|| format!("{MIN_OPEN_FILES} open files")),
            (min_sockets > 0).then(|| format!("{MIN_UPSTREAM_SOCKETS} upstream sockets")),
        ];
        let mut items = vec![match role {
            ServerRole::Front => format!("{MIN_LINKS} TCP connections"),
            ServerRole::Backend => format!("{MIN_LINKS} sockets of the gateway"),
        }];
        items.extend(others.into_iter().flatten());
        let last = items.pop().unwrap_or_default();
        let needs = if items.is_empty() {
            last
        } else {
            format!("{} and {last}", items.join(", "))
        };
        return Err(format!(
            "the open file limit of {limit} leaves room for fewer than {needs}, raise it to {} ({NOFILE_HINT})",
            fixed_fds.saturating_add(total)
        ));
    }
    if room >= total {
        return Ok(wanted);
    }
    let min_links = MIN_LINKS.min(wanted.links);
    let scale = |count: usize| (count as u128 * room as u128 / total as u128) as usize;
    let open_files = scale(wanted.open_files).clamp(min_files, room - min_links - min_sockets);
    let upstream_sockets = scale(wanted.upstream_sockets).clamp(min_sockets, room - min_links - open_files);
    Ok(FdCounts {
        links: (room - open_files - upstream_sockets).min(wanted.links),
        open_files,
        upstream_sockets,
    })
}

/// What a server serves. `Front` serves clients over QUIC and TCP, and `Backend` serves a `Router` behind
/// `nakd --upstream`, whose links are the sockets of the gateway over TCP or a `unix:` path.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum ServerRole {
    Front,
    Backend,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
struct FdCounts {
    links: usize,
    open_files: usize,
    upstream_sockets: usize,
}

#[cfg(test)]
mod tests;
