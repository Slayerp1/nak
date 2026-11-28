//! Shared cross-worker connection, per-IP, open-file, and memory admission limits with periodic log aggregation.
//! Peer addresses enter the mutable per-IP table strictly after a completed handshake proves live ownership.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use mio::Waker;

use nak_abi::wire::MAX_SQE_SEND_BYTES_PER_FRAME;

use crate::startup::{
    SECS_PER_DAY, ServerLimits, first_expiry_warning_secs, format_expiry_warning,
};
use crate::static_files::STATIC_CHUNK_SIZE;

pub(crate) const RETRY_THRESHOLD: usize = 128;
pub(crate) const MAX_OPEN_STATIC_FILES: usize = 1024;
pub(crate) const HANDSHAKE_WINDOW: Duration = Duration::from_secs(10);
pub(crate) const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
pub(crate) const HEADER_TIMEOUT: Duration = Duration::from_secs(10);
pub(crate) const REJECTION_SUMMARY_INTERVAL: Duration = Duration::from_secs(60);
const MAX_EXPIRY_POLL_SECS: u64 = 365 * SECS_PER_DAY;
const REJECTION_COUNT: usize = 8;
const IP_SHARE_MULTIPLIER: usize = 8;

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

impl RejectionReason {
    const ALL: [Self; REJECTION_COUNT] = [
        Self::MemoryCap,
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
            Self::MemoryCap => "memory_cap",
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

pub(crate) enum QuicDecision {
    Accept(PeerGuard),
    Retry,
    Refuse,
    Ignore,
}

#[derive(Default)]
pub(crate) struct IpCounters {
    memory: AtomicUsize,
    files: AtomicUsize,
}

#[rustfmt::skip]
pub(crate) struct SharedLimits {
    limits             : ServerLimits,
    ip_memory_cap      : usize,
    ip_file_cap        : usize,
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
        // @SECURITY Scale per-IP memory and file shares from the connection ratio (1/8 at defaults, up to 1/1 for
        // single-IP load tests), flooring memory at one full request body plus one static chunk so a single stream
        // cannot stall on its own share
        let share_num = limits
            .max_connections_per_ip
            .saturating_mul(IP_SHARE_MULTIPLIER)
            .min(limits.max_connections);
        let share_den = limits.max_connections.max(1);
        let scaled_memory =
            (limits.max_memory_bytes as u128 * share_num as u128 / share_den as u128) as usize;
        let memory_floor = (MAX_SQE_SEND_BYTES_PER_FRAME as usize + STATIC_CHUNK_SIZE)
            .min(limits.max_memory_bytes);
        let ip_memory_cap = scaled_memory.max(memory_floor);
        let ip_file_cap = ((MAX_OPEN_STATIC_FILES * share_num) / share_den).max(1);

        let warn_from = first_expiry_warning_secs(not_after);
        let next_expiry_warning_secs = if startup_secs >= warn_from {
            startup_secs.saturating_add(SECS_PER_DAY)
        } else {
            warn_from
        };
        Arc::new(Self {
            limits,
            ip_memory_cap,
            ip_file_cap,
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

    /// Arms cross-worker wakeup before re-reading global and per-IP memory counters so freeing threads wake waiters.
    pub(crate) fn should_pause_for_memory(&self, ip_counters: Option<&Arc<IpCounters>>) -> bool {
        let is_ip_over =
            ip_counters.is_some_and(|ip| ip.memory.load(Ordering::Relaxed) >= self.ip_memory_cap);
        if !self.is_over_memory_cap() && !is_ip_over {
            return false;
        }
        self.has_memory_waiters.store(true, Ordering::SeqCst);
        self.memory_used.load(Ordering::SeqCst) >= self.limits.max_memory_bytes
            || ip_counters.is_some_and(|ip| ip.memory.load(Ordering::SeqCst) >= self.ip_memory_cap)
    }

    pub(crate) fn is_globally_open_blocked(&self) -> bool {
        if self.should_pause_for_memory(None) {
            return true;
        }
        if self.open_files.load(Ordering::Relaxed) < MAX_OPEN_STATIC_FILES {
            return false;
        }
        self.has_file_waiters.store(true, Ordering::SeqCst);
        self.open_files.load(Ordering::SeqCst) >= MAX_OPEN_STATIC_FILES
    }

    /// Reserves one open static file slot under both the global and per-IP memory and open-file caps.
    pub(crate) fn try_acquire_file(
        self: &Arc<Self>,
        ip_counters: Option<&Arc<IpCounters>>,
    ) -> Option<OpenFileGuard> {
        if self.should_pause_for_memory(ip_counters) {
            return None;
        }
        if let Some(ip) = ip_counters
            && !try_increment_with_waiter(&ip.files, self.ip_file_cap, &self.has_file_waiters)
        {
            return None;
        }
        if !try_increment_with_waiter(
            &self.open_files,
            MAX_OPEN_STATIC_FILES,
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
        QuicDecision::Accept(PeerGuard::new(self.clone(), None, None, true))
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
        let counters = match self.try_claim_ip(ip_key, now, true) {
            Ok(counters) => counters,
            Err(reason) => {
                self.active_connections.fetch_sub(1, Ordering::Relaxed);
                self.record_rejection(reason, now);
                return None;
            }
        };
        Some(PeerGuard::new(
            self.clone(),
            Some(ip_key),
            Some(counters),
            false,
        ))
    }

    pub(crate) fn record_rejection(&self, reason: RejectionReason, now: Instant) {
        self.rejections[reason as usize].fetch_add(1, Ordering::SeqCst);
        if self.summary_armed.load(Ordering::SeqCst) {
            return;
        }
        let should_wake = {
            let mut state = self.housekeeping.lock().expect("housekeeping poisoned");
            if state.next_summary_at.is_none() {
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
        for (reason, count) in RejectionReason::ALL.into_iter().zip(counts) {
            if count == 0 {
                continue;
            }
            if !is_first {
                line.push_str(", ");
            }
            is_first = false;
            let _ = write!(line, "{}={count}", reason.label());
        }
        line.push(')');
        Some(line)
    }

    fn check_ip_room(&self, ip_key: IpKey, now: Instant) -> Result<(), RejectionReason> {
        let table = self.per_ip.lock().expect("per-IP table poisoned");
        let Some(entry) = table.get(&ip_key) else {
            return Ok(());
        };
        if entry.counters.memory.load(Ordering::Relaxed) >= self.ip_memory_cap {
            return Err(RejectionReason::MemoryCap);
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
        let mut table = self.per_ip.lock().expect("per-IP table poisoned");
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
        let mut table = self.per_ip.lock().expect("per-IP table poisoned");
        self.evict_idle_ips_if_full(&mut table, ip_key, now);
        let entry = table.entry(ip_key).or_insert_with(|| IpEntry::new(now));
        if check_memory && entry.counters.memory.load(Ordering::Relaxed) >= self.ip_memory_cap {
            return Err(RejectionReason::MemoryCap);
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
        let max_entries = self.limits.max_connections.saturating_mul(4).max(1024);
        if !table.contains_key(&ip_key) && table.len() >= max_entries {
            sweep_expired_ips(table, now);
            // @SECURITY Drop idle rate-window entries under /64 churn while retaining any entry whose `IpCounters`
            // are still held by an in-flight guard so a reconnecting IP cannot reset its active memory or file share
            if table.len() > max_entries / 2 {
                table.retain(|_, entry| is_ip_retained(entry));
            }
        }
    }

    fn release_ip(&self, ip_key: IpKey) {
        let mut table = self.per_ip.lock().expect("per-IP table poisoned");
        if let Some(entry) = table.get_mut(&ip_key) {
            entry.connections = entry.connections.saturating_sub(1);
        }
    }

    fn release_memory(&self, delta: usize, ip_counters: Option<&Arc<IpCounters>>) {
        if delta == 0 {
            return;
        }
        let global_prev = self.memory_used.fetch_sub(delta, Ordering::SeqCst);
        let global_cap = self.limits.max_memory_bytes;
        let global_crossed = global_prev >= global_cap && global_prev - delta < global_cap;
        let ip_crossed = ip_counters.is_some_and(|ip| {
            let prev = ip.memory.fetch_sub(delta, Ordering::SeqCst);
            prev >= self.ip_memory_cap && prev - delta < self.ip_memory_cap
        });
        if (global_crossed || ip_crossed) && self.has_memory_waiters.swap(false, Ordering::SeqCst) {
            self.wake_all_workers();
        }
    }

    fn release_files(&self, global_delta: usize, ip_counters: Option<&Arc<IpCounters>>) {
        let global_crossed = if global_delta > 0 {
            let prev = self.open_files.fetch_sub(global_delta, Ordering::SeqCst);
            prev >= MAX_OPEN_STATIC_FILES && prev - global_delta < MAX_OPEN_STATIC_FILES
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
    shared          : Arc<SharedLimits>,
    accounted_bytes : usize,
    counted_ip      : Option<IpKey>,
    ip_counters     : Option<Arc<IpCounters>>,
    is_handshaking  : bool,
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

    // @SECURITY Attach per-IP memory and open-file counters as soon as a single-use 0-RTT session ticket opens an early
    // stream so 0-RTT `QUERY` bursts obey per-IP file and memory shares before `Connected` claims connection slots
    pub(crate) fn bind_early_ip(&mut self, ip_key: IpKey, now: Instant) {
        if self.ip_counters.is_some() {
            return;
        }
        let counters = self.shared.bind_ip_counters(ip_key, now);
        if self.accounted_bytes > 0 {
            counters
                .memory
                .fetch_add(self.accounted_bytes, Ordering::SeqCst);
        }
        self.ip_counters = Some(counters);
    }

    pub(crate) fn admit_ip(&mut self, ip_key: IpKey, now: Instant) -> bool {
        if self.counted_ip.is_some() {
            return true;
        }
        let check_memory = self.ip_counters.is_none();
        match self.shared.try_claim_ip(ip_key, now, check_memory) {
            Ok(counters) => {
                if self.ip_counters.is_none() {
                    if self.accounted_bytes > 0 {
                        counters
                            .memory
                            .fetch_add(self.accounted_bytes, Ordering::SeqCst);
                    }
                    self.ip_counters = Some(counters);
                }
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
            if let Some(ip) = &self.ip_counters {
                ip.memory.fetch_add(delta, Ordering::SeqCst);
            }
        } else if live_bytes < self.accounted_bytes {
            let delta = self.accounted_bytes - live_bytes;
            self.accounted_bytes = live_bytes;
            self.shared.release_memory(delta, self.ip_counters.as_ref());
        }
    }

    fn new(
        shared: Arc<SharedLimits>,
        counted_ip: Option<IpKey>,
        ip_counters: Option<Arc<IpCounters>>,
        is_handshaking: bool,
    ) -> Self {
        Self {
            shared,
            accounted_bytes: 0,
            counted_ip,
            ip_counters,
            is_handshaking,
        }
    }
}

impl Drop for PeerGuard {
    fn drop(&mut self) {
        self.finish_handshake();
        self.shared
            .release_memory(self.accounted_bytes, self.ip_counters.as_ref());
        if let Some(ip_key) = self.counted_ip.take() {
            self.shared.release_ip(ip_key);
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

struct Housekeeping {
    next_summary_at: Option<Instant>,
    last_ip_sweep_at: Option<Instant>,
    next_expiry_warning_secs: u64,
}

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

    pub(crate) fn tracked_ip_count(&self) -> usize {
        self.per_ip.lock().expect("per-IP table poisoned").len()
    }
}
