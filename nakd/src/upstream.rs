//! App-scoped upstream gateway parsing, prefix matching, request encoding, and response framing for `nakd`.
//! Encodes forwarded `nak/1` requests with gateway metadata, reads that metadata back on the listener of a `Router`
//! served as a backend, and tracks finite, capped, and streaming response lengths.
#![forbid(unsafe_code)]

use std::fmt;
use std::fmt::Write as _;
use std::net::{IpAddr, SocketAddr};
use std::path::Path;
#[cfg(unix)]
use std::path::PathBuf;
use std::str;

use bytes::{BufMut, Bytes, BytesMut};

use nak_abi::nak_file::NAK_FILE_SUFFIX;
use nak_abi::wire::{
    MAX_ROUTE_BYTES, META_PAIR_PREFIX_BYTES, MetaPairs, NAK_KEY_PREFIX, NAK1_WIRE_VERSION, RequestHeader,
    ResponseHeader, WireError, is_valid_slug, validate_response_header,
};
use nak_pack::site::{ROOT_STEM, is_safe_segment};

use crate::catalog::Catalog;
use crate::router::Router;
use crate::static_files::{HiddenFolder, StaticFolder};

pub(crate) const PAST_BODY_TEXT: &str = "a byte past the end of the response body";
const SKIPPED_PREFIX: &str = "warning: Skipped ";
const REQUEST_BYTES: usize = size_of::<RequestHeader>();
const RESPONSE_BYTES: usize = size_of::<ResponseHeader>();
const MAX_READ_BYTES: usize = 64 * 1024;
const CLIENT_IP_KEY: &[u8] = b"nak-client-ip";
const EARLY_DATA_KEY: &[u8] = b"nak-early-data";
const UNIX_SCHEME: &str = "unix:";
const ADDRESS_FORMS: &str = "an IP address with a port (127.0.0.1:9001 or [::1]:9001) or unix:/absolute/path";
const UPSTREAM_FLAG: &str = "--upstream";
const LISTEN_FLAG: &str = "--listen";

#[derive(Default)]
pub(crate) struct Upstreams {
    entries: Vec<Upstream>,
}

impl Upstreams {
    pub(crate) fn parse(
        texts: &[String],
        static_texts: &[String],
        catalog: &Catalog,
        single_file: Option<&Path>,
        notices: &[String],
    ) -> Result<Self, String> {
        let mut entries: Vec<Upstream> = Vec::with_capacity(texts.len());
        for text in texts {
            let upstream = parse_upstream(text)?;
            if catalog.find_app(upstream.slug.as_bytes()).is_none() {
                let file = match &*upstream.slug {
                    "" => format!("{ROOT_STEM}{NAK_FILE_SUFFIX}"),
                    slug => format!("{slug}{NAK_FILE_SUFFIX}"),
                };
                if let Some(reason) = find_skip_reason(notices, &file) {
                    return Err(format!(
                        "--upstream '{text}' sends requests of {}, and {file} in the served folder was skipped, {reason}",
                        format_app(&upstream.slug)
                    ));
                }
                if upstream.slug.is_empty() {
                    return Err(format!(
                        "--upstream '{text}' sends requests of the root app, which needs index.nak in the served folder"
                    ));
                }
                let mut error = format!(
                    "--upstream '{text}' sends requests of the app '{}', which needs {}.nak in the served folder",
                    upstream.slug, upstream.slug
                );
                if let Some(file) = single_file {
                    let _ = write!(error, ", and {} is served as the root app", file.display());
                }
                return Err(error);
            }
            if entries.iter().any(|other| other.slug == upstream.slug) {
                return Err(format!(
                    "{} has two --upstream flags, and an app has one upstream",
                    format_app(&upstream.slug)
                ));
            }
            entries.push(upstream);
        }
        for text in static_texts {
            let (slug, prefix) = parse_static(text)?;
            let Some(upstream) = entries
                .iter_mut()
                .find(|upstream| *upstream.slug == *slug && upstream.prefix.is_none())
            else {
                let form = if slug.is_empty() {
                    "<addr>".to_owned()
                } else {
                    format!("{slug}=<addr>")
                };
                return Err(format!(
                    "--static '{text}' needs --upstream {form} without a prefix, and without one the files of {} are served already",
                    format_app(slug)
                ));
            };
            if catalog
                .find_app(slug.as_bytes())
                .is_some_and(|app| app.files.is_one_file())
            {
                return Err(format!(
                    "--static '{text}' names a prefix of {}, a one file whose assets answer from the file ahead of its upstream, and the prefix would not add a file and would keep the other paths under it from the upstream",
                    format_app(slug)
                ));
            }
            let overlap = upstream
                .statics
                .iter()
                .find(|other| is_under_prefix(other, prefix) || is_under_prefix(prefix, other));
            if let Some(other) = overlap {
                return Err(format!(
                    "--static '{text}' overlaps the prefix '{other}' of {}, and a path of an app is served by one --static",
                    format_app(slug)
                ));
            }
            upstream.statics.push(prefix.into());
        }
        Ok(Self { entries })
    }

