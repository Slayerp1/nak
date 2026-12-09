//! Sans-IO HTTP/1.1 client layer of an `https` GET, with the request, the head through `httparse` and our body framing.
//! It reads bytes that a caller hands it, so the blocking updater thread and a `mio` loop share every limit below.

use std::{fmt, mem};

use super::address::{Host, parse_authority, strip_scheme};
use crate::APP_VERSION;

pub const MAX_HEAD_BYTES: usize = 64 * 1024;
pub const MAX_HEADERS: usize = 128;
pub const MAX_CHUNK_LINE_BYTES: usize = 1024;
pub const MAX_EXTENSION_BYTES: usize = 16 * 1024;
pub const MAX_TRAILER_BYTES: usize = 16 * 1024;
const HTTPS_SCHEME: &str = "https://";
const HTTP_SCHEME: &str = "http://";
const HTTPS_PORT: u16 = 443;
const CHUNK_END: &[u8] = b"\r\n";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HttpsUrl {
    host: Host,
    port: u16,
    target: String,
}

impl HttpsUrl {
    pub fn parse(text: &str) -> Result<Self, HttpError> {
        let rest = strip_https(text)?;
        let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        let (authority, target) = rest.split_at(end);
        let (host, port) = parse_authority(authority, text).map_err(|_| HttpError::BadLocation)?;
        Ok(Self {
            host,
            port: port.unwrap_or(HTTPS_PORT),
            target: build_target(target)?,
        })
    }

    pub fn join(&self, location: &[u8]) -> Result<Self, HttpError> {
        let text = std::str::from_utf8(location).map_err(|_| HttpError::BadLocation)?;
        if text.starts_with("//") {
            return Err(HttpError::BadLocation);
        }
        if text.starts_with('/') {
            return Ok(Self {
                host: self.host.clone(),
                port: self.port,
                target: build_target(text)?,
            });
        }
        Self::parse(text)
    }

    pub fn host(&self) -> &Host {
        &self.host
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn build_get_request(&self) -> Vec<u8> {
        format!(
            "GET {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: nak/{}\r\nAccept: */*\r\nAccept-Encoding: identity\r\n\
             Connection: close\r\n\r\n",
            self.target,
            self.format_authority(),
            APP_VERSION,
        )
        .into_bytes()
    }

    fn format_authority(&self) -> String {
        match self.port {
            HTTPS_PORT => self.host.to_string(),
            port => format!("{}:{port}", self.host),
        }
    }
}

impl fmt::Display for HttpsUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{HTTPS_SCHEME}{}{}", self.format_authority(), self.target)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResponseHead {
    pub status: u16,
    pub location: Option<Vec<u8>>,
    /// True for a body without a length that ends at the close of the connection, which a cut transfer ends too.
    pub is_close_delimited: bool,
}

#[rustfmt::skip]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResponseLimits {
    pub body_bytes       : u64,
    pub head_bytes       : usize,
    pub chunk_line_bytes : usize,
    pub extension_bytes  : usize,
    pub trailer_bytes    : usize,
}

impl ResponseLimits {
    pub fn for_body(body_bytes: u64) -> Self {
        Self {
            body_bytes,
            head_bytes: MAX_HEAD_BYTES,
            chunk_line_bytes: MAX_CHUNK_LINE_BYTES,
            extension_bytes: MAX_EXTENSION_BYTES,
            trailer_bytes: MAX_TRAILER_BYTES,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HttpError {
    BadLocation,
    InsecureLocation,
    HeadTooLarge,
    TooManyHeaders,
    BadHead,
    UnexpectedUpgrade,
    TwoLocations,
    BadTransferEncoding,
    TransferEncodingWithLength,
    BadContentLength,
    ConflictingContentLength,
    ChunkLineTooLong,
    BadChunkSize,
    ExtensionsTooLarge,
    BadChunkEnd,
    TrailersTooLarge,
    BadTrailers,
    BodyTooLarge,
    OutOfMemory,
    Truncated,
}

impl fmt::Display for HttpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::BadLocation => "invalid HTTPS redirect location",
            Self::InsecureLocation => "redirect target is not HTTPS",
            Self::HeadTooLarge => "response headers exceed the size limit",
            Self::TooManyHeaders => "response has too many headers",
            Self::BadHead => "invalid HTTP/1.1 response header",
            Self::UnexpectedUpgrade => "server unexpectedly switched protocols",
            Self::TwoLocations => "response contains duplicate Location headers",
            Self::BadTransferEncoding => "unsupported Transfer-Encoding header",
            Self::TransferEncodingWithLength => "response has both Transfer-Encoding and Content-Length",
            Self::BadContentLength => "invalid Content-Length header",
            Self::ConflictingContentLength => "response has conflicting Content-Length headers",
            Self::ChunkLineTooLong => "chunk size line exceeds the size limit",
            Self::BadChunkSize => "invalid chunk size in response",
            Self::ExtensionsTooLarge => "chunk extensions exceed the size limit",
            Self::BadChunkEnd => "malformed chunk terminator in response",
            Self::TrailersTooLarge => "response trailers exceed the size limit",
            Self::BadTrailers => "invalid trailer headers in response",
            Self::BodyTooLarge => "response body exceeds the expected size",
            Self::OutOfMemory => "response body does not fit in memory",
            Self::Truncated => "connection closed before the response finished",
        })
    }
}

