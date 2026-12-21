//! Shared cross-worker connection, per-IP, open-file, router job, upstream socket, and memory limits with log summaries.
//! An ask without room waits in the line of its gate, the TCP request credit pauses at the full counter, and IPs are
//! admitted only after handshake.
#![forbid(unsafe_code)]

pub(crate) mod clock;
mod line;
pub(crate) mod pace;

use std::cmp::Reverse;
use std::collections::HashMap;
use std::fmt;
use std::fmt::Write as _;
use std::hash::{BuildHasher, RandomState};
use std::io;
use std::mem;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};
use std::time::{Duration, Instant};

use nak_abi::wire::{MAX_SQE_SEND_BYTES_PER_FRAME, MUX_INITIAL_REQ_STREAM_CREDIT, MUX_MAX_STREAMS};
use nak_transport::MAX_SERVER_SEND_WINDOW;

use crate::core::{Ask, ExchangeId, Gate, PerGate};
use crate::startup::{
    SECS_PER_DAY, ServerLimits, ServerSizing, first_expiry_warning_secs, format_count, format_expiry_warning,
};
use crate::static_files::STATIC_CHUNK_BYTES;
use crate::sync::{Waker, ignore_poison};

use clock::Clock;
use line::GateLine;

pub(crate) const RETRY_THRESHOLD: usize = 128;
pub(crate) const HANDSHAKE_WINDOW: Duration = Duration::from_secs(10);
pub(crate) const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
pub(crate) const HEADER_TIMEOUT: Duration = Duration::from_secs(10);
pub(crate) const BODY_TIMEOUT: Duration = Duration::from_secs(60);
pub(crate) const UPSTREAM_TIMEOUT: Duration = Duration::from_secs(60);
pub(crate) const REJECTION_SUMMARY_INTERVAL: Duration = Duration::from_secs(60);
pub(crate) const MIN_IP_MEMORY: usize = MAX_SQE_SEND_BYTES_PER_FRAME as usize + STATIC_CHUNK_BYTES;
const MAX_EXPIRY_POLL_SECS: u64 = 365 * SECS_PER_DAY;
const MAX_FAILURES_PER_KIND: usize = 8;
const REJECTION_COUNT: usize = 8;
/// Addresses that one I/O thread counts between two summaries.
const MAX_REJECTED_IPS: usize = 1024;
const MAX_NAMED_IPS: usize = 3;
/// Minimum share (one eighth of total rejections) required to list an address, suppressing distributed floods.
const NAMED_IP_DIVISOR: u64 = 8;
const BUSY_COUNT: usize = 3;
const GATE_TIMEOUT_COUNT: usize = 2;
const IP_SHARDS: usize = 64;
const TRACKED_IPS_PER_CONNECTION: usize = 4;
const MIN_TRACKED_IPS: usize = 1024;
const STREAM_SHARE_DIVISOR: usize = 8;
/// The part of `max_memory_bytes` that the windows of request halves open without an upload reservation take, one
/// eighth, and the counter of the server takes the rest.
const REQUEST_WINDOW_DIVISOR: usize = 8;
const WORKER_BITS: usize = 64;
const NO_WORKER: usize = usize::MAX;

#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum IpKey {
    V4(u32),
    V6Prefix(u64),
}

impl IpKey {
    // @SECURITY Canonicalize IPv4-mapped IPv6 addresses first so dual-stack IPv4 peers bucket by /32 outside the zero /56
    pub(crate) fn from_ip(ip: IpAddr) -> Self {
        match ip.to_canonical() {
            IpAddr::V4(v4) => Self::V4(u32::from_be_bytes(v4.octets())),
            IpAddr::V6(v6) => {
                let [a, b, c, d, e, f, g, ..] = v6.octets();
                Self::V6Prefix(u64::from_be_bytes([a, b, c, d, e, f, g, 0]))
            }
        }
    }
}

impl fmt::Display for IpKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::V4(bits) => write!(f, "{}", Ipv4Addr::from(bits)),
            Self::V6Prefix(bits) => write!(f, "{}/56", Ipv6Addr::from(u128::from(bits) << 64)),
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum RejectionReason {
    PerIpMemory = 0,
    MaxConnections = 1,
    PerIpConnections = 2,
    PerIpHandshakes = 3,
    HandshakeTimeout = 4,
    HeaderTimeout = 5,
    TlsOrAlpn = 6,
    ProtocolError = 7,
}

impl RejectionReason {
    const ALL: [Self; REJECTION_COUNT] = [
        Self::PerIpMemory,
        Self::MaxConnections,
        Self::PerIpConnections,
        Self::PerIpHandshakes,
        Self::HandshakeTimeout,
        Self::HeaderTimeout,
        Self::TlsOrAlpn,
        Self::ProtocolError,
    ];

