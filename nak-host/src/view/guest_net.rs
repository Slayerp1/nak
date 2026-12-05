use std::collections::VecDeque;
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use bytes::Bytes;

use super::NEXT_TICKET;
use crate::console::ConsoleLog;
use crate::input_region::Completion;
use crate::layout::SqeEntry;
use crate::net::{CallRequest, CallResult, MAX_UTF8_LEN, NetClient, RemoteAddress, find_whole_len};
use crate::pins::PinExpectation;
use nak_abi::queue::{
    CQE_MORE, CQE_OUTCOME_CANCELLED, CQE_OUTCOME_TRANSPORT_ERROR, CQE_UTF8, Cqe, MAX_IN_FLIGHT_OPS,
    MAX_OPEN_STREAMS, MAX_TIMEOUT_MS, MAX_WAITING_CQES, OP_ACTION, OP_CANCEL, OP_QUERY,
    OP_STREAM_OPEN, OP_STREAM_READ, SQE_DROP_ERROR_BODY, Sqe,
};
use nak_abi::rotation::PublisherIdentity;
use nak_abi::route::split_route;
use nak_abi::wire::{
    CONTENT_UTF8, MAX_HELD_SEND_BYTES, MAX_RESPONSE_LEN, MAX_SQE_META_PAIRS, MAX_SQE_RECV_LEN,
    MAX_STREAM_CHUNK_LEN, TRANSPORT_ERR_BUSY, TRANSPORT_ERR_INVALID_ARG,
    TRANSPORT_ERR_NO_NETWORK_ORIGIN, TRANSPORT_ERR_OVERSIZED, TRANSPORT_ERR_PROTOCOL_ERROR,
    TRANSPORT_ERR_TIMEOUT, TRANSPORT_ERR_TOO_MANY_OPS, WIRE_OP_ACTION, WIRE_OP_QUERY,
    WIRE_OP_STREAM, validate_meta_bytes,
};

const MAX_HELD_BYTES: u64 = 48 * 1024 * 1024;
const DEFAULT_CALL_TIMEOUT_MS: u32 = 15_000;
const LOGGED_REQUESTS: usize = 64;
const PICTURE_TIMEOUT: Duration = Duration::from_secs(30);
/// The op of a DevTools row of a picture the Host fetched by its path, outside the `OP_*` values of the ABI.
pub const PICTURE_ROW_OP: u16 = u16::MAX;
static NEXT_INSTANCE: AtomicU64 = AtomicU64::new(1);

/// Origin endpoint, verified guest genesis key, app slug, and `NetClient` handle for a remote guest's calls.
#[derive(Clone)]
pub struct CallOrigin {
    pub net: NetClient,
    pub remote: RemoteAddress,
    pub pin: Option<PinExpectation>,
    pub slug: String,
}

/// Main-thread request table, open streams, byte-budget FIFO, and unread `Cqe` queue for one `Guest` instance. Created
/// alongside its `Guest`, it cancels any dispatched requests via `DropInstance` when dropped.
// @INVARIANT `calculate_held_send` sums `path + meta + body` over open calls and open streams, and `calculate_held_recv`
// sums the `recv_len` of started unary calls, the bodies of unary completions and `in_flight_writeback`. The bytes of a
// stream stay out of `held_recv`, so `held_send + held_recv` bounds the unary Host memory of this instance
#[rustfmt::skip]
pub struct GuestNet {
    instance            : u64,
    origin              : Option<CallOrigin>,
    ops                 : Vec<OpenOp>,
    /// Streams past an `OK` head, at most `MAX_OPEN_STREAMS` together with the opens in `ops`.
    streams             : Vec<OpenStream>,
    completions         : VecDeque<Completion>,
    /// Unary body bytes that `drain_completions` handed to the render job out, held until `return_written`.
    in_flight_writeback : u64,
    last_handle         : u32,
    has_sent_request    : bool,
    has_told_oversized  : bool,
}

impl GuestNet {
    pub fn new(origin: Option<CallOrigin>) -> Self {
        Self {
            instance: NEXT_INSTANCE.fetch_add(1, Ordering::Relaxed),
            origin,
            ops: Vec::new(),
            streams: Vec::new(),
            completions: VecDeque::new(),
            in_flight_writeback: 0,
            last_handle: 0,
            has_sent_request: false,
            has_told_oversized: false,
        }
    }

    pub fn completions(&self) -> &VecDeque<Completion> {
        &self.completions
    }

    /// Hands the first `count` completions to `take` for the frame of a render job, and holds the unary bytes among them
    /// in `held_recv` until the job returns them through `return_written`.
    pub fn drain_completions(&mut self, count: usize, mut take: impl FnMut(Completion)) {
        for completion in self.completions.drain(..count) {
            if !completion.from_stream {
                self.in_flight_writeback += completion.body.len() as u64;
            }
            take(completion);
        }
    }

