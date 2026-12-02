//! Shared cross-worker connection, per-IP, open-file, router job, upstream socket, and memory limits with log summaries.
//! Uses a two-tier memory rule (global cap before gates, gate headroom past them) and admits IPs only after handshake.
#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::fmt::Write as _;
use std::hash::{BuildHasher, RandomState};
use std::io;
use std::mem;
use std::net::IpAddr;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use mio::Waker;

use nak_abi::wire::{MAX_SQE_SEND_BYTES_PER_FRAME, MUX_MAX_STREAMS};

use crate::core::{GATE_COUNT, Gate};
use crate::startup::{
    SECS_PER_DAY, ServerLimits, ServerSizing, first_expiry_warning_secs, format_count,
    format_expiry_warning,
};
use crate::static_files::STATIC_CHUNK_SIZE;

pub(crate) const RETRY_THRESHOLD: usize = 128;
pub(crate) const HANDSHAKE_WINDOW: Duration = Duration::from_secs(10);
pub(crate) const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
pub(crate) const HEADER_TIMEOUT: Duration = Duration::from_secs(10);
pub(crate) const BODY_TIMEOUT: Duration = Duration::from_secs(60);
pub(crate) const UPSTREAM_TIMEOUT: Duration = Duration::from_secs(60);
pub(crate) const REJECTION_SUMMARY_INTERVAL: Duration = Duration::from_secs(60);
const MAX_EXPIRY_POLL_SECS: u64 = 365 * SECS_PER_DAY;
const REJECTION_COUNT: usize = 8;
const BUSY_COUNT: usize = 2;
const IP_SHARE_MULTIPLIER: usize = 8;
const IP_SHARDS: usize = 64;
const TRACKED_IPS_PER_CONNECTION: usize = 4;
const MIN_TRACKED_IPS: usize = 1024;
const STREAM_SHARE_DIVISOR: usize = 8;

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
}

impl BusyReason {
    const ALL: [Self; BUSY_COUNT] = [Self::Body, Self::StreamShare];

    const fn label(self) -> &'static str {
        match self {
            Self::Body => "body",
            Self::StreamShare => "stream_share",
        }
    }
}

pub(crate) enum QuicDecision {
    Accept(PeerGuard),
    Retry,
    Refuse(RejectionReason),
    Ignore(RejectionReason),
}

pub(crate) enum SocketAcquire {
    Acquired(UpstreamSlot),
    Blocked,
    StreamShareFull,
}

