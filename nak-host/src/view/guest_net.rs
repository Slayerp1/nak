use std::collections::VecDeque;
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use bytes::Bytes;

use super::NEXT_TICKET;
use crate::console::ConsoleLog;
use crate::input_region::Completion;
use crate::layout::SqeEntry;
use crate::net::{CallRequest, CallResult, NetClient, RemoteAddress};
use crate::pins::HostPin;
use nak_abi::queue::{
    CQE_OUTCOME_CANCELLED, CQE_OUTCOME_TRANSPORT_ERROR, Cqe, MAX_IN_FLIGHT_OPS, MAX_TIMEOUT_MS,
    MAX_WAITING_CQES, OP_ACTION, OP_CANCEL, OP_QUERY, OP_STREAM_READ,
};
use nak_abi::route::split_route;
use nak_abi::wire::{
    MAX_HELD_SEND_BYTES, MAX_SQE_META_PAIRS, MAX_SQE_RECV_LEN, TRANSPORT_ERR_BUSY,
    TRANSPORT_ERR_INVALID_ARG, TRANSPORT_ERR_NO_NETWORK_ORIGIN, TRANSPORT_ERR_OVERSIZED,
    TRANSPORT_ERR_PROTOCOL_ERROR, TRANSPORT_ERR_TIMEOUT, TRANSPORT_ERR_TOO_MANY_OPS,
    WIRE_OP_ACTION, WIRE_OP_QUERY, validate_meta_bytes,
};

const MAX_HELD_BYTES: u64 = 48 * 1024 * 1024;
const DEFAULT_CALL_TIMEOUT_MS: u32 = 15_000;
const LOGGED_REQUESTS: usize = 64;
static NEXT_INSTANCE: AtomicU64 = AtomicU64::new(1);

/// Origin endpoint, verified guest genesis key, app slug, and `NetClient` handle for a remote guest's calls.
#[derive(Clone)]
pub struct CallOrigin {
    pub net: NetClient,
    pub remote: RemoteAddress,
    pub pin: Option<HostPin>,
    pub slug: String,
}

/// Main-thread request table, byte-budget FIFO, and unread `Cqe` queue for one `Guest` instance. Created alongside
/// its `Guest`, it cancels any dispatched network calls via `DropInstance` when dropped.
// @INVARIANT `held_send` tracks `path + meta + body` across open calls, while `held_recv` reserves `recv_len` once started
// and shrinks to `body.len()` until heap writeback returns, keeping `held_send + held_recv` an upper bound on Host
// memory held for this instance
#[rustfmt::skip]
pub struct GuestNet {
    instance            : u64,
    origin              : Option<CallOrigin>,
    ops                 : Vec<OpenOp>,
    completions         : VecDeque<Completion>,
    held_send           : u64,
    held_recv           : u64,
    has_dispatched_call : bool,
    has_told_oversized  : bool,
}

impl GuestNet {
    pub fn new(origin: Option<CallOrigin>) -> Self {
        Self {
            instance: NEXT_INSTANCE.fetch_add(1, Ordering::Relaxed),
            origin,
            ops: Vec::new(),
            completions: VecDeque::new(),
            held_send: 0,
            held_recv: 0,
            has_dispatched_call: false,
            has_told_oversized: false,
        }
    }

    pub fn completions_mut(&mut self) -> &mut VecDeque<Completion> {
        &mut self.completions
    }

    pub fn has_completions(&self) -> bool {
        !self.completions.is_empty()
    }

    pub fn holds_ticket(&self, ticket: u64) -> bool {
        self.ops.iter().any(|op| op.ticket == ticket)
    }

