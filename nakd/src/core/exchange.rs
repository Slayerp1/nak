//! One request and its response on a stream of a peer, from the parse of its head to the end of its send, with the
//! deadlines and the counted bytes of the exchanges of a peer.

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hash, Hasher};
use std::mem;
use std::net::IpAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;
use std::vec;

use bytes::Bytes;
use quinn_proto::VarInt;

use nak_abi::route::{RouteParts, split_route, strip_slug};
use nak_abi::wire::{
    CONTENT_BYTES, CONTENT_UTF8, ERR_CANCELLED, ERR_WIRE_VERSION_BASE, FLIGHT1_CATALOG_FOLLOWS,
    FLIGHT1_HAS_ROUTE_PAYLOAD, FLIGHT1_NAK_FOLLOWS, FLIGHT1_NAK_UP_TO_DATE, FLIGHT1_NOT_FOUND, Flight1RequestHeader,
    Flight1ResponseHeader, MAX_REQUEST_HEADERS_BYTES, MAX_ROUTE_BYTES, MAX_SQE_META_PAIRS, MAX_UPSTREAM_META_BYTES,
    MAX_UPSTREAM_META_PAIRS, MUX_INITIAL_REQ_STREAM_CREDIT, NAK1_WIRE_VERSION, OUTCOME_GATEWAY_ERROR, OUTCOME_OK,
    REQ_FLAG_0RTT, RequestHeader, ResponseHeader, TRANSPORT_ERR_BUSY, TRANSPORT_ERR_INVALID_ARG,
    TRANSPORT_ERR_NOT_FOUND, TRANSPORT_ERR_REQUEST_TOO_LARGE, TRANSPORT_ERR_TIMEOUT, WIRE_OP_ACTION, WIRE_OP_FETCH_SYM,
    WIRE_OP_LIST_APPS, WIRE_OP_OPEN_APP, WIRE_OP_QUERY, is_valid_slug, validate_flight1_request_header,
    validate_meta_bytes, validate_request_header, validate_upstream_request_header,
};
use nak_pack::asset_index::ASSET_INDEX_ROUTE;

use crate::catalog::{Catalog, Route};
use crate::limits::pace::{PaceMark, PaceVerdict, judge_pace};
use crate::limits::{
    BODY_TIMEOUT, BusyReason, GatePass, HEADER_TIMEOUT, IpCounters, LineTicket, MemoryGuard, PeerGuard,
    RequestWindowSlot, SharedLimits,
};
use crate::request_log::{RequestLog, RequestRecord, SendEnd};
use crate::router::{LeaseHandle, ReadyRouterRequest, RouteMatch};
use crate::static_files::{DiskRequest, STATIC_CHUNK_BYTES, StaticReader, StaticRequest};
use crate::stream::StreamFeed;
use crate::upstream::{ForwardedHead, encode_request, parse_gateway_pairs};

use super::gates::{AskTest, PeerGates};
use super::upstream_table::{UpstreamHandle, UpstreamTable};
use super::{
    Backends, BodyOutcome, CallOp, ExchangeId, Job, JobQueues, RESPONSE_CHUNK_BYTES, RequestHead, track_bytes,
};

pub(super) const FLIGHT1_REQUEST_BYTES: usize = size_of::<Flight1RequestHeader>();
pub(super) const REQUEST_BYTES: usize = size_of::<RequestHeader>();
const MAX_GATEWAY_HEAD_BYTES: usize = REQUEST_BYTES + MAX_ROUTE_BYTES + MAX_UPSTREAM_META_BYTES;
const PARKED_BODIES_PER_PEER: usize = 2;
const ID_HASH_FACTOR: u64 = 0x517c_c1b7_2722_0a95;

/// The exchanges of a peer by stream id, hashed by [`IdHasher`].
pub(super) type ExchangeMap<K> = HashMap<K, Exchange, BuildHasherDefault<IdHasher>>;

/// A multiply hash for ids that `quinn-proto` and the stream limit of a peer bound, a slab index or a stream id.
#[derive(Default)]
pub(super) struct IdHasher(u64);

impl Hasher for IdHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.write_u64(u64::from(byte));
        }
    }

    fn write_u32(&mut self, value: u32) {
        self.write_u64(u64::from(value));
    }

    fn write_u64(&mut self, value: u64) {
        self.0 = (self.0.rotate_left(5) ^ value).wrapping_mul(ID_HASH_FACTOR);
    }

    fn write_usize(&mut self, value: usize) {
        self.write_u64(value as u64);
    }
}

/// Where the bytes of a request come from, which sets the cap of its head, its parser and the address it answers to.
/// A request of the gateway names its client address in its head.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(super) enum Origin {
    Quic(IpAddr),
    Tcp(IpAddr),
    Gateway,
}

impl Origin {
    fn max_head_len(self) -> usize {
        match self {
            Self::Gateway => MAX_GATEWAY_HEAD_BYTES,
            Self::Quic(_) | Self::Tcp(_) => MAX_REQUEST_HEADERS_BYTES as usize,
        }
    }
}

/// The flow of an exchange. Each flow that waits at a gate holds the ticket of its ask.
pub(super) enum BodyFlow {
    None,
    Uploading(Box<Upload>),
    /// A body without room that waits at the gate of bodies, with its head and its buffer outside the counter.
    PausedBody(Box<ParkedBody>),
    /// A complete request to a route that waits at the router gate, freed whole by the I/O thread.
    PausedStart(Box<ReadyRouterRequest>, LineTicket),
    /// A job handed to the router threads, with the code of a `STOP` that waits for its completion.
    InRouter(LeaseHandle, Option<VarInt>),
    PausedUpstream {
        start: Box<ReadyUpstreamRequest>,
        deadline: Instant,
        ticket: LineTicket,
    },
    Upstream(UpstreamHandle),
    PausedOpen(StaticRequest, LineTicket),
    InFlight(Option<VarInt>),
    Idle(StaticReader),
    PausedRead(StaticReader, LineTicket),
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

pub(super) struct ParkedBody {
    destination: Destination,
    body: Vec<u8>,
    body_len: usize,
    ticket: LineTicket,
}

#[rustfmt::skip]
pub(super) struct Exchange {
    pub(super) received           : usize,
    pub(super) expected_len       : Option<usize>,
    pub(super) header_deadline    : Option<Instant>,
    pub(super) is_recv_done       : bool,
    pub(super) body_flow          : BodyFlow,

    /// The head and the image of a Flight-1 whose route reply waits in `response` behind it.
    pub(super) lead               : Option<WireResponse>,
    pub(super) response           : Option<WireResponse>,
    pub(super) is_counted_reply   : bool,
    pub(super) counted_reply_len  : usize,

    pub(super) outgoing           : [Bytes; 2],
    pub(super) send_deadline      : Option<Instant>,
    pub(super) unacked_bytes      : Option<Arc<AtomicUsize>>,
    pub(super) last_unacked_bytes : usize,
    pub(super) handed_len         : usize,
    pub(super) pace_mark          : Option<PaceMark>,
    pub(super) is_fin_queued      : bool,
    pub(super) is_send_done       : bool,
    pub(super) record             : Option<Box<RequestRecord>>,