    pub fn has_completions(&self) -> bool {
        !self.completions.is_empty()
    }

    pub(crate) fn has_open_calls(&self) -> bool {
        !self.ops.is_empty()
    }

    /// Gives the calls of this guest the key position that the store moved to or took, when it is of the publisher of
    /// the guest.
    pub(crate) fn move_position(&mut self, position: PublisherIdentity) {
        let Some(origin) = &mut self.origin else {
            return;
        };
        let Some(PinExpectation { host, .. }) = origin.pin else {
            return;
        };
        if host.is_some_and(|host| host.genesis == position.genesis) {
            origin.pin = PinExpectation::new(host, Some(position));
        }
    }

    pub(crate) fn has_origin(&self) -> bool {
        self.origin.is_some()
    }

    /// The fetch stays outside the requests of the guest and their budgets.
    pub(crate) fn send_picture_fetch(&mut self, path: &str, now: Instant) -> Option<u64> {
        let origin = self.origin.as_ref()?;
        let ticket = NEXT_TICKET.fetch_add(1, Ordering::Relaxed);
        let request = CallRequest {
            wire_op: WIRE_OP_QUERY,
            flags: SQE_DROP_ERROR_BODY,
            instance: self.instance,
            slug: origin.slug.clone(),
            path: Bytes::copy_from_slice(cut_fragment(path).as_bytes()),
            meta: Vec::new(),
            body: Bytes::new(),
            content_type: 0,
            recv_len: MAX_RESPONSE_LEN,
            timeout: PICTURE_TIMEOUT,
            deadline: now + PICTURE_TIMEOUT,
        };
        (origin.net).fetch_picture(&origin.remote, origin.pin, request, ticket);
        self.has_sent_request = true;
        Some(ticket)
    }

    pub(crate) fn cancel_picture_fetch(&self, ticket: u64) {
        self.cancel_ticket(ticket);
    }

    pub fn holds_ticket(&self, ticket: u64) -> bool {
        self.ops.iter().any(|op| op.ticket == ticket)
            || self.streams.iter().any(|stream| stream.ticket == ticket)
    }

    /// Validates and queues a network submission or executes `OP_CANCEL` for this instance. Accepted unary calls enter
    /// the waiting FIFO for `start_waiting`, an open goes to the network thread at once, and a read asks its stream for
    /// one chunk.
    // @INVARIANT Reject duplicate open `user_data` tokens before checking `MAX_WAITING_CQES` so every accepted request maps
    // to a unique completion and a guest that stops draining completions cannot grow Host memory past `MAX_WAITING_CQES`
    pub fn submit(
        &mut self,
        entry: SqeEntry<'_>,
        log: &mut RequestLog,
        now: Instant,
    ) -> Result<(), RequestError> {
        let sqe = entry.sqe;
        if sqe.op == OP_CANCEL {
            if sqe.user_data != 0 {
                self.cancel(sqe.user_data, log);
            } else {
                self.close_stream(sqe.handle, log);
            }
            return Ok(());
        }
        if self.is_open(sqe.user_data) {
            return Err(RequestError::DuplicateUserData(sqe.user_data));
        }
        if self.completions.len() >= MAX_WAITING_CQES {
            return Err(RequestError::TooManyCompletions);
        }
        if self.overlaps_recv(sqe.recv_ptr, sqe.recv_len) {
            return Err(RequestError::OverlappingRecv {
                recv_ptr: sqe.recv_ptr,
                recv_len: sqe.recv_len,
            });
        }
        if sqe.op == OP_STREAM_READ {
            return self.read_stream(&sqe, log);
        }
        let is_request = matches!(sqe.op, OP_QUERY | OP_ACTION | OP_STREAM_OPEN);
        let refusal = if is_request {
            self.check_request(&entry)
        } else {
            Some(TRANSPORT_ERR_NO_NETWORK_ORIGIN)
        };
        let path = String::from_utf8_lossy(entry.path);
        if let Some(code) = refusal {
            let request_id = if is_request {
                log.push(sqe.op, &path)
            } else {
                0
            };
            let answer = Answer {
                user_data: sqe.user_data,
                op: sqe.op,
                recv_ptr: sqe.recv_ptr,
                request_id,
                handle: 0,
                stream_handle: 0,
            };
            self.push_completion(answer, CallResult::fail(code), log);
            return Ok(());
        }
        let Some(origin) = &self.origin else {
            unreachable!("a call without an origin was answered above");
        };
        let ticket = NEXT_TICKET.fetch_add(1, Ordering::Relaxed);
        let held_send = calculate_send_bytes(&entry);
        let wire_path = Bytes::copy_from_slice(cut_fragment(&path).as_bytes());
        let timeout_ms = match sqe.timeout_ms {
            0 => DEFAULT_CALL_TIMEOUT_MS,
            timeout_ms => timeout_ms.min(MAX_TIMEOUT_MS),
        };
        let request = CallRequest {
            wire_op: match sqe.op {
                OP_QUERY => WIRE_OP_QUERY,
                OP_ACTION => WIRE_OP_ACTION,
                _ => WIRE_OP_STREAM,
            },
            flags: sqe.flags,
            instance: self.instance,
            slug: origin.slug.clone(),
            path: wire_path.clone(),
            meta: entry.meta.to_vec(),
            body: Bytes::from(std::mem::take(entry.body)),
            content_type: sqe.content_type,
            recv_len: sqe.recv_len,
            timeout: Duration::from_millis(u64::from(timeout_ms)),
            deadline: now + Duration::from_millis(u64::from(timeout_ms)),
        };
        let waiting = if sqe.op == OP_STREAM_OPEN {
            (origin.net).call(&origin.remote, origin.pin, request, ticket);
            self.has_sent_request = true;
            None
        } else {
            Some(Box::new(request))
        };
        let request_id = log.push(sqe.op, &path);
        self.ops.push(OpenOp {
            user_data: sqe.user_data,
            ticket,
            op: sqe.op,
            recv_ptr: sqe.recv_ptr,
            recv_len: sqe.recv_len,
            held_send,
            request_id,
            path: wire_path,
            waiting,
        });
        Ok(())
    }