    pub(crate) fn validate_mounts(&self, router: &Router) -> Result<(), String> {
        match self.entries.iter().find(|upstream| router.has_mount(&upstream.slug)) {
            Some(upstream) => Err(format!(
                "{} has a Router mount and an --upstream, and an app has one of them",
                format_app(&upstream.slug)
            )),
            None => Ok(()),
        }
    }

    /// Builds the folders hidden by configured upstreams, `<dir>/<slug>/<prefix>` for prefixed entries and
    /// `<dir>/<slug>` for unprefixed entries on slugs other than the root app.
    pub(crate) fn collect_hidden_folders(&self, files_folder: &Path) -> Vec<HiddenFolder> {
        self.entries
            .iter()
            .filter_map(|upstream| {
                let mut path = files_folder.to_owned();
                if !upstream.slug.is_empty() {
                    path.push(upstream.slug.as_ref());
                }
                match &upstream.prefix {
                    Some(prefix) => {
                        for segment in prefix[1..].split('/') {
                            // A segment such as `c:x` parses as a drive on Windows, where `push` replaces the path and
                            // a folder of that name cannot exist
                            if Path::new(segment).file_name() != Some(segment.as_ref()) {
                                return None;
                            }
                            path.push(segment);
                        }
                    }
                    None if upstream.slug.is_empty() => return None,
                    None => {}
                }
                Some(HiddenFolder {
                    slug: upstream.slug.clone(),
                    folder: path,
                })
            })
            .collect()
    }

    pub(crate) fn collect_static_folders(&self, files_folder: &Path) -> Vec<StaticFolder> {
        let mut folders = Vec::new();
        for upstream in &self.entries {
            let mut app_folder = files_folder.to_owned();
            if !upstream.slug.is_empty() {
                app_folder.push(upstream.slug.as_ref());
            }
            for prefix in &upstream.statics {
                let mut folder = app_folder.clone();
                folder.extend(prefix[1..].split('/'));
                folders.push(StaticFolder {
                    slug: upstream.slug.clone(),
                    prefix: prefix.clone(),
                    folder,
                });
            }
        }
        folders
    }

    pub(crate) fn find(&self, slug: &str, route: &str) -> Option<usize> {
        self.entries
            .iter()
            .position(|upstream| upstream.slug.as_ref() == slug && upstream.matches(route))
    }

    #[expect(clippy::indexing_slicing, reason = "an upstream index comes from find over entries")]
    pub(crate) fn address(&self, index: usize) -> &UpstreamAddress {
        &self.entries[index].address
    }

