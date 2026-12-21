//! The five gates of a peer, where a request waits for memory, an open file, a router job, an upstream socket or the
//! room of its body, and the arrival of an ask at a gate.

use std::hash::Hash;
use std::mem;
use std::net::IpAddr;
use std::ops::{Index, IndexMut};
use std::slice;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Instant;

use nak_abi::wire::TRANSPORT_ERR_BUSY;

use crate::limits::{
    AskId, BusyReason, GatePass, GrantKind, IpCounters, IpKey, LineTicket, PeerGuard, Refusal, SharedLimits,
    UPSTREAM_TIMEOUT,
};
use crate::router::{ReadyRouterRequest, RouteBound};
use crate::static_files::{DiskRequest, StaticRequest};

use super::exchange::{BodyFlow, ExchangeMap, ReadyRequest, ReadyUpstreamRequest};
use super::{CallOp, ExchangeId, Job, JobQueues};

const GATE_COUNT: usize = 5;

/// The address key of a gateway socket between two requests, which every request replaces with its client before its
/// first gate.
pub(super) const UNBOUND_CLIENT: IpKey = IpKey::V4(0);

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum Gate {
    Read,
    Open,
    Start,
    Upstream,
    Body,
}

impl Gate {
    pub(crate) const ALL: [Self; GATE_COUNT] = [Self::Read, Self::Open, Self::Start, Self::Upstream, Self::Body];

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

/// One value for each gate.
pub(crate) struct PerGate<T>([T; GATE_COUNT]);

impl<T> PerGate<T> {
    pub(crate) fn from_fn(value: impl FnMut(Gate) -> T) -> Self {
        Self(Gate::ALL.map(value))
    }

    pub(crate) fn iter(&self) -> slice::Iter<'_, T> {
        self.0.iter()
    }
}

impl<T: Default> Default for PerGate<T> {
    fn default() -> Self {
        Self::from_fn(|_| T::default())
    }
}

impl<T> Index<Gate> for PerGate<T> {
    type Output = T;

    fn index(&self, gate: Gate) -> &T {
        let [read, open, start, upstream, body] = &self.0;
        match gate {
            Gate::Read => read,
            Gate::Open => open,
            Gate::Start => start,
            Gate::Upstream => upstream,
            Gate::Body => body,
        }
    }
}

impl<T> IndexMut<Gate> for PerGate<T> {
    fn index_mut(&mut self, gate: Gate) -> &mut T {
        let [read, open, start, upstream, body] = &mut self.0;
        match gate {
            Gate::Read => read,
            Gate::Open => open,
            Gate::Start => start,
            Gate::Upstream => upstream,
            Gate::Body => body,
        }
    }
}

/// The payload of the line of the server, with the thread that owns the ask, its id on that thread, its exchange, what
/// its test reads and the counters of its address, so a walk of any thread can pass it.
#[rustfmt::skip]
pub(crate) struct Ask {
    pub(crate) worker      : usize,
    pub(crate) id          : AskId,
    pub(crate) exchange_id : ExchangeId,
    pub(crate) test        : AskTest,
    pub(crate) ip_counters : Option<Arc<IpCounters>>,
}

/// The test of an ask on the server, by its gate, with the live bound of its route at `Start` and its need at
/// `Body`. A `STREAM` reads its share before the test.
pub(crate) enum AskTest {
    Read,
    Open,
    Start(Arc<RouteBound>),
    Upstream { is_stream: bool },
    Body { need: usize },
}

impl AskTest {
    pub(crate) fn gate(&self) -> Gate {
        match self {
            Self::Read => Gate::Read,
            Self::Open => Gate::Open,
            Self::Start(_) => Gate::Start,
            Self::Upstream { .. } => Gate::Upstream,
            Self::Body { .. } => Gate::Body,
        }
    }

    /// The bytes the ask needs now. A bound that rose while its ask waits is read at the next install.
    pub(crate) fn read_need(&self) -> usize {
        match self {
            Self::Start(bound) => bound.bytes(),
            Self::Body { need } => *need,
            Self::Read | Self::Open | Self::Upstream { .. } => 0,
        }
    }
}

/// The starts of the exchanges of one peer, each through the arrival of its ask at the address of the peer.
pub(super) struct PeerGates {
    ip_key: IpKey,
}

impl PeerGates {
    pub(super) fn new(ip_key: IpKey) -> Self {
        Self { ip_key }
    }