    /// Dispatches waiting calls from the head of the FIFO while `held_send + held_recv + recv_len` fits `MAX_HELD_BYTES`.
    pub fn start_waiting(&mut self) {
        let Some(origin) = &self.origin else {
            return;
        };
        let Some(first) = self.ops.iter().position(|op| op.waiting.is_some()) else {
            return;
        };
        let mut held = self.calculate_held_send() + self.calculate_held_recv();
        for op in &mut self.ops[first..] {
            if op.waiting.is_none() {
                continue;
            }
            let recv_len = u64::from(op.recv_len);
            if held + recv_len > MAX_HELD_BYTES {
                return;
            }
            let request = op.waiting.take().expect("checked above");
            held += recv_len;
            self.has_sent_request = true;
            (origin.net).call(&origin.remote, origin.pin, *request, op.ticket);
        }
    }

    /// Completes FIFO calls past their deadline with `Timeout`, dispatches newly unblocked calls, and returns `true` when
    /// at least one call expired.
    pub fn expire_waiting(&mut self, now: Instant, log: &mut RequestLog) -> bool {
        let mut has_expired = false;
        let mut at = 0;
        while at < self.ops.len() {
            let op = &self.ops[at];
            if !(op.waiting.as_ref()).is_some_and(|request| request.deadline <= now) {
                at += 1;
                continue;
            }
            let op = self.ops.remove(at);
            self.push_completion(op.answer(), CallResult::fail(TRANSPORT_ERR_TIMEOUT), log);
            has_expired = true;
        }
        if has_expired {
            self.start_waiting();
        }
        has_expired
    }

    /// Earliest submission deadline among calls waiting in the FIFO.
    pub fn find_waiting_deadline(&self) -> Option<Instant> {
        (self.ops.iter())
            .filter_map(|op| op.waiting.as_ref().map(|request| request.deadline))
            .min()
    }

    /// Queues the completion for `ticket` and returns `true` if its call or stream was still open (dropping late results
    /// for cancelled ones). A stream receives one result for its head and one per chunk, buffering results that arrive
    /// while paused until the next `OP_STREAM_READ`.
    pub fn complete(
        &mut self,
        ticket: u64,
        result: CallResult,
        log: &mut RequestLog,
        console: &mut ConsoleLog,
    ) -> bool {
        if let Some(at) = self
            .streams
            .iter()
            .position(|stream| stream.ticket == ticket)
        {
            self.streams[at].waiting.push_back(result);
            if self.streams[at].read.is_some() {
                self.complete_read(at, log);
            }
        } else if let Some(at) = self.ops.iter().position(|op| op.ticket == ticket) {
            let op = self.ops.remove(at);
            if op.op == OP_STREAM_OPEN {
                self.complete_open(op, result, log);
            } else {
                self.complete_call(op, result, log, console);
            }
        } else {
            return false;
        }
        self.start_waiting();
        true
    }

    /// Ends the heap writeback of the render job that returned, whose bytes leave `held_recv`. Unblocked FIFO calls start
    /// once frame adoption ends.
    pub fn return_written(&mut self) {
        self.in_flight_writeback = 0;
    }

