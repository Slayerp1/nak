//! The five gates of a peer, where a request waits for memory, an open file, a router job, an upstream socket or the
//! room of its body.

use std::collections::HashMap;
use std::hash::Hash;
use std::mem;
use std::net::IpAddr;
use std::time::Instant;

use nak_abi::wire::TRANSPORT_ERR_BUSY;

use crate::limits::{
    BusyReason, OpenFileGuard, PeerGuard, RouterJobSlot, SocketAcquire, UPSTREAM_TIMEOUT,
    UpstreamSlot,
};
use crate::router::RouterStart;
use crate::static_files::DiskRequest;

use super::exchange::{BodyFlow, Exchange, Start, UpstreamStart};
use super::{CallOp, ExchangeTarget, GATE_COUNT, Job, JobQueues, PeerTarget, RequestHead};

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum Gate {
    Read,
    Open,
    Start,
    Upstream,
    Body,
}

impl Gate {
    pub(crate) const ALL: [Self; GATE_COUNT] = [
        Self::Read,
        Self::Open,
        Self::Start,
        Self::Upstream,
        Self::Body,
    ];

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Read => "reply_read",
            Self::Open => "file_open",
            Self::Start => "router_job",
            Self::Upstream => "upstream_socket",
            Self::Body => "request_body",
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(super) enum GateStep {
    Dispatched,
    Answered(ExchangeTarget),
    /// A parked body that reserved its room, whose transport reads it next.
    Promoted(ExchangeTarget),
    Blocked,
    Empty,
}

pub(super) enum GatePass {
    Read,
    File(OpenFileGuard),
    Job(RouterJobSlot),
    Socket(UpstreamSlot),
    StreamShareFull,
}

#[derive(Default)]
pub(super) struct PeerGates {
    is_paused: [bool; GATE_COUNT],
}

impl PeerGates {
    pub(super) fn clear(&mut self) {
        self.is_paused = [false; GATE_COUNT];
    }

    pub(super) fn is_paused(&self, gate: Gate) -> bool {
        self.is_paused[gate as usize]
    }

    pub(super) fn pause(&mut self, gate: Gate, peer: PeerTarget, jobs: &mut JobQueues) {
        if !self.is_paused[gate as usize] {
            self.is_paused[gate as usize] = true;
            jobs.paused[gate as usize].push_back(peer);
        }
    }

    /// Returns `true` when the exchange holds its answer at once.
    pub(super) fn dispatch_start<S: Copy + Eq + Hash>(
        &mut self,
        exchanges: &mut HashMap<S, Exchange>,
        guard: &PeerGuard,
        target: ExchangeTarget,
        stream_id: S,
        start: Option<Start>,
        peer_ip: IpAddr,
        jobs: &mut JobQueues,
        now: Instant,
    ) -> bool {
        match start {
            Some(Start::Static(head)) => {
                self.start_open(exchanges, guard, target, stream_id, head, jobs, now);
                false
            }
            Some(Start::Router(start)) => {
                self.start_job(
                    exchanges, guard, target, stream_id, start, peer_ip, jobs, now,
                );
                false
            }
            Some(Start::Upstream(start)) => {
                self.start_upstream(exchanges, guard, target, stream_id, start, jobs, now)
            }
            None => true,
        }
    }

    pub(super) fn schedule_next_chunk<S: Copy + Eq + Hash>(
        &mut self,
        exchanges: &mut HashMap<S, Exchange>,
        guard: &PeerGuard,
        target: ExchangeTarget,
        stream_id: S,
        jobs: &mut JobQueues,
        now: Instant,
    ) {
        let Some(exchange) = exchanges.get_mut(&stream_id) else {
            return;
        };
        // A write runs on every flow, so the flow leaves its place only when it is a reader that waits for its next chunk
        if exchange.response.is_some() || !matches!(exchange.body_flow, BodyFlow::Idle(_)) {
            return;
        }
        let BodyFlow::Idle(reader) = mem::replace(&mut exchange.body_flow, BodyFlow::None) else {
            return;
        };
        if guard.passes_memory_gates() {
            exchange.body_flow = BodyFlow::InFlight(None);
            jobs.pending
                .push_back(Job::Disk(DiskRequest::ReadChunk { target, reader }));
        } else {
            exchange.body_flow = BodyFlow::PausedRead(reader);
            jobs.shared.record_queued(Gate::Read, now);
            self.pause(Gate::Read, target.peer(), jobs);
        }
    }

