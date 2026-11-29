//! Little-endian `nak/1` wire contract, catalog and metadata parsers, and TCP mux framing for client, `nakd`, and gateways.
//! Every reader validates untrusted bytes in `#![no_std]` without heap allocation.

use bytemuck::{Pod, Zeroable};

use crate::{
    EnvelopeError, HeaderError, MAX_IMAGE_SIZE, NakHeader, PAYLOAD_HASH_SIZE, SectionLayout,
    TlvMetadata, parse_trailing_tlv, validate_metadata_str,
};

pub const ALPN_NAK_1: &[u8] = b"nak/1";
pub const NAK1_WIRE_VERSION: u8 = 1;
/// Default `nak/1` port when a URL omits a port, and the default `nakd` port on wildcard or public binds.
pub const DEFAULT_PORT: u16 = 443;
/// Default `nakd` port on loopback, LAN, or Tailscale dev binds.
pub const DEFAULT_DEV_PORT: u16 = 9000;

pub const WIRE_OP_OPEN_APP: u8 = 1;
pub const WIRE_OP_LIST_APPS: u8 = 2;
pub const WIRE_OP_FETCH_SYM: u8 = 3;
pub const WIRE_OP_QUERY: u8 = 4;
pub const WIRE_OP_ACTION: u8 = 5;
pub const WIRE_OP_STREAM: u8 = 6;

pub const REQ_FLAG_0RTT: u16 = 1 << 0;

pub const OUTCOME_OK: u8 = 0;
pub const OUTCOME_APP_ERROR: u8 = 1;
pub const OUTCOME_GATEWAY_ERROR: u8 = 2;
/// Server rejected 0-RTT early data so the client resends the request once the handshake completes.
pub const OUTCOME_RETRY_1RTT: u8 = 3;

pub const FLIGHT1_NAK_FOLLOWS: u8 = 0;
pub const FLIGHT1_NAK_UP_TO_DATE: u8 = 1;
pub const FLIGHT1_CATALOG_FOLLOWS: u8 = 2;
pub const FLIGHT1_NOT_FOUND: u8 = 3;
pub const FLIGHT1_RETRY_1RTT: u8 = 4;
/// Flag in `Flight1ResponseHeader` indicating a `ResponseHeader` and route payload follow the `.nak` image.
pub const FLIGHT1_HAS_ROUTE_PAYLOAD: u8 = 1 << 0;

pub const CONTENT_BYTES: u16 = 0;
pub const CONTENT_UTF8: u16 = 1;
pub const CONTENT_POD: u16 = 2;
pub const CONTENT_POSTCARD: u16 = 3;
pub const CONTENT_JSON: u16 = 4;

pub const TRANSPORT_ERR_INVALID_ARG: u32 = 1;
pub const TRANSPORT_ERR_TOO_MANY_OPS: u32 = 2;
pub const TRANSPORT_ERR_BUSY: u32 = 3;
pub const TRANSPORT_ERR_NO_NETWORK_ORIGIN: u32 = 4;
pub const TRANSPORT_ERR_CONNECT_FAILED: u32 = 5;
pub const TRANSPORT_ERR_TIMEOUT: u32 = 6;
pub const TRANSPORT_ERR_OVERSIZED: u32 = 7;
pub const TRANSPORT_ERR_RESET_OR_TRUNCATED: u32 = 8;
pub const TRANSPORT_ERR_NOT_FOUND: u32 = 9;
pub const TRANSPORT_ERR_UPSTREAM_UNAVAILABLE: u32 = 10;
pub const TRANSPORT_ERR_RATE_LIMITED: u32 = 11;
pub const TRANSPORT_ERR_PROTOCOL_ERROR: u32 = 12;
pub const TRANSPORT_ERR_OUT_OF_MEMORY: u32 = 13;

pub const ERR_CANCELLED: u32 = 1;
pub const ERR_OVERSIZED: u32 = 2;
pub const ERR_PREFETCH_UNUSED: u32 = 3;
pub const ERR_BODY_IGNORED: u32 = 4;
pub const ERR_VIEW_CLOSED: u32 = 5;
pub const ERR_PROTOCOL: u32 = 6;