#[rustfmt::skip]
#[derive(Default)]
pub(crate) struct IpCounters {
    memory           : AtomicUsize,
    waiting          : AtomicUsize,
    files            : AtomicUsize,
    router_jobs      : AtomicUsize,
    upstream_sockets : AtomicUsize,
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
    pub(crate) fn is_oversized(&self, len: usize) -> bool {
        len > self.waiting_bound || len > self.cap || len > self.ip_cap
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
pub(crate) fn gate_passes(used: usize, waiting: usize, cap: usize) -> bool {
    // @INVARIANT `waiting` rises before `used` and falls after it, so a reader between the two stores reads a gate
    // that is more open and the outer subtraction saturates on it
    used.saturating_sub(waiting.saturating_sub(cap / 2)) < cap
}

/// The pass of a router job on one scope, which reserves the reply bound of its route. A bound of half the scope or
/// more passes on the plain gate while the scope does not run a job, so a cap under two of the largest replies runs one.
pub(crate) fn job_passes(
    used: usize,
    waiting: usize,
    cap: usize,
    bound: usize,
    is_idle: bool,
) -> bool {
    gate_passes(used, waiting, cap)
        && (gate_passes(used.saturating_add(bound), waiting, cap) || (bound >= cap / 2 && is_idle))
}

pub(crate) fn fits_router_reserved(reserved: usize, bound: usize, cap: usize) -> bool {
    reserved == 0 || reserved.saturating_add(bound) <= cap / 2
}

#[rustfmt::skip]
pub(crate) struct SharedLimits {
    limits                 : ServerLimits,
    rules                  : MemoryRules,
    max_tcp_connections    : usize,
    max_open_files         : usize,
    max_router_jobs        : usize,
    max_upstream_sockets   : usize,
    ip_file_cap            : usize,
    ip_router_job_cap      : usize,
    ip_upstream_cap        : usize,
    max_ip_shard_entries   : usize,
    not_after              : u64,
    memory_used            : AtomicUsize,
    waiting_request_bytes  : AtomicUsize,
    active_connections     : AtomicUsize,
    active_tcp_connections : AtomicUsize,
    half_open_quic         : AtomicUsize,
    open_files             : AtomicUsize,
    router_jobs            : AtomicUsize,
    router_reserved_bytes  : AtomicUsize,
    upstream_sockets       : AtomicUsize,
    has_memory_waiters     : AtomicBool,
    has_gate_waiters       : AtomicBool,
    has_file_waiters       : AtomicBool,
    has_job_waiters        : AtomicBool,
    has_ip_job_waiters     : AtomicBool,
    has_upstream_waiters   : AtomicBool,
    has_body_waiters       : AtomicBool,
    summary_armed          : AtomicBool,
    rejections             : Box<[CacheAligned<[AtomicU64; REJECTION_COUNT]>]>,
    accept_pauses          : AtomicU64,
    last_accept_error      : AtomicI32,
    handler_panics         : AtomicU64,
    last_handler_panic     : Mutex<Option<String>>,
    busy                   : [AtomicU64; BUSY_COUNT],
    gate_timeouts          : AtomicU64,
    queued                 : [AtomicU64; GATE_COUNT],
    upstream_failures      : Mutex<Vec<UpstreamFailures>>,
    bound_rises            : Mutex<Vec<BoundRise>>,
    wakers                 : OnceLock<Vec<Arc<Waker>>>,
    ip_hasher              : RandomState,
    per_ip                 : [CacheAligned<Mutex<HashMap<IpKey, IpEntry>>>; IP_SHARDS],
    housekeeping           : Mutex<Housekeeping>,
}

impl SharedLimits {
    pub(crate) fn new(
        limits: ServerLimits,
        sizing: &ServerSizing,
        not_after: u64,
        startup_secs: u64,
    ) -> Arc<Self> {
        // @SECURITY Scale per-IP memory, file, router job and upstream socket shares from the connection ratio (1/8 at
        // defaults, up to 1/1 for single-IP load tests), flooring memory at one full request body plus one static chunk
        // so a single stream cannot stall on the share of its IP
        let share_num = limits
            .max_connections_per_ip
            .saturating_mul(IP_SHARE_MULTIPLIER)
            .min(limits.max_connections);
        let share_den = limits.max_connections.max(1);
        let scaled_memory = calculate_share(limits.max_memory_bytes, share_num, share_den);
        let rules = MemoryRules::new(
            limits.max_memory_bytes,
            scaled_memory,
            MAX_SQE_SEND_BYTES_PER_FRAME as usize + STATIC_CHUNK_SIZE,
        );
        let ip_file_cap = calculate_share(sizing.max_open_files, share_num, share_den).max(1);
        // @SECURITY The jobs of one IP that run at once follow its share of the router threads, and each reserves the
        // bound of its route on the share of its IP, which holds the replies of the IP once that bound is learned
        let ip_router_job_cap = calculate_share(sizing.router_workers, share_num, share_den).max(1);
        let ip_upstream_cap =
            calculate_share(sizing.max_upstream_sockets, share_num, share_den).max(1);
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
            max_tcp_connections: sizing.max_tcp_connections,
            max_open_files: sizing.max_open_files,
            max_router_jobs: sizing.max_router_jobs,
            max_upstream_sockets: sizing.max_upstream_sockets,
            ip_file_cap,
            ip_router_job_cap,
            ip_upstream_cap,
            max_ip_shard_entries: tracked_ips.div_ceil(IP_SHARDS),
            not_after,
            memory_used: AtomicUsize::new(0),
            waiting_request_bytes: AtomicUsize::new(0),
            active_connections: AtomicUsize::new(0),
            active_tcp_connections: AtomicUsize::new(0),
            half_open_quic: AtomicUsize::new(0),
            open_files: AtomicUsize::new(0),
            router_jobs: AtomicUsize::new(0),
            router_reserved_bytes: AtomicUsize::new(0),
            upstream_sockets: AtomicUsize::new(0),
            has_memory_waiters: AtomicBool::new(false),
            has_gate_waiters: AtomicBool::new(false),
            has_file_waiters: AtomicBool::new(false),
            has_job_waiters: AtomicBool::new(false),
            has_ip_job_waiters: AtomicBool::new(false),
            has_upstream_waiters: AtomicBool::new(false),
            has_body_waiters: AtomicBool::new(false),
            summary_armed: AtomicBool::new(false),
            rejections: (0..sizing.io_workers)
                .map(|_| CacheAligned(std::array::from_fn(|_| AtomicU64::new(0))))
                .collect(),
            accept_pauses: AtomicU64::new(0),
            last_accept_error: AtomicI32::new(0),
            handler_panics: AtomicU64::new(0),
            last_handler_panic: Mutex::new(None),
            busy: std::array::from_fn(|_| AtomicU64::new(0)),
            gate_timeouts: AtomicU64::new(0),
            queued: std::array::from_fn(|_| AtomicU64::new(0)),
            upstream_failures: Mutex::new(Vec::new()),
            bound_rises: Mutex::new(Vec::new()),
            wakers: OnceLock::new(),
            ip_hasher: RandomState::new(),
            per_ip: std::array::from_fn(|_| CacheAligned(Mutex::new(HashMap::new()))),
            housekeeping: Mutex::new(Housekeeping {
                next_summary_at: None,
                last_summary_at: None,
                is_immediate: false,
                last_ip_sweep_at: None,
                next_expiry_warning_secs,
            }),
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

    pub(crate) fn is_over_memory_cap(&self) -> bool {
        self.memory_used.load(Ordering::Relaxed) >= self.limits.max_memory_bytes
    }

    /// Reads the whole counter on the global and per-IP scopes, the rule of the TCP request credit, which comes before
    /// the gates. Arms cross-worker wakeup before re-reading so freeing threads wake the waiters.
    pub(crate) fn should_pause_for_memory(&self, ip_counters: Option<&Arc<IpCounters>>) -> bool {
        let is_ip_over =
            ip_counters.is_some_and(|ip| ip.memory.load(Ordering::Relaxed) >= self.rules.ip_cap);
        if !self.is_over_memory_cap() && !is_ip_over {
            return false;
        }
        self.has_memory_waiters.store(true, Ordering::SeqCst);
        self.memory_used.load(Ordering::SeqCst) >= self.limits.max_memory_bytes
            || ip_counters.is_some_and(|ip| ip.memory.load(Ordering::SeqCst) >= self.rules.ip_cap)
    }

    /// Reads the rule of the gates on the global and per-IP scopes, the rule of file opens, static chunk reads and
    /// router jobs. Arms cross-worker wakeup on a closed gate before it reads again.
    pub(crate) fn passes_memory_gates(&self, ip_counters: Option<&Arc<IpCounters>>) -> bool {
        if self.read_memory_gates(ip_counters, Ordering::Relaxed) {
            return true;
        }
        self.has_gate_waiters.store(true, Ordering::SeqCst);
        self.read_memory_gates(ip_counters, Ordering::SeqCst)
    }

    pub(crate) fn is_globally_open_blocked(&self) -> bool {
        !self.passes_memory_gates(None)
            || !has_room_with_waiter(
                &self.open_files,
                self.max_open_files,
                &self.has_file_waiters,
            )
    }

    pub(crate) fn is_globally_start_blocked(&self) -> bool {
        if self.reads_smallest_job_room(Ordering::Relaxed) {
            return false;
        }
        self.has_job_waiters.store(true, Ordering::SeqCst);
        !self.reads_smallest_job_room(Ordering::SeqCst)
    }

    pub(crate) fn is_globally_body_blocked(&self) -> bool {
        if self.reads_smallest_body_room(Ordering::Relaxed) {
            return false;
        }
        self.has_body_waiters.store(true, Ordering::SeqCst);
        !self.reads_smallest_body_room(Ordering::SeqCst)
    }

    pub(crate) fn is_globally_upstream_blocked(&self) -> bool {
        !self.passes_memory_gates(None)
            || !has_room_with_waiter(
                &self.upstream_sockets,
                self.max_upstream_sockets,
                &self.has_upstream_waiters,
            )
    }

    /// Returns `true` once open streams fill their share (seven eighths of the server cap or IP share), leaving one
    /// eighth of the upstream sockets available for unary ops.
    pub(crate) fn is_stream_share_full(&self, ip_counters: Option<&Arc<IpCounters>>) -> bool {
        let cap = self.max_upstream_sockets;
        if self.upstream_sockets.load(Ordering::SeqCst) >= cap - cap / STREAM_SHARE_DIVISOR {
            return true;
        }
        ip_counters.is_some_and(|ip| {
            let ip_cap = self.ip_upstream_cap;
            let share = (ip_cap - ip_cap / STREAM_SHARE_DIVISOR).max(MUX_MAX_STREAMS.min(ip_cap));
            ip.upstream_sockets.load(Ordering::SeqCst) >= share
        })
    }

    /// Takes one upstream socket slot. A `STREAM` reads its share first, then every request reads the rule of the
    /// gates, the count of its IP and the whole count, as a file open does. A full share leaves the waiter flag as it
    /// was, since a request that meets it gets its answer at once.
    pub(crate) fn try_acquire_upstream_socket(
        self: &Arc<Self>,
        ip_counters: Option<&Arc<IpCounters>>,
        is_stream: bool,
    ) -> SocketAcquire {
        if is_stream && self.is_stream_share_full(ip_counters) {
            return SocketAcquire::StreamShareFull;
        }
        if !self.passes_memory_gates(ip_counters) {
            return SocketAcquire::Blocked;
        }
        if let Some(ip) = ip_counters
            && !try_increment_with_waiter(
                &ip.upstream_sockets,
                self.ip_upstream_cap,
                &self.has_upstream_waiters,
            )
        {
            return SocketAcquire::Blocked;
        }
        if !try_increment_with_waiter(
            &self.upstream_sockets,
            self.max_upstream_sockets,
            &self.has_upstream_waiters,
        ) {
            self.release_upstream_sockets(0, ip_counters);
            return SocketAcquire::Blocked;
        }
        SocketAcquire::Acquired(UpstreamSlot {
            shared: self.clone(),
            ip_counters: ip_counters.cloned(),
        })
    }

    /// Reserves one open static file slot under both the global and per-IP gates and open-file caps.
    pub(crate) fn try_acquire_file(
        self: &Arc<Self>,
        ip_counters: Option<&Arc<IpCounters>>,
    ) -> Option<OpenFileGuard> {
        if !self.passes_memory_gates(ip_counters) {
            return None;
        }
        if let Some(ip) = ip_counters
            && !try_increment_with_waiter(&ip.files, self.ip_file_cap, &self.has_file_waiters)
        {
            return None;
        }
        if !try_increment_with_waiter(
            &self.open_files,
            self.max_open_files,
            &self.has_file_waiters,
        ) {
            self.release_files(0, ip_counters);
            return None;
        }
        Some(OpenFileGuard {
            shared: self.clone(),
            ip_counters: ip_counters.cloned(),
        })
    }

    pub(crate) fn try_acquire_router_job(
        self: &Arc<Self>,
        ip_counters: Option<&Arc<IpCounters>>,
        bound: usize,
    ) -> Option<RouterJobSlot> {
        debug_assert!(bound > 0);
        let mut refusal = self.find_job_refusal(ip_counters, bound, Ordering::Relaxed);
        loop {
            if let Some(waiters) = refusal
                && confirm_job_refusal(waiters, || {
                    self.find_job_refusal(ip_counters, bound, Ordering::SeqCst)
                })
            {
                return None;
            }
            // @INVARIANT A compare and swap that loses takes back its counters before its flag is stored, so the
            // releases of the take-back do not wake the attempt that made them
            match self.try_take_router_job(ip_counters, bound) {
                Ok(slot) => return Some(slot),
                Err(waiters) => refusal = Some(waiters),
            }
        }
    }

    /// Charges `len` bytes of a request head without a refusal, counted as waiting until its job passes its gate.
    pub(crate) fn charge_waiting(
        self: &Arc<Self>,
        ip_counters: Option<&Arc<IpCounters>>,
        len: usize,
    ) -> MemoryGuard {
        self.add_waiting(len, ip_counters);
        self.add_memory(len, ip_counters);
        MemoryGuard {
            shared: self.clone(),
            ip_counters: ip_counters.cloned(),
            bytes: len,
            waiting: len,
        }
    }

    /// Reserves the need of a request with a body, `len` bytes of its charged head and its body, as waiting bytes in a
    /// new guard when they fit. A pre-check that only reads comes first, so a refused request does not move a counter.
    /// The counters of the IP move before those of the server, `waiting` before the memory on each scope, and a compare
    /// and swap that loses takes back what it added in the reverse order. With `arms_waiter`, a body that can park
    /// stores `has_body_waiters` after a refusal and reads its room again.
    pub(crate) fn try_reserve_body(
        self: &Arc<Self>,
        ip_counters: Option<&Arc<IpCounters>>,
        len: usize,
        arms_waiter: bool,
    ) -> Option<MemoryGuard> {
        let reads_room = |order| self.fits_body(ip_counters, len, order);
        let try_add = || self.try_add_body(ip_counters, len);
        let is_reserved = if arms_waiter {
            try_until_refused(&self.has_body_waiters, reads_room, try_add)
        } else {
            reads_room(Ordering::Relaxed) && try_add()
        };
        is_reserved.then(|| MemoryGuard {
            shared: self.clone(),
            ip_counters: ip_counters.cloned(),
            bytes: len,
            waiting: len,
        })
    }

    pub(crate) fn record_handler_panic(&self, text: String, now: Instant) {
        *self
            .last_handler_panic
            .lock()
            .expect("handler panic text poisoned") = Some(text);
        self.handler_panics.fetch_add(1, Ordering::SeqCst);
        self.arm_summary(now);
    }

    pub(crate) fn record_busy(&self, reason: BusyReason, now: Instant) {
        self.busy[reason as usize].fetch_add(1, Ordering::SeqCst);
        self.arm_summary(now);
    }

    pub(crate) fn record_gate_timeouts(&self, count: usize, now: Instant) {
        if count > 0 {
            self.gate_timeouts.fetch_add(count as u64, Ordering::SeqCst);
            self.arm_summary(now);
        }
    }

    pub(crate) fn record_queued(&self, gate: Gate, now: Instant) {
        self.queued[gate as usize].fetch_add(1, Ordering::SeqCst);
        self.arm_summary(now);
    }

    pub(crate) fn record_upstream_failure(&self, address: String, error: String, now: Instant) {
        {
            let mut failures = self
                .upstream_failures
                .lock()
                .expect("upstream failures poisoned");
            match failures.iter_mut().find(|entry| entry.address == address) {
                Some(entry) => {
                    entry.count += 1;
                    entry.last = error;
                }
                None => failures.push(UpstreamFailures {
                    address,
                    count: 1,
                    last: error,
                }),
            }
        }
        self.arm_summary(now);
    }

    pub(crate) fn record_bound_rise(
        &self,
        slug: &str,
        op: &'static str,
        pattern: &str,
        bound: usize,
        now: Instant,
    ) {
        {
            let mut rises = self.bound_rises.lock().expect("bound rises poisoned");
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
        is_validated: bool,
        now: Instant,
    ) -> QuicDecision {
        let reject = |reason| {
            if is_validated {
                QuicDecision::Refuse(reason)
            } else {
                QuicDecision::Ignore(reason)
            }
        };
        if self.active_connections.load(Ordering::Relaxed) >= self.limits.max_connections {
            return reject(RejectionReason::MaxConnections);
        }
        // @SECURITY Keep `per_ip` read-only before handshake `Connected` even when `is_validated` holds so spoofed
        // Initials carrying harvested `NEW_TOKEN`s cannot consume a victim IP's connection slots or handshake budget
        if let Err(reason) = self.check_ip_room(ip_key, now) {
            return reject(reason);
        }
        // @SECURITY Cap validated half-open handshakes at one quarter of `max_connections` so banked `NEW_TOKEN` bursts
        // from one IP cannot starve TCP or established QUIC admissions
        let half_open_cap = if is_validated {
            (self.limits.max_connections / 4).max(1)
        } else {
            RETRY_THRESHOLD
        };
        if !try_increment_bounded(&self.half_open_quic, half_open_cap) {
            return if is_validated {
                reject(RejectionReason::MaxConnections)
            } else {
                QuicDecision::Retry
            };
        }
        if !try_increment_bounded(&self.active_connections, self.limits.max_connections) {
            self.half_open_quic.fetch_sub(1, Ordering::Relaxed);
            return reject(RejectionReason::MaxConnections);
        }
        QuicDecision::Accept(PeerGuard::new(self.clone(), None, None, false))
    }

    pub(crate) fn admit_tcp(
        self: &Arc<Self>,
        ip_key: IpKey,
        now: Instant,
    ) -> Result<PeerGuard, RejectionReason> {
        if self.active_connections.load(Ordering::Relaxed) >= self.limits.max_connections {
            return Err(RejectionReason::MaxConnections);
        }
        if !try_increment_bounded(&self.active_tcp_connections, self.max_tcp_connections) {
            return Err(RejectionReason::MaxConnections);
        }
        if !try_increment_bounded(&self.active_connections, self.limits.max_connections) {
            self.active_tcp_connections.fetch_sub(1, Ordering::Relaxed);
            return Err(RejectionReason::MaxConnections);
        }
        let counters = self.try_claim_ip(ip_key, now, true).inspect_err(|_| {
            self.active_tcp_connections.fetch_sub(1, Ordering::Relaxed);
            self.active_connections.fetch_sub(1, Ordering::Relaxed);
        })?;
        Ok(PeerGuard::new(
            self.clone(),
            Some(ip_key),
            Some(counters),
            true,
        ))
    }

    /// Counts one rejection on the cache line of `worker`, so workers rejecting a flood do not share a written line.
    pub(crate) fn record_rejection(&self, worker: usize, reason: RejectionReason, now: Instant) {
        self.rejections[worker].0[reason as usize].fetch_add(1, Ordering::SeqCst);
        self.arm_summary(now);
    }

    pub(crate) fn record_accept_pause(&self, error: &io::Error, now: Instant) {
        self.last_accept_error
            .store(error.raw_os_error().unwrap_or(0), Ordering::SeqCst);
        self.accept_pauses.fetch_add(1, Ordering::SeqCst);
        self.arm_summary(now);
    }

    pub(crate) fn find_next_housekeeping_at(&self, now: Instant, now_secs: u64) -> Option<Instant> {
        let state = self.housekeeping.lock().expect("housekeeping poisoned");
        let wait_secs = state
            .next_expiry_warning_secs
            .saturating_sub(now_secs)
            .min(MAX_EXPIRY_POLL_SECS);
        let expiry_at = now.checked_add(Duration::from_secs(wait_secs));
        [state.next_summary_at, expiry_at]
            .into_iter()
            .flatten()
            .min()
    }

    pub(crate) fn run_housekeeping(&self, now: Instant, now_secs: u64) -> Vec<String> {
        let mut lines = Vec::new();
        let should_sweep_ips = {
            let mut state = self.housekeeping.lock().expect("housekeeping poisoned");
            if state.next_summary_at.is_some_and(|at| now >= at) {
                state.next_summary_at = None;
                self.summary_armed.store(false, Ordering::SeqCst);
                let window = if state.is_immediate {
                    String::new()
                } else {
                    format!(" in last {}s", REJECTION_SUMMARY_INTERVAL.as_secs())
                };
                lines.extend(self.take_rejection_summary(&window));
                lines.extend(self.take_accept_pause_summary(&window));
                lines.extend(self.take_handler_panic_summary(&window));
                lines.extend(self.take_upstream_failure_summary(&window));
                lines.extend(self.take_busy_summary(&window));
                lines.extend(self.take_gate_timeout_summary(&window));
                lines.extend(self.take_queued_summary(&window));
                lines.extend(self.take_bound_rise_summary());
                if !lines.is_empty() {
                    state.last_summary_at = Some(now);
                }
            }
            if now_secs >= state.next_expiry_warning_secs {
                lines.push(format_expiry_warning(self.not_after, now_secs));
                state.next_expiry_warning_secs = now_secs.saturating_add(SECS_PER_DAY);
            }
            let due = state.last_ip_sweep_at.is_none_or(|last| {
                now.saturating_duration_since(last) >= REJECTION_SUMMARY_INTERVAL
            });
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

    /// Arms the first summary at `now` and the first one after 60 s of silence, and a rollup 60 s after the last
    /// summary inside them, so a flood prints one batch of lines a minute.
    fn arm_summary(&self, now: Instant) {
        if self.summary_armed.load(Ordering::SeqCst) {
            return;
        }
        let should_wake = {
            let mut state = self.housekeeping.lock().expect("housekeeping poisoned");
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
        for worker in &self.rejections {
            for (slot, counter) in counts.iter_mut().zip(&worker.0) {
                *slot += counter.swap(0, Ordering::SeqCst);
            }
        }
        let labels = RejectionReason::ALL.map(RejectionReason::label);
        format_reason_line("rejected", "connection", window, &labels, &counts)
    }

    fn take_accept_pause_summary(&self, window: &str) -> Option<String> {
        let pauses = self.accept_pauses.swap(0, Ordering::SeqCst);
        if pauses == 0 {
            return None;
        }
        let mut line = format!(
            "TCP accept paused {}{window}",
            format_count(pauses as usize, "time")
        );
        let code = self.last_accept_error.load(Ordering::SeqCst);
        if code != 0 {
            let _ = write!(line, ", last error: {}", io::Error::from_raw_os_error(code));
        }
        Some(line)
    }

    fn take_handler_panic_summary(&self, window: &str) -> Option<String> {
        let panics = self.handler_panics.swap(0, Ordering::SeqCst);
        if panics == 0 {
            return None;
        }
        let last = self
            .last_handler_panic
            .lock()
            .expect("handler panic text poisoned")
            .take()
            .unwrap_or_default();
        Some(format!(
            "handler panicked {}{window}, last: {last}",
            format_count(panics as usize, "time")
        ))
    }

    fn take_upstream_failure_summary(&self, window: &str) -> Vec<String> {
        let failures = mem::take(
            &mut *self
                .upstream_failures
                .lock()
                .expect("upstream failures poisoned"),
        );
        failures
            .into_iter()
            .map(|entry| {
                format!(
                    "upstream {} failed {}{window}, last: {}",
                    entry.address,
                    format_count(entry.count as usize, "time"),
                    entry.last
                )
            })
            .collect()
    }

    fn take_busy_summary(&self, window: &str) -> Option<String> {
        let counts = self
            .busy
            .each_ref()
            .map(|counter| counter.swap(0, Ordering::SeqCst));
        let labels = BusyReason::ALL.map(BusyReason::label);
        format_reason_line("returned Busy for", "request", window, &labels, &counts)
    }

    fn take_gate_timeout_summary(&self, window: &str) -> Option<String> {
        let timeouts = self.gate_timeouts.swap(0, Ordering::SeqCst);
        (timeouts > 0).then(|| {
            format!(
                "returned Timeout for {}{window} (upstream_socket_gate)",
                format_count(timeouts as usize, "request")
            )
        })
    }

    fn take_queued_summary(&self, window: &str) -> Option<String> {
        let counts = self
            .queued
            .each_ref()
            .map(|counter| counter.swap(0, Ordering::SeqCst));
        let labels = Gate::ALL.map(Gate::label);
        format_reason_line("queued", "operation", window, &labels, &counts)
    }

    fn take_bound_rise_summary(&self) -> Vec<String> {
        let rises = mem::take(&mut *self.bound_rises.lock().expect("bound rises poisoned"));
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

    fn read_memory_gates(&self, ip_counters: Option<&Arc<IpCounters>>, order: Ordering) -> bool {
        let used = self.memory_used.load(order);
        let waiting = self.waiting_request_bytes.load(order);
        if !gate_passes(used, waiting, self.rules.cap) {
            return false;
        }
        ip_counters.is_none_or(|ip| {
            let used = ip.memory.load(order);
            let waiting = ip.waiting.load(order);
            gate_passes(used, waiting, self.rules.ip_cap)
        })
    }

    fn find_job_refusal(
        &self,
        ip_counters: Option<&Arc<IpCounters>>,
        bound: usize,
        order: Ordering,
    ) -> Option<&AtomicBool> {
        let rules = self.rules;
        if let Some(ip) = ip_counters {
            let jobs = ip.router_jobs.load(order);
            let used = ip.memory.load(order);
            let waiting = ip.waiting.load(order);
            if jobs >= self.ip_router_job_cap
                || !job_passes(used, waiting, rules.ip_cap, bound, jobs == 0)
            {
                return Some(&self.has_ip_job_waiters);
            }
        }
        let jobs = self.router_jobs.load(order);
        let reserved = self.router_reserved_bytes.load(order);
        let used = self.memory_used.load(order);
        let waiting = self.waiting_request_bytes.load(order);
        let passes = jobs < self.max_router_jobs
            && fits_router_reserved(reserved, bound, rules.cap)
            && job_passes(used, waiting, rules.cap, bound, reserved == 0);
        (!passes).then_some(&self.has_job_waiters)
    }

    fn try_take_router_job(
        self: &Arc<Self>,
        ip_counters: Option<&Arc<IpCounters>>,
        bound: usize,
    ) -> Result<RouterJobSlot, &AtomicBool> {
        let rules = self.rules;
        if let Some(ip) = ip_counters {
            let Ok(jobs) = ip
                .router_jobs
                .try_update(Ordering::SeqCst, Ordering::SeqCst, |jobs| {
                    (jobs < self.ip_router_job_cap).then_some(jobs + 1)
                })
            else {
                return Err(&self.has_ip_job_waiters);
            };
            if !try_add_within(&ip.memory, bound, |used| {
                let waiting = ip.waiting.load(Ordering::SeqCst);
                job_passes(used, waiting, rules.ip_cap, bound, jobs == 0)
            }) {
                self.release_router_jobs(0, 0, ip_counters);
                return Err(&self.has_ip_job_waiters);
            }
        }
        let take_back = |jobs: usize, reserved: usize| {
            self.release_router_jobs(jobs, reserved, None);
            self.release_scope_memory(0, bound, ip_counters);
            self.release_router_jobs(0, 0, ip_counters);
            &self.has_job_waiters
        };
        if !try_add_within(&self.router_jobs, 1, |jobs| jobs < self.max_router_jobs) {
            return Err(take_back(0, 0));
        }
        // @INVARIANT Every slot reserves its bound with its count, so `router_reserved_bytes == 0` before the add is the
        // first job of the server, and of two attempts that admit at once one of them reads it
        let Ok(reserved) =
            self.router_reserved_bytes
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
        Ok(RouterJobSlot {
            shared: self.clone(),
            ip_counters: ip_counters.cloned(),
            bound,
            reserved: bound,
        })
    }

    fn fits_body(
        &self,
        ip_counters: Option<&Arc<IpCounters>>,
        len: usize,
        order: Ordering,
    ) -> bool {
        let rules = self.rules;
        ip_counters.is_none_or(|ip| rules.fits_ip(ip.memory.load(order), len))
            && rules.fits_waiting(self.waiting_request_bytes.load(order), len)
            && rules.fits_global(self.memory_used.load(order), len)
    }

    fn try_add_body(&self, ip_counters: Option<&Arc<IpCounters>>, len: usize) -> bool {
        let rules = self.rules;
        if let Some(ip) = ip_counters {
            ip.waiting.fetch_add(len, Ordering::SeqCst);
            if !try_add_within(&ip.memory, len, |ip_used| rules.fits_ip(ip_used, len)) {
                ip.waiting.fetch_sub(len, Ordering::SeqCst);
                return false;
            }
        }
        let take_back_ip = || {
            if let Some(ip) = ip_counters {
                self.release_scope_memory(0, len, ip_counters);
                ip.waiting.fetch_sub(len, Ordering::SeqCst);
            }
        };
        if !try_add_within(&self.waiting_request_bytes, len, |waiting| {
            rules.fits_waiting(waiting, len)
        }) {
            take_back_ip();
            return false;
        }
        if !try_add_within(&self.memory_used, len, |used| rules.fits_global(used, len)) {
            self.remove_waiting(len, None);
            take_back_ip();
            return false;
        }
        true
    }

    fn reads_smallest_body_room(&self, order: Ordering) -> bool {
        self.waiting_request_bytes.load(order) < self.rules.waiting_bound
            && self.memory_used.load(order) < self.rules.cap
    }

    fn reads_smallest_job_room(&self, order: Ordering) -> bool {
        let jobs = self.router_jobs.load(order);
        let reserved = self.router_reserved_bytes.load(order);
        let used = self.memory_used.load(order);
        let waiting = self.waiting_request_bytes.load(order);
        jobs < self.max_router_jobs
            && fits_router_reserved(reserved, STATIC_CHUNK_SIZE, self.rules.cap)
            && passes_smallest_job(used, waiting, self.rules.cap, reserved == 0)
    }

    fn reads_ip_smallest_job_room(&self, ip: &IpCounters, order: Ordering) -> bool {
        let jobs = ip.router_jobs.load(order);
        let used = ip.memory.load(order);
        let waiting = ip.waiting.load(order);
        jobs < self.ip_router_job_cap
            && passes_smallest_job(used, waiting, self.rules.ip_cap, jobs == 0)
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

    fn remove_waiting(&self, len: usize, ip_counters: Option<&Arc<IpCounters>>) {
        if len == 0 {
            return;
        }
        self.waiting_request_bytes.fetch_sub(len, Ordering::SeqCst);
        if let Some(ip) = ip_counters {
            ip.waiting.fetch_sub(len, Ordering::SeqCst);
        }
        if take_waiters_when(&self.has_body_waiters, || {
            self.reads_smallest_body_room(Ordering::SeqCst)
        }) {
            self.wake_all_workers();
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

    fn lock_ip_shard(&self, ip_key: IpKey) -> MutexGuard<'_, HashMap<IpKey, IpEntry>> {
        let shard = self.ip_hasher.hash_one(ip_key) as usize % IP_SHARDS;
        lock_ip_table(&self.per_ip[shard].0)
    }

    fn check_ip_room(&self, ip_key: IpKey, now: Instant) -> Result<(), RejectionReason> {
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
            .or_insert_with(|| IpEntry::new(now))
            .counters
            .clone()
    }

    fn try_claim_ip(
        &self,
        ip_key: IpKey,
        now: Instant,
        check_memory: bool,
    ) -> Result<Arc<IpCounters>, RejectionReason> {
        let mut table = self.lock_ip_shard(ip_key);
        self.evict_idle_ips_if_full(&mut table, ip_key, now);
        let entry = table.entry(ip_key).or_insert_with(|| IpEntry::new(now));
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

    fn evict_idle_ips_if_full(
        &self,
        table: &mut HashMap<IpKey, IpEntry>,
        ip_key: IpKey,
        now: Instant,
    ) {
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

    /// Wakes peers waiting on the global or per-IP cap when usage crosses below it, gate waiters when a scope at or
    /// over its cap opens its gate, the job waiters of a scope whenever the smallest job passes on it after the
    /// release, and the body waiters whenever a body of 1 byte fits the server after it. A closed gate implies
    /// `used >= cap`, and a release is the sole event that opens a gate or the room of the jobs, so every waiting worker
    /// wakes.
    fn release_scope_memory(
        &self,
        global_delta: usize,
        ip_delta: usize,
        ip_counters: Option<&Arc<IpCounters>>,
    ) {
        let ip_counters = ip_counters.filter(|_| ip_delta > 0);
        if global_delta == 0 && ip_counters.is_none() {
            return;
        }
        let mut is_crossed = false;
        let mut is_opened = false;
        if global_delta > 0 {
            let cap = self.rules.cap;
            let prev = self.memory_used.fetch_sub(global_delta, Ordering::SeqCst);
            let waiting = self.waiting_request_bytes.load(Ordering::SeqCst);
            is_crossed = prev >= cap && prev - global_delta < cap;
            is_opened = prev >= cap && gate_passes(prev - global_delta, waiting, cap);
        }
        if let Some(ip) = ip_counters {
            let ip_cap = self.rules.ip_cap;
            let prev = ip.memory.fetch_sub(ip_delta, Ordering::SeqCst);
            let waiting = ip.waiting.load(Ordering::SeqCst);
            is_crossed |= prev >= ip_cap && prev - ip_delta < ip_cap;
            is_opened |= prev >= ip_cap && gate_passes(prev - ip_delta, waiting, ip_cap);
        }
        let wakes_readers = is_crossed && self.has_memory_waiters.swap(false, Ordering::SeqCst);
        let wakes_gates = is_opened && self.has_gate_waiters.swap(false, Ordering::SeqCst);
        let wakes_jobs = take_waiters_when(&self.has_job_waiters, || {
            self.reads_smallest_job_room(Ordering::SeqCst)
        });
        let wakes_ip_jobs = ip_counters.is_some_and(|ip| {
            take_waiters_when(&self.has_ip_job_waiters, || {
                self.reads_ip_smallest_job_room(ip, Ordering::SeqCst)
            })
        });
        let wakes_bodies = take_waiters_when(&self.has_body_waiters, || {
            self.reads_smallest_body_room(Ordering::SeqCst)
        });
        if wakes_readers || wakes_gates || wakes_jobs || wakes_ip_jobs || wakes_bodies {
            self.wake_all_workers();
        }
    }

    /// Releases `reserved` bytes of `router_reserved_bytes` before the count of the server, and wakes the job waiters
    /// of a scope whenever the smallest job passes on it after the release.
    fn release_router_jobs(
        &self,
        global_delta: usize,
        reserved: usize,
        ip_counters: Option<&Arc<IpCounters>>,
    ) {
        if reserved > 0 {
            self.router_reserved_bytes
                .fetch_sub(reserved, Ordering::SeqCst);
        }
        let wakes_jobs = global_delta > 0 && {
            self.router_jobs.fetch_sub(global_delta, Ordering::SeqCst);
            take_waiters_when(&self.has_job_waiters, || {
                self.reads_smallest_job_room(Ordering::SeqCst)
            })
        };
        let wakes_ip_jobs = ip_counters.is_some_and(|ip| {
            ip.router_jobs.fetch_sub(1, Ordering::SeqCst);
            take_waiters_when(&self.has_ip_job_waiters, || {
                self.reads_ip_smallest_job_room(ip, Ordering::SeqCst)
            })
        });
        if wakes_jobs || wakes_ip_jobs {
            self.wake_all_workers();
        }
    }

    fn release_upstream_sockets(&self, global_delta: usize, ip_counters: Option<&Arc<IpCounters>>) {
        let global_crossed = global_delta > 0 && {
            let prev = self
                .upstream_sockets
                .fetch_sub(global_delta, Ordering::SeqCst);
            prev >= self.max_upstream_sockets && prev - global_delta < self.max_upstream_sockets
        };
        let ip_crossed = ip_counters.is_some_and(|ip| {
            let prev = ip.upstream_sockets.fetch_sub(1, Ordering::SeqCst);
            prev >= self.ip_upstream_cap && prev - 1 < self.ip_upstream_cap
        });
        if (global_crossed || ip_crossed) && self.has_upstream_waiters.swap(false, Ordering::SeqCst)
        {
            self.wake_all_workers();
        }
    }

    fn release_files(&self, global_delta: usize, ip_counters: Option<&Arc<IpCounters>>) {
        let global_crossed = if global_delta > 0 {
            let prev = self.open_files.fetch_sub(global_delta, Ordering::SeqCst);
            prev >= self.max_open_files && prev - global_delta < self.max_open_files
        } else {
            false
        };
        let ip_crossed = ip_counters.is_some_and(|ip| {
            let prev = ip.files.fetch_sub(1, Ordering::SeqCst);
            prev >= self.ip_file_cap && prev - 1 < self.ip_file_cap
        });
        if (global_crossed || ip_crossed) && self.has_file_waiters.swap(false, Ordering::SeqCst) {
            self.wake_all_workers();
        }
    }
}

#[rustfmt::skip]
pub(crate) struct PeerGuard {
    shared            : Arc<SharedLimits>,
    accounted_bytes   : usize,
    accounted_waiting : usize,
    counted_ip        : Option<IpKey>,
    ip_counters       : Option<Arc<IpCounters>>,
    is_handshaking    : bool,
    is_tcp            : bool,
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

    pub(crate) fn should_pause_for_memory(&self) -> bool {
        self.shared
            .should_pause_for_memory(self.ip_counters.as_ref())
    }

    pub(crate) fn passes_memory_gates(&self) -> bool {
        self.shared.passes_memory_gates(self.ip_counters.as_ref())
    }

    pub(crate) fn charge_waiting(&self, len: usize) -> MemoryGuard {
        self.shared.charge_waiting(self.ip_counters.as_ref(), len)
    }

    pub(crate) fn is_oversized(&self, len: usize) -> bool {
        self.shared.rules.is_oversized(len)
    }

    pub(crate) fn try_reserve_body(&self, len: usize, arms_waiter: bool) -> Option<MemoryGuard> {
        self.shared
            .try_reserve_body(self.ip_counters.as_ref(), len, arms_waiter)
    }

    pub(crate) fn is_stream_share_full(&self) -> bool {
        self.shared.is_stream_share_full(self.ip_counters.as_ref())
    }

    pub(crate) fn record_busy(&self, reason: BusyReason, now: Instant) {
        self.shared.record_busy(reason, now);
    }

    // @SECURITY Attach per-IP memory and open-file counters as soon as a single-use 0-RTT session ticket opens an early
    // stream so 0-RTT `QUERY` bursts obey per-IP file and memory shares before `Connected` claims connection slots
    pub(crate) fn bind_early_ip(&mut self, ip_key: IpKey, now: Instant) {
        if self.ip_counters.is_some() {
            return;
        }
        let counters = self.shared.bind_ip_counters(ip_key, now);
        self.attach_ip_counters(counters);
    }

    pub(crate) fn admit_ip(&mut self, ip_key: IpKey, now: Instant) -> Result<(), RejectionReason> {
        if self.counted_ip.is_some() {
            return Ok(());
        }
        let check_memory = self.ip_counters.is_none();
        let counters = self.shared.try_claim_ip(ip_key, now, check_memory)?;
        if self.ip_counters.is_none() {
            self.attach_ip_counters(counters);
        }
        self.counted_ip = Some(ip_key);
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
            self.shared
                .add_memory(live_bytes - self.accounted_bytes, ip_counters);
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

    fn new(
        shared: Arc<SharedLimits>,
        counted_ip: Option<IpKey>,
        ip_counters: Option<Arc<IpCounters>>,
        is_tcp: bool,
    ) -> Self {
        Self {
            shared,
            accounted_bytes: 0,
            accounted_waiting: 0,
            counted_ip,
            ip_counters,
            is_handshaking: !is_tcp,
            is_tcp,
        }
    }

    fn attach_ip_counters(&mut self, counters: Arc<IpCounters>) {
        counters
            .waiting
            .fetch_add(self.accounted_waiting, Ordering::SeqCst);
        counters
            .memory
            .fetch_add(self.accounted_bytes, Ordering::SeqCst);
        self.ip_counters = Some(counters);
    }
}

impl Drop for PeerGuard {
    fn drop(&mut self) {
        self.finish_handshake();
        self.sync_memory(0, 0);
        if let Some(ip_key) = self.counted_ip.take() {
            self.shared.release_ip(ip_key);
        }
        if self.is_tcp {
            self.shared
                .active_tcp_connections
                .fetch_sub(1, Ordering::Relaxed);
        }
        self.shared
            .active_connections
            .fetch_sub(1, Ordering::Relaxed);
    }
}

pub(crate) struct OpenFileGuard {
    shared: Arc<SharedLimits>,
    ip_counters: Option<Arc<IpCounters>>,
}

impl Drop for OpenFileGuard {
    fn drop(&mut self) {
        self.shared.release_files(1, self.ip_counters.as_ref());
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
    pub(crate) fn shared(&self) -> &Arc<SharedLimits> {
        &self.shared
    }

    pub(crate) fn pass_gate(&mut self) {
        self.shared
            .remove_waiting(self.waiting, self.ip_counters.as_ref());
        self.waiting = 0;
    }

    pub(crate) fn len(&self) -> usize {
        self.bytes
    }

    pub(crate) fn passes_gates(&self) -> bool {
        self.shared
            .read_memory_gates(self.ip_counters.as_ref(), Ordering::SeqCst)
    }

    pub(crate) fn grow(&mut self, len: usize) {
        self.shared.add_memory(len, self.ip_counters.as_ref());
        self.bytes += len;
    }

    /// Moves `len` of the counted bytes into a new guard on the same scopes, so the counters stay put.
    pub(crate) fn split_off(&mut self, len: usize) -> Self {
        self.bytes -= len;
        Self {
            shared: self.shared.clone(),
            ip_counters: self.ip_counters.clone(),
            bytes: len,
            waiting: 0,
        }
    }
}

impl Drop for MemoryGuard {
    fn drop(&mut self) {
        self.shared
            .release_memory(self.bytes, self.ip_counters.as_ref());
        self.shared
            .remove_waiting(self.waiting, self.ip_counters.as_ref());
    }
}

/// One router job slot, queued and running together, held until the handler of its job returns, with the reply bound
/// of its route reserved on the memory of the server and of its IP.
pub(crate) struct RouterJobSlot {
    shared: Arc<SharedLimits>,
    ip_counters: Option<Arc<IpCounters>>,
    bound: usize,
    reserved: usize,
}

impl RouterJobSlot {
    pub(crate) fn bound(&self) -> usize {
        self.bound
    }

    pub(crate) fn take_reply(&mut self, len: usize) -> MemoryGuard {
        let held = len.min(self.reserved);
        self.reserved -= held;
        self.shared
            .add_memory(len - held, self.ip_counters.as_ref());
        MemoryGuard {
            shared: self.shared.clone(),
            ip_counters: self.ip_counters.clone(),
            bytes: len,
            waiting: 0,
        }
    }
}

impl Drop for RouterJobSlot {
    fn drop(&mut self) {
        let ip_counters = self.ip_counters.as_ref();
        self.shared.release_memory(self.reserved, ip_counters);
        self.shared.release_router_jobs(1, self.bound, ip_counters);
    }
}

pub(crate) struct UpstreamSlot {
    shared: Arc<SharedLimits>,
    ip_counters: Option<Arc<IpCounters>>,
}

impl Drop for UpstreamSlot {
    fn drop(&mut self) {
        self.shared
            .release_upstream_sockets(1, self.ip_counters.as_ref());
    }
}

struct UpstreamFailures {
    address: String,
    count: u64,
    last: String,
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
    fn new(now: Instant) -> Self {
        Self {
            connections: 0,
            window_start: now,
            handshakes: 0,
            counters: Arc::new(IpCounters::default()),
        }
    }
}

#[rustfmt::skip]
struct Housekeeping {
    next_summary_at          : Option<Instant>,
    last_summary_at          : Option<Instant>,
    is_immediate             : bool,
    last_ip_sweep_at         : Option<Instant>,
    next_expiry_warning_secs : u64,
}

/// Aligns a value to 128 bytes so another value does not share its cache lines, since x86 cores prefetch lines in pairs.
#[repr(align(128))]
struct CacheAligned<T>(T);

fn try_increment_bounded(counter: &AtomicUsize, cap: usize) -> bool {
    counter
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
            (current < cap).then_some(current + 1)
        })
        .is_ok()
}

fn try_increment_with_waiter(counter: &AtomicUsize, cap: usize, waiter_flag: &AtomicBool) -> bool {
    if try_increment_bounded(counter, cap) {
        return true;
    }
    // @INVARIANT `SeqCst` retry preserves StoreLoad ordering on ARM64 after arming the waiter flag
    waiter_flag.store(true, Ordering::SeqCst);
    counter
        .try_update(Ordering::SeqCst, Ordering::SeqCst, |current| {
            (current < cap).then_some(current + 1)
        })
        .is_ok()
}

fn has_room_with_waiter(counter: &AtomicUsize, cap: usize, waiter_flag: &AtomicBool) -> bool {
    if counter.load(Ordering::Relaxed) < cap {
        return true;
    }
    waiter_flag.store(true, Ordering::SeqCst);
    counter.load(Ordering::SeqCst) < cap
}

fn try_add_within(counter: &AtomicUsize, len: usize, fits: impl Fn(usize) -> bool) -> bool {
    counter
        .try_update(Ordering::SeqCst, Ordering::SeqCst, |current| {
            fits(current).then_some(current + len)
        })
        .is_ok()
}

fn passes_smallest_job(used: usize, waiting: usize, cap: usize, is_idle: bool) -> bool {
    gate_passes(used, waiting, cap)
        && (is_idle || gate_passes(used.saturating_add(STATIC_CHUNK_SIZE), waiting, cap))
}

fn confirm_job_refusal<'a>(
    mut waiters: &'a AtomicBool,
    mut read_again: impl FnMut() -> Option<&'a AtomicBool>,
) -> bool {
    loop {
        // @INVARIANT `SeqCst` retry preserves StoreLoad ordering on ARM64 after arming the waiter flag
        waiters.store(true, Ordering::SeqCst);
        match read_again() {
            None => return false,
            Some(refusal) if ptr::eq(refusal, waiters) => return true,
            Some(refusal) => waiters = refusal,
        }
    }
}

/// Tries `try_add` while `reads_room` passes, and stores `waiters` before each read after the first, so a release
/// between a refusal and the store wakes the attempt. Returns `false` once a read after the store refuses.
fn try_until_refused(
    waiters: &AtomicBool,
    mut reads_room: impl FnMut(Ordering) -> bool,
    mut try_add: impl FnMut() -> bool,
) -> bool {
    if reads_room(Ordering::Relaxed) && try_add() {
        return true;
    }
    loop {
        // @INVARIANT `SeqCst` retry preserves StoreLoad ordering on ARM64 after arming the waiter flag
        waiters.store(true, Ordering::SeqCst);
        if !reads_room(Ordering::SeqCst) {
            return false;
        }
        if try_add() {
            return true;
        }
    }
}

/// Clears a flag of waiters when `passes` holds. The flag is read first, so a release while the flag is clear reads one
/// flag and leaves its cache line shared. It follows the store of the release, as the counters do.
fn take_waiters_when(waiters: &AtomicBool, passes: impl FnOnce() -> bool) -> bool {
    waiters.load(Ordering::SeqCst) && passes() && waiters.swap(false, Ordering::SeqCst)
}

fn format_bound(bytes: usize) -> String {
    if bytes >= 1 << 20 {
        format!("{} MiB", bytes >> 20)
    } else {
        format!("{} KiB", bytes >> 10)
    }
}

/// A count without an open file limit to fit it can reach `usize::MAX`, so the product goes through `u128`, and with
/// `share_num <= share_den` the share fits a `usize`.
fn calculate_share(count: usize, share_num: usize, share_den: usize) -> usize {
    (count as u128 * share_num as u128 / share_den as u128) as usize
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

fn lock_ip_table(
    shard: &Mutex<HashMap<IpKey, IpEntry>>,
) -> MutexGuard<'_, HashMap<IpKey, IpEntry>> {
    shard.lock().expect("per-IP table poisoned")
}

fn is_ip_retained(entry: &IpEntry) -> bool {
    entry.connections > 0 || Arc::strong_count(&entry.counters) > 1
}

fn sweep_expired_ips(table: &mut HashMap<IpKey, IpEntry>, now: Instant) {
    table.retain(|_, entry| {
        is_ip_retained(entry)
            || now.saturating_duration_since(entry.window_start) < HANDSHAKE_WINDOW
    });
}

#[cfg(test)]
impl MemoryRules {
    /// The fit of a body of `len` bytes as `try_reserve_body` applies it one counter at a time, exact on the global
    /// cap, on the IP share and on the bound of waiting bytes. A body of `0` bytes skips the rule and waits at its gate.
    pub(crate) fn body_fits(
        &self,
        used: usize,
        waiting: usize,
        ip_used: usize,
        len: usize,
    ) -> bool {
        len == 0
            || (self.fits_waiting(waiting, len)
                && self.fits_global(used, len)
                && self.fits_ip(ip_used, len))
    }
}

#[cfg(test)]
impl IpCounters {
    pub(crate) fn memory(&self) -> usize {
        self.memory.load(Ordering::SeqCst)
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
        self.open_files.load(Ordering::SeqCst)
    }

    pub(crate) fn max_open_files(&self) -> usize {
        self.max_open_files
    }

    pub(crate) fn tracked_ip_count(&self) -> usize {
        self.per_ip
            .iter()
            .map(|shard| lock_ip_table(&shard.0).len())
            .sum()
    }

    pub(crate) fn waiting_request_bytes(&self) -> usize {
        self.waiting_request_bytes.load(Ordering::SeqCst)
    }

    pub(crate) fn router_jobs(&self) -> usize {
        self.router_jobs.load(Ordering::SeqCst)
    }

    pub(crate) fn router_reserved_bytes(&self) -> usize {
        self.router_reserved_bytes.load(Ordering::SeqCst)
    }

    pub(crate) fn upstream_sockets(&self) -> usize {
        self.upstream_sockets.load(Ordering::SeqCst)
    }

    pub(crate) fn max_upstream_sockets(&self) -> usize {
        self.max_upstream_sockets
    }

    pub(crate) fn ip_upstream_cap(&self) -> usize {
        self.ip_upstream_cap
    }

    pub(crate) fn rules(&self) -> MemoryRules {
        self.rules
    }

    pub(crate) fn collect_counters(&self) -> CounterSnapshot {
        let mut snapshot = CounterSnapshot {
            memory_used: self.memory_used.load(Ordering::SeqCst),
            waiting_request_bytes: self.waiting_request_bytes.load(Ordering::SeqCst),
            open_files: self.open_files.load(Ordering::SeqCst),
            router_jobs: self.router_jobs.load(Ordering::SeqCst),
            router_reserved_bytes: self.router_reserved_bytes.load(Ordering::SeqCst),
            upstream_sockets: self.upstream_sockets.load(Ordering::SeqCst),
            active_connections: self.active_connections.load(Ordering::SeqCst),
            active_tcp_connections: self.active_tcp_connections.load(Ordering::SeqCst),
            half_open_quic: self.half_open_quic.load(Ordering::SeqCst),
            ..CounterSnapshot::default()
        };
        for shard in &self.per_ip {
            for entry in lock_ip_table(&shard.0).values() {
                snapshot.ip_connections += entry.connections;
                snapshot.ip_memory += entry.counters.memory.load(Ordering::SeqCst);
                snapshot.ip_waiting += entry.counters.waiting.load(Ordering::SeqCst);
                snapshot.ip_files += entry.counters.files.load(Ordering::SeqCst);
                snapshot.ip_router_jobs += entry.counters.router_jobs.load(Ordering::SeqCst);
                snapshot.ip_upstream_sockets +=
                    entry.counters.upstream_sockets.load(Ordering::SeqCst);
            }
        }
        snapshot
    }
}

#[cfg(any(test, fuzzing))]
#[rustfmt::skip]
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct CounterSnapshot {
    memory_used            : usize,
    waiting_request_bytes  : usize,
    open_files             : usize,
    router_jobs            : usize,
    router_reserved_bytes  : usize,
    upstream_sockets       : usize,
    active_connections     : usize,
    active_tcp_connections : usize,
    half_open_quic         : usize,
    ip_connections         : usize,
    ip_memory              : usize,
    ip_waiting             : usize,
    ip_files               : usize,
    ip_router_jobs         : usize,
    ip_upstream_sockets    : usize,
}

#[cfg(test)]
impl CounterSnapshot {
    pub(crate) fn ip_memory(&self) -> usize {
        self.ip_memory
    }

    /// The counters a request moves the same way on both transports, without the connection counts each transport
    /// keeps for itself and the memory, which QUIC and TCP buffer in different places.
    pub(crate) fn without_connections_and_memory(self) -> Self {
        Self {
            memory_used: 0,
            active_connections: 0,
            active_tcp_connections: 0,
            half_open_quic: 0,
            ip_connections: 0,
            ip_memory: 0,
            ..self
        }
    }
}

#[cfg(test)]
mod line;
#[cfg(test)]
mod tests;