    pub(super) fn step<S: Copy + Eq + Hash>(
        &mut self,
        gate: Gate,
        exchanges: &mut HashMap<S, Exchange>,
        guard: &PeerGuard,
        jobs: &mut JobQueues,
        peer_ip: IpAddr,
        make_target: impl FnOnce(S) -> ExchangeTarget,
        now: Instant,
    ) -> GateStep {
        if gate == Gate::Body {
            return self.step_body(exchanges, guard, jobs, make_target, now);
        }
        let mut candidate = None;
        let mut has_more = false;
        for (&stream_id, exchange) in exchanges.iter() {
            if exchange.waits_at(gate, &jobs.upstreams) {
                if candidate.is_none() {
                    candidate = Some(stream_id);
                } else {
                    has_more = true;
                    break;
                }
            }
        }
        let Some(stream_id) = candidate else {
            self.is_paused[gate as usize] = false;
            return GateStep::Empty;
        };
        let pass = match gate {
            Gate::Read => guard.passes_memory_gates().then_some(GatePass::Read),
            Gate::Open => jobs
                .shared
                .try_acquire_file(guard.ip_counters())
                .map(GatePass::File),
            Gate::Start => exchanges
                .get(&stream_id)
                .and_then(Exchange::start_reply_bound)
                .and_then(|bound| {
                    jobs.shared
                        .try_acquire_router_job(guard.ip_counters(), bound)
                })
                .map(GatePass::Job),
            Gate::Body => unreachable!("a parked body steps in step_body"),
            Gate::Upstream => {
                let is_stream = exchanges
                    .get(&stream_id)
                    .is_some_and(Exchange::is_upstream_stream);
                match jobs
                    .shared
                    .try_acquire_upstream_socket(guard.ip_counters(), is_stream)
                {
                    SocketAcquire::Acquired(slot) => Some(GatePass::Socket(slot)),
                    SocketAcquire::Blocked => None,
                    SocketAcquire::StreamShareFull => Some(GatePass::StreamShareFull),
                }
            }
        };
        let Some(pass) = pass else {
            return GateStep::Blocked;
        };
        let target = make_target(stream_id);
        let is_answered = matches!(pass, GatePass::StreamShareFull);
        if let Some(exchange) = exchanges.get_mut(&stream_id) {
            exchange.pass_gate(pass, target, peer_ip, jobs, now);
        }
        if has_more {
            jobs.paused[gate as usize].push_back(target.peer());
        } else {
            self.is_paused[gate as usize] = false;
        }
        if is_answered {
            GateStep::Answered(target)
        } else {
            GateStep::Dispatched
        }
    }

    /// Tries every parked body of the peer, two at the most, and promotes the first that fits, so a large body does not
    /// hold a small one beside free room.
    fn step_body<S: Copy + Eq + Hash>(
        &mut self,
        exchanges: &mut HashMap<S, Exchange>,
        guard: &PeerGuard,
        jobs: &mut JobQueues,
        make_target: impl FnOnce(S) -> ExchangeTarget,
        now: Instant,
    ) -> GateStep {
        let mut promoted = None;
        let mut is_parked = false;
        let mut has_more = false;
        for (&stream_id, exchange) in exchanges.iter_mut() {
            if !exchange.waits_at(Gate::Body, &jobs.upstreams) {
                continue;
            }
            is_parked = true;
            if promoted.is_none() && exchange.promote_body(guard, now) {
                promoted = Some(stream_id);
            } else {
                has_more = true;
            }
        }
        if !is_parked {
            self.is_paused[Gate::Body as usize] = false;
            return GateStep::Empty;
        }
        let Some(stream_id) = promoted else {
            return GateStep::Blocked;
        };
        let target = make_target(stream_id);
        if has_more {
            jobs.paused[Gate::Body as usize].push_back(target.peer());
        } else {
            self.is_paused[Gate::Body as usize] = false;
        }
        GateStep::Promoted(target)
    }

