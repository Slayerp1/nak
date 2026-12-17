//! Little-endian `nak/1` wire contract, catalog and metadata parsers, and TCP mux framing for client, `nakd`, and gateways.
//! Every reader validates untrusted bytes in `#![no_std]` without heap allocation.

use core::fmt;

use bytemuck::{Pod, Zeroable};

use crate::nak_file::{
    MAX_IMAGE_BYTES, NakHeader, PAYLOAD_HASH_BYTES, SectionLayout, TlvMetadata, parse_trailing_tlv, refuse_newer_abi,
    validate_metadata_str,
};

/// TLS 1.3 and QUIC ALPN protocol identifier for `nak/1`.
pub const ALPN_NAK_1: &[u8] = b"nak/1";
/// Wire protocol version byte (`1`) written into `RequestHeader` and `Flight1RequestHeader`.
pub const NAK1_WIRE_VERSION: u8 = 1;
/// Default `nak/1` port when a URL omits a port, and the default `nakd` port on wildcard or public binds.
pub const DEFAULT_PORT: u16 = 443;
/// Default `nakd` port on loopback, LAN, or Tailscale dev binds.
pub const DEFAULT_DEV_PORT: u16 = 9000;

/// Flight 1 operation (`1`) requesting a `.nak` app image (and optional route payload) or catalog.
pub const WIRE_OP_OPEN_APP: u8 = 1;
/// Control operation (`2`) requesting the signed `CatalogBody` of apps and peers.
pub const WIRE_OP_LIST_APPS: u8 = 2;
/// Debug operation (`3`) requesting the `.sym` table for one app slug.
pub const WIRE_OP_FETCH_SYM: u8 = 3;
/// Idempotent unary gateway read (`4`), eligible for 0-RTT early data and idle upstream reuse.
pub const WIRE_OP_QUERY: u8 = 4;
/// Non-idempotent unary gateway mutation (`5`), sent over 1-RTT on a fresh upstream socket.
pub const WIRE_OP_ACTION: u8 = 5;
/// Server-to-client streaming gateway operation (`6`) with optional unbounded `OUTCOME_OK` body.
pub const WIRE_OP_STREAM: u8 = 6;

/// Request header flag (`1 << 0`) marking a 0-RTT early-data request sent before handshake completion.
pub const REQ_FLAG_0RTT: u16 = 1 << 0;

/// Application succeeded (`0`), carrying application `content_type`, `code`, and body.
pub const OUTCOME_OK: u8 = 0;
/// Application returned an error (`1`), carrying application `content_type`, `code`, and body.
pub const OUTCOME_APP_ERROR: u8 = 1;
/// Gateway or transport failed (`2`), carrying a `TRANSPORT_ERR_*` status in `code`.
pub const OUTCOME_GATEWAY_ERROR: u8 = 2;
/// Server rejected 0-RTT early data so the client resends the request once the handshake completes.
pub const OUTCOME_RETRY_1RTT: u8 = 3;

/// Flight 1 status (`0`) indicating `nak_len` bytes of a `.nak` image follow the slug.
pub const FLIGHT1_NAK_FOLLOWS: u8 = 0;
/// Flight 1 status (`1`) indicating the client cached `.nak` SHA-256 matches (`nak_len == 0`).
pub const FLIGHT1_NAK_UP_TO_DATE: u8 = 1;
/// Flight 1 status (`2`) indicating `nak_len` bytes of a `CatalogBody` follow (`slug_len == 0`).
pub const FLIGHT1_CATALOG_FOLLOWS: u8 = 2;
/// Flight 1 status (`3`) indicating the requested route matched an unknown app (`nak_len == 0`).
pub const FLIGHT1_NOT_FOUND: u8 = 3;
/// Flight 1 status (`4`) rejecting 0-RTT early data so the client resends over 1-RTT.
pub const FLIGHT1_RETRY_1RTT: u8 = 4;
/// Flag in `Flight1ResponseHeader` indicating a `ResponseHeader` and route payload follow the `.nak` image.
pub const FLIGHT1_HAS_ROUTE_PAYLOAD: u8 = 1 << 0;

/// Opaque raw binary body content type (`0`). The `CONTENT_*` tags `0..=255` belong to NAK, and an app names the format
/// of its bodies with a tag from `256`.
pub const CONTENT_BYTES: u16 = 0;
/// Plain UTF-8 text body content type (`1`).
pub const CONTENT_UTF8: u16 = 1;
/// Fixed-layout little-endian binary struct body content type (`2`).
pub const CONTENT_POD: u16 = 2;
/// Postcard-serialized binary body content type (`3`).
pub const CONTENT_POSTCARD: u16 = 3;
/// UTF-8 JSON body content type (`4`).
pub const CONTENT_JSON: u16 = 4;

/// Gateway or local error (`1`) for malformed request arguments, route, or metadata.
pub const TRANSPORT_ERR_INVALID_ARG: u32 = 1;
/// Gateway or local error (`2`) when concurrent in-flight requests exceed the limit.
pub const TRANSPORT_ERR_TOO_MANY_OPS: u32 = 2;
/// Gateway or local error (`3`) when a server queue, gate, or resource pool is saturated.
pub const TRANSPORT_ERR_BUSY: u32 = 3;
/// Local host error (`4`) when a local `.nak` file attempts a network call without an origin.
pub const TRANSPORT_ERR_NO_NETWORK_ORIGIN: u32 = 4;
/// Transport error (`5`) when dialing the server or upstream fails.
pub const TRANSPORT_ERR_CONNECT_FAILED: u32 = 5;
/// Transport error (`6`) when a dial, queue wait, or progress deadline expires.
pub const TRANSPORT_ERR_TIMEOUT: u32 = 6;
/// Transport error (`7`) when a response exceeds the receive buffer of the request or a protocol byte limit.
pub const TRANSPORT_ERR_OVERSIZED: u32 = 7;
/// Transport error (`8`) when a stream resets or closes before delivering the full body.
pub const TRANSPORT_ERR_RESET_OR_TRUNCATED: u32 = 8;
/// Gateway error (`9`) when the requested slug, route, or resource is missing.
pub const TRANSPORT_ERR_NOT_FOUND: u32 = 9;
/// Gateway error (`10`) when an upstream socket fails or disconnects before replying.
pub const TRANSPORT_ERR_UPSTREAM_UNAVAILABLE: u32 = 10;
/// Gateway error (`11`) when the client exceeds a server rate or concurrency limit.
pub const TRANSPORT_ERR_RATE_LIMITED: u32 = 11;
/// Transport error (`12`) when a peer or upstream violates the `nak/1` wire contract.
pub const TRANSPORT_ERR_PROTOCOL_ERROR: u32 = 12;
/// Client-local error (`13`) when allocating buffers for the call fails. Servers do not send this code.
pub const TRANSPORT_ERR_OUT_OF_MEMORY: u32 = 13;
/// Client-local error (`14`) when a request with `SQE_QUIC_ONLY` runs on the TCP fallback. Servers do not send this code.
pub const TRANSPORT_ERR_QUIC_UNAVAILABLE: u32 = 14;
/// Gateway error (`15`) when the body of a request is larger than the memory the server can give one request.
pub const TRANSPORT_ERR_REQUEST_TOO_LARGE: u32 = 15;
/// Client-local error (`16`) when a fetched asset differs in byte length or SHA-256 from the app's signed asset index.
/// Servers do not send this code.
pub const TRANSPORT_ERR_INTEGRITY: u32 = 16;

