//! Shared cross-worker connection, per-IP, open-file, and memory admission limits with periodic log aggregation.
//! Unvalidated peer addresses stay outside the per-IP table until a token or completed handshake proves ownership.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use mio::Waker;

use crate::startup::{
    SECS_PER_DAY, ServerLimits, first_expiry_warning_secs, format_expiry_warning,
};

pub(crate) const RETRY_THRESHOLD: usize = 128;
pub(crate) const MAX_OPEN_STATIC_FILES: usize = 1024;
pub(crate) const HANDSHAKE_WINDOW: Duration = Duration::from_secs(10);
pub(crate) const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
pub(crate) const HEADER_TIMEOUT: Duration = Duration::from_secs(10);
pub(crate) const REJECTION_SUMMARY_INTERVAL: Duration = Duration::from_secs(60);
const MAX_EXPIRY_POLL_SECS: u64 = 365 * SECS_PER_DAY;
const REJECTION_COUNT: usize = 8;

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum IpKey {
    V4(u32),
    V6Prefix(u64),
}

impl IpKey {
    // @SECURITY Canonicalize IPv4-mapped IPv6 addresses first so dual-stack IPv4 peers bucket by /32 outside the zero /64
    pub(crate) fn from_ip(ip: IpAddr) -> Self {
        match ip.to_canonical() {
            IpAddr::V4(v4) => Self::V4(u32::from_be_bytes(v4.octets())),
            IpAddr::V6(v6) => {
                let [a, b, c, d, e, f, g, h, ..] = v6.octets();
                Self::V6Prefix(u64::from_be_bytes([a, b, c, d, e, f, g, h]))
            }
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum RejectionReason {
    MemoryCap = 0,
    MaxConnections = 1,
    PerIpConnections = 2,
    PerIpHandshakes = 3,
    HandshakeTimeout = 4,
    HeaderTimeout = 5,
    TlsOrAlpn = 6,
    ProtocolError = 7,
}

#[rustfmt::skip]
const REJECTION_REASONS: [(RejectionReason, &str); REJECTION_COUNT] = [
    (RejectionReason::MemoryCap,        "memory_cap"),
    (RejectionReason::MaxConnections,   "max_connections"),
    (RejectionReason::PerIpConnections, "per_ip_connections"),
    (RejectionReason::PerIpHandshakes,  "per_ip_handshakes"),
    (RejectionReason::HandshakeTimeout, "handshake_timeout"),
    (RejectionReason::HeaderTimeout,    "header_timeout"),
    (RejectionReason::TlsOrAlpn,        "tls_or_alpn"),
    (RejectionReason::ProtocolError,    "protocol_error"),
];

pub(crate) enum QuicDecision {
    Accept(PeerGuard),
    Retry,
    Refuse,
    Ignore,
}

struct IpEntry {
    connections: usize,
    window_start: Instant,
    handshakes: u32,
}

struct Housekeeping {
    next_summary_at: Option<Instant>,
    last_ip_sweep_at: Option<Instant>,
    next_expiry_warning_secs: u64,
}

#[rustfmt::skip]
pub(crate) struct SharedLimits {
    limits             : ServerLimits,
    not_after          : u64,
    memory_used        : AtomicUsize,
    active_connections : AtomicUsize,
    half_open_quic     : AtomicUsize,
    open_files         : AtomicUsize,
    has_memory_waiters : AtomicBool,
    has_file_waiters   : AtomicBool,
    summary_armed      : AtomicBool,
    rejections         : [AtomicU64; REJECTION_COUNT],
    wakers             : OnceLock<Vec<Arc<Waker>>>,
    per_ip             : Mutex<HashMap<IpKey, IpEntry>>,
    housekeeping       : Mutex<Housekeeping>,
}

impl SharedLimits {
    pub(crate) fn new(limits: ServerLimits, not_after: u64, startup_secs: u64) -> Arc<Self> {
        let warn_from = first_expiry_warning_secs(not_after);
        let next_expiry_warning_secs = if startup_secs >= warn_from {
            startup_secs.saturating_add(SECS_PER_DAY)
        } else {
            warn_from
        };
        Arc::new(Self {
            limits,
            not_after,
            memory_used: AtomicUsize::new(0),
            active_connections: AtomicUsize::new(0),
            half_open_quic: AtomicUsize::new(0),
            open_files: AtomicUsize::new(0),
            has_memory_waiters: AtomicBool::new(false),
            has_file_waiters: AtomicBool::new(false),
            summary_armed: AtomicBool::new(false),
            rejections: std::array::from_fn(|_| AtomicU64::new(0)),
            wakers: OnceLock::new(),
            per_ip: Mutex::new(HashMap::new()),
            housekeeping: Mutex::new(Housekeeping {
                next_summary_at: None,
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

    /// Arms cross-worker wakeup before re-reading `memory_used` so freeing threads cannot miss a sleeping waiter.
    pub(crate) fn should_pause_for_memory(&self) -> bool {
        if !self.is_over_memory_cap() {
            return false;
        }
        self.has_memory_waiters.store(true, Ordering::SeqCst);
        self.memory_used.load(Ordering::SeqCst) >= self.limits.max_memory_bytes
    }

    /// Reserves one open static file slot under both the global memory gate and `MAX_OPEN_STATIC_FILES`.
    pub(crate) fn try_acquire_file(self: &Arc<Self>) -> Option<OpenFileGuard> {
        if self.should_pause_for_memory() {
            return None;
        }
        if try_increment_bounded(&self.open_files, MAX_OPEN_STATIC_FILES) {
            return Some(OpenFileGuard(self.clone()));
        }
        // @INVARIANT `SeqCst` retry preserves StoreLoad ordering on ARM64 after arming `has_file_waiters`
        self.has_file_waiters.store(true, Ordering::SeqCst);
        self.open_files
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |current| {
                (current < MAX_OPEN_STATIC_FILES).then_some(current + 1)
            })
            .ok()
            .map(|_| OpenFileGuard(self.clone()))
    }

    pub(crate) fn admit_quic(
        self: &Arc<Self>,
        ip_key: IpKey,
        is_validated: bool,
        now: Instant,
    ) -> QuicDecision {
        let reject = |reason| {
            self.record_rejection(reason, now);
            if is_validated {
                QuicDecision::Refuse
            } else {
                QuicDecision::Ignore
            }
        };
        if self.is_over_memory_cap() {
            return reject(RejectionReason::MemoryCap);
        }
        if is_validated {
            if !try_increment_bounded(&self.active_connections, self.limits.max_connections) {
                return reject(RejectionReason::MaxConnections);
            }
            if let Err(reason) = self.try_claim_ip(ip_key, now) {
                self.active_connections.fetch_sub(1, Ordering::Relaxed);
                return reject(reason);
            }
            self.half_open_quic.fetch_add(1, Ordering::Relaxed);
            return QuicDecision::Accept(PeerGuard::new(self.clone(), Some(ip_key), true));
        }
        if self.active_connections.load(Ordering::Relaxed) >= self.limits.max_connections {
            return reject(RejectionReason::MaxConnections);
        }
        // @SECURITY Refuse amplification toward already-saturated validated buckets before issuing a Retry packet
        if let Err(reason) = self.check_ip_room(ip_key, now) {
            return reject(reason);
        }
        if !try_increment_bounded(&self.half_open_quic, RETRY_THRESHOLD) {
            return QuicDecision::Retry;
        }
        if !try_increment_bounded(&self.active_connections, self.limits.max_connections) {
            self.half_open_quic.fetch_sub(1, Ordering::Relaxed);
            return reject(RejectionReason::MaxConnections);
        }
        QuicDecision::Accept(PeerGuard::new(self.clone(), None, true))
    }

    pub(crate) fn admit_tcp(self: &Arc<Self>, ip_key: IpKey, now: Instant) -> Option<PeerGuard> {
        if self.is_over_memory_cap() {
            self.record_rejection(RejectionReason::MemoryCap, now);
            return None;
        }
        if !try_increment_bounded(&self.active_connections, self.limits.max_connections) {
            self.record_rejection(RejectionReason::MaxConnections, now);
            return None;
        }
        if let Err(reason) = self.try_claim_ip(ip_key, now) {
            self.active_connections.fetch_sub(1, Ordering::Relaxed);
            self.record_rejection(reason, now);
            return None;
        }
        Some(PeerGuard::new(self.clone(), Some(ip_key), false))
    }

    pub(crate) fn record_rejection(&self, reason: RejectionReason, now: Instant) {
        self.rejections[reason as usize].fetch_add(1, Ordering::SeqCst);
        if self.summary_armed.load(Ordering::SeqCst) {
            return;
        }
        let should_wake = {
            let mut state = self.housekeeping.lock().expect("housekeeping poisoned");
            if state.next_summary_at.is_none() && self.has_pending_rejections() {
                state.next_summary_at = Some(now + REJECTION_SUMMARY_INTERVAL);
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

    pub(crate) fn next_housekeeping_at(&self, now: Instant, now_secs: u64) -> Option<Instant> {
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
                if let Some(summary) = self.take_rejection_summary() {
                    lines.push(summary);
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
            let mut table = self.per_ip.lock().expect("per-IP table poisoned");
            sweep_expired_ips(&mut table, now);
        }
        lines
    }

    #[cfg(test)]
    pub(crate) fn memory_used(&self) -> usize {
        self.memory_used.load(Ordering::SeqCst)
    }

    #[cfg(test)]
    pub(crate) fn active_connections(&self) -> usize {
        self.active_connections.load(Ordering::Relaxed)
    }

    #[cfg(test)]
    pub(crate) fn half_open_quic(&self) -> usize {
        self.half_open_quic.load(Ordering::Relaxed)
    }

    #[cfg(test)]
    pub(crate) fn open_files(&self) -> usize {
        self.open_files.load(Ordering::SeqCst)
    }

    fn has_pending_rejections(&self) -> bool {
        self.rejections
            .iter()
            .any(|counter| counter.load(Ordering::SeqCst) > 0)
    }

    fn take_rejection_summary(&self) -> Option<String> {
        let mut counts = [0u64; REJECTION_COUNT];
        let mut total = 0u64;
        for (slot, counter) in counts.iter_mut().zip(&self.rejections) {
            *slot = counter.swap(0, Ordering::SeqCst);
            total += *slot;
        }
        if total == 0 {
            return None;
        }
        let noun = if total == 1 {
            "connection"
        } else {
            "connections"
        };
        let mut line = format!("rejected {total} {noun} in last 60s (");
        let mut is_first = true;
        for ((_, label), count) in REJECTION_REASONS.iter().zip(counts) {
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

    fn check_ip_room(&self, ip_key: IpKey, now: Instant) -> Result<(), RejectionReason> {
        let table = self.per_ip.lock().expect("per-IP table poisoned");
        let Some(entry) = table.get(&ip_key) else {
            return Ok(());
        };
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

    fn try_claim_ip(&self, ip_key: IpKey, now: Instant) -> Result<(), RejectionReason> {
        let mut table = self.per_ip.lock().expect("per-IP table poisoned");
        let max_entries = self.limits.max_connections.saturating_mul(4).max(1024);
        if !table.contains_key(&ip_key) && table.len() >= max_entries {
            sweep_expired_ips(&mut table, now);
            // @SECURITY Drop idle rate-window entries under /64 churn so each sweep frees >= 50% in O(1) amortized time
            if table.len() > max_entries / 2 {
                table.retain(|_, entry| entry.connections > 0);
            }
        }
        let entry = table.entry(ip_key).or_insert(IpEntry {
            connections: 0,
            window_start: now,
            handshakes: 0,
        });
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
        Ok(())
    }

    fn release_ip(&self, ip_key: IpKey) {
        let mut table = self.per_ip.lock().expect("per-IP table poisoned");
        if let Some(entry) = table.get_mut(&ip_key) {
            entry.connections = entry.connections.saturating_sub(1);
        }
    }

    fn release_memory(&self, delta: usize) {
        if delta == 0 {
            return;
        }
        let prev = self.memory_used.fetch_sub(delta, Ordering::SeqCst);
        let cap = self.limits.max_memory_bytes;
        if prev >= cap
            && prev - delta < cap
            && self.has_memory_waiters.swap(false, Ordering::SeqCst)
        {
            self.wake_all_workers();
        }
    }
}

pub(crate) struct PeerGuard {
    shared: Arc<SharedLimits>,
    accounted_bytes: usize,
    counted_ip: Option<IpKey>,
    is_handshaking: bool,
}

impl PeerGuard {
    fn new(shared: Arc<SharedLimits>, counted_ip: Option<IpKey>, is_handshaking: bool) -> Self {
        Self {
            shared,
            accounted_bytes: 0,
            counted_ip,
            is_handshaking,
        }
    }

    pub(crate) fn finish_handshake(&mut self) {
        if self.is_handshaking {
            self.is_handshaking = false;
            self.shared.half_open_quic.fetch_sub(1, Ordering::Relaxed);
        }
    }

    pub(crate) fn is_handshaking(&self) -> bool {
        self.is_handshaking
    }

    pub(crate) fn admit_ip(&mut self, ip_key: IpKey, now: Instant) -> bool {
        if self.counted_ip.is_some() {
            return true;
        }
        match self.shared.try_claim_ip(ip_key, now) {
            Ok(()) => {
                self.counted_ip = Some(ip_key);
                true
            }
            Err(reason) => {
                self.shared.record_rejection(reason, now);
                false
            }
        }
    }

    pub(crate) fn sync_memory(&mut self, live_bytes: usize) {
        if live_bytes > self.accounted_bytes {
            let delta = live_bytes - self.accounted_bytes;
            self.accounted_bytes = live_bytes;
            self.shared.memory_used.fetch_add(delta, Ordering::SeqCst);
        } else if live_bytes < self.accounted_bytes {
            let delta = self.accounted_bytes - live_bytes;
            self.accounted_bytes = live_bytes;
            self.shared.release_memory(delta);
        }
    }
}

impl Drop for PeerGuard {
    fn drop(&mut self) {
        self.finish_handshake();
        self.shared.release_memory(self.accounted_bytes);
        if let Some(ip_key) = self.counted_ip.take() {
            self.shared.release_ip(ip_key);
        }
        self.shared
            .active_connections
            .fetch_sub(1, Ordering::Relaxed);
    }
}

pub(crate) struct OpenFileGuard(Arc<SharedLimits>);

impl Drop for OpenFileGuard {
    fn drop(&mut self) {
        self.0.open_files.fetch_sub(1, Ordering::SeqCst);
        if self.0.has_file_waiters.load(Ordering::SeqCst)
            && self.0.has_file_waiters.swap(false, Ordering::SeqCst)
        {
            self.0.wake_all_workers();
        }
    }
}

fn try_increment_bounded(counter: &AtomicUsize, cap: usize) -> bool {
    counter
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
            (current < cap).then_some(current + 1)
        })
        .is_ok()
}

fn sweep_expired_ips(table: &mut HashMap<IpKey, IpEntry>, now: Instant) {
    table.retain(|_, entry| {
        entry.connections > 0
            || now.saturating_duration_since(entry.window_start) < HANDSHAKE_WINDOW
    });
}
