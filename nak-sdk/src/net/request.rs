//! Request builder (`Request`, `req`, `encode_percent`) and Frame Arena serialization for `Query` and `Action`.

use core::fmt::{self, Write};

use nak_abi::queue::{MAX_TIMEOUT_MS, SQE_NO_0RTT, SQE_QUIC_ONLY};
use nak_abi::route::write_percent_encoded;
use nak_abi::wire::{
    MAX_ROUTE_BYTES, MAX_SQE_META_BYTES, MAX_SQE_META_PAIRS, TRANSPORT_ERR_INVALID_ARG, TRANSPORT_ERR_OUT_OF_MEMORY,
};
use nak_ui::TextPart;

use crate::{ArenaSink, ArenaWriter, locate, write_parts};

/// Slot hash of a request that broke a rule of length or count, below every hash of a written request.
pub(super) const INVALID_REQUEST_HASH: u64 = 1;
/// Slot hash of a request that did not fit the Frame Arena, below every hash of a written request.
pub(super) const FULL_ARENA_HASH: u64 = 2;
const MAX_PARAMS: usize = 32;
const LAST_RESERVED_HASH: u64 = FULL_ARENA_HASH;
const FNV64_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
const FNV64_PRIME: u64 = 0x0000_0100_0000_01b3;

/// Starts building a [`Request`] for `path` (an in-app route starting with `'/'`, up to 4096 bytes with query and
/// fragment), accepting a `&str`, a tuple of two to four parts such as `("/live/", photo)`, or `format_args!`. The
/// temporary `Arguments` of `format_args!` borrows only for its statement, so pass that `req(...)` inline to `fetch`,
/// `send`, or `open`.
pub fn req<'a>(path: impl PathSource<'a>) -> Request<'a> {
    Request {
        path: path.into_path(),
        params: [("", ""); MAX_PARAMS],
        param_count: 0,
        meta: [("", &[]); MAX_SQE_META_PAIRS],
        meta_count: 0,
        content_type: 0,
        timeout_ms: 0,
        flags: 0,
        is_invalid: false,
    }
}

/// Percent-encodes `text` for safe interpolation as a single path segment in `format_args!` (encoding `'/'`, `'?'`,
/// `'#'`, `'%'`, spaces, and non-ASCII bytes).
pub fn encode_percent(text: &str) -> impl fmt::Display + '_ {
    Encoded(text)
}

/// Builder holding the path, query parameters, metadata pairs, content type, timeout, and transport flags of a request.
#[derive(Clone, Copy)]
#[rustfmt::skip]
pub struct Request<'a> {
    path                    : Path<'a>,
    params                  : [(&'a str, &'a str); MAX_PARAMS],
    param_count             : usize,
    meta                    : [(&'a str, &'a [u8]); MAX_SQE_META_PAIRS],
    meta_count              : usize,
    pub(super) content_type : u16,
    pub(super) timeout_ms   : u32,
    pub(super) flags        : u16,
    is_invalid              : bool,
}

impl<'a> Request<'a> {
    /// Appends a percent-encoded `key=value` query parameter ahead of any `#fragment`, up to 32 parameters per request
    /// (`InvalidArg` past 32 or when the encoded route exceeds 4096 bytes).
    pub fn param(mut self, key: &'a str, value: &'a str) -> Self {
        let Some(param) = self.params.get_mut(self.param_count) else {
            self.is_invalid = true;
            return self;
        };
        *param = (key, value);
        self.param_count += 1;
        self
    }

    /// Appends a request metadata pair (`key` restricted to ASCII `a-z`, `0-9`, and `'-'`), up to 32 pairs and 4096
    /// packed bytes (`InvalidArg` when exceeded or malformed).
    pub fn meta(mut self, key: &'a str, value: &'a (impl AsRef<[u8]> + ?Sized)) -> Self {
        let Some(pair) = self.meta.get_mut(self.meta_count) else {
            self.is_invalid = true;
            return self;
        };
        *pair = (key, value.as_ref());
        self.meta_count += 1;
        self
    }

    /// Sets the `CONTENT_*` wire format tag for an [`super::Action`] request body (ignored when `body` is empty).
    pub fn content_type(mut self, content_type: u16) -> Self {
        self.content_type = content_type;
        self
    }

    /// Overrides the Host's 15 s default request timeout in milliseconds (`0` keeps the Host default, values above
    /// `120_000` clamp to 120 s).
    pub fn timeout_ms(mut self, timeout_ms: u32) -> Self {
        self.timeout_ms = timeout_ms.min(MAX_TIMEOUT_MS);
        self
    }