    request        : Vec<u8>,
    /// The request bytes the transport granted the stream from byte 0, its initial window until an upload raises it.
    request_credit : usize,
    request_window : Option<RequestWindowSlot>,
    is_early       : bool,
}

impl Exchange {
    pub(super) fn new(is_early: bool, slot: RequestWindowSlot) -> Self {
        Self {
            received: 0,
            expected_len: None,
            header_deadline: None,
            is_recv_done: false,
            body_flow: BodyFlow::None,
            lead: None,
            response: None,
            is_counted_reply: false,
            counted_reply_len: 0,
            outgoing: [Bytes::new(), Bytes::new()],
            send_deadline: None,
            unacked_bytes: None,
            last_unacked_bytes: 0,
            handed_len: 0,
            pace_mark: None,
            is_fin_queued: false,
            is_send_done: false,
            record: None,
            request: Vec::new(),
            request_credit: MUX_INITIAL_REQ_STREAM_CREDIT as usize,
            request_window: Some(slot),
            is_early,
        }
    }

    pub(super) fn is_uploading(&self) -> bool {
        matches!(self.body_flow, BodyFlow::Uploading(_))
    }

    pub(super) fn is_body_parked(&self) -> bool {
        matches!(self.body_flow, BodyFlow::PausedBody(_))
    }

    /// Raises the request credit of an upload past the initial window to its wire head with its body, at least `floor`,
    /// and returns the window left ahead of `received`.
    pub(super) fn raise_request_window(&mut self, floor: usize) -> u32 {
        if let Some(expected) = self.expected_len
            && self.is_uploading()
            && !self.is_recv_done
            && expected > MUX_INITIAL_REQ_STREAM_CREDIT as usize
        {
            self.request_credit = expected.max(floor);
        }
        self.request_credit.saturating_sub(self.received) as u32
    }

    /// An upload or a parked body, whose recv half carries body bytes.
    pub(super) fn is_receiving_body(&self) -> bool {
        self.is_uploading() || self.is_body_parked()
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
            BodyFlow::PausedBody(parked) => Some(parked.ticket.parked_at() + BODY_TIMEOUT),
            _ => None,
        }
    }

    pub(super) fn unacked_len(&self) -> usize {
        self.unacked_bytes
            .as_ref()
            .map_or(0, |unacked| unacked.load(Ordering::Relaxed))
    }

    /// The bytes of the reply that `quinn-proto` holds unacknowledged, the slice the exchange still hands on excluded.
    pub(super) fn in_flight_len(&self) -> usize {
        self.unacked_len().saturating_sub(self.outgoing[1].len())
    }

    pub(super) fn holds_response(&self) -> bool {
        self.lead.is_some() || self.response.is_some() || !self.outgoing[0].is_empty() || !self.outgoing[1].is_empty()
    }

    /// The ticket of a flow that waits at a gate.
    pub(super) fn ticket(&self) -> Option<&LineTicket> {
        match &self.body_flow {
            BodyFlow::PausedRead(_, ticket)
            | BodyFlow::PausedOpen(_, ticket)
            | BodyFlow::PausedStart(_, ticket)
            | BodyFlow::PausedUpstream { ticket, .. } => Some(ticket),
            BodyFlow::PausedBody(parked) => Some(&parked.ticket),
            _ => None,
        }
    }

    pub(super) fn ticket_mut(&mut self) -> Option<&mut LineTicket> {
        match &mut self.body_flow {
            BodyFlow::PausedRead(_, ticket)
            | BodyFlow::PausedOpen(_, ticket)
            | BodyFlow::PausedStart(_, ticket)
            | BodyFlow::PausedUpstream { ticket, .. } => Some(ticket),
            BodyFlow::PausedBody(parked) => Some(&mut parked.ticket),
            _ => None,
        }
    }

    /// The test of the ask of a flow that waits at a gate, and `Read` for a flow on an upstream socket, whose ask
    /// sits on its socket.
    pub(super) fn find_ask_test(&self) -> Option<AskTest> {
        match &self.body_flow {
            BodyFlow::PausedRead(..) | BodyFlow::Upstream(_) => Some(AskTest::Read),
            BodyFlow::PausedOpen(..) => Some(AskTest::Open),
            BodyFlow::PausedStart(start, _) => Some(AskTest::Start(start.route.route_bound().clone())),
            BodyFlow::PausedUpstream { start, .. } => Some(AskTest::Upstream {
                is_stream: start.call.op == CallOp::Stream,
            }),
            BodyFlow::PausedBody(parked) => Some(AskTest::Body {
                need: parked.destination.head_len() + parked.body_len,
            }),
            _ => None,
        }
    }

    pub(super) fn finish_upload(&mut self, now: Instant) -> Option<ReadyRequest> {
        if !self.is_uploading() || self.expected_len != Some(self.received) {
            return None;
        }
        let BodyFlow::Uploading(upload) = mem::replace(&mut self.body_flow, BodyFlow::None) else {
            return None;
        };
        self.pace_mark = None;
        if let Some(record) = &mut self.record {
            record.record_body(now);
        }
        let Upload {
            destination,
            body,
            guard,
            ..
        } = *upload;
        Some(destination.into_start(Bytes::from(body), guard))
    }

    pub(super) fn answer_gate(&mut self, code: u32) {
        self.body_flow = BodyFlow::None;
        self.response = Some(WireResponse::gateway_error(code));
    }

    pub(super) fn resume_upstream(&self, upstreams: &mut UpstreamTable, now: Instant) {
        if let BodyFlow::Upstream(handle) = &self.body_flow {
            upstreams.resume_from_client(handle.id, now);
        }
    }

    /// Serves the pass of a flow that its walk took out of the line of the server, its ticket defused first. A body
    /// takes the guard that the walk reserved and uploads from the bytes it buffered, with the deadline of an upload.
    pub(super) fn apply_gate_pass(
        &mut self,
        pass: GatePass,
        exchange_id: ExchangeId,
        jobs: &mut JobQueues,
        now: Instant,
    ) {
        if let Some(ticket) = self.ticket_mut() {
            ticket.defuse();
        }
        match (mem::replace(&mut self.body_flow, BodyFlow::None), pass) {
            (BodyFlow::PausedRead(reader, _), GatePass::Read) => {
                self.body_flow = BodyFlow::InFlight(None);
                jobs.pending
                    .push_back(Job::Disk(DiskRequest::ReadChunk { exchange_id, reader }));
            }
            (BodyFlow::PausedOpen(request, _), GatePass::File(guard)) => {
                self.body_flow = BodyFlow::InFlight(None);
                jobs.pending.push_back(Job::Disk(DiskRequest::Open {
                    exchange_id,
                    request,
                    guard,
                }));
            }
            (BodyFlow::PausedStart(start, _), GatePass::Job(slot)) => {
                self.body_flow = BodyFlow::InRouter(jobs.enqueue_router_job(*start, exchange_id, slot), None);
            }
            (BodyFlow::PausedUpstream { start, .. }, GatePass::Socket(slot)) => {
                self.body_flow = BodyFlow::Upstream(jobs.upstreams.open(*start, exchange_id, slot, now));
            }
            (BodyFlow::PausedUpstream { .. }, GatePass::StreamShareFull) => {
                jobs.shared.record_busy(BusyReason::StreamShare, now);
                self.answer_gate(TRANSPORT_ERR_BUSY);
            }
            (BodyFlow::PausedBody(parked), GatePass::Body(memory)) => {
                let ParkedBody {
                    destination,
                    body,
                    body_len,
                    ..
                } = *parked;
                self.release_raised_window();
                self.body_flow = BodyFlow::Uploading(Box::new(Upload {
                    destination,
                    body,
                    body_len,
                    deadline: now + BODY_TIMEOUT,
                    guard: memory,
                }));
            }
            (BodyFlow::Upstream(handle), GatePass::Read) => {
                jobs.upstreams.resume_from_gate(handle.id, now);
                self.body_flow = BodyFlow::Upstream(handle);
            }
            (flow, _) => self.body_flow = flow,
        }
    }