    pub(crate) fn count_addresses(&self) -> usize {
        let mut seen: Vec<&UpstreamAddress> = Vec::with_capacity(self.entries.len());
        for upstream in &self.entries {
            if !seen.contains(&&upstream.address) {
                seen.push(&upstream.address);
            }
        }
        seen.len()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum UpstreamAddress {
    Ip(SocketAddr),
    #[cfg(unix)]
    Unix(PathBuf),
}

impl fmt::Display for UpstreamAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ip(address) => write!(f, "{address}"),
            #[cfg(unix)]
            Self::Unix(path) => write!(f, "{UNIX_SCHEME}{}", path.display()),
        }
    }
}

#[rustfmt::skip]
pub(crate) struct ForwardedHead<'a> {
    pub(crate) wire_op      : u8,
    pub(crate) content_type : u16,
    pub(crate) path         : &'a str,
    pub(crate) meta         : &'a [u8],
    pub(crate) body_len     : u32,
    pub(crate) peer_ip      : IpAddr,
    pub(crate) is_early     : bool,
}

/// Encodes `[RequestHeader | path | metadata | gateway pairs]` once, with `slug_len = 0` and `flags = 0`. The gateway
/// pairs are `nak-client-ip`, and `nak-early-data` set to `1` on an early `QUERY`.
pub(crate) fn encode_request(head: &ForwardedHead<'_>) -> Bytes {
    let client_ip = head.peer_ip.to_canonical().to_string();
    let client_pair: (&[u8], &[u8]) = (CLIENT_IP_KEY, client_ip.as_bytes());
    let pairs: &[(&[u8], &[u8])] = if head.is_early {
        &[client_pair, (EARLY_DATA_KEY, b"1")]
    } else {
        &[client_pair]
    };
    let gateway_len: usize = pairs
        .iter()
        .map(|(key, value)| META_PAIR_PREFIX_BYTES + key.len() + value.len())
        .sum();
    let meta_len = head.meta.len() + gateway_len;
    let header = RequestHeader {
        wire_version: NAK1_WIRE_VERSION,
        wire_op: head.wire_op,
        flags: 0,
        content_type: head.content_type,
        slug_len: 0,
        path_len: head.path.len() as u16,
        meta_len: meta_len as u16,
        body_len: head.body_len,
    };
    let mut bytes = BytesMut::with_capacity(REQUEST_BYTES + head.path.len() + meta_len);
    bytes.put_slice(&header.to_le_bytes());
    bytes.put_slice(head.path.as_bytes());
    bytes.put_slice(head.meta);
    for (key, value) in pairs {
        bytes.put_u16_le(key.len() as u16);
        bytes.put_u16_le(value.len() as u16);
        bytes.put_slice(key);
        bytes.put_slice(value);
    }
    bytes.freeze()
}

pub(crate) struct GatewayPairs {
    pub(crate) client_ip: IpAddr,
    pub(crate) is_early: bool,
    pub(crate) client_len: usize,
}

/// Reads the gateway pairs of a forwarded metadata block that `validate_meta_bytes` passed. The pairs of the client
/// end at the first `nak-` key. A pair of the client after it, a second known key, an `nak-early-data` other than `1`
/// or a `nak-client-ip` that is missing or does not parse as an IP address returns `None`. Other `nak-` keys are
/// skipped.
pub(crate) fn parse_gateway_pairs(meta: &[u8]) -> Option<GatewayPairs> {
    let mut pairs = MetaPairs::new(meta);
    let mut client_len = None;
    let mut client_ip = None;
    let mut is_early = false;
    loop {
        let pair_start = meta.len() - pairs.rest().len();
        let Some(pair) = pairs.next() else {
            break;
        };
        let (key, value) = pair.ok()?;
        if key.starts_with(NAK_KEY_PREFIX) {
            client_len.get_or_insert(pair_start);
            match key {
                CLIENT_IP_KEY if client_ip.is_none() => {
                    client_ip = Some(str::from_utf8(value).ok()?.parse::<IpAddr>().ok()?);
                }
                EARLY_DATA_KEY if !is_early && value == b"1" => is_early = true,
                CLIENT_IP_KEY | EARLY_DATA_KEY => return None,
                _ => {}
            }
        } else if client_len.is_some() {
            return None;
        }
    }
    Some(GatewayPairs {
        client_ip: client_ip?,
        is_early,
        client_len: client_len.unwrap_or(meta.len()),
    })
}

