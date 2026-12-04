//! Per-ticket in-flight request state for app loads, catalogs, symbol tables, and guest calls, with incremental
//! response parsing. Validates the response header and any slug before reading payload bytes.

use std::time::{Duration, Instant};

use bytes::Bytes;

use nak_abi::nak_file::MAX_SYM_SIZE;
use nak_abi::queue::{
    CQE_OUTCOME_TRANSPORT_ERROR, CQE_UTF8, SQE_DROP_ERROR_BODY, SQE_NO_0RTT, SQE_QUIC_ONLY,
};
use nak_abi::route::split_route;
use nak_abi::wire::{
    ERR_BODY_IGNORED, ERR_CANCELLED, ERR_OVERSIZED, FLIGHT1_CATALOG_FOLLOWS,
    FLIGHT1_HAS_ROUTE_PAYLOAD, FLIGHT1_NAK_FOLLOWS, FLIGHT1_NAK_UP_TO_DATE, FLIGHT1_NOT_FOUND,
    FLIGHT1_RETRY_1RTT, Flight1RequestHeader, Flight1ResponseHeader, MAX_0RTT_REPLAY_BYTES,
    MAX_SLUG_LEN, MUX_FILE_INITIAL_CREDIT, NAK1_WIRE_VERSION, OUTCOME_GATEWAY_ERROR, OUTCOME_OK,
    OUTCOME_RETRY_1RTT, REQ_FLAG_0RTT, RequestHeader, ResponseHeader, TRANSPORT_ERR_BUSY,
    TRANSPORT_ERR_OVERSIZED, WIRE_OP_ACTION, WIRE_OP_FETCH_SYM, WIRE_OP_OPEN_APP, WIRE_OP_QUERY,
    is_valid_slug, validate_flight1_response_header, validate_response_header,
};

use super::connection::StreamKey;
use super::{CallRequest, CallResult, LoadError};
use crate::pins::HostPin;
use nak_transport::Transport;

pub(super) const LOAD_TIMEOUT: Duration = Duration::from_secs(30);
const FLIGHT1_RESPONSE_SIZE: usize = size_of::<Flight1ResponseHeader>();
const REQUEST_SIZE: usize = size_of::<RequestHeader>();
const RESPONSE_SIZE: usize = size_of::<ResponseHeader>();
const HEAD_CAPACITY: usize = FLIGHT1_RESPONSE_SIZE + MAX_SLUG_LEN;
const ROOT_PATH: &str = "/";
const LONG_CALL_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone, Debug)]
pub(super) enum JobKind {
    Load,
    Symbols { slug: String },
    Call(Box<CallRequest>),
}

#[derive(Copy, Clone, Debug)]
pub(super) struct Sent {
    pub(super) stream: StreamKey,
    pub(super) is_early: bool,
}

#[rustfmt::skip]
pub(super) struct Job {
    pub(super) ticket         : u64,
    pub(super) started        : Instant,
    pub(super) deadline       : Instant,
    pub(super) sent           : Option<Sent>,
    pub(super) tx_bytes       : usize,
    pub(super) rx_bytes       : usize,
    pub(super) first_byte_at  : Option<Instant>,
    pub(super) has_retried    : bool,
    pub(super) is_reraced     : bool,
    /// Backoff deadline before a `Busy` retry may be sent.
    pub(super) retry_at       : Option<Instant>,
    pub(super) busy_retries   : u32,
    /// True for a fully sent `ACTION` kept alive briefly after its instance dropped without reporting a completion.
    pub(super) is_orphaned    : bool,
    /// Expected publisher key (`guest.key` on calls) verified on the connection before sending.
    pub(super) pin            : Option<HostPin>,
    /// Transport used on the most recent send, setting `CQE_DEGRADED` when a call ran over TCP.
    pub(super) last_transport : Option<Transport>,
    /// Connection round-trip estimate from the latest send or response, in microseconds.
    pub(super) rtt_us         : u64,
    pub(super) kind           : JobKind,
    route : String,
    head  : Vec<u8>,
    body  : Option<Body>,
}

impl Job {
    pub(super) fn new(ticket: u64, kind: JobKind, route: &str, now: Instant) -> Self {
        let deadline = match &kind {
            JobKind::Call(call) => call.deadline,
            JobKind::Load | JobKind::Symbols { .. } => now + LOAD_TIMEOUT,
        };
        Self {
            ticket,
            started: now,
            deadline,
            sent: None,
            tx_bytes: 0,
            rx_bytes: 0,
            first_byte_at: None,
            has_retried: false,
            is_reraced: false,
            retry_at: None,
            busy_retries: 0,
            is_orphaned: false,
            pin: None,
            last_transport: None,
            rtt_us: 0,
            kind,
            route: route.to_owned(),
            head: Vec::new(),
            body: None,
        }
    }