pub const MAX_SLUG_LEN: usize = 64;
/// Maximum byte length of a route (`/path?query`, excluding `#fragment`).
pub const MAX_ROUTE_LEN: usize = 4096;
pub const MAX_SQE_META_LEN: usize = 4096;
/// Maximum metadata size forwarded to a gateway, leaving headroom for `nakd`-appended pairs.
pub const MAX_UPSTREAM_META_LEN: usize = MAX_SQE_META_LEN + 256;
pub const MAX_SQE_META_PAIRS: usize = 32;
/// Maximum metadata pairs forwarded to a gateway, the pairs of a client and the two that `nakd` appends.
pub const MAX_UPSTREAM_META_PAIRS: usize = MAX_SQE_META_PAIRS + 2;
/// Maximum request bytes submitted in one frame, which also caps any single request body.
pub const MAX_SQE_SEND_BYTES_PER_FRAME: u32 = 16 * 1024 * 1024;
pub const MAX_SQE_RECV_LEN: u32 = 16 * 1024 * 1024;
pub const MAX_STREAM_CHUNK_LEN: u32 = 512 * 1024;
/// Maximum size of a 0-RTT early-data request (replayable by an on-path attacker).
pub const MAX_0RTT_REPLAY_BYTES: usize = 16 * 1024;
pub const MAX_CATALOG_SIZE: usize = 4 * 1024 * 1024;
pub const MAX_CATALOG_PEER_URL_LEN: usize = 255;
pub const MAX_REQUEST_HEADERS_BYTES: u32 =
    (size_of::<RequestHeader>() + MAX_SLUG_LEN + MAX_ROUTE_LEN + MAX_SQE_META_LEN) as u32;
pub const MAX_RESPONSE_HEADERS_BYTES: u32 =
    (size_of::<Flight1ResponseHeader>() + MAX_SLUG_LEN) as u32;

pub const MUX_KIND_DATA: u8 = 0;
pub const MUX_KIND_FIN: u8 = 1;
pub const MUX_KIND_RESET: u8 = 2;
pub const MUX_KIND_STOP: u8 = 3;
pub const MUX_KIND_CREDIT: u8 = 4;
pub const MUX_KIND_HEADERS: u8 = 5;
pub const MUX_KIND_PING: u8 = 6;
pub const MUX_KIND_PONG: u8 = 7;
pub const MUX_MAX_DATA_PAYLOAD: u32 = 65_536;
/// Maximum concurrent open or half-closed streams on one TCP connection.
pub const MUX_MAX_STREAMS: usize = 128;
pub const MUX_INITIAL_REQ_STREAM_CREDIT: u32 = 65_536;
pub const MUX_INITIAL_REQ_CONN_CREDIT: u32 = 524_288;
/// Maximum response credit a client grants one stream (one byte past `MAX_SQE_RECV_LEN` to detect oversize).
pub const MUX_MAX_RESP_STREAM_CREDIT: u32 = MAX_SQE_RECV_LEN + 1;
pub const MUX_FILE_INITIAL_CREDIT: u32 = MAX_STREAM_CHUNK_LEN + 1;
/// Per-stream write quantum in the mux round-robin scheduler (one TLS record).
pub const MUX_WRITE_SLICE_BYTES: usize = 16_384;
pub const MUX_MAX_FIELD: u32 = (1 << MUX_FIELD_BITS) - 1;

const MUX_FIELD_BITS: u32 = 28;
const CATALOG_COUNTS_SIZE: usize = 2 * size_of::<u32>();
const CATALOG_ENTRY_PREFIX_SIZE: usize = 2 * size_of::<u16>() + size_of::<u32>();
const CATALOG_PEER_PREFIX_SIZE: usize = size_of::<u16>();
const META_PAIR_PREFIX_SIZE: usize = 2 * size_of::<u16>();
const NAK_KEY_PREFIX: &[u8] = b"nak-";

/// Fixed little-endian request header followed by the slug, route, metadata pairs, and request body.
/// Forwarded gateway requests from `nakd` follow the upstream hop contract on `validate_upstream_request_header`.
#[rustfmt::skip]
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
pub struct RequestHeader {
    pub wire_version : u8,
    pub wire_op      : u8,
    pub flags        : u16,
    pub content_type : u16,
    /// Zero on `WIRE_OP_LIST_APPS` and gateway requests, up to `MAX_SLUG_LEN` otherwise.
    pub slug_len     : u16,
    pub path_len     : u16,
    pub meta_len     : u16,
    pub body_len     : u32,
}