    pub(super) fn ip_key(&self) -> IpKey {
        self.ip_key
    }

    /// Binds the client address that a request of the gateway names, in the counters of `guard` and in the lines of
    /// the asks, before the request is charged.
    pub(super) fn bind_client(&mut self, guard: &mut PeerGuard, client_ip: IpAddr, now: Instant) {
        let key = IpKey::from_ip(client_ip);
        guard.bind_ip(key, now);
        self.ip_key = key;
    }

    pub(super) fn release_client(&mut self, guard: &mut PeerGuard) {
        guard.release_client_ip();
        self.ip_key = UNBOUND_CLIENT;
    }

    /// Runs the arrival of an ask. On a line without asks the acquire runs at once, one load on a server with free
    /// room. On a line with asks only the share of the address is read, so the ask does not pass ahead of the head.
    /// An ask that its address refuses waits in the line of its address on this thread, every other ask in the line
    /// of the server, and the ticket in the error holds its place.
    pub(super) fn arrive<P>(
        &self,
        test: AskTest,
        exchange_id: ExchangeId,
        guard: &PeerGuard,
        jobs: &mut JobQueues,
        now: Instant,
        acquire: impl FnOnce(&Arc<SharedLimits>, Option<&Arc<IpCounters>>) -> Result<P, Refusal>,
    ) -> Result<P, LineTicket> {
        let gate = test.gate();
        let ip = guard.ip_counters();
        let refusal = if jobs.has_older_address_ask(self.ip_key, gate, jobs.next_seq) {
            Refusal::Address
        } else if jobs.shared.line_count(gate) == 0 {
            match acquire(&jobs.shared, ip) {
                Ok(pass) => return Ok(pass),
                Err(refusal) => {
                    jobs.shared.settle_in_flight(gate, ip.map(Arc::as_ref));
                    refusal
                }
            }
        } else if ip.is_some_and(|ip| !jobs.shared.has_ip_room(gate, test.read_need(), ip, Ordering::Relaxed)) {
            Refusal::Address
        } else {
            Refusal::Server
        };
        jobs.shared.record_queued(gate, now);
        let id = jobs.create_ask_id(gate, self.ip_key);
        Err(jobs.park(id, exchange_id, test, ip, refusal, now))
    }

    /// Returns `true` when the exchange holds its answer at once.
    pub(super) fn dispatch_start<S: Copy + Eq + Hash>(
        &self,
        exchanges: &mut ExchangeMap<S>,
        guard: &PeerGuard,
        exchange_id: ExchangeId,
        stream_id: S,
        start: Option<ReadyRequest>,
        jobs: &mut JobQueues,
        now: Instant,
    ) -> bool {
        match start {
            Some(ReadyRequest::Static(request)) => {
                self.start_open(exchanges, guard, exchange_id, stream_id, request, jobs, now);
                false
            }
            Some(ReadyRequest::Router(start)) => {
                self.start_job(exchanges, guard, exchange_id, stream_id, start, jobs, now);
                false
            }
            Some(ReadyRequest::Upstream(start)) => {
                self.start_upstream(exchanges, guard, exchange_id, stream_id, start, jobs, now)
            }
            None => true,
        }
    }

    pub(super) fn schedule_next_chunk<S: Copy + Eq + Hash>(
        &self,
        exchanges: &mut ExchangeMap<S>,
        guard: &PeerGuard,
        exchange_id: ExchangeId,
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
        let arrival = self.arrive(AskTest::Read, exchange_id, guard, jobs, now, |shared, ip| {
            shared.passes_memory_gates(ip)
        });
        match arrival {
            Ok(()) => {
                exchange.body_flow = BodyFlow::InFlight(None);
                jobs.pending
                    .push_back(Job::Disk(DiskRequest::ReadChunk { exchange_id, reader }));
            }
            Err(ticket) => exchange.body_flow = BodyFlow::PausedRead(reader, ticket),
        }
    }