    fn complete_call(
        &mut self,
        op: OpenOp,
        result: CallResult,
        log: &mut RequestLog,
        console: &mut ConsoleLog,
    ) {
        let mut result = result;
        if result.body.len() > op.recv_len as usize {
            result = CallResult::fail(TRANSPORT_ERR_PROTOCOL_ERROR);
        }
        let hint = result.body_len_hint;
        let is_oversized =
            result.outcome == CQE_OUTCOME_TRANSPORT_ERROR && result.code == TRANSPORT_ERR_OVERSIZED;
        let fits_hint = hint > op.recv_len && hint <= MAX_SQE_RECV_LEN;
        if op.op == OP_QUERY && is_oversized && fits_hint && !self.has_told_oversized {
            self.has_told_oversized = true;
            let path = String::from_utf8_lossy(&op.path);
            console.push_host(&format!(
                "response from {path} was {hint} bytes (buffer held {} bytes), call Query::reserve({hint}) to avoid the extra round trip",
                op.recv_len
            ));
        }
        self.push_completion(op.answer(), result, log);
    }

    fn complete_open(&mut self, op: OpenOp, result: CallResult, log: &mut RequestLog) {
        let mut result = result;
        let mut is_more = result.flags & CQE_MORE != 0;
        let max_len = op.recv_len.min(MAX_STREAM_CHUNK_LEN);
        if result.body.len() > max_len as usize {
            if is_more {
                self.cancel_ticket(op.ticket);
            }
            result = CallResult::fail(TRANSPORT_ERR_PROTOCOL_ERROR);
            is_more = false;
        }
        let mut answer = op.answer();
        if is_more {
            answer.handle = self.create_handle();
            self.streams.push(OpenStream {
                handle: answer.handle,
                ticket: op.ticket,
                held_send: op.held_send,
                request_id: op.request_id,
                read: None,
                waiting: VecDeque::new(),
            });
        }
        self.push_completion(answer, result, log);
    }

    fn complete_read(&mut self, at: usize, log: &mut RequestLog) {
        let stream = &mut self.streams[at];
        let read = stream.read.take().expect("a read is out");
        let result = take_waiting(&mut stream.waiting, read.recv_len);
        let is_more = result.flags & CQE_MORE != 0;
        let answer = Answer {
            user_data: read.user_data,
            op: OP_STREAM_READ,
            recv_ptr: read.recv_ptr,
            request_id: stream.request_id,
            handle: if is_more { stream.handle } else { 0 },
            stream_handle: stream.handle,
        };
        self.push_completion(answer, result, log);
        if !is_more {
            self.streams.remove(at);
        }
    }

    fn read_stream(&mut self, sqe: &Sqe, log: &mut RequestLog) -> Result<(), RequestError> {
        let mut answer = Answer {
            user_data: sqe.user_data,
            op: OP_STREAM_READ,
            recv_ptr: sqe.recv_ptr,
            request_id: 0,
            handle: 0,
            stream_handle: 0,
        };
        let Some(at) = self
            .streams
            .iter()
            .position(|stream| stream.handle == sqe.handle)
        else {
            self.push_completion(answer, CallResult::fail(TRANSPORT_ERR_INVALID_ARG), log);
            return Ok(());
        };
        let has_waiting_chunk = (self.completions.iter()).any(|completion| {
            let cqe = &completion.cqe;
            completion.from_stream
                && cqe.handle == sqe.handle
                && cqe.outcome != CQE_OUTCOME_CANCELLED
        });
        if self.streams[at].read.is_some() || has_waiting_chunk {
            return Err(RequestError::SecondRead(sqe.handle));
        }
        if self.count_in_flight() >= MAX_IN_FLIGHT_OPS {
            answer.handle = sqe.handle;
            let refused = CallResult {
                flags: CQE_MORE,
                ..CallResult::fail(TRANSPORT_ERR_TOO_MANY_OPS)
            };
            self.push_completion(answer, refused, log);
            return Ok(());
        }
        let stream = &mut self.streams[at];
        stream.read = Some(StreamRead {
            user_data: sqe.user_data,
            recv_ptr: sqe.recv_ptr,
            recv_len: sqe.recv_len,
        });
        if !stream.waiting.is_empty() {
            self.complete_read(at, log);
        } else if let Some(origin) = &self.origin {
            let max_len = sqe.recv_len.min(MAX_STREAM_CHUNK_LEN);
            origin.net.read_stream(stream.ticket, max_len);
        }
        Ok(())
    }