/// Stream reset or stop code (`1`) when the client cancels an in-flight request.
pub const ERR_CANCELLED: u32 = 1;
/// Stream reset or stop code (`2`) when a peer sends more bytes than the frame or response cap.
pub const ERR_OVERSIZED: u32 = 2;
/// Stream stop code (`3`) when the host discards an unused Flight 1 route payload.
pub const ERR_PREFETCH_UNUSED: u32 = 3;
/// Stream stop code (`4`) when the receiver drops remaining response body bytes.
pub const ERR_BODY_IGNORED: u32 = 4;
/// Stream reset or stop code (`5`) when the view owning the request closes.
pub const ERR_VIEW_CLOSED: u32 = 5;
/// Stream or connection error code (`6`) for a `nak/1` or TCP mux wire violation.
pub const ERR_PROTOCOL: u32 = 6;
/// Stream reset code (`7`) when the server resets a reply or a stream while requests wait for memory.
pub const ERR_BUSY: u32 = 7;
/// First stream reset code (`0x100`) of the range `0x100..=0x1FF` with which a server refuses a request of another wire
/// version. The code is this base plus the wire version of the server, the same on QUIC and the TCP mux, and the
/// connection stays open.
pub const ERR_WIRE_VERSION_BASE: u32 = 0x100;

/// Maximum byte length of an app slug (`a-z`, `0-9`, `-`, `_`).
pub const MAX_SLUG_BYTES: usize = 64;
/// Maximum byte length of a route. On the wire it bounds the `/path?query` of a request, and in a client the path, the
/// query and the fragment with their `?` and `#`, since the fragment stays in the client.
pub const MAX_ROUTE_BYTES: usize = 4096;
/// Maximum packed metadata byte length a client request may carry.
pub const MAX_SQE_META_BYTES: usize = 4096;
/// Maximum metadata size forwarded to a gateway, leaving headroom for `nakd`-appended pairs.
pub const MAX_UPSTREAM_META_BYTES: usize = MAX_SQE_META_BYTES + 256;
/// Maximum metadata key-value pairs a client request may carry.
pub const MAX_SQE_META_PAIRS: usize = 32;
/// Maximum metadata pairs forwarded to a gateway, the pairs of a client and the two that `nakd` appends.
pub const MAX_UPSTREAM_META_PAIRS: usize = MAX_SQE_META_PAIRS + 2;
/// Byte length of the `(u16 key_len, u16 val_len)` prefix of one packed metadata pair.
pub const META_PAIR_PREFIX_BYTES: usize = 2 * size_of::<u16>();
/// Reserved metadata key prefix (`b"nak-"`) forbidden on client requests and used by `nakd` for gateway-injected
/// pairs (such as `nak-client-ip` and `nak-early-data`) forwarded to `--upstream` backends.
pub const NAK_KEY_PREFIX: &[u8] = b"nak-";
/// Maximum request bytes submitted in one frame, which also caps any single request body.
pub const MAX_SQE_SEND_BYTES_PER_FRAME: u32 = 16 * 1024 * 1024;
/// Maximum total outgoing request bytes held across open calls of one guest instance before new calls fail with `Busy`.
pub const MAX_HELD_SEND_BYTES: u32 = 32 * 1024 * 1024;
/// Maximum unary response body length a guest receives into its memory, in bytes (16 MiB).
pub const MAX_SQE_RECV_BYTES: u32 = 16 * 1024 * 1024;
/// Maximum response body length on the wire in bytes (512 MiB), matching the ceiling for host-fetched pictures by path.
pub const MAX_RESPONSE_BYTES: u32 = 512 * 1024 * 1024;
/// Maximum byte size of a single streamed chunk delivered to a guest or file reader (512 KiB).
pub const MAX_STREAM_CHUNK_BYTES: u32 = 512 * 1024;
/// Maximum size of a 0-RTT early-data request (replayable by an on-path attacker).
pub const MAX_0RTT_REPLAY_BYTES: usize = 16 * 1024;
/// Maximum byte length of a serialized `CatalogBody` (4 MiB).
pub const MAX_CATALOG_BYTES: usize = 4 * 1024 * 1024;
/// Maximum UTF-8 byte length of a peer URL entry in `CatalogBody`.
pub const MAX_CATALOG_PEER_URL_BYTES: usize = 255;
/// Maximum combined byte length of `RequestHeader`, slug, route, and client metadata.
pub const MAX_REQUEST_HEADERS_BYTES: u32 =
    (size_of::<RequestHeader>() + MAX_SLUG_BYTES + MAX_ROUTE_BYTES + MAX_SQE_META_BYTES) as u32;
/// Maximum combined byte length of `Flight1ResponseHeader` and its app slug.
pub const MAX_RESPONSE_HEADERS_BYTES: u32 = (size_of::<Flight1ResponseHeader>() + MAX_SLUG_BYTES) as u32;