    /// Encodes the wire request header with any slug, path, and metadata (sent as a single `HEADERS` frame on TCP).
    pub(super) fn build_request_head(&self, is_early: bool) -> Vec<u8> {
        let flags = if is_early { REQ_FLAG_0RTT } else { 0 };
        match &self.kind {
            JobKind::Load => {
                let header = Flight1RequestHeader {
                    wire_version: NAK1_WIRE_VERSION,
                    wire_op: WIRE_OP_OPEN_APP,
                    flags,
                    path_len: self.route.len() as u16,
                    reserved: 0,
                    cached_nak_sha256: [0; 32],
                };
                [&header.to_le_bytes()[..], self.route.as_bytes()].concat()
            }
            JobKind::Symbols { slug } => {
                let header = RequestHeader {
                    wire_version: NAK1_WIRE_VERSION,
                    wire_op: WIRE_OP_FETCH_SYM,
                    flags,
                    slug_len: slug.len() as u16,
                    ..RequestHeader::default()
                };
                [&header.to_le_bytes()[..], slug.as_bytes()].concat()
            }
            JobKind::Call(call) => {
                let header = RequestHeader {
                    wire_version: NAK1_WIRE_VERSION,
                    wire_op: call.wire_op,
                    flags,
                    content_type: call.content_type,
                    slug_len: call.slug.len() as u16,
                    path_len: call.path.len() as u16,
                    meta_len: call.meta.len() as u16,
                    body_len: call.body.len() as u32,
                };
                let header = header.to_le_bytes();
                [
                    &header[..],
                    call.slug.as_bytes(),
                    call.path.as_bytes(),
                    &call.meta,
                ]
                .concat()
            }
        }
    }

    pub(super) fn request_body(&self) -> Bytes {
        match &self.kind {
            JobKind::Call(call) => call.body.clone(),
            JobKind::Load | JobKind::Symbols { .. } => Bytes::new(),
        }
    }

    /// Initial TCP response stream credit. Calls grant `recv_len + 1` bytes so responses exceeding `recv_len` are detected
    /// without buffering more.
    pub(super) fn calculate_response_credit(&self) -> u32 {
        match &self.kind {
            JobKind::Call(call) => call.recv_len + 1,
            JobKind::Load | JobKind::Symbols { .. } => MUX_FILE_INITIAL_CREDIT,
        }
    }

    /// Target TCP stream credit window replenished after consuming bytes (`0` for calls, which grant credit once on open).
    pub(super) fn read_window(&self) -> u32 {
        match &self.kind {
            JobKind::Call(_) => 0,
            JobKind::Load | JobKind::Symbols { .. } => MUX_FILE_INITIAL_CREDIT,
        }
    }

    /// Returns `true` when the request has not retried and satisfies `validate_header_fields` for `0-RTT` early data.
    pub(super) fn can_go_early(&self) -> bool {
        if self.has_retried || self.busy_retries > 0 {
            return false;
        }
        match &self.kind {
            JobKind::Load | JobKind::Symbols { .. } => true,
            JobKind::Call(call) => {
                let len = REQUEST_SIZE + call.slug.len() + call.path.len() + call.body.len();
                call.wire_op == WIRE_OP_QUERY
                    && call.meta.is_empty()
                    && call.flags & SQE_NO_0RTT == 0
                    && len <= MAX_0RTT_REPLAY_BYTES
            }
        }
    }

    pub(super) fn is_quic_only(&self) -> bool {
        matches!(&self.kind, JobKind::Call(call) if call.flags & SQE_QUIC_ONLY != 0)
    }

    /// Returns `true` when the request timeout exceeds `LONG_CALL_TIMEOUT` and requires connection keep-alive pings.
    pub(super) fn needs_keep_alive(&self) -> bool {
        matches!(&self.kind, JobKind::Call(call) if call.timeout > LONG_CALL_TIMEOUT)
    }

    pub(super) fn is_action(&self) -> bool {
        matches!(&self.kind, JobKind::Call(call) if call.wire_op == WIRE_OP_ACTION)
    }