    const fn label(self) -> &'static str {
        match self {
            Self::PerIpMemory => "per_ip_memory",
            Self::MaxConnections => "max_connections",
            Self::PerIpConnections => "per_ip_connections",
            Self::PerIpHandshakes => "per_ip_handshakes",
            Self::HandshakeTimeout => "handshake_timeout",
            Self::HeaderTimeout => "header_timeout",
            Self::TlsOrAlpn => "tls_or_alpn",
            Self::ProtocolError => "protocol_error",
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum BusyReason {
    Body = 0,
    StreamShare = 1,
    RequestWindow = 2,
}

impl BusyReason {
    const ALL: [Self; BUSY_COUNT] = [Self::Body, Self::StreamShare, Self::RequestWindow];

    const fn label(self) -> &'static str {
        match self {
            Self::Body => "body",
            Self::StreamShare => "stream_share",
            Self::RequestWindow => "request_window",
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum FailureKind {
    Panic,
    Oversized,
    Retry,
    File,
    Upstream,
}

pub(crate) enum QuicDecision {
    Accept(PeerGuard),
    Retry,
    Refuse(RejectionReason),
    Ignore(RejectionReason),
}

/// What the first Initial of a QUIC connection proves about its source address.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum AddressValidation {
    /// A cold Initial, whose source address may be spoofed.
    Unvalidated,
    /// A `NEW_TOKEN` that an earlier connection of the address banked.
    Token,
    /// The token of a `Retry` that this server sent to the address for this connection.
    Retry,
}

pub(crate) enum GatePass {
    Read,
    File(OpenFileGuard),
    Job(RouterJobSlot),
    Socket(UpstreamSlot),
    Body(MemoryGuard),
    StreamShareFull,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum GrantKind {
    Read,
    File,
    Job { bound: usize },
    Socket,
    Body { len: usize },
    StreamShareFull,
}

/// A pass that the walk of another thread took for an ask, held in the mailbox of the thread of the ask. It keeps
/// the counters of its address and no `Arc<SharedLimits>`, since a guard held inside `SharedLimits` would keep it
/// alive past shut down.
pub(crate) struct Grant {
    pub(crate) id: AskId,
    pub(crate) exchange_id: ExchangeId,
    pub(crate) kind: GrantKind,
    pub(crate) ip_counters: Option<Arc<IpCounters>>,
}

/// The scope that refused an ask, the share of its address or the room of the server. An ask that both refuse reads
/// `Address`, since it waits in the line of its address.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum Refusal {
    Address,
    Server,
}

#[rustfmt::skip]
pub(crate) struct IpCounters {
    pub(crate) key : IpKey,
    request_windows : AtomicUsize,
    memory          : AtomicUsize,
    waiting         : AtomicUsize,
    slots           : SlotCounts,
    waiting_workers : AtomicU64,
    parked_asks     : AtomicUsize,
    flagged_gates   : AtomicU8,
    idle_waiters    : AtomicUsize,
    clock           : Clock,
}

impl IpCounters {
    fn new(key: IpKey) -> Self {
        Self {
            key,
            request_windows: AtomicUsize::new(0),
            memory: AtomicUsize::new(0),
            waiting: AtomicUsize::new(0),
            slots: SlotCounts::default(),
            waiting_workers: AtomicU64::new(0),
            parked_asks: AtomicUsize::new(0),
            flagged_gates: AtomicU8::new(0),
            idle_waiters: AtomicUsize::new(0),
            clock: Clock::new(),
        }
    }
}

/// The counts of the gates that hold a slot, the router jobs, the open files and the upstream sockets, of one address
/// or of the server.
#[derive(Default)]
struct SlotCounts {
    router_jobs: AtomicUsize,
    files: AtomicUsize,
    upstream_sockets: AtomicUsize,
}

impl SlotCounts {
    fn find_count(&self, gate: Gate) -> Option<&AtomicUsize> {
        match gate {
            Gate::Start => Some(&self.router_jobs),
            Gate::Open => Some(&self.files),
            Gate::Upstream => Some(&self.upstream_sockets),
            Gate::Read | Gate::Body => None,
        }
    }
}

/// The caps of the two memory rules, the fit of a request body and the rule of the gates, over the counters of a
/// server, kept apart from the counters so a walk over a small model reads the same checks.
#[derive(Copy, Clone, Debug)]
pub(crate) struct MemoryRules {
    pub(crate) cap: usize,
    pub(crate) ip_cap: usize,
    pub(crate) waiting_bound: usize,
}

impl MemoryRules {
    /// Floors the IP share and the bound of waiting bytes at `floor`, one request body of the largest size and one
    /// static chunk, so an honest upload with its head passes on an idle server whose cap holds it.
    pub(crate) fn new(cap: usize, scaled_ip_cap: usize, floor: usize) -> Self {
        let floor = floor.min(cap);
        Self {
            cap,
            ip_cap: scaled_ip_cap.max(floor),
            waiting_bound: (cap / 2).max(floor),
        }
    }

    /// A request of `len` bytes, its charged head with its body, that the server does not admit in any state.
    pub(crate) fn is_request_too_large(&self, len: usize) -> bool {
        len > self.waiting_bound || len > self.cap || len > self.ip_cap
    }

    /// The bytes that an ask of `need` at `gate` waits for on the server. A head of `Start` whose bound is half of the
    /// cap or more passes on the plain gate while the server runs no job, so its need reads 0 there.
    pub(crate) fn calculate_server_need(&self, gate: Gate, need: usize) -> usize {
        match gate {
            Gate::Start if need < self.cap / 2 => need,
            Gate::Body => need,
            Gate::Read | Gate::Open | Gate::Upstream | Gate::Start => 0,
        }
    }

    /// The value under which the gated bytes of a release let a head of `need` bytes at `gate` pass on the server.
    fn calculate_gate_wake_below(&self, gate: Gate, need: usize) -> usize {
        self.cap.saturating_sub(self.calculate_server_need(gate, need))
    }

    fn fits_waiting(&self, waiting: usize, len: usize) -> bool {
        waiting.saturating_add(len) <= self.waiting_bound
    }

    fn fits_global(&self, used: usize, len: usize) -> bool {
        used.saturating_add(len) <= self.cap
    }

    fn fits_ip(&self, ip_used: usize, len: usize) -> bool {
        ip_used.saturating_add(len) <= self.ip_cap
    }
}

/// The rule of the gates on one scope. The waiting requests count in `used`, and the gate leaves room for them up to
/// half of `cap`, so a closed gate means that half of the cap or more is memory past the gates.
pub(crate) fn is_gate_open(used: usize, waiting: usize, cap: usize) -> bool {
    calculate_gated(used, waiting, cap) < cap
}

/// The pass of a router job on one scope, which reserves the reply bound of its route. A bound of half the scope or
/// more passes on the plain gate while the scope does not run a job, so a cap under two of the largest replies runs one.
pub(crate) fn job_passes(used: usize, waiting: usize, cap: usize, bound: usize, is_idle: bool) -> bool {
    is_gate_open(used, waiting, cap)
        && (is_gate_open(used.saturating_add(bound), waiting, cap) || (bound >= cap / 2 && is_idle))
}

pub(crate) fn fits_router_reserved(reserved: usize, bound: usize, cap: usize) -> bool {
    reserved == 0 || reserved.saturating_add(bound) <= cap / 2
}

/// Splits `max_memory_bytes` between the windows of request halves open without an upload reservation and the cap of
/// the counter.
// @SECURITY The windows hold unread bytes that the counter does not see, so they take one eighth of `max_memory_bytes`
// in slots of the initial window of a stream, one slot at the least, and the counter takes the rest
pub(crate) fn calculate_memory_split(max_memory_bytes: usize) -> MemorySplit {
    let window = MUX_INITIAL_REQ_STREAM_CREDIT as usize;
    let request_windows = (max_memory_bytes / REQUEST_WINDOW_DIVISOR / window).max(1);
    MemorySplit {
        request_windows,
        counter_cap: max_memory_bytes.saturating_sub(request_windows * window),
    }
}

/// The slots of the request windows of a server and the cap of its counter, which together take its `max_memory_bytes`.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) struct MemorySplit {
    pub(crate) request_windows: usize,
    pub(crate) counter_cap: usize,
}

#[rustfmt::skip]
pub(crate) struct SharedLimits {
    limits                 : ServerLimits,
    rules                  : MemoryRules,
    max_links              : usize,
    max_open_files         : usize,
    max_router_jobs        : usize,
    max_upstream_sockets   : usize,
    ip_file_cap            : usize,
    ip_upstream_cap        : usize,
    ip_request_window_cap  : usize,
    max_request_windows    : usize,
    max_send_window        : u64,
    max_ip_shard_entries   : usize,
    not_after              : u64,
    started                : Instant,

    memory_used            : AtomicUsize,
    waiting_request_bytes  : AtomicUsize,
    active_connections     : AtomicUsize,
    active_links           : AtomicUsize,
    half_open_quic         : AtomicUsize,
    slots                  : SlotCounts,
    router_reserved_bytes  : AtomicUsize,
    request_windows        : AtomicUsize,
    lines                  : PerGate<CacheAligned<ServerLine>>,
    active_heads           : AtomicU8,

    server_clock           : Clock,
    waiting_clock          : Clock,
    clock_book             : Mutex<ClockBook>,
    has_running_clock      : AtomicBool,
    clock_epoch            : AtomicU64,

    credit_waiting_workers : AtomicU64,
    worker_waits           : Box<[CacheAligned<WorkerWaits>]>,
    wakers                 : OnceLock<Vec<Arc<Waker>>>,

    summary_armed          : AtomicBool,
    rejections             : Box<[CacheAligned<Mutex<WorkerRejections>>]>,
    served_totals          : Box<[CacheAligned<ServedTotals>]>,
    accept_pauses          : AtomicU64,
    last_accept_error      : AtomicI32,
    failures               : Mutex<Failures>,
    busy                   : [AtomicU64; BUSY_COUNT],
    reset_replies          : AtomicU64,
    reset_bodies           : AtomicU64,
    wire_version_refusals  : AtomicU64,
    skipped_request_lines  : AtomicU64,
    gate_timeouts          : [AtomicU64; GATE_TIMEOUT_COUNT],
    queued                 : PerGate<AtomicU64>,
    bound_rises            : Mutex<Vec<BoundRise>>,

    ip_hasher              : RandomState,
    per_ip                 : [CacheAligned<Mutex<HashMap<IpKey, IpEntry>>>; IP_SHARDS],

    housekeeping           : Mutex<Housekeeping>,

    #[cfg(test)]
    wake_counts            : Box<[AtomicUsize]>,
}

impl SharedLimits {
    pub(crate) fn new(limits: ServerLimits, sizing: &ServerSizing, not_after: u64, startup_secs: u64) -> Arc<Self> {
        // @SECURITY Scale per-IP memory, request window, file and upstream socket shares by the share of an address in
        // the sizing, flooring memory at one full request body plus one static chunk so a single stream cannot stall on
        // the share of its IP, and the windows at those of one connection
        let share = sizing.address_share;
        let split = calculate_memory_split(limits.max_memory_bytes);
        let max_request_windows = split.request_windows;
        let ip_request_window_cap = (share.calculate_part(max_request_windows))
            .max(MUX_MAX_STREAMS)
            .min(max_request_windows);
        let scaled_memory = share.calculate_part(split.counter_cap).min(split.counter_cap);
        let rules = MemoryRules::new(split.counter_cap, scaled_memory, MIN_IP_MEMORY);
        let ip_file_cap = share.calculate_part(sizing.max_open_files).max(1);
        let ip_upstream_cap = share.calculate_part(sizing.max_upstream_sockets).max(1);
        // @SECURITY The replies a connection holds unacknowledged stay within half the share of its address
        let max_send_window = ((rules.ip_cap / 2) as u64).min(MAX_SERVER_SEND_WINDOW);
        let tracked_ips = limits
            .max_connections
            .saturating_mul(TRACKED_IPS_PER_CONNECTION)
            .max(MIN_TRACKED_IPS);

        let warn_from = first_expiry_warning_secs(not_after);
        let next_expiry_warning_secs = if startup_secs >= warn_from {
            startup_secs.saturating_add(SECS_PER_DAY)
        } else {
            warn_from
        };
        Arc::new(Self {
            limits,
            rules,
            max_links: sizing.max_links,
            max_open_files: sizing.max_open_files,
            max_router_jobs: sizing.max_router_jobs,
            max_upstream_sockets: sizing.max_upstream_sockets,
            ip_file_cap,
            ip_upstream_cap,
            ip_request_window_cap,
            max_request_windows,
            max_send_window,
            max_ip_shard_entries: tracked_ips.div_ceil(IP_SHARDS),
            not_after,
            started: Instant::now(),
            memory_used: AtomicUsize::new(0),
            waiting_request_bytes: AtomicUsize::new(0),
            active_connections: AtomicUsize::new(0),
            active_links: AtomicUsize::new(0),
            half_open_quic: AtomicUsize::new(0),
            slots: SlotCounts::default(),
            router_reserved_bytes: AtomicUsize::new(0),
            request_windows: AtomicUsize::new(0),
            lines: PerGate::from_fn(|_| CacheAligned(ServerLine::new(tracked_ips))),
            active_heads: AtomicU8::new(0),
            server_clock: Clock::new(),
            waiting_clock: Clock::new(),
            clock_book: Mutex::new(ClockBook {
                stepped_window: 0,
                ip_clocks: Vec::new(),
            }),
            has_running_clock: AtomicBool::new(false),
            clock_epoch: AtomicU64::new(0),
            credit_waiting_workers: AtomicU64::new(0),
            worker_waits: (0..sizing.io_workers)
                .map(|_| CacheAligned(WorkerWaits::new()))
                .collect(),
            wakers: OnceLock::new(),
            summary_armed: AtomicBool::new(false),
            rejections: (0..sizing.io_workers).map(|_| CacheAligned::default()).collect(),
            served_totals: (0..sizing.io_workers).map(|_| CacheAligned::default()).collect(),
            accept_pauses: AtomicU64::new(0),
            last_accept_error: AtomicI32::new(0),
            failures: Mutex::new(Failures::default()),
            busy: std::array::from_fn(|_| AtomicU64::new(0)),
            reset_replies: AtomicU64::new(0),
            reset_bodies: AtomicU64::new(0),
            wire_version_refusals: AtomicU64::new(0),
            skipped_request_lines: AtomicU64::new(0),
            gate_timeouts: Default::default(),
            queued: PerGate::from_fn(|_| AtomicU64::new(0)),
            bound_rises: Mutex::new(Vec::new()),
            ip_hasher: RandomState::new(),
            per_ip: std::array::from_fn(|_| CacheAligned(Mutex::new(HashMap::new()))),
            housekeeping: Mutex::new(Housekeeping {
                next_summary_at: None,
                last_summary_at: None,
                is_immediate: false,
                last_ip_sweep_at: None,
                next_expiry_warning_secs,
            }),
            #[cfg(test)]
            wake_counts: (0..sizing.io_workers).map(|_| AtomicUsize::new(0)).collect(),
        })
    }

    pub(crate) fn register_wakers(&self, wakers: Vec<Arc<Waker>>) {
        let _ = self.wakers.set(wakers);
    }

    pub(crate) fn wake_all_workers(&self) {
        for waker in self.wakers.get().into_iter().flatten() {
            let _ = waker.wake();
        }
    }

    pub(crate) fn started(&self) -> Instant {
        self.started
    }

    pub(crate) fn rules(&self) -> MemoryRules {
        self.rules
    }

    pub(crate) fn max_send_window(&self) -> u64 {
        self.max_send_window
    }

    pub(crate) fn has_running_clock(&self) -> bool {
        self.has_running_clock.load(Ordering::SeqCst)
    }

    pub(crate) fn clock_epoch(&self) -> u64 {
        self.clock_epoch.load(Ordering::SeqCst)
    }

    /// Steps every clock into `window` once, under the lock of `clock_book`. A thread that reaches the lock after the
    /// step of `window` returns there, so no thread reads a level of the window before while the step runs.
    pub(crate) fn step_clocks(&self, window: u64) {
        let mut book = self.lock_clock_book();
        self.step_book(&mut book, window);
    }

    /// Whether a clock of a scope of an exchange runs: the server, its address, and the waiting bytes for an upload.
    pub(crate) fn has_scope_clock(&self, ip: Option<&IpCounters>, is_upload: bool) -> bool {
        self.server_clock.is_running()
            || ip.is_some_and(|ip| ip.clock.is_running())
            || (is_upload && self.waiting_clock.is_running())
    }

    /// The level of a scope applies while an ask waits on it, so a waiter that a pass served drives no pass after it.
    pub(crate) fn calculate_pace_level(&self, ip: Option<&IpCounters>, is_upload: bool) -> u32 {
        let order = Ordering::SeqCst;
        let server = if Gate::ALL.into_iter().any(|gate| self.line_count(gate) > 0) {
            self.server_clock.active_level(self.memory_used.load(order))
        } else {
            0
        };
        let address = ip
            .filter(|ip| ip.parked_asks.load(order) > 0)
            .map_or(0, |ip| ip.clock.active_level(ip.memory.load(order)));
        let waiting = if is_upload && self.line_count(Gate::Body) > 0 {
            self.waiting_clock.active_level(self.waiting_request_bytes.load(order))
        } else {
            0
        };
        server.max(address).max(waiting)
    }

    pub(crate) fn is_over_memory_cap(&self) -> bool {
        self.memory_used.load(Ordering::SeqCst) >= self.rules.cap
    }

    /// Reads the whole counter on the global and per-IP scopes, the rule of the TCP request credit, which comes before
    /// the gates. The caller sets the bit of its thread on the mask of the scope that holds it before it reads again.
    pub(crate) fn should_pause_for_memory(&self, ip_counters: Option<&Arc<IpCounters>>) -> bool {
        self.is_over_memory_cap() || ip_counters.is_some_and(|ip| self.is_ip_over_memory(ip))
    }

    pub(crate) fn is_ip_over_memory(&self, ip: &IpCounters) -> bool {
        ip.memory.load(Ordering::SeqCst) >= self.rules.ip_cap
    }

    /// Reads the rule of the gates on the per-IP scope and then on the global scope, the rule of a static chunk read
    /// and of an upstream read.
    pub(crate) fn passes_memory_gates(&self, ip_counters: Option<&Arc<IpCounters>>) -> Result<(), Refusal> {
        self.find_refusal(Gate::Read, 0, ip_counters, Ordering::Relaxed)
            .map_or(Ok(()), Err)
    }

    /// Returns `true` once open streams fill their share (seven eighths of the server cap or IP share), leaving one
    /// eighth of the upstream sockets available for unary ops.
    pub(crate) fn is_stream_share_full(&self, ip_counters: Option<&Arc<IpCounters>>) -> bool {
        let cap = self.max_upstream_sockets;
        if self.slots.upstream_sockets.load(Ordering::SeqCst) >= cap - cap / STREAM_SHARE_DIVISOR {
            return true;
        }
        ip_counters.is_some_and(|ip| {
            let ip_cap = self.ip_upstream_cap;
            let share = (ip_cap - ip_cap / STREAM_SHARE_DIVISOR).max(MUX_MAX_STREAMS.min(ip_cap));
            ip.slots.upstream_sockets.load(Ordering::SeqCst) >= share
        })
    }

    pub(crate) fn try_acquire_upstream_socket(
        self: &Arc<Self>,
        ip_counters: Option<&Arc<IpCounters>>,
        is_stream: bool,
    ) -> Result<Option<UpstreamSlot>, Refusal> {
        let kind = self.try_take_upstream_socket(ip_counters, is_stream)?;
        Ok((kind == GrantKind::Socket).then(|| UpstreamSlot::new(self.clone(), ip_counters.cloned())))
    }

    /// A `STREAM` reads its share first, then every request reads the rule of the gates and the count of sockets of
    /// its IP and of the server, as a file open does.
    pub(crate) fn try_take_upstream_socket(
        &self,
        ip_counters: Option<&Arc<IpCounters>>,
        is_stream: bool,
    ) -> Result<GrantKind, Refusal> {
        if is_stream && self.is_stream_share_full(ip_counters) {
            return Ok(GrantKind::StreamShareFull);
        }
        if let Some(refusal) = self.find_refusal(Gate::Upstream, 0, ip_counters, Ordering::Relaxed) {
            return Err(refusal);
        }
        if let Some(ip) = ip_counters
            && !try_increment_bounded(&ip.slots.upstream_sockets, self.ip_upstream_cap)
        {
            return Err(Refusal::Address);
        }
        if !try_increment_bounded(&self.slots.upstream_sockets, self.max_upstream_sockets) {
            if let Some(ip) = ip_counters {
                self.restore_ip_count(&ip.slots.upstream_sockets, ip);
            }
            return Err(Refusal::Server);
        }
        Ok(GrantKind::Socket)
    }

    pub(crate) fn try_acquire_file(
        self: &Arc<Self>,
        ip_counters: Option<&Arc<IpCounters>>,
    ) -> Result<OpenFileGuard, Refusal> {
        self.try_take_file(ip_counters)?;
        Ok(OpenFileGuard::new(self.clone(), ip_counters.cloned()))
    }

    /// Takes one open static file slot under both the global and per-IP gates and open-file caps.
    pub(crate) fn try_take_file(&self, ip_counters: Option<&Arc<IpCounters>>) -> Result<(), Refusal> {
        if let Some(refusal) = self.find_refusal(Gate::Open, 0, ip_counters, Ordering::Relaxed) {
            return Err(refusal);
        }
        if let Some(ip) = ip_counters
            && !try_increment_bounded(&ip.slots.files, self.ip_file_cap)
        {
            return Err(Refusal::Address);
        }
        if !try_increment_bounded(&self.slots.files, self.max_open_files) {
            if let Some(ip) = ip_counters {
                self.restore_ip_count(&ip.slots.files, ip);
            }
            return Err(Refusal::Server);
        }
        Ok(())
    }

    pub(crate) fn try_acquire_router_job(
        self: &Arc<Self>,
        ip_counters: Option<&Arc<IpCounters>>,
        bound: usize,
    ) -> Result<RouterJobSlot, Refusal> {
        self.try_take_router_job(ip_counters, bound)?;
        Ok(RouterJobSlot::new(self.clone(), ip_counters.cloned(), bound))
    }

    pub(crate) fn try_take_router_job(
        &self,
        ip_counters: Option<&Arc<IpCounters>>,
        bound: usize,
    ) -> Result<(), Refusal> {
        debug_assert!(bound > 0);
        if let Some(refusal) = self.find_refusal(Gate::Start, bound, ip_counters, Ordering::Relaxed) {
            return Err(refusal);
        }
        self.try_take_router_job_counts(ip_counters, bound)
    }

    /// Charges `len` bytes of a request head without a refusal, counted as waiting until its job passes its gate.
    pub(crate) fn charge_waiting(self: &Arc<Self>, ip_counters: Option<&Arc<IpCounters>>, len: usize) -> MemoryGuard {
        self.add_waiting(len, ip_counters);
        self.add_memory(len, ip_counters);
        MemoryGuard::new(self.clone(), ip_counters.cloned(), len, len)
    }

    /// Reserves the need of a request with a body, `len` bytes of its charged head and its body, as waiting bytes in a
    /// new guard when they fit.
    pub(crate) fn try_acquire_body(
        self: &Arc<Self>,
        ip_counters: Option<&Arc<IpCounters>>,
        len: usize,
    ) -> Result<MemoryGuard, Refusal> {
        self.try_take_body(ip_counters, len)?;
        Ok(MemoryGuard::new(self.clone(), ip_counters.cloned(), len, len))
    }

    /// A pre-check that only reads comes first, so a refused request does not move a counter.
    pub(crate) fn try_take_body(&self, ip_counters: Option<&Arc<IpCounters>>, len: usize) -> Result<(), Refusal> {
        if let Some(refusal) = self.find_refusal(Gate::Body, len, ip_counters, Ordering::Relaxed) {
            return Err(refusal);
        }
        self.try_take_body_counts(ip_counters, len)
    }

    pub(crate) fn create_pass(self: &Arc<Self>, kind: GrantKind, ip_counters: Option<Arc<IpCounters>>) -> GatePass {
        match kind {
            GrantKind::Read => GatePass::Read,
            GrantKind::File => GatePass::File(OpenFileGuard::new(self.clone(), ip_counters)),
            GrantKind::Job { bound } => GatePass::Job(RouterJobSlot::new(self.clone(), ip_counters, bound)),
            GrantKind::Socket => GatePass::Socket(UpstreamSlot::new(self.clone(), ip_counters)),
            GrantKind::Body { len } => GatePass::Body(MemoryGuard::new(self.clone(), ip_counters, len, len)),
            GrantKind::StreamShareFull => GatePass::StreamShareFull,
        }
    }

    /// Reads whether an ask of `need` bytes at `gate` passes on the share of its address, the need being the bound of
    /// the route at `Start`, the charged head with its body at `Body`, and 0 at the other gates.
    pub(crate) fn has_ip_room(&self, gate: Gate, need: usize, ip: &IpCounters, order: Ordering) -> bool {
        self.has_ip_slot(gate, ip, order) && self.has_ip_memory_room(gate, need, ip, order)
    }

    /// Reads whether an ask of `need` bytes at `gate` passes on the server, the test of the head of a line.
    pub(crate) fn has_server_room(&self, gate: Gate, need: usize, order: Ordering) -> bool {
        self.has_server_slot(gate, need, order) && self.has_server_memory_room(gate, need, order)
    }

    /// The count of asks in the line of the server at `gate`, one load on the path of a server with free room.
    pub(crate) fn line_count(&self, gate: Gate) -> usize {
        self.lines[gate].0.count.load(Ordering::SeqCst)
    }

    #[expect(
        clippy::expect_used,
        reason = "a holder that panicked between its writes leaves the count of the line off its asks"
    )]
    pub(crate) fn lock_line(&self, gate: Gate) -> MutexGuard<'_, GateLine<Ask>> {
        self.lines[gate].0.line.lock().expect("server line poisoned")
    }

    /// Enters `ask` in the line of its gate with the need of its test and whether its address runs work at the gate,
    /// and installs the head when the head changed. Returns the `seq` of the ask, and wakes the thread of a head that
    /// passes already.
    pub(crate) fn enter_line(&self, ask: Ask) -> u64 {
        let gate = ask.test.gate();
        let need = ask.test.read_need();
        let key = ask.id.key;
        let (seq, passing) = {
            let mut line = self.lock_line(gate);
            let head = line.head().map(|head| head.seq);
            let seq = line.enter(key, need, |ask| self.read_in_flight(gate, ask), ask);
            let changes_head = line.head().map(|head| head.seq) != head;
            (seq, self.publish_line(gate, &line, changes_head))
        };
        if let Some(worker) = passing {
            self.wake_worker(worker);
        }
        seq
    }

    /// Whether the address of `ask` runs work at `gate`, read under the lock of the line of `gate` for the front ask
    /// of the address.
    pub(crate) fn read_in_flight(&self, gate: Gate, ask: &Ask) -> bool {
        (ask.ip_counters.as_deref()).is_some_and(|ip| self.tag_in_flight(gate, ip))
    }

    /// Whether the front ask of `ip` that the caller tags under the lock of the line of `gate` orders as an address
    /// with running work. The bit of the gate goes up before the count is read again, so a release that drops the count
    /// to 0 after that read finds the bit and clears the flag, and a release before it leaves the read at 0.
    pub(crate) fn tag_in_flight(&self, gate: Gate, ip: &IpCounters) -> bool {
        let Some(count) = ip.slots.find_count(gate) else {
            return false;
        };
        if count.load(Ordering::SeqCst) == 0 {
            return false;
        }
        let bit = gate_bit(gate);
        ip.flagged_gates.fetch_or(bit, Ordering::SeqCst);
        if count.load(Ordering::SeqCst) > 0 {
            return true;
        }
        ip.flagged_gates.fetch_and(!bit, Ordering::SeqCst);
        false
    }

    /// Clears the flag of the front ask of `ip` in `line`, locked by the caller, when the bit of `gate` is up and the
    /// address runs no work at the gate. Returns whether the head changed.
    pub(crate) fn clear_stale_flag(&self, line: &mut GateLine<Ask>, gate: Gate, ip: &IpCounters) -> bool {
        let bit = gate_bit(gate);
        if ip.flagged_gates.load(Ordering::SeqCst) & bit == 0 {
            return false;
        }
        if ip
            .slots
            .find_count(gate)
            .is_some_and(|count| count.load(Ordering::SeqCst) > 0)
        {
            return false;
        }
        ip.flagged_gates.fetch_and(!bit, Ordering::SeqCst);
        line.clear_in_flight(ip.key)
    }

    /// Clears a flag that the front ask of `ip` in the line of `gate` keeps from work that ended, after the count of the
    /// address at the gate dropped, and installs the head when it changed.
    pub(crate) fn settle_in_flight(&self, gate: Gate, ip: Option<&IpCounters>) {
        let Some(ip) = ip else {
            return;
        };
        if ip.flagged_gates.load(Ordering::SeqCst) & gate_bit(gate) == 0 {
            return;
        }
        let passing = {
            let mut line = self.lock_line(gate);
            if self.clear_stale_flag(&mut line, gate, ip) {
                self.install_head(gate, &line)
            } else {
                None
            }
        };
        if let Some(worker) = passing {
            self.wake_worker(worker);
        }
    }

    /// Raises the count of asks of `ip` that wait for the address to go idle when an ask of `need` at `gate` passes
    /// there only while the address runs no job, and returns whether it did.
    pub(crate) fn try_raise_idle_waiters(&self, gate: Gate, need: usize, ip: &IpCounters) -> bool {
        if !self.needs_idle_address(gate, need) {
            return false;
        }
        ip.idle_waiters.fetch_add(1, Ordering::SeqCst);
        true
    }

    pub(crate) fn needs_idle_address(&self, gate: Gate, need: usize) -> bool {
        gate == Gate::Start && need >= self.rules.ip_cap / 2
    }

    pub(crate) fn has_idle_waiters(&self, ip: &IpCounters) -> bool {
        ip.idle_waiters.load(Ordering::SeqCst) > 0
    }

    pub(crate) fn drop_idle_waiter(&self, ip: &IpCounters) {
        if ip.idle_waiters.fetch_sub(1, Ordering::SeqCst) == 1 {
            self.wake_address(ip);
        }
    }

    /// Stores the head of `line` for the releases under its lock. It stores its thread, its wake values and the bit of
    /// its gate in this order, then reads its test once more. Returns the thread of a head that passes already, which a
    /// release between the stores and the read would have woken. An empty line clears the bit and the thread. A head
    /// whose slot is taken stores a memory value of 0, so the drop of a slot wakes it and a release of memory does not,
    /// and after the bit it reads its slot once more and stores its memory value when the slot freed in between.
    pub(crate) fn install_head(&self, gate: Gate, line: &GateLine<Ask>) -> Option<usize> {
        self.install_head_around(gate, line, || {})
    }

    /// The body of `install_head`, with `between` run after the stores and before the bit, where a release reads no
    /// head. After the bit it reads the need and the slot again, since a job can raise the bound of a route and drop
    /// its slot before the bit.
    pub(crate) fn install_head_around(
        &self,
        gate: Gate,
        line: &GateLine<Ask>,
        between: impl FnOnce(),
    ) -> Option<usize> {
        let server_line = &self.lines[gate].0;
        let bit = gate_bit(gate);
        server_line.count.store(line.len(), Ordering::SeqCst);
        let Some(head) = line.head() else {
            self.active_heads.fetch_and(!bit, Ordering::SeqCst);
            server_line.head_worker.store(NO_WORKER, Ordering::SeqCst);
            return None;
        };
        let ask = &head.payload;
        let need = ask.test.read_need();
        server_line.head_worker.store(ask.worker, Ordering::SeqCst);
        let mut has_slot = true;
        if gate == Gate::Body {
            let rules = self.rules;
            server_line
                .memory_wake_below
                .store(calculate_wake_below(rules.cap, need), Ordering::SeqCst);
            server_line
                .waiting_wake_below
                .store(calculate_wake_below(rules.waiting_bound, need), Ordering::SeqCst);
        } else {
            has_slot = self.has_server_slot(gate, need, Ordering::SeqCst);
            let wake_below = if has_slot {
                self.rules.calculate_gate_wake_below(gate, need)
            } else {
                0
            };
            server_line.gate_wake_below.store(wake_below, Ordering::SeqCst);
        }
        between();
        self.active_heads.fetch_or(bit, Ordering::SeqCst);
        let need = if gate == Gate::Body {
            need
        } else {
            let read = ask.test.read_need();
            let has_slot_now = self.has_server_slot(gate, read, Ordering::SeqCst);
            if read != need || has_slot_now != has_slot {
                let wake_below = if has_slot_now {
                    self.rules.calculate_gate_wake_below(gate, read)
                } else {
                    0
                };
                server_line.gate_wake_below.store(wake_below, Ordering::SeqCst);
            }
            read
        };
        self.has_server_room(gate, need, Ordering::SeqCst).then_some(ask.worker)
    }

    /// The thread of the head of the line at `gate`, `usize::MAX` for an empty line.
    pub(crate) fn head_worker(&self, gate: Gate) -> usize {
        self.lines[gate].0.head_worker.load(Ordering::SeqCst)
    }

    /// Whether the head of the line at `gate` waits for a wake with its bit set.
    pub(crate) fn is_head_active(&self, gate: Gate) -> bool {
        self.active_heads.load(Ordering::SeqCst) & gate_bit(gate) != 0
    }

    /// Reads the test of the head of the line at `gate` on the server, the second check at a boundary of `G`, and
    /// returns its thread when it passes. With the `demand` of the aged asks of this thread it asserts the clock of
    /// its scope before it returns, also beside a passing head while the demand does not fit.
    pub(crate) fn check_head(&self, gate: Gate, window: u64, demand: Option<usize>) -> Option<usize> {
        let (worker, need) = {
            let line = self.lock_line(gate);
            let ask = &line.head()?.payload;
            (ask.worker, ask.test.read_need())
        };
        let order = Ordering::SeqCst;
        let has_slot = self.has_server_slot(gate, need, order);
        let passes = has_slot && self.has_server_memory_room(gate, need, order);
        if has_slot && let Some(demand) = demand {
            self.assert_server(gate, need, demand, passes, window);
        }
        passes.then_some(worker)
    }

    /// Returns whether the ask held at its address has room there, read at every tick of its thread, since the bound
    /// of its route can rise past half the share with no release of the address after it. An ask without room that
    /// waited one window asserts the clock of its address.
    pub(crate) fn assert_address(
        &self,
        gate: Gate,
        need: usize,
        ip: &Arc<IpCounters>,
        window: u64,
        is_aged: bool,
    ) -> bool {
        let order = Ordering::SeqCst;
        if !self.has_ip_slot(gate, ip, order) {
            return false;
        }
        if self.has_ip_memory_room(gate, need, ip, order) {
            return true;
        }
        if !is_aged {
            return false;
        }
        let jobs = ip.slots.router_jobs.load(order);
        let ip_cap = self.rules.ip_cap;
        let (limit, demand) = if gate == Gate::Body {
            (ip_cap.saturating_add(1), need)
        } else {
            let need = match gate {
                Gate::Start if need < ip_cap / 2 || jobs > 0 => need,
                _ => 0,
            };
            if need >= ip_cap {
                return false;
            }
            let excess = ip.waiting.load(order).saturating_sub(ip_cap / 2);
            (ip_cap.saturating_add(excess), need)
        };
        self.assert_clock(&ip.clock, Some(ip), window, limit, demand, 0);
        false
    }

    pub(crate) fn wake_worker(&self, worker: usize) {
        #[cfg(test)]
        if let Some(count) = self.wake_counts.get(worker) {
            count.fetch_add(1, Ordering::SeqCst);
        }
        if let Some(waker) = self.wakers.get().and_then(|wakers| wakers.get(worker)) {
            let _ = waker.wake();
        }
    }

    /// A ticket of an ask that `worker` parked, counted among the parked asks of its thread until it drops.
    pub(crate) fn create_ticket(
        self: &Arc<Self>,
        worker: usize,
        id: AskId,
        place: TicketPlace,
        ip: Option<&Arc<IpCounters>>,
        now: Instant,
    ) -> LineTicket {
        self.waits(worker).parked[id.gate].fetch_add(1, Ordering::SeqCst);
        let mut ticket = LineTicket {
            shared: self.clone(),
            worker,
            id,
            place: TicketPlace::Left,
            ip: ip.cloned(),
            parked_at: now,
        };
        ticket.move_to(place);
        ticket
    }

    /// Sets the bit of `worker` on the mask of an address, before the test of the address is read once more.
    pub(crate) fn arm_address_wait(&self, ip: &IpCounters, worker: usize) {
        ip.waiting_workers
            .fetch_or(1 << (worker % WORKER_BITS), Ordering::SeqCst);
    }

    /// Sets the bit of `worker` on the mask of the credit pause, before `memory_used >= cap` is read once more.
    pub(crate) fn arm_credit_wait(&self, worker: usize) {
        self.credit_waiting_workers
            .fetch_or(1 << (worker % WORKER_BITS), Ordering::SeqCst);
    }

    /// Hands `key` to the list of ready addresses of `worker`, which its next resume serves.
    pub(crate) fn add_ready_address(&self, worker: usize, key: IpKey) {
        self.waits(worker).ready_keys.push(key);
    }

    /// Takes the addresses whose release woke `worker`.
    pub(crate) fn take_ready_addresses(&self, worker: usize) -> Vec<IpKey> {
        self.waits(worker).ready_keys.take()
    }

    /// Takes the asks that the tickets of `worker` dropped while they were held at their address.
    pub(crate) fn take_dropped_asks(&self, worker: usize) -> Vec<AskId> {
        self.waits(worker).dropped.take()
    }

    /// Leaves `grant` in the mailbox of `worker`, under the lock of the line of its gate and before the head of that
    /// line is installed, so the drop of the ticket of the ask finds it once the ask is out of the line.
    pub(crate) fn post_grant(&self, worker: usize, grant: Grant) {
        self.waits(worker).grants.push(grant);
    }

    pub(crate) fn take_grants(&self, worker: usize) -> Vec<Grant> {
        self.waits(worker).grants.take()
    }

    pub(crate) fn parked_count(&self, worker: usize, gate: Gate) -> usize {
        self.waits(worker).parked[gate].load(Ordering::SeqCst)
    }

    pub(crate) fn record_failure(&self, kind: FailureKind, subject: String, error: String, now: Instant) {
        ignore_poison(self.failures.lock()).record(kind, subject, error);
        self.arm_summary(now);
    }

    pub(crate) fn record_busy(&self, reason: BusyReason, now: Instant) {
        #[expect(clippy::indexing_slicing, reason = "busy holds one counter per BusyReason")]
        self.busy[reason as usize].fetch_add(1, Ordering::SeqCst);
        self.arm_summary(now);
    }

    pub(crate) fn record_wire_version_refusal(&self, now: Instant) {
        self.wire_version_refusals.fetch_add(1, Ordering::SeqCst);
        self.arm_summary(now);
    }

    pub(crate) fn record_skipped_request_line(&self, now: Instant) {
        self.skipped_request_lines.fetch_add(1, Ordering::SeqCst);
        self.arm_summary(now);
    }

    pub(crate) fn record_pace_reset(&self, is_upload: bool, now: Instant) {
        let resets = if is_upload {
            &self.reset_bodies
        } else {
            &self.reset_replies
        };
        resets.fetch_add(1, Ordering::SeqCst);
        self.arm_summary(now);
    }

    pub(crate) fn record_gate_timeouts(&self, sockets: usize, bodies: usize, now: Instant) {
        if sockets + bodies > 0 {
            for (counter, count) in self.gate_timeouts.iter().zip([sockets, bodies]) {
                counter.fetch_add(count as u64, Ordering::SeqCst);
            }
            self.arm_summary(now);
        }
    }

    pub(crate) fn record_queued(&self, gate: Gate, now: Instant) {
        self.queued[gate].fetch_add(1, Ordering::SeqCst);
        self.arm_summary(now);
    }

    pub(crate) fn record_upstream_failure(&self, address: String, error: String, now: Instant) {
        self.record_failure(FailureKind::Upstream, format!("upstream {address}"), error, now);
    }

    pub(crate) fn record_bound_rise(&self, slug: &str, op: &'static str, pattern: &str, bound: usize, now: Instant) {
        {
            let mut rises = ignore_poison(self.bound_rises.lock());
            let entry = rises
                .iter_mut()
                .find(|entry| &*entry.slug == slug && entry.op == op && &*entry.pattern == pattern);
            match entry {
                Some(entry) => entry.bound = entry.bound.max(bound),
                None => rises.push(BoundRise {
                    slug: slug.into(),
                    op,
                    pattern: pattern.into(),
                    bound,
                }),
            }
        }
        self.arm_summary(now);
    }

    pub(crate) fn admit_quic(
        self: &Arc<Self>,
        ip_key: IpKey,
        validation: AddressValidation,
        now: Instant,
    ) -> QuicDecision {
        let reject = |reason| match validation {
            AddressValidation::Unvalidated => QuicDecision::Ignore(reason),
            AddressValidation::Token | AddressValidation::Retry => QuicDecision::Refuse(reason),
        };
        if self.active_connections.load(Ordering::Relaxed) >= self.limits.max_connections {
            return reject(RejectionReason::MaxConnections);
        }
        // @SECURITY Keep `per_ip` read-only before handshake `Connected` for an Initial without a `Retry` so spoofed
        // Initials carrying harvested `NEW_TOKEN`s cannot consume a victim IP's connection slots or handshake budget
        if validation != AddressValidation::Retry
            && let Err(reason) = self.validate_ip_room(ip_key, now)
        {
            return reject(reason);
        }
        // @SECURITY Past `RETRY_THRESHOLD` half-open handshakes a cold Initial and a banked `NEW_TOKEN` get a `Retry`,
        // and an Initial that echoes it claims its address at once, so one address holds as many half-open handshakes
        // as its connection and handshake caps allow, inside one quarter of `max_connections`. The threshold stays at
        // half that quarter at the most, so the Initials without a `Retry` leave room for those that echo one
        let retried_cap = self.retried_cap();
        let half_open_cap = match validation {
            AddressValidation::Retry => retried_cap,
            AddressValidation::Unvalidated | AddressValidation::Token => RETRY_THRESHOLD.min(retried_cap / 2),
        };
        if !try_increment_bounded(&self.half_open_quic, half_open_cap) {
            return match validation {
                AddressValidation::Retry => reject(RejectionReason::MaxConnections),
                AddressValidation::Unvalidated | AddressValidation::Token => QuicDecision::Retry,
            };
        }
        if !try_increment_bounded(&self.active_connections, self.limits.max_connections) {
            self.half_open_quic.fetch_sub(1, Ordering::Relaxed);
            return reject(RejectionReason::MaxConnections);
        }
        let counters = match validation {
            AddressValidation::Retry => match self.try_take_ip(ip_key, now, true) {
                Ok(counters) => Some(counters),
                Err(reason) => {
                    self.half_open_quic.fetch_sub(1, Ordering::Relaxed);
                    self.active_connections.fetch_sub(1, Ordering::Relaxed);
                    return reject(reason);
                }
            },
            AddressValidation::Unvalidated | AddressValidation::Token => None,
        };
        QuicDecision::Accept(PeerGuard::new(self.clone(), counters, PeerKind::Quic))
    }

    pub(crate) fn retried_cap(&self) -> usize {
        (self.limits.max_connections / 4).max(1)
    }

    pub(crate) fn admit_tcp(self: &Arc<Self>, ip_key: IpKey, now: Instant) -> Result<PeerGuard, RejectionReason> {
        self.try_take_link()?;
        let counters = self.try_take_ip(ip_key, now, true).inspect_err(|_| {
            self.active_links.fetch_sub(1, Ordering::Relaxed);
            self.active_connections.fetch_sub(1, Ordering::Relaxed);
        })?;
        Ok(PeerGuard::new(self.clone(), Some(counters), PeerKind::Link))
    }

    /// Admits a socket of the gateway in front of a `Router` served as a backend under the caps of a TCP
    /// connection. Its guard does not claim an address, and each request binds the address that its gateway names.
    pub(crate) fn admit_gateway(self: &Arc<Self>) -> Result<PeerGuard, RejectionReason> {
        self.try_take_link()?;
        Ok(PeerGuard::new(self.clone(), None, PeerKind::Link))
    }

    /// Counts one rejection on the cache line of `worker`, so workers rejecting a flood do not share a written line.
    // @SECURITY Operators block addresses listed here, so `ip` must be proven by the peer and responsible for the
    // refusal. `max_connections` rejects whichever peer arrives next, and 0-RTT streams from a forged source address
    // can fill the memory share behind `per_ip_memory`, so both omit the address
    #[expect(
        clippy::indexing_slicing,
        reason = "rejections holds one row per I/O thread and one counter per RejectionReason"
    )]
    pub(crate) fn record_rejection(&self, worker: usize, reason: RejectionReason, ip: Option<IpKey>, now: Instant) {
        let names_ip = !matches!(reason, RejectionReason::MaxConnections | RejectionReason::PerIpMemory);
        {
            let mut rejections = ignore_poison(self.rejections[worker].0.lock());
            rejections.counts[reason as usize] += 1;
            if let Some(ip) = ip.filter(|_| names_ip)
                && (rejections.ips.len() < MAX_REJECTED_IPS || rejections.ips.contains_key(&ip))
            {
                *rejections.ips.entry(ip).or_default() += 1;
            }
        }
        self.arm_summary(now);
    }

    pub(crate) fn count_request(&self, worker: usize) {
        (self.served_totals(worker).requests).fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn count_sent_bytes(&self, worker: usize, len: usize) {
        (self.served_totals(worker).sent_bytes).fetch_add(len as u64, Ordering::Relaxed);
    }

    pub(crate) fn record_accept_pause(&self, error: &io::Error, now: Instant) {
        self.last_accept_error
            .store(error.raw_os_error().unwrap_or(0), Ordering::SeqCst);
        self.accept_pauses.fetch_add(1, Ordering::SeqCst);
        self.arm_summary(now);
    }

    pub(crate) fn find_next_housekeeping_at(&self, now: Instant, unix_secs: u64) -> Option<Instant> {
        let state = self.lock_housekeeping();
        let wait_secs = state
            .next_expiry_warning_secs
            .saturating_sub(unix_secs)
            .min(MAX_EXPIRY_POLL_SECS);
        let expiry_at = now.checked_add(Duration::from_secs(wait_secs));
        [state.next_summary_at, expiry_at].into_iter().flatten().min()
    }

    pub(crate) fn run_housekeeping(&self, now: Instant, unix_secs: u64) -> Vec<String> {
        let mut lines = Vec::new();
        let should_sweep_ips = {
            let mut state = self.lock_housekeeping();
            if state.next_summary_at.is_some_and(|at| now >= at) {
                lines = self.take_summary(&mut state, now);
            }
            if unix_secs >= state.next_expiry_warning_secs {
                lines.push(format_expiry_warning(self.not_after, unix_secs));
                state.next_expiry_warning_secs = unix_secs.saturating_add(SECS_PER_DAY);
            }
            let due = state
                .last_ip_sweep_at
                .is_none_or(|last| now.saturating_duration_since(last) >= REJECTION_SUMMARY_INTERVAL);
            if due {
                state.last_ip_sweep_at = Some(now);
            }
            due
        };
        if should_sweep_ips {
            for shard in &self.per_ip {
                sweep_expired_ips(&mut lock_ip_table(&shard.0), now);
            }
        }
        lines
    }

    pub(crate) fn take_pending_summary(&self, now: Instant) -> Vec<String> {
        self.take_summary(&mut self.lock_housekeeping(), now)
    }

    /// Formats a single line summarizing live server counters and waiting gates at `now`.
    pub(crate) fn format_status(&self, apps: usize, now: Instant) -> String {
        let order = Ordering::Relaxed;
        // TCP accept increments `active_links` before `active_connections`
        let links = self.active_links.load(order);
        let quic = self.active_connections.load(order).saturating_sub(links);
        let (requests, sent_bytes) = self.read_served_totals();
        let mut line = format!(
            "up {}, {}, {quic} QUIC and {links} TCP connections of {}, memory {} of {} MiB, {} of {} router jobs, \
             {} of {} open files, {} of {} upstream sockets, {}, {} MiB sent",
            format_uptime(now.saturating_duration_since(self.started).as_secs()),
            format_count(apps, "app"),
            self.limits.max_connections,
            self.memory_used.load(order) >> 20,
            self.rules.cap >> 20,
            self.slots.router_jobs.load(order),
            self.max_router_jobs,
            self.slots.files.load(order),
            self.max_open_files,
            self.slots.upstream_sockets.load(order),
            self.max_upstream_sockets,
            format_count(requests as usize, "request"),
            sent_bytes >> 20,
        );
        let mut separator = ", waiting: ";
        for gate in Gate::ALL {
            let parked: usize = (self.worker_waits.iter())
                .map(|waits| waits.0.parked[gate].load(order))
                .sum();
            if parked > 0 {
                let _ = write!(line, "{separator}{}={parked}", gate.label());
                separator = ", ";
            }
        }
        line
    }

    /// Sums total parsed requests and reply body bytes across all I/O threads since startup.
    pub(crate) fn read_served_totals(&self) -> (u64, u64) {
        self.served_totals
            .iter()
            .fold((0, 0), |(requests, sent_bytes), totals| {
                (
                    requests + totals.0.requests.load(Ordering::Relaxed),
                    sent_bytes + totals.0.sent_bytes.load(Ordering::Relaxed),
                )
            })
    }

    fn take_summary(&self, state: &mut Housekeeping, now: Instant) -> Vec<String> {
        state.next_summary_at = None;
        self.summary_armed.store(false, Ordering::SeqCst);
        let window = match state.last_summary_at {
            Some(last) if !state.is_immediate => {
                format!(" in last {}s", now.saturating_duration_since(last).as_secs().max(1))
            }
            _ => String::new(),
        };
        let mut lines = Vec::new();
        lines.extend(self.take_rejection_summary(&window));
        lines.extend(self.take_accept_pause_summary(&window));
        lines.extend(mem::take(&mut *ignore_poison(self.failures.lock())).format_lines(&window));
        lines.extend(self.take_busy_summary(&window));
        lines.extend(self.take_wire_version_summary(&window));
        lines.extend(self.take_pace_reset_summary(&window));
        lines.extend(self.take_gate_timeout_summary(&window));
        lines.extend(self.take_queued_summary(&window));
        lines.extend(self.take_bound_rise_summary());
        lines.extend(self.take_skipped_request_summary(&window));
        if !lines.is_empty() {
            state.last_summary_at = Some(now);
        }
        lines
    }

    #[expect(clippy::indexing_slicing, reason = "served_totals holds one row per I/O thread")]
    fn served_totals(&self, worker: usize) -> &ServedTotals {
        &self.served_totals[worker].0
    }

    /// Arms the first summary at `now` and the first one after 60 s of silence, and a rollup 60 s after the last
    /// summary inside them, so a flood prints one batch of lines a minute.
    fn arm_summary(&self, now: Instant) {
        if self.summary_armed.load(Ordering::SeqCst) {
            return;
        }
        let should_wake = {
            let mut state = self.lock_housekeeping();
            if state.next_summary_at.is_none() {
                let rollup_at = state
                    .last_summary_at
                    .map(|last| last + REJECTION_SUMMARY_INTERVAL)
                    .filter(|&at| at > now);
                state.is_immediate = rollup_at.is_none();
                state.next_summary_at = Some(rollup_at.unwrap_or(now));
                self.summary_armed.store(true, Ordering::SeqCst);
                true
            } else {
                false
            }
        };
        if should_wake && let Some(primary) = self.wakers.get().and_then(|wakers| wakers.first()) {
            let _ = primary.wake();
        }
    }

    fn take_rejection_summary(&self, window: &str) -> Option<String> {
        let mut counts = [0u64; REJECTION_COUNT];
        let mut ips: HashMap<IpKey, u64> = HashMap::new();
        for worker in &self.rejections {
            let WorkerRejections {
                counts: worker_counts,
                ips: worker_ips,
            } = mem::take(&mut *ignore_poison(worker.0.lock()));
            for (slot, count) in counts.iter_mut().zip(worker_counts) {
                *slot += count;
            }
            for (ip, count) in worker_ips {
                *ips.entry(ip).or_default() += count;
            }
        }
        let labels = RejectionReason::ALL.map(RejectionReason::label);
        let mut line = format_reason_line("rejected", "connection", window, &labels, &counts)?;
        let total: u64 = counts.iter().sum();
        let mut named: Vec<_> = (ips.into_iter())
            .filter(|(_, count)| count * NAMED_IP_DIVISOR >= total)
            .collect();
        named.sort_by_key(|&(ip, count)| (Reverse(count), ip));
        let mut separator = ", top: ";
        for (ip, count) in named.into_iter().take(MAX_NAMED_IPS) {
            let _ = write!(line, "{separator}{ip} ({count})");
            separator = ", ";
        }
        Some(line)
    }

    fn take_accept_pause_summary(&self, window: &str) -> Option<String> {
        let pauses = self.accept_pauses.swap(0, Ordering::SeqCst);
        if pauses == 0 {
            return None;
        }
        let mut line = format!(
            "warning: TCP accept paused {}{window}",
            format_count(pauses as usize, "time")
        );
        let code = self.last_accept_error.load(Ordering::SeqCst);
        if code != 0 {
            let _ = write!(line, ", last error: {}", io::Error::from_raw_os_error(code));
        }
        Some(line)
    }

    fn take_busy_summary(&self, window: &str) -> Option<String> {
        let counts = self.busy.each_ref().map(|counter| counter.swap(0, Ordering::SeqCst));
        let labels = BusyReason::ALL.map(BusyReason::label);
        format_reason_line("warning: returned Busy for", "request", window, &labels, &counts)
    }

    fn take_wire_version_summary(&self, window: &str) -> Option<String> {
        let count = self.wire_version_refusals.swap(0, Ordering::SeqCst);
        format_reason_line("refused", "request", window, &["wire_version"], &[count])
    }

    fn take_skipped_request_summary(&self, window: &str) -> Option<String> {
        let count = self.skipped_request_lines.swap(0, Ordering::SeqCst);
        (count > 0).then(|| format!("left out {}{window}", format_count(count as usize, "request line")))
    }

    fn take_pace_reset_summary(&self, window: &str) -> Option<String> {
        let counts = [&self.reset_replies, &self.reset_bodies].map(|resets| resets.swap(0, Ordering::SeqCst));
        format_reason_line("reset", "slow transfer", window, &["reply", "request_body"], &counts)
    }

    /// A line with one reason prints its label in brackets, and a line with both reasons counts each.
    fn take_gate_timeout_summary(&self, window: &str) -> Option<String> {
        let counts = self
            .gate_timeouts
            .each_ref()
            .map(|counter| counter.swap(0, Ordering::SeqCst));
        let reasons = ["upstream_socket_gate", "request_body"];
        let prefix = "warning: returned Timeout for";
        match counts {
            [0, 0] => None,
            [count, 0] | [0, count] => {
                let reason = if counts[0] == 0 { reasons[1] } else { reasons[0] };
                let requests = format_count(count as usize, "request");
                Some(format!("{prefix} {requests}{window} ({reason})"))
            }
            _ => format_reason_line(prefix, "request", window, &reasons, &counts),
        }
    }

    fn take_queued_summary(&self, window: &str) -> Option<String> {
        let counts = Gate::ALL.map(|gate| self.queued[gate].swap(0, Ordering::SeqCst));
        let labels = Gate::ALL.map(Gate::label);
        format_reason_line("queued", "operation", window, &labels, &counts)
    }

    fn take_bound_rise_summary(&self) -> Vec<String> {
        let rises = mem::take(&mut *ignore_poison(self.bound_rises.lock()));
        rises
            .into_iter()
            .map(|entry| {
                let app = if entry.slug.is_empty() {
                    String::new()
                } else {
                    format!(" of app {}", entry.slug)
                };
                format!(
                    "reply bound of route {} {}{app} rose to {}",
                    entry.op,
                    entry.pattern,
                    format_bound(entry.bound)
                )
            })
            .collect()
    }

    /// The scope that refuses an ask of `need` bytes at `gate`, the address read first.
    fn find_refusal(
        &self,
        gate: Gate,
        need: usize,
        ip_counters: Option<&Arc<IpCounters>>,
        order: Ordering,
    ) -> Option<Refusal> {
        if ip_counters.is_some_and(|ip| !self.has_ip_room(gate, need, ip, order)) {
            return Some(Refusal::Address);
        }
        (!self.has_server_room(gate, need, order)).then_some(Refusal::Server)
    }

    fn try_take_router_job_counts(&self, ip_counters: Option<&Arc<IpCounters>>, bound: usize) -> Result<(), Refusal> {
        let rules = self.rules;
        if let Some(ip) = ip_counters {
            // @SECURITY An address takes every free router slot, and each job reserves the bound of its route on the
            // share of its IP, which holds the replies of the IP once that bound is learned
            ip.slots.router_jobs.fetch_add(1, Ordering::SeqCst);
            // @INVARIANT A large ask held at the address raises `idle_waiters` before it reads the count, and a small
            // attempt adds to the count before it reads `idle_waiters`, so one of the two sees the other
            let waits_behind_idle = !self.needs_idle_address(Gate::Start, bound) && self.has_idle_waiters(ip);
            if waits_behind_idle
                || !try_add_within(&ip.memory, bound, |used| {
                    let waiting = ip.waiting.load(Ordering::SeqCst);
                    // @INVARIANT Every attempt adds to the count before it reserves, so a count of 1 is this attempt
                    // with no job running and no other attempt between its add and its reservation
                    let is_idle = ip.slots.router_jobs.load(Ordering::SeqCst) == 1;
                    job_passes(used, waiting, rules.ip_cap, bound, is_idle)
                })
            {
                self.restore_ip_count(&ip.slots.router_jobs, ip);
                return Err(Refusal::Address);
            }
        }
        let take_back = |jobs: usize, reserved: usize| {
            self.router_reserved_bytes.fetch_sub(reserved, Ordering::SeqCst);
            self.slots.router_jobs.fetch_sub(jobs, Ordering::SeqCst);
            if jobs > 0 {
                self.wake_head_if_active(Gate::Start);
            }
            self.release_scope_memory(0, bound, ip_counters);
            if let Some(ip) = ip_counters {
                self.restore_ip_count(&ip.slots.router_jobs, ip);
            }
            Refusal::Server
        };
        if !try_add_within(&self.slots.router_jobs, 1, |jobs| jobs < self.max_router_jobs) {
            return Err(take_back(0, 0));
        }
        // @INVARIANT Every slot reserves its bound with its count, so `router_reserved_bytes == 0` before the add is the
        // first job of the server, and of two attempts that admit at once one of them reads it
        let Ok(reserved) = self
            .router_reserved_bytes
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |reserved| {
                fits_router_reserved(reserved, bound, rules.cap).then_some(reserved + bound)
            })
        else {
            return Err(take_back(1, 0));
        };
        if !try_add_within(&self.memory_used, bound, |used| {
            let waiting = self.waiting_request_bytes.load(Ordering::SeqCst);
            job_passes(used, waiting, rules.cap, bound, reserved == 0)
        }) {
            return Err(take_back(1, bound));
        }
        Ok(())
    }

    fn try_take_body_counts(&self, ip_counters: Option<&Arc<IpCounters>>, len: usize) -> Result<(), Refusal> {
        let rules = self.rules;
        if let Some(ip) = ip_counters {
            ip.waiting.fetch_add(len, Ordering::SeqCst);
            if !try_add_within(&ip.memory, len, |ip_used| rules.fits_ip(ip_used, len)) {
                ip.waiting.fetch_sub(len, Ordering::SeqCst);
                return Err(Refusal::Address);
            }
        }
        let take_back_ip = || {
            if let Some(ip) = ip_counters {
                self.release_scope_memory(0, len, ip_counters);
                ip.waiting.fetch_sub(len, Ordering::SeqCst);
            }
            Refusal::Server
        };
        if !try_add_within(&self.waiting_request_bytes, len, |waiting| {
            rules.fits_waiting(waiting, len)
        }) {
            return Err(take_back_ip());
        }
        if !try_add_within(&self.memory_used, len, |used| rules.fits_global(used, len)) {
            self.remove_waiting(len, None);
            return Err(take_back_ip());
        }
        Ok(())
    }

    fn add_waiting(&self, len: usize, ip_counters: Option<&Arc<IpCounters>>) {
        if len == 0 {
            return;
        }
        self.waiting_request_bytes.fetch_add(len, Ordering::SeqCst);
        if let Some(ip) = ip_counters {
            ip.waiting.fetch_add(len, Ordering::SeqCst);
        }
    }

    /// Takes `len` waiting bytes out, and wakes the head of the line of bodies when the waiting bytes after it and the
    /// live counter both pass its values.
    fn remove_waiting(&self, len: usize, ip_counters: Option<&Arc<IpCounters>>) {
        if len == 0 {
            return;
        }
        let prev = self.waiting_request_bytes.fetch_sub(len, Ordering::SeqCst);
        if let Some(ip) = ip_counters {
            ip.waiting.fetch_sub(len, Ordering::SeqCst);
        }
        if self.is_head_active(Gate::Body) {
            self.wake_body_head_below(self.memory_used.load(Ordering::SeqCst), prev - len);
        }
    }

    fn add_memory(&self, len: usize, ip_counters: Option<&Arc<IpCounters>>) {
        if len == 0 {
            return;
        }
        self.memory_used.fetch_add(len, Ordering::SeqCst);
        if let Some(ip) = ip_counters {
            ip.memory.fetch_add(len, Ordering::SeqCst);
        }
    }

    fn try_take_link(&self) -> Result<(), RejectionReason> {
        if self.active_connections.load(Ordering::Relaxed) >= self.limits.max_connections {
            return Err(RejectionReason::MaxConnections);
        }
        if !try_increment_bounded(&self.active_links, self.max_links) {
            return Err(RejectionReason::MaxConnections);
        }
        if !try_increment_bounded(&self.active_connections, self.limits.max_connections) {
            self.active_links.fetch_sub(1, Ordering::Relaxed);
            return Err(RejectionReason::MaxConnections);
        }
        Ok(())
    }

    fn lock_ip_shard(&self, ip_key: IpKey) -> MutexGuard<'_, HashMap<IpKey, IpEntry>> {
        let shard = self.ip_hasher.hash_one(ip_key) as usize % IP_SHARDS;
        #[expect(clippy::indexing_slicing, reason = "shard is taken modulo IP_SHARDS")]
        lock_ip_table(&self.per_ip[shard].0)
    }

    #[expect(
        clippy::expect_used,
        reason = "a holder that panicked inside a step leaves some clocks of the book in the window before"
    )]
    fn lock_clock_book(&self) -> MutexGuard<'_, ClockBook> {
        self.clock_book.lock().expect("clock book poisoned")
    }

    #[expect(
        clippy::expect_used,
        reason = "a holder that panicked between its writes leaves summary_armed off the next summary"
    )]
    fn lock_housekeeping(&self) -> MutexGuard<'_, Housekeeping> {
        self.housekeeping.lock().expect("housekeeping poisoned")
    }

    fn validate_ip_room(&self, ip_key: IpKey, now: Instant) -> Result<(), RejectionReason> {
        let table = self.lock_ip_shard(ip_key);
        let Some(entry) = table.get(&ip_key) else {
            return Ok(());
        };
        if entry.counters.memory.load(Ordering::Relaxed) >= self.rules.ip_cap {
            return Err(RejectionReason::PerIpMemory);
        }
        if entry.connections >= self.limits.max_connections_per_ip {
            return Err(RejectionReason::PerIpConnections);
        }
        if now.saturating_duration_since(entry.window_start) < HANDSHAKE_WINDOW
            && entry.handshakes >= self.limits.max_handshakes_per_ip
        {
            return Err(RejectionReason::PerIpHandshakes);
        }
        Ok(())
    }

    fn bind_ip_counters(&self, ip_key: IpKey, now: Instant) -> Arc<IpCounters> {
        let mut table = self.lock_ip_shard(ip_key);
        self.evict_idle_ips_if_full(&mut table, ip_key, now);
        table
            .entry(ip_key)
            .or_insert_with(|| IpEntry::new(ip_key, now))
            .counters
            .clone()
    }

    fn try_take_ip(&self, ip_key: IpKey, now: Instant, check_memory: bool) -> Result<Arc<IpCounters>, RejectionReason> {
        let mut table = self.lock_ip_shard(ip_key);
        self.evict_idle_ips_if_full(&mut table, ip_key, now);
        let entry = table.entry(ip_key).or_insert_with(|| IpEntry::new(ip_key, now));
        if check_memory && entry.counters.memory.load(Ordering::Relaxed) >= self.rules.ip_cap {
            return Err(RejectionReason::PerIpMemory);
        }
        if entry.connections >= self.limits.max_connections_per_ip {
            return Err(RejectionReason::PerIpConnections);
        }
        if now.saturating_duration_since(entry.window_start) >= HANDSHAKE_WINDOW {
            entry.window_start = now;
            entry.handshakes = 0;
        }
        if entry.handshakes >= self.limits.max_handshakes_per_ip {
            return Err(RejectionReason::PerIpHandshakes);
        }
        entry.connections += 1;
        entry.handshakes += 1;
        Ok(entry.counters.clone())
    }

    fn evict_idle_ips_if_full(&self, table: &mut HashMap<IpKey, IpEntry>, ip_key: IpKey, now: Instant) {
        if !table.contains_key(&ip_key) && table.len() >= self.max_ip_shard_entries {
            sweep_expired_ips(table, now);
            // @SECURITY Drop idle rate-window entries under /56 churn while retaining any entry whose `IpCounters`
            // are still held by an in-flight guard so a reconnecting IP cannot reset its active memory or file share
            if table.len() > self.max_ip_shard_entries / 2 {
                table.retain(|_, entry| is_ip_retained(entry));
            }
        }
    }

    fn release_ip(&self, ip_key: IpKey) {
        let mut table = self.lock_ip_shard(ip_key);
        if let Some(entry) = table.get_mut(&ip_key) {
            entry.connections = entry.connections.saturating_sub(1);
        }
    }

    fn release_memory(&self, delta: usize, ip_counters: Option<&Arc<IpCounters>>) {
        self.release_scope_memory(delta, delta, ip_counters);
    }

    /// Wakes the threads in the credit pause when the global counter crosses under the cap, the thread of each head
    /// whose value the counter after the release passes, and the threads that wait on the address.
    fn release_scope_memory(&self, global_delta: usize, ip_delta: usize, ip_counters: Option<&Arc<IpCounters>>) {
        if global_delta > 0 {
            let cap = self.rules.cap;
            let prev = self.memory_used.fetch_sub(global_delta, Ordering::SeqCst);
            let used = prev - global_delta;
            if prev >= cap && used < cap {
                self.wake_credit_workers();
            }
            let active = self.active_heads.load(Ordering::SeqCst);
            if active != 0 {
                let waiting = self.waiting_request_bytes.load(Ordering::SeqCst);
                let gated = calculate_gated(used, waiting, cap);
                for gate in [Gate::Read, Gate::Open, Gate::Start, Gate::Upstream] {
                    if active & gate_bit(gate) != 0 && gated < self.lines[gate].0.gate_wake_below.load(Ordering::SeqCst)
                    {
                        self.wake_head(gate);
                    }
                }
                if active & gate_bit(Gate::Body) != 0 {
                    self.wake_body_head_below(used, waiting);
                }
            }
        }
        if let Some(ip) = ip_counters.filter(|_| ip_delta > 0) {
            ip.memory.fetch_sub(ip_delta, Ordering::SeqCst);
            self.wake_address(ip);
        }
    }

    /// Releases one slot of `gate` on the server and on `ip_counters`, and wakes the head of the gate. The count of the
    /// address drops before that wake, and a flag that its front keeps from the slot clears, so the wake reaches the
    /// head that the clear makes.
    fn release_slot(&self, gate: Gate, ip_counters: Option<&Arc<IpCounters>>) {
        if let Some(count) = self.slots.find_count(gate) {
            count.fetch_sub(1, Ordering::SeqCst);
        }
        if let Some(ip) = ip_counters {
            if let Some(count) = ip.slots.find_count(gate) {
                count.fetch_sub(1, Ordering::SeqCst);
            }
            self.settle_in_flight(gate, Some(ip));
        }
        self.wake_head_if_active(gate);
        if let Some(ip) = ip_counters {
            self.wake_address(ip);
        }
    }

    /// Takes back the count of `ip` that a refused acquire added, without the lock of a line, since the walk of a line
    /// runs the acquire under that lock. The caller outside the walk settles the flag after the refusal.
    fn restore_ip_count(&self, count: &AtomicUsize, ip: &IpCounters) {
        count.fetch_sub(1, Ordering::SeqCst);
        self.wake_address(ip);
    }

    /// The demand of `Start` stops at half of the cap, the most that the reservations of the router threads hold. A
    /// head that waits for a slot asserts no clock, so the caller reads the slot first.
    fn assert_server(&self, gate: Gate, need: usize, demand: usize, passes: bool, window: u64) {
        let order = Ordering::SeqCst;
        let rules = self.rules;
        let used = self.memory_used.load(order);
        let waiting = self.waiting_request_bytes.load(order);
        if gate == Gate::Body {
            let fit = need.max(demand);
            if !rules.fits_global(used, fit) {
                let limit = rules.cap.saturating_add(1);
                self.assert_clock(&self.server_clock, None, window, limit, demand, need);
            }
            if !rules.fits_waiting(waiting, fit) {
                let limit = rules.waiting_bound.saturating_add(1);
                self.assert_clock(&self.waiting_clock, None, window, limit, demand, need);
            }
        } else {
            let demand = match gate {
                Gate::Start => demand.min(rules.cap / 2),
                _ => demand,
            };
            if passes && is_gate_open(used.saturating_add(demand), waiting, rules.cap) {
                return;
            }
            let limit = rules.cap.saturating_add(waiting.saturating_sub(rules.cap / 2));
            let min_demand = rules.calculate_server_need(gate, need);
            self.assert_clock(&self.server_clock, None, window, limit, demand, min_demand);
        }
    }

    /// Asserts `clock` under the lock of the book, in the window of the book after it stepped into `window`, so a
    /// start lands in the window the next step leaves. A start lists the clock of `ip`, and the start that opens a run
    /// raises the epoch and wakes every thread after the lock. A start inside a run wakes no thread, since every
    /// thread with a peer has its tick armed then.
    fn assert_clock(
        &self,
        clock: &Clock,
        ip: Option<&Arc<IpCounters>>,
        window: u64,
        limit: usize,
        demand: usize,
        min_demand: usize,
    ) {
        let opens_run = {
            let mut book = self.lock_clock_book();
            self.step_book(&mut book, window);
            if !clock.assert_starved(book.stepped_window, limit, demand, min_demand) {
                return;
            }
            if let Some(ip) = ip {
                book.ip_clocks.push(Arc::downgrade(ip));
            }
            let opens_run = !self.has_running_clock.swap(true, Ordering::SeqCst);
            if opens_run {
                self.clock_epoch.fetch_add(1, Ordering::SeqCst);
            }
            opens_run
        };
        if opens_run {
            self.wake_all_workers();
        }
    }

    /// Steps every clock into `window` on the locked book, once a window, and stores whether a clock runs.
    fn step_book(&self, book: &mut ClockBook, window: u64) {
        if book.stepped_window >= window {
            return;
        }
        self.server_clock.step(window);
        self.waiting_clock.step(window);
        book.ip_clocks.retain(|ip| {
            ip.upgrade().is_some_and(|ip| {
                ip.clock.step(window);
                ip.clock.is_running()
            })
        });
        let is_running =
            self.server_clock.is_running() || self.waiting_clock.is_running() || !book.ip_clocks.is_empty();
        self.has_running_clock.store(is_running, Ordering::SeqCst);
        book.stepped_window = window;
    }

    /// The part of the test of an address at `gate` that a release of its memory opens.
    fn has_ip_memory_room(&self, gate: Gate, need: usize, ip: &IpCounters, order: Ordering) -> bool {
        let rules = self.rules;
        let used = ip.memory.load(order);
        let waiting = ip.waiting.load(order);
        match gate {
            Gate::Read | Gate::Open | Gate::Upstream => is_gate_open(used, waiting, rules.ip_cap),
            Gate::Start if need < rules.ip_cap / 2 && ip.idle_waiters.load(order) > 0 => false,
            Gate::Start => {
                let is_idle = ip.slots.router_jobs.load(order) == 0;
                job_passes(used, waiting, rules.ip_cap, need, is_idle)
            }
            Gate::Body => rules.fits_ip(used, need),
        }
    }

    fn has_ip_slot(&self, gate: Gate, ip: &IpCounters, order: Ordering) -> bool {
        match gate {
            Gate::Open => ip.slots.files.load(order) < self.ip_file_cap,
            Gate::Upstream => ip.slots.upstream_sockets.load(order) < self.ip_upstream_cap,
            Gate::Start | Gate::Read | Gate::Body => true,
        }
    }

    /// The part of the test of the server at `gate` that a drop of a slot or a fall of the reservations opens.
    fn has_server_slot(&self, gate: Gate, need: usize, order: Ordering) -> bool {
        match gate {
            Gate::Open => self.slots.files.load(order) < self.max_open_files,
            Gate::Upstream => self.slots.upstream_sockets.load(order) < self.max_upstream_sockets,
            Gate::Start => {
                self.slots.router_jobs.load(order) < self.max_router_jobs
                    && fits_router_reserved(self.router_reserved_bytes.load(order), need, self.rules.cap)
            }
            Gate::Read | Gate::Body => true,
        }
    }

    /// The part of the test of the server at `gate` that a release of memory opens.
    fn has_server_memory_room(&self, gate: Gate, need: usize, order: Ordering) -> bool {
        let rules = self.rules;
        let used = self.memory_used.load(order);
        let waiting = self.waiting_request_bytes.load(order);
        match gate {
            Gate::Read | Gate::Open | Gate::Upstream => is_gate_open(used, waiting, rules.cap),
            Gate::Start => {
                let is_idle = self.router_reserved_bytes.load(order) == 0;
                job_passes(used, waiting, rules.cap, need, is_idle)
            }
            Gate::Body => rules.fits_waiting(waiting, need) && rules.fits_global(used, need),
        }
    }

    fn wake_head_if_active(&self, gate: Gate) {
        if self.is_head_active(gate) {
            self.wake_head(gate);
        }
    }

    /// Takes the head of bodies when `used` and `waiting` are both under its values.
    fn wake_body_head_below(&self, used: usize, waiting: usize) {
        let line = &self.lines[Gate::Body].0;
        if used < line.memory_wake_below.load(Ordering::SeqCst)
            && waiting < line.waiting_wake_below.load(Ordering::SeqCst)
        {
            self.wake_head(Gate::Body);
        }
    }

    /// Clears the bit of `gate` and wakes the thread of its head, once for the release that clears it. An install
    /// between the clear and the read of `head_worker` reads the counters again at its last step.
    fn wake_head(&self, gate: Gate) {
        let bit = gate_bit(gate);
        if self.active_heads.fetch_and(!bit, Ordering::SeqCst) & bit != 0 {
            self.wake_worker(self.head_worker(gate));
        }
    }

    /// Hands the address to the list of ready addresses of each thread on its mask, which is 0 almost always, and wakes
    /// those threads. Past 64 threads a bit stands for every thread that shares it.
    fn wake_address(&self, ip: &IpCounters) {
        if ip.waiting_workers.load(Ordering::SeqCst) == 0 {
            return;
        }
        let mask = ip.waiting_workers.swap(0, Ordering::SeqCst);
        self.for_each_masked_worker(mask, |worker| {
            self.add_ready_address(worker, ip.key);
            self.wake_worker(worker);
        });
    }

    fn wake_credit_workers(&self) {
        if self.credit_waiting_workers.load(Ordering::SeqCst) == 0 {
            return;
        }
        let mask = self.credit_waiting_workers.swap(0, Ordering::SeqCst);
        self.for_each_masked_worker(mask, |worker| self.wake_worker(worker));
    }

    fn for_each_masked_worker(&self, mask: u64, mut wake: impl FnMut(usize)) {
        let mut bits = mask;
        while bits != 0 {
            let bit = bits.trailing_zeros() as usize;
            bits &= bits - 1;
            for worker in (bit..self.worker_waits.len()).step_by(WORKER_BITS) {
                wake(worker);
            }
        }
    }

    fn drop_grant(self: &Arc<Self>, worker: usize, id: AskId) {
        if let Some(grant) = self.waits(worker).grants.remove_first(|grant| grant.id == id) {
            drop(self.create_pass(grant.kind, grant.ip_counters));
        }
    }

    /// Takes the ask `seq` of `key` out of the line at `gate`, the drop of a ticket, and installs the next head when
    /// the head changed.
    fn leave_line(&self, gate: Gate, key: IpKey, seq: u64) -> bool {
        let (ask, passing) = {
            let mut line = self.lock_line(gate);
            let Some(removed) = line.remove(key, seq) else {
                return false;
            };
            let passing = self.publish_line(gate, &line, removed.changes_head);
            (removed.payload, passing)
        };
        drop(ask);
        if let Some(worker) = passing {
            self.wake_worker(worker);
        }
        true
    }

    /// Installs the head of `line` when it changed, and stores the count of its asks otherwise. Returns the thread of
    /// a head that passes already.
    fn publish_line(&self, gate: Gate, line: &GateLine<Ask>, changes_head: bool) -> Option<usize> {
        if changes_head {
            return self.install_head(gate, line);
        }
        self.lines[gate].0.count.store(line.len(), Ordering::SeqCst);
        None
    }

    #[expect(
        clippy::indexing_slicing,
        reason = "worker ids run below io_workers, the count of worker_waits"
    )]
    fn waits(&self, worker: usize) -> &WorkerWaits {
        &self.worker_waits[worker].0
    }
}