/// TCP mux frame kind (`0`) carrying stream payload bytes (`field` holds payload length).
pub const MUX_KIND_DATA: u8 = 0;
/// TCP mux frame kind (`1`) marking clean half-close of the sender stream side. Requests end with `MUX_KIND_FIN` while
/// the client keeps the TCP write side open, since a TCP write shutdown closes the connection without a reply.
pub const MUX_KIND_FIN: u8 = 1;
/// TCP mux frame kind (`2`) aborting the sender stream side (`field` holds `ERR_*` code).
pub const MUX_KIND_RESET: u8 = 2;
/// TCP mux frame kind (`3`) telling the peer to stop sending on a stream (`field` holds `ERR_*`).
pub const MUX_KIND_STOP: u8 = 3;
/// TCP mux frame kind (`4`) granting flow-control byte credit (`stream_id == 0` for connection).
pub const MUX_KIND_CREDIT: u8 = 4;
/// TCP mux frame kind (`5`) carrying request or response header bytes before stream data.
pub const MUX_KIND_HEADERS: u8 = 5;
/// TCP mux frame kind (`6`) probing TCP connection liveness (`stream_id == 0`). Clients waiting on a slow response or
/// open stream send `MUX_KIND_PING` before the 60 s idle timeout (every 15 s in `nak`) to keep the connection alive.
pub const MUX_KIND_PING: u8 = 6;
/// TCP mux frame kind (`7`) acknowledging a `MUX_KIND_PING` (`stream_id == 0`).
pub const MUX_KIND_PONG: u8 = 7;
/// Maximum payload length in bytes of one `MUX_KIND_DATA` frame (64 KiB).
pub const MUX_MAX_DATA_PAYLOAD: u32 = 65_536;
/// Maximum concurrent open or half-closed streams on one TCP connection.
pub const MUX_MAX_STREAMS: usize = 128;
/// Initial per-stream request credit granted by the server on TCP mux open (64 KiB).
pub const MUX_INITIAL_REQ_STREAM_CREDIT: u32 = 65_536;
/// Initial connection-wide request credit granted by the server on TCP mux open, the largest field of a frame. The
/// credit of each stream bounds what a connection holds unread.
pub const MUX_INITIAL_REQ_CONN_CREDIT: u32 = MUX_MAX_FIELD;
/// Request credit of a stream whose body the server admitted, the largest head with the largest body.
pub const MUX_MAX_REQ_STREAM_CREDIT: u32 = MAX_REQUEST_HEADERS_BYTES + MAX_SQE_SEND_BYTES_PER_FRAME;
/// The largest window a client grants one response stream, the bytes in flight of 2.5 Gbit/s over 120 ms (64 MiB).
pub const CLIENT_MAX_STREAM_WINDOW: u32 = 64 << 20;
/// Maximum response credit a client grants one stream on TCP.
pub const MUX_MAX_RESP_STREAM_CREDIT: u32 = CLIENT_MAX_STREAM_WINDOW;
/// Initial response credit granted for static file transfers (one stream chunk plus one sentinel byte).
pub const MUX_FILE_INITIAL_CREDIT: u32 = MAX_STREAM_CHUNK_BYTES + 1;
/// Per-stream write quantum in the mux round-robin scheduler (one TLS record).
pub const MUX_WRITE_SLICE_BYTES: usize = 16_384;
/// Maximum 28-bit unsigned value stored in the low bits of `kind_and_len` (`0x0FFF_FFFF`).
pub const MUX_MAX_FIELD: u32 = (1 << MUX_FIELD_BITS) - 1;

const MUX_FIELD_BITS: u32 = 28;
const CATALOG_COUNTS_BYTES: usize = 2 * size_of::<u32>();
const CATALOG_ENTRY_PREFIX_BYTES: usize = 2 * size_of::<u16>() + size_of::<u32>();
const CATALOG_PEER_PREFIX_BYTES: usize = size_of::<u16>();

/// Fixed little-endian request header followed by the slug, route, metadata pairs, and request body.
/// Forwarded gateway requests from `nakd` follow the upstream hop contract on `validate_upstream_request_header`.
#[rustfmt::skip]
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
pub struct RequestHeader {
    /// Wire protocol version, must equal `NAK1_WIRE_VERSION`.
    pub wire_version : u8,
    /// Operation selector (`WIRE_OP_LIST_APPS` through `WIRE_OP_STREAM`).
    pub wire_op      : u8,
    /// Request flags bitmask (`REQ_FLAG_0RTT` or `0`).
    pub flags        : u16,
    /// Request body format (`CONTENT_*` up to `255`, a tag of the app from `256`, and `0` on control ops).
    pub content_type : u16,
    /// Zero on `WIRE_OP_LIST_APPS` and gateway requests, up to `MAX_SLUG_BYTES` otherwise.
    pub slug_len     : u16,
    /// Byte length of the UTF-8 route (`1..=MAX_ROUTE_BYTES` for gateway ops, `0` for control ops).
    pub path_len     : u16,
    /// Byte length of packed `(u16, u16, key, val)` metadata pairs following the route.
    pub meta_len     : u16,
    /// Exact request body byte length (up to `MAX_SQE_SEND_BYTES_PER_FRAME`).
    pub body_len     : u32,
}

impl RequestHeader {
    /// Serializes this header into its 16-byte little-endian wire representation.
    pub fn to_le_bytes(&self) -> [u8; 16] {
        bytemuck::cast(*self)
    }

    /// Deserializes a 16-byte little-endian wire prefix into a `RequestHeader`.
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
    /// Outcome class (`OUTCOME_OK`, `OUTCOME_APP_ERROR`, `OUTCOME_GATEWAY_ERROR`, or `OUTCOME_RETRY_1RTT`).
    pub outcome       : u8,
    /// Reserved padding byte, must be `0`.
    pub reserved      : u8,
    /// Application body format (`CONTENT_*` up to `255`, a tag of the app from `256`).
    pub content_type  : u16,
    /// Application status code, or `TRANSPORT_ERR_*` when `outcome == OUTCOME_GATEWAY_ERROR`.
    pub code          : u32,
    /// Exact body length in bytes, or `0xFFFF_FFFF` when the body length is streaming or unknown.
    pub body_len_hint : u32,
}

impl ResponseHeader {
    /// Serializes this header into its 12-byte little-endian wire representation.
    pub fn to_le_bytes(&self) -> [u8; 12] {
        bytemuck::cast(*self)
    }