impl RequestHeader {
    pub fn to_le_bytes(&self) -> [u8; 16] {
        bytemuck::cast(*self)
    }

    pub fn from_le_bytes(bytes: &[u8; 16]) -> Self {
        bytemuck::cast(*bytes)
    }
}

/// Fixed little-endian 12-byte response prefix followed by the response body bytes, or an optional route payload
/// after a Flight 1 image. Upstream servers reply with this header under the contract on
/// `validate_upstream_request_header`.
#[rustfmt::skip]
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
pub struct ResponseHeader {
    pub outcome       : u8,
    pub reserved      : u8,
    pub content_type  : u16,
    pub code          : u32,
    /// Exact body length in bytes, or `0xFFFF_FFFF` when the body length is streaming or unknown.
    pub body_len_hint : u32,
}

impl ResponseHeader {
    pub fn to_le_bytes(&self) -> [u8; 12] {
        bytemuck::cast(*self)
    }

    pub fn from_le_bytes(bytes: &[u8; 12]) -> Self {
        bytemuck::cast(*bytes)
    }
}

/// Opening request header on Flight 1, followed by the target route.
#[rustfmt::skip]
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
pub struct Flight1RequestHeader {
    pub wire_version      : u8,
    pub wire_op           : u8,
    pub flags             : u16,
    /// Byte length (`1..=MAX_ROUTE_LEN`) of `/path?query` after stripping `nak-key` and `#fragment`.
    pub path_len          : u16,
    pub reserved          : u16,
    /// SHA-256 of the client's cached `.nak` image for this route, or all zeros when uncached.
    pub cached_nak_sha256 : [u8; 32],
}

impl Flight1RequestHeader {
    pub fn to_le_bytes(&self) -> [u8; 40] {
        let mut bytes = [0; 40];
        bytes.copy_from_slice(bytemuck::bytes_of(self));
        bytes
    }

    pub fn from_le_bytes(bytes: &[u8; 40]) -> Self {
        bytemuck::pod_read_unaligned(bytes)
    }
}

/// Opening response header on Flight 1, followed by the slug, `.nak` image or `CatalogBody`, and optional route payload.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
pub struct Flight1ResponseHeader {
    pub status: u8,
    pub flags: u8,
    pub slug_len: u16,
    pub nak_len: u32,
}

impl Flight1ResponseHeader {
    pub fn to_le_bytes(&self) -> [u8; 8] {
        bytemuck::cast(*self)
    }

    pub fn from_le_bytes(bytes: &[u8; 8]) -> Self {
        bytemuck::cast(*bytes)
    }
}

/// Eight-byte TCP mux frame header. `kind_and_len` packs a 4-bit frame kind above a 28-bit field
/// (payload length for `DATA`/`HEADERS`, error code for `RESET`/`STOP`, or byte delta for `CREDIT`).
/// Only `DATA` and `HEADERS` carry a payload.
#[repr(C)]
#[derive(Copy, Clone, Debug, PartialEq, Eq, Pod, Zeroable)]
pub struct MuxFrameHeader {
    pub stream_id: u32,
    pub kind_and_len: u32,
}

impl MuxFrameHeader {
    pub const fn new(stream_id: u32, kind: u8, field: u32) -> Option<Self> {
        if kind > 0xF || field > MUX_MAX_FIELD {
            return None;
        }
        Some(Self {
            stream_id,
            kind_and_len: (kind as u32) << MUX_FIELD_BITS | field,
        })
    }

    pub const fn kind(&self) -> u8 {
        (self.kind_and_len >> MUX_FIELD_BITS) as u8
    }

    pub const fn field(&self) -> u32 {
        self.kind_and_len & MUX_MAX_FIELD
    }

    pub fn to_le_bytes(&self) -> [u8; 8] {
        bytemuck::cast(*self)
    }