    pub(super) fn instance(&self) -> Option<u64> {
        match &self.kind {
            JobKind::Call(call) => Some(call.instance),
            JobKind::Load | JobKind::Symbols { .. } => None,
        }
    }

    /// Returns `true` when a stream reset with `ERR_BUSY` is safe to retry. `nakd` emits `ERR_BUSY` resets after running
    /// the handler, so `ACTION` requests do not retry.
    pub(super) fn retries_busy_reset(&self) -> bool {
        !self.is_action()
    }

    pub(super) fn mark_sent(&mut self, sent: Sent, tx_bytes: usize) {
        self.sent = Some(sent);
        self.last_transport = Some(sent.stream.transport());
        self.tx_bytes = tx_bytes;
        self.rx_bytes = 0;
        self.first_byte_at = None;
        self.head.clear();
        self.body = None;
    }

    pub(super) fn take(&mut self, bytes: &[u8], now: Instant) -> JobProgress {
        if bytes.is_empty() {
            return JobProgress::Waiting;
        }
        self.first_byte_at.get_or_insert(now);
        self.rx_bytes += bytes.len();
        let mut rest = bytes;
        if self.body.is_none() {
            let room = HEAD_CAPACITY - self.head.len();
            let (into_head, after_head) = rest.split_at(rest.len().min(room));
            self.head.extend_from_slice(into_head);
            rest = after_head;
            let may_retry = self.sent.is_some_and(|sent| sent.is_early) && !self.has_retried;
            let step = match &self.kind {
                JobKind::Load => {
                    let is_root = split_route(&self.route).path == ROOT_PATH;
                    read_load_head(&self.head, may_retry, is_root)
                }
                JobKind::Symbols { .. } => read_symbols_head(&self.head, may_retry),
                JobKind::Call(call) => read_call_head(&self.head, call, may_retry),
            };
            let body = match step {
                HeadStep::Waiting => return JobProgress::Waiting,
                HeadStep::Resend => return JobProgress::Resend,
                HeadStep::Busy => return JobProgress::Busy,
                HeadStep::Failed(error) => return self.fail(error),
                HeadStep::Done(reply) => return JobProgress::Done(reply),
                HeadStep::Body(body) => body,
            };
            let early_body = self.head.split_off(body.head_len);
            self.body.insert(body).bytes.extend_from_slice(&early_body);
        }
        let body = self.body.as_mut().expect("body initialized above");
        if body.bytes.len() + rest.len() > body.len {
            if body.ends_at_fin {
                return JobProgress::Done(Reply::Call {
                    result: CallResult::fail(TRANSPORT_ERR_OVERSIZED),
                    stop_code: ERR_OVERSIZED,
                });
            }
            return self.fail(LoadError::Protocol(
                "response exceeded announced body length".to_owned(),
            ));
        }
        body.bytes.extend_from_slice(rest);
        if body.ends_at_fin || body.bytes.len() < body.len {
            return JobProgress::Waiting;
        }
        self.finish_body()
    }

    pub(super) fn end(&mut self) -> JobProgress {
        if self.body.as_ref().is_some_and(|body| body.ends_at_fin) {
            return self.finish_body();
        }
        self.fail(LoadError::Truncated)
    }

    /// Allows one resend when a connection drops before any response byte arrives. Unsent jobs keep their retry, while a
    /// sent `ACTION` does not resend because the server may already have executed it.
    pub(super) fn spend_retry(&mut self) -> bool {
        if self.sent.is_none() {
            return true;
        }
        if self.first_byte_at.is_some() || self.is_reraced || self.is_action() {
            return false;
        }
        self.is_reraced = true;
        self.sent = None;
        true
    }

    fn finish_body(&mut self) -> JobProgress {
        let Body { bytes, kind, .. } = self.body.take().expect("a body is read");
        JobProgress::Done(match kind {
            BodyKind::Image { slug } => Reply::Image { body: bytes, slug },
            BodyKind::Catalog => Reply::Catalog { body: bytes },
            BodyKind::Symbols => Reply::Symbols(Some(bytes)),
            BodyKind::Call { header } => Reply::Call {
                result: build_answer(&header, bytes),
                stop_code: ERR_CANCELLED,
            },
        })
    }

    fn fail(&self, error: LoadError) -> JobProgress {
        match self.kind {
            JobKind::Load | JobKind::Call(_) => JobProgress::Failed(error),
            JobKind::Symbols { .. } => JobProgress::Done(Reply::Symbols(None)),
        }
    }
}