impl std::error::Error for HttpError {}

#[rustfmt::skip]
pub struct ResponseReader {
    limits             : ResponseLimits,
    phase              : Phase,
    pending            : Vec<u8>,
    interim_head_bytes : usize,
    extension_bytes    : usize,
    scan               : BlankLineScan,
    head               : Option<ResponseHead>,
    body               : Vec<u8>,
}

impl ResponseReader {
    pub fn new(limits: ResponseLimits) -> Self {
        Self {
            limits,
            phase: Phase::Head,
            pending: Vec::new(),
            interim_head_bytes: 0,
            extension_bytes: 0,
            scan: BlankLineScan::default(),
            head: None,
            body: Vec::new(),
        }
    }

    /// Bytes after the end of the response, or after the head of a status other than 200, are dropped.
    pub fn push(&mut self, mut input: &[u8]) -> Result<(), HttpError> {
        while !input.is_empty() {
            input = match self.phase {
                Phase::Head => self.read_head(input)?,
                Phase::Fixed { remaining } => self.read_body(input, remaining, Phase::Done),
                Phase::UntilClose => self.read_until_close(input)?,
                Phase::ChunkSize => self.read_chunk_size(input)?,
                Phase::ChunkData { remaining } => self.read_body(input, remaining, Phase::ChunkEnd),
                Phase::ChunkEnd => self.read_chunk_end(input)?,
                Phase::Trailers => self.read_trailers(input)?,
                Phase::Done => return Ok(()),
            };
        }
        Ok(())
    }

    /// The end of the connection, which ends a body without a length and truncates every other phase.
    pub fn finish(&mut self) -> Result<(), HttpError> {
        match self.phase {
            Phase::UntilClose | Phase::Done => {
                self.phase = Phase::Done;
                Ok(())
            }
            _ => Err(HttpError::Truncated),
        }
    }

    pub fn take_response(&mut self) -> Option<(ResponseHead, Vec<u8>)> {
        if self.phase != Phase::Done {
            return None;
        }
        self.head.take().map(|head| (head, mem::take(&mut self.body)))
    }