    pub fn from_le_bytes(bytes: &[u8; 8]) -> Self {
        bytemuck::cast(*bytes)
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum WireError {
    UnsupportedVersion(u8),
    UnknownOp(u8),
    UnknownFlags(u16),
    UnknownOutcome(u8),
    UnknownStatus(u8),
    ReservedNotZero,
    ContentType(u16),
    SlugLength(u16),
    PathLength(u16),
    MetaLength(u16),
    BodyLength(u32),
    BodyLengthHint(u32),
    NakLength(u32),
    TransportCode(u32),
    EarlyDataNotAllowed,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum MetaError {
    Truncated,
    TooManyPairs,
    InvalidKey,
    ReservedKey,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum CatalogError {
    TooLarge(usize),
    Truncated,
    ReservedNotZero,
    InvalidSlug,
    /// Catalog app slugs are out of strictly ascending byte order or contain a duplicate.
    SlugOrder,
    Header(HeaderError),
    Tlv(EnvelopeError),
    PeerUrl,
    TrailingBytes,
}

#[derive(Copy, Clone, Debug)]
pub struct CatalogView<'a> {
    apps: &'a [u8],
    peers: &'a [u8],
}

impl<'a> CatalogView<'a> {
    pub fn entries(&self) -> impl Iterator<Item = CatalogEntry<'a>> + use<'a> {
        let mut rest = self.apps;
        core::iter::from_fn(move || {
            let entry = split_catalog_entry(rest).ok()?;
            rest = entry.rest;
            Some(entry.entry)
        })
    }

    pub fn peers(&self) -> impl Iterator<Item = &'a str> + use<'a> {
        let mut rest = self.peers;
        core::iter::from_fn(move || {
            let peer = split_catalog_peer(rest).ok()?;
            rest = peer.rest;
            Some(peer.url)
        })
    }
}

/// Parsed catalog entry whose `.nak` signature has not been verified yet.
#[rustfmt::skip]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct CatalogEntry<'a> {
    pub slug         : &'a str,
    pub header       : NakHeader,
    pub payload_hash : [u8; 32],
    pub trailing_tlv : &'a [u8],
    pub title        : Option<&'a str>,
    pub description  : Option<&'a str>,
}

impl CatalogEntry<'_> {
    pub fn image_size(&self) -> u32 {
        // @INVARIANT `from_header` capped every section and `parse_trailing_tlv` capped the TLV records, keeping the sum
        // within `MAX_IMAGE_SIZE`
        size_of::<NakHeader>() as u32
            + self.header.code_size
            + self.header.rodata_size
            + self.header.data_size
            + self.trailing_tlv.len() as u32
    }
}

/// Returns `true` for valid slugs (`a-z`, `0-9`, `-`, `_`, up to `MAX_SLUG_LEN` bytes, or empty for the root app).
pub fn is_valid_slug(slug: &[u8]) -> bool {
    slug.len() <= MAX_SLUG_LEN
        && slug.iter().all(|&byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b'_')
        })
}

/// Validates a client `RequestHeader` (excluding the variable-length slug, route, and metadata bytes).
pub fn validate_request_header(header: &RequestHeader) -> Result<(), WireError> {
    validate_header_fields(header, MAX_SQE_META_LEN)
}