    /// Deserializes a 12-byte little-endian wire prefix into a `ResponseHeader`.
    pub fn from_le_bytes(bytes: &[u8; 12]) -> Self {
        bytemuck::cast(*bytes)
    }
}

/// Opening request header on Flight 1, followed by the target route.
#[rustfmt::skip]
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
pub struct Flight1RequestHeader {
    /// Wire protocol version, must equal `NAK1_WIRE_VERSION`.
    pub wire_version       : u8,
    /// Operation selector, must equal `WIRE_OP_OPEN_APP`.
    pub wire_op            : u8,
    /// Request flags bitmask (`REQ_FLAG_0RTT` or `0`).
    pub flags              : u16,
    /// Byte length (`1..=MAX_ROUTE_BYTES`) of `/path?query` after stripping `nak-key` and `#fragment`.
    pub path_len           : u16,
    /// The `ABI_VERSION` of the client, which a server reads to know the newest image the client runs (`0` is refused).
    pub client_abi_version : u16,
    /// SHA-256 of the client's cached `.nak` image for this route, or all zeros when uncached.
    pub cached_nak_sha256  : [u8; 32],
}

impl Flight1RequestHeader {
    /// Serializes this header into its 40-byte little-endian wire representation.
    pub fn to_le_bytes(&self) -> [u8; 40] {
        let mut bytes = [0; 40];
        bytes.copy_from_slice(bytemuck::bytes_of(self));
        bytes
    }

    /// Deserializes a 40-byte little-endian wire prefix into a `Flight1RequestHeader`.
    pub fn from_le_bytes(bytes: &[u8; 40]) -> Self {
        bytemuck::pod_read_unaligned(bytes)
    }
}

/// Opening response header on Flight 1, followed by the slug, `.nak` image or `CatalogBody`, and optional route payload.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
pub struct Flight1ResponseHeader {
    /// Flight 1 result status (`FLIGHT1_NAK_FOLLOWS` through `FLIGHT1_RETRY_1RTT`).
    pub status: u8,
    /// Flight 1 flags bitmask (`FLIGHT1_HAS_ROUTE_PAYLOAD` or `0`).
    pub flags: u8,
    /// Byte length of the resolved app slug following this header (up to `MAX_SLUG_BYTES`).
    pub slug_len: u16,
    /// Byte length of the `.nak` image or `CatalogBody` following the slug (`0` when absent).
    pub nak_len: u32,
}

impl Flight1ResponseHeader {
    /// Serializes this header into its 8-byte little-endian wire representation.
    pub fn to_le_bytes(&self) -> [u8; 8] {
        bytemuck::cast(*self)
    }

    /// Deserializes an 8-byte little-endian wire prefix into a `Flight1ResponseHeader`.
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
    /// Stream identifier (`0` for connection-level frames, odd client or even server IDs otherwise).
    pub stream_id: u32,
    /// Packed 4-bit `MUX_KIND_*` in bits `28..32` and 28-bit payload length, credit, or code in bits `0..28`.
    pub kind_and_len: u32,
}

impl MuxFrameHeader {
    /// Packs `stream_id`, 4-bit `kind`, and 28-bit `field`, returning `None` when either overflows its bit width.
    pub const fn new(stream_id: u32, kind: u8, field: u32) -> Option<Self> {
        if kind > 0xF || field > MUX_MAX_FIELD {
            return None;
        }
        Some(Self {
            stream_id,
            kind_and_len: (kind as u32) << MUX_FIELD_BITS | field,
        })
    }

    /// Extracts the 4-bit `MUX_KIND_*` frame kind from `kind_and_len`.
    pub const fn kind(&self) -> u8 {
        (self.kind_and_len >> MUX_FIELD_BITS) as u8
    }

    /// Extracts the 28-bit length, credit delta, or error code from `kind_and_len`.
    pub const fn field(&self) -> u32 {
        self.kind_and_len & MUX_MAX_FIELD
    }

    /// Serializes this frame header into its 8-byte little-endian wire representation.
    pub fn to_le_bytes(&self) -> [u8; 8] {
        bytemuck::cast(*self)
    }

    /// Deserializes an 8-byte little-endian wire prefix into a `MuxFrameHeader`.
    pub fn from_le_bytes(bytes: &[u8; 8]) -> Self {
        bytemuck::cast(*bytes)
    }
}

/// Validation failure returned when a `nak/1` request, response, or Flight 1 header breaks the wire contract.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum WireError {
    /// Header `wire_version` differed from `NAK1_WIRE_VERSION`.
    UnsupportedVersion(u8),
    /// Header `wire_op` was outside the operations valid for this header type.
    UnknownOp(u8),
    /// Header set flag bits not allowed for this header or status.
    UnknownFlags(u16),
    /// Response `outcome` was outside `OUTCOME_OK..=OUTCOME_RETRY_1RTT`.
    UnknownOutcome(u8),
    /// Flight 1 response `status` was outside `FLIGHT1_NAK_FOLLOWS..=FLIGHT1_RETRY_1RTT`.
    UnknownStatus(u8),
    /// A reserved header field carried a nonzero value.
    ReservedNotZero,
    /// A Flight 1 request carried a `client_abi_version` of `0`.
    MissingClientAbiVersion,
    /// A control operation, a gateway error or a retry carried a nonzero `content_type`.
    ContentType(u16),
    /// `slug_len` exceeded `MAX_SLUG_BYTES` or was nonzero where forbidden.
    SlugLength(u16),
    /// `path_len` was zero, exceeded `MAX_ROUTE_BYTES`, or was nonzero on a control op.
    PathLength(u16),
    /// `meta_len` exceeded the client or upstream cap, or was nonzero on a control op.
    MetaLength(u16),
    /// `body_len` exceeded `MAX_SQE_SEND_BYTES_PER_FRAME` or was nonzero on a control op.
    BodyLength(u32),
    /// `body_len_hint` exceeded `MAX_RESPONSE_BYTES` (and was not `0xFFFF_FFFF`), or was nonzero on retry.
    BodyLengthHint(u32),
    /// Flight 1 `nak_len` fell outside the allowed range for its `status`.
    NakLength(u32),
    /// `OUTCOME_GATEWAY_ERROR` carried 0 or a client-local `code`, or `OUTCOME_RETRY_1RTT` carried a nonzero one.
    TransportCode(u32),
    /// `REQ_FLAG_0RTT` was set on a non-idempotent op, with metadata, or past `MAX_0RTT_REPLAY_BYTES`.
    EarlyDataNotAllowed,
}