    pub(super) fn defer_stop(&mut self, code: VarInt, upstreams: &mut UpstreamTable, now: Instant) -> bool {
        match &mut self.body_flow {
            BodyFlow::InFlight(stopped) => *stopped = Some(code),
            // A job still queued is cancelled, so its stream slot frees at once
            BodyFlow::InRouter(lease, stopped) if !lease.try_cancel() => *stopped = Some(code),
            // An upstream that saw a request byte holds the slot until its head, so a cancelled request costs it
            // work for one stream slot at a time
            BodyFlow::Upstream(handle) if upstreams.defer_stop(handle.id, code, now) => {}
            _ => return false,
        }
        self.finish_record(SendEnd::Cancelled(code));
        self.drop_unsent();
        true
    }

    /// A static reply whose next chunk the disk thread reads keeps its exchange until the read lands, as `defer_stop`
    /// keeps it, since `heap_bytes` charges that chunk until then.
    pub(super) fn defer_reset_in_flight(&mut self, code: VarInt) -> bool {
        let BodyFlow::InFlight(stopped) = &mut self.body_flow else {
            return false;
        };
        *stopped = Some(code);
        self.finish_record(SendEnd::TooSlow);
        self.drop_unsent();
        true
    }

    pub(super) fn apply_body_outcome(&mut self, outcome: BodyOutcome) -> Result<bool, VarInt> {
        if self.is_send_done {
            return Ok(false);
        }
        if let BodyFlow::InFlight(Some(code)) | BodyFlow::InRouter(_, Some(code)) = self.body_flow {
            drop(outcome);
            self.end_send(SendEnd::Cancelled(code));
            return Err(code);
        }
        if !self.store_body_outcome(outcome) {
            self.end_send(SendEnd::FileError);
            return Err(VarInt::from_u32(ERR_CANCELLED));
        }
        Ok(true)
    }

    /// Feeds the bytes of a request. Returns a `Taken` when its head parses and again when the body of an upload
    /// completes, and the handler of a route starts there without a wait for the `FIN`. With `can_park_body`, a body
    /// without room parks at the gate of bodies, its ask at `exchange_id` among the asks of `gates`.
    pub(super) fn feed_bytes(
        &mut self,
        bytes: &[u8],
        origin: Origin,
        can_park_body: bool,
        backends: &Backends,
        gates: &mut PeerGates,
        guard: &mut PeerGuard,
        exchange_id: ExchangeId,
        jobs: &mut JobQueues,
        now: Instant,
    ) -> Result<Option<Taken>, FeedError> {
        self.received += bytes.len();
        if let Some(expected) = self.expected_len {
            if self.received > expected {
                return Err(FeedError::Violation);
            }
            self.append_upload(bytes, now);
            return Ok(self.finish_upload(now).map(|start| Taken {
                stops_body: false,
                is_parked: false,
                has_lead: false,
                start: Some(start),
            }));
        }
        let max_head = origin.max_head_len();
        let slice_len = bytes.len().min(max_head - self.request.len());
        let needed = self.request.len() + slice_len;
        if needed > self.request.capacity() {
            let target = needed.max(self.request.capacity().saturating_mul(2)).min(max_head);
            self.request.reserve_exact(target - self.request.len());
        }
        #[expect(clippy::indexing_slicing, reason = "slice_len is at most bytes.len()")]
        self.request.extend_from_slice(&bytes[..slice_len]);
        let (request, peer_ip) = match origin {
            Origin::Quic(peer_ip) | Origin::Tcp(peer_ip) => {
                let Some(request) = parse_request(&self.request, self.is_early, origin)? else {
                    return Ok(None);
                };
                (request, peer_ip)
            }
            Origin::Gateway => {
                let Some(ParsedGatewayRequest { request, client_ip }) = parse_gateway_request(&self.request)? else {
                    return Ok(None);
                };
                // @INVARIANT A request of the gateway binds its client address before its first charge or gate, so
                // every share it takes reads that address
                gates.bind_client(guard, client_ip, now);
                (request, client_ip)
            }
        };
        let head_len = request.head_len;
        let expected = head_len + request.body_len;
        if self.received > expected {
            return Err(FeedError::Violation);
        }
        self.expected_len = Some(expected);
        jobs.count_request();
        self.record = (jobs.request_log.as_ref())
            .map(|log| build_request_record(log, &request, origin, peer_ip, self.is_early, &backends.catalog, now));
        let mut taken = Taken {
            stops_body: request.body_len > 0,
            is_parked: false,
            has_lead: false,
            start: None,
        };
        if !self.is_send_done {
            let destination = match answer(&request.op, backends, peer_ip) {
                Answer::Immediate(response) => {
                    self.response = Some(response);
                    None
                }
                Answer::Static(request) => {
                    taken.start = Some(ReadyRequest::Static(request));
                    None
                }
                // The image leaves at once while the backend answers the route behind it
                Answer::ImageAndRoute(image, destination) => {
                    self.lead = Some(image);
                    taken.has_lead = true;
                    Some(destination)
                }
                // A refused stream answers before its body uploads
                Answer::Call(Destination::Upstream(call))
                    if call.op == CallOp::Stream && guard.is_stream_share_full() =>
                {
                    guard.record_busy(BusyReason::StreamShare, now);
                    self.response = Some(WireResponse::gateway_error(TRANSPORT_ERR_BUSY));
                    None
                }
                Answer::Call(destination) => Some(destination),
            };
            if let Some(destination) = destination {
                if request.body_len == 0 {
                    // The head is already in memory, so it is charged without a refusal and waits at its gate
                    let memory = guard.charge_waiting(destination.head_len());
                    taken.start = Some(destination.into_start(Bytes::new(), memory));
                } else {
                    self.admit_body(
                        destination,
                        request.body_len,
                        can_park_body,
                        gates,
                        guard,
                        exchange_id,
                        jobs,
                        now,
                        &mut taken,
                    );
                }
            }
        }
        if self.is_send_done {
            self.finish_record(SendEnd::Cancelled(VarInt::from_u32(ERR_CANCELLED)));
        }
        let head_buffer = mem::take(&mut self.request);
        #[expect(clippy::indexing_slicing, reason = "the parse found head_len bytes in head_buffer")]
        self.append_upload(&head_buffer[head_len..], now);
        #[expect(clippy::indexing_slicing, reason = "slice_len is at most bytes.len()")]
        self.append_upload(&bytes[slice_len..], now);
        if let Some(start) = self.finish_upload(now) {
            taken.start = Some(start);
        }
        Ok(Some(taken))
    }