/// Validates a `RequestHeader` that `nakd` forwards to an upstream, a `QUERY`, `ACTION` or `STREAM` without a slug or
/// flags whose metadata may reach `MAX_UPSTREAM_META_LEN` with the pairs that `nakd` appends.
///
/// # Upstream Hop Contract
///
/// The hop from `nakd --upstream` to an upstream server runs plain `nak/1` over a TCP or Unix stream socket without
/// TLS or mux framing.
///
/// ## Forwarded Request
///
/// Each request on the stream begins with the 16-byte little-endian `RequestHeader` checked by this function
/// (`wire_version == NAK1_WIRE_VERSION`, `wire_op` in `WIRE_OP_QUERY`, `WIRE_OP_ACTION`, or `WIRE_OP_STREAM`,
/// `flags == 0`, `slug_len == 0`), followed immediately by
///
/// 1. `path_len` UTF-8 bytes of the request path verbatim with its prefix and optional `?query`.
/// 2. `meta_len` bytes of packed metadata pairs, up to `MAX_UPSTREAM_META_LEN` bytes and `MAX_UPSTREAM_META_PAIRS`
///    pairs. Each pair is a little-endian `u16` `key_len`, a little-endian `u16` `val_len`, `key_len` ASCII key bytes,
///    and `val_len` value bytes, validated with `validate_meta_bytes(meta, MAX_UPSTREAM_META_PAIRS, false)`.
/// 3. `body_len` bytes of request body (at most `MAX_SQE_SEND_BYTES_PER_FRAME`, 16 MiB).
///
/// `nakd` rejects client metadata keys starting with `nak-` and appends its own gateway pairs at the end of the
/// metadata block. Every forwarded request carries `nak-client-ip` set to the canonical client IP text. An eligible
/// 0-RTT early `QUERY` also carries `nak-early-data` set to `"1"`, which 1-RTT requests omit.
///
/// ## Response
///
/// An upstream writes one response for each request, starting with the 12-byte little-endian `ResponseHeader`
/// (`reserved == 0`, checked by `nakd` with `validate_response_header`), followed by the response body bytes.
///
/// - `OUTCOME_OK` and `OUTCOME_APP_ERROR` carry application `content_type`, `code`, and body bytes.
/// - `OUTCOME_GATEWAY_ERROR` requires `code` in `TRANSPORT_ERR_INVALID_ARG..=TRANSPORT_ERR_OUT_OF_MEMORY` and is
///   relayed to the client as received.
/// - `OUTCOME_RETRY_1RTT` requires `body_len_hint == 0` and is valid only when the request carried `nak-early-data`
///   set to `"1"`. Answering `OUTCOME_RETRY_1RTT` to any other request closes the connection and answers the client
///   with `TRANSPORT_ERR_PROTOCOL_ERROR`.
/// - Unary replies (`WIRE_OP_QUERY`, `WIRE_OP_ACTION`) and refused `WIRE_OP_STREAM` replies (any outcome other than
///   `OUTCOME_OK`) cap the response body at `MAX_SQE_RECV_LEN` (16 MiB).
/// - A `WIRE_OP_STREAM` answered with `OUTCOME_OK` and `body_len_hint == 0xFFFF_FFFF` lifts the 16 MiB body cap and
///   runs without the 60 s progress timeout once the request body finishes writing.
/// - A response with a finite `body_len_hint` (other than `0xFFFF_FFFF`) ends after `body_len_hint` bytes, leaving the
///   socket in step for the next request. Any byte sent past `body_len_hint` closes the socket and counts as an
///   upstream failure.
/// - A response with `body_len_hint == 0xFFFF_FFFF` ends cleanly when the upstream closes its write side (EOF).
///
/// ## Connection Reuse and Close Rules
///
/// - Only `WIRE_OP_QUERY` reuses an idle pooled socket (retrying once on a fresh dial if the socket closes before a
///   response byte arrives). `WIRE_OP_ACTION` and `WIRE_OP_STREAM` always dial a fresh socket, and an `ACTION` socket
///   that completes an exact finite response still returns to the idle pool for later `QUERY` calls.
/// - An upstream must read each request to the end of its `body_len` before reading the next request from the same
///   connection.
/// - An upstream that answers before reading a request to the end of its `body_len` must either read and discard the
///   remaining request bytes, or shut down its write side and read until EOF or a reset before closing the socket.
///   Closing directly with unread request bytes in the receive buffer causes the OS to send a TCP reset that can
///   discard the response body in flight.
/// - `nakd` may close an upstream TCP connection with a TCP reset (`SO_LINGER` zero), except after the upstream closed
///   first or when an idle pooled socket expires at its 25 s TTL. An upstream should treat `ECONNRESET` at a request
///   boundary as a normal close.
pub fn validate_upstream_request_header(header: &RequestHeader) -> Result<(), WireError> {
    if !matches!(
        header.wire_op,
        WIRE_OP_QUERY | WIRE_OP_ACTION | WIRE_OP_STREAM
    ) {
        return Err(WireError::UnknownOp(header.wire_op));
    }
    if header.flags != 0 {
        return Err(WireError::UnknownFlags(header.flags));
    }
    if header.slug_len != 0 {
        return Err(WireError::SlugLength(header.slug_len));
    }
    validate_header_fields(header, MAX_UPSTREAM_META_LEN)
}

pub fn validate_response_header(header: &ResponseHeader) -> Result<(), WireError> {
    if header.reserved != 0 {
        return Err(WireError::ReservedNotZero);
    }
    match header.outcome {
        OUTCOME_OK | OUTCOME_APP_ERROR => {}
        OUTCOME_GATEWAY_ERROR => {
            if !(TRANSPORT_ERR_INVALID_ARG..=TRANSPORT_ERR_OUT_OF_MEMORY).contains(&header.code) {
                return Err(WireError::TransportCode(header.code));
            }
        }
        OUTCOME_RETRY_1RTT => {
            if header.body_len_hint != 0 {
                return Err(WireError::BodyLengthHint(header.body_len_hint));
            }
        }
        outcome => return Err(WireError::UnknownOutcome(outcome)),
    }
    if header.body_len_hint != u32::MAX && header.body_len_hint > MAX_SQE_RECV_LEN {
        return Err(WireError::BodyLengthHint(header.body_len_hint));
    }
    Ok(())
}