#[rustfmt::skip]
pub(crate) struct PeerGuard {
    shared            : Arc<SharedLimits>,
    accounted_bytes   : usize,
    accounted_waiting : usize,
    ip_counters       : Option<Arc<IpCounters>>,
    is_ip_claimed     : bool,
    is_handshaking    : bool,
    kind              : PeerKind,
}

impl PeerGuard {
    pub(crate) fn finish_handshake(&mut self) {
        if self.is_handshaking {
            self.is_handshaking = false;
            self.shared.half_open_quic.fetch_sub(1, Ordering::Relaxed);
        }
    }

    pub(crate) fn is_handshaking(&self) -> bool {
        self.is_handshaking
    }

    pub(crate) fn ip_counters(&self) -> Option<&Arc<IpCounters>> {
        self.ip_counters.as_ref()
    }

    /// Returns the peer's address key once proven via TCP, an echoed `Retry`, or a completed QUIC handshake.
    /// Early packets before handshake completion bind counters to an unproven source address and return `None`.
    pub(crate) fn find_proven_ip(&self) -> Option<IpKey> {
        (self.ip_counters.as_ref())
            .filter(|_| self.is_ip_claimed)
            .map(|ip| ip.key)
    }

    pub(crate) fn should_pause_for_memory(&self) -> bool {
        self.shared.should_pause_for_memory(self.ip_counters.as_ref())
    }

