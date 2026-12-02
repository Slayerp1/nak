//! One request and its response on a stream of a peer, from the parse of its head to the end of its send, with the
//! deadlines and the counted bytes of the exchanges of a peer.

use std::collections::HashMap;
use std::hash::Hash;
use std::mem;
use std::net::IpAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use bytes::Bytes;
use quinn_proto::VarInt;

use nak_abi::wire::{
    CONTENT_BYTES, CONTENT_UTF8, ERR_CANCELLED, FLIGHT1_CATALOG_FOLLOWS, FLIGHT1_NAK_FOLLOWS,
    FLIGHT1_NOT_FOUND, Flight1RequestHeader, Flight1ResponseHeader, MAX_REQUEST_HEADERS_BYTES,
    MAX_SQE_META_PAIRS, OUTCOME_GATEWAY_ERROR, OUTCOME_OK, REQ_FLAG_0RTT, RequestHeader,
    ResponseHeader, TRANSPORT_ERR_BUSY, TRANSPORT_ERR_INVALID_ARG, TRANSPORT_ERR_NOT_FOUND,
    TRANSPORT_ERR_TIMEOUT, WIRE_OP_ACTION, WIRE_OP_FETCH_SYM, WIRE_OP_LIST_APPS, WIRE_OP_OPEN_APP,
    WIRE_OP_QUERY, is_valid_slug, validate_flight1_request_header, validate_meta_bytes,
    validate_request_header,
};

use crate::catalog::Route;
use crate::limits::{BODY_TIMEOUT, BusyReason, MemoryGuard, PeerGuard, SharedLimits};
use crate::router::{LeaseHandle, RouteMatch, RouterStart};
use crate::static_files::{DiskRequest, STATIC_CHUNK_SIZE, StaticReader};
use crate::stream::StreamFeed;
use crate::upstream::{ForwardedHead, encode_request};

use super::gates::{Gate, GatePass};
use super::upstream_table::{UpstreamHandle, UpstreamTable};
use super::{
    Backends, BodyOutcome, CallOp, ExchangeTarget, Job, JobQueues, RESPONSE_CHUNK_SIZE,
    RequestHead, track_bytes,
};

pub(super) const FLIGHT1_REQUEST_SIZE: usize = size_of::<Flight1RequestHeader>();
pub(super) const REQUEST_SIZE: usize = size_of::<RequestHeader>();

pub(super) enum BodyFlow {
    None,
    Uploading(Box<Upload>),
    /// A complete request to a route that waits at the router gate, freed whole by the I/O thread.
    PausedStart(Box<RouterStart>),
    /// A job handed to the router threads, with the code of a `STOP` that waits for its completion.
    InRouter(LeaseHandle, Option<VarInt>),
    PausedUpstream {
        start: Box<UpstreamStart>,
        deadline: Instant,
    },
    Upstream(UpstreamHandle),
    PausedOpen(RequestHead),
    InFlight(Option<VarInt>),
    Idle(StaticReader),
    PausedRead(StaticReader),
    Streaming(StreamFeed),
}

#[rustfmt::skip]
pub(super) struct Upload {
    destination : Destination,
    body        : Vec<u8>,
    body_len    : usize,
    deadline    : Instant,
    guard       : MemoryGuard,
}

#[rustfmt::skip]
pub(super) struct Exchange {
    pub(super) received            : usize,
    pub(super) expected_len        : Option<usize>,
    pub(super) header_deadline     : Option<Instant>,
    pub(super) send_deadline       : Option<Instant>,
    pub(super) outgoing            : [Bytes; 2],
    pub(super) unacked_chunks      : Option<Arc<AtomicUsize>>,
    pub(super) last_unacked_chunks : usize,
    pub(super) awaiting_fin_ack    : bool,
    pub(super) response            : Option<Response>,
    pub(super) body_flow           : BodyFlow,
    pub(super) is_recv_done        : bool,
    pub(super) is_send_done        : bool,
    request  : Vec<u8>,
    is_early : bool,
}