/// Validates a client `Flight1RequestHeader` (excluding the variable-length route bytes).
pub fn validate_flight1_request_header(header: &Flight1RequestHeader) -> Result<(), WireError> {
    if header.wire_version != NAK1_WIRE_VERSION {
        return Err(WireError::UnsupportedVersion(header.wire_version));
    }
    if header.wire_op != WIRE_OP_OPEN_APP {
        return Err(WireError::UnknownOp(header.wire_op));
    }
    if header.flags & !REQ_FLAG_0RTT != 0 {
        return Err(WireError::UnknownFlags(header.flags));
    }
    if header.reserved != 0 {
        return Err(WireError::ReservedNotZero);
    }
    if !(1..=MAX_ROUTE_LEN).contains(&usize::from(header.path_len)) {
        return Err(WireError::PathLength(header.path_len));
    }
    Ok(())
}

pub fn validate_flight1_response_header(header: &Flight1ResponseHeader) -> Result<(), WireError> {
    if header.flags & !FLIGHT1_HAS_ROUTE_PAYLOAD != 0 {
        return Err(WireError::UnknownFlags(u16::from(header.flags)));
    }
    if usize::from(header.slug_len) > MAX_SLUG_LEN {
        return Err(WireError::SlugLength(header.slug_len));
    }
    let nak_lens = match header.status {
        FLIGHT1_NAK_FOLLOWS => size_of::<NakHeader>() as u64..=MAX_IMAGE_SIZE,
        FLIGHT1_NAK_UP_TO_DATE => 0..=0,
        FLIGHT1_CATALOG_FOLLOWS | FLIGHT1_NOT_FOUND | FLIGHT1_RETRY_1RTT => {
            if header.slug_len != 0 {
                return Err(WireError::SlugLength(header.slug_len));
            }
            if header.flags != 0 {
                return Err(WireError::UnknownFlags(u16::from(header.flags)));
            }
            if header.status == FLIGHT1_CATALOG_FOLLOWS {
                CATALOG_COUNTS_SIZE as u64..=MAX_CATALOG_SIZE as u64
            } else {
                0..=0
            }
        }
        status => return Err(WireError::UnknownStatus(status)),
    };
    if !nak_lens.contains(&u64::from(header.nak_len)) {
        return Err(WireError::NakLength(header.nak_len));
    }
    Ok(())
}

/// Validates packed little-endian `(u16 key_len, u16 val_len, key, val)` metadata pairs filling `bytes` and returns
/// the pair count. Keys allow `a-z`, `0-9`, and `-`, and `forbid_nak_prefix` rejects client-supplied `nak-` keys.
/// Upstreams validating forwarded metadata from `nakd` pass `MAX_UPSTREAM_META_PAIRS` and `false`.
pub fn validate_meta_bytes(
    bytes: &[u8],
    max_pairs: usize,
    forbid_nak_prefix: bool,
) -> Result<usize, MetaError> {
    let mut pairs = 0;
    let mut rest = bytes;
    while !rest.is_empty() {
        let Some((lens, tail)) = rest.split_first_chunk::<META_PAIR_PREFIX_SIZE>() else {
            return Err(MetaError::Truncated);
        };
        let key_len = usize::from(read_u16(lens, 0));
        let value_len = usize::from(read_u16(lens, 2));
        let Some((key, tail)) = tail.split_at_checked(key_len) else {
            return Err(MetaError::Truncated);
        };
        let Some((_, tail)) = tail.split_at_checked(value_len) else {
            return Err(MetaError::Truncated);
        };
        if pairs == max_pairs {
            return Err(MetaError::TooManyPairs);
        }
        let is_valid_key = !key.is_empty()
            && key
                .iter()
                .all(|&byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-');
        if !is_valid_key {
            return Err(MetaError::InvalidKey);
        }
        // @SECURITY Reject client `nak-` keys so gateways can trust `nakd`-injected headers, and restrict key characters
        // to lowercase ASCII letters, digits, and `-` to prevent case-folding or underscore smuggling
        if forbid_nak_prefix && key.starts_with(NAK_KEY_PREFIX) {
            return Err(MetaError::ReservedKey);
        }
        pairs += 1;
        rest = tail;
    }
    Ok(pairs)
}

/// Splits a query (the part of a route after its `?`) into its `key=value` pairs on `&`, skipping empty pairs.
/// A pair without `=` has an empty value, and both halves stay percent-encoded for `decode_percent`.
pub fn split_query_params(query: &str) -> impl Iterator<Item = (&str, &str)> {
    query
        .split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| pair.split_once('=').unwrap_or((pair, "")))
}