    fn start_job<S: Copy + Eq + Hash>(
        &mut self,
        exchanges: &mut HashMap<S, Exchange>,
        guard: &PeerGuard,
        target: ExchangeTarget,
        stream_id: S,
        start: Box<RouterStart>,
        peer_ip: IpAddr,
        jobs: &mut JobQueues,
        now: Instant,
    ) {
        let Some(exchange) = exchanges.get_mut(&stream_id) else {
            return;
        };
        let bound = start.route.reply_bound();
        if let Some(slot) = jobs
            .shared
            .try_acquire_router_job(guard.ip_counters(), bound)
        {
            let (job, lease) = start.into_job(target, slot, peer_ip);
            exchange.body_flow = BodyFlow::InRouter(lease, None);
            jobs.pending.push_back(Job::Router(job));
        } else {
            exchange.body_flow = BodyFlow::PausedStart(start);
            jobs.shared.record_queued(Gate::Start, now);
            self.pause(Gate::Start, target.peer(), jobs);
        }
    }

    fn start_open<S: Copy + Eq + Hash>(
        &mut self,
        exchanges: &mut HashMap<S, Exchange>,
        guard: &PeerGuard,
        target: ExchangeTarget,
        stream_id: S,
        head: RequestHead,
        jobs: &mut JobQueues,
        now: Instant,
    ) {
        let Some(exchange) = exchanges.get_mut(&stream_id) else {
            return;
        };
        if let Some(file_guard) = jobs.shared.try_acquire_file(guard.ip_counters()) {
            exchange.body_flow = BodyFlow::InFlight(None);
            jobs.pending.push_back(Job::Disk(DiskRequest::Open {
                target,
                head,
                guard: file_guard,
            }));
        } else {
            exchange.body_flow = BodyFlow::PausedOpen(head);
            jobs.shared.record_queued(Gate::Open, now);
            self.pause(Gate::Open, target.peer(), jobs);
        }
    }

    fn start_upstream<S: Copy + Eq + Hash>(
        &mut self,
        exchanges: &mut HashMap<S, Exchange>,
        guard: &PeerGuard,
        target: ExchangeTarget,
        stream_id: S,
        start: Box<UpstreamStart>,
        jobs: &mut JobQueues,
        now: Instant,
    ) -> bool {
        let Some(exchange) = exchanges.get_mut(&stream_id) else {
            return false;
        };
        let is_stream = start.call.op == CallOp::Stream;
        match jobs
            .shared
            .try_acquire_upstream_socket(guard.ip_counters(), is_stream)
        {
            SocketAcquire::Acquired(slot) => {
                exchange.body_flow =
                    BodyFlow::Upstream(jobs.upstreams.open(*start, target, slot, now));
                false
            }
            SocketAcquire::Blocked => {
                exchange.body_flow = BodyFlow::PausedUpstream {
                    start,
                    deadline: now + UPSTREAM_TIMEOUT,
                };
                jobs.shared.record_queued(Gate::Upstream, now);
                self.pause(Gate::Upstream, target.peer(), jobs);
                false
            }
            SocketAcquire::StreamShareFull => {
                jobs.shared.record_busy(BusyReason::StreamShare, now);
                exchange.answer_gate(TRANSPORT_ERR_BUSY);
                true
            }
        }
    }
}