impl fmt::Display for WireError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedVersion(version) => {
                write!(
                    f,
                    "wire version {version}, and this build speaks version {NAK1_WIRE_VERSION}"
                )
            }
            Self::UnknownOp(op) => write!(f, "the unknown operation {op}"),
            Self::UnknownFlags(flags) => write!(f, "the unknown flags 0x{flags:04x}"),
            Self::UnknownOutcome(outcome) => write!(f, "the unknown outcome {outcome}"),
            Self::UnknownStatus(status) => write!(f, "the unknown status {status}"),
            Self::ReservedNotZero => f.write_str("a reserved field that is not zero"),
            Self::MissingClientAbiVersion => f.write_str("a client ABI version of 0"),
            Self::ContentType(content_type) => write!(f, "the content type {content_type} on a message without a body"),
            Self::SlugLength(len) => write!(f, "an app name of {len} bytes, out of range"),
            Self::PathLength(len) => write!(f, "a route of {len} bytes, out of range"),
            Self::MetaLength(len) => write!(f, "metadata of {len} bytes, out of range"),
            Self::BodyLength(len) => write!(f, "a body of {len} bytes, out of range"),
            Self::BodyLengthHint(len) => write!(f, "an announced body of {len} bytes, out of range"),
            Self::NakLength(len) => write!(f, "an app image of {len} bytes, out of range for its status"),
            Self::TransportCode(code) => write!(f, "the transport code {code}, out of range for its outcome"),
            Self::EarlyDataNotAllowed => f.write_str("early data on a request that allows none"),
        }
    }
}

/// Validation failure returned by `validate_meta_bytes` on untrusted metadata pairs.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum MetaError {
    /// Slice ended mid-header, mid-key, or mid-value.
    Truncated,
    /// Pair count exceeded the caller's `max_pairs` ceiling.
    TooManyPairs,
    /// Key was empty or contained bytes outside lowercase ASCII letters, digits, and `-`.
    InvalidKey,
    /// Client metadata key started with the reserved `nak-` prefix.
    ReservedKey,
}

/// Iterator over packed little-endian `(u16 key_len, u16 val_len, key, val)` metadata pairs.
///
/// Yields `Ok((key, value))` for each complete pair without checking pair counts or key-character rules (call
/// `validate_meta_bytes` first on untrusted input). A pair whose length runs past the end of the slice yields
/// `Err(MetaError::Truncated)` and ends iteration.
#[derive(Clone, Debug)]
pub struct MetaPairs<'a> {
    rest: &'a [u8],
}

impl<'a> MetaPairs<'a> {
    /// Creates an iterator starting at the first byte of `bytes`.
    pub fn new(bytes: &'a [u8]) -> Self {
        Self { rest: bytes }
    }

    /// The bytes after the last pair yielded, empty once the iteration ended.
    pub fn rest(&self) -> &'a [u8] {
        self.rest
    }
}

impl<'a> Iterator for MetaPairs<'a> {
    type Item = Result<(&'a [u8], &'a [u8]), MetaError>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.rest.is_empty() {
            return None;
        }
        let rest = core::mem::take(&mut self.rest);
        Some(match split_meta_pair(rest) {
            Some(split) => {
                self.rest = split.rest;
                Ok((split.key, split.value))
            }
            None => Err(MetaError::Truncated),
        })
    }
}

/// Validation failure returned by `parse_catalog` on an untrusted `CatalogBody`.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum CatalogError {
    /// Catalog payload exceeded `MAX_CATALOG_BYTES`.
    TooLarge(usize),
    /// Input ended before the declared app entries and peer URLs finished.
    Truncated,
    /// An app entry's reserved 16-bit field was nonzero.
    ReservedNotZero,
    /// An app entry slug failed `is_valid_slug` or UTF-8 validation.
    InvalidSlug,
    /// Catalog app slugs are out of strictly ascending byte order or contain a duplicate.
    SlugOrder,
    /// A peer URL was empty, exceeded `MAX_CATALOG_PEER_URL_BYTES`, or failed metadata string validation.
    PeerUrl,
    /// Extra bytes remained after the declared app entries and peer URLs.
    TrailingBytes,
}

impl fmt::Display for CatalogError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLarge(len) => write!(f, "is {len} bytes long, above {MAX_CATALOG_BYTES}"),
            Self::Truncated => f.write_str("is cut short"),
            Self::ReservedNotZero => f.write_str("has an app entry whose reserved field is not zero"),
            Self::InvalidSlug => f.write_str("has an app name that is not valid"),
            Self::SlugOrder => f.write_str("has app names out of order or twice"),
            Self::PeerUrl => f.write_str("has a peer address that is empty, too long or holds a refused character"),
            Self::TrailingBytes => f.write_str("has bytes after its last entry"),
        }
    }
}

/// Zero-copy validated view over a `CatalogBody` returned by `parse_catalog`.
#[derive(Copy, Clone, Debug)]
pub struct CatalogView<'a> {
    apps: &'a [u8],
    peers: &'a [u8],
}

impl<'a> CatalogView<'a> {
    /// Iterates over every app of the catalog in strictly ascending slug order, each one readable or not by this client.
    pub fn entries(&self) -> impl Iterator<Item = CatalogItem<'a>> + use<'a> {
        let mut rest = self.apps;
        core::iter::from_fn(move || {
            let split = split_catalog_entry(rest).ok()?;
            rest = split.rest;
            Some(split.entry)
        })
    }

    /// Iterates over every validated peer URL string declared in the catalog.
    pub fn peers(&self) -> impl Iterator<Item = &'a str> + use<'a> {
        let mut rest = self.peers;
        core::iter::from_fn(move || {
            let peer = split_catalog_peer(rest).ok()?;
            rest = peer.rest;
            Some(peer.url)
        })
    }
}

/// An app of a catalog. The framing of the catalog is strict, and the header and the TLV records of an app this client
/// cannot read, such as one of a newer `abi_version`, leave only its slug, so a newer server can list apps that an older
/// client hides.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum CatalogItem<'a> {
    /// An app whose header and TLV records this client reads.
    Readable(CatalogEntry<'a>),
    /// An app whose header or TLV records this client cannot read.
    Unreadable {
        /// App slug, as `CatalogEntry::slug`.
        slug: &'a str,
    },
}