// @SECURITY The routes read the client address from the pairs of the gateway, so a listener that another host reaches
// would let that host name any client address
pub(crate) fn parse_listen_address(text: &str) -> Result<UpstreamAddress, String> {
    if let Some(path) = text.strip_prefix(UNIX_SCHEME) {
        return parse_unix_address(LISTEN_FLAG, text, path);
    }
    match text.parse::<SocketAddr>() {
        Ok(address) if address.ip().to_canonical().is_loopback() => Ok(UpstreamAddress::Ip(address)),
        _ => Err(format!(
            "{LISTEN_FLAG} '{text}' is not a loopback address with its port, and the listener binds 127.0.0.1:<port>, [::1]:<port> or a unix: path, since its routes trust the client address that nakd sends"
        )),
    }
}

#[rustfmt::skip]
pub(crate) struct ResponseReader {
    head          : [u8; RESPONSE_BYTES],
    head_len      : usize,
    body_len_hint : u32,
    received      : usize,
    is_capped     : bool,
    max_body_len  : u32,
}

impl ResponseReader {
    pub(crate) fn new(max_body_len: u32) -> Self {
        Self {
            head: [0; RESPONSE_BYTES],
            head_len: 0,
            body_len_hint: 0,
            received: 0,
            is_capped: true,
            max_body_len,
        }
    }

    pub(crate) fn has_head(&self) -> bool {
        self.head_len == RESPONSE_BYTES
    }

    pub(crate) fn has_bytes(&self) -> bool {
        self.head_len > 0
    }

    pub(crate) fn head_bytes(&self) -> &[u8; RESPONSE_BYTES] {
        &self.head
    }

    /// The length of the next read. It is the rest of the head, then one byte past what the body may still hold, so
    /// the read that would pass its end finds the byte.
    pub(crate) fn read_len(&self) -> usize {
        if !self.has_head() {
            return RESPONSE_BYTES - self.head_len;
        }
        match self.find_remaining() {
            Some(remaining) => (remaining + 1).min(MAX_READ_BYTES),
            None => MAX_READ_BYTES,
        }
    }

    pub(crate) fn feed_head(&mut self, bytes: &[u8]) -> Option<Result<ResponseHeader, WireError>> {
        #[expect(
            clippy::indexing_slicing,
            reason = "read_len caps a read of the head at RESPONSE_BYTES - head_len"
        )]
        self.head[self.head_len..self.head_len + bytes.len()].copy_from_slice(bytes);
        self.head_len += bytes.len();
        if !self.has_head() {
            return None;
        }
        let header = ResponseHeader::from_le_bytes(&self.head);
        self.body_len_hint = header.body_len_hint;
        Some(validate_response_header(&header).map(|()| header))
    }

    pub(crate) fn lift_cap(&mut self) {
        self.is_capped = false;
    }

    pub(crate) fn is_capped(&self) -> bool {
        self.is_capped
    }

    pub(crate) fn is_body_done(&self) -> bool {
        self.has_head() && self.body_len_hint != u32::MAX && self.received == self.body_len_hint as usize
    }

    pub(crate) fn ends_on_eof(&self) -> bool {
        self.body_len_hint == u32::MAX
    }

    pub(crate) fn feed_body(&mut self, len: usize) -> BodyProgress {
        match self.find_remaining() {
            Some(remaining) if len > remaining => {
                if self.body_len_hint == u32::MAX {
                    BodyProgress::PastCap
                } else {
                    self.received += remaining;
                    BodyProgress::PastEnd { len: remaining }
                }
            }
            _ => {
                self.received += len;
                BodyProgress::Chunk {
                    len,
                    is_end: self.is_body_done(),
                }
            }
        }
    }

    fn find_remaining(&self) -> Option<usize> {
        if self.body_len_hint != u32::MAX {
            Some(self.body_len_hint as usize - self.received)
        } else if self.is_capped {
            Some(self.max_body_len as usize - self.received)
        } else {
            None
        }
    }
}