    pub(crate) fn passes_memory_gates(&self) -> bool {
        (self.shared).passes_memory_gates(self.ip_counters.as_ref()).is_ok()
    }

    pub(crate) fn charge_waiting(&self, len: usize) -> MemoryGuard {
        self.shared.charge_waiting(self.ip_counters.as_ref(), len)
    }

    pub(crate) fn is_request_too_large(&self, len: usize) -> bool {
        self.shared.rules.is_request_too_large(len)
    }

    pub(crate) fn is_stream_share_full(&self) -> bool {
        self.shared.is_stream_share_full(self.ip_counters.as_ref())
    }

    /// Takes the slot of a request half that opens without an upload reservation, or `None` when its address or the
    /// server holds every slot. A 0-RTT half-open whose address is not bound yet takes a slot of the server only.
    pub(crate) fn try_take_request_window(&self) -> Option<RequestWindowSlot> {
        let shared = &self.shared;
        if let Some(ip) = &self.ip_counters
            && !try_increment_bounded(&ip.request_windows, shared.ip_request_window_cap)
        {
            return None;
        }
        if !try_increment_bounded(&shared.request_windows, shared.max_request_windows) {
            if let Some(ip) = &self.ip_counters {
                ip.request_windows.fetch_sub(1, Ordering::SeqCst);
            }
            return None;
        }
        Some(RequestWindowSlot {
            shared: shared.clone(),
            ip_counters: self.ip_counters.clone(),
        })
    }