    fn start_job<S: Copy + Eq + Hash>(
        &self,
        exchanges: &mut ExchangeMap<S>,
        guard: &PeerGuard,
        exchange_id: ExchangeId,
        stream_id: S,
        start: Box<ReadyRouterRequest>,
        jobs: &mut JobQueues,
        now: Instant,
    ) {
        let Some(exchange) = exchanges.get_mut(&stream_id) else {
            return;
        };
        let test = AskTest::Start(start.route.route_bound().clone());
        let bound = test.read_need();
        let arrival = self.arrive(test, exchange_id, guard, jobs, now, |shared, ip| {
            shared.try_acquire_router_job(ip, bound)
        });
        match arrival {
            Ok(slot) => {
                exchange.body_flow = BodyFlow::InRouter(jobs.enqueue_router_job(*start, exchange_id, slot), None)
            }
            Err(ticket) => exchange.body_flow = BodyFlow::PausedStart(start, ticket),
        }
    }

    fn start_open<S: Copy + Eq + Hash>(
        &self,
        exchanges: &mut ExchangeMap<S>,
        guard: &PeerGuard,
        exchange_id: ExchangeId,
        stream_id: S,
        request: StaticRequest,
        jobs: &mut JobQueues,
        now: Instant,
    ) {
        let Some(exchange) = exchanges.get_mut(&stream_id) else {
            return;
        };
        let arrival = self.arrive(AskTest::Open, exchange_id, guard, jobs, now, |shared, ip| {
            shared.try_acquire_file(ip)
        });
        match arrival {
            Ok(file_guard) => {
                exchange.body_flow = BodyFlow::InFlight(None);
                jobs.pending.push_back(Job::Disk(DiskRequest::Open {
                    exchange_id,
                    request,
                    guard: file_guard,
                }));
            }
            Err(ticket) => exchange.body_flow = BodyFlow::PausedOpen(request, ticket),
        }
    }

    /// A `STREAM` reads its share first, so a full share answers `Busy` at once whatever its address holds.
    fn start_upstream<S: Copy + Eq + Hash>(
        &self,
        exchanges: &mut ExchangeMap<S>,
        guard: &PeerGuard,
        exchange_id: ExchangeId,
        stream_id: S,
        start: Box<ReadyUpstreamRequest>,
        jobs: &mut JobQueues,
        now: Instant,
    ) -> bool {
        let Some(exchange) = exchanges.get_mut(&stream_id) else {
            return false;
        };
        let is_stream = start.call.op == CallOp::Stream;
        if is_stream && guard.is_stream_share_full() {
            jobs.shared.record_busy(BusyReason::StreamShare, now);
            exchange.answer_gate(TRANSPORT_ERR_BUSY);
            return true;
        }
        let test = AskTest::Upstream { is_stream };
        let arrival = self.arrive(test, exchange_id, guard, jobs, now, |shared, ip| {
            shared.try_acquire_upstream_socket(ip, is_stream)
        });
        match arrival {
            Ok(Some(slot)) => {
                exchange.body_flow = BodyFlow::Upstream(jobs.upstreams.open(*start, exchange_id, slot, now));
                false
            }
            Ok(None) => {
                jobs.shared.record_busy(BusyReason::StreamShare, now);
                exchange.answer_gate(TRANSPORT_ERR_BUSY);
                true
            }
            Err(ticket) => {
                exchange.body_flow = BodyFlow::PausedUpstream {
                    start,
                    deadline: now + UPSTREAM_TIMEOUT,
                    ticket,
                };
                false
            }
        }
    }
}

/// Tries an ask that waits in a line on both scopes, the pre-check that only reads and then the chain of compare and
/// swap, as its arrival does.
pub(super) fn try_pass(
    shared: &Arc<SharedLimits>,
    test: &AskTest,
    ip: Option<&Arc<IpCounters>>,
) -> Result<GatePass, Refusal> {
    try_take_grant(shared, test, ip).map(|kind| shared.create_pass(kind, ip.cloned()))
}

pub(super) fn try_take_grant(
    shared: &SharedLimits,
    test: &AskTest,
    ip: Option<&Arc<IpCounters>>,
) -> Result<GrantKind, Refusal> {
    match test {
        AskTest::Read => shared.passes_memory_gates(ip).map(|()| GrantKind::Read),
        AskTest::Open => shared.try_take_file(ip).map(|()| GrantKind::File),
        AskTest::Start(bound) => {
            let bound = bound.bytes();
            shared.try_take_router_job(ip, bound).map(|()| GrantKind::Job { bound })
        }
        AskTest::Upstream { is_stream } => shared.try_take_upstream_socket(ip, *is_stream),
        AskTest::Body { need } => shared.try_take_body(ip, *need).map(|()| GrantKind::Body { len: *need }),
    }
}