    /// Validates and queues a network submission or executes `OP_CANCEL` for this instance. Accepted unary calls enter
    /// the waiting FIFO for `start_waiting`, while stream ops return immediate transport errors until stream support lands.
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
        let refusal = match sqe.op {
            OP_QUERY | OP_ACTION => self.check_call(&entry),
            OP_STREAM_READ => Some(TRANSPORT_ERR_INVALID_ARG),
            _ => Some(TRANSPORT_ERR_NO_NETWORK_ORIGIN),
        };
        let path = String::from_utf8_lossy(entry.path);
        if let Some(code) = refusal {
            let request_id = if matches!(sqe.op, OP_QUERY | OP_ACTION) {
                log.push(sqe.op, &path)
            } else {
                0
            };
            let answer = Answer {
                user_data: sqe.user_data,
                op: sqe.op,
                recv_ptr: sqe.recv_ptr,
                request_id,
            };
            self.push_completion(answer, CallResult::fail(code), log);
            return Ok(());
        }
        let Some(origin) = &self.origin else {
            unreachable!("a call without an origin was answered above");
        };
        let ticket = NEXT_TICKET.fetch_add(1, Ordering::Relaxed);
        let held_send = calculate_send_bytes(&entry);
        let wire_path = path.split_once('#').map_or(&*path, |(path, _)| path);
        let wire_path = Bytes::copy_from_slice(wire_path.as_bytes());
        let timeout_ms = match sqe.timeout_ms {
            0 => DEFAULT_CALL_TIMEOUT_MS,
            timeout_ms => timeout_ms.min(MAX_TIMEOUT_MS),
        };
        let request = CallRequest {
            wire_op: if sqe.op == OP_QUERY {
                WIRE_OP_QUERY
            } else {
                WIRE_OP_ACTION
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
        let request_id = log.push(sqe.op, &path);
        self.held_send += held_send;
        self.ops.push(OpenOp {
            user_data: sqe.user_data,
            ticket,
            op: sqe.op,
            recv_ptr: sqe.recv_ptr,
            recv_len: sqe.recv_len,
            held_send,
            request_id,
            path: wire_path,
            waiting: Some(Box::new(request)),
        });
        Ok(())
    }

    /// Dispatches waiting calls from the head of the FIFO while `held_send + held_recv + recv_len` fits `MAX_HELD_BYTES`.
    pub fn start_waiting(&mut self) {
        let Some(origin) = &self.origin else {
            return;
        };
        for op in &mut self.ops {
            if op.waiting.is_none() {
                continue;
            }
            let recv_len = u64::from(op.recv_len);
            if self.held_send + self.held_recv + recv_len > MAX_HELD_BYTES {
                return;
            }
            let request = op.waiting.take().expect("checked above");
            self.held_recv += recv_len;
            self.has_dispatched_call = true;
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
            self.held_send -= op.held_send;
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

    /// Queues the completion for `ticket` and returns `true` if the call was still open (dropping late results for
    /// cancelled calls).
    pub fn complete(
        &mut self,
        ticket: u64,
        result: CallResult,
        log: &mut RequestLog,
        console: &mut ConsoleLog,
    ) -> bool {
        let Some(at) = self.ops.iter().position(|op| op.ticket == ticket) else {
            return false;
        };
        let op = self.ops.remove(at);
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
        let body_len = result.body.len() as u64;
        self.held_send -= op.held_send;
        self.held_recv -= u64::from(op.recv_len) - body_len;
        self.push_completion(op.answer(), result, log);
        self.start_waiting();
        true
    }

    /// Releases `bytes` of completed heap writeback from `held_recv`. Unblocked FIFO calls start once frame adoption ends.
    pub fn return_written(&mut self, bytes: u64) {
        self.held_recv -= bytes;
    }

    // Cancelling any undelivered request produces a single `Cancelled` completion regardless of network timing and frees
    // both `user_data` and the `recv` interval immediately for later submissions in the same frame
    fn cancel(&mut self, user_data: u64, log: &mut RequestLog) {
        let cancelled = CallResult {
            outcome: CQE_OUTCOME_CANCELLED,
            body_len_hint: u32::MAX,
            ..CallResult::default()
        };
        if let Some(at) = self.ops.iter().position(|op| op.user_data == user_data) {
            let op = self.ops.remove(at);
            self.held_send -= op.held_send;
            if op.waiting.is_none() {
                self.held_recv -= u64::from(op.recv_len);
                if let Some(origin) = &self.origin {
                    origin.net.cancel(op.ticket);
                }
            }
            self.push_completion(op.answer(), cancelled, log);
            return;
        }
        let waiting = (self.completions.iter_mut()).find(|completion| {
            completion.cqe.user_data == user_data && completion.cqe.outcome != CQE_OUTCOME_CANCELLED
        });
        if let Some(completion) = waiting {
            self.held_recv -= completion.body.len() as u64;
            completion.cqe = build_cqe(completion.cqe.user_data, completion.cqe.op, &cancelled);
            completion.body = Vec::new();
            log.finish(completion.request_id, &completion.cqe);
        }
    }

    fn push_completion(&mut self, answer: Answer, result: CallResult, log: &mut RequestLog) {
        let cqe = build_cqe(answer.user_data, answer.op, &result);
        log.finish(answer.request_id, &cqe);
        self.completions.push_back(Completion {
            cqe,
            recv_ptr: answer.recv_ptr,
            request_id: answer.request_id,
            body: result.body,
        });
    }

    // Stage-table checks that complete immediately with a transport error (`InvalidArg` before `NoNetworkOrigin`).
    // Validates the full path including `#fragment` before stripping the fragment for the wire
    fn check_call(&self, entry: &SqeEntry<'_>) -> Option<u32> {
        let is_valid_path = str::from_utf8(entry.path)
            .is_ok_and(|path| path.starts_with('/') && split_route(path).check().is_ok());
        if !is_valid_path || validate_meta_bytes(entry.meta, MAX_SQE_META_PAIRS, true).is_err() {
            return Some(TRANSPORT_ERR_INVALID_ARG);
        }
        if self.origin.is_none() {
            return Some(TRANSPORT_ERR_NO_NETWORK_ORIGIN);
        }
        if self.ops.len() >= MAX_IN_FLIGHT_OPS {
            return Some(TRANSPORT_ERR_TOO_MANY_OPS);
        }
        if self.held_send + calculate_send_bytes(entry) > u64::from(MAX_HELD_SEND_BYTES) {
            return Some(TRANSPORT_ERR_BUSY);
        }
        None
    }

    fn is_open(&self, user_data: u64) -> bool {
        self.ops.iter().any(|op| op.user_data == user_data)
            || (self.completions.iter()).any(|completion| {
                completion.cqe.user_data == user_data
                    && completion.cqe.outcome != CQE_OUTCOME_CANCELLED
            })
    }

    // Check half-open `u64` intervals across open calls and queued completions still holding unwritten body bytes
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
            || (self.completions.iter())
                .any(|completion| overlaps(completion.recv_ptr, completion.body.len() as u64))
    }
}

impl Drop for GuestNet {
    fn drop(&mut self) {
        if self.has_dispatched_call
            && let Some(origin) = &self.origin
        {
            origin.net.drop_instance(self.instance);
        }
    }
}

/// Bounded ring of recent unary calls displayed in the DevTools Network tab.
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
            elapsed: None,
        });
        self.last_id
    }

    fn finish(&mut self, id: u64, completion: &Cqe) {
        if let Some(row) = self.rows.iter_mut().rev().find(|row| row.id == id) {
            row.outcome = completion.outcome;
            row.code = completion.code;
            row.bytes = completion.bytes_written;
            row.elapsed = Some(row.started.elapsed());
        }
    }
}