impl Exchange {
    pub(super) fn new(is_early: bool) -> Self {
        Self {
            request: Vec::new(),
            received: 0,
            expected_len: None,
            header_deadline: None,
            send_deadline: None,
            outgoing: [Bytes::new(), Bytes::new()],
            unacked_chunks: None,
            last_unacked_chunks: 0,
            awaiting_fin_ack: false,
            is_early,
            response: None,
            body_flow: BodyFlow::None,
            is_recv_done: false,
            is_send_done: false,
        }
    }

    pub(super) fn is_uploading(&self) -> bool {
        matches!(self.body_flow, BodyFlow::Uploading(_))
    }

    /// The most bytes the next read of a QUIC stream takes, the rest of the fixed part and then the rest of the
    /// exact `head_len` while the head is incomplete.
    pub(super) fn calculate_read_limit(&self) -> usize {
        if self.expected_len.is_some() {
            return usize::MAX;
        }
        calculate_head_len(&self.request) - self.request.len()
    }

    pub(super) fn gate_deadline(&self) -> Option<Instant> {
        match &self.body_flow {
            BodyFlow::PausedUpstream { deadline, .. } => Some(*deadline),
            _ => None,
        }
    }

    pub(super) fn unacked_chunk_count(&self) -> usize {
        self.unacked_chunks
            .as_ref()
            .map_or(0, |chunks| chunks.load(Ordering::Relaxed))
    }

    pub(super) fn is_upstream_stream(&self) -> bool {
        matches!(&self.body_flow, BodyFlow::PausedUpstream { start, .. } if start.call.op == CallOp::Stream)
    }

    pub(super) fn holds_response(&self) -> bool {
        self.response.is_some() || !self.outgoing[0].is_empty() || !self.outgoing[1].is_empty()
    }

    pub(super) fn waits_at(&self, gate: Gate, upstreams: &UpstreamTable) -> bool {
        match (&self.body_flow, gate) {
            (BodyFlow::PausedRead(_), Gate::Read)
            | (BodyFlow::PausedOpen(_), Gate::Open)
            | (BodyFlow::PausedStart(_), Gate::Start)
            | (BodyFlow::PausedUpstream { .. }, Gate::Upstream) => true,
            (BodyFlow::Upstream(handle), Gate::Read) => upstreams.is_parked_at_gate(handle.id),
            _ => false,
        }
    }

    pub(super) fn start_reply_bound(&self) -> Option<usize> {
        match &self.body_flow {
            BodyFlow::PausedStart(start) => Some(start.route.reply_bound()),
            _ => None,
        }
    }

    pub(super) fn answer_gate(&mut self, code: u32) {
        self.body_flow = BodyFlow::None;
        self.response = Some(Response::gateway_error(code));
    }

    pub(super) fn resume_upstream(&self, upstreams: &mut UpstreamTable, now: Instant) {
        if let BodyFlow::Upstream(handle) = &self.body_flow {
            upstreams.resume_from_client(handle.id, now);
        }
    }

    pub(super) fn pass_gate(
        &mut self,
        pass: GatePass,
        target: ExchangeTarget,
        peer_ip: IpAddr,
        jobs: &mut JobQueues,
        now: Instant,
    ) {
        match (mem::replace(&mut self.body_flow, BodyFlow::None), pass) {
            (BodyFlow::PausedRead(reader), GatePass::Read) => {
                self.body_flow = BodyFlow::InFlight(None);
                jobs.pending
                    .push_back(Job::Disk(DiskRequest::ReadChunk { target, reader }));
            }
            (BodyFlow::PausedOpen(head), GatePass::File(guard)) => {
                self.body_flow = BodyFlow::InFlight(None);
                jobs.pending.push_back(Job::Disk(DiskRequest::Open {
                    target,
                    head,
                    guard,
                }));
            }
            (BodyFlow::PausedStart(start), GatePass::Job(slot)) => {
                let (job, lease) = start.into_job(target, slot, peer_ip);
                self.body_flow = BodyFlow::InRouter(lease, None);
                jobs.pending.push_back(Job::Router(job));
            }
            (BodyFlow::PausedUpstream { start, .. }, GatePass::Socket(slot)) => {
                self.body_flow = BodyFlow::Upstream(jobs.upstreams.open(*start, target, slot, now));
            }
            (BodyFlow::PausedUpstream { .. }, GatePass::StreamShareFull) => {
                jobs.shared.record_busy(BusyReason::StreamShare, now);
                self.answer_gate(TRANSPORT_ERR_BUSY);
            }
            (BodyFlow::Upstream(handle), GatePass::Read) => {
                jobs.upstreams.resume_from_gate(handle.id, now);
                self.body_flow = BodyFlow::Upstream(handle);
            }
            (flow, _) => self.body_flow = flow,
        }
    }