    pub(super) fn handle_recv_fin(&mut self) -> Result<(), Violation> {
        if self.expected_len != Some(self.received) {
            return Err(Violation);
        }
        self.end_recv();
        Ok(())
    }

    pub(super) fn handle_recv_reset(&mut self) -> Option<u32> {
        self.end_recv();
        // A reset before the last byte cancels an upload, and a start that waits at its gate goes whole with it
        let is_cancelled = matches!(
            self.body_flow,
            BodyFlow::Uploading(_)
                | BodyFlow::PausedBody(_)
                | BodyFlow::PausedStart(..)
                | BodyFlow::PausedUpstream { .. }
        );
        if self.expected_len.is_some() && !is_cancelled {
            return None;
        }
        self.end_send(SendEnd::Cancelled(VarInt::from_u32(ERR_CANCELLED)));
        Some(ERR_CANCELLED)
    }

    /// Ends the recv half and gives back its slot at once, so a stream of the same batch finds it.
    pub(super) fn end_recv(&mut self) {
        self.is_recv_done = true;
        self.request_window = None;
        self.header_deadline = None;
    }

    /// @SECURITY The header deadline runs from the first byte of a request until its body starts receiving or its recv
    /// half ends, so a parsed head that holds its FIN gives its slot back at `HEADER_TIMEOUT`. A body that receives runs
    /// on its body or gate deadline, and an upload whose last byte came without FIN gets the header deadline from then.
    pub(super) fn arm_header_deadline(&mut self, now: Instant) {
        if self.is_recv_done || self.is_receiving_body() {
            self.header_deadline = None;
        } else {
            self.header_deadline.get_or_insert(now + HEADER_TIMEOUT);
        }
    }

    pub(super) fn end_send(&mut self, end: SendEnd) {
        self.finish_record(end);
        self.lead = None;
        self.response = None;
        self.outgoing = [Bytes::new(), Bytes::new()];
        self.last_unacked_bytes = 0;
        self.is_fin_queued = false;
        self.send_deadline = None;
        self.body_flow = BodyFlow::None;
        self.is_send_done = true;
        self.handed_len = 0;
        self.pace_mark = None;
        self.is_counted_reply = false;
        self.counted_reply_len = 0;
    }

    /// Installs a counted body. The exchange keeps the length of the largest body it installed counted until the send
    /// ends, since the transport can still hold a slice of one body when the next is installed.
    pub(super) fn install_counted_body(&mut self, response: WireResponse) {
        self.counted_reply_len = self.counted_reply_len.max(response.body.len());
        self.is_counted_reply = true;
        self.response = Some(response);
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
        self.install_counted_body(WireResponse::body_chunk(chunk.bytes, chunk.is_last));
        Some(chunk.memory)
    }

    pub(super) fn calculate_pending(&self, in_transport: usize) -> usize {
        if let BodyFlow::Uploading(upload) = &self.body_flow {
            return upload.body_len.saturating_sub(upload.body.len());
        }
        if !self.is_counted_reply {
            return 0;
        }
        self.calculate_in_flight(in_transport) + self.read_queued_len()
    }

    /// The counted bytes the exchange keeps alive for its client. A reply keeps its whole installed body counted while
    /// any byte of it is unsent or in the transport, since its slices share one allocation, and an upload keeps its
    /// whole reservation.
    pub(super) fn calculate_held(&self, in_transport: usize) -> usize {
        if let BodyFlow::Uploading(upload) = &self.body_flow {
            return upload.guard.len();
        }
        if !self.is_counted_reply {
            return 0;
        }
        let in_flight = self.calculate_in_flight(in_transport);
        let held = if in_flight > 0 {
            in_flight.max(self.counted_reply_len)
        } else {
            0
        };
        held + self.read_queued_len()
    }

    fn judge_backlog(&mut self, backlog: &Backlog<impl Copy>, level: u32, now: Instant, is_fresh: bool) -> bool {
        let Backlog {
            pending,
            held,
            in_transport,
            ..
        } = *backlog;
        let delivered = match &self.body_flow {
            BodyFlow::Uploading(upload) => upload.body.len(),
            _ => self.handed_len.saturating_sub(in_transport),
        };
        let mark = if is_fresh { None } else { self.pace_mark };
        match judge_pace(mark, pending, held, delivered, now, level) {
            PaceVerdict::Keep(mark) => {
                self.pace_mark = mark;
                false
            }
            PaceVerdict::Reset => true,
        }
    }

    fn calculate_in_flight(&self, in_transport: usize) -> usize {
        let unsent = self.response.as_ref().map_or(0, |response| response.body.len());
        unsent + in_transport
    }

    fn read_queued_len(&self) -> usize {
        match &self.body_flow {
            BodyFlow::Streaming(feed) => feed.queued_len(),
            _ => 0,
        }
    }

    fn finish_record(&mut self, end: SendEnd) {
        if let Some(mut record) = self.record.take() {
            record.record_end(end);
        }
    }

    fn drop_unsent(&mut self) {
        self.lead = None;
        self.response = None;
        self.outgoing = [Bytes::new(), Bytes::new()];
        self.last_unacked_bytes = self.unacked_len();
        self.is_fin_queued = false;
        self.send_deadline = None;
    }

    fn heap_response_bytes(&self) -> usize {
        self.response.as_ref().map_or(0, WireResponse::heap_len)
    }

    // @INVARIANT `InFlight` charges the chunk a disk thread reads, while the bytes of an upload and of a router job sit
    // in their `MemoryGuard`, so those states do not add to this sum and their bytes count once. The head and the buffer
    // of a parked body stay outside the counter inside the window of its stream, as the unread bytes of a QUIC stream
    // do, so its need stays its charged head with its whole body. A granted window counts only for the bytes that used
    // it, and the slots of `RequestWindowSlot` bound the windows granted to one eighth of `max_memory_bytes`, which the
    // cap of the counter leaves out
    fn heap_bytes(&self) -> usize {
        let flow = match &self.body_flow {
            BodyFlow::InFlight(_) => STATIC_CHUNK_BYTES,
            BodyFlow::PausedOpen(request, _) => request.heap_len(),
            _ => 0,
        };
        self.request.capacity() + self.heap_response_bytes() + flow
    }

    /// @SECURITY A body of 64 KiB or less reserves its head and body only, inside the initial window of its stream, so
    /// it keeps its slot until its request half closes.
    fn release_raised_window(&mut self) {
        if self.expected_len > Some(MUX_INITIAL_REQ_STREAM_CREDIT as usize) {
            self.request_window = None;
        }
    }

    fn waiting_bytes(&self) -> usize {
        match &self.body_flow {
            BodyFlow::PausedOpen(request, _) => request.heap_len(),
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

    fn store_body_outcome(&mut self, outcome: BodyOutcome) -> bool {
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
                let head = WireResponse::header_bytes(outcome, content_type, code, total_len);
                self.install_counted_body(WireResponse::body_head(head, chunk, is_fin));
                true
            }
            BodyOutcome::Chunk { chunk, next } => {
                let is_fin = next.is_none();
                self.body_flow = next.map_or(BodyFlow::None, BodyFlow::Idle);
                self.install_counted_body(WireResponse::body_chunk(chunk, is_fin));
                true
            }
            BodyOutcome::Stream { content_type, feed } => {
                self.body_flow = BodyFlow::Streaming(feed);
                let head = WireResponse::header_bytes(OUTCOME_OK, content_type, 0, u32::MAX);
                self.install_counted_body(WireResponse::body_head(head, Bytes::new(), false));
                true
            }
            BodyOutcome::Failed(code) => {
                self.answer_gate(code);
                true
            }
            BodyOutcome::FileError => {
                self.finish_record(SendEnd::FileError);
                self.answer_gate(TRANSPORT_ERR_NOT_FOUND);
                true
            }
            BodyOutcome::Aborted => false,
        }
    }