impl<'a> CatalogItem<'a> {
    /// The slug of the app, readable or not.
    pub fn slug(&self) -> &'a str {
        match self {
            Self::Readable(entry) => entry.slug,
            Self::Unreadable { slug } => slug,
        }
    }
}

/// Parsed catalog entry whose `.nak` signature has not been verified yet.
#[rustfmt::skip]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct CatalogEntry<'a> {
    /// App slug (`a-z`, `0-9`, `-`, `_`, or empty for the root app).
    pub slug         : &'a str,
    /// Validated 160-byte `NakHeader` of the app.
    pub header       : NakHeader,
    /// SHA-256 digest of the app payload (`code`, `.rodata`, `.data`) covered by the header signature.
    pub payload_hash : [u8; 32],
    /// Raw signed trailing TLV slice carrying app metadata.
    pub trailing_tlv : &'a [u8],
    /// Optional validated app title extracted from `trailing_tlv`.
    pub title        : Option<&'a str>,
    /// Optional validated app description extracted from `trailing_tlv`.
    pub description  : Option<&'a str>,
    /// Optional key chain extracted from `trailing_tlv`, whose shape was checked and whose signatures were not.
    pub key_chain    : Option<&'a [u8]>,
}

impl CatalogEntry<'_> {
    /// Total `.nak` image size in bytes (`NakHeader`, payload sections, and `trailing_tlv`).
    pub fn image_size(&self) -> u32 {
        // @INVARIANT `from_header` capped every section and `parse_trailing_tlv` capped the TLV records, keeping the sum
        // within `MAX_IMAGE_BYTES`
        size_of::<NakHeader>() as u32
            + self.header.code_size
            + self.header.rodata_size
            + self.header.data_size
            + self.trailing_tlv.len() as u32
    }
}

/// Returns `true` for valid slugs (`a-z`, `0-9`, `-`, `_`, up to `MAX_SLUG_BYTES` bytes, or empty for the root app).
pub fn is_valid_slug(slug: &[u8]) -> bool {
    slug.len() <= MAX_SLUG_BYTES
        && slug
            .iter()
            .all(|&byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b'_'))
}

/// Returns the wire version of the server that reset a request with `code`, for a code in the range that starts at
/// `ERR_WIRE_VERSION_BASE`.
pub const fn wire_version_from_reset(code: u64) -> Option<u8> {
    let base = ERR_WIRE_VERSION_BASE as u64;
    if code >= base && code - base <= u8::MAX as u64 {
        Some((code - base) as u8)
    } else {
        None
    }
}

/// Validates a client `RequestHeader` (excluding the variable-length slug, route, and metadata bytes).
pub fn validate_request_header(header: &RequestHeader) -> Result<(), WireError> {
    validate_header_fields(header, MAX_SQE_META_BYTES)
}

/// Validates a `RequestHeader` that `nakd` forwards to an upstream, a `QUERY`, `ACTION` or `STREAM` without a slug or
/// flags whose metadata may reach `MAX_UPSTREAM_META_BYTES` with the pairs that `nakd` appends.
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
/// 2. `meta_len` bytes of packed metadata pairs, up to `MAX_UPSTREAM_META_BYTES` bytes and `MAX_UPSTREAM_META_PAIRS`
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
/// - `OUTCOME_GATEWAY_ERROR` requires `content_type == 0` and a `code` of a server, any nonzero code apart from the
///   client-local `TRANSPORT_ERR_NO_NETWORK_ORIGIN`, `TRANSPORT_ERR_OUT_OF_MEMORY`, `TRANSPORT_ERR_QUIC_UNAVAILABLE` and
///   `TRANSPORT_ERR_INTEGRITY`, and is relayed to the client as received, except that `TRANSPORT_ERR_BUSY` on
///   `WIRE_OP_ACTION` is rewritten to `TRANSPORT_ERR_UPSTREAM_UNAVAILABLE` so clients do not retry an action the
///   upstream may have started. A code the client does not know reaches its guest as an unknown transport error.
/// - `OUTCOME_RETRY_1RTT` requires `content_type`, `code` and `body_len_hint` of 0 and is valid only when the request
///   carried `nak-early-data` set to `"1"`. Answering `OUTCOME_RETRY_1RTT` to any other request closes the connection
///   and answers the client with `TRANSPORT_ERR_PROTOCOL_ERROR`.
/// - Unary replies (`WIRE_OP_QUERY`, `WIRE_OP_ACTION`) and refused `WIRE_OP_STREAM` replies (any outcome other than
///   `OUTCOME_OK`) cap the response body at `MAX_RESPONSE_BYTES` (512 MiB).
/// - A `WIRE_OP_STREAM` answered with `OUTCOME_OK` and `body_len_hint == 0xFFFF_FFFF` lifts the 512 MiB body cap and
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
    if !matches!(header.wire_op, WIRE_OP_QUERY | WIRE_OP_ACTION | WIRE_OP_STREAM) {
        return Err(WireError::UnknownOp(header.wire_op));
    }
    if header.flags != 0 {
        return Err(WireError::UnknownFlags(header.flags));
    }
    if header.slug_len != 0 {
        return Err(WireError::SlugLength(header.slug_len));
    }
    validate_header_fields(header, MAX_UPSTREAM_META_BYTES)
}