    pub(super) fn defer_stop(
        &mut self,
        code: VarInt,
        upstreams: &mut UpstreamTable,
        now: Instant,
    ) -> bool {
        match &mut self.body_flow {
            BodyFlow::InFlight(stopped) => *stopped = Some(code),
            // A job still queued is cancelled, so its stream slot frees at once
            BodyFlow::InRouter(lease, stopped) if !lease.try_cancel() => *stopped = Some(code),
            // An upstream that saw a request byte holds the slot until its head, so a cancelled request costs it
            // work for one stream slot at a time
            BodyFlow::Upstream(handle) if upstreams.defer_stop(handle.id, code, now) => {}
            _ => return false,
        }
        self.response = None;
        self.outgoing = [Bytes::new(), Bytes::new()];
        self.last_unacked_chunks = self.unacked_chunk_count();
        self.awaiting_fin_ack = false;
        self.send_deadline = None;
        true
    }

    pub(super) fn finish_body(&mut self, outcome: BodyOutcome) -> Result<bool, VarInt> {
        if self.is_send_done {
            return Ok(false);
        }
        if let BodyFlow::InFlight(Some(code)) | BodyFlow::InRouter(_, Some(code)) = self.body_flow {
            drop(outcome);
            self.end_send();
            return Err(code);
        }
        if !self.apply_body_outcome(outcome) {
            self.end_send();
            return Err(VarInt::from_u32(ERR_CANCELLED));
        }
        Ok(true)
    }

    /// Takes the bytes of a request. Returns a `Taken` when its head parses and again when the body of an upload
    /// completes, and the handler of a route starts there without a wait for the `FIN`.
    pub(super) fn take(
        &mut self,
        bytes: &[u8],
        is_tcp: bool,
        backends: &Backends,
        guard: &PeerGuard,
        peer_ip: IpAddr,
        now: Instant,
    ) -> Result<Option<Taken>, Violation> {
        self.received += bytes.len();
        if let Some(expected) = self.expected_len {
            if self.received > expected {
                return Err(Violation);
            }
            self.append_upload(bytes, now);
            return Ok(self.finish_upload().map(|start| Taken {
                stops_body: false,
                start: Some(start),
            }));
        }
        let max_head = MAX_REQUEST_HEADERS_BYTES as usize;
        let slice_len = bytes.len().min(max_head - self.request.len());
        let needed = self.request.len() + slice_len;
        if needed > self.request.capacity() {
            let target = needed
                .max(self.request.capacity().saturating_mul(2))
                .min(max_head);
            self.request.reserve_exact(target - self.request.len());
        }
        self.request.extend_from_slice(&bytes[..slice_len]);
        let Some(request) = parse_request(&self.request, self.is_early, is_tcp)? else {
            return Ok(None);
        };
        let head_len = request.head_len;
        let expected = head_len + request.body_len;
        if self.received > expected {
            return Err(Violation);
        }
        self.expected_len = Some(expected);
        self.header_deadline = None;
        let mut taken = Taken {
            stops_body: request.body_len > 0,
            start: None,
        };
        if !self.is_send_done {
            let destination = match answer(&request.op, backends, peer_ip) {
                Answer::Immediate(response) => {
                    self.response = Some(response);
                    None
                }
                Answer::Static(head) => {
                    taken.start = Some(Start::Static(head));
                    None
                }
                Answer::Router(head, route) => Some(Destination::Router(head, route)),
                // A refused stream answers before its body uploads
                Answer::Upstream(call)
                    if call.op == CallOp::Stream && guard.is_stream_share_full() =>
                {
                    guard.record_busy(BusyReason::StreamShare, now);
                    self.response = Some(Response::gateway_error(TRANSPORT_ERR_BUSY));
                    None
                }
                Answer::Upstream(call) => Some(Destination::Upstream(call)),
            };
            if let Some(destination) = destination {
                // The head is already in memory, so it is charged without a refusal and waits at its gate
                let mut memory = guard.charge_waiting(destination.head_len());
                if request.body_len == 0 {
                    taken.start = Some(destination.into_start(Bytes::new(), memory));
                } else if guard.try_reserve_body(&mut memory, request.body_len) {
                    taken.stops_body = false;
                    self.body_flow = BodyFlow::Uploading(Box::new(Upload {
                        destination,
                        body: Vec::new(),
                        body_len: request.body_len,
                        deadline: now + BODY_TIMEOUT,
                        guard: memory,
                    }));
                } else {
                    guard.record_busy(BusyReason::Body, now);
                    self.response = Some(Response::gateway_error(TRANSPORT_ERR_BUSY));
                }
            }
        }
        let head_buffer = mem::take(&mut self.request);
        self.append_upload(&head_buffer[head_len..], now);
        self.append_upload(&bytes[slice_len..], now);
        if let Some(start) = self.finish_upload() {
            taken.start = Some(start);
        }
        Ok(Some(taken))
    }