/// Decodes the `%XX` escapes of `raw` into `out` and returns the decoded bytes, or `None` when `out` is shorter than
/// `raw`. A `%` without two hex digits after it stays a literal byte, the rule of the WHATWG URL standard.
pub fn decode_percent<'a>(raw: &str, out: &'a mut [u8]) -> Option<&'a [u8]> {
    let bytes = raw.as_bytes();
    let out = out.get_mut(..bytes.len())?;
    let mut read = 0;
    let mut written = 0;
    while let Some(&byte) = bytes.get(read) {
        let escaped = if byte == b'%' {
            bytes.get(read + 1..read + 3).and_then(read_hex_pair)
        } else {
            None
        };
        match escaped {
            Some(value) => {
                out[written] = value;
                read += 3;
            }
            None => {
                out[written] = byte;
                read += 1;
            }
        }
        written += 1;
    }
    Some(&out[..written])
}

/// Parses an untrusted `CatalogBody` (`app_count`, `peer_count`, strictly ascending app entries, and peer URLs)
/// without verifying Ed25519 signatures.
pub fn parse_catalog(bytes: &[u8]) -> Result<CatalogView<'_>, CatalogError> {
    if bytes.len() > MAX_CATALOG_SIZE {
        return Err(CatalogError::TooLarge(bytes.len()));
    }
    let Some((counts, mut rest)) = bytes.split_first_chunk::<CATALOG_COUNTS_SIZE>() else {
        return Err(CatalogError::Truncated);
    };
    let app_count = read_u32(counts, 0);
    let peer_count = read_u32(counts, 4);
    let apps_start = rest;
    let mut previous_slug: Option<&str> = None;
    for _ in 0..app_count {
        let entry = split_catalog_entry(rest)?;
        if previous_slug.is_some_and(|previous| previous >= entry.entry.slug) {
            return Err(CatalogError::SlugOrder);
        }
        previous_slug = Some(entry.entry.slug);
        rest = entry.rest;
    }
    let apps = &apps_start[..apps_start.len() - rest.len()];
    let peers_start = rest;
    for _ in 0..peer_count {
        rest = split_catalog_peer(rest)?.rest;
    }
    let peers = &peers_start[..peers_start.len() - rest.len()];
    if !rest.is_empty() {
        return Err(CatalogError::TrailingBytes);
    }
    Ok(CatalogView { apps, peers })
}

struct SplitEntry<'a> {
    entry: CatalogEntry<'a>,
    rest: &'a [u8],
}

struct SplitPeer<'a> {
    url: &'a str,
    rest: &'a [u8],
}