pub(crate) enum BodyProgress {
    Chunk { len: usize, is_end: bool },
    PastEnd { len: usize },
    PastCap,
}

/// Matches the path of `route` without its `?query`, byte for byte, when it equals `prefix` or continues it with `/`.
pub(crate) fn is_under_prefix(prefix: &str, route: &str) -> bool {
    let path = route.split_once('?').map_or(route, |(path, _)| path);
    path.strip_prefix(prefix)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

pub(crate) fn format_skip_notice(file: &str, reason: impl fmt::Display) -> String {
    format!("{SKIPPED_PREFIX}{file} ({reason})")
}

/// Extracts the skip reason for `file` from catalog notices, if `file` was skipped.
pub(crate) fn find_skip_reason<'a>(notices: &'a [String], file: &str) -> Option<&'a str> {
    notices.iter().find_map(|notice| {
        let (name, reason) = notice.strip_prefix(SKIPPED_PREFIX)?.split_once(" (")?;
        let is_file = if cfg!(windows) {
            name.eq_ignore_ascii_case(file)
        } else {
            name == file
        };
        is_file.then(|| reason.strip_suffix(')')).flatten()
    })
}

pub(crate) fn format_app_suffix(slug: &str) -> String {
    if slug.is_empty() {
        String::new()
    } else {
        format!(" of the app '{slug}'")
    }
}

pub(crate) fn format_app(slug: &str) -> String {
    if slug.is_empty() {
        "the root app".to_owned()
    } else {
        format!("the app '{slug}'")
    }
}

struct Upstream {
    slug: Box<str>,
    prefix: Option<Box<str>>,
    address: UpstreamAddress,
    statics: Vec<Box<str>>,
}

impl Upstream {
    fn matches(&self, route: &str) -> bool {
        match &self.prefix {
            Some(prefix) => is_under_prefix(prefix, route),
            None => !self.statics.iter().any(|prefix| is_under_prefix(prefix, route)),
        }
    }
}

fn parse_upstream(text: &str) -> Result<Upstream, String> {
    let (spec, address) = match text.split_once('=') {
        Some((spec, address)) => (Some(spec), address),
        None => (None, text),
    };
    let (slug, prefix) = match spec {
        None => ("", None),
        Some("") => {
            return Err(format!(
                "--upstream '{text}' names neither an app nor a prefix before '='"
            ));
        }
        Some(spec) if spec.starts_with('/') => ("", Some(spec)),
        Some(spec) => match spec.split_once(':') {
            Some((slug, prefix)) => (slug, Some(prefix)),
            None => (spec, None),
        },
    };
    if spec.is_some_and(|spec| !spec.starts_with('/')) {
        if slug.is_empty() {
            return Err(format!("--upstream '{text}' names an empty app before ':'"));
        }
        if !is_valid_slug(slug.as_bytes()) {
            return Err(format!(
                "--upstream '{text}' names the app '{slug}', and a slug holds a-z, 0-9, '-' and '_' up to 64 bytes"
            ));
        }
    }
    if let Some(prefix) = prefix
        && let Err(reason) = validate_prefix(prefix)
    {
        return Err(format!("--upstream '{text}' has the prefix '{prefix}', which {reason}"));
    }
    Ok(Upstream {
        slug: slug.into(),
        prefix: prefix.map(Into::into),
        address: parse_address(text, address)?,
        statics: Vec::new(),
    })
}

