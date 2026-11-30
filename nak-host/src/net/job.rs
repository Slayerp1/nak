//! Per-ticket in-flight image or symbol-table request and incremental response parser.
//! Validates the response header and slug once before reading the exact announced body length.

use std::mem;
use std::time::Instant;

use nak_abi::nak_file::MAX_SYM_SIZE;
use nak_abi::wire::{
    FLIGHT1_CATALOG_FOLLOWS, FLIGHT1_HAS_ROUTE_PAYLOAD, FLIGHT1_NAK_FOLLOWS,
    FLIGHT1_NAK_UP_TO_DATE, FLIGHT1_NOT_FOUND, FLIGHT1_RETRY_1RTT, Flight1RequestHeader,
    Flight1ResponseHeader, MAX_SLUG_LEN, NAK1_WIRE_VERSION, OUTCOME_OK, OUTCOME_RETRY_1RTT,
    REQ_FLAG_0RTT, RequestHeader, ResponseHeader, WIRE_OP_FETCH_SYM, WIRE_OP_OPEN_APP,
    is_valid_slug, validate_flight1_response_header, validate_response_header,
};

use super::connection::StreamKey;
use super::{LoadError, LoadPayload, LoadResult};

const FLIGHT1_RESPONSE_SIZE: usize = size_of::<Flight1ResponseHeader>();
const RESPONSE_SIZE: usize = size_of::<ResponseHeader>();
const HEAD_CAPACITY: usize = FLIGHT1_RESPONSE_SIZE + MAX_SLUG_LEN;

#[derive(Clone, Debug)]
pub(super) enum JobKind {
    Image,
    Symbols { slug: String },
}

impl JobKind {
    pub(super) fn build_failure(&self, error: &LoadError) -> LoadPayload {
        match self {
            Self::Image => LoadPayload::Image(Err(error.clone())),
            Self::Symbols { .. } => LoadPayload::Symbol(None),
        }
    }
}

#[derive(Copy, Clone, Debug)]
pub(super) struct Sent {
    pub(super) stream: StreamKey,
    pub(super) is_early: bool,
}

#[rustfmt::skip]
pub(super) struct Job {
    pub(super) ticket        : u64,
    pub(super) started       : Instant,
    pub(super) sent          : Option<Sent>,
    pub(super) tx_bytes      : usize,
    pub(super) rx_bytes      : usize,
    pub(super) first_byte_at : Option<Instant>,
    pub(super) has_retried   : bool,
    pub(super) is_reraced    : bool,
    kind  : JobKind,
    route : String,
    head  : Vec<u8>,
    body  : Option<Body>,
}

impl Job {
    pub(super) fn new(ticket: u64, kind: JobKind, route: &str, now: Instant) -> Self {
        Self {
            ticket,
            started: now,
            sent: None,
            tx_bytes: 0,
            rx_bytes: 0,
            first_byte_at: None,
            has_retried: false,
            is_reraced: false,
            kind,
            route: route.to_owned(),
            head: Vec::new(),
            body: None,
        }
    }

    pub(super) fn build_request(&self, is_early: bool) -> Vec<u8> {
        let flags = if is_early { REQ_FLAG_0RTT } else { 0 };
        match &self.kind {
            JobKind::Image => {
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
        }
    }

    pub(super) fn mark_sent(&mut self, sent: Sent, tx_bytes: usize) {
        self.sent = Some(sent);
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
            let step = match self.kind {
                JobKind::Image => read_image_head(&self.head, may_retry),
                JobKind::Symbols { .. } => read_symbols_head(&self.head, may_retry),
            };
            let body = match step {
                HeadStep::Waiting => return JobProgress::Waiting,
                HeadStep::Resend => return JobProgress::Resend,
                HeadStep::Failed(error) => return self.fail(error),
                HeadStep::Body(body) => body,
            };
            let early_body = self.head.split_off(body.head_len);
            self.body.insert(body).bytes.extend_from_slice(&early_body);
        }
        let body = self.body.as_mut().expect("body initialized above");
        if body.bytes.len() + rest.len() > body.len {
            return self.fail(LoadError::Protocol(
                "response exceeded announced body length".to_owned(),
            ));
        }
        body.bytes.extend_from_slice(rest);
        if body.bytes.len() < body.len {
            return JobProgress::Waiting;
        }
        let bytes = mem::take(&mut body.bytes);
        JobProgress::Done(match &self.kind {
            JobKind::Image => Reply::Image {
                body: bytes,
                slug: mem::take(&mut body.slug),
            },
            JobKind::Symbols { .. } => Reply::Symbols(Some(bytes)),
        })
    }

    pub(super) fn end(&mut self) -> JobProgress {
        self.fail(LoadError::Truncated)
    }

    /// A job goes out at most twice. A job whose request is lost before a byte of its reply goes out once more, and a
    /// job that was not sent keeps its retry.
    pub(super) fn spend_retry(&mut self) -> bool {
        if self.sent.is_none() {
            return true;
        }
        if self.first_byte_at.is_some() || self.is_reraced {
            return false;
        }
        self.is_reraced = true;
        self.sent = None;
        true
    }

    pub(super) fn into_failure(self, error: &LoadError) -> LoadResult {
        LoadResult {
            ticket: self.ticket,
            payload: self.kind.build_failure(error),
        }
    }

    fn fail(&self, error: LoadError) -> JobProgress {
        match self.kind {
            JobKind::Image => JobProgress::Failed(error),
            JobKind::Symbols { .. } => JobProgress::Done(Reply::Symbols(None)),
        }
    }
}

pub(super) enum JobProgress {
    Waiting,
    Resend,
    Done(Reply),
    Failed(LoadError),
}

pub(super) enum Reply {
    Image { body: Vec<u8>, slug: String },
    Symbols(Option<Vec<u8>>),
}

enum HeadStep {
    Waiting,
    Resend,
    Failed(LoadError),
    Body(Body),
}

struct Body {
    head_len: usize,
    len: usize,
    slug: String,
    bytes: Vec<u8>,
}

impl Body {
    fn reserve(head_len: usize, len: usize, slug: String) -> HeadStep {
        HeadStep::Body(Self {
            head_len,
            len,
            slug,
            bytes: Vec::with_capacity(len),
        })
    }
}

fn read_image_head(head: &[u8], may_retry: bool) -> HeadStep {
    let Some(header) = head.first_chunk::<FLIGHT1_RESPONSE_SIZE>() else {
        return HeadStep::Waiting;
    };
    let header = Flight1ResponseHeader::from_le_bytes(header);
    if let Err(error) = validate_flight1_response_header(&header) {
        return HeadStep::Failed(LoadError::Protocol(format!("{error:?}")));
    }
    match header.status {
        FLIGHT1_NAK_FOLLOWS => {}
        FLIGHT1_CATALOG_FOLLOWS => return HeadStep::Failed(LoadError::Catalog),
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
    Body::reserve(head_len, header.nak_len as usize, slug)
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
        OUTCOME_OK if u64::from(header.body_len_hint) <= MAX_SYM_SIZE => {
            Body::reserve(RESPONSE_SIZE, header.body_len_hint as usize, String::new())
        }
        _ => refused("symbol table unavailable"),
    }
}

#[cfg(any(test, fuzzing))]
pub(crate) mod fuzz;
#[cfg(test)]
mod tests;