    /// Answers a body past every bound of the server with `Oversized`, and reserves the need of the others, the charged
    /// head of `destination` with its body. A body that does not fit parks while `can_park_body` holds, and gets `Busy`
    /// when it does not. A body that cannot park gets `Busy` beside a line of bodies, since it would pass ahead of its
    /// head. A parked or refused body does not move a counter.
    fn admit_body(
        &mut self,
        destination: Destination,
        body_len: usize,
        can_park_body: bool,
        gates: &PeerGates,
        guard: &PeerGuard,
        exchange_id: ExchangeId,
        jobs: &mut JobQueues,
        now: Instant,
        taken: &mut Taken,
    ) {
        let need = destination.head_len() + body_len;
        if guard.is_request_too_large(need) {
            self.response = Some(WireResponse::gateway_error(TRANSPORT_ERR_REQUEST_TOO_LARGE));
            return;
        }
        if !can_park_body {
            guard.record_busy(BusyReason::Body, now);
            self.response = Some(WireResponse::gateway_error(TRANSPORT_ERR_BUSY));
            return;
        }
        let reserved = gates.arrive(AskTest::Body { need }, exchange_id, guard, jobs, now, |shared, ip| {
            shared.try_acquire_body(ip, need)
        });
        taken.stops_body = false;
        match reserved {
            Ok(memory) => {
                self.release_raised_window();
                self.body_flow = BodyFlow::Uploading(Box::new(Upload {
                    destination,
                    body: Vec::new(),
                    body_len,
                    deadline: now + BODY_TIMEOUT,
                    guard: memory,
                }));
            }
            Err(ticket) => {
                taken.is_parked = true;
                self.body_flow = BodyFlow::PausedBody(Box::new(ParkedBody {
                    destination,
                    body: Vec::new(),
                    body_len,
                    ticket,
                }));
            }
        }
    }

    /// Grows the upload buffer as bytes arrive, so a header claiming `16 MiB` holds `0 B` until payload arrives.
    /// The buffer of an upload stays inside the reservation of its `MemoryGuard`, and the buffer of a parked body holds
    /// the stream window less the head at the most, reserved once, so it does not double past that window.
    fn append_upload(&mut self, part: &[u8], now: Instant) {
        if part.is_empty() {
            return;
        }
        match &mut self.body_flow {
            BodyFlow::Uploading(upload) => {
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
            BodyFlow::PausedBody(parked) => {
                if parked.body.capacity() == 0 {
                    let head_len = self.expected_len.unwrap_or(0) - parked.body_len;
                    let window = (MUX_INITIAL_REQ_STREAM_CREDIT as usize).saturating_sub(head_len);
                    parked.body.reserve_exact(window.min(parked.body_len));
                }
                parked.body.extend_from_slice(part);
            }
            _ => {}
        }
    }
}

pub(super) struct Taken {
    pub(super) stops_body: bool,
    pub(super) is_parked: bool,
    pub(super) has_lead: bool,
    pub(super) start: Option<ReadyRequest>,
}

pub(super) enum ReadyRequest {
    Static(StaticRequest),
    Router(Box<ReadyRouterRequest>),
    Upstream(Box<ReadyUpstreamRequest>),
}

pub(super) struct UpstreamCall {
    pub(super) op: CallOp,
    pub(super) upstream: usize,
    pub(super) head: Bytes,
    pub(super) is_early: bool,
}

pub(super) struct ReadyUpstreamRequest {
    pub(super) call: UpstreamCall,
    pub(super) body: Bytes,
    pub(super) guard: MemoryGuard,
}

pub(super) struct WireResponse {
    pub(super) head: Bytes,
    pub(super) body: Bytes,
    /// The exchange counts the body, through `heap_len` while it holds it and through each slice as it leaves. A
    /// catalog slice and a body that `track_whole_body` wrapped read `false`.
    pub(super) needs_count: bool,
    pub(super) is_fin: bool,
}

impl WireResponse {
    /// Wraps a counted body past one chunk in one owner on `tracked_send` before its first slice. Every slice shares
    /// the allocation of the whole body, so the whole length stays counted until the last slice drops.
    pub(super) fn track_whole_body(&mut self, tracked_send: &Arc<AtomicUsize>) {
        if self.needs_count && self.body.len() > RESPONSE_CHUNK_BYTES {
            self.body = track_bytes(mem::take(&mut self.body), Some(tracked_send), None);
            self.needs_count = false;
        }
    }

