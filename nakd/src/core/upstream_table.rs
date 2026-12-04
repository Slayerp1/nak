//! The upstream sockets of one I/O thread, each tied to the exchange it serves, with their deadlines and the sockets
//! that return to the idle pool.

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::mem;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bytes::Bytes;
use quinn_proto::VarInt;

use nak_abi::wire::MAX_RESPONSE_LEN;

use crate::limits::{HANDSHAKE_TIMEOUT, LineTicket, MemoryGuard, UPSTREAM_TIMEOUT, UpstreamSlot};
use crate::upstream::ResponseReader;

use super::exchange::UpstreamStart;
use super::{CallOp, ExchangeTarget, UpstreamId, update_timer};

const FIRST_DIAL_RETRY_DELAY: Duration = Duration::from_millis(10);

#[rustfmt::skip]
pub(super) struct UpstreamTable {
    pub(super) conns            : HashMap<UpstreamId, UpstreamConn>,
    pub(super) next_id          : usize,
    pub(super) ready            : VecDeque<UpstreamId>,
    pub(super) idle             : VecDeque<IdleReturn>,
    pub(super) deadlines        : BTreeSet<(Instant, UpstreamId)>,
    /// The longest unary body of unknown length that an upstream relays, `MAX_RESPONSE_LEN` outside the tests.
    pub(super) max_response_len : u32,
    dropped                     : Arc<Mutex<Vec<UpstreamId>>>,
}

impl Default for UpstreamTable {
    fn default() -> Self {
        Self {
            conns: HashMap::new(),
            next_id: 0,
            ready: VecDeque::new(),
            idle: VecDeque::new(),
            deadlines: BTreeSet::new(),
            max_response_len: MAX_RESPONSE_LEN,
            dropped: Arc::default(),
        }
    }
}

impl UpstreamTable {
    pub(super) fn open(
        &mut self,
        start: UpstreamStart,
        target: ExchangeTarget,
        slot: UpstreamSlot,
        now: Instant,
    ) -> UpstreamHandle {
        let UpstreamStart {
            call,
            body,
            mut guard,
        } = start;
        guard.pass_gate();
        self.insert(UpstreamConn {
            upstream: call.upstream,
            target,
            op: call.op,
            request: Some(ForwardedRequest {
                head: call.head,
                body,
                sent: 0,
                _guard: guard,
            }),
            response: ResponseReader::new(self.max_response_len),
            phase: ConnPhase::Unsent,
            park: None,
            has_read_pass: false,
            deadline: Some(now + HANDSHAKE_TIMEOUT),
            armed_deadline: None,
            write_error: None,
            dial_state: DialState::Pending {
                end: now + HANDSHAKE_TIMEOUT,
                retry_delay: FIRST_DIAL_RETRY_DELAY,
            },
            is_early: call.is_early,
            is_retry: false,
            is_answered_mid_request: false,
            _slot: slot,
        })
    }

    pub(super) fn insert(&mut self, conn: UpstreamConn) -> UpstreamHandle {
        let id = UpstreamId(self.next_id);
        self.next_id += 1;
        self.conns.insert(id, conn);
        self.sync_deadline(id);
        self.ready.push_back(id);
        UpstreamHandle {
            id,
            dropped: self.dropped.clone(),
        }
    }

    pub(super) fn drain_dropped(&mut self, now: Instant) {
        let ids = {
            let mut dropped = self.dropped.lock().expect("upstream reports poisoned");
            if dropped.is_empty() {
                return;
            }
            mem::take(&mut *dropped)
        };
        for id in ids {
            let Some(conn) = self.conns.get_mut(&id) else {
                continue;
            };
            if matches!(conn.phase, ConnPhase::Sent | ConnPhase::Stopped(_)) {
                conn.phase = ConnPhase::Orphaned;
                conn.park = None;
                conn.freeze(now);
                self.sync_deadline(id);
            } else {
                let may_idle = conn.phase == ConnPhase::Unsent
                    && conn.is_connected()
                    && !conn.response.has_bytes()
                    && conn.write_error.is_none();
                self.close(id, may_idle);
            }
        }
    }

