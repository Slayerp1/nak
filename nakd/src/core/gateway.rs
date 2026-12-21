//! A socket of the `nakd --upstream` in front of a `Router` served as a backend. It carries one plain `nak/1` request
//! at a time and its response, and each request binds the client address that the pairs of the gateway name.

use std::collections::VecDeque;
use std::io::{self, ErrorKind, Write};
use std::mem;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use bytes::Bytes;

use nak_abi::wire::{MUX_INITIAL_REQ_STREAM_CREDIT, TRANSPORT_ERR_BUSY};

use crate::limits::{MemoryGuard, PeerGuard, RejectionReason, SharedLimits};
use crate::request_log::SendEnd;

use super::exchange::{
    BodyFlow, Exchange, ExchangeMap, Origin, PaceJudge, Violation, answer_gate_timeouts, calculate_counted_bytes,
    can_park_body, find_body_deadline, find_header_deadline, find_next_deadline, remove_if_done,
};
use super::gates::{PeerGates, UNBOUND_CLIENT};
use super::{
    Backends, BodyOutcome, ExchangeId, JobQueues, LINK_WRITE_BUDGET, LinkFlush, LinkId, LinkRead, LinkState,
    LinkTimeout, track_bytes,
};

#[rustfmt::skip]
pub(super) struct GatewayPeer {
    pub(super) exchanges : ExchangeMap<u32>,
    pub(super) gates     : PeerGates,
    pub(super) guard     : PeerGuard,
    tracked_send  : Arc<AtomicUsize>,
    output        : VecDeque<Bytes>,
    request       : u32,
    discard_len   : usize,
    ends_on_close : bool,
    needs_read    : bool,
}

impl GatewayPeer {
    pub(super) fn new(guard: PeerGuard) -> Self {
        Self {
            exchanges: ExchangeMap::default(),
            gates: PeerGates::new(UNBOUND_CLIENT),
            guard,
            tracked_send: Arc::new(AtomicUsize::new(0)),
            output: VecDeque::new(),
            request: 0,
            discard_len: 0,
            ends_on_close: false,
            needs_read: false,
        }
    }

    /// The bytes the next read of the socket takes. A head reads the initial window of a stream less the bytes its
    /// request already took, as a TLS mux grants a stream, since the gateway sends the next request only after the
    /// response of this one. An upload reads the rest of its body, and a body that waits at its gate or a request whose
    /// receive ended reads zero, so the loop finds the close of the gateway by the read-closed event of the socket.
    pub(super) fn calculate_read_room(&self) -> usize {
        if self.discard_len > 0 {
            return self.discard_len;
        }
        let window = MUX_INITIAL_REQ_STREAM_CREDIT as usize;
        let Some(exchange) = self.exchanges.get(&self.request) else {
            return window;
        };
        if exchange.is_recv_done || exchange.is_body_parked() {
            return 0;
        }
        match exchange.expected_len {
            None => window.saturating_sub(exchange.received),
            Some(expected) => expected - exchange.received,
        }
    }

    /// Feeds the bytes of a read, the rest of a body that an early answer stopped first. A byte while a request waits
    /// for its response or past the end of a request is a `Violation`, which closes the socket.
    pub(super) fn feed_bytes(
        &mut self,
        id: LinkId,
        bytes: &[u8],
        backends: &Backends,
        jobs: &mut JobQueues,
        now: Instant,
    ) -> Result<(), Violation> {
        let discarded = bytes.len().min(self.discard_len);
        self.discard_len -= discarded;
        #[expect(clippy::indexing_slicing, reason = "discarded is at most bytes.len()")]
        let bytes = &bytes[discarded..];
        if bytes.is_empty() {
            return Ok(());
        }
        if self
            .exchanges
            .get(&self.request)
            .is_none_or(|exchange| exchange.is_recv_done)
        {
            if !self.exchanges.is_empty() {
                return Err(Violation);
            }
            self.request = self.request.wrapping_add(1);
            let slot = self.guard.try_take_request_window().ok_or(Violation)?;
            self.exchanges.insert(self.request, Exchange::new(false, slot));
        }
        let key = self.request;
        let exchange_id = ExchangeId::Link { id, stream_id: key };
        let can_park = can_park_body(&self.exchanges, &key);
        let exchange = self.exchanges.get_mut(&key).ok_or(Violation)?;
        let taken = exchange
            .feed_bytes(
                bytes,
                Origin::Gateway,
                can_park,
                backends,
                &mut self.gates,
                &mut self.guard,
                exchange_id,
                jobs,
                now,
            )
            .map_err(|_| Violation)?;
        let start = match taken {
            Some(taken) => {
                if taken.stops_body && !exchange.is_recv_done {
                    self.discard_len = stop_body(exchange);
                }
                taken.start
            }
            None => None,
        };
        if exchange.expected_len == Some(exchange.received) {
            exchange.end_recv();
        }
        exchange.arm_header_deadline(now);
        self.gates
            .dispatch_start(&mut self.exchanges, &self.guard, exchange_id, key, start, jobs, now);
        self.remove_request(key);
        Ok(())
    }

