//! The blocking HTTPS GET of the updater thread, over sockets to public addresses with the certificate check of the system.
//! Every read and write of a socket counts toward the deadline of a check and the stall rule of a download.

use std::cell::Cell;
use std::fmt;
use std::io::{self, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::time::{Duration, Instant};

use miniz_oxide::inflate::stream::{InflateState, inflate};
use miniz_oxide::{DataFormat, MZFlush, MZStatus};
use nak_abi::update::{MAX_CHANGELOG_BYTES, MAX_UPDATE_MANIFEST_BYTES, ReleaseVersion, UpdateTarget};
use rustls::crypto::ring::default_provider;
use rustls::{CertificateError, ClientConfig, ClientConnection, StreamOwned};
use rustls_pki_types::ServerName;
use rustls_platform_verifier::BuilderVerifierExt;
use sha2::{Digest, Sha256};

use crate::net::{Host, HttpError, HttpsUrl, ResponseHead, ResponseLimits, ResponseReader, is_globally_reachable};

pub(crate) const MANIFEST_URL: &str = "https://github.com/nak-labs/nak/releases/latest/download/update-v1";
pub(crate) const RELEASE_DOWNLOAD_URL: &str = "https://github.com/nak-labs/nak/releases/download";
const MAX_REDIRECTS: usize = 5;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const IO_TIMEOUT: Duration = Duration::from_secs(20);
const CHECK_DEADLINE: Duration = Duration::from_secs(60);
const STALL_WINDOW: Duration = Duration::from_secs(30);
const STALL_MIN_BYTES: u64 = 64 * 1024;
const READ_BUFFER_BYTES: usize = 16 * 1024;

#[derive(Debug)]
pub(crate) enum FetchError {
    Tls(rustls::Error),
    InvalidServerName,
    Resolve(io::Error),
    NoPublicAddress,
    Connect(io::Error),
    Io(io::Error),
    Http(HttpError),
    Status(u16),
    MissingLocation,
    TooManyRedirects,
    Timeout,
    Stalled,
    WrongSize,
    WrongHash,
    NotZlib,
    InflatesPastSize,
    InflatesShortOfSize,
    BytesAfterStream,
    OutOfMemory,
    ChangelogNotUtf8,
}

impl FetchError {
    /// Whether the downloaded file differs from the target the manifest signed. TLS covers the transfer, so the
    /// asset on GitHub holds these bytes and a retry of the same manifest downloads them again.
    pub(crate) fn is_bad_download(&self) -> bool {
        matches!(
            self,
            Self::WrongSize
                | Self::WrongHash
                | Self::NotZlib
                | Self::InflatesPastSize
                | Self::InflatesShortOfSize
                | Self::BytesAfterStream
                | Self::Http(HttpError::BodyTooLarge)
        )
    }
}

impl fmt::Display for FetchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            // The names of a certificate for another host are a list the server chose, so they stay out of the page
            Self::Tls(rustls::Error::InvalidCertificate(
                CertificateError::NotValidForName | CertificateError::NotValidForNameContext { .. },
            )) => f.write_str("TLS error: server certificate is not valid for this host"),
            Self::Tls(error) => write!(f, "TLS error: {error}"),
            Self::InvalidServerName => f.write_str("server host name is not valid for TLS"),
            Self::Resolve(error) => write!(f, "failed to resolve host: {error}"),
            Self::NoPublicAddress => f.write_str("server resolved only to private or reserved addresses"),
            Self::Connect(error) => write!(f, "failed to connect to server: {error}"),
            Self::Io(error) => write!(f, "connection error: {error}"),
            Self::Http(error) => error.fmt(f),
            Self::Status(status) => write!(f, "server returned HTTP {status}"),
            Self::MissingLocation => f.write_str("redirect response is missing a Location header"),
            Self::TooManyRedirects => write!(f, "too many redirects (more than {MAX_REDIRECTS})"),
            Self::Timeout => f.write_str("request timed out"),
            Self::Stalled => f.write_str("download stalled"),
            Self::WrongSize => f.write_str("downloaded file size does not match the signed manifest"),
            Self::WrongHash => f.write_str("downloaded file does not match its signed SHA-256"),
            Self::NotZlib => f.write_str("downloaded file is not a valid zlib stream"),
            Self::InflatesPastSize => f.write_str("downloaded file decompresses past its signed size"),
            Self::InflatesShortOfSize => f.write_str("downloaded file decompresses short of its signed size"),
            Self::BytesAfterStream => {
                f.write_str("downloaded file contains trailing bytes after the compressed stream")
            }
            Self::OutOfMemory => f.write_str("not enough memory to process the update"),
            Self::ChangelogNotUtf8 => f.write_str("update changelog is not valid UTF-8"),
        }
    }
}