    pub(crate) fn record_busy(&self, reason: BusyReason, now: Instant) {
        self.shared.record_busy(reason, now);
    }

    pub(crate) fn record_wire_version_refusal(&self, now: Instant) {
        self.shared.record_wire_version_refusal(now);
    }

    // @SECURITY Attach per-IP memory and open-file counters as soon as a single-use 0-RTT session ticket opens an early
    // stream so 0-RTT `QUERY` bursts obey per-IP file and memory shares before `Connected` claims connection slots
    /// Binds the counters of `ip_key` to a guard without counters, at an early stream or at a request of the gateway
    /// before the request is charged, so its memory and its slots count on that address.
    pub(crate) fn bind_ip(&mut self, ip_key: IpKey, now: Instant) {
        if self.ip_counters.is_some() {
            return;
        }
        let counters = self.shared.bind_ip_counters(ip_key, now);
        self.attach_ip_counters(counters);
    }

    /// Moves what this guard counts off the counters of its client address, which the gateway socket drops between
    /// two requests.
    pub(crate) fn release_client_ip(&mut self) {
        if self.is_ip_claimed || self.ip_counters.is_none() {
            return;
        }
        let (live_bytes, waiting_bytes) = (self.accounted_bytes, self.accounted_waiting);
        self.sync_memory(0, 0);
        self.ip_counters = None;
        self.sync_memory(live_bytes, waiting_bytes);
    }