/// Validates a 12-byte `ResponseHeader`, checking `reserved`, `outcome`, gateway error codes, and `body_len_hint`.
pub fn validate_response_header(header: &ResponseHeader) -> Result<(), WireError> {
    if header.reserved != 0 {
        return Err(WireError::ReservedNotZero);
    }
    match header.outcome {
        OUTCOME_OK | OUTCOME_APP_ERROR => {}
        OUTCOME_GATEWAY_ERROR => {
            // A code a later server adds reaches the guest as an unknown transport error, and the client-local ones stay
            // with the client
            let is_client_code = matches!(
                header.code,
                0 | TRANSPORT_ERR_NO_NETWORK_ORIGIN
                    | TRANSPORT_ERR_OUT_OF_MEMORY
                    | TRANSPORT_ERR_QUIC_UNAVAILABLE
                    | TRANSPORT_ERR_INTEGRITY
            );
            if is_client_code {
                return Err(WireError::TransportCode(header.code));
            }
            if header.content_type != 0 {
                return Err(WireError::ContentType(header.content_type));
            }
        }
        OUTCOME_RETRY_1RTT => {
            if header.content_type != 0 {
                return Err(WireError::ContentType(header.content_type));
            }
            if header.code != 0 {
                return Err(WireError::TransportCode(header.code));
            }
            if header.body_len_hint != 0 {
                return Err(WireError::BodyLengthHint(header.body_len_hint));
            }
        }
        outcome => return Err(WireError::UnknownOutcome(outcome)),
    }
    if header.body_len_hint != u32::MAX && header.body_len_hint > MAX_RESPONSE_BYTES {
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
    if header.client_abi_version == 0 {
        return Err(WireError::MissingClientAbiVersion);
    }
    if !(1..=MAX_ROUTE_BYTES).contains(&usize::from(header.path_len)) {
        return Err(WireError::PathLength(header.path_len));
    }
    Ok(())
}

/// Validates an 8-byte `Flight1ResponseHeader`, checking `status`, `flags`, `slug_len`, and `nak_len` bounds.
pub fn validate_flight1_response_header(header: &Flight1ResponseHeader) -> Result<(), WireError> {
    if header.flags & !FLIGHT1_HAS_ROUTE_PAYLOAD != 0 {
        return Err(WireError::UnknownFlags(u16::from(header.flags)));
    }
    if usize::from(header.slug_len) > MAX_SLUG_BYTES {
        return Err(WireError::SlugLength(header.slug_len));
    }
    let nak_lens = match header.status {
        FLIGHT1_NAK_FOLLOWS => size_of::<NakHeader>() as u64..=MAX_IMAGE_BYTES,
        FLIGHT1_NAK_UP_TO_DATE => 0..=0,
        FLIGHT1_CATALOG_FOLLOWS | FLIGHT1_NOT_FOUND | FLIGHT1_RETRY_1RTT => {
            if header.slug_len != 0 {
                return Err(WireError::SlugLength(header.slug_len));
            }
            if header.flags != 0 {
                return Err(WireError::UnknownFlags(u16::from(header.flags)));
            }
            if header.status == FLIGHT1_CATALOG_FOLLOWS {
                CATALOG_COUNTS_BYTES as u64..=MAX_CATALOG_BYTES as u64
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
pub fn validate_meta_bytes(bytes: &[u8], max_pairs: usize, forbid_nak_prefix: bool) -> Result<usize, MetaError> {
    let mut pairs = 0;
    for pair in MetaPairs::new(bytes) {
        let (key, _) = pair?;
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
    }
    Ok(pairs)
}

/// Parses an untrusted `CatalogBody` (`app_count`, `peer_count`, strictly ascending app entries, and peer URLs)
/// without verifying Ed25519 signatures.
pub fn parse_catalog(bytes: &[u8]) -> Result<CatalogView<'_>, CatalogError> {
    if bytes.len() > MAX_CATALOG_BYTES {
        return Err(CatalogError::TooLarge(bytes.len()));
    }
    let Some((counts, mut rest)) = bytes.split_first_chunk::<CATALOG_COUNTS_BYTES>() else {
        return Err(CatalogError::Truncated);
    };
    let &[app0, app1, app2, app3, peer0, peer1, peer2, peer3] = counts;
    let app_count = u32::from_le_bytes([app0, app1, app2, app3]);
    let peer_count = u32::from_le_bytes([peer0, peer1, peer2, peer3]);
    let apps_start = rest;
    let mut previous_slug: Option<&str> = None;
    for _ in 0..app_count {
        let split = split_catalog_entry(rest)?;
        if previous_slug.is_some_and(|previous| previous >= split.entry.slug()) {
            return Err(CatalogError::SlugOrder);
        }
        previous_slug = Some(split.entry.slug());
        rest = split.rest;
    }
    #[expect(clippy::indexing_slicing, reason = "rest is a tail of apps_start")]
    let apps = &apps_start[..apps_start.len() - rest.len()];
    let peers_start = rest;
    for _ in 0..peer_count {
        rest = split_catalog_peer(rest)?.rest;
    }
    #[expect(clippy::indexing_slicing, reason = "rest is a tail of peers_start")]
    let peers = &peers_start[..peers_start.len() - rest.len()];
    if !rest.is_empty() {
        return Err(CatalogError::TrailingBytes);
    }
    Ok(CatalogView { apps, peers })
}

struct SplitEntry<'a> {
    entry: CatalogItem<'a>,
    rest: &'a [u8],
}

struct SplitPeer<'a> {
    url: &'a str,
    rest: &'a [u8],
}

struct SplitMetaPair<'a> {
    key: &'a [u8],
    value: &'a [u8],
    rest: &'a [u8],
}

fn validate_header_fields(header: &RequestHeader, max_meta_len: usize) -> Result<(), WireError> {
    if header.wire_version != NAK1_WIRE_VERSION {
        return Err(WireError::UnsupportedVersion(header.wire_version));
    }
    if header.flags & !REQ_FLAG_0RTT != 0 {
        return Err(WireError::UnknownFlags(header.flags));
    }
    if usize::from(header.slug_len) > MAX_SLUG_BYTES {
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
            if !(1..=MAX_ROUTE_BYTES).contains(&usize::from(header.path_len)) {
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
    let Some((prefix, rest)) = bytes.split_first_chunk::<CATALOG_ENTRY_PREFIX_BYTES>() else {
        return Err(CatalogError::Truncated);
    };
    let &[slug0, slug1, reserved0, reserved1, tlv0, tlv1, tlv2, tlv3] = prefix;
    let slug_len = usize::from(u16::from_le_bytes([slug0, slug1]));
    let tlv_len = u32::from_le_bytes([tlv0, tlv1, tlv2, tlv3]) as usize;
    if u16::from_le_bytes([reserved0, reserved1]) != 0 {
        return Err(CatalogError::ReservedNotZero);
    }
    let Some((header_bytes, rest)) = rest.split_first_chunk::<{ size_of::<NakHeader>() }>() else {
        return Err(CatalogError::Truncated);
    };
    let Some((payload_hash, rest)) = rest.split_first_chunk::<PAYLOAD_HASH_BYTES>() else {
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
    let slug = core::str::from_utf8(slug).map_err(|_| CatalogError::InvalidSlug)?;
    let header: NakHeader = bytemuck::pod_read_unaligned(header_bytes);
    let entry = match parse_metadata(&header, trailing_tlv) {
        Some(metadata) => CatalogItem::Readable(CatalogEntry {
            slug,
            header,
            payload_hash: *payload_hash,
            trailing_tlv,
            title: metadata.title,
            description: metadata.description,
            key_chain: metadata.key_chain,
        }),
        None => CatalogItem::Unreadable { slug },
    };
    Ok(SplitEntry { entry, rest })
}

// The caps and text rules belong to the `abi_version` of an image, so an app this client cannot read is hidden whatever
// fails, keeping a newer or malformed entry from breaking the whole catalog
fn parse_metadata<'a>(header: &NakHeader, trailing_tlv: &'a [u8]) -> Option<TlvMetadata<'a>> {
    refuse_newer_abi(header).ok()?;
    SectionLayout::from_header(header).ok()?;
    parse_trailing_tlv(trailing_tlv).ok()
}

fn split_catalog_peer(bytes: &[u8]) -> Result<SplitPeer<'_>, CatalogError> {
    let Some((prefix, rest)) = bytes.split_first_chunk::<CATALOG_PEER_PREFIX_BYTES>() else {
        return Err(CatalogError::Truncated);
    };
    let url_len = usize::from(u16::from_le_bytes(*prefix));
    if !(1..=MAX_CATALOG_PEER_URL_BYTES).contains(&url_len) {
        return Err(CatalogError::PeerUrl);
    }
    let Some((url, rest)) = rest.split_at_checked(url_len) else {
        return Err(CatalogError::Truncated);
    };
    let url = validate_metadata_str(url, MAX_CATALOG_PEER_URL_BYTES).map_err(|_| CatalogError::PeerUrl)?;
    Ok(SplitPeer { url, rest })
}

fn split_meta_pair(bytes: &[u8]) -> Option<SplitMetaPair<'_>> {
    let (&[key0, key1, value0, value1], rest) = bytes.split_first_chunk::<META_PAIR_PREFIX_BYTES>()?;
    let (key, rest) = rest.split_at_checked(usize::from(u16::from_le_bytes([key0, key1])))?;
    let (value, rest) = rest.split_at_checked(usize::from(u16::from_le_bytes([value0, value1])))?;
    Some(SplitMetaPair { key, value, rest })
}