    fn read_head<'a>(&mut self, input: &'a [u8]) -> Result<&'a [u8], HttpError> {
        let limit = self.limits.head_bytes;
        let scan_from = self.pending.len();
        let room = (limit - self.interim_head_bytes).saturating_sub(scan_from);
        self.pending.extend_from_slice(input.get(..room + 1).unwrap_or(input));
        let Some(end) = self.scan.find_end(&self.pending, scan_from, true) else {
            if self.pending.len() + self.interim_head_bytes > limit {
                return Err(HttpError::HeadTooLarge);
            }
            return Ok(&[]);
        };
        if end + self.interim_head_bytes > limit {
            return Err(HttpError::HeadTooLarge);
        }
        self.pending.truncate(end);
        let rest = input.get(end - scan_from..).unwrap_or_default();
        let mut headers = [httparse::EMPTY_HEADER; MAX_HEADERS];
        let mut response = httparse::Response::new(&mut headers);
        let status = match response.parse(&self.pending) {
            Ok(httparse::Status::Complete(used)) if used == end => response.code.ok_or(HttpError::BadHead)?,
            Err(httparse::Error::TooManyHeaders) => return Err(HttpError::TooManyHeaders),
            _ => return Err(HttpError::BadHead),
        };
        if status == 101 {
            return Err(HttpError::UnexpectedUpgrade);
        }
        if (100..200).contains(&status) {
            self.interim_head_bytes += end;
            self.pending.clear();
            self.scan = BlankLineScan::default();
            return Ok(rest);
        }
        let is_http_10 = response.version == Some(0);
        let fields = read_head_fields(response.headers, is_http_10)?;
        self.head = Some(ResponseHead {
            status,
            location: fields.location,
            is_close_delimited: fields.framing == Framing::UntilClose,
        });
        self.pending.clear();
        self.phase = match (status, fields.framing) {
            (200, Framing::Length(length)) if length > self.limits.body_bytes => return Err(HttpError::BodyTooLarge),
            (200, Framing::Length(0)) => Phase::Done,
            (200, Framing::Length(remaining)) => self.reserve_body(remaining, Phase::Fixed { remaining })?,
            (200, Framing::Chunked) => self.reserve_body(self.limits.body_bytes, Phase::ChunkSize)?,
            (200, Framing::UntilClose) => self.reserve_body(self.limits.body_bytes, Phase::UntilClose)?,
            _ => Phase::Done,
        };
        Ok(rest)
    }

    fn reserve_body(&mut self, bytes: u64, next: Phase) -> Result<Phase, HttpError> {
        let bytes = usize::try_from(bytes).map_err(|_| HttpError::OutOfMemory)?;
        self.body.try_reserve_exact(bytes).map_err(|_| HttpError::OutOfMemory)?;
        Ok(next)
    }

    fn read_body<'a>(&mut self, input: &'a [u8], remaining: u64, next: Phase) -> &'a [u8] {
        let count = usize::try_from(remaining).map_or(input.len(), |remaining| remaining.min(input.len()));
        let (taken, rest) = input.split_at(count);
        self.body.extend_from_slice(taken);
        let remaining = remaining - count as u64;
        self.phase = match (remaining, self.phase) {
            (0, _) => next,
            (remaining, Phase::Fixed { .. }) => Phase::Fixed { remaining },
            (remaining, _) => Phase::ChunkData { remaining },
        };
        rest
    }

    fn read_until_close<'a>(&mut self, input: &'a [u8]) -> Result<&'a [u8], HttpError> {
        if (self.body.len() + input.len()) as u64 > self.limits.body_bytes {
            return Err(HttpError::BodyTooLarge);
        }
        self.body.extend_from_slice(input);
        Ok(&[])
    }

    fn read_chunk_size<'a>(&mut self, input: &'a [u8]) -> Result<&'a [u8], HttpError> {
        let limit = self.limits.chunk_line_bytes;
        let Some(newline) = memchr::memchr(b'\n', input) else {
            self.pending.extend_from_slice(input.get(..limit + 1).unwrap_or(input));
            if self.pending.len() > limit {
                return Err(HttpError::ChunkLineTooLong);
            }
            return Ok(&[]);
        };
        let (line, rest) = input.split_at(newline + 1);
        if self.pending.len() + line.len() > limit {
            return Err(HttpError::ChunkLineTooLong);
        }
        self.pending.extend_from_slice(line);
        if !self.pending.first().is_some_and(u8::is_ascii_hexdigit) {
            return Err(HttpError::BadChunkSize);
        }
        let size = match httparse::parse_chunk_size(&self.pending) {
            Ok(httparse::Status::Complete((used, size))) if used == self.pending.len() => size,
            _ => return Err(HttpError::BadChunkSize),
        };
        // @SECURITY Every byte of a size line past its digits counts toward the total, the spaces that httparse takes
        // before the line end too, so framing cannot pull many times the body through the reader
        let line = (self.pending.strip_suffix(b"\r\n"))
            .or_else(|| self.pending.strip_suffix(b"\n"))
            .unwrap_or(&self.pending);
        self.extension_bytes += line.iter().skip_while(|byte| byte.is_ascii_hexdigit()).count();
        if self.extension_bytes > self.limits.extension_bytes {
            return Err(HttpError::ExtensionsTooLarge);
        }
        self.pending.clear();
        if size == 0 {
            self.scan = BlankLineScan::default();
            self.phase = Phase::Trailers;
            return Ok(rest);
        }
        if (self.body.len() as u64).saturating_add(size) > self.limits.body_bytes {
            return Err(HttpError::BodyTooLarge);
        }
        self.phase = Phase::ChunkData { remaining: size };
        Ok(rest)
    }

    fn read_chunk_end<'a>(&mut self, input: &'a [u8]) -> Result<&'a [u8], HttpError> {
        let needed = CHUNK_END.len() - self.pending.len();
        let (taken, rest) = input.split_at(needed.min(input.len()));
        self.pending.extend_from_slice(taken);
        if self.pending.len() < CHUNK_END.len() {
            return Ok(rest);
        }
        if self.pending != CHUNK_END {
            return Err(HttpError::BadChunkEnd);
        }
        self.pending.clear();
        self.phase = Phase::ChunkSize;
        Ok(rest)
    }

    fn read_trailers<'a>(&mut self, input: &'a [u8]) -> Result<&'a [u8], HttpError> {
        let limit = self.limits.trailer_bytes;
        let scan_from = self.pending.len();
        let room = limit.saturating_sub(scan_from);
        self.pending.extend_from_slice(input.get(..room + 1).unwrap_or(input));
        let Some(end) = self.scan.find_end(&self.pending, scan_from, false) else {
            if self.pending.len() > limit {
                return Err(HttpError::TrailersTooLarge);
            }
            return Ok(&[]);
        };
        if end > limit {
            return Err(HttpError::TrailersTooLarge);
        }
        self.pending.truncate(end);
        let mut fields = [httparse::EMPTY_HEADER; MAX_HEADERS];
        match httparse::parse_headers(&self.pending, &mut fields) {
            Ok(httparse::Status::Complete((used, _))) if used == end => {}
            Err(httparse::Error::TooManyHeaders) => return Err(HttpError::TooManyHeaders),
            _ => return Err(HttpError::BadTrailers),
        }
        self.pending.clear();
        self.phase = Phase::Done;
        Ok(&[])
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Head,
    Fixed { remaining: u64 },
    UntilClose,
    ChunkSize,
    ChunkData { remaining: u64 },
    ChunkEnd,
    Trailers,
    Done,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Framing {
    Length(u64),
    Chunked,
    UntilClose,
}