    pub(crate) fn admit_ip(&mut self, ip_key: IpKey, now: Instant) -> Result<(), RejectionReason> {
        if self.is_ip_claimed {
            return Ok(());
        }
        let check_memory = self.ip_counters.is_none();
        let counters = self.shared.try_take_ip(ip_key, now, check_memory)?;
        if self.ip_counters.is_none() {
            self.attach_ip_counters(counters);
        }
        self.is_ip_claimed = true;
        Ok(())
    }

    /// Counts the `live_bytes` a peer holds, of which `waiting_bytes` belong to requests that wait at a gate. The
    /// waiting part rises before the memory and falls after it.
    pub(crate) fn sync_memory(&mut self, live_bytes: usize, waiting_bytes: usize) {
        let ip_counters = self.ip_counters.as_ref();
        if waiting_bytes > self.accounted_waiting {
            self.shared
                .add_waiting(waiting_bytes - self.accounted_waiting, ip_counters);
        }
        if live_bytes > self.accounted_bytes {
            self.shared.add_memory(live_bytes - self.accounted_bytes, ip_counters);
        } else if live_bytes < self.accounted_bytes {
            self.shared
                .release_memory(self.accounted_bytes - live_bytes, ip_counters);
        }
        if waiting_bytes < self.accounted_waiting {
            self.shared
                .remove_waiting(self.accounted_waiting - waiting_bytes, ip_counters);
        }
        self.accounted_bytes = live_bytes;
        self.accounted_waiting = waiting_bytes;
    }