    /// Excludes a [`super::Query`] from `0-RTT` early data when replay must be prevented (`Action` requests omit
    /// `0-RTT` unconditionally).
    pub fn no_0rtt(mut self) -> Self {
        self.flags |= SQE_NO_0RTT;
        self
    }

    /// Requires QUIC transport. When the origin is on the TCP fallback, the Host waits up to 5 s for an in-progress
    /// or newly retried QUIC handshake (at most once every 10 s after a lost QUIC attempt) and otherwise fails with
    /// [`super::TransportError::QuicUnavailable`].
    pub fn quic_only(mut self) -> Self {
        self.flags |= SQE_QUIC_ONLY;
        self
    }

    /// Formats the path, query parameters, and packed metadata into the top of the Frame Arena and computes its hash.
    pub(super) fn write(&self, sink: &mut ArenaSink) -> Result<Written, WriteError> {
        if self.is_invalid {
            return Err(WriteError::Invalid);
        }
        let mut meta_len = 0usize;
        for (key, value) in self.meta_pairs() {
            if key.len() > usize::from(u16::MAX) || value.len() > usize::from(u16::MAX) {
                return Err(WriteError::Invalid);
            }
            meta_len += 4 + key.len() + value.len();
        }
        if meta_len > MAX_SQE_META_BYTES {
            return Err(WriteError::Invalid);
        }
        let mut writer = ArenaWriter {
            start: sink.low,
            end: sink.high.saturating_sub(crate::ELEMENT_BYTES).max(sink.low),
            written: 0,
        };
        self.write_path(&mut writer).map_err(|_| WriteError::Full)?;
        let path_len = writer.written;
        if path_len == 0 || path_len as usize > MAX_ROUTE_BYTES {
            return Err(WriteError::Invalid);
        }
        for (key, value) in self.meta_pairs() {
            writer
                .write_bytes(&(key.len() as u16).to_le_bytes())
                .map_err(|_| WriteError::Full)?;
            writer
                .write_bytes(&(value.len() as u16).to_le_bytes())
                .map_err(|_| WriteError::Full)?;
            writer.write_bytes(key.as_bytes()).map_err(|_| WriteError::Full)?;
            writer.write_bytes(value).map_err(|_| WriteError::Full)?;
        }
        let len = writer.written;
        sink.high -= len;
        // @SAFETY ArenaWriter kept both ranges inside the free part of the committed Frame Arena and copy tolerates
        // overlap
        let bytes = unsafe {
            core::ptr::copy(locate(sink.low), locate(sink.high), len as usize);
            core::slice::from_raw_parts(locate(sink.high), len as usize)
        };
        let mut hash = FNV64_OFFSET_BASIS;
        let head = [
            u32::from(self.flags),
            u32::from(self.content_type),
            self.timeout_ms,
            path_len,
            len - path_len,
        ];
        for word in head {
            hash = hash_bytes(hash, &word.to_le_bytes());
        }
        Ok(Written {
            path_offset: sink.high,
            path_len,
            meta_offset: if len == path_len { 0 } else { sink.high + path_len },
            meta_len: len - path_len,
            hash: hash_bytes(hash, bytes).max(LAST_RESERVED_HASH + 1),
        })
    }

    // Insert query parameters ahead of any `#fragment`, which the Host strips before sending on the wire
    fn write_path(&self, writer: &mut ArenaWriter) -> fmt::Result {
        match self.path {
            Path::Text(text) => writer.write_str(text)?,
            Path::Format(args) => writer.write_fmt(args)?,
            Path::Parts(parts) => write_parts(writer, &parts)?,
        }
        if self.param_count == 0 {
            return Ok(());
        }
        let path = writer.written_bytes_mut();
        let fragment_at = path.iter().position(|&byte| byte == b'#');
        let path_end = fragment_at.unwrap_or(path.len()) as u32;
        #[expect(clippy::indexing_slicing, reason = "path_end is at most path.len()")]
        let mut separator = if path[..path_end as usize].contains(&b'?') {
            '&'
        } else {
            '?'
        };
        let before = writer.written;
        for (key, value) in self.query_params() {
            writer.write_char(separator)?;
            write_percent_encoded(writer, key.as_bytes())?;
            writer.write_char('=')?;
            write_percent_encoded(writer, value.as_bytes())?;
            separator = '&';
        }
        if fragment_at.is_some() {
            #[expect(
                clippy::indexing_slicing,
                reason = "path_end lies within the bytes written before the parameters"
            )]
            writer.written_bytes_mut()[path_end as usize..].rotate_left((before - path_end) as usize);
        }
        Ok(())
    }

    #[expect(
        clippy::indexing_slicing,
        reason = "Request::meta adds a pair only while meta_count is below the length of meta"
    )]
    fn meta_pairs(&self) -> &[(&'a str, &'a [u8])] {
        &self.meta[..self.meta_count]
    }

    #[expect(
        clippy::indexing_slicing,
        reason = "Request::param adds a parameter only while param_count is below the length of params"
    )]
    fn query_params(&self) -> &[(&'a str, &'a str)] {
        &self.params[..self.param_count]
    }
}