fn parse_static(text: &str) -> Result<(&str, &str), String> {
    let (slug, prefix) = match text.split_once(':') {
        _ if text.starts_with('/') => ("", text),
        Some((slug, prefix)) => (slug, prefix),
        None => {
            return Err(format!(
                "--static '{text}' names no prefix, and the flag takes /prefix or slug:/prefix"
            ));
        }
    };
    if text.starts_with(':') {
        return Err(format!("--static '{text}' names an empty app before ':'"));
    }
    if !slug.is_empty() && !is_valid_slug(slug.as_bytes()) {
        return Err(format!(
            "--static '{text}' names the app '{slug}', and a slug holds a-z, 0-9, '-' and '_' up to 64 bytes"
        ));
    }
    if let Err(reason) = validate_prefix(prefix) {
        return Err(format!("--static '{text}' has the prefix '{prefix}', which {reason}"));
    }
    if !prefix[1..].split('/').all(is_safe_segment) {
        return Err(format!(
            "--static '{text}' has the prefix '{prefix}', which holds a segment that the static reader refuses (a leading '.', a trailing '.' or space, ':', '~' or a device name)"
        ));
    }
    Ok((slug, prefix))
}

fn validate_prefix(prefix: &str) -> Result<(), &'static str> {
    let Some(rest) = prefix.strip_prefix('/') else {
        return Err("does not start with '/'");
    };
    if prefix.len() > MAX_ROUTE_BYTES {
        return Err("is longer than a route of 4096 bytes");
    }
    for segment in rest.split('/') {
        if segment.is_empty() {
            return Err("has an empty segment");
        }
        if matches!(segment, "." | "..") {
            return Err("has a '.' or '..' segment");
        }
        let has_refused_byte = segment
            .bytes()
            .any(|byte| byte <= 0x20 || matches!(byte, 0x7F | b'?' | b'#' | b'\\'));
        if has_refused_byte {
            return Err("holds a space, a control byte, '?', '#' or '\\'");
        }
    }
    Ok(())
}

fn parse_address(text: &str, address: &str) -> Result<UpstreamAddress, String> {
    if let Some(path) = address.strip_prefix(UNIX_SCHEME) {
        return parse_unix_address(UPSTREAM_FLAG, text, path);
    }
    let Ok(socket) = address.parse::<SocketAddr>() else {
        return Err(format!(
            "{UPSTREAM_FLAG} '{text}' has the address '{address}', and an upstream is {ADDRESS_FORMS}, since nakd does not resolve host names"
        ));
    };
    if socket.port() == 0 {
        return Err(format!(
            "{UPSTREAM_FLAG} '{text}' has port 0, and an upstream needs the port it listens on"
        ));
    }
    let ip = socket.ip().to_canonical();
    let is_broadcast = matches!(ip, IpAddr::V4(ip) if ip.is_broadcast());
    if ip.is_unspecified() || ip.is_multicast() || is_broadcast {
        return Err(format!(
            "{UPSTREAM_FLAG} '{text}' has the address {ip}, which is unspecified, multicast or broadcast"
        ));
    }
    Ok(UpstreamAddress::Ip(socket))
}

#[cfg(unix)]
fn parse_unix_address(flag: &str, text: &str, path: &str) -> Result<UpstreamAddress, String> {
    let path = Path::new(path);
    if !path.is_absolute() {
        return Err(format!(
            "{flag} '{text}' has a relative unix: path, and a socket path starts with '/'"
        ));
    }
    if std::os::unix::net::SocketAddr::from_pathname(path).is_err() {
        return Err(format!(
            "{flag} '{text}' has a unix: path that a socket address cannot hold (a NUL byte, or a length past the limit of this system)"
        ));
    }
    Ok(UpstreamAddress::Unix(path.to_owned()))
}

#[cfg(not(unix))]
fn parse_unix_address(flag: &str, text: &str, _path: &str) -> Result<UpstreamAddress, String> {
    Err(format!(
        "{flag} '{text}' has a unix: address, and this system does not support Unix sockets"
    ))
}

#[cfg(any(test, fuzzing))]
pub(crate) mod fuzz;
#[cfg(test)]
mod tests;