impl std::error::Error for FetchError {}

impl From<HttpError> for FetchError {
    fn from(error: HttpError) -> Self {
        Self::Http(error)
    }
}

pub(crate) struct Pacer {
    clock: Box<dyn Fn() -> Instant>,
    rule: PaceRule,
}

impl Pacer {
    pub(crate) fn for_check(clock: Box<dyn Fn() -> Instant>) -> Self {
        let deadline = clock() + CHECK_DEADLINE;
        Self {
            clock,
            rule: PaceRule::Deadline(deadline),
        }
    }

    pub(crate) fn for_download(clock: Box<dyn Fn() -> Instant>) -> Self {
        let window = StallWindow {
            start: clock(),
            bytes: 0,
        };
        Self {
            clock,
            rule: PaceRule::Stall(Cell::new(window)),
        }
    }

    fn start_window(&self) {
        if let PaceRule::Stall(window) = &self.rule {
            window.set(StallWindow {
                start: (self.clock)(),
                bytes: 0,
            });
        }
    }

    /// The timeout of the next socket call, at most `cap` and at most what is left of the deadline. std refuses a zero
    /// timeout, so an ended deadline refuses here with one read of the clock.
    fn find_timeout(&self, cap: Duration) -> Result<Duration, PaceRefusal> {
        let now = (self.clock)();
        self.check_at(now, 0)?;
        match self.rule {
            PaceRule::Deadline(deadline) => Ok(deadline.saturating_duration_since(now).min(cap)),
            PaceRule::Stall(_) => Ok(cap),
        }
    }

    fn record(&self, bytes: usize) -> Result<(), PaceRefusal> {
        self.check_at((self.clock)(), bytes)
    }

    fn check_at(&self, now: Instant, bytes: usize) -> Result<(), PaceRefusal> {
        match &self.rule {
            PaceRule::Deadline(deadline) if now >= *deadline => Err(PaceRefusal::Timeout),
            PaceRule::Deadline(_) => Ok(()),
            PaceRule::Stall(cell) => {
                let mut window = cell.get();
                window.bytes += bytes as u64;
                if now.saturating_duration_since(window.start) >= STALL_WINDOW {
                    if window.bytes < STALL_MIN_BYTES {
                        return Err(PaceRefusal::Stalled);
                    }
                    window = StallWindow { start: now, bytes: 0 };
                }
                cell.set(window);
                Ok(())
            }
        }
    }
}

pub(crate) trait TimedSocket: Read + Write {
    fn set_timeouts(&self, timeout: Duration) -> io::Result<()>;
}

impl TimedSocket for TcpStream {
    fn set_timeouts(&self, timeout: Duration) -> io::Result<()> {
        self.set_read_timeout(Some(timeout))?;
        self.set_write_timeout(Some(timeout))
    }
}

/// The socket of one connected hop, which starts the stall window again when it is made.
pub(crate) struct PacedSocket<'p, S> {
    socket: S,
    pacer: &'p Pacer,
}

impl<'p, S: TimedSocket> PacedSocket<'p, S> {
    pub(crate) fn new(socket: S, pacer: &'p Pacer) -> Self {
        pacer.start_window();
        Self { socket, pacer }
    }
}

impl<S: TimedSocket> Read for PacedSocket<'_, S> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.socket.set_timeouts(self.pacer.find_timeout(IO_TIMEOUT)?)?;
        let count = self.socket.read(buf)?;
        self.pacer.record(count)?;
        Ok(count)
    }
}

impl<S: TimedSocket> Write for PacedSocket<'_, S> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.socket.set_timeouts(self.pacer.find_timeout(IO_TIMEOUT)?)?;
        self.socket.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.socket.flush()
    }
}

pub(crate) fn build_tls_config() -> Result<Arc<ClientConfig>, FetchError> {
    let config = ClientConfig::builder_with_provider(Arc::new(default_provider()))
        .with_safe_default_protocol_versions()
        .map_err(FetchError::Tls)?
        .with_platform_verifier()
        .map_err(FetchError::Tls)?
        .with_no_client_auth();
    Ok(Arc::new(config))
}

