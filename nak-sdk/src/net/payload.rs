//! Response payloads and error types for [`super::Query`], [`super::Action`], and [`super::Stream`].

use nak_abi::wire::{
    TRANSPORT_ERR_BUSY, TRANSPORT_ERR_CONNECT_FAILED, TRANSPORT_ERR_INTEGRITY, TRANSPORT_ERR_INVALID_ARG,
    TRANSPORT_ERR_NO_NETWORK_ORIGIN, TRANSPORT_ERR_NOT_FOUND, TRANSPORT_ERR_OUT_OF_MEMORY, TRANSPORT_ERR_OVERSIZED,
    TRANSPORT_ERR_PROTOCOL_ERROR, TRANSPORT_ERR_QUIC_UNAVAILABLE, TRANSPORT_ERR_RATE_LIMITED,
    TRANSPORT_ERR_REQUEST_TOO_LARGE, TRANSPORT_ERR_RESET_OR_TRUNCATED, TRANSPORT_ERR_TIMEOUT,
    TRANSPORT_ERR_TOO_MANY_OPS, TRANSPORT_ERR_UPSTREAM_UNAVAILABLE,
};

/// Borrowed response or application-error body carrying raw bytes, format tag, and server status or error code.
#[derive(Clone, Copy)]
pub struct Payload<'a> {
    pub(super) bytes: &'a [u8],
    pub(super) content_type: u16,
    pub(super) code: u32,
    pub(super) is_utf8: bool,
}

impl<'a> Payload<'a> {
    /// Raw body bytes.
    pub fn bytes(&self) -> &'a [u8] {
        self.bytes
    }

    /// Body as `&str` when the Host verified valid UTF-8 on arrival or [`super::Stream::next_message`] verified the
    /// message, or `None` otherwise.
    pub fn text(&self) -> Option<&'a str> {
        // @SAFETY the Host sets `CQE_UTF8` and `Stream::next_message` sets `is_utf8` only after validating the body
        // bytes, which stay immutable through the end of the frame
        self.is_utf8
            .then(|| unsafe { core::str::from_utf8_unchecked(self.bytes) })
    }

    /// Wire format tag (`CONTENT_*`) reported by the server, or `0` (`CONTENT_BYTES`) when unspecified.
    pub fn content_type(&self) -> u16 {
        self.content_type
    }

    /// Application status code on an `Ok` response or error code on a [`NetError::App`] response.
    pub fn code(&self) -> u32 {
        self.code
    }
}

/// Failure outcome of a [`super::Query`], [`super::Action`], or [`super::Stream`] request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NetError {
    /// Server handler rejected the request with this application error code (inspect `error_body` for any payload).
    App(u32),
    /// Local validation, resource limit, transport, or gateway failure before a complete handler response arrived.
    Transport(TransportError),
    /// Request was cancelled. Cancelling an in-flight `Action` leaves whether it executed on the server unknown.
    Cancelled,
}

impl NetError {
    /// Short user-facing description of the error, without pulling `core::fmt::Debug` into the guest binary.
    ///
    /// For [`NetError::App`], prefer `error_body().and_then(|body| body.text())` when the server sent a message,
    /// and fall back to this text otherwise.
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::App(_) => "request rejected",
            Self::Transport(error) => error.as_str(),
            Self::Cancelled => "request cancelled",
        }
    }
}

/// Transport, gateway, and local resource errors corresponding to `nak_abi::wire::TRANSPORT_ERR_*`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransportError {
    /// Malformed route, parameter count, metadata key (`a-z`, `0-9`, `-`) or size, or single-request byte overflow.
    InvalidArg,
    /// Server or gateway rejected the request because concurrent in-flight calls exceeded its limit.
    TooManyOps,
    /// Server queue, memory gate, or worker pool was saturated.
    Busy,
    /// Guest was opened from a local `.nak` file without a remote server origin.
    NoNetworkOrigin,
    /// Dialing or handshaking with the server failed.
    ConnectFailed,
    /// Request exceeded its timeout before completing.
    Timeout,
    /// Response exceeded the handle's receive buffer (`Query` retries once up to 16 MiB when length is known).
    Oversized,
    /// Connection or stream reset before the full response body arrived.
    ResetOrTruncated,
    /// Server had zero matching routes or resources for the requested path.
    NotFound,
    /// Server gateway could not reach its backing upstream service.
    UpstreamUnavailable,
    /// Client exceeded a server rate limit.
    RateLimited,
    /// Peer or upstream violated the `nak/1` wire protocol.
    ProtocolError,
    /// Guest heap, 256-slot handle table, Frame Arena, or server buffer allocation ran out of room.
    OutOfMemory,
    /// Request set `quic_only` while the origin was connected over the TCP fallback.
    QuicUnavailable,
    /// The server refused a request body larger than the memory it gives one request.
    RequestTooLarge,
    /// Fetched asset differed in byte length or SHA-256 from the app's signed asset index.
    Integrity,
    /// Unrecognized transport error code introduced by a newer Host or server.
    Other(u32),
}