    pub(super) fn resume_promoted_body(&mut self, id: LinkId, key: u32, jobs: &mut JobQueues, now: Instant) {
        let Some(exchange) = self.exchanges.get_mut(&key) else {
            return;
        };
        let start = exchange.finish_upload(now);
        if exchange.expected_len == Some(exchange.received) {
            exchange.end_recv();
        }
        let exchange_id = ExchangeId::Link { id, stream_id: key };
        self.gates
            .dispatch_start(&mut self.exchanges, &self.guard, exchange_id, key, start, jobs, now);
        self.remove_request(key);
        self.needs_read = true;
        self.sync_memory();
    }

    /// Returns whether the socket closes, at a reply that the exchange cannot take. A socket of the gateway carries one
    /// request, so the close is the reset of that request.
    pub(super) fn apply_body_outcome(&mut self, key: u32, outcome: BodyOutcome) -> bool {
        self.exchanges
            .get_mut(&key)
            .is_some_and(|exchange| exchange.apply_body_outcome(outcome).is_err())
    }

    /// Answers the gate timeouts and closes the socket at a deadline of the head or of the body. A gate timeout that
    /// answered asks for a flush.
    pub(super) fn handle_timeout(&mut self, shared: &SharedLimits, now: Instant) -> LinkTimeout {
        let answered = answer_gate_timeouts(&mut self.exchanges, shared, now);
        for timeout in &answered {
            if timeout.stops_body
                && let Some(exchange) = self.exchanges.get_mut(&timeout.key)
                && !exchange.is_recv_done
            {
                self.discard_len = stop_body(exchange);
            }
        }
        if find_header_deadline(&self.exchanges).is_some_and(|due| now >= due) {
            return LinkTimeout::Close(Some(RejectionReason::HeaderTimeout));
        }
        if find_body_deadline(&self.exchanges).is_some_and(|due| now >= due) {
            return LinkTimeout::Close(None);
        }
        self.sync_memory();
        LinkTimeout::Open {
            needs_flush: !answered.is_empty(),
        }
    }

    pub(super) fn find_next_deadline(&self) -> Option<Instant> {
        find_next_deadline(&self.exchanges)
    }

    /// Judges the pace of the request while a clock runs. An upload that falls behind is answered `Busy` and the rest
    /// of its body is dropped, as a TLS mux answers it, and the socket stays. A response that falls behind closes the
    /// socket, since the plain wire of the gateway has no reset of a request.
    pub(super) fn judge_exchanges(&mut self, shared: &SharedLimits, now: Instant, is_fresh: bool) -> LinkTimeout {
        let ip = self.guard.ip_counters().cloned();
        let in_transport: usize = self.output.iter().map(Bytes::len).sum();
        let Some(mut judge) = PaceJudge::start(&mut self.exchanges, shared, ip, now, is_fresh, |_, _| in_transport)
        else {
            return LinkTimeout::Open { needs_flush: false };
        };
        let mut needs_flush = false;
        while let Some(key) = judge.find_next_reset(&mut self.exchanges, shared) {
            let Some(exchange) = self.exchanges.get_mut(&key) else {
                continue;
            };
            if !exchange.is_uploading() {
                return LinkTimeout::Close(None);
            }
            exchange.answer_gate(TRANSPORT_ERR_BUSY);
            if !exchange.is_recv_done {
                self.discard_len = stop_body(exchange);
            }
            needs_flush = true;
        }
        if needs_flush {
            self.sync_memory();
        }
        LinkTimeout::Open { needs_flush }
    }