/// The bytes of `update-v1` of the latest release, before any check of its signature.
pub(crate) fn fetch_manifest<R: Read>(
    open: impl FnMut(&HttpsUrl, &[u8]) -> Result<R, FetchError>,
    manifest_url: &str,
) -> Result<Vec<u8>, FetchError> {
    let limits = ResponseLimits::for_body(MAX_UPDATE_MANIFEST_BYTES as u64);
    let (_, body) = get_following_redirects(open, HttpsUrl::parse(manifest_url)?, limits)?;
    Ok(body)
}

pub(crate) fn download_target<R: Read>(
    open: impl FnMut(&HttpsUrl, &[u8]) -> Result<R, FetchError>,
    download_url: &str,
    version: ReleaseVersion,
    target: &UpdateTarget<'_>,
) -> Result<Vec<u8>, FetchError> {
    let url = HttpsUrl::parse(&format!("{download_url}/v{version}/nak-{}.zlib", target.triple))?;
    let limits = ResponseLimits::for_body(u64::from(target.compressed_bytes));
    let (head, zlib) = get_following_redirects(open, url, limits)?;
    // A body without a length that ends short of the signed size is a transfer the network cut, which a retry fetches
    // whole, so it does not count as a file that differs from its signed target
    if head.is_close_delimited && (zlib.len() as u64) < u64::from(target.compressed_bytes) {
        return Err(FetchError::Http(HttpError::Truncated));
    }
    check_download(&zlib, target)
}

pub(crate) fn open_hop<'p>(
    config: &Arc<ClientConfig>,
    pacer: &'p Pacer,
    url: &HttpsUrl,
    request: &[u8],
) -> Result<StreamOwned<ClientConnection, PacedSocket<'p, TcpStream>>, FetchError> {
    pacer.start_window();
    let name = ServerName::try_from(url.host().format_server_name()).map_err(|_| FetchError::InvalidServerName)?;
    let addresses = resolve_public_addresses(url.host())?;
    let socket = connect_first(&addresses, url.port(), pacer)?;
    socket.set_nodelay(true).map_err(FetchError::Io)?;
    let connection = ClientConnection::new(Arc::clone(config), name).map_err(FetchError::Tls)?;
    let mut stream = StreamOwned::new(connection, PacedSocket::new(socket, pacer));
    stream.write_all(request).map_err(map_io_error)?;
    stream.flush().map_err(map_io_error)?;
    Ok(stream)
}

/// The sha256 runs before the inflate, so the inflate reads only bytes the signature covers.
pub(crate) fn check_download(zlib: &[u8], target: &UpdateTarget<'_>) -> Result<Vec<u8>, FetchError> {
    if zlib.len() as u64 != u64::from(target.compressed_bytes) {
        return Err(FetchError::WrongSize);
    }
    if Sha256::digest(zlib).as_slice() != target.sha256.as_slice() {
        return Err(FetchError::WrongHash);
    }
    let size = target.inflated_bytes as usize;
    let inflated = inflate_within(zlib, size)?;
    if inflated.len() != size {
        return Err(FetchError::InflatesShortOfSize);
    }
    Ok(inflated)
}

/// The changelog of a manifest whose signature passed, inflated under its limit.
pub(crate) fn inflate_changelog(zlib: &[u8]) -> Result<String, FetchError> {
    String::from_utf8(inflate_within(zlib, MAX_CHANGELOG_BYTES)?).map_err(|_| FetchError::ChangelogNotUtf8)
}

fn get_following_redirects<R: Read>(
    mut open: impl FnMut(&HttpsUrl, &[u8]) -> Result<R, FetchError>,
    mut url: HttpsUrl,
    limits: ResponseLimits,
) -> Result<(ResponseHead, Vec<u8>), FetchError> {
    let mut buffer = vec![0; READ_BUFFER_BYTES];
    for _ in 0..=MAX_REDIRECTS {
        let mut stream = open(&url, &url.build_get_request())?;
        let mut reader = ResponseReader::new(limits);
        let (head, body) = loop {
            if let Some(response) = reader.take_response() {
                break response;
            }
            match stream.read(&mut buffer) {
                Ok(0) => reader.finish()?,
                Ok(count) => reader.push(&buffer[..count])?,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(map_io_error(error)),
            }
        };
        match (head.status, &head.location) {
            (200, _) => return Ok((head, body)),
            (301 | 302 | 303 | 307 | 308, Some(location)) => url = url.join(location)?,
            (301 | 302 | 303 | 307 | 308, None) => return Err(FetchError::MissingLocation),
            (status, _) => return Err(FetchError::Status(status)),
        }
    }
    Err(FetchError::TooManyRedirects)
}

