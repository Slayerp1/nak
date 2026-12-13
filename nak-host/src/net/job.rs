//! Per-ticket in-flight request state for app loads, catalogs, symbol tables, and guest calls, with incremental
//! response parsing. Validates the response header and any slug before reading payload bytes.

use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use sha2::{Digest, Sha256};

use nak_abi::ABI_VERSION;
use nak_abi::nak_file::MAX_SYM_BYTES;
use nak_abi::queue::{
    CQE_MORE, CQE_OUTCOME_TRANSPORT_ERROR, CQE_UTF8, SQE_DROP_ERROR_BODY, SQE_NO_0RTT, SQE_QUIC_ONLY,
};
use nak_abi::route::{RouteParts, split_route, strip_slug};
use nak_abi::wire::{
    CLIENT_MAX_STREAM_WINDOW, CONTENT_UTF8, ERR_BODY_IGNORED, ERR_CANCELLED, ERR_OVERSIZED, FLIGHT1_CATALOG_FOLLOWS,
    FLIGHT1_HAS_ROUTE_PAYLOAD, FLIGHT1_NAK_FOLLOWS, FLIGHT1_NAK_UP_TO_DATE, FLIGHT1_NOT_FOUND, FLIGHT1_RETRY_1RTT,
    Flight1RequestHeader, Flight1ResponseHeader, MAX_0RTT_REPLAY_BYTES, MAX_SLUG_BYTES, MAX_SQE_RECV_BYTES,
    MAX_STREAM_CHUNK_BYTES, MUX_FILE_INITIAL_CREDIT, NAK1_WIRE_VERSION, OUTCOME_GATEWAY_ERROR, OUTCOME_OK,
    OUTCOME_RETRY_1RTT, REQ_FLAG_0RTT, RequestHeader, ResponseHeader, TRANSPORT_ERR_BUSY, TRANSPORT_ERR_OUT_OF_MEMORY,
    TRANSPORT_ERR_OVERSIZED, WIRE_OP_ACTION, WIRE_OP_FETCH_SYM, WIRE_OP_OPEN_APP, WIRE_OP_QUERY, WIRE_OP_STREAM,
    is_valid_slug, validate_flight1_response_header, validate_response_header,
};
use nak_transport::Transport;

use super::connection::{Conn, StreamKey};
use super::image_cache::CachedImage;
use super::{CallRequest, CallResult, DEFAULT_CALL_TIMEOUT_MS, LoadError, MAX_UTF8_BYTES, RouteClaim, find_whole_len};
use crate::pins::PinExpectation;

/// Maximum combined announced body bytes for concurrent admitted pictures of one instance (a single larger picture is
/// admitted alone).
pub(crate) const PICTURE_BYTES_BUDGET: u64 = 16 << 20;
pub(super) const LOAD_TIMEOUT: Duration = Duration::from_secs(30);
pub(super) const RESPONSE_BYTES: usize = size_of::<ResponseHeader>();
pub(super) const SEND_TIERS: u8 = 4;
const FLIGHT1_RESPONSE_BYTES: usize = size_of::<Flight1ResponseHeader>();
const REQUEST_BYTES: usize = size_of::<RequestHeader>();
const HEAD_CAPACITY: usize = FLIGHT1_RESPONSE_BYTES + MAX_SLUG_BYTES;
const ROOT_PATH: &str = "/";
const LONG_CALL_TIMEOUT: Duration = Duration::from_secs(30);
/// The floor of the round trip a response window is measured on, so a loopback or LAN path, where a scheduling slice
/// outlasts two round trips, still doubles its window.
const MIN_GROWTH_RTT: Duration = Duration::from_millis(10);
/// Initial body byte threshold after which the main thread reads a picture's size (followed by one full window).
const PICTURE_PREFIX_BYTES: usize = 64 * 1024;
/// The QUIC window of a held picture past its head and its first prefix, so its stream holds the 512 KiB of the transport
/// parameters from byte 0 while the reader keeps the rest unread.
const HELD_PICTURE_WINDOW: u32 = MAX_STREAM_CHUNK_BYTES - RESPONSE_BYTES as u32 - PICTURE_PREFIX_BYTES as u32;
const PICTURE_PREFIX_STEPS: [usize; 2] = [PICTURE_PREFIX_BYTES, MAX_STREAM_CHUNK_BYTES as usize];
/// The window of the reply of a route that came behind its image until a guest claims it, its head, one chunk and the
/// byte past them.
const UNCLAIMED_ROUTE_WINDOW: usize = RESPONSE_BYTES + MAX_STREAM_CHUNK_BYTES as usize + 1;

#[derive(Clone, Debug)]
pub(super) enum JobKind {
    Load,
    Symbols { slug: String },
    Query(Box<CallRequest>),
    Action(Box<CallRequest>),
    Stream(Box<CallRequest>),
    Picture(Box<PictureFetch>),
}

/// A picture the Host fetches by its path for a guest, with the length its last head announced and the prefixes the main
/// thread already took, which a picture sent again after a hold keeps.
#[derive(Clone, Debug)]
pub(super) struct PictureFetch {
    pub(super) call: CallRequest,
    hint: Option<u32>,
    prefixes_sent: usize,
}

impl PictureFetch {
    /// A picture that takes a digest has its size from the asset index, so its prefixes are not sent.
    pub(super) fn new(call: CallRequest) -> Self {
        let prefixes_sent = if call.takes_digest {
            PICTURE_PREFIX_STEPS.len()
        } else {
            0
        };
        Self {
            call,
            hint: None,
            prefixes_sent,
        }
    }
}