pub(super) enum JobProgress {
    Waiting,
    Resend,
    Busy,
    Done(Reply),
    Failed(LoadError),
}

pub(super) enum Reply {
    Image {
        body: Vec<u8>,
        slug: String,
    },
    Catalog {
        body: Vec<u8>,
    },
    Symbols(Option<Vec<u8>>),
    /// Completed call result and the wire stop code used to close its stream.
    Call {
        result: CallResult,
        stop_code: u32,
    },
}

impl Reply {
    pub(super) fn stop_code(&self) -> u32 {
        match self {
            Self::Call { stop_code, .. } => *stop_code,
            Self::Image { .. } | Self::Catalog { .. } | Self::Symbols(_) => ERR_CANCELLED,
        }
    }

    /// Returns `true` when the server produced an application or asset reply eligible to refill the origin `Busy` bucket
    /// (excluding call transport or gateway errors and missing symbol tables).
    pub(super) fn is_answer(&self) -> bool {
        match self {
            Self::Image { .. } | Self::Catalog { .. } | Self::Symbols(Some(_)) => true,
            Self::Symbols(None) => false,
            Self::Call { result, .. } => result.outcome != CQE_OUTCOME_TRANSPORT_ERROR,
        }
    }
}

enum HeadStep {
    Waiting,
    Resend,
    Busy,
    Failed(LoadError),
    Done(Reply),
    Body(Body),
}

#[rustfmt::skip]
struct Body {
    head_len    : usize,
    /// Announced body length, or the maximum allowed byte length (`recv_len`) when reading until `FIN`.
    len         : usize,
    ends_at_fin : bool,
    kind        : BodyKind,
    bytes       : Vec<u8>,
}

impl Body {
    fn reserve(head_len: usize, len: usize, kind: BodyKind) -> HeadStep {
        HeadStep::Body(Self {
            head_len,
            len,
            ends_at_fin: false,
            kind,
            bytes: Vec::with_capacity(len),
        })
    }
}

enum BodyKind {
    Image { slug: String },
    Catalog,
    Symbols,
    Call { header: ResponseHeader },
}

// `nakd` answers a catalog only for the path `/`, so a catalog for any other path fails before its body is read
fn read_load_head(head: &[u8], may_retry: bool, is_root: bool) -> HeadStep {
    let Some(header) = head.first_chunk::<FLIGHT1_RESPONSE_SIZE>() else {
        return HeadStep::Waiting;
    };
    let header = Flight1ResponseHeader::from_le_bytes(header);
    if let Err(error) = validate_flight1_response_header(&header) {
        return HeadStep::Failed(LoadError::Protocol(format!("{error:?}")));
    }
    match header.status {
        FLIGHT1_NAK_FOLLOWS => {}
        FLIGHT1_CATALOG_FOLLOWS if is_root => {
            let len = header.nak_len as usize;
            return Body::reserve(FLIGHT1_RESPONSE_SIZE, len, BodyKind::Catalog);
        }
        FLIGHT1_CATALOG_FOLLOWS => {
            return HeadStep::Failed(LoadError::Protocol(
                "server returned an app catalog for a path other than /".to_owned(),
            ));
        }
        FLIGHT1_NOT_FOUND => return HeadStep::Failed(LoadError::NotFound),
        FLIGHT1_RETRY_1RTT if may_retry => return HeadStep::Resend,
        FLIGHT1_RETRY_1RTT => {
            return HeadStep::Failed(LoadError::Protocol(
                "server requested 0-RTT retry on a 1-RTT request".to_owned(),
            ));
        }
        FLIGHT1_NAK_UP_TO_DATE => {
            return HeadStep::Failed(LoadError::Protocol(
                "unexpected NakUpToDate response without a cached image".to_owned(),
            ));
        }
        status => {
            return HeadStep::Failed(LoadError::Protocol(format!(
                "unknown Flight 1 status {status}"
            )));
        }
    }
    if header.flags & FLIGHT1_HAS_ROUTE_PAYLOAD != 0 {
        return HeadStep::Failed(LoadError::Protocol(
            "unsupported Flight 1 route payload".to_owned(),
        ));
    }
    let head_len = FLIGHT1_RESPONSE_SIZE + usize::from(header.slug_len);
    if head_len > HEAD_CAPACITY {
        return HeadStep::Failed(LoadError::Protocol(format!(
            "slug exceeds {MAX_SLUG_LEN} bytes"
        )));
    }
    let Some(slug) = head.get(FLIGHT1_RESPONSE_SIZE..head_len) else {
        return HeadStep::Waiting;
    };
    // @SECURITY Validate the slug before reading the body since it feeds tab titles and `FETCH_SYM` requests
    if !is_valid_slug(slug) {
        return HeadStep::Failed(LoadError::Protocol(
            "invalid app slug in response".to_owned(),
        ));
    }
    let slug = String::from_utf8_lossy(slug).into_owned();
    Body::reserve(head_len, header.nak_len as usize, BodyKind::Image { slug })
}