const _: () = {
    use core::mem::{align_of, offset_of, size_of};

    // Verify wire sizes, field offsets, zero padding, and cap bounds for nak/1 and TCP mux headers (little endian)
    assert!(size_of::<RequestHeader>() == 16 && align_of::<RequestHeader>() == 4);
    assert!(offset_of!(RequestHeader, wire_version) == 0);
    assert!(offset_of!(RequestHeader, wire_op) == 1);
    assert!(offset_of!(RequestHeader, flags) == 2);
    assert!(offset_of!(RequestHeader, content_type) == 4);
    assert!(offset_of!(RequestHeader, slug_len) == 6);
    assert!(offset_of!(RequestHeader, path_len) == 8);
    assert!(offset_of!(RequestHeader, meta_len) == 10);
    assert!(offset_of!(RequestHeader, body_len) == 12);
    assert!(size_of::<ResponseHeader>() == 12 && align_of::<ResponseHeader>() == 4);
    assert!(offset_of!(ResponseHeader, outcome) == 0);
    assert!(offset_of!(ResponseHeader, reserved) == 1);
    assert!(offset_of!(ResponseHeader, content_type) == 2);
    assert!(offset_of!(ResponseHeader, code) == 4);
    assert!(offset_of!(ResponseHeader, body_len_hint) == 8);
    assert!(size_of::<Flight1RequestHeader>() == 40 && align_of::<Flight1RequestHeader>() == 2);
    assert!(offset_of!(Flight1RequestHeader, wire_version) == 0);
    assert!(offset_of!(Flight1RequestHeader, wire_op) == 1);
    assert!(offset_of!(Flight1RequestHeader, flags) == 2);
    assert!(offset_of!(Flight1RequestHeader, path_len) == 4);
    assert!(offset_of!(Flight1RequestHeader, client_abi_version) == 6);
    assert!(offset_of!(Flight1RequestHeader, cached_nak_sha256) == 8);
    assert!(size_of::<Flight1ResponseHeader>() == 8 && align_of::<Flight1ResponseHeader>() == 4);
    assert!(offset_of!(Flight1ResponseHeader, status) == 0);
    assert!(offset_of!(Flight1ResponseHeader, flags) == 1);
    assert!(offset_of!(Flight1ResponseHeader, slug_len) == 2);
    assert!(offset_of!(Flight1ResponseHeader, nak_len) == 4);
    assert!(size_of::<MuxFrameHeader>() == 8 && align_of::<MuxFrameHeader>() == 4);
    assert!(offset_of!(MuxFrameHeader, stream_id) == 0);
    assert!(offset_of!(MuxFrameHeader, kind_and_len) == 4);
    assert!(MAX_REQUEST_HEADERS_BYTES == 8272 && MAX_RESPONSE_HEADERS_BYTES == 72);
    assert!(MAX_ROUTE_BYTES <= u16::MAX as usize);
    assert!(MAX_UPSTREAM_META_BYTES <= u16::MAX as usize);
    assert!(MUX_MAX_RESP_STREAM_CREDIT <= MUX_MAX_FIELD);
    assert!(MAX_SQE_RECV_BYTES < MUX_MAX_RESP_STREAM_CREDIT);
    assert!(MUX_MAX_DATA_PAYLOAD <= MUX_MAX_FIELD);
    assert!(MUX_INITIAL_REQ_STREAM_CREDIT >= MAX_REQUEST_HEADERS_BYTES);
    assert!(MUX_INITIAL_REQ_STREAM_CREDIT <= MUX_MAX_REQ_STREAM_CREDIT);
    assert!(MUX_MAX_REQ_STREAM_CREDIT <= MUX_INITIAL_REQ_CONN_CREDIT);
    assert!(MAX_CATALOG_BYTES <= u32::MAX as usize);
};

#[cfg(test)]
mod tests;