    // Cancelling any undelivered request produces a single `Cancelled` completion regardless of network timing and frees
    // both `user_data` and the `recv` interval immediately for later submissions in the same frame
    fn cancel(&mut self, user_data: u64, log: &mut RequestLog) {
        if let Some(at) = self.ops.iter().position(|op| op.user_data == user_data) {
            let op = self.ops.remove(at);
            if op.waiting.is_none() {
                self.cancel_ticket(op.ticket);
            }
            self.push_completion(op.answer(), build_cancelled(0), log);
            return;
        }
        let reading = (self.streams.iter_mut()).find(|stream| {
            stream
                .read
                .as_ref()
                .is_some_and(|read| read.user_data == user_data)
        });
        if let Some(stream) = reading {
            let read = stream.read.take().expect("found by its read");
            let answer = Answer {
                user_data,
                op: OP_STREAM_READ,
                recv_ptr: read.recv_ptr,
                request_id: 0,
                handle: stream.handle,
                stream_handle: 0,
            };
            let ticket = stream.ticket;
            if let Some(origin) = &self.origin {
                origin.net.read_stream(ticket, 0);
            }
            self.push_completion(answer, build_cancelled(CQE_MORE), log);
            return;
        }
        let waiting = (self.completions.iter_mut()).find(|completion| {
            completion.cqe.user_data == user_data && completion.cqe.outcome != CQE_OUTCOME_CANCELLED
        });
        let Some(completion) = waiting else {
            return;
        };
        let cqe = completion.cqe;
        // @INVARIANT A result of a stream that waits for the guest goes back to the front of its stream for the next read,
        // as a result that arrives after the cancel waits there, so the guest sees one order whatever the timing
        if completion.stream_handle != 0 {
            let handle = completion.stream_handle;
            let restored = CallResult {
                outcome: cqe.outcome,
                code: cqe.code,
                content_type: cqe.content_type,
                body_len_hint: cqe.body_len_hint,
                flags: cqe.flags,
                body: std::mem::take(&mut completion.body),
                ..CallResult::default()
            };
            completion.cqe = Cqe {
                handle,
                ..build_cqe(user_data, OP_STREAM_READ, &build_cancelled(CQE_MORE))
            };
            completion.stream_handle = 0;
            let request_id = completion.request_id;
            log.drop_bytes(request_id, cqe.bytes_written);
            match self
                .streams
                .iter_mut()
                .find(|stream| stream.handle == handle)
            {
                Some(stream) => stream.waiting.push_front(restored),
                None => self.streams.push(OpenStream {
                    handle,
                    ticket: 0,
                    held_send: 0,
                    request_id,
                    read: None,
                    waiting: VecDeque::from([restored]),
                }),
            }
            return;
        }
        let opens_stream = cqe.op == OP_STREAM_OPEN && cqe.handle != 0;
        let keeps_stream = cqe.op == OP_STREAM_READ && cqe.handle != 0;
        let flags = if keeps_stream { CQE_MORE } else { 0 };
        completion.cqe = Cqe {
            handle: if keeps_stream { cqe.handle } else { 0 },
            ..build_cqe(cqe.user_data, cqe.op, &build_cancelled(flags))
        };
        completion.body = Vec::new();
        if cqe.op != OP_QUERY && cqe.op != OP_ACTION {
            log.drop_bytes(completion.request_id, cqe.bytes_written);
        }
        if !keeps_stream && cqe.op != OP_STREAM_READ {
            log.update(completion.request_id, &completion.cqe);
        }
        if opens_stream {
            self.close_stream(cqe.handle, log);
        }
    }

    fn close_stream(&mut self, handle: u32, log: &mut RequestLog) {
        let Some(at) = self
            .streams
            .iter()
            .position(|stream| stream.handle == handle)
        else {
            return;
        };
        let stream = self.streams.remove(at);
        self.cancel_ticket(stream.ticket);
        let cancelled = build_cancelled(0);
        for completion in &mut self.completions {
            if completion.from_stream && completion.cqe.handle == handle {
                log.drop_bytes(stream.request_id, completion.cqe.bytes_written);
                completion.cqe = build_cqe(completion.cqe.user_data, completion.cqe.op, &cancelled);
                completion.body = Vec::new();
            }
        }
        match stream.read {
            Some(read) => {
                let answer = Answer {
                    user_data: read.user_data,
                    op: OP_STREAM_READ,
                    recv_ptr: read.recv_ptr,
                    request_id: stream.request_id,
                    handle: 0,
                    stream_handle: 0,
                };
                self.push_completion(answer, cancelled, log);
            }
            None => log.update(stream.request_id, &build_cqe(0, OP_STREAM_OPEN, &cancelled)),
        }
    }

    fn push_completion(&mut self, answer: Answer, result: CallResult, log: &mut RequestLog) {
        let cqe = Cqe {
            handle: answer.handle,
            ..build_cqe(answer.user_data, answer.op, &result)
        };
        log.update(answer.request_id, &cqe);
        self.completions.push_back(Completion {
            cqe,
            recv_ptr: answer.recv_ptr,
            request_id: answer.request_id,
            body: result.body,
            from_stream: matches!(answer.op, OP_STREAM_OPEN | OP_STREAM_READ),
            stream_handle: answer.stream_handle,
        });
    }

    // A stream put back by a cancelled read after its last result carries ticket 0, which the network thread does not hold
    fn cancel_ticket(&self, ticket: u64) {
        if ticket != 0
            && let Some(origin) = &self.origin
        {
            origin.net.cancel(ticket);
        }
    }

    fn create_handle(&mut self) -> u32 {
        loop {
            self.last_handle = self.last_handle.wrapping_add(1).max(1);
            let handle = self.last_handle;
            if self.streams.iter().all(|stream| stream.handle != handle) {
                return handle;
            }
        }
    }