/// One DNS lookup for a name, and the same filter for a name and a literal.
fn resolve_public_addresses(host: &Host) -> Result<Vec<IpAddr>, FetchError> {
    let resolved: Vec<IpAddr> = match host {
        Host::Ip(ip) => vec![*ip],
        Host::Name(name) => (name.as_str(), 0)
            .to_socket_addrs()
            .map_err(FetchError::Resolve)?
            .map(|address| address.ip())
            .collect(),
    };
    let mut addresses: Vec<IpAddr> = resolved
        .into_iter()
        .filter(|&ip| is_globally_reachable(ip))
        .map(|ip| ip.to_canonical())
        .collect();
    addresses.sort_by_key(IpAddr::is_ipv6);
    addresses.dedup();
    match addresses.is_empty() {
        true => Err(FetchError::NoPublicAddress),
        false => Ok(addresses),
    }
}

fn connect_first(addresses: &[IpAddr], port: u16, pacer: &Pacer) -> Result<TcpStream, FetchError> {
    let mut last_error = io::ErrorKind::NotFound.into();
    for &ip in addresses {
        let timeout = pacer.find_timeout(CONNECT_TIMEOUT)?;
        match TcpStream::connect_timeout(&SocketAddr::new(ip, port), timeout) {
            Ok(socket) => return Ok(socket),
            Err(error) => last_error = error,
        }
    }
    Err(FetchError::Connect(last_error))
}

fn map_io_error(error: io::Error) -> FetchError {
    if let Some(refusal) = error.get_ref().and_then(|inner| inner.downcast_ref::<PaceRefusal>()) {
        return FetchError::from(*refusal);
    }
    if let Some(tls) = error.get_ref().and_then(|inner| inner.downcast_ref::<rustls::Error>()) {
        return FetchError::Tls(tls.clone());
    }
    match error.kind() {
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => FetchError::Timeout,
        _ => FetchError::Io(error),
    }
}

/// The inflate fails at the first byte past `max_bytes` and on bytes after the zlib stream.
fn inflate_within(zlib: &[u8], max_bytes: usize) -> Result<Vec<u8>, FetchError> {
    let mut inflated = Vec::new();
    inflated
        .try_reserve_exact(max_bytes)
        .map_err(|_| FetchError::OutOfMemory)?;
    inflated.resize(max_bytes, 0);
    let mut state = InflateState::new_boxed(DataFormat::Zlib);
    let mut input = zlib;
    let mut written = 0;
    loop {
        let mut past_end = [0_u8; 1];
        let output = match inflated.get_mut(written..) {
            Some(rest) if !rest.is_empty() => rest,
            _ => &mut past_end,
        };
        let step = inflate(&mut state, input, output, MZFlush::None);
        if written == max_bytes && step.bytes_written > 0 {
            return Err(FetchError::InflatesPastSize);
        }
        input = input.get(step.bytes_consumed..).unwrap_or_default();
        written += step.bytes_written;
        match step.status {
            Ok(MZStatus::StreamEnd) => break,
            Ok(_) if step.bytes_consumed + step.bytes_written > 0 => {}
            _ => return Err(FetchError::NotZlib),
        }
    }
    if !input.is_empty() {
        return Err(FetchError::BytesAfterStream);
    }
    inflated.truncate(written);
    Ok(inflated)
}

enum PaceRule {
    Deadline(Instant),
    Stall(Cell<StallWindow>),
}

#[derive(Clone, Copy)]
struct StallWindow {
    start: Instant,
    bytes: u64,
}

/// The pacer travels inside an `io::Error` through rustls, and `map_io_error` takes it out again.
#[derive(Clone, Copy, Debug)]
enum PaceRefusal {
    Timeout,
    Stalled,
}

impl fmt::Display for PaceRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        FetchError::from(*self).fmt(f)
    }
}

impl std::error::Error for PaceRefusal {}

impl From<PaceRefusal> for io::Error {
    fn from(refusal: PaceRefusal) -> Self {
        io::Error::new(io::ErrorKind::TimedOut, refusal)
    }
}

impl From<PaceRefusal> for FetchError {
    fn from(refusal: PaceRefusal) -> Self {
        match refusal {
            PaceRefusal::Timeout => Self::Timeout,
            PaceRefusal::Stalled => Self::Stalled,
        }
    }
}

#[cfg(test)]
mod tests;