    pub(super) fn has_dropped(&self) -> bool {
        !self
            .dropped
            .lock()
            .expect("upstream reports poisoned")
            .is_empty()
    }

    pub(super) fn defer_stop(&mut self, id: UpstreamId, code: VarInt, now: Instant) -> bool {
        let Some(conn) = self.conns.get_mut(&id) else {
            return false;
        };
        if conn.phase != ConnPhase::Sent {
            return false;
        }
        conn.phase = ConnPhase::Stopped(code);
        conn.freeze(now);
        self.sync_deadline(id);
        true
    }

    pub(super) fn resume_from_client(&mut self, id: UpstreamId, now: Instant) {
        if let Some(conn) = self.conns.get(&id)
            && matches!(conn.park, Some(Park::Client))
        {
            self.resume(id, now);
        }
    }

    /// Returns a socket that passed `Read` to the ready sockets with its pass, which covers the read of one chunk.
    pub(super) fn resume_from_gate(&mut self, id: UpstreamId, now: Instant) {
        let Some(conn) = self.conns.get_mut(&id) else {
            return;
        };
        let Some(Park::Gate(ticket)) = &mut conn.park else {
            return;
        };
        ticket.defuse();
        conn.has_read_pass = true;
        self.resume(id, now);
    }

    pub(super) fn redial(&mut self, id: UpstreamId, end: Instant) {
        if let Some(conn) = self.conns.get_mut(&id) {
            conn.deadline = Some(end);
            self.sync_deadline(id);
            self.ready.push_back(id);
        }
    }

    pub(super) fn close(&mut self, id: UpstreamId, may_idle: bool) -> Option<UpstreamConn> {
        let conn = self.conns.remove(&id)?;
        if let Some(at) = conn.armed_deadline {
            self.deadlines.remove(&(at, id));
        }
        if may_idle {
            self.idle.push_back(IdleReturn {
                id,
                upstream: conn.upstream,
            });
        } else {
            self.ready.push_back(id);
        }
        Some(conn)
    }

    pub(super) fn sync_deadline(&mut self, id: UpstreamId) {
        if let Some(conn) = self.conns.get_mut(&id) {
            update_timer(
                &mut self.deadlines,
                &mut conn.armed_deadline,
                conn.deadline,
                id,
            );
        }
    }

    fn resume(&mut self, id: UpstreamId, now: Instant) {
        let Some(conn) = self.conns.get_mut(&id) else {
            return;
        };
        conn.park = None;
        conn.restart_clock(now);
        self.sync_deadline(id);
        self.ready.push_back(id);
    }
}

#[rustfmt::skip]
pub(super) struct UpstreamConn {
    pub(super) upstream                : usize,
    pub(super) target                  : ExchangeTarget,
    pub(super) op                      : CallOp,
    pub(super) request                 : Option<ForwardedRequest>,
    pub(super) response                : ResponseReader,
    pub(super) phase                   : ConnPhase,
    pub(super) park                    : Option<Park>,
    pub(super) has_read_pass           : bool,
    pub(super) deadline                : Option<Instant>,
    pub(super) armed_deadline          : Option<Instant>,
    pub(super) write_error             : Option<String>,
    pub(super) dial_state              : DialState,
    pub(super) is_early                : bool,
    pub(super) is_answered_mid_request : bool,
    is_retry : bool,
    _slot    : UpstreamSlot,
}

impl UpstreamConn {
    pub(super) fn is_connected(&self) -> bool {
        matches!(self.dial_state, DialState::Connected { .. })
    }

    pub(super) fn is_parked_at_gate(&self) -> bool {
        matches!(self.park, Some(Park::Gate(_)))
    }

    /// Only a `QUERY` takes a reused socket, since the FIN of an upstream that closes after its response can arrive
    /// after the 1-byte probe and only a `QUERY` may retry. A retry always dials.
    pub(super) fn may_reuse(&self) -> bool {
        self.op == CallOp::Query && !self.is_retry
    }