    // Stage-table checks that complete immediately with a transport error (`InvalidArg` before `NoNetworkOrigin`).
    // Validates the full path including `#fragment` before stripping the fragment for the wire
    fn check_request(&self, entry: &SqeEntry<'_>) -> Option<u32> {
        let is_valid_path = str::from_utf8(entry.path).is_ok_and(is_valid_request_path);
        if !is_valid_path || validate_meta_bytes(entry.meta, MAX_SQE_META_PAIRS, true).is_err() {
            return Some(TRANSPORT_ERR_INVALID_ARG);
        }
        if self.origin.is_none() {
            return Some(TRANSPORT_ERR_NO_NETWORK_ORIGIN);
        }
        let opens_past_limit =
            entry.sqe.op == OP_STREAM_OPEN && self.count_open_streams() >= MAX_OPEN_STREAMS;
        if self.count_in_flight() >= MAX_IN_FLIGHT_OPS || opens_past_limit {
            return Some(TRANSPORT_ERR_TOO_MANY_OPS);
        }
        let send_bytes = calculate_send_bytes(entry);
        let held_send = self.calculate_held_send();
        let opens_past_held = entry.sqe.op == OP_STREAM_OPEN
            && held_send + self.calculate_held_recv() + send_bytes > MAX_HELD_BYTES;
        if held_send + send_bytes > u64::from(MAX_HELD_SEND_BYTES) || opens_past_held {
            return Some(TRANSPORT_ERR_BUSY);
        }
        None
    }

    fn calculate_held_send(&self) -> u64 {
        let calls: u64 = self.ops.iter().map(|op| op.held_send).sum();
        let streams: u64 = self.streams.iter().map(|stream| stream.held_send).sum();
        calls + streams
    }

    fn calculate_held_recv(&self) -> u64 {
        let started: u64 = (self.ops.iter())
            .filter(|op| op.op != OP_STREAM_OPEN && op.waiting.is_none())
            .map(|op| u64::from(op.recv_len))
            .sum();
        let waiting: u64 = (self.completions.iter())
            .filter(|completion| !completion.from_stream)
            .map(|completion| completion.body.len() as u64)
            .sum();
        started + waiting + self.in_flight_writeback
    }

    fn count_in_flight(&self) -> usize {
        self.ops.len()
            + self
                .streams
                .iter()
                .filter(|stream| stream.read.is_some())
                .count()
    }

    fn count_open_streams(&self) -> usize {
        self.streams.len() + self.ops.iter().filter(|op| op.op == OP_STREAM_OPEN).count()
    }

    fn is_open(&self, user_data: u64) -> bool {
        self.ops.iter().any(|op| op.user_data == user_data)
            || (self.streams.iter()).any(|stream| {
                stream
                    .read
                    .as_ref()
                    .is_some_and(|read| read.user_data == user_data)
            })
            || (self.completions.iter()).any(|completion| {
                completion.cqe.user_data == user_data
                    && completion.cqe.outcome != CQE_OUTCOME_CANCELLED
            })
    }

    // Check half-open `u64` intervals across open calls, active stream reads, and queued completions still holding
    // unwritten body bytes
    fn overlaps_recv(&self, recv_ptr: u32, recv_len: u32) -> bool {
        if recv_len == 0 {
            return false;
        }
        let start = u64::from(recv_ptr);
        let end = start + u64::from(recv_len);
        let overlaps = |other_ptr: u32, other_len: u64| {
            let other = u64::from(other_ptr);
            other_len > 0 && start < other + other_len && other < end
        };
        self.ops
            .iter()
            .any(|op| overlaps(op.recv_ptr, u64::from(op.recv_len)))
            || (self
                .streams
                .iter()
                .filter_map(|stream| stream.read.as_ref()))
            .any(|read| overlaps(read.recv_ptr, u64::from(read.recv_len)))
            || (self.completions.iter())
                .any(|completion| overlaps(completion.recv_ptr, completion.body.len() as u64))
    }
}

/// Whether `path` is the path of a request, which starts with `/` and passes the checks of a route with its `#fragment`.
/// A scheme, `//host` and the segments `.`, `..` and `%2e` fail.
pub(crate) fn is_valid_request_path(path: &str) -> bool {
    path.starts_with('/') && split_route(path).check().is_ok()
}

pub(crate) fn cut_fragment(path: &str) -> &str {
    path.split_once('#').map_or(path, |(path, _)| path)
}

impl Drop for GuestNet {
    fn drop(&mut self) {
        if self.has_sent_request
            && let Some(origin) = &self.origin
        {
            origin.net.drop_instance(self.instance);
        }
    }
}

/// Bounded ring of recent calls and streams displayed in the DevTools Network tab.
#[derive(Default)]
pub struct RequestLog {
    rows: VecDeque<RequestRow>,
    older_count: usize,
    last_id: u64,
}