struct HeadFields {
    framing: Framing,
    location: Option<Vec<u8>>,
}

#[derive(Default)]
struct BlankLineScan {
    line_start: usize,
    has_text: bool,
}

impl BlankLineScan {
    fn find_end(&mut self, bytes: &[u8], from: usize, needs_text: bool) -> Option<usize> {
        for offset in memchr::memchr_iter(b'\n', bytes.get(from..)?) {
            let newline = from + offset;
            let line = bytes.get(self.line_start..newline)?;
            let is_blank = line.is_empty() || line == b"\r";
            if is_blank && (self.has_text || !needs_text) {
                return Some(newline + 1);
            }
            self.has_text |= !is_blank;
            self.line_start = newline + 1;
        }
        None
    }
}

fn read_head_fields(headers: &[httparse::Header<'_>], is_http_10: bool) -> Result<HeadFields, HttpError> {
    let mut is_chunked = false;
    let mut length = None;
    let mut location = None;
    for header in headers {
        if header.name.eq_ignore_ascii_case("transfer-encoding") {
            if is_chunked || is_http_10 || !header.value.trim_ascii().eq_ignore_ascii_case(b"chunked") {
                return Err(HttpError::BadTransferEncoding);
            }
            is_chunked = true;
        } else if header.name.eq_ignore_ascii_case("content-length") {
            for item in header.value.split(|&byte| byte == b',') {
                let value = parse_length(item.trim_ascii())?;
                if length.is_some_and(|length| length != value) {
                    return Err(HttpError::ConflictingContentLength);
                }
                length = Some(value);
            }
        } else if header.name.eq_ignore_ascii_case("location") {
            if location.is_some() {
                return Err(HttpError::TwoLocations);
            }
            location = Some(header.value.trim_ascii().to_vec());
        }
    }
    let framing = match (is_chunked, length) {
        (true, Some(_)) => return Err(HttpError::TransferEncodingWithLength),
        (true, None) => Framing::Chunked,
        (false, Some(length)) => Framing::Length(length),
        (false, None) => Framing::UntilClose,
    };
    Ok(HeadFields { framing, location })
}

fn parse_length(digits: &[u8]) -> Result<u64, HttpError> {
    if digits.is_empty() {
        return Err(HttpError::BadContentLength);
    }
    digits.iter().try_fold(0_u64, |length, &digit| {
        if !digit.is_ascii_digit() {
            return Err(HttpError::BadContentLength);
        }
        (length.checked_mul(10))
            .and_then(|length| length.checked_add(u64::from(digit - b'0')))
            .ok_or(HttpError::BadContentLength)
    })
}

fn strip_https(text: &str) -> Result<&str, HttpError> {
    if let Some(rest) = strip_scheme(text, HTTPS_SCHEME) {
        return Ok(rest);
    }
    match strip_scheme(text, HTTP_SCHEME) {
        Some(_) => Err(HttpError::InsecureLocation),
        None => Err(HttpError::BadLocation),
    }
}

/// The path and query of a request line, which holds visible ASCII only so a location cannot add a line.
fn build_target(path_and_query: &str) -> Result<String, HttpError> {
    let target = path_and_query.split('#').next().unwrap_or_default();
    if !target.bytes().all(|byte| byte.is_ascii_graphic()) {
        return Err(HttpError::BadLocation);
    }
    Ok(match target.starts_with('/') {
        true => target.to_owned(),
        false => format!("/{target}"),
    })
}

#[cfg(any(test, fuzzing))]
pub(crate) mod fuzz;
#[cfg(test)]
mod tests;