    /// A request on a reused socket goes once more over a fresh dial while zero response bytes arrived and its client
    /// neither stopped it nor left.
    pub(super) fn may_retry(&self) -> bool {
        self.dial_state == (DialState::Connected { is_reused: true })
            && !self.response.has_bytes()
            && matches!(self.phase, ConnPhase::Unsent | ConnPhase::Sent)
            && self.request.is_some()
    }

    /// A unary response read to its exact end leaves the socket in step when it started after the last request byte,
    /// since an upstream that answers early may leave the rest of the body unread.
    pub(super) fn is_read_in_step(&self) -> bool {
        self.op != CallOp::Stream && !self.is_answered_mid_request && self.write_error.is_none()
    }

    pub(super) fn is_frozen(&self) -> bool {
        matches!(self.phase, ConnPhase::Stopped(_) | ConnPhase::Orphaned)
    }

    pub(super) fn restart_clock(&mut self, now: Instant) {
        if self.is_frozen() || !self.is_connected() {
            return;
        }
        let is_waiting = self.phase == ConnPhase::Answered
            && self.request.is_none()
            && (self.park.is_some() || !self.response.is_capped());
        self.deadline = (!is_waiting).then_some(now + UPSTREAM_TIMEOUT);
    }

    pub(super) fn retry(&mut self, now: Instant) {
        self.dial_state = DialState::Pending {
            end: now + HANDSHAKE_TIMEOUT,
            retry_delay: FIRST_DIAL_RETRY_DELAY,
        };
        self.phase = ConnPhase::Unsent;
        self.deadline = Some(now + HANDSHAKE_TIMEOUT);
        self.armed_deadline = None;
        self.write_error = None;
        self.is_retry = true;
        if let Some(request) = &mut self.request {
            request.sent = 0;
        }
    }

    /// Drops the request with its memory once a response byte arrived after its write finished or failed.
    pub(super) fn free_written_request(&mut self) {
        let is_written = self.write_error.is_some()
            || self
                .request
                .as_ref()
                .is_some_and(|request| request.find_unsent().is_none());
        if self.response.has_bytes() && is_written {
            self.request = None;
        }
    }

    fn freeze(&mut self, now: Instant) {
        let cap = now + UPSTREAM_TIMEOUT;
        self.deadline = Some(self.deadline.map_or(cap, |due| due.min(cap)));
    }
}

pub(super) struct ForwardedRequest {
    pub(super) sent: usize,
    head: Bytes,
    body: Bytes,
    _guard: MemoryGuard,
}

impl ForwardedRequest {
    pub(super) fn find_unsent(&self) -> Option<&[u8]> {
        let head_len = self.head.len();
        if self.sent < head_len {
            Some(&self.head[self.sent..])
        } else if self.sent < head_len + self.body.len() {
            Some(&self.body[self.sent - head_len..])
        } else {
            None
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(super) enum ConnPhase {
    Unsent,
    Sent,
    Stopped(VarInt),
    Orphaned,
    Answered,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(super) enum DialState {
    Pending { end: Instant, retry_delay: Duration },
    Connected { is_reused: bool },
}

pub(super) struct IdleReturn {
    pub(super) id: UpstreamId,
    pub(super) upstream: usize,
}

/// Where a socket after its head waits for its read, on its client or at `Gate::Read` with the ticket of its ask.
pub(super) enum Park {
    Client,
    Gate(LineTicket),
}

/// `Exact` is a body read to its hint, which may leave the socket in step for the next request.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(super) enum UpstreamEnd {
    Exact,
    Done,
    Error(u32),
    Cancelled,
}

/// The hold of an exchange on its upstream socket. Its drop reports the id to the table, whichever code drops the
/// flow, so a socket does not outlive its exchange by a missed path.
pub(super) struct UpstreamHandle {
    pub(super) id: UpstreamId,
    dropped: Arc<Mutex<Vec<UpstreamId>>>,
}

impl Drop for UpstreamHandle {
    fn drop(&mut self) {
        self.dropped
            .lock()
            .expect("upstream reports poisoned")
            .push(self.id);
    }
}