impl TransportError {
    /// Short user-facing description of the error, without pulling `core::fmt::Debug` into the guest binary.
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::InvalidArg => "invalid request",
            Self::TooManyOps => "too many requests",
            Self::Busy => "server busy",
            Self::NoNetworkOrigin => "no network origin",
            Self::ConnectFailed => "connection failed",
            Self::Timeout => "request timed out",
            Self::Oversized => "response too large",
            Self::ResetOrTruncated => "connection reset",
            Self::NotFound => "not found",
            Self::UpstreamUnavailable => "service unavailable",
            Self::RateLimited => "rate limited",
            Self::ProtocolError => "protocol error",
            Self::OutOfMemory => "out of memory",
            Self::QuicUnavailable => "QUIC unavailable",
            Self::RequestTooLarge => "request too large",
            Self::Integrity => "file differs from its signed hash",
            Self::Other(_) => "unknown transport error",
        }
    }

    pub(super) fn from_code(code: u32) -> Self {
        match code {
            TRANSPORT_ERR_INVALID_ARG => Self::InvalidArg,
            TRANSPORT_ERR_TOO_MANY_OPS => Self::TooManyOps,
            TRANSPORT_ERR_BUSY => Self::Busy,
            TRANSPORT_ERR_NO_NETWORK_ORIGIN => Self::NoNetworkOrigin,
            TRANSPORT_ERR_CONNECT_FAILED => Self::ConnectFailed,
            TRANSPORT_ERR_TIMEOUT => Self::Timeout,
            TRANSPORT_ERR_OVERSIZED => Self::Oversized,
            TRANSPORT_ERR_RESET_OR_TRUNCATED => Self::ResetOrTruncated,
            TRANSPORT_ERR_NOT_FOUND => Self::NotFound,
            TRANSPORT_ERR_UPSTREAM_UNAVAILABLE => Self::UpstreamUnavailable,
            TRANSPORT_ERR_RATE_LIMITED => Self::RateLimited,
            TRANSPORT_ERR_PROTOCOL_ERROR => Self::ProtocolError,
            TRANSPORT_ERR_OUT_OF_MEMORY => Self::OutOfMemory,
            TRANSPORT_ERR_QUIC_UNAVAILABLE => Self::QuicUnavailable,
            TRANSPORT_ERR_REQUEST_TOO_LARGE => Self::RequestTooLarge,
            TRANSPORT_ERR_INTEGRITY => Self::Integrity,
            code => Self::Other(code),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{NetError, TransportError};

    #[test]
    fn net_and_transport_errors_have_non_empty_static_labels() {
        let transport_variants = [
            TransportError::InvalidArg,
            TransportError::TooManyOps,
            TransportError::Busy,
            TransportError::NoNetworkOrigin,
            TransportError::ConnectFailed,
            TransportError::Timeout,
            TransportError::Oversized,
            TransportError::ResetOrTruncated,
            TransportError::NotFound,
            TransportError::UpstreamUnavailable,
            TransportError::RateLimited,
            TransportError::ProtocolError,
            TransportError::OutOfMemory,
            TransportError::QuicUnavailable,
            TransportError::RequestTooLarge,
            TransportError::Integrity,
            TransportError::Other(999),
        ];
        for variant in transport_variants {
            assert!(!variant.as_str().is_empty());
            assert_eq!(NetError::Transport(variant).as_str(), variant.as_str());
        }
        assert_eq!(NetError::App(422).as_str(), "request rejected");
        assert_eq!(NetError::Cancelled.as_str(), "request cancelled");
    }
}