    /// Splits the next slice of at most `RESPONSE_CHUNK_BYTES` off the body. The slice counts on `tracked_send` while
    /// the exchange counts the body, and on `unacked` for a transport that holds it until an acknowledgement.
    pub(super) fn split_chunk(&mut self, tracked_send: &Arc<AtomicUsize>, unacked: Option<&Arc<AtomicUsize>>) -> Bytes {
        self.track_whole_body(tracked_send);
        let chunk = self.body.split_to(self.body.len().min(RESPONSE_CHUNK_BYTES));
        track_bytes(chunk, self.needs_count.then_some(tracked_send), unacked)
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

    /// A head with `FLIGHT1_HAS_ROUTE_PAYLOAD` in `flags` leaves the stream open for the reply of the route.
    fn flight1(status: u8, flags: u8, slug: &str, body: Bytes) -> Self {
        let header = Flight1ResponseHeader {
            status,
            flags,
            slug_len: slug.len() as u16,
            nak_len: body.len() as u32,
        };
        Self {
            head: [&header.to_le_bytes()[..], slug.as_bytes()].concat().into(),
            body,
            needs_count: false,
            is_fin: flags & FLIGHT1_HAS_ROUTE_PAYLOAD == 0,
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

/// A failure of the bytes of a request. A `Violation` closes the connection with `ERR_PROTOCOL`, and a request of
/// another wire version resets its stream with the code of `calculate_wire_version_reset` and leaves the connection open.
#[derive(Debug)]
pub(super) enum FeedError {
    Violation,
    WireVersion,
}

impl From<Violation> for FeedError {
    fn from(_: Violation) -> Self {
        Self::Violation
    }
}

pub(super) fn calculate_wire_version_reset() -> u32 {
    ERR_WIRE_VERSION_BASE + u32::from(server_wire_version())
}

pub(super) fn find_header_deadline<K>(exchanges: &ExchangeMap<K>) -> Option<Instant> {
    exchanges.values().filter_map(|exchange| exchange.header_deadline).min()
}

pub(super) fn find_body_deadline<K>(exchanges: &ExchangeMap<K>) -> Option<Instant> {
    exchanges.values().filter_map(Exchange::body_deadline).min()
}

pub(super) fn find_next_deadline<K>(exchanges: &ExchangeMap<K>) -> Option<Instant> {
    exchanges.values().filter_map(Exchange::next_deadline).min()
}

/// Answers `Timeout` to every exchange past the deadline of its gate. A parked body was answered with its recv half
/// open, so its caller stops its body.
pub(super) fn answer_gate_timeouts<K: Copy>(
    exchanges: &mut ExchangeMap<K>,
    shared: &SharedLimits,
    now: Instant,
) -> Vec<GateTimeout<K>> {
    let mut answered = Vec::new();
    for (&key, exchange) in exchanges.iter_mut() {
        if exchange.gate_deadline().is_some_and(|due| now >= due) {
            let stops_body = exchange.is_body_parked();
            exchange.answer_gate(TRANSPORT_ERR_TIMEOUT);
            answered.push(GateTimeout { key, stops_body });
        }
    }
    let bodies = answered.iter().filter(|timeout| timeout.stops_body).count();
    shared.record_gate_timeouts(answered.len() - bodies, bodies, now);
    answered
}

pub(super) struct GateTimeout<K> {
    pub(super) key: K,
    pub(super) stops_body: bool,
}

/// Whether the exchange of `key`, whose head is not parsed yet, can park its body. Two parked bodies take a quarter of
/// the window of a connection, so the streams in transit on it keep the rest.
pub(super) fn can_park_body<K: Eq + Hash>(exchanges: &ExchangeMap<K>, key: &K) -> bool {
    exchanges
        .get(key)
        .is_some_and(|exchange| exchange.expected_len.is_none())
        && exchanges.values().filter(|exchange| exchange.is_body_parked()).count() < PARKED_BODIES_PER_PEER
}

pub(super) fn find_send_deadline<K>(exchanges: &ExchangeMap<K>) -> Option<Instant> {
    exchanges.values().filter_map(|exchange| exchange.send_deadline).min()
}

pub(super) struct CountedBytes {
    pub(super) live: usize,
    pub(super) waiting: usize,
}

pub(super) fn calculate_counted_bytes<K>(exchanges: &ExchangeMap<K>) -> CountedBytes {
    let mut counted = CountedBytes { live: 0, waiting: 0 };
    for exchange in exchanges.values() {
        counted.live += exchange.heap_bytes();
        counted.waiting += exchange.waiting_bytes();
    }
    counted
}

/// One look of the pace judge at the exchanges of a peer. It yields the exchanges to reset one at a time, so the level
/// of the next one is read after the reset of the one before it.
#[rustfmt::skip]
pub(super) struct PaceJudge<K> {
    backlogs       : vec::IntoIter<Backlog<K>>,
    is_under_floor : bool,
    ip             : Option<Arc<IpCounters>>,
    now            : Instant,
    is_fresh       : bool,
}

impl<K: Copy + Eq + Hash> PaceJudge<K> {
    /// Reads the backlog of each exchange, with the bytes of it that `read_in_transport` finds in the transport of the
    /// peer. Returns `None` while no scope of the peer runs a clock, and clears the marks then, so a clock that starts
    /// later judges from its first look.
    pub(super) fn start(
        exchanges: &mut ExchangeMap<K>,
        shared: &SharedLimits,
        ip: Option<Arc<IpCounters>>,
        now: Instant,
        is_fresh: bool,
        read_in_transport: impl Fn(K, &Exchange) -> usize,
    ) -> Option<Self> {
        if !shared.has_scope_clock(ip.as_deref(), true) {
            for exchange in exchanges.values_mut() {
                exchange.pace_mark = None;
            }
            return None;
        }
        let backlogs: Vec<Backlog<K>> = exchanges
            .iter()
            .map(|(&key, exchange)| {
                let in_transport = read_in_transport(key, exchange);
                Backlog {
                    key,
                    pending: exchange.calculate_pending(in_transport),
                    held: exchange.calculate_held(in_transport),
                    in_transport,
                }
            })
            .collect();
        let held: usize = backlogs.iter().map(|backlog| backlog.held).sum();
        Some(Self {
            backlogs: backlogs.into_iter(),
            is_under_floor: held < RESPONSE_CHUNK_BYTES,
            ip,
            now,
            is_fresh,
        })
    }

    /// The next exchange that falls behind the pace of its scope, its reset counted, or `None` once every backlog of
    /// the look is judged.
    pub(super) fn find_next_reset(&mut self, exchanges: &mut ExchangeMap<K>, shared: &SharedLimits) -> Option<K> {
        let ip = self.ip.as_deref();
        for backlog in self.backlogs.by_ref() {
            let Some(exchange) = exchanges.get_mut(&backlog.key) else {
                continue;
            };
            let is_upload = exchange.is_uploading();
            if !shared.has_scope_clock(ip, is_upload) {
                exchange.pace_mark = None;
                continue;
            }
            let level = if self.is_under_floor {
                0
            } else {
                shared.calculate_pace_level(ip, is_upload)
            };
            if exchange.judge_backlog(&backlog, level, self.now, self.is_fresh) {
                shared.record_pace_reset(is_upload, self.now);
                return Some(backlog.key);
            }
        }
        None
    }
}

pub(super) fn remove_if_done<K: Eq + Hash>(exchanges: &mut ExchangeMap<K>, id: K) {
    if exchanges.get(&id).is_some_and(Exchange::is_done) {
        exchanges.remove(&id);
    }
}

/// The bytes an exchange has left for its client and the bytes it keeps counted at a look, read once, with the part
/// its transport holds.
struct Backlog<K> {
    key: K,
    pending: usize,
    held: usize,
    in_transport: usize,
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

    fn into_start(self, body: Bytes, guard: MemoryGuard) -> ReadyRequest {
        match self {
            Self::Router(head, route) => ReadyRequest::Router(Box::new(ReadyRouterRequest {
                head,
                route,
                body,
                guard,
            })),
            Self::Upstream(call) => ReadyRequest::Upstream(Box::new(ReadyUpstreamRequest { call, body, guard })),
        }
    }
}

enum Answer {
    Immediate(WireResponse),
    Static(StaticRequest),
    Call(Destination),
    /// The Flight-1 head with the image, and the backend of the `QUERY` of its route.
    ImageAndRoute(WireResponse, Destination),
}

struct ParsedRequest<'a> {
    head_len: usize,
    body_len: usize,
    op: Op<'a>,
}

/// A request of the gateway with the client address that its pairs name.
struct ParsedGatewayRequest<'a> {
    request: ParsedRequest<'a>,
    client_ip: IpAddr,
}

enum Op<'a> {
    OpenApp {
        path: &'a str,
        is_0rtt: bool,
        cached_sha256: [u8; 32],
    },
    ListApps,
    FetchSym {
        slug: &'a [u8],
    },
    Call(Call<'a>),
    InvalidMeta(Call<'a>),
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
            .first_chunk::<FLIGHT1_REQUEST_BYTES>()
            .map_or(FLIGHT1_REQUEST_BYTES, |head| {
                let header = Flight1RequestHeader::from_le_bytes(head);
                FLIGHT1_REQUEST_BYTES + usize::from(header.path_len)
            });
    }
    bytes.first_chunk::<REQUEST_BYTES>().map_or(REQUEST_BYTES, |head| {
        let header = RequestHeader::from_le_bytes(head);
        REQUEST_BYTES + usize::from(header.slug_len) + usize::from(header.path_len) + usize::from(header.meta_len)
    })
}

/// Parses a stream's opening request once its header, slug, route, and metadata have arrived.
fn parse_request(bytes: &[u8], is_early: bool, origin: Origin) -> Result<Option<ParsedRequest<'_>>, FeedError> {
    let Some(&wire_version) = bytes.first() else {
        return Ok(None);
    };
    if wire_version != server_wire_version() {
        return Err(FeedError::WireVersion);
    }
    let Some(&op) = bytes.get(1) else {
        return Ok(None);
    };
    if op == WIRE_OP_OPEN_APP {
        let Some(head) = bytes.first_chunk::<FLIGHT1_REQUEST_BYTES>() else {
            return Ok(None);
        };
        let header = Flight1RequestHeader::from_le_bytes(head);
        validate_early_flag(header.flags, is_early, origin)?;
        validate_flight1_request_header(&header).map_err(|_| Violation)?;
        let head_len = FLIGHT1_REQUEST_BYTES + usize::from(header.path_len);
        let Some(path) = bytes.get(FLIGHT1_REQUEST_BYTES..head_len) else {
            return Ok(None);
        };
        return Ok(Some(ParsedRequest {
            head_len,
            body_len: 0,
            op: Op::OpenApp {
                path: parse_path(path)?,
                is_0rtt: header.flags & REQ_FLAG_0RTT != 0,
                cached_sha256: header.cached_nak_sha256,
            },
        }));
    }
    let Some(head) = bytes.first_chunk::<REQUEST_BYTES>() else {
        return Ok(None);
    };
    let header = RequestHeader::from_le_bytes(head);
    validate_early_flag(header.flags, is_early, origin)?;
    validate_request_header(&header).map_err(|_| Violation)?;
    let slug_len = usize::from(header.slug_len);
    let path_len = usize::from(header.path_len);
    let head_len = REQUEST_BYTES + slug_len + path_len + usize::from(header.meta_len);
    let Some(head) = bytes.get(REQUEST_BYTES..head_len) else {
        return Ok(None);
    };
    let Some((slug, path_and_meta)) = head.split_at_checked(slug_len) else {
        return Ok(None);
    };
    let Some((path, meta)) = path_and_meta.split_at_checked(path_len) else {
        return Ok(None);
    };
    if !is_valid_slug(slug) {
        return Err(FeedError::Violation);
    }
    let op = match header.wire_op {
        WIRE_OP_LIST_APPS => Op::ListApps,
        WIRE_OP_FETCH_SYM => Op::FetchSym { slug },
        wire_op => {
            let slug_str = core::str::from_utf8(slug).map_err(|_| Violation)?;
            let path = parse_path(path)?;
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
                Op::InvalidMeta(call)
            } else {
                Op::Call(call)
            }
        }
    };
    Ok(Some(ParsedRequest {
        head_len,
        body_len: header.body_len as usize,
        op,
    }))
}

fn parse_gateway_request(bytes: &[u8]) -> Result<Option<ParsedGatewayRequest<'_>>, Violation> {
    let Some(head) = bytes.first_chunk::<REQUEST_BYTES>() else {
        return Ok(None);
    };
    let header = RequestHeader::from_le_bytes(head);
    validate_upstream_request_header(&header).map_err(|_| Violation)?;
    let path_len = usize::from(header.path_len);
    let head_len = REQUEST_BYTES + path_len + usize::from(header.meta_len);
    let Some(head) = bytes.get(REQUEST_BYTES..head_len) else {
        return Ok(None);
    };
    let Some((path, meta)) = head.split_at_checked(path_len) else {
        return Ok(None);
    };
    let path = parse_path(path)?;
    validate_meta_bytes(meta, MAX_UPSTREAM_META_PAIRS, false).map_err(|_| Violation)?;
    let pairs = parse_gateway_pairs(meta).ok_or(Violation)?;
    let client_meta = meta.get(..pairs.client_len).ok_or(Violation)?;
    let op = match header.wire_op {
        WIRE_OP_QUERY => CallOp::Query,
        WIRE_OP_ACTION => CallOp::Action,
        _ => CallOp::Stream,
    };
    // @SECURITY The gateway marks an early `QUERY` only, since a replayed `ACTION` or `STREAM` would repeat its effect
    if pairs.is_early && op != CallOp::Query {
        return Err(Violation);
    }
    Ok(Some(ParsedGatewayRequest {
        request: ParsedRequest {
            head_len,
            body_len: header.body_len as usize,
            op: Op::Call(Call {
                op,
                wire_op: header.wire_op,
                slug: "",
                path,
                meta: client_meta,
                content_type: header.content_type,
                body_len: header.body_len,
                is_0rtt: pairs.is_early,
            }),
        },
        client_ip: pairs.client_ip,
    }))
}