impl RequestLog {
    pub fn rows(&self) -> &VecDeque<RequestRow> {
        &self.rows
    }

    /// Number of older calls evicted from the ring.
    pub fn older_count(&self) -> usize {
        self.older_count
    }

    /// Marks all unfinished rows as cancelled when the guest instance stops.
    pub fn cancel_open_rows(&mut self) {
        for row in self.rows.iter_mut().filter(|row| row.elapsed.is_none()) {
            row.outcome = CQE_OUTCOME_CANCELLED;
            row.is_streaming = false;
            row.elapsed = Some(row.started.elapsed());
        }
    }

    /// Logs a picture fetched by path that ends broken, with the outcome and the code of its fetch, or with
    /// `CQE_OUTCOME_OK` and the bytes of a file the Host cannot read.
    pub(crate) fn push_picture_failure(&mut self, path: &str, outcome: u8, code: u32, bytes: u64) {
        let id = self.push(PICTURE_ROW_OP, path);
        if let Some(row) = self.rows.back_mut().filter(|row| row.id == id) {
            row.outcome = outcome;
            row.code = code;
            row.bytes = bytes;
            row.elapsed = Some(row.started.elapsed());
        }
    }

    fn push(&mut self, op: u16, path: &str) -> u64 {
        if self.rows.len() == LOGGED_REQUESTS {
            self.rows.pop_front();
            self.older_count += 1;
        }
        self.last_id += 1;
        self.rows.push_back(RequestRow {
            id: self.last_id,
            op,
            path: path.to_owned(),
            started: Instant::now(),
            outcome: 0,
            code: 0,
            bytes: 0,
            is_streaming: false,
            elapsed: None,
        });
        self.last_id
    }

    fn drop_bytes(&mut self, id: u64, bytes: u32) {
        if let Some(row) = self.rows.iter_mut().rev().find(|row| row.id == id) {
            row.bytes = row.bytes.saturating_sub(u64::from(bytes));
        }
    }

    fn update(&mut self, id: u64, completion: &Cqe) {
        let Some(row) = self.rows.iter_mut().rev().find(|row| row.id == id) else {
            return;
        };
        let bytes = u64::from(completion.bytes_written);
        row.outcome = completion.outcome;
        row.code = completion.code;
        if row.op == OP_STREAM_OPEN {
            row.bytes += bytes;
        } else {
            row.bytes = bytes;
        }
        row.is_streaming = completion.flags & CQE_MORE != 0;
        if !row.is_streaming {
            row.elapsed = Some(row.started.elapsed());
        }
    }
}

#[rustfmt::skip]
pub struct RequestRow {
    /// Monotonic log sequence number within this guest instance, starting at `1`.
    pub id           : u64,
    pub op           : u16,
    pub path         : String,
    pub started      : Instant,
    pub outcome      : u8,
    pub code         : u32,
    /// Bytes of the answer, or of all chunks of a stream.
    pub bytes        : u64,
    /// Whether the row is a stream between its `OK` head and its end.
    pub is_streaming : bool,
    /// Elapsed time from submission to completion, or `None` while in flight.
    pub elapsed      : Option<Duration>,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum RequestError {
    DuplicateUserData(u64),
    TooManyCompletions,
    OverlappingRecv { recv_ptr: u32, recv_len: u32 },
    SecondRead(u32),
}

impl fmt::Display for RequestError {
    #[cold]
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::DuplicateUserData(user_data) => write!(
                f,
                "the guest submitted user_data {user_data:#x} while a request with that user_data is still open"
            ),
            Self::TooManyCompletions => write!(
                f,
                "the guest submitted a request with {MAX_WAITING_CQES} unread completions already queued"
            ),
            Self::OverlappingRecv { recv_ptr, recv_len } => write!(
                f,
                "the guest submitted a recv buffer of {recv_len} bytes at {recv_ptr:#x} that overlaps the buffer of an open request"
            ),
            Self::SecondRead(handle) => write!(
                f,
                "the guest submitted a second read on stream {handle} while an earlier read is still open"
            ),
        }
    }
}

#[rustfmt::skip]
struct OpenOp {
    user_data  : u64,
    ticket     : u64,
    op         : u16,
    recv_ptr   : u32,
    recv_len   : u32,
    held_send  : u64,
    request_id : u64,
    /// Path of the request, which names it in the Console after its row left the `RequestLog`.
    path       : Bytes,
    /// Queued request payload while waiting in the byte-budget FIFO (`None` once dispatched to the network thread).
    waiting    : Option<Box<CallRequest>>,
}

impl OpenOp {
    fn answer(&self) -> Answer {
        Answer {
            user_data: self.user_data,
            op: self.op,
            recv_ptr: self.recv_ptr,
            request_id: self.request_id,
            handle: 0,
            stream_handle: 0,
        }
    }
}