    pub(super) fn on_recv_fin(&mut self) -> Result<(), Violation> {
        if self.expected_len != Some(self.received) {
            return Err(Violation);
        }
        self.is_recv_done = true;
        self.header_deadline = None;
        Ok(())
    }

    pub(super) fn on_recv_reset(&mut self) -> Option<u32> {
        self.is_recv_done = true;
        self.header_deadline = None;
        // A reset before the last byte cancels an upload, and a start that waits at its gate goes whole with it
        let is_cancelled = matches!(
            self.body_flow,
            BodyFlow::Uploading(_) | BodyFlow::PausedStart(_) | BodyFlow::PausedUpstream { .. }
        );
        if self.expected_len.is_some() && !is_cancelled {
            return None;
        }
        self.end_send();
        Some(ERR_CANCELLED)
    }

    pub(super) fn end_send(&mut self) {
        self.response = None;
        self.outgoing = [Bytes::new(), Bytes::new()];
        self.last_unacked_chunks = 0;
        self.awaiting_fin_ack = false;
        self.send_deadline = None;
        self.body_flow = BodyFlow::None;
        self.is_send_done = true;
    }

    pub(super) fn is_done(&self) -> bool {
        self.is_send_done && self.is_recv_done
    }

    pub(super) fn take_stream_chunk(&mut self) -> Option<MemoryGuard> {
        if self.response.is_some() || self.is_send_done {
            return None;
        }
        let BodyFlow::Streaming(feed) = &self.body_flow else {
            return None;
        };
        let chunk = feed.take_chunk()?;
        if chunk.is_last {
            self.body_flow = BodyFlow::None;
        }
        self.response = Some(Response::body_chunk(chunk.bytes, chunk.is_last));
        Some(chunk.memory)
    }

    fn heap_response_bytes(&self) -> usize {
        self.response.as_ref().map_or(0, Response::heap_len)
    }

    // @INVARIANT `InFlight` charges the chunk a disk thread reads, while the bytes of an upload and of a router job sit
    // in their `MemoryGuard`, so those states do not add to this sum and their bytes count once
    fn heap_bytes(&self) -> usize {
        let flow = match &self.body_flow {
            BodyFlow::InFlight(_) => STATIC_CHUNK_SIZE,
            BodyFlow::PausedOpen(head) => head.heap_len(),
            _ => 0,
        };
        self.request.capacity() + self.heap_response_bytes() + flow
    }

    fn waiting_bytes(&self) -> usize {
        match &self.body_flow {
            BodyFlow::PausedOpen(head) => head.heap_len(),
            _ => 0,
        }
    }

    fn body_deadline(&self) -> Option<Instant> {
        match &self.body_flow {
            BodyFlow::Uploading(upload) => Some(upload.deadline),
            _ => None,
        }
    }