    pub(crate) fn absorb(&mut self, reply: &mut MemoryGuard) {
        let is_same_ip = match (&self.ip_counters, &reply.ip_counters) {
            (Some(own), Some(other)) => Arc::ptr_eq(own, other),
            (None, None) => true,
            _ => false,
        };
        if Arc::ptr_eq(&self.shared, &reply.shared) && is_same_ip && reply.waiting == 0 {
            self.accounted_bytes += mem::take(&mut reply.bytes);
        }
    }

    fn new(shared: Arc<SharedLimits>, ip_counters: Option<Arc<IpCounters>>, kind: PeerKind) -> Self {
        Self {
            shared,
            accounted_bytes: 0,
            accounted_waiting: 0,
            is_ip_claimed: ip_counters.is_some(),
            ip_counters,
            is_handshaking: kind == PeerKind::Quic,
            kind,
        }
    }

    fn attach_ip_counters(&mut self, counters: Arc<IpCounters>) {
        counters.waiting.fetch_add(self.accounted_waiting, Ordering::SeqCst);
        counters.memory.fetch_add(self.accounted_bytes, Ordering::SeqCst);
        self.ip_counters = Some(counters);
    }
}

impl Drop for PeerGuard {
    fn drop(&mut self) {
        self.finish_handshake();
        self.sync_memory(0, 0);
        if self.is_ip_claimed
            && let Some(ip) = &self.ip_counters
        {
            self.shared.release_ip(ip.key);
        }
        if self.kind == PeerKind::Link {
            self.shared.active_links.fetch_sub(1, Ordering::Relaxed);
        }
        self.shared.active_connections.fetch_sub(1, Ordering::Relaxed);
    }
}

pub(crate) struct OpenFileGuard {
    shared: Arc<SharedLimits>,
    ip_counters: Option<Arc<IpCounters>>,
}

impl OpenFileGuard {
    pub(crate) fn shared(&self) -> &Arc<SharedLimits> {
        &self.shared
    }

    fn new(shared: Arc<SharedLimits>, ip_counters: Option<Arc<IpCounters>>) -> Self {
        Self { shared, ip_counters }
    }
}

impl Drop for OpenFileGuard {
    fn drop(&mut self) {
        self.shared.release_slot(Gate::Open, self.ip_counters.as_ref());
    }
}

/// Bytes that cross threads (a request with its body, a reply) counted on the global cap and the IP share of their
/// peer, with the part that waits at a gate counted as waiting bytes too.
pub(crate) struct MemoryGuard {
    shared: Arc<SharedLimits>,
    ip_counters: Option<Arc<IpCounters>>,
    bytes: usize,
    waiting: usize,
}

impl MemoryGuard {
    fn new(shared: Arc<SharedLimits>, ip_counters: Option<Arc<IpCounters>>, bytes: usize, waiting: usize) -> Self {
        Self {
            shared,
            ip_counters,
            bytes,
            waiting,
        }
    }

    pub(crate) fn shared(&self) -> &Arc<SharedLimits> {
        &self.shared
    }

    pub(crate) fn pass_gate(&mut self) {
        self.shared.remove_waiting(self.waiting, self.ip_counters.as_ref());
        self.waiting = 0;
    }

    pub(crate) fn len(&self) -> usize {
        self.bytes
    }

    pub(crate) fn passes_gates(&self) -> bool {
        self.shared
            .find_refusal(Gate::Read, 0, self.ip_counters.as_ref(), Ordering::SeqCst)
            .is_none()
    }

    pub(crate) fn grow(&mut self, len: usize) {
        self.shared.add_memory(len, self.ip_counters.as_ref());
        self.bytes += len;
    }

    /// Moves `len` of the counted bytes into a new guard on the same scopes, so the counters stay put.
    pub(crate) fn split_off(&mut self, len: usize) -> Self {
        self.bytes -= len;
        Self::new(self.shared.clone(), self.ip_counters.clone(), len, 0)
    }
}

impl Drop for MemoryGuard {
    fn drop(&mut self) {
        self.shared.release_memory(self.bytes, self.ip_counters.as_ref());
        self.shared.remove_waiting(self.waiting, self.ip_counters.as_ref());
    }
}

/// One router job slot of `max_router_jobs`, held from its gate until the handler of its job returns, with the reply
/// bound of its route reserved on the memory of the server and of its IP.
pub(crate) struct RouterJobSlot {
    shared: Arc<SharedLimits>,
    ip_counters: Option<Arc<IpCounters>>,
    bound: usize,
    reserved: usize,
}

impl RouterJobSlot {
    fn new(shared: Arc<SharedLimits>, ip_counters: Option<Arc<IpCounters>>, bound: usize) -> Self {
        Self {
            shared,
            ip_counters,
            bound,
            reserved: bound,
        }
    }

    pub(crate) fn bound(&self) -> usize {
        self.bound
    }

    pub(crate) fn take_reply(&mut self, len: usize) -> MemoryGuard {
        let held = len.min(self.reserved);
        self.reserved -= held;
        self.shared.add_memory(len - held, self.ip_counters.as_ref());
        MemoryGuard::new(self.shared.clone(), self.ip_counters.clone(), len, 0)
    }
}

impl Drop for RouterJobSlot {
    fn drop(&mut self) {
        let ip_counters = self.ip_counters.as_ref();
        // The counts drop first, so the head that the end of the job makes is installed before a release wakes a head
        self.shared
            .router_reserved_bytes
            .fetch_sub(self.bound, Ordering::SeqCst);
        self.shared.release_slot(Gate::Start, ip_counters);
        self.shared.release_memory(self.reserved, ip_counters);
    }
}

pub(crate) struct UpstreamSlot {
    shared: Arc<SharedLimits>,
    ip_counters: Option<Arc<IpCounters>>,
}

impl UpstreamSlot {
    fn new(shared: Arc<SharedLimits>, ip_counters: Option<Arc<IpCounters>>) -> Self {
        Self { shared, ip_counters }
    }
}

impl Drop for UpstreamSlot {
    fn drop(&mut self) {
        self.shared.release_slot(Gate::Upstream, self.ip_counters.as_ref());
    }
}

pub(crate) struct RequestWindowSlot {
    shared: Arc<SharedLimits>,
    ip_counters: Option<Arc<IpCounters>>,
}

impl Drop for RequestWindowSlot {
    fn drop(&mut self) {
        if let Some(ip) = &self.ip_counters {
            ip.request_windows.fetch_sub(1, Ordering::SeqCst);
        }
        self.shared.request_windows.fetch_sub(1, Ordering::SeqCst);
    }
}

/// The hold of a parked flow on its ask, in the line of the server at its gate or in the line of its address on its
/// thread. Its drop takes the ask out of the line of the server and installs the next head, or reports the ask to its
/// thread, so every path that ends a parked flow leaves the line.
#[rustfmt::skip]
pub(crate) struct LineTicket {
    shared    : Arc<SharedLimits>,
    worker    : usize,
    id        : AskId,
    place     : TicketPlace,
    ip        : Option<Arc<IpCounters>>,
    parked_at : Instant,
}

impl LineTicket {
    pub(crate) fn id(&self) -> AskId {
        self.id
    }

    pub(crate) fn parked_at(&self) -> Instant {
        self.parked_at
    }

    pub(crate) fn place(&self) -> TicketPlace {
        self.place
    }

    /// Moves the ticket with its ask, which left its place already, and counts it among the asks held at its address
    /// while it waits there. A hold that waits for the address to go idle raised `idle_waiters` before the move, so
    /// every move out of such a hold drops one, a move into a new one included.
    pub(crate) fn move_to(&mut self, place: TicketPlace) {
        let was = self.place;
        self.place = place;
        if let Some(ip) = &self.ip {
            if place.is_held() && !was.is_held() {
                ip.parked_asks.fetch_add(1, Ordering::SeqCst);
            } else if was.is_held() && !place.is_held() {
                ip.parked_asks.fetch_sub(1, Ordering::SeqCst);
            }
            if was.waits_for_idle() {
                self.shared.drop_idle_waiter(ip);
            }
        }
    }

    /// The ask passed and left its place, so the drop leaves the lines as they are.
    pub(crate) fn defuse(&mut self) {
        self.move_to(TicketPlace::Left);
    }
}

impl Drop for LineTicket {
    fn drop(&mut self) {
        let place = self.place;
        self.move_to(TicketPlace::Left);
        let waits = self.shared.waits(self.worker);
        match place {
            TicketPlace::Server(seq) => {
                if !self.shared.leave_line(self.id.gate, self.id.key, seq) {
                    self.shared.drop_grant(self.worker, self.id);
                }
            }
            TicketPlace::Address { .. } => waits.dropped.push(self.id),
            TicketPlace::Left => {}
        }
        waits.parked[self.id.gate].fetch_sub(1, Ordering::SeqCst);
    }
}

/// An ask of one thread, by its gate, its address and the `seq` of its thread, which it keeps for its life.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) struct AskId {
    pub(crate) gate: Gate,
    pub(crate) key: IpKey,
    pub(crate) seq: u64,
}

/// Where an ask waits, in the line of the server with the `seq` of that line, in the line of its address, or in neither.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum TicketPlace {
    Server(u64),
    Address { waits_for_idle: bool },
    Left,
}

impl TicketPlace {
    pub(crate) fn is_held(self) -> bool {
        matches!(self, Self::Address { .. })
    }