/// Converts the path that [`req`] takes or a [`Request`] into a [`Request`] for `fetch`, `fetch_swr`, `send`, and `open`.
pub trait IntoRequest<'a> {
    /// Builds the [`Request`].
    fn into_request(self) -> Request<'a>;
}

impl<'a, P: PathSource<'a>> IntoRequest<'a> for P {
    fn into_request(self) -> Request<'a> {
        req(self)
    }
}

impl<'a> IntoRequest<'a> for Request<'a> {
    fn into_request(self) -> Request<'a> {
        self
    }
}

/// Path input accepted by [`req`] (`&str`, `format_args!`, or a tuple of two to four parts).
pub trait PathSource<'a> {
    #[doc(hidden)]
    fn into_path(self) -> Path<'a>;
}

impl<'a> PathSource<'a> for &'a str {
    fn into_path(self) -> Path<'a> {
        Path::Text(self)
    }
}

impl<'a> PathSource<'a> for fmt::Arguments<'a> {
    fn into_path(self) -> Path<'a> {
        Path::Format(self)
    }
}

impl<'a, A: Into<TextPart<'a>>, B: Into<TextPart<'a>>> PathSource<'a> for (A, B) {
    fn into_path(self) -> Path<'a> {
        (self.0, self.1, "", "").into_path()
    }
}

impl<'a, A: Into<TextPart<'a>>, B: Into<TextPart<'a>>, C: Into<TextPart<'a>>> PathSource<'a> for (A, B, C) {
    fn into_path(self) -> Path<'a> {
        (self.0, self.1, self.2, "").into_path()
    }
}

impl<'a, A, B, C, D> PathSource<'a> for (A, B, C, D)
where
    A: Into<TextPart<'a>>,
    B: Into<TextPart<'a>>,
    C: Into<TextPart<'a>>,
    D: Into<TextPart<'a>>,
{
    fn into_path(self) -> Path<'a> {
        Path::Parts([self.0.into(), self.1.into(), self.2.into(), self.3.into()])
    }
}

#[doc(hidden)]
#[derive(Clone, Copy)]
pub enum Path<'a> {
    Text(&'a str),
    Format(fmt::Arguments<'a>),
    Parts([TextPart<'a>; 4]),
}

/// Arena offsets and non-reserved hash (`> 2`) of a serialized request.
#[rustfmt::skip]
pub(super) struct Written {
    pub(super) path_offset : u32,
    pub(super) path_len    : u32,
    pub(super) meta_offset : u32,
    pub(super) meta_len    : u32,
    pub(super) hash        : u64,
}

pub(super) enum WriteError {
    Invalid,
    Full,
}

impl WriteError {
    /// Maps serialization errors to `InvalidArg` (violated length or count limit) or `OutOfMemory` (full arena).
    pub(super) fn code(&self) -> u32 {
        match self {
            Self::Invalid => TRANSPORT_ERR_INVALID_ARG,
            Self::Full => TRANSPORT_ERR_OUT_OF_MEMORY,
        }
    }
}

struct Encoded<'a>(&'a str);

impl fmt::Display for Encoded<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write_percent_encoded(f, self.0.as_bytes())
    }
}

// Placed in this submodule so adding methods on `ArenaWriter` preserves symbol numbering in offline guests
impl ArenaWriter {
    fn write_bytes(&mut self, bytes: &[u8]) -> fmt::Result {
        if bytes.len() > (self.end - self.start - self.written) as usize {
            return Err(fmt::Error);
        }
        // @SAFETY the check above keeps the destination inside the free part of the committed Frame Arena, and copy
        // tolerates any overlap
        unsafe { core::ptr::copy(bytes.as_ptr(), locate(self.start + self.written), bytes.len()) };
        self.written += bytes.len() as u32;
        Ok(())
    }

    fn written_bytes_mut(&mut self) -> &mut [u8] {
        // @SAFETY the written bytes lie inside the free part of the committed Frame Arena, which only this writer
        // touches until its bytes move to the top
        unsafe { core::slice::from_raw_parts_mut(locate(self.start), self.written as usize) }
    }
}

fn hash_bytes(mut hash: u64, bytes: &[u8]) -> u64 {
    for &byte in bytes {
        hash = (hash ^ u64::from(byte)).wrapping_mul(FNV64_PRIME);
    }
    hash
}