    fn next_deadline(&self) -> Option<Instant> {
        [
            self.header_deadline,
            self.body_deadline(),
            self.send_deadline,
            self.gate_deadline(),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    fn apply_body_outcome(&mut self, outcome: BodyOutcome) -> bool {
        match outcome {
            BodyOutcome::Head {
                outcome,
                content_type,
                code,
                total_len,
                chunk,
                next,
            } => {
                let is_fin = next.is_none();
                self.body_flow = next.map_or(BodyFlow::None, BodyFlow::Idle);
                let head = Response::header_bytes(outcome, content_type, code, total_len);
                self.response = Some(Response::body_head(head, chunk, is_fin));
                true
            }
            BodyOutcome::Chunk { chunk, next } => {
                let is_fin = next.is_none();
                self.body_flow = next.map_or(BodyFlow::None, BodyFlow::Idle);
                self.response = Some(Response::body_chunk(chunk, is_fin));
                true
            }
            BodyOutcome::Stream { content_type, feed } => {
                self.body_flow = BodyFlow::Streaming(feed);
                let head = Response::header_bytes(OUTCOME_OK, content_type, 0, u32::MAX);
                self.response = Some(Response::body_head(head, Bytes::new(), false));
                true
            }
            BodyOutcome::Failed(code) => {
                self.body_flow = BodyFlow::None;
                self.response = Some(Response::gateway_error(code));
                true
            }
            BodyOutcome::Aborted => false,
        }
    }

    /// Grows the upload buffer as bytes arrive, so a header claiming `16 MiB` holds `0 B` until payload arrives.
    /// The buffer stays inside the reservation of its `MemoryGuard`.
    fn append_upload(&mut self, part: &[u8], now: Instant) {
        let BodyFlow::Uploading(upload) = &mut self.body_flow else {
            return;
        };
        if part.is_empty() {
            return;
        }
        let needed = upload.body.len() + part.len();
        if needed > upload.body.capacity() {
            let target = needed
                .max(upload.body.capacity().saturating_mul(2))
                .min(upload.body_len);
            upload.body.reserve_exact(target - upload.body.len());
        }
        upload.body.extend_from_slice(part);
        upload.deadline = now + BODY_TIMEOUT;
    }

    fn finish_upload(&mut self) -> Option<Start> {
        if !self.is_uploading() || self.expected_len != Some(self.received) {
            return None;
        }
        let BodyFlow::Uploading(upload) = mem::replace(&mut self.body_flow, BodyFlow::None) else {
            return None;
        };
        let Upload {
            destination,
            body,
            guard,
            ..
        } = *upload;
        Some(destination.into_start(Bytes::from(body), guard))
    }
}

pub(super) struct Taken {
    pub(super) stops_body: bool,
    pub(super) start: Option<Start>,
}

pub(super) enum Start {
    Static(RequestHead),
    Router(Box<RouterStart>),
    Upstream(Box<UpstreamStart>),
}

pub(super) struct UpstreamCall {
    pub(super) op: CallOp,
    pub(super) upstream: usize,
    pub(super) head: Bytes,
    pub(super) is_early: bool,
}

pub(super) struct UpstreamStart {
    pub(super) call: UpstreamCall,
    pub(super) body: Bytes,
    pub(super) guard: MemoryGuard,
}

pub(super) struct Response {
    pub(super) head: Bytes,
    pub(super) body: Bytes,
    /// The exchange counts the body, through `heap_len` while it holds it and through each slice as it leaves. A
    /// catalog slice and a body that `track_whole_body` wrapped read `false`.
    pub(super) needs_count: bool,
    pub(super) is_fin: bool,
}

impl Response {
    /// Wraps a counted body past one chunk in one owner on `tracked_send` before its first slice. Every slice shares
    /// the allocation of the whole body, so the whole length stays counted until the last slice drops.
    pub(super) fn track_whole_body(&mut self, tracked_send: &Arc<AtomicUsize>) {
        if self.needs_count && self.body.len() > RESPONSE_CHUNK_SIZE {
            self.body = track_bytes(mem::take(&mut self.body), Some(tracked_send), None);
            self.needs_count = false;
        }
    }

    pub(super) fn body_head(head: Bytes, chunk: Bytes, is_fin: bool) -> Self {
        Self {
            head,
            body: chunk,
            needs_count: true,
            is_fin,
        }
    }

    pub(super) fn body_chunk(chunk: Bytes, is_fin: bool) -> Self {
        Self {
            head: Bytes::new(),
            body: chunk,
            needs_count: true,
            is_fin,
        }
    }

    pub(super) fn gateway_error(code: u32) -> Self {
        Self {
            head: Self::header_bytes(OUTCOME_GATEWAY_ERROR, CONTENT_BYTES, code, 0),
            body: Bytes::new(),
            needs_count: false,
            is_fin: true,
        }
    }

    fn header_bytes(outcome: u8, content_type: u16, code: u32, body_len_hint: u32) -> Bytes {
        ResponseHeader {
            outcome,
            reserved: 0,
            content_type,
            code,
            body_len_hint,
        }
        .to_le_bytes()
        .to_vec()
        .into()
    }

    fn heap_len(&self) -> usize {
        if self.needs_count { self.body.len() } else { 0 }
    }

    fn flight1(status: u8, slug: &str, body: Bytes) -> Self {
        let header = Flight1ResponseHeader {
            status,
            flags: 0,
            slug_len: slug.len() as u16,
            nak_len: body.len() as u32,
        };
        Self {
            head: [&header.to_le_bytes()[..], slug.as_bytes()].concat().into(),
            body,
            needs_count: false,
            is_fin: true,
        }
    }

    fn unary(content_type: u16, body: Bytes) -> Self {
        Self {
            head: Self::header_bytes(OUTCOME_OK, content_type, 0, body.len() as u32),
            body,
            needs_count: false,
            is_fin: true,
        }
    }
}

#[derive(Debug)]
pub(super) struct Violation;

pub(super) fn find_header_deadline<K>(exchanges: &HashMap<K, Exchange>) -> Option<Instant> {
    exchanges
        .values()
        .filter_map(|exchange| exchange.header_deadline)
        .min()
}

pub(super) fn find_body_deadline<K>(exchanges: &HashMap<K, Exchange>) -> Option<Instant> {
    exchanges.values().filter_map(Exchange::body_deadline).min()
}

pub(super) fn find_next_deadline<K>(exchanges: &HashMap<K, Exchange>) -> Option<Instant> {
    exchanges.values().filter_map(Exchange::next_deadline).min()
}

pub(super) fn answer_gate_timeouts<K: Copy>(
    exchanges: &mut HashMap<K, Exchange>,
    shared: &SharedLimits,
    now: Instant,
) -> Vec<K> {
    let mut answered = Vec::new();
    for (&key, exchange) in exchanges.iter_mut() {
        if exchange.gate_deadline().is_some_and(|due| now >= due) {
            exchange.answer_gate(TRANSPORT_ERR_TIMEOUT);
            answered.push(key);
        }
    }
    shared.record_gate_timeouts(answered.len(), now);
    answered
}

pub(super) fn find_send_deadline<K>(exchanges: &HashMap<K, Exchange>) -> Option<Instant> {
    exchanges
        .values()
        .filter_map(|exchange| exchange.send_deadline)
        .min()
}

pub(super) struct CountedBytes {
    pub(super) live: usize,
    pub(super) waiting: usize,
}

pub(super) fn calculate_counted_bytes<K>(exchanges: &HashMap<K, Exchange>) -> CountedBytes {
    let mut counted = CountedBytes {
        live: 0,
        waiting: 0,
    };
    for exchange in exchanges.values() {
        counted.live += exchange.heap_bytes();
        counted.waiting += exchange.waiting_bytes();
    }
    counted
}

pub(super) fn forget_if_done<K: Eq + Hash>(exchanges: &mut HashMap<K, Exchange>, id: K) {
    if exchanges.get(&id).is_some_and(Exchange::is_done) {
        exchanges.remove(&id);
    }
}

enum Destination {
    Router(RequestHead, RouteMatch),
    Upstream(UpstreamCall),
}

impl Destination {
    fn head_len(&self) -> usize {
        match self {
            Self::Router(head, _) => head.heap_len(),
            Self::Upstream(call) => call.head.len(),
        }
    }

    fn into_start(self, body: Bytes, guard: MemoryGuard) -> Start {
        match self {
            Self::Router(head, route) => Start::Router(Box::new(RouterStart {
                head,
                route,
                body,
                guard,
            })),
            Self::Upstream(call) => Start::Upstream(Box::new(UpstreamStart { call, body, guard })),
        }
    }
}

enum Answer {
    Immediate(Response),
    Static(RequestHead),
    Router(RequestHead, RouteMatch),
    Upstream(UpstreamCall),
}

struct Request<'a> {
    head_len: usize,
    body_len: usize,
    op: Op<'a>,
}

enum Op<'a> {
    OpenApp { path: &'a str },
    ListApps,
    FetchSym { slug: &'a [u8] },
    Call(Call<'a>),
    InvalidMeta,
}

#[rustfmt::skip]
struct Call<'a> {
    op           : CallOp,
    wire_op      : u8,
    slug         : &'a str,
    path         : &'a str,
    meta         : &'a [u8],
    content_type : u16,
    body_len     : u32,
    is_0rtt      : bool,
}

/// The length of a head as far as its first bytes tell it, the fixed part of its op until that part arrived and then
/// the fixed part with its slug, path and metadata. Before the op byte arrived it is the fixed part of a
/// `RequestHeader`, the shorter of the two.
fn calculate_head_len(bytes: &[u8]) -> usize {
    if bytes.get(1) == Some(&WIRE_OP_OPEN_APP) {
        return bytes
            .first_chunk::<FLIGHT1_REQUEST_SIZE>()
            .map_or(FLIGHT1_REQUEST_SIZE, |head| {
                let header = Flight1RequestHeader::from_le_bytes(head);
                FLIGHT1_REQUEST_SIZE + usize::from(header.path_len)
            });
    }
    bytes
        .first_chunk::<REQUEST_SIZE>()
        .map_or(REQUEST_SIZE, |head| {
            let header = RequestHeader::from_le_bytes(head);
            REQUEST_SIZE
                + usize::from(header.slug_len)
                + usize::from(header.path_len)
                + usize::from(header.meta_len)
        })
}

/// Parses a stream's opening request once its header, slug, route, and metadata have arrived.
fn parse_request(
    bytes: &[u8],
    is_early: bool,
    is_tcp: bool,
) -> Result<Option<Request<'_>>, Violation> {
    let Some(&op) = bytes.get(1) else {
        return Ok(None);
    };
    if op == WIRE_OP_OPEN_APP {
        let Some(head) = bytes.first_chunk::<FLIGHT1_REQUEST_SIZE>() else {
            return Ok(None);
        };
        let header = Flight1RequestHeader::from_le_bytes(head);
        check_early_flag(header.flags, is_early, is_tcp)?;
        validate_flight1_request_header(&header).map_err(|_| Violation)?;
        let head_len = FLIGHT1_REQUEST_SIZE + usize::from(header.path_len);
        let Some(path) = bytes.get(FLIGHT1_REQUEST_SIZE..head_len) else {
            return Ok(None);
        };
        return Ok(Some(Request {
            head_len,
            body_len: 0,
            op: Op::OpenApp {
                path: read_path(path)?,
            },
        }));
    }
    let Some(head) = bytes.first_chunk::<REQUEST_SIZE>() else {
        return Ok(None);
    };
    let header = RequestHeader::from_le_bytes(head);
    check_early_flag(header.flags, is_early, is_tcp)?;
    validate_request_header(&header).map_err(|_| Violation)?;
    let slug_end = REQUEST_SIZE + usize::from(header.slug_len);
    let path_end = slug_end + usize::from(header.path_len);
    let head_len = path_end + usize::from(header.meta_len);
    if bytes.len() < head_len {
        return Ok(None);
    }
    let slug = &bytes[REQUEST_SIZE..slug_end];
    if !is_valid_slug(slug) {
        return Err(Violation);
    }
    let op = match header.wire_op {
        WIRE_OP_LIST_APPS => Op::ListApps,
        WIRE_OP_FETCH_SYM => Op::FetchSym { slug },
        wire_op => {
            let slug_str = core::str::from_utf8(slug).map_err(|_| Violation)?;
            let path = read_path(&bytes[slug_end..path_end])?;
            let meta = &bytes[path_end..head_len];
            let call_op = match wire_op {
                WIRE_OP_QUERY => CallOp::Query,
                WIRE_OP_ACTION => CallOp::Action,
                _ => CallOp::Stream,
            };
            let call = Call {
                op: call_op,
                wire_op,
                slug: slug_str,
                path,
                meta,
                content_type: header.content_type,
                body_len: header.body_len,
                is_0rtt: header.flags & REQ_FLAG_0RTT != 0,
            };
            if validate_meta_bytes(meta, MAX_SQE_META_PAIRS, true).is_err() {
                Op::InvalidMeta
            } else {
                Op::Call(call)
            }
        }
    };
    Ok(Some(Request {
        head_len,
        body_len: header.body_len as usize,
        op,
    }))
}

// @SECURITY On QUIC a stream opened while handshaking arrived in 0-RTT, so a header there without `REQ_FLAG_0RTT` is
// a `Violation` and the validators check the flag the client sent. A flagged stream after the handshake stays legal,
// since `quinn-proto 0.11.19` still decrypts 0-RTT packets after `Finished`. TCP does not carry early data.
fn check_early_flag(flags: u16, is_early: bool, is_tcp: bool) -> Result<(), Violation> {
    let is_flagged = flags & REQ_FLAG_0RTT != 0;
    if (is_tcp && is_flagged) || (is_early && !is_flagged) {
        return Err(Violation);
    }
    Ok(())
}

fn read_path(bytes: &[u8]) -> Result<&str, Violation> {
    core::str::from_utf8(bytes)
        .ok()
        .filter(|path| path.starts_with('/'))
        .ok_or(Violation)
}

fn answer(op: &Op<'_>, backends: &Backends, peer_ip: IpAddr) -> Answer {
    let catalog = &backends.catalog;
    match op {
        Op::OpenApp { path } => match catalog.route(path) {
            Route::App(app) => Answer::Immediate(Response::flight1(
                FLIGHT1_NAK_FOLLOWS,
                &app.slug,
                app.image.clone(),
            )),
            Route::Catalog => Answer::Immediate(Response::flight1(
                FLIGHT1_CATALOG_FOLLOWS,
                "",
                catalog.body().clone(),
            )),
            Route::NotFound => {
                Answer::Immediate(Response::flight1(FLIGHT1_NOT_FOUND, "", Bytes::new()))
            }
        },
        Op::ListApps => Answer::Immediate(Response::unary(CONTENT_BYTES, catalog.body().clone())),
        Op::FetchSym { slug } => match catalog.find_app(slug).and_then(|app| app.symbols.clone()) {
            Some(table) => Answer::Immediate(Response::unary(CONTENT_UTF8, table)),
            None => Answer::Immediate(Response::gateway_error(TRANSPORT_ERR_NOT_FOUND)),
        },
        Op::Call(call) => {
            let op = call.op;
            // A slug has one dynamic backend, so its upstream answers before the routes and the files
            if let Some(upstream) = backends.upstreams.find(call.slug, call.path) {
                let head = encode_request(&ForwardedHead {
                    wire_op: call.wire_op,
                    content_type: call.content_type,
                    path: call.path,
                    meta: call.meta,
                    body_len: call.body_len,
                    peer_ip,
                    is_early: call.is_0rtt,
                });
                return Answer::Upstream(UpstreamCall {
                    op,
                    upstream,
                    head,
                    is_early: call.is_0rtt,
                });
            }
            let build_head = |meta: &[u8]| RequestHead {
                slug: call.slug.into(),
                route: call.path.into(),
                meta: meta.into(),
                content_type: call.content_type,
                is_0rtt: call.is_0rtt,
            };
            match backends.router.find_route(op, call.slug, call.path) {
                Some(route) => Answer::Router(build_head(call.meta), route),
                // A static open reads the slug and the route, so it does not hold the metadata
                None if op == CallOp::Query && catalog.find_app(call.slug.as_bytes()).is_some() => {
                    Answer::Static(build_head(&[]))
                }
                None => Answer::Immediate(Response::gateway_error(TRANSPORT_ERR_NOT_FOUND)),
            }
        }
        Op::InvalidMeta => Answer::Immediate(Response::gateway_error(TRANSPORT_ERR_INVALID_ARG)),
    }
}

#[cfg(any(test, fuzzing))]
pub(super) mod fuzz;