fn validate_header_fields(header: &RequestHeader, max_meta_len: usize) -> Result<(), WireError> {
    if header.wire_version != NAK1_WIRE_VERSION {
        return Err(WireError::UnsupportedVersion(header.wire_version));
    }
    if header.flags & !REQ_FLAG_0RTT != 0 {
        return Err(WireError::UnknownFlags(header.flags));
    }
    if usize::from(header.slug_len) > MAX_SLUG_LEN {
        return Err(WireError::SlugLength(header.slug_len));
    }
    match header.wire_op {
        WIRE_OP_LIST_APPS | WIRE_OP_FETCH_SYM => {
            if header.content_type != 0 {
                return Err(WireError::ContentType(header.content_type));
            }
            if header.wire_op == WIRE_OP_LIST_APPS && header.slug_len != 0 {
                return Err(WireError::SlugLength(header.slug_len));
            }
            if header.path_len != 0 {
                return Err(WireError::PathLength(header.path_len));
            }
            if header.meta_len != 0 {
                return Err(WireError::MetaLength(header.meta_len));
            }
            if header.body_len != 0 {
                return Err(WireError::BodyLength(header.body_len));
            }
        }
        WIRE_OP_QUERY | WIRE_OP_ACTION | WIRE_OP_STREAM => {
            if !(1..=MAX_ROUTE_LEN).contains(&usize::from(header.path_len)) {
                return Err(WireError::PathLength(header.path_len));
            }
            if usize::from(header.meta_len) > max_meta_len {
                return Err(WireError::MetaLength(header.meta_len));
            }
            if header.body_len > MAX_SQE_SEND_BYTES_PER_FRAME {
                return Err(WireError::BodyLength(header.body_len));
            }
        }
        op => return Err(WireError::UnknownOp(op)),
    }
    if header.flags & REQ_FLAG_0RTT != 0 {
        // @SECURITY 0-RTT early data is replayable on the network path, so restrict it to idempotent reads and
        // metadata-free queries within `MAX_0RTT_REPLAY_BYTES`
        let total = size_of::<RequestHeader>()
            + usize::from(header.slug_len)
            + usize::from(header.path_len)
            + usize::from(header.meta_len)
            + header.body_len as usize;
        let is_eligible = match header.wire_op {
            WIRE_OP_LIST_APPS | WIRE_OP_FETCH_SYM => true,
            WIRE_OP_QUERY => header.meta_len == 0 && total <= MAX_0RTT_REPLAY_BYTES,
            _ => false,
        };
        if !is_eligible {
            return Err(WireError::EarlyDataNotAllowed);
        }
    }
    Ok(())
}

fn split_catalog_entry(bytes: &[u8]) -> Result<SplitEntry<'_>, CatalogError> {
    let Some((prefix, rest)) = bytes.split_first_chunk::<CATALOG_ENTRY_PREFIX_SIZE>() else {
        return Err(CatalogError::Truncated);
    };
    let slug_len = usize::from(read_u16(prefix, 0));
    let tlv_len = read_u32(prefix, 4) as usize;
    if read_u16(prefix, 2) != 0 {
        return Err(CatalogError::ReservedNotZero);
    }
    let Some((header_bytes, rest)) = rest.split_first_chunk::<{ size_of::<NakHeader>() }>() else {
        return Err(CatalogError::Truncated);
    };
    let Some((payload_hash, rest)) = rest.split_first_chunk::<PAYLOAD_HASH_SIZE>() else {
        return Err(CatalogError::Truncated);
    };
    let Some((slug, rest)) = rest.split_at_checked(slug_len) else {
        return Err(CatalogError::Truncated);
    };
    let Some((trailing_tlv, rest)) = rest.split_at_checked(tlv_len) else {
        return Err(CatalogError::Truncated);
    };
    if !is_valid_slug(slug) {
        return Err(CatalogError::InvalidSlug);
    }
    let header: NakHeader = bytemuck::pod_read_unaligned(header_bytes);
    SectionLayout::from_header(&header).map_err(CatalogError::Header)?;
    let TlvMetadata { title, description } =
        parse_trailing_tlv(trailing_tlv).map_err(CatalogError::Tlv)?;
    let slug = core::str::from_utf8(slug).map_err(|_| CatalogError::InvalidSlug)?;
    Ok(SplitEntry {
        entry: CatalogEntry {
            slug,
            header,
            payload_hash: *payload_hash,
            trailing_tlv,
            title,
            description,
        },
        rest,
    })
}

fn split_catalog_peer(bytes: &[u8]) -> Result<SplitPeer<'_>, CatalogError> {
    let Some((prefix, rest)) = bytes.split_first_chunk::<CATALOG_PEER_PREFIX_SIZE>() else {
        return Err(CatalogError::Truncated);
    };
    let url_len = usize::from(read_u16(prefix, 0));
    if !(1..=MAX_CATALOG_PEER_URL_LEN).contains(&url_len) {
        return Err(CatalogError::PeerUrl);
    }
    let Some((url, rest)) = rest.split_at_checked(url_len) else {
        return Err(CatalogError::Truncated);
    };
    let url =
        validate_metadata_str(url, MAX_CATALOG_PEER_URL_LEN).map_err(|_| CatalogError::PeerUrl)?;
    Ok(SplitPeer { url, rest })
}

fn read_hex_pair(pair: &[u8]) -> Option<u8> {
    let high = char::from(pair[0]).to_digit(16)?;
    let low = char::from(pair[1]).to_digit(16)?;
    Some((high * 16 + low) as u8)
}

fn read_u16(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]])
}

fn read_u32(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

#[cfg(test)]
mod tests;