    pub(crate) fn waits_for_idle(self) -> bool {
        matches!(self, Self::Address { waits_for_idle: true })
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum PeerKind {
    Quic,
    Link,
}

#[derive(Default)]
struct Failures {
    entries: Vec<FailureEntry>,
    overflow: usize,
}

impl Failures {
    fn record(&mut self, kind: FailureKind, subject: String, error: String) {
        let entry = (self.entries.iter_mut()).find(|entry| entry.kind == kind && entry.subject == subject);
        if let Some(entry) = entry {
            entry.count += 1;
            entry.last_error = error;
        } else if self.entries.iter().filter(|entry| entry.kind == kind).count() < MAX_FAILURES_PER_KIND {
            self.entries.push(FailureEntry {
                kind,
                subject,
                count: 1,
                last_error: error,
            });
        } else {
            self.overflow += 1;
        }
    }

    fn format_lines(self, window: &str) -> Vec<String> {
        let overflow =
            (self.overflow > 0).then(|| format!("warning: {}{window}", format_count(self.overflow, "other failure")));
        (self.entries.iter())
            .map(|entry| {
                let times = format_count(entry.count, "time");
                format!(
                    "warning: {} failed {times}{window}, last: {}",
                    entry.subject, entry.last_error
                )
            })
            .chain(overflow)
            .collect()
    }
}

struct FailureEntry {
    kind: FailureKind,
    subject: String,
    count: usize,
    last_error: String,
}

struct BoundRise {
    slug: Box<str>,
    op: &'static str,
    pattern: Box<str>,
    bound: usize,
}

struct IpEntry {
    connections: usize,
    window_start: Instant,
    handshakes: u32,
    counters: Arc<IpCounters>,
}

impl IpEntry {
    fn new(key: IpKey, now: Instant) -> Self {
        Self {
            connections: 0,
            window_start: now,
            handshakes: 0,
            counters: Arc::new(IpCounters::new(key)),
        }
    }
}

/// The line of the server at one gate. Outside its lock, a release reads the count of its asks, the thread of its head
/// and the values under which its head passes.
#[rustfmt::skip]
struct ServerLine {
    line               : Mutex<GateLine<Ask>>,
    count              : AtomicUsize,
    head_worker        : AtomicUsize,
    gate_wake_below    : AtomicUsize,
    memory_wake_below  : AtomicUsize,
    waiting_wake_below : AtomicUsize,
}

impl ServerLine {
    fn new(tracked_ips: usize) -> Self {
        Self {
            line: Mutex::new(GateLine::new(tracked_ips)),
            count: AtomicUsize::new(0),
            head_worker: AtomicUsize::new(NO_WORKER),
            gate_wake_below: AtomicUsize::new(0),
            memory_wake_below: AtomicUsize::new(0),
            waiting_wake_below: AtomicUsize::new(0),
        }
    }
}

/// What other threads hand to one I/O thread, the addresses whose release woke it, the asks its tickets dropped at
/// their address, the passes that walks of other threads took for its asks and the count of its parked asks per gate.
struct WorkerWaits {
    ready_keys: Mailbox<IpKey>,
    dropped: Mailbox<AskId>,
    grants: Mailbox<Grant>,
    parked: PerGate<AtomicUsize>,
}

impl WorkerWaits {
    fn new() -> Self {
        Self {
            ready_keys: Mailbox::new(),
            dropped: Mailbox::new(),
            grants: Mailbox::new(),
            parked: PerGate::from_fn(|_| AtomicUsize::new(0)),
        }
    }
}

/// A list that other threads fill for one I/O thread. Its flag turns inside its lock, so an empty list costs one load.
struct Mailbox<T> {
    items: Mutex<Vec<T>>,
    has_items: AtomicBool,
}

impl<T> Mailbox<T> {
    fn new() -> Self {
        Self {
            items: Mutex::new(Vec::new()),
            has_items: AtomicBool::new(false),
        }
    }

    fn push(&self, item: T) {
        let mut items = self.lock();
        items.push(item);
        self.has_items.store(true, Ordering::SeqCst);
    }

    fn take(&self) -> Vec<T> {
        if !self.has_items.load(Ordering::SeqCst) {
            return Vec::new();
        }
        let mut items = self.lock();
        self.has_items.store(false, Ordering::SeqCst);
        mem::take(&mut *items)
    }

    fn remove_first(&self, matches: impl Fn(&T) -> bool) -> Option<T> {
        if !self.has_items.load(Ordering::SeqCst) {
            return None;
        }
        let mut items = self.lock();
        let index = items.iter().position(matches)?;
        let item = items.remove(index);
        self.has_items.store(!items.is_empty(), Ordering::SeqCst);
        Some(item)
    }

    #[expect(
        clippy::expect_used,
        reason = "a holder that panicked between its writes leaves has_items off the items"
    )]
    fn lock(&self) -> MutexGuard<'_, Vec<T>> {
        self.items.lock().expect("mailbox poisoned")
    }
}

/// The last window whose step ran and the running clocks of addresses, under one lock with the starts of clocks.
struct ClockBook {
    stepped_window: u64,
    ip_clocks: Vec<Weak<IpCounters>>,
}

#[rustfmt::skip]
struct Housekeeping {
    next_summary_at          : Option<Instant>,
    last_summary_at          : Option<Instant>,
    is_immediate             : bool,
    last_ip_sweep_at         : Option<Instant>,
    next_expiry_warning_secs : u64,
}

#[derive(Default)]
struct WorkerRejections {
    counts: [u64; REJECTION_COUNT],
    ips: HashMap<IpKey, u64>,
}

/// Cumulative requests and reply body bytes served by one I/O thread.
#[derive(Default)]
struct ServedTotals {
    requests: AtomicU64,
    sent_bytes: AtomicU64,
}

/// Aligns a value to 128 bytes so another value does not share its cache lines, since x86 cores prefetch lines in pairs.
#[derive(Default)]
#[repr(align(128))]
struct CacheAligned<T>(T);

fn try_increment_bounded(counter: &AtomicUsize, cap: usize) -> bool {
    counter
        .try_update(Ordering::SeqCst, Ordering::SeqCst, |current| {
            (current < cap).then_some(current + 1)
        })
        .is_ok()
}

/// The bytes that the rule of the gates reads on one scope, `used` less the waiting bytes past half of `cap`.
fn calculate_gated(used: usize, waiting: usize, cap: usize) -> usize {
    // @INVARIANT `waiting` rises before `used` and falls after it, so a reader between the two stores reads a gate
    // that is more open and the outer subtraction saturates on it
    used.saturating_sub(waiting.saturating_sub(cap / 2))
}

fn gate_bit(gate: Gate) -> u8 {
    1 << gate as u8
}

/// The value under which a counter lets a head of `need` bytes pass a bound, 0 when the need is past the bound.
fn calculate_wake_below(bound: usize, need: usize) -> usize {
    bound.checked_sub(need).map_or(0, |room| room + 1)
}

fn try_add_within(counter: &AtomicUsize, len: usize, fits: impl Fn(usize) -> bool) -> bool {
    counter
        .try_update(Ordering::SeqCst, Ordering::SeqCst, |current| {
            fits(current).then_some(current + len)
        })
        .is_ok()
}

/// Formats `secs` using up to two coarse units, such as `3d 4h` or `1m 2s`.
fn format_uptime(secs: u64) -> String {
    match secs {
        0..60 => format!("{secs}s"),
        60..3600 => format!("{}m {}s", secs / 60, secs % 60),
        3600..SECS_PER_DAY => format!("{}h {}m", secs / 3600, secs / 60 % 60),
        _ => format!("{}d {}h", secs / SECS_PER_DAY, secs / 3600 % 24),
    }
}

fn format_bound(bytes: usize) -> String {
    if bytes >= 1 << 20 {
        format!("{} MiB", bytes >> 20)
    } else {
        format!("{} KiB", bytes >> 10)
    }
}

fn format_reason_line(
    prefix: &str,
    noun: &str,
    window: &str,
    labels: &[&'static str],
    counts: &[u64],
) -> Option<String> {
    let total: u64 = counts.iter().sum();
    if total == 0 {
        return None;
    }
    let mut line = format!("{prefix} {}{window} (", format_count(total as usize, noun));
    let mut is_first = true;
    for (label, &count) in labels.iter().zip(counts) {
        if count == 0 {
            continue;
        }
        if !is_first {
            line.push_str(", ");
        }
        is_first = false;
        let _ = write!(line, "{label}={count}");
    }
    line.push(')');
    Some(line)
}

#[expect(
    clippy::expect_used,
    reason = "a holder that panicked inside an admission leaves the connections of an address off its guards"
)]
fn lock_ip_table(shard: &Mutex<HashMap<IpKey, IpEntry>>) -> MutexGuard<'_, HashMap<IpKey, IpEntry>> {
    shard.lock().expect("per-IP table poisoned")
}

fn is_ip_retained(entry: &IpEntry) -> bool {
    entry.connections > 0 || Arc::strong_count(&entry.counters) > 1
}

fn sweep_expired_ips(table: &mut HashMap<IpKey, IpEntry>, now: Instant) {
    table.retain(|_, entry| {
        is_ip_retained(entry) || now.saturating_duration_since(entry.window_start) < HANDSHAKE_WINDOW
    });
}

#[cfg(test)]
impl MemoryRules {
    /// The fit of a body of `len` bytes as `try_acquire_body` applies it one counter at a time, exact on the global
    /// cap, on the IP share and on the bound of waiting bytes. A body of `0` bytes skips the rule and waits at its gate.
    pub(crate) fn body_fits(&self, used: usize, waiting: usize, ip_used: usize, len: usize) -> bool {
        len == 0 || (self.fits_waiting(waiting, len) && self.fits_global(used, len) && self.fits_ip(ip_used, len))
    }
}

#[cfg(test)]
impl IpCounters {
    pub(crate) fn memory(&self) -> usize {
        self.memory.load(Ordering::SeqCst)
    }

    pub(crate) fn clock(&self) -> &Clock {
        &self.clock
    }
}

#[cfg(test)]
impl SharedLimits {
    pub(crate) fn request_windows(&self) -> usize {
        self.request_windows.load(Ordering::SeqCst)
    }

    pub(crate) fn max_request_windows(&self) -> usize {
        self.max_request_windows
    }

    pub(crate) fn ip_request_window_cap(&self) -> usize {
        self.ip_request_window_cap
    }

    pub(crate) fn server_clock(&self) -> &Clock {
        &self.server_clock
    }

    pub(crate) fn take_wake_count(&self, worker: usize) -> usize {
        self.wake_counts[worker].swap(0, Ordering::SeqCst)
    }

    pub(crate) fn count_ip_clocks(&self) -> usize {
        self.lock_clock_book().ip_clocks.len()
    }

    /// The request windows that the requests of `ip_key` hold, which `CounterSnapshot` leaves out since a parked
    /// body of QUIC holds its window where TCP gives it back.
    pub(crate) fn count_ip_request_windows(&self, ip_key: IpKey) -> usize {
        (self.lock_ip_shard(ip_key).get(&ip_key))
            .map_or(0, |entry| entry.counters.request_windows.load(Ordering::SeqCst))
    }

    pub(crate) fn collect_ip_counters(&self, ip_key: IpKey) -> CounterSnapshot {
        let mut snapshot = CounterSnapshot::default();
        if let Some(entry) = self.lock_ip_shard(ip_key).get(&ip_key) {
            snapshot.add_ip_entry(entry);
        }
        snapshot
    }
}

#[cfg(any(test, fuzzing))]
#[cfg_attr(fuzzing, allow(dead_code))]
impl SharedLimits {
    pub(crate) fn memory_used(&self) -> usize {
        self.memory_used.load(Ordering::SeqCst)
    }

    pub(crate) fn active_connections(&self) -> usize {
        self.active_connections.load(Ordering::Relaxed)
    }

    pub(crate) fn half_open_quic(&self) -> usize {
        self.half_open_quic.load(Ordering::Relaxed)
    }

    pub(crate) fn open_files(&self) -> usize {
        self.slots.files.load(Ordering::SeqCst)
    }

    pub(crate) fn max_open_files(&self) -> usize {
        self.max_open_files
    }

    pub(crate) fn tracked_ip_count(&self) -> usize {
        self.per_ip.iter().map(|shard| lock_ip_table(&shard.0).len()).sum()
    }

    pub(crate) fn waiting_request_bytes(&self) -> usize {
        self.waiting_request_bytes.load(Ordering::SeqCst)
    }

    pub(crate) fn router_jobs(&self) -> usize {
        self.slots.router_jobs.load(Ordering::SeqCst)
    }

    pub(crate) fn max_router_jobs(&self) -> usize {
        self.max_router_jobs
    }

    pub(crate) fn router_reserved_bytes(&self) -> usize {
        self.router_reserved_bytes.load(Ordering::SeqCst)
    }

    pub(crate) fn upstream_sockets(&self) -> usize {
        self.slots.upstream_sockets.load(Ordering::SeqCst)
    }

    pub(crate) fn max_upstream_sockets(&self) -> usize {
        self.max_upstream_sockets
    }

    pub(crate) fn ip_upstream_cap(&self) -> usize {
        self.ip_upstream_cap
    }

    pub(crate) fn collect_counters(&self) -> CounterSnapshot {
        let mut snapshot = CounterSnapshot {
            memory_used: self.memory_used.load(Ordering::SeqCst),
            waiting_request_bytes: self.waiting_request_bytes.load(Ordering::SeqCst),
            open_files: self.slots.files.load(Ordering::SeqCst),
            router_jobs: self.slots.router_jobs.load(Ordering::SeqCst),
            router_reserved_bytes: self.router_reserved_bytes.load(Ordering::SeqCst),
            upstream_sockets: self.slots.upstream_sockets.load(Ordering::SeqCst),
            active_connections: self.active_connections.load(Ordering::SeqCst),
            active_links: self.active_links.load(Ordering::SeqCst),
            half_open_quic: self.half_open_quic.load(Ordering::SeqCst),
            ..CounterSnapshot::default()
        };
        for shard in &self.per_ip {
            for entry in lock_ip_table(&shard.0).values() {
                snapshot.add_ip_entry(entry);
            }
        }
        snapshot
    }
}

#[cfg(any(test, fuzzing))]
#[rustfmt::skip]
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct CounterSnapshot {
    memory_used           : usize,
    waiting_request_bytes : usize,
    open_files            : usize,
    router_jobs           : usize,
    router_reserved_bytes : usize,
    upstream_sockets      : usize,
    active_connections    : usize,
    active_links          : usize,
    half_open_quic        : usize,
    ip_connections        : usize,
    ip_memory             : usize,
    ip_waiting            : usize,
    ip_files              : usize,
    ip_router_jobs        : usize,
    ip_upstream_sockets   : usize,
}

#[cfg(any(test, fuzzing))]
impl CounterSnapshot {
    fn add_ip_entry(&mut self, entry: &IpEntry) {
        self.ip_connections += entry.connections;
        self.ip_memory += entry.counters.memory.load(Ordering::SeqCst);
        self.ip_waiting += entry.counters.waiting.load(Ordering::SeqCst);
        self.ip_files += entry.counters.slots.files.load(Ordering::SeqCst);
        self.ip_router_jobs += entry.counters.slots.router_jobs.load(Ordering::SeqCst);
        self.ip_upstream_sockets += entry.counters.slots.upstream_sockets.load(Ordering::SeqCst);
    }
}

#[cfg(test)]
impl PeerGuard {
    pub(crate) fn try_acquire_body(&self, len: usize) -> Result<MemoryGuard, Refusal> {
        self.shared.try_acquire_body(self.ip_counters.as_ref(), len)
    }
}

#[cfg(test)]
impl CounterSnapshot {
    pub(crate) fn ip_memory(&self) -> usize {
        self.ip_memory
    }

    pub(crate) fn ip_router_jobs(&self) -> usize {
        self.ip_router_jobs
    }

    /// The counters a request moves the same way on both transports, without the connection counts each transport
    /// keeps for itself and the memory, which QUIC and TCP buffer in different places.
    pub(crate) fn without_connections_and_memory(self) -> Self {
        Self {
            memory_used: 0,
            active_connections: 0,
            active_links: 0,
            half_open_quic: 0,
            ip_connections: 0,
            ip_memory: 0,
            ..self
        }
    }
}

#[cfg(test)]
mod tests;