fn read_symbols_head(head: &[u8], may_retry: bool) -> HeadStep {
    let Some(header) = head.first_chunk::<RESPONSE_SIZE>() else {
        return HeadStep::Waiting;
    };
    let header = ResponseHeader::from_le_bytes(header);
    let refused = |reason: &str| HeadStep::Failed(LoadError::Protocol(reason.to_owned()));
    if validate_response_header(&header).is_err() {
        return refused("invalid symbol response header");
    }
    match header.outcome {
        OUTCOME_RETRY_1RTT if may_retry => HeadStep::Resend,
        OUTCOME_OK if u64::from(header.body_len_hint) <= MAX_SYM_SIZE => Body::reserve(
            RESPONSE_SIZE,
            header.body_len_hint as usize,
            BodyKind::Symbols,
        ),
        _ => refused("symbol table unavailable"),
    }
}

// Check `RETRY_1RTT` and gateway `Busy` first, then complete immediately with `ERR_BODY_IGNORED` on dropped error
// bodies or zero-capacity `ACTION` calls before rejecting an oversized `body_len_hint`
fn read_call_head(head: &[u8], call: &CallRequest, may_retry: bool) -> HeadStep {
    let Some(header) = head.first_chunk::<RESPONSE_SIZE>() else {
        return HeadStep::Waiting;
    };
    let header = ResponseHeader::from_le_bytes(header);
    if validate_response_header(&header).is_err() {
        return HeadStep::Failed(LoadError::Protocol("invalid response header".to_owned()));
    }
    let hint = header.body_len_hint;
    let done =
        |result: CallResult, stop_code: u32| HeadStep::Done(Reply::Call { result, stop_code });
    match header.outcome {
        OUTCOME_RETRY_1RTT if may_retry => return HeadStep::Resend,
        OUTCOME_RETRY_1RTT => {
            return HeadStep::Failed(LoadError::Protocol(
                "server requested 0-RTT retry on a 1-RTT request".to_owned(),
            ));
        }
        OUTCOME_GATEWAY_ERROR if header.code == TRANSPORT_ERR_BUSY => return HeadStep::Busy,
        OUTCOME_GATEWAY_ERROR => {
            let result = CallResult {
                outcome: CQE_OUTCOME_TRANSPORT_ERROR,
                code: header.code,
                body_len_hint: hint,
                ..CallResult::default()
            };
            return done(result, ERR_CANCELLED);
        }
        _ => {}
    }
    let drops_error = header.outcome != OUTCOME_OK && call.flags & SQE_DROP_ERROR_BODY != 0;
    if drops_error || (call.wire_op == WIRE_OP_ACTION && call.recv_len == 0) {
        return done(build_answer(&header, Vec::new()), ERR_BODY_IGNORED);
    }
    if hint != u32::MAX && hint > call.recv_len {
        let result = CallResult {
            body_len_hint: hint,
            ..CallResult::fail(TRANSPORT_ERR_OVERSIZED)
        };
        return done(result, ERR_OVERSIZED);
    }
    let kind = BodyKind::Call { header };
    if hint != u32::MAX {
        return Body::reserve(RESPONSE_SIZE, hint as usize, kind);
    }
    HeadStep::Body(Body {
        head_len: RESPONSE_SIZE,
        len: call.recv_len as usize,
        ends_at_fin: true,
        kind,
        bytes: Vec::new(),
    })
}

fn build_answer(header: &ResponseHeader, body: Vec<u8>) -> CallResult {
    let flags = if str::from_utf8(&body).is_ok() {
        CQE_UTF8
    } else {
        0
    };
    CallResult {
        outcome: header.outcome,
        code: header.code,
        content_type: header.content_type,
        body_len_hint: header.body_len_hint,
        flags,
        body,
        rtt_us: 0,
    }
}

#[cfg(any(test, fuzzing))]
pub(crate) mod fuzz;
#[cfg(test)]
mod tests;