impl JobKind {
    pub(super) fn from_request(request: Box<CallRequest>) -> Self {
        match request.wire_op {
            WIRE_OP_STREAM => Self::Stream(request),
            WIRE_OP_ACTION => Self::Action(request),
            _ => Self::Query(request),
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
    pub(super) ticket         : u64,
    pub(super) kind           : JobKind,
    pub(super) started        : Instant,
    /// The deadline of the answer, which an `OK` head of a stream clears.
    pub(super) deadline       : Option<Instant>,
    /// Backoff deadline before a `Busy` retry may be sent.
    pub(super) retry_at       : Option<Instant>,
    pub(super) busy_retries   : u32,
    pub(super) has_retried    : bool,
    pub(super) is_reraced     : bool,
    /// True for a fully sent `ACTION` kept alive briefly after its instance dropped without reporting a completion.
    pub(super) is_orphaned    : bool,
    /// True for the query of the route that came behind its image, until a guest claims it.
    pub(super) is_prefetch    : bool,

    pub(super) sent           : Option<Sent>,
    /// Expected publisher key (`guest.key` on calls) verified on the connection before sending.
    pub(super) pin            : Option<PinExpectation>,
    /// Transport used on the most recent send, setting `CQE_DEGRADED` when a call ran over TCP.
    pub(super) last_transport : Option<Transport>,
    /// Cached image whose hash this load sends, retained until the response settles so cache eviction cannot drop its bytes.
    pub(super) cached_image   : Option<Arc<CachedImage>>,

    pub(super) tx_bytes       : usize,
    pub(super) rx_bytes       : usize,
    pub(super) first_byte_at  : Option<Instant>,
    /// Connection round-trip estimate from the latest send or response, in microseconds.
    pub(super) rtt_us         : u64,

    route       : String,
    head        : Vec<u8>,
    body        : Option<Body>,
    sent_at     : Option<Instant>,
    read_growth : ReadGrowth,
    /// The hash of the body bytes read since the last send, for a call that takes a digest.
    digest      : Option<Sha256>,
}

impl Job {
    pub(super) fn new(ticket: u64, kind: JobKind, route: &str, now: Instant) -> Self {
        let deadline = match &kind {
            JobKind::Query(call) | JobKind::Action(call) | JobKind::Stream(call) => call.deadline,
            JobKind::Picture(picture) => picture.call.deadline,
            JobKind::Load | JobKind::Symbols { .. } => now + LOAD_TIMEOUT,
        };
        Self {
            ticket,
            kind,
            started: now,
            deadline: Some(deadline),
            retry_at: None,
            busy_retries: 0,
            has_retried: false,
            is_reraced: false,
            is_orphaned: false,
            is_prefetch: false,
            sent: None,
            pin: None,
            last_transport: None,
            cached_image: None,
            tx_bytes: 0,
            rx_bytes: 0,
            first_byte_at: None,
            rtt_us: 0,
            route: route.to_owned(),
            head: Vec::new(),
            body: None,
            sent_at: None,
            read_growth: ReadGrowth::new(),
            digest: None,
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
                    client_abi_version: ABI_VERSION,
                    cached_nak_sha256: self.cached_image.as_ref().map_or([0; 32], |cached| cached.sha256),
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
            JobKind::Query(call) | JobKind::Action(call) | JobKind::Stream(call) => build_call_head(call, flags),
            JobKind::Picture(picture) => build_call_head(&picture.call, flags),
        }
    }

    pub(super) fn request_body(&self) -> Bytes {
        match &self.kind {
            JobKind::Query(call) | JobKind::Action(call) | JobKind::Stream(call) => call.body.clone(),
            JobKind::Load | JobKind::Symbols { .. } | JobKind::Picture(_) => Bytes::new(),
        }
    }

    /// Initial TCP response stream credit. Calls grant `recv_len + 1` bytes so responses exceeding `recv_len` are detected
    /// without buffering more, and a stream grants the window that its chunks return at the hand-off. A picture opens with
    /// the credit of a load, which its admission refills.
    pub(super) fn calculate_response_credit(&self) -> u32 {
        match &self.kind {
            JobKind::Query(call) | JobKind::Action(call) => (self.calculate_call_window(call) - RESPONSE_BYTES) as u32,
            JobKind::Stream(_) => MAX_STREAM_CHUNK_BYTES,
            JobKind::Load | JobKind::Symbols { .. } | JobKind::Picture(_) => MUX_FILE_INITIAL_CREDIT,
        }
    }

    /// QUIC window of the stream at open, where the response header takes stream offsets before the body. A call reads its
    /// whole answer and the byte past `recv_len` in one window, and the others open at the window of the transport
    /// parameters.
    pub(super) fn calculate_quic_window(&self) -> u32 {
        match &self.kind {
            JobKind::Query(_) if self.is_prefetch => MAX_STREAM_CHUNK_BYTES,
            JobKind::Query(call) | JobKind::Action(call) => self.calculate_call_window(call) as u32,
            JobKind::Stream(_) | JobKind::Load | JobKind::Symbols { .. } | JobKind::Picture(_) => {
                MAX_STREAM_CHUNK_BYTES
            }
        }
    }

    /// Sets the reads of a stream that opened in this call. It has not received a byte, so a demand does not read a byte
    /// yet. A held picture reads its head and its first prefix and a guest stream its first chunk, while QUIC keeps the
    /// rest of the window unread, since `quinn-proto` rolls the window ahead of the bytes read.
    pub(super) fn start_reads(&self, conn: &mut Conn, stream: StreamKey, now: Instant) {
        if let Some(demand) = self.calculate_open_demand() {
            let _ = conn.set_read_demand(stream, demand);
        }
        if self.is_picture() {
            conn.consume(stream, 0, HELD_PICTURE_WINDOW, now);
        }
    }

    /// The window ahead of the bytes read, on both transports. A call keeps the end of the window its open granted, which
    /// a claim of the reply of a route moves.
    pub(super) fn read_window(&mut self, len: usize, now: Instant) -> u32 {
        let window = match &self.kind {
            JobKind::Query(call) | JobKind::Action(call) => {
                let left = self.calculate_call_window(call).saturating_sub(self.rx_bytes);
                return left.min(u32::MAX as usize) as u32;
            }
            JobKind::Stream(call) => call.recv_len.min(MAX_STREAM_CHUNK_BYTES) + 1,
            JobKind::Picture(_) if !self.is_admitted_picture() => MUX_FILE_INITIAL_CREDIT,
            JobKind::Load | JobKind::Symbols { .. } | JobKind::Picture(_) => {
                let from = self.first_byte_at.unwrap_or(now);
                let mut rtt = Duration::from_micros(self.rtt_us);
                // A proxy that answers the TCP connect gives a connect RTT of a few ms on a path of 100 ms and more, so a
                // TCP job also takes the time from its send to its first byte
                if self.last_transport == Some(Transport::Tcp)
                    && let Some(sent_at) = self.sent_at
                {
                    rtt = rtt.max(from.saturating_duration_since(sent_at));
                }
                self.read_growth.drain(len, from, now, 2 * rtt.max(MIN_GROWTH_RTT))
            }
        };
        let Some(body) = &self.body else {
            return window;
        };
        // @SECURITY An image with the reply of its route behind it reads that reply up to the window it has before a
        // guest claims it
        let past = match body.kind {
            BodyKind::Image {
                has_route_payload: true,
                ..
            } => UNCLAIMED_ROUTE_WINDOW,
            _ => 1,
        };
        let left = (body.head_len + body.len + past).saturating_sub(self.rx_bytes);
        window.min(left.min(u32::MAX as usize) as u32)
    }

    /// Turns a load whose image came with the reply of its route into the `QUERY` of that route on the same stream,
    /// pinned to the publisher its connection showed, which keeps the ticket of the load until a guest claims it.
    pub(super) fn start_route_query(&mut self, slug: String, pin: Option<PinExpectation>, now: Instant) {
        let parts = split_route(&self.route);
        let route = RouteParts {
            path: strip_slug(parts.path, &slug).unwrap_or(parts.path),
            query: parts.query,
            fragment: None,
        };
        let request = CallRequest {
            wire_op: WIRE_OP_QUERY,
            flags: 0,
            instance: 0,
            slug,
            path: Bytes::from(route.to_string()),
            meta: Vec::new(),
            body: Bytes::new(),
            content_type: 0,
            recv_len: MAX_SQE_RECV_BYTES,
            timeout: Duration::from_millis(u64::from(DEFAULT_CALL_TIMEOUT_MS)),
            deadline: now + Duration::from_millis(u64::from(DEFAULT_CALL_TIMEOUT_MS)),
            takes_digest: false,
            renews_deadline: false,
        };
        self.deadline = Some(request.deadline);
        self.kind = JobKind::Query(Box::new(request));
        self.is_prefetch = true;
        self.pin = pin;
        self.started = now;
        self.rx_bytes = 0;
        self.first_byte_at = None;
        self.is_reraced = false;
        self.busy_retries = 0;
        self.head.clear();
        self.body = None;
    }

    /// Gives the query of a route the limits of the guest that claims it. Returns the end that its head already calls
    /// for, an oversized reply or a dropped error body, and `Waiting` while the reply goes on.
    pub(super) fn claim_route(&mut self, claim: RouteClaim) -> JobProgress {
        let JobKind::Query(call) = &mut self.kind else {
            return JobProgress::Waiting;
        };
        call.instance = claim.instance;
        call.flags = claim.flags;
        call.recv_len = claim.recv_len;
        call.timeout = claim.timeout;
        call.deadline = claim.deadline;
        self.deadline = Some(claim.deadline);
        self.is_prefetch = false;
        let Some(body) = &mut self.body else {
            return JobProgress::Waiting;
        };
        let BodyKind::Call { header } = &body.kind else {
            return JobProgress::Waiting;
        };
        if let Some(reply) = find_early_reply(header, call, call.recv_len) {
            return JobProgress::Done(reply);
        }
        if body.ends_at_fin {
            body.len = claim.recv_len as usize;
        }
        if body.bytes.len() > body.len {
            return JobProgress::Done(build_oversized_reply());
        }
        if !body.ends_at_fin {
            body.bytes.reserve_exact(body.len - body.bytes.len());
        }
        JobProgress::Waiting
    }

    /// Returns `true` when the request has not retried and satisfies `validate_header_fields` for `0-RTT` early data.
    pub(super) fn can_send_early(&self) -> bool {
        if self.has_retried || self.busy_retries > 0 {
            return false;
        }
        match &self.kind {
            JobKind::Load | JobKind::Symbols { .. } => true,
            JobKind::Action(_) | JobKind::Stream(_) => false,
            JobKind::Query(call) => can_send_early(call),
            JobKind::Picture(picture) => can_send_early(&picture.call),
        }
    }

    pub(super) fn is_quic_only(&self) -> bool {
        match &self.kind {
            JobKind::Query(call) | JobKind::Action(call) | JobKind::Stream(call) => call.flags & SQE_QUIC_ONLY != 0,
            JobKind::Load | JobKind::Symbols { .. } | JobKind::Picture(_) => false,
        }
    }

    /// Returns `true` for a stream and for a request whose timeout exceeds `LONG_CALL_TIMEOUT`, which need connection
    /// keep-alive pings.
    pub(super) fn needs_keep_alive(&self) -> bool {
        match &self.kind {
            JobKind::Query(call) | JobKind::Action(call) => call.timeout > LONG_CALL_TIMEOUT,
            JobKind::Stream(_) => true,
            JobKind::Load | JobKind::Symbols { .. } | JobKind::Picture(_) => false,
        }
    }

    /// Returns `true` for a call, a stream or a picture of a guest, whose pin binds the job and leaves the origin alone.
    pub(super) fn is_guest_request(&self) -> bool {
        match &self.kind {
            JobKind::Query(_) | JobKind::Action(_) | JobKind::Stream(_) | JobKind::Picture(_) => true,
            JobKind::Load | JobKind::Symbols { .. } => false,
        }
    }

    /// Returns `true` for the open of a guest stream, which counts toward `MAX_STREAM_JOBS` of a connection.
    pub(super) fn opens_stream(&self) -> bool {
        match &self.kind {
            JobKind::Stream(_) => true,
            JobKind::Load | JobKind::Symbols { .. } | JobKind::Query(_) | JobKind::Action(_) | JobKind::Picture(_) => {
                false
            }
        }
    }

    pub(super) fn is_picture(&self) -> bool {
        match &self.kind {
            JobKind::Picture(_) => true,
            JobKind::Load | JobKind::Symbols { .. } | JobKind::Query(_) | JobKind::Action(_) | JobKind::Stream(_) => {
                false
            }
        }
    }

    /// The order in which `send_jobs` opens the waiting jobs of a connection. A load and a symbol table go first, then
    /// the calls of the guests, then their streams, then the pictures the Host fetches for them.
    pub(super) fn send_tier(&self) -> u8 {
        match &self.kind {
            JobKind::Load | JobKind::Symbols { .. } => 0,
            JobKind::Query(_) | JobKind::Action(_) => 1,
            JobKind::Stream(_) => 2,
            JobKind::Picture(_) => 3,
        }
    }

    /// Returns `true` for a request of a guest, whose `Busy` retries spend the bucket of its origin. A load and a symbol
    /// table retry while the guests of the origin spent it, and a picture does not retry.
    pub(super) fn uses_busy_bucket(&self) -> bool {
        match &self.kind {
            JobKind::Query(_) | JobKind::Action(_) | JobKind::Stream(_) => true,
            JobKind::Load | JobKind::Symbols { .. } | JobKind::Picture(_) => false,
        }
    }

    /// Returns `false` for a picture, which ends at a gateway `Busy` and lets the main thread fetch it again later.
    pub(super) fn retries_busy(&self) -> bool {
        match &self.kind {
            JobKind::Picture(_) => false,
            JobKind::Load | JobKind::Symbols { .. } | JobKind::Query(_) | JobKind::Action(_) | JobKind::Stream(_) => {
                true
            }
        }
    }

    /// Returns `true` for an `ACTION`, which the server may run once its request arrived whole, so a dropped instance
    /// leaves it open as an orphan for up to `ORPHAN_ACTION_WAIT`.
    pub(super) fn outlives_its_instance(&self) -> bool {
        match &self.kind {
            JobKind::Action(_) => true,
            JobKind::Load | JobKind::Symbols { .. } | JobKind::Query(_) | JobKind::Stream(_) | JobKind::Picture(_) => {
                false
            }
        }
    }

    pub(super) fn instance(&self) -> Option<u64> {
        match &self.kind {
            JobKind::Query(call) | JobKind::Action(call) | JobKind::Stream(call) => Some(call.instance),
            JobKind::Picture(picture) => Some(picture.call.instance),
            JobKind::Load | JobKind::Symbols { .. } => None,
        }
    }

    /// Returns `true` when a stream reset with `ERR_BUSY` is safe to retry. `nakd` emits `ERR_BUSY` resets after running
    /// the handler, so an `ACTION` does not retry, and a stream ends with the reset before its head and after it.
    pub(super) fn retries_busy_reset(&self) -> bool {
        match &self.kind {
            JobKind::Load | JobKind::Symbols { .. } | JobKind::Query(_) => true,
            JobKind::Action(_) | JobKind::Stream(_) | JobKind::Picture(_) => false,
        }
    }

    /// Returns the picture's length in bytes, treating an unannounced length (`u32::MAX`) as `recv_len`.
    pub(super) fn find_picture_len(&self) -> Option<u64> {
        let JobKind::Picture(picture) = &self.kind else {
            return None;
        };
        picture.hint.map(|hint| match hint {
            u32::MAX => u64::from(picture.call.recv_len),
            hint => u64::from(hint),
        })
    }

    pub(super) fn is_admitted_picture(&self) -> bool {
        self.sent.is_some()
            && matches!(
                &self.body,
                Some(Body {
                    kind: BodyKind::Picture { is_admitted: true, .. },
                    ..
                })
            )
    }

    pub(super) fn is_held_picture(&self) -> bool {
        self.sent.is_some()
            && matches!(
                &self.body,
                Some(Body {
                    kind: BodyKind::Picture { is_admitted: false, .. },
                    ..
                })
            )
    }

    /// Returns `true` for a picture waiting for budget admission, whose TCP credit stays at its initial window.
    pub(super) fn waits_for_admission(&self) -> bool {
        self.is_picture() && !self.is_admitted_picture()
    }

    /// Admits a held picture and reserves its initial buffer, returning `false` if allocation fails.
    pub(super) fn admit_picture(&mut self, now: Instant) -> bool {
        let len = self.find_picture_len().unwrap_or_default();
        let is_announced = matches!(&self.kind, JobKind::Picture(picture) if picture.hint != Some(u32::MAX));
        let Some(Body {
            kind: BodyKind::Picture { is_admitted, .. },
            bytes,
            ..
        }) = &mut self.body
        else {
            return true;
        };
        *is_admitted = true;
        self.deadline = Some(now + LOAD_TIMEOUT);
        let reserved = len.min(PICTURE_BYTES_BUDGET) as usize;
        !is_announced || bytes.try_reserve_exact(reserved.saturating_sub(bytes.len())).is_ok()
    }

    /// Returns a held picture to the unsent queue, preserving its announced length and sent prefix count for reopen.
    pub(super) fn return_held_picture(&mut self, now: Instant) {
        self.sent = None;
        self.head.clear();
        self.body = None;
        self.deadline = Some(now + LOAD_TIMEOUT);
    }

    pub(super) fn take_picture_prefix(&mut self) -> Option<Vec<u8>> {
        let (JobKind::Picture(picture), Some(body)) = (&mut self.kind, &self.body) else {
            return None;
        };
        let passed = (PICTURE_PREFIX_STEPS.iter())
            .filter(|&&step| body.bytes.len() >= step)
            .count();
        if passed <= picture.prefixes_sent {
            return None;
        }
        picture.prefixes_sent = passed;
        Some(body.bytes.clone())
    }

    /// Returns `true` for a stream past its `OK` head, whose bytes wait in the job until the guest reads them.
    pub(super) fn is_streaming(&self) -> bool {
        matches!(
            &self.body,
            Some(Body {
                kind: BodyKind::Stream { .. },
                ..
            })
        )
    }

    /// Returns `true` once the initial `OK` head of a stream has been handed off to its View.
    pub(super) fn has_handed_stream_head(&self) -> bool {
        matches!(
            &self.body,
            Some(Body {
                kind: BodyKind::Stream {
                    has_handed_head: true,
                    ..
                },
                ..
            })
        )
    }

    /// Updates the requested chunk size on a stream past its head (`0` when paused) and returns the remaining bytes the
    /// transport may read into `self.body`.
    pub(super) fn set_stream_demand(&mut self, max_len: u32) -> usize {
        let Some(Body {
            kind: BodyKind::Stream { demand, .. },
            bytes,
            ..
        }) = &mut self.body
        else {
            return 0;
        };
        *demand = max_len;
        (max_len as usize).saturating_sub(bytes.len())
    }

    /// Pops the next due result for a stream past its head (the initial head with any accompanying bytes, each requested
    /// chunk, and the final empty completion once all bytes have been delivered). Trims `CONTENT_UTF8` chunks to a whole
    /// code point and retains any trailing incomplete bytes for the next read.
    pub(super) fn take_stream_result(&mut self) -> Option<CallResult> {
        let Some(Body {
            kind:
                BodyKind::Stream {
                    header,
                    demand,
                    has_handed_head,
                    has_fin,
                },
            bytes,
            ..
        }) = &mut self.body
        else {
            return None;
        };
        if bytes.is_empty() && *has_fin {
            let mut result = build_answer(header, Vec::new());
            result.sha256 = self.digest.take().map(|digest| digest.finalize().into());
            return Some(result);
        }
        let mut len = bytes.len().min(*demand as usize);
        let is_text = header.content_type == CONTENT_UTF8;
        let takes_last_bytes = *has_fin && len == bytes.len();
        if is_text && *demand >= MAX_UTF8_BYTES && !takes_last_bytes {
            #[expect(clippy::indexing_slicing, reason = "len is at most bytes.len()")]
            let whole_len = find_whole_len(&bytes[..len]);
            len = whole_len;
        }
        if *has_handed_head && (len == 0 || *demand == 0) {
            return None;
        }
        let chunk = bytes.drain(..len).collect();
        let ends_at_head = !*has_handed_head && *has_fin && bytes.is_empty();
        *demand = 0;
        *has_handed_head = true;
        let mut result = build_answer(header, chunk);
        if ends_at_head {
            result.sha256 = self.digest.take().map(|digest| digest.finalize().into());
        } else {
            result.flags |= CQE_MORE;
        }
        Some(result)
    }

    pub(super) fn mark_sent(&mut self, sent: Sent, tx_bytes: usize, now: Instant) {
        self.sent = Some(sent);
        self.sent_at = Some(now);
        self.last_transport = Some(sent.stream.transport());
        self.tx_bytes = tx_bytes;
        self.rx_bytes = 0;
        self.first_byte_at = None;
        self.head.clear();
        self.body = None;
        self.read_growth = ReadGrowth::new();
        self.digest = self.find_call().filter(|call| call.takes_digest).map(|_| Sha256::new());
    }

    pub(super) fn feed_bytes(&mut self, bytes: &[u8], now: Instant) -> JobProgress {
        if bytes.is_empty() {
            return JobProgress::Waiting;
        }
        self.first_byte_at.get_or_insert(now);
        self.rx_bytes += bytes.len();
        let joined;
        let mut rest = bytes;
        if self.body.is_none() {
            let room = HEAD_CAPACITY - self.head.len();
            let (into_head, after_head) = rest.split_at(rest.len().min(room));
            self.head.extend_from_slice(into_head);
            rest = after_head;
            let may_retry = self.sent.is_some_and(|sent| sent.is_early) && !self.has_retried;
            let progress = match &self.kind {
                JobKind::Load => {
                    let is_root = split_route(&self.route).path == ROOT_PATH;
                    parse_load_head(&self.head, may_retry, is_root, self.cached_image.is_some())
                }
                JobKind::Symbols { .. } => parse_symbols_head(&self.head, may_retry),
                JobKind::Query(call) | JobKind::Action(call) | JobKind::Stream(call) => {
                    let max_reserved = if self.is_prefetch {
                        MAX_STREAM_CHUNK_BYTES as usize
                    } else {
                        usize::MAX
                    };
                    parse_call_head(&self.head, call, may_retry, false, max_reserved)
                }
                JobKind::Picture(picture) => parse_call_head(&self.head, &picture.call, may_retry, true, usize::MAX),
            };
            let body = match progress {
                HeadProgress::Waiting => return JobProgress::Waiting,
                HeadProgress::Resend => return JobProgress::Resend,
                HeadProgress::Busy => return JobProgress::Busy,
                HeadProgress::Failed(error) => return self.build_failed_progress(error),
                HeadProgress::Done(reply) => return JobProgress::Done(reply),
                HeadProgress::Body(body) => body,
            };
            match (&body.kind, &mut self.kind) {
                (BodyKind::Stream { .. }, _) => self.deadline = None,
                // @INVARIANT A held picture has 30 s from its head, half the `IDLE_TIMEOUT` after which `nakd` resets a
                // send that waits on credit, and goes back unsent past it
                (BodyKind::Picture { header, .. }, JobKind::Picture(picture)) => {
                    picture.hint = Some(header.body_len_hint);
                    self.deadline = Some(now + LOAD_TIMEOUT);
                }
                _ => {}
            }
            // The bytes of the head buffer past the head come ahead of `rest`, since both can run past an image
            let early_body = self.head.split_off(body.head_len);
            self.body = Some(body);
            if !early_body.is_empty() {
                joined = [&early_body[..], rest].concat();
                rest = &joined;
            }
        }
        let renewed_timeout = self
            .find_call()
            .filter(|call| call.renews_deadline)
            .map(|call| call.timeout);
        #[expect(
            clippy::expect_used,
            reason = "the branch above sets the body of a job that had none"
        )]
        let body = self.body.as_mut().expect("body initialized above");
        let (rest, past) = match body.kind {
            BodyKind::Image {
                has_route_payload: true,
                ..
            } => rest.split_at(rest.len().min(body.len - body.bytes.len())),
            _ => (rest, &[][..]),
        };
        if matches!(body.kind, BodyKind::Stream { .. }) {
            if body.bytes.len() + rest.len() > body.len {
                return self.build_failed_progress(LoadError::Protocol("stream sent past its window".to_owned()));
            }
            body.bytes.extend_from_slice(rest);
            if let Some(digest) = &mut self.digest {
                digest.update(rest);
            }
            return JobProgress::Waiting;
        }
        if body.bytes.len() + rest.len() > body.len {
            if body.ends_at_fin {
                return JobProgress::Done(build_oversized_reply());
            }
            return self.build_failed_progress(LoadError::Protocol(
                "response exceeded announced body length".to_owned(),
            ));
        }
        // @SECURITY The body of a picture grows from its reserved part as its bytes come, so a large announced length
        // does not commit its memory ahead of them, and a picture whose memory is not free ends broken. An admitted body
        // of an announced length grows to that length at once, since a doubling would commit up to twice its bytes
        if let BodyKind::Picture { is_admitted, .. } = body.kind {
            let spare = body.bytes.capacity() - body.bytes.len();
            let reserved = if is_admitted && !body.ends_at_fin && spare < rest.len() {
                body.bytes.try_reserve_exact(body.len - body.bytes.len())
            } else {
                body.bytes.try_reserve(rest.len())
            };
            if reserved.is_err() {
                return JobProgress::Done(Reply::Call {
                    result: CallResult::fail(TRANSPORT_ERR_OUT_OF_MEMORY),
                    stop_code: ERR_CANCELLED,
                });
            }
            if is_admitted {
                self.deadline = Some(now + LOAD_TIMEOUT);
            }
        }
        body.bytes.extend_from_slice(rest);
        if let Some(digest) = &mut self.digest {
            digest.update(rest);
        }
        if let Some(timeout) = renewed_timeout {
            self.deadline = Some(now + timeout);
        }
        if body.ends_at_fin || body.bytes.len() < body.len {
            return JobProgress::Waiting;
        }
        #[expect(
            clippy::expect_used,
            reason = "the body that took these bytes is the body of the job"
        )]
        let body = self.body.take().expect("a body is read");
        let mut progress = self.attach_digest(Self::finish_body(body));
        if let JobProgress::Done(Reply::Image { route: Some(route), .. }) = &mut progress {
            route.extend_from_slice(past);
        }
        progress
    }

    pub(super) fn handle_fin(&mut self) -> JobProgress {
        if let Some(Body {
            kind: BodyKind::Stream { has_fin, .. },
            ..
        }) = &mut self.body
        {
            *has_fin = true;
            return JobProgress::Waiting;
        }
        if let Some(body) = self.body.take_if(|body| body.ends_at_fin) {
            return self.attach_digest(Self::finish_body(body));
        }
        self.build_failed_progress(LoadError::Truncated)
    }

    /// Allows one resend when a connection drops before any response byte arrives. Unsent jobs keep their retry, while a
    /// sent `ACTION` does not resend because the server may already have executed it. The open of a stream resends, so a
    /// pooled connection that the server closed does not end it.
    pub(super) fn spend_retry(&mut self) -> bool {
        if self.sent.is_none() {
            return true;
        }
        let may_resend = match &self.kind {
            JobKind::Load | JobKind::Symbols { .. } | JobKind::Query(_) | JobKind::Stream(_) | JobKind::Picture(_) => {
                true
            }
            JobKind::Action(_) => false,
        };
        if self.first_byte_at.is_some() || self.is_reraced || !may_resend {
            return false;
        }
        self.is_reraced = true;
        self.sent = None;
        true
    }

    /// The bytes a QUIC stream reads before the guest asks for more, a picture its head and its first prefix, and a stream
    /// its head, its first chunk and the byte past it. The other jobs read their bytes as they come.
    fn calculate_open_demand(&self) -> Option<usize> {
        match &self.kind {
            JobKind::Picture(_) => Some(RESPONSE_BYTES + PICTURE_PREFIX_BYTES),
            JobKind::Stream(call) => Some(RESPONSE_BYTES + call.recv_len.min(MAX_STREAM_CHUNK_BYTES) as usize + 1),
            JobKind::Load | JobKind::Symbols { .. } | JobKind::Query(_) | JobKind::Action(_) => None,
        }
    }

    fn calculate_call_window(&self, call: &CallRequest) -> usize {
        if self.is_prefetch {
            return UNCLAIMED_ROUTE_WINDOW;
        }
        RESPONSE_BYTES + call.recv_len as usize + 1
    }

    fn find_call(&self) -> Option<&CallRequest> {
        match &self.kind {
            JobKind::Query(call) | JobKind::Action(call) | JobKind::Stream(call) => Some(call),
            JobKind::Picture(picture) => Some(&picture.call),
            JobKind::Load | JobKind::Symbols { .. } => None,
        }
    }

    fn attach_digest(&mut self, mut progress: JobProgress) -> JobProgress {
        if let JobProgress::Done(Reply::Call { result, .. }) = &mut progress {
            result.sha256 = self.digest.take().map(|digest| digest.finalize().into());
        }
        progress
    }

    fn finish_body(body: Body) -> JobProgress {
        let Body {
            mut bytes,
            kind,
            ends_at_fin,
            ..
        } = body;
        // A picture body of an unknown length grew by doubling, and its copy on the main thread would keep the rest
        if ends_at_fin && matches!(kind, BodyKind::Picture { .. }) {
            bytes.shrink_to_fit();
        }
        JobProgress::Done(match kind {
            BodyKind::Image {
                slug,
                has_route_payload,
            } => Reply::Image {
                body: bytes,
                slug,
                route: has_route_payload.then(Vec::new),
            },
            BodyKind::Catalog => Reply::Catalog { body: bytes },
            BodyKind::Symbols => Reply::Symbols(Some(bytes)),
            BodyKind::Call { header } => Reply::Call {
                result: build_answer(&header, bytes),
                stop_code: ERR_CANCELLED,
            },
            // The main thread reads a picture as a file, so its body skips the UTF-8 check of an answer
            BodyKind::Picture { header, .. } => Reply::Call {
                result: CallResult {
                    outcome: header.outcome,
                    code: header.code,
                    content_type: header.content_type,
                    body_len_hint: header.body_len_hint,
                    flags: 0,
                    body: bytes,
                    rtt_us: 0,
                    sha256: None,
                },
                stop_code: ERR_CANCELLED,
            },
            #[expect(
                clippy::unreachable,
                reason = "a stream returns from feed_bytes and handle_fin before its body ends"
            )]
            BodyKind::Stream { .. } => unreachable!("a stream hands its bytes on as chunks"),
        })
    }

    fn build_failed_progress(&self, error: LoadError) -> JobProgress {
        match self.kind {
            JobKind::Load | JobKind::Query(_) | JobKind::Action(_) | JobKind::Stream(_) | JobKind::Picture(_) => {
                JobProgress::Failed(error)
            }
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
    /// An app image, and with `FLIGHT1_HAS_ROUTE_PAYLOAD` the bytes of the reply of its route that came with its end.
    Image {
        body: Vec<u8>,
        slug: String,
        route: Option<Vec<u8>>,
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

enum HeadProgress {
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
    fn build_body_progress(head_len: usize, len: usize, kind: BodyKind) -> HeadProgress {
        HeadProgress::Body(Self {
            head_len,
            len,
            ends_at_fin: false,
            kind,
            bytes: Vec::with_capacity(len),
        })
    }
}

enum BodyKind {
    Image {
        slug: String,
        has_route_payload: bool,
    },
    Catalog,
    Symbols,
    Call {
        header: ResponseHeader,
    },
    Picture {
        header: ResponseHeader,
        is_admitted: bool,
    },
    /// Active stream past its `OK` head, tracking the current read demand (`0` while paused), whether the initial head
    /// has been handed off, and whether the peer sent `FIN`.
    Stream {
        header: ResponseHeader,
        demand: u32,
        has_handed_head: bool,
        has_fin: bool,
    },
}

struct ReadGrowth {
    window: u32,
    drained: usize,
    measure_from: Option<Instant>,
}

impl ReadGrowth {
    fn new() -> Self {
        Self {
            window: MAX_STREAM_CHUNK_BYTES,
            drained: 0,
            measure_from: None,
        }
    }

    fn drain(&mut self, len: usize, first_byte_at: Instant, now: Instant, due: Duration) -> u32 {
        let from = *self.measure_from.get_or_insert(first_byte_at);
        self.drained += len;
        if self.drained >= self.window as usize {
            if now.saturating_duration_since(from) <= due {
                self.window = (2 * self.window).min(CLIENT_MAX_STREAM_WINDOW);
            }
            self.drained = 0;
            self.measure_from = Some(now);
        }
        self.window
    }
}

// `nakd` answers a catalog only for the path `/`, so a catalog for any other path fails before its body is read
fn parse_load_head(head: &[u8], may_retry: bool, is_root: bool, has_cached_image: bool) -> HeadProgress {
    let Some(header) = head.first_chunk::<FLIGHT1_RESPONSE_BYTES>() else {
        return HeadProgress::Waiting;
    };
    let header = Flight1ResponseHeader::from_le_bytes(header);
    if let Err(error) = validate_flight1_response_header(&header) {
        return HeadProgress::Failed(LoadError::Protocol(format!("the server answered with {error}")));
    }
    match header.status {
        FLIGHT1_NAK_FOLLOWS => {}
        FLIGHT1_NAK_UP_TO_DATE if has_cached_image => {}
        FLIGHT1_CATALOG_FOLLOWS if is_root => {
            let len = header.nak_len as usize;
            return Body::build_body_progress(FLIGHT1_RESPONSE_BYTES, len, BodyKind::Catalog);
        }
        FLIGHT1_CATALOG_FOLLOWS => {
            return HeadProgress::Failed(LoadError::Protocol(
                "server returned an app catalog for a path other than /".to_owned(),
            ));
        }
        FLIGHT1_NOT_FOUND => return HeadProgress::Failed(LoadError::NotFound),
        FLIGHT1_RETRY_1RTT if may_retry => return HeadProgress::Resend,
        FLIGHT1_RETRY_1RTT => {
            return HeadProgress::Failed(LoadError::Protocol(
                "server requested 0-RTT retry on a 1-RTT request".to_owned(),
            ));
        }
        FLIGHT1_NAK_UP_TO_DATE => {
            return HeadProgress::Failed(LoadError::Protocol(
                "unexpected NakUpToDate response without a cached image".to_owned(),
            ));
        }
        status => {
            return HeadProgress::Failed(LoadError::Protocol(format!("unknown Flight 1 status {status}")));
        }
    }
    let head_len = FLIGHT1_RESPONSE_BYTES + usize::from(header.slug_len);
    if head_len > HEAD_CAPACITY {
        return HeadProgress::Failed(LoadError::Protocol(format!("slug exceeds {MAX_SLUG_BYTES} bytes")));
    }
    let Some(slug) = head.get(FLIGHT1_RESPONSE_BYTES..head_len) else {
        return HeadProgress::Waiting;
    };
    // @SECURITY Validate the slug before reading the body since it feeds tab titles and `FETCH_SYM` requests
    if !is_valid_slug(slug) {
        return HeadProgress::Failed(LoadError::Protocol("invalid app slug in response".to_owned()));
    }
    let slug = String::from_utf8_lossy(slug).into_owned();
    let kind = BodyKind::Image {
        slug,
        has_route_payload: header.flags & FLIGHT1_HAS_ROUTE_PAYLOAD != 0,
    };
    Body::build_body_progress(head_len, header.nak_len as usize, kind)
}

fn parse_symbols_head(head: &[u8], may_retry: bool) -> HeadProgress {
    let Some(header) = head.first_chunk::<RESPONSE_BYTES>() else {
        return HeadProgress::Waiting;
    };
    let header = ResponseHeader::from_le_bytes(header);
    let refused = |reason: &str| HeadProgress::Failed(LoadError::Protocol(reason.to_owned()));
    if validate_response_header(&header).is_err() {
        return refused("invalid symbol response header");
    }
    match header.outcome {
        OUTCOME_RETRY_1RTT if may_retry => HeadProgress::Resend,
        OUTCOME_OK if u64::from(header.body_len_hint) <= MAX_SYM_BYTES => {
            Body::build_body_progress(RESPONSE_BYTES, header.body_len_hint as usize, BodyKind::Symbols)
        }
        _ => refused("symbol table unavailable"),
    }
}

// Check `RETRY_1RTT` and gateway `Busy` first, then complete immediately with `ERR_BODY_IGNORED` on dropped error
// bodies or zero-capacity `ACTION` calls before rejecting an oversized `body_len_hint`. The answer of a stream open is
// capped at one chunk whatever its outcome, since its bytes stay out of the unary budget of the View. A picture does
// not reserve its body here, since the budget of its instance admits it after its head
// @SECURITY A reply that no guest claimed yet reserves at most `max_reserved` of its announced length, so a server
// cannot make the client commit `MAX_SQE_RECV_BYTES` per View ahead of the bytes its window lets in
fn parse_call_head(
    head: &[u8],
    call: &CallRequest,
    may_retry: bool,
    is_picture: bool,
    max_reserved: usize,
) -> HeadProgress {
    let Some(header) = head.first_chunk::<RESPONSE_BYTES>() else {
        return HeadProgress::Waiting;
    };
    let header = ResponseHeader::from_le_bytes(header);
    if validate_response_header(&header).is_err() {
        return HeadProgress::Failed(LoadError::Protocol("invalid response header".to_owned()));
    }
    let hint = header.body_len_hint;
    let done = |result: CallResult, stop_code: u32| HeadProgress::Done(Reply::Call { result, stop_code });
    match header.outcome {
        OUTCOME_RETRY_1RTT if may_retry => return HeadProgress::Resend,
        OUTCOME_RETRY_1RTT => {
            return HeadProgress::Failed(LoadError::Protocol(
                "server requested 0-RTT retry on a 1-RTT request".to_owned(),
            ));
        }
        OUTCOME_GATEWAY_ERROR if header.code == TRANSPORT_ERR_BUSY => return HeadProgress::Busy,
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
    let is_stream = call.wire_op == WIRE_OP_STREAM;
    let recv_len = if is_stream {
        call.recv_len.min(MAX_STREAM_CHUNK_BYTES)
    } else {
        call.recv_len
    };
    if is_stream && header.outcome == OUTCOME_OK {
        let kind = BodyKind::Stream {
            header,
            demand: recv_len,
            has_handed_head: false,
            has_fin: false,
        };
        return HeadProgress::Body(Body {
            head_len: RESPONSE_BYTES,
            len: MAX_STREAM_CHUNK_BYTES as usize,
            ends_at_fin: false,
            kind,
            bytes: Vec::new(),
        });
    }
    if let Some(reply) = find_early_reply(&header, call, recv_len) {
        return HeadProgress::Done(reply);
    }
    if is_picture {
        let len = if hint == u32::MAX { recv_len } else { hint };
        return HeadProgress::Body(Body {
            head_len: RESPONSE_BYTES,
            len: len as usize,
            ends_at_fin: hint == u32::MAX,
            kind: BodyKind::Picture {
                header,
                is_admitted: false,
            },
            bytes: Vec::new(),
        });
    }
    let kind = BodyKind::Call { header };
    if hint != u32::MAX {
        return HeadProgress::Body(Body {
            head_len: RESPONSE_BYTES,
            len: hint as usize,
            ends_at_fin: false,
            kind,
            bytes: Vec::with_capacity((hint as usize).min(max_reserved)),
        });
    }
    HeadProgress::Body(Body {
        head_len: RESPONSE_BYTES,
        len: recv_len as usize,
        ends_at_fin: true,
        kind,
        bytes: Vec::new(),
    })
}

fn find_early_reply(header: &ResponseHeader, call: &CallRequest, recv_len: u32) -> Option<Reply> {
    let drops_error = header.outcome != OUTCOME_OK && call.flags & SQE_DROP_ERROR_BODY != 0;
    if drops_error || (call.wire_op == WIRE_OP_ACTION && recv_len == 0) {
        return Some(Reply::Call {
            result: build_answer(header, Vec::new()),
            stop_code: ERR_BODY_IGNORED,
        });
    }
    let hint = header.body_len_hint;
    (hint != u32::MAX && hint > recv_len).then(|| Reply::Call {
        result: CallResult {
            body_len_hint: hint,
            ..CallResult::fail(TRANSPORT_ERR_OVERSIZED)
        },
        stop_code: ERR_OVERSIZED,
    })
}

fn build_oversized_reply() -> Reply {
    Reply::Call {
        result: CallResult::fail(TRANSPORT_ERR_OVERSIZED),
        stop_code: ERR_OVERSIZED,
    }
}

fn build_call_head(call: &CallRequest, flags: u16) -> Vec<u8> {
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
    [&header[..], call.slug.as_bytes(), &call.path, &call.meta].concat()
}

fn can_send_early(call: &CallRequest) -> bool {
    let len = REQUEST_BYTES + call.slug.len() + call.path.len() + call.body.len();
    call.meta.is_empty() && call.flags & SQE_NO_0RTT == 0 && len <= MAX_0RTT_REPLAY_BYTES
}

fn build_answer(header: &ResponseHeader, body: Vec<u8>) -> CallResult {
    let flags = if str::from_utf8(&body).is_ok() { CQE_UTF8 } else { 0 };
    CallResult {
        outcome: header.outcome,
        code: header.code,
        content_type: header.content_type,
        body_len_hint: header.body_len_hint,
        flags,
        body,
        rtt_us: 0,
        sha256: None,
    }
}

#[cfg(any(test, fuzzing))]
pub(crate) mod fuzz;
#[cfg(test)]
mod tests;