#[cfg(not(feature = "e2e-test"))]
const fn server_wire_version() -> u8 {
    NAK1_WIRE_VERSION
}

#[cfg(feature = "e2e-test")]
fn server_wire_version() -> u8 {
    crate::e2e::read_wire_version().unwrap_or(NAK1_WIRE_VERSION)
}

// @SECURITY On QUIC a stream opened while handshaking arrived in 0-RTT, so a header there without `REQ_FLAG_0RTT` is
// a `Violation` and the validators check the flag the client sent. A flagged stream after the handshake stays legal,
// since `quinn-proto 0.11.19` still decrypts 0-RTT packets after `Finished`. TCP does not carry early data.
fn validate_early_flag(flags: u16, is_early: bool, origin: Origin) -> Result<(), Violation> {
    let is_flagged = flags & REQ_FLAG_0RTT != 0;
    if (matches!(origin, Origin::Tcp(_)) && is_flagged) || (is_early && !is_flagged) {
        return Err(Violation);
    }
    Ok(())
}

// @SECURITY A path passes the route check of the client without a fragment, so `--static`, the catalog, the router
// and `--upstream` match one form of it and a backend does not resolve a `..` past the prefix it was matched on
fn parse_path(bytes: &[u8]) -> Result<&str, Violation> {
    let path = core::str::from_utf8(bytes).map_err(|_| Violation)?;
    let parts = split_route(path);
    if !path.starts_with('/') || parts.fragment.is_some() || parts.validate().is_err() {
        return Err(Violation);
    }
    Ok(path)
}