#[rustfmt::skip]
pub struct RequestRow {
    /// Monotonic log sequence number within this guest instance, starting at `1`.
    pub id      : u64,
    pub op      : u16,
    pub path    : String,
    pub started : Instant,
    pub outcome : u8,
    pub code    : u32,
    pub bytes   : u32,
    /// Elapsed time from submission to completion, or `None` while in flight.
    pub elapsed : Option<Duration>,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum RequestError {
    DuplicateUserData(u64),
    TooManyCompletions,
    OverlappingRecv { recv_ptr: u32, recv_len: u32 },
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
        }
    }
}

/// Destination metadata (`user_data`, opcode, `recv_ptr`, and `RequestLog` row id) for a queued completion.
struct Answer {
    user_data: u64,
    op: u16,
    recv_ptr: u32,
    request_id: u64,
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

fn calculate_send_bytes(entry: &SqeEntry<'_>) -> u64 {
    (entry.path.len() + entry.meta.len() + entry.body.len()) as u64
}

#[cfg(test)]
impl RequestLog {
    /// Fills the log past capacity with worst-case path and status lengths for panel layout tests.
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
            self.finish(id, &completion);
        }
    }
}

#[cfg(test)]
impl GuestNet {
    pub fn completions(&self) -> &VecDeque<Completion> {
        &self.completions
    }

    pub fn held_bytes(&self) -> [u64; 2] {
        [self.held_send, self.held_recv]
    }

    pub fn instance(&self) -> u64 {
        self.instance
    }
}

#[cfg(test)]
mod tests;