    /// Writes the response into `socket` within the write budget. A socket that stays carries the room of its next
    /// read and whether that read waits for this flush.
    pub(super) fn flush(&mut self, socket: &mut dyn Write, parts: &mut Vec<MemoryGuard>) -> LinkFlush {
        let past_budget = match self.write_output(socket, parts, LINK_WRITE_BUDGET) {
            Ok(_) if self.has_ended() => return LinkFlush::CLOSED,
            Ok(is_past_budget) => Some(is_past_budget),
            Err(error) if error.kind() == ErrorKind::WouldBlock => None,
            Err(_) => return LinkFlush::CLOSED,
        };
        self.sync_memory();
        let read = LinkRead {
            room: self.calculate_read_room(),
            needs_read: self.take_needs_read(),
        };
        match past_budget {
            Some(needs_flush) => LinkFlush {
                state: LinkState::Open(read),
                needs_flush,
            },
            None => LinkFlush {
                state: LinkState::Blocked(read),
                needs_flush: false,
            },
        }
    }

    pub(super) fn sync_memory(&mut self) {
        let counted = calculate_counted_bytes(&self.exchanges);
        self.guard.sync_memory(
            counted.live + self.tracked_send.load(Ordering::Relaxed),
            counted.waiting,
        );
    }

    fn has_ended(&self) -> bool {
        self.ends_on_close && self.exchanges.is_empty() && self.output.is_empty()
    }

    /// Writes the response until the socket blocks, the response runs out or `budget` bytes are written. Returns
    /// whether bytes wait past the budget. A `WouldBlock` error is a blocked socket.
    fn write_output(
        &mut self,
        socket: &mut dyn Write,
        parts: &mut Vec<MemoryGuard>,
        mut budget: usize,
    ) -> io::Result<bool> {
        loop {
            // The refill comes before the test of the budget, so a reply that ends on the last byte of the budget ends
            // its request in this flush and the next request of the socket finds it forgotten
            if self.output.is_empty() {
                self.refill_output(parts);
                self.sync_memory();
            }
            let Some(front) = self.output.front_mut() else {
                return Ok(false);
            };
            if budget == 0 {
                return Ok(true);
            }
            let len = front.len().min(budget);
            #[expect(clippy::indexing_slicing, reason = "len is at most front.len()")]
            let write = socket.write(&front[..len]);
            match write {
                Ok(0) => return Err(ErrorKind::WriteZero.into()),
                Ok(written) => {
                    budget -= written;
                    if written == front.len() {
                        self.output.pop_front();
                    } else {
                        let _ = front.split_to(written);
                    }
                }
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
    }

    fn take_needs_read(&mut self) -> bool {
        mem::take(&mut self.needs_read)
    }

    /// Moves the next part of the response into the output, a chunk of a stream only once the socket took the chunk
    /// before it, and ends the send of the exchange once its last bytes left.
    fn refill_output(&mut self, parts: &mut Vec<MemoryGuard>) {
        let key = self.request;
        let Some(exchange) = self.exchanges.get_mut(&key) else {
            return;
        };
        if let Some(mut part) = exchange.take_stream_chunk() {
            self.guard.absorb(&mut part);
            parts.push(part);
        }
        if let Some(response) = &mut exchange.response {
            if !response.head.is_empty() {
                self.ends_on_close |= matches!(exchange.body_flow, BodyFlow::Streaming(_));
                let head = mem::take(&mut response.head);
                exchange.handed_len += head.len();
                self.output.push_back(track_bytes(head, Some(&self.tracked_send), None));
            }
            let chunk = response.split_chunk(&self.tracked_send, None);
            if !chunk.is_empty() {
                exchange.handed_len += chunk.len();
                self.output.push_back(chunk);
            }
            if response.body.is_empty() {
                exchange.is_fin_queued = response.is_fin;
                exchange.response = None;
            }
        }
        if exchange.is_fin_queued && self.output.is_empty() {
            exchange.end_send(SendEnd::Finished);
        }
        self.remove_request(key);
    }

    /// Forgets a request whose two halves ended. A socket without a request gives back the counters of its client
    /// address before the next head binds its own, and reads that head unless its stream ends on a close.
    fn remove_request(&mut self, key: u32) {
        remove_if_done(&mut self.exchanges, key);
        if self.exchanges.is_empty() {
            self.sync_memory();
            self.gates.release_client(&mut self.guard);
            self.needs_read |= !self.ends_on_close;
        }
    }
}

/// Ends the recv half of a request whose body an early answer stopped, and returns the bytes of the body left to drop.
fn stop_body(exchange: &mut Exchange) -> usize {
    let left = exchange.expected_len.map_or(0, |expected| expected - exchange.received);
    exchange.end_recv();
    left
}