fn answer(op: &Op<'_>, backends: &Backends, peer_ip: IpAddr) -> Answer {
    let catalog = &backends.catalog;
    match op {
        Op::OpenApp {
            path,
            is_0rtt,
            cached_sha256,
        } => match catalog.classify_path(path) {
            Route::App(app) => {
                let destination = (app.prefetches_route)
                    .then(|| find_route_destination(path, &app.slug, *is_0rtt, backends, peer_ip))
                    .flatten();
                let flags = match destination {
                    Some(_) => FLIGHT1_HAS_ROUTE_PAYLOAD,
                    None => 0,
                };
                let lead = match *cached_sha256 == app.sha256 {
                    true => WireResponse::flight1(FLIGHT1_NAK_UP_TO_DATE, flags, &app.slug, Bytes::new()),
                    false => WireResponse::flight1(FLIGHT1_NAK_FOLLOWS, flags, &app.slug, app.image.clone()),
                };
                match destination {
                    Some(destination) => Answer::ImageAndRoute(lead, destination),
                    None => Answer::Immediate(lead),
                }
            }
            Route::Catalog => Answer::Immediate(WireResponse::flight1(
                FLIGHT1_CATALOG_FOLLOWS,
                0,
                "",
                catalog.body().clone(),
            )),
            Route::NotFound => Answer::Immediate(WireResponse::flight1(FLIGHT1_NOT_FOUND, 0, "", Bytes::new())),
        },
        Op::ListApps => Answer::Immediate(WireResponse::unary(CONTENT_BYTES, catalog.body().clone())),
        Op::FetchSym { slug } => match catalog.find_app(slug).and_then(|app| app.symbols.clone()) {
            Some(table) => Answer::Immediate(WireResponse::unary(CONTENT_UTF8, table)),
            None => Answer::Immediate(WireResponse::gateway_error(TRANSPORT_ERR_NOT_FOUND)),
        },
        // The index answers ahead of the backends, so a route or an upstream of the app does not stand in for it
        Op::Call(call) if call.op == CallOp::Query && is_asset_index_route(call.path) => {
            match catalog
                .find_app(call.slug.as_bytes())
                .and_then(|app| app.asset_index_bytes())
            {
                Some(index) => Answer::Immediate(WireResponse::unary(CONTENT_BYTES, index)),
                None => Answer::Immediate(WireResponse::gateway_error(TRANSPORT_ERR_NOT_FOUND)),
            }
        }
        Op::Call(call) => match find_destination(call, backends, peer_ip) {
            Some(destination) => Answer::Call(destination),
            // A `STREAM` of a file gets the bytes of its `QUERY`, read one chunk at a time as the client takes them
            None => match (catalog.find_app(call.slug.as_bytes()))
                .filter(|_| matches!(call.op, CallOp::Query | CallOp::Stream))
            {
                Some(app) => Answer::Static(StaticRequest {
                    slug: call.slug.into(),
                    route: call.path.into(),
                    files: app.files.clone(),
                }),
                None => Answer::Immediate(WireResponse::gateway_error(TRANSPORT_ERR_NOT_FOUND)),
            },
        },
        Op::InvalidMeta(_) => Answer::Immediate(WireResponse::gateway_error(TRANSPORT_ERR_INVALID_ARG)),
    }
}

fn build_request_record(
    log: &Arc<RequestLog>,
    request: &ParsedRequest<'_>,
    origin: Origin,
    peer_ip: IpAddr,
    is_early: bool,
    catalog: &Catalog,
    now: Instant,
) -> Box<RequestRecord> {
    let (name, slug, path) = match &request.op {
        Op::OpenApp { path, .. } => {
            let slug = match catalog.classify_path(path) {
                Route::App(app) => Some(app.slug.as_bytes()),
                Route::Catalog | Route::NotFound => None,
            };
            ("OPEN_APP", slug, *path)
        }
        Op::ListApps => ("LIST_APPS", None, "-"),
        Op::FetchSym { slug } => ("FETCH_SYM", Some(*slug), "-"),
        Op::Call(call) | Op::InvalidMeta(call) => (call.op.label(), Some(call.slug.as_bytes()), call.path),
    };
    let app = match slug {
        None => "-".into(),
        Some(b"") => "/".into(),
        Some(slug) => String::from_utf8_lossy(slug),
    };
    let prefix = format!(
        "request ip={} via={} early={} op={name} app={app}",
        peer_ip.to_canonical(),
        if matches!(origin, Origin::Quic(_)) {
            "quic"
        } else {
            "tcp"
        },
        if is_early { "yes" } else { "no" },
    );
    // @SECURITY Strip query parameters before logging because they can carry capability tokens or secrets
    let path = split_route(path).path;
    let body_received_at = (request.body_len == 0).then_some(now);
    let is_open_app = matches!(request.op, Op::OpenApp { .. });
    let record = RequestRecord::new(log.clone(), prefix, path, is_open_app, now, body_received_at);
    Box::new(record)
}

/// The backend of the `QUERY` that the first frame of the app of `slug` sends for its route, the path of the Flight-1
/// after `/<slug>` with its query, as the client gives it to the guest. A route that its slug serves from a file or
/// answers with `NotFound` does not get a reply behind the image.
// @SECURITY A Flight-1 that an attacker replays in 0-RTT runs the handler once per replay, which reads `is_0rtt` as the
// handler of a `QUERY` sent in 0-RTT does, under the same gates
fn find_route_destination(
    path: &str,
    slug: &str,
    is_0rtt: bool,
    backends: &Backends,
    peer_ip: IpAddr,
) -> Option<Destination> {
    let parts = split_route(path);
    let route = RouteParts {
        path: strip_slug(parts.path, slug)?,
        query: parts.query,
        fragment: None,
    }
    .to_string();
    let call = Call {
        op: CallOp::Query,
        wire_op: WIRE_OP_QUERY,
        slug,
        path: &route,
        meta: &[],
        content_type: CONTENT_BYTES,
        body_len: 0,
        is_0rtt,
    };
    find_destination(&call, backends, peer_ip)
}

/// The dynamic backend of a call, its upstream or else the route of the router that matches it. A `QUERY` or a `STREAM`
/// of a path that the asset index of the app lists has no backend, since the signed index fixes its bytes.
fn find_destination(call: &Call<'_>, backends: &Backends, peer_ip: IpAddr) -> Option<Destination> {
    // A slug has one dynamic backend, so its upstream answers before the routes and the files
    if let Some(upstream) = backends.upstreams.find(call.slug, call.path) {
        if is_indexed_read(call, backends) {
            return None;
        }
        let head = encode_request(&ForwardedHead {
            wire_op: call.wire_op,
            content_type: call.content_type,
            path: call.path,
            meta: call.meta,
            body_len: call.body_len,
            peer_ip,
            is_early: call.is_0rtt,
        });
        return Some(Destination::Upstream(UpstreamCall {
            op: call.op,
            upstream,
            head,
            is_early: call.is_0rtt,
        }));
    }
    let route = backends.router.find_route(call.op, call.slug, call.path)?;
    if is_indexed_read(call, backends) {
        return None;
    }
    Some(Destination::Router(build_request_head(call, peer_ip), route))
}

// Runs only for a call that a backend matched, so a read of a file of an app without a backend skips the lookup
fn is_indexed_read(call: &Call<'_>, backends: &Backends) -> bool {
    matches!(call.op, CallOp::Query | CallOp::Stream)
        && (backends.catalog.find_app(call.slug.as_bytes())).is_some_and(|app| app.files.is_indexed(call.path))
}

fn is_asset_index_route(path: &str) -> bool {
    split_route(path).path == ASSET_INDEX_ROUTE
}

fn build_request_head(call: &Call<'_>, peer_ip: IpAddr) -> RequestHead {
    RequestHead {
        slug: call.slug.into(),
        route: call.path.into(),
        meta: call.meta.into(),
        content_type: call.content_type,
        is_0rtt: call.is_0rtt,
        peer_ip,
    }
}

#[cfg(any(test, fuzzing))]
pub(super) mod fuzz;