/// Active stream past its `OK` head, retained until the stream ends or closes.
#[rustfmt::skip]
struct OpenStream {
    handle     : u32,
    ticket     : u64,
    /// Send bytes of the open, held until the stream ends.
    held_send  : u64,
    request_id : u64,
    read       : Option<StreamRead>,
    /// Results buffered while a read is absent, ordered oldest first for subsequent reads.
    waiting    : VecDeque<CallResult>,
}

struct StreamRead {
    user_data: u64,
    recv_ptr: u32,
    recv_len: u32,
}

/// Destination metadata (`user_data`, opcode, `recv_ptr`, `RequestLog` row id and stream handle) for a queued completion.
#[rustfmt::skip]
struct Answer {
    user_data     : u64,
    op            : u16,
    recv_ptr      : u32,
    request_id    : u64,
    handle        : u32,
    /// The stream of a result that a read hands out, also on the last result whose `handle` is `0`.
    stream_handle : u32,
}

fn build_cqe(user_data: u64, op: u16, result: &CallResult) -> Cqe {
    Cqe {
        user_data,
        op,
        outcome: result.outcome,
        flags: result.flags,
        content_type: result.content_type,
        bytes_written: result.body.len() as u32,
        code: result.code,
        body_len_hint: result.body_len_hint,
        ..Cqe::default()
    }
}

fn build_cancelled(flags: u16) -> CallResult {
    CallResult {
        outcome: CQE_OUTCOME_CANCELLED,
        flags,
        body_len_hint: u32::MAX,
        ..CallResult::default()
    }
}

fn calculate_send_bytes(entry: &SqeEntry<'_>) -> u64 {
    (entry.path.len() + entry.meta.len() + entry.body.len()) as u64
}

fn take_waiting(waiting: &mut VecDeque<CallResult>, recv_len: u32) -> CallResult {
    let mut result = waiting.pop_front().expect("a result waits");
    let len = recv_len as usize;
    if result.body.len() <= len {
        return result;
    }
    let is_text = result.content_type == CONTENT_UTF8 && recv_len >= MAX_UTF8_LEN;
    let cut = if is_text {
        find_whole_len(&result.body[..len])
    } else {
        len
    };
    let mut body = std::mem::take(&mut result.body);
    let mut rest = CallResult {
        body: body.split_off(if cut == 0 { len } else { cut }),
        ..result.clone()
    };
    result.body = body;
    result.flags |= CQE_MORE;
    for part in [&mut result, &mut rest] {
        part.flags &= !CQE_UTF8;
        if str::from_utf8(&part.body).is_ok() {
            part.flags |= CQE_UTF8;
        }
    }
    waiting.push_front(rest);
    result
}

#[cfg(test)]
impl RequestLog {
    /// Fills the log past capacity with worst-case path and status lengths for panel layout tests, the last row an open
    /// stream.
    pub fn fill_longest(&mut self) {
        let path = format!("/{}", "w".repeat(nak_abi::wire::MAX_ROUTE_LEN - 1));
        for _ in 0..=LOGGED_REQUESTS {
            let id = self.push(OP_ACTION, &path);
            let completion = Cqe {
                outcome: nak_abi::queue::CQE_OUTCOME_APP_ERROR,
                code: u32::MAX,
                bytes_written: u32::MAX,
                ..Cqe::default()
            };
            self.update(id, &completion);
        }
        self.push_picture_failure(&path, CQE_OUTCOME_TRANSPORT_ERROR, u32::MAX, 0);
        self.push_picture_failure(
            &path,
            nak_abi::queue::CQE_OUTCOME_OK,
            0,
            u64::from(u32::MAX),
        );
        let id = self.push(OP_STREAM_OPEN, &path);
        let chunk = Cqe {
            flags: CQE_MORE,
            code: u32::MAX,
            bytes_written: u32::MAX,
            ..Cqe::default()
        };
        for _ in 0..3 {
            self.update(id, &chunk);
        }
    }
}

#[cfg(test)]
impl GuestNet {
    pub fn completions_mut(&mut self) -> &mut VecDeque<Completion> {
        &mut self.completions
    }

    pub fn held_bytes(&self) -> [u64; 2] {
        [self.calculate_held_send(), self.calculate_held_recv()]
    }

    pub fn count_stream_bytes(&self) -> u64 {
        let completions: u64 = (self.completions.iter())
            .filter(|completion| completion.from_stream)
            .map(|completion| completion.body.len() as u64)
            .sum();
        let streams: u64 = (self.streams.iter())
            .flat_map(|stream| stream.waiting.iter())
            .map(|result| result.body.len() as u64)
            .sum();
        completions + streams
    }

    pub fn in_flight_writeback(&self) -> u64 {
        self.in_flight_writeback
    }

    pub fn instance(&self) -> u64 {
        self.instance
    }
}

#[cfg(test)]
mod tests;
