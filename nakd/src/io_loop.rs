//! Non-blocking `mio` worker loops driving per-core UDP and TCP sockets alongside the shared `WorkerPool` threads.
//! Bounds per-turn accept, UDP receive, stream read, and link write budgets so bursts on one socket cannot starve peers.
#![forbid(unsafe_code)]

use std::any::Any;
use std::collections::{HashMap, VecDeque};
use std::fmt;
#[cfg(unix)]
use std::fs;
use std::io::{self, ErrorKind, IoSlice, Read, Write};
use std::iter;
use std::mem;
use std::net::{IpAddr, SocketAddr};
use std::num::NonZeroUsize;
#[cfg(unix)]
use std::os::unix::fs::FileTypeExt;
#[cfg(unix)]
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use mio::event::Source;
use mio::net::{TcpListener, TcpStream, UdpSocket};
#[cfg(unix)]
use mio::net::{UnixListener, UnixStream};
use mio::{Events, Interest, Poll, Registry, Token};
use socket2::{Domain, Protocol, SockRef, Socket, Type};

use nak_transport::{
    Clock, SystemClock, UDP_RECV_BUFFER_BYTES, UdpPort, UdpRecvOutcome, is_read_event, is_write_event, rearm_writable,
};

use crate::catalog::Catalog;
use crate::core::{
    AcceptedLink, BackendSetup, Completion, CompletionReceiver, CompletionSender, Job, LinkId, LinkRead, LinkState,
    ServerConfigs, ServerCore, UpstreamId, UpstreamReady, UpstreamState,
};
use crate::limits::SharedLimits;
use crate::log::{Log, is_journal};
use crate::os::{raise_open_file_limit, set_allocator_thresholds};
use crate::request_log::RequestLog;
use crate::router::{Router, RouterJob, install_panic_hook};
use crate::startup::{BackendOptions, CatalogSource, ServerSizing, Site};
use crate::static_files::{DiskRequest, StaticFiles};
use crate::sync::thread::{self, JoinHandle};
use crate::sync::{
    AtomicBool, AtomicUsize, Condvar, Mutex, MutexGuard, PoolInstant, Receiver, Sender, Waker, channel, ignore_poison,
};
use crate::upstream::{PAST_BODY_TEXT, UpstreamAddress, parse_listen_address};

const WAKER: Token = Token(0);
const FIRST_UDP: usize = 1;
const FIRST_LISTENER: usize = 1 << 16;
const FIRST_STREAM: usize = 1 << 20;
const UPSTREAM_TOKEN_BIT: usize = 1 << (usize::BITS - 1);
const EVENT_CAPACITY: usize = 256;
const LISTEN_BACKLOG: i32 = 1024;
const BIND_ATTEMPTS: usize = 64;
// Windows hands out TCP ports in order, and its excluded UDP ranges can cover hundreds of ports in a row
const ALTERNATES_BIND_ORDER: bool = cfg!(windows);
const STREAM_READ_BUFFER_BYTES: usize = 64 * 1024;
const STREAM_READ_BUDGET: usize = STREAM_READ_BUFFER_BYTES;
const LINK_ACCEPT_BUDGET: usize = 64;
const UPSTREAM_BUFFER_BYTES: usize = 64 * 1024;
const IDLE_UPSTREAM_TTL: Duration = Duration::from_secs(25);
const UDP_RECV_BATCH_BUDGET: usize = 64;
// @PERF An accept takes 0.31 to 0.42 ms of the 2 vCPU of the VPS, and a turn that ran 224 of them before its flush held
// the replies of open connections 74 to 88 ms p50 at 1,000 cold clients
const ACCEPT_SLICE: Duration = Duration::from_millis(2);
const RETRY_PAUSE: Duration = Duration::from_millis(100);
// @PERF A spin open at every gap tripled the CPU per request at one connection, open under this gap it left that row as it was
const DENSE_SUBMIT_GAP: Duration = Duration::from_micros(25);
const MAX_AVERAGE_SAMPLE: Duration = Duration::from_millis(1);
// @PERF On a 6-core server with one spinner of 50 µs, a small query at 64 connections costs 29.8 µs of CPU over TCP and
// 33.4 µs over QUIC, against 32.2 µs and 34.7 µs with two spinners, at 160,975 and 215,350 requests/s
const POOL_SPIN: Duration = Duration::from_micros(50);
// @PERF On 2 CPUs of that server a spinner took half the machine from the network threads, so a small request at 8
// connections went from 23.2 to 32.5 µs of CPU over TCP and from 27.6 to 37.4 µs over QUIC, and the p99 of QUIC at 64
// connections from 1.24 to 6.43 ms. On 4 CPUs at 64 connections it went from 23.2 to 20.9 µs over TCP and from 26.1 to
// 22.4 µs over QUIC
const MIN_SPIN_CPUS: usize = 4;
// @PERF The same run on that server, where a router job of a small query returns inside 30 µs. With a handler of 140 µs at
// 64 connections the spins of a pool raised the p99 from 3.9 to 4.4 ms and cut the requests/s from 57,218 to 55,927, so
// a pool whose jobs take longer than this spin stays sparse, which gave 3.8 ms and 57,118
const COMPLETION_SPIN: Duration = Duration::from_micros(30);
const TCP_LABEL: &str = "TCP";
const UDP_LABEL: &str = "UDP";

/// Running `nakd` server owning the I/O, disk, and optional router worker threads. Dropping `Server` signals shutdown,
/// wakes every I/O loop, joins all worker threads, flushes any pending summary, and waits up to one second for
/// queued log lines to reach stdout.
#[rustfmt::skip]
pub struct Server {
    port        : u16,
    stop        : Arc<AtomicBool>,
    shared      : Arc<SharedLimits>,
    disk_pool   : Arc<WorkerPool<DiskRequest>>,
    router_pool : Arc<WorkerPool<RouterJob>>,
    reloader    : Option<Reloader>,
    threads     : Mutex<Vec<JoinHandle<io::Result<()>>>>,
    notices     : Vec<String>,
    log         : Arc<Log>,
    log_closed  : Mutex<bool>,
}

impl Server {
    /// Validates `router` against `site`, sets the allocator thresholds, raises the open file limit, binds TCP and UDP
    /// sockets on every address in `site`, and spawns the I/O, disk-read, and optional router threads. A
    /// `Router::new()` without routes serves the folder and upstreams of `site` as the `nakd` binary does.
    ///
    /// When `ServeOptions::port` is `Some(0)`, worker `0` binds TCP first to pick an ephemeral port shared across all
    /// workers and UDP, and on Windows an attempt after a failed one binds UDP first and TCP on the port UDP got.
    /// When `router` holds routes, this installs a process-wide `std::panic::set_hook` once so
    /// handler panics are recorded and silenced on stderr while other panics forward to the previous hook.
    ///
    /// `site` retains the catalog it loaded, so drop it after starting if the server will reload.
    pub fn start(site: &Site, router: Router) -> Result<Self, String> {
        router.validate(&site.catalog, site.source.single_file(), site.notices())?;
        site.upstreams.validate_mounts(&router)?;
        set_allocator_thresholds();
        let parallelism = thread::available_parallelism().map_or(1, NonZeroUsize::get);
        let worker_count = if cfg!(target_os = "linux") { parallelism } else { 1 };
        let sizing = ServerSizing::calculate(
            &site.limits,
            site.binds.len(),
            worker_count,
            parallelism,
            raise_open_file_limit(),
            router.calculate_workers(parallelism),
            site.upstreams.count_addresses(),
            site.count_one_files(),
        )?;
        if sizing.router_workers > 0 {
            install_panic_hook();
        }
        let configs = ServerConfigs::build(site, &sizing, Arc::new(SystemClock), Arc::new(router))?;
        let (worker_sockets, port) =
            bind_worker_sockets(&site.binds, site.port, sizing.io_workers).map_err(|error| match error.kind() {
                _ if site.port == 0 => format!("cannot bind an ephemeral port: {error}"),
                ErrorKind::AddrInUse => format!(
                    "port {} is already in use (choose another port with --port <N>): {error}",
                    site.port
                ),
                _ => format!("cannot bind port {}: {error}", site.port),
            })?;
        let disk_pool = start_disk_pool(site.static_files.clone(), sizing.disk_workers)?;
        let launch = Launch {
            worker_sockets,
            port,
            catalog: site.catalog.clone(),
            source: Some(site.source.clone()),
            disk_pool,
            notices: sizing.format_notices(),
            log_requests: site.log_requests,
        };
        Self::launch(launch, configs, &sizing)
    }

    /// Validates `options`, raises the open-file limit, checks `router` and sizes the backend, binds the plain `nak/1`
    /// backend listener, and spawns the I/O and router worker threads.
    ///
    /// Handlers run with the same `Request`, `Reply`, `AppError`, and `StreamWriter` contract as `Server::start`.
    /// `Request::peer_ip()` reads `nak-client-ip`, `Request::is_0rtt()` reads `nak-early-data`, gateway `nak-*` pairs
    /// are stripped from `Request::meta()` and `Request::find_meta()`, and unmatched routes answer `NotFound`. Each
    /// request binds its per-IP memory limit to `nak-client-ip` (one eighth of `options.max_memory_bytes` unless
    /// `options.max_memory_per_ip_bytes` is set). Gateway sockets bypass the per-IP connection cap, and one client
    /// address can use all free router threads. Contended router threads are shared fairly across client addresses.
    /// Pooled sockets are reused across sequential unary replies and closed after a stream ends or on protocol error.
    ///
    /// Fails if `options.listen` is not a loopback IP or `unix:` path, or if any limit is `0`. Fails if
    /// `options.max_memory_per_ip_bytes` exceeds `options.max_memory_bytes` or sits under `16 MiB + 64 KiB` (clamped
    /// to `options.max_memory_bytes`). Also fails if `router` registers `.app(...)` mounts, zero routes, or
    /// `.router_workers(0)`. On Unix, a stale socket file at a `unix:` path whose connect returns `ConnectionRefused`
    /// is removed before binding. Installs the process-wide handler panic hook once. Call `Server::port()` to read the
    /// bound port (`0` on a Unix socket).
    pub fn start_backend(options: &BackendOptions, router: Router) -> Result<Self, String> {
        let address = parse_listen_address(&options.listen)?;
        let limits = options.build_limits()?;
        set_allocator_thresholds();
        let parallelism = thread::available_parallelism().map_or(1, NonZeroUsize::get);
        let worker_count = match address {
            UpstreamAddress::Ip(_) if cfg!(target_os = "linux") => parallelism,
            _ => 1,
        };
        let startup_secs = SystemClock.unix_secs().ok_or("system clock is set before 1970")?;
        let router_workers = router.calculate_workers(parallelism);
        let BackendSetup { configs, sizing } = ServerConfigs::build_backend(
            limits,
            worker_count,
            raise_open_file_limit(),
            router_workers,
            startup_secs,
            router,
        )?;
        install_panic_hook();
        let (worker_sockets, port) = bind_gateway_listeners(&address, sizing.io_workers)
            .map_err(|error| format!("cannot bind --listen {}: {error}", options.listen))?;
        let disk_pool = start_idle_disk_pool()?;
        let bound = match address {
            UpstreamAddress::Ip(address) => UpstreamAddress::Ip(SocketAddr::new(address.ip(), port)),
            #[cfg(unix)]
            unix => unix,
        };
        let mut notices = sizing.format_notices();
        notices.push(format!("Serving the routes as a backend on {bound}"));
        let launch = Launch {
            worker_sockets,
            port,
            catalog: Arc::default(),
            source: None,
            disk_pool,
            notices,
            log_requests: false,
        };
        Self::launch(launch, configs, &sizing)
    }

    /// Bound port shared by every worker (the OS-assigned port when `ServeOptions::port` was `Some(0)` or
    /// `BackendOptions::listen` used port `0`, and `0` for a Unix socket listener).
    pub fn port(&self) -> u16 {
        self.port
    }

    /// Sizing summary line and any open-file limit warnings computed at startup.
    pub fn notices(&self) -> &[String] {
        &self.notices
    }

    /// Reloads the served folder or file and serves the new apps to subsequent requests without closing open
    /// connections. In-flight replies and streams finish with the bytes they started with, and running clients keep
    /// their current build until their next load.
    ///
    /// Returns the reload summary line followed by any skipped-file notices once every I/O thread has swapped. Fails
    /// and keeps the current apps if the target cannot be read, if a served app is still present on disk and fails to
    /// load, or if an app required by a `Router` mount or `--upstream` is missing. Static files outside app bundles
    /// are read on each request without a reload, and the delegation, keys, and limits remain those from startup. A
    /// backend created by `Server::start_backend` does not serve apps and always returns an error.
    pub fn reload_catalog(&self) -> Result<Vec<String>, String> {
        match &self.reloader {
            Some(reloader) => reloader.reload(),
            None => Err("a backend does not serve apps".to_owned()),
        }
    }

    /// Blocks until every I/O thread exits, shuts down the disk and router pools, flushes any pending summary, waits
    /// up to one second for queued log lines to reach stdout, and returns the first thread error.
    /// Another thread holding the server in an `Arc` may call `reload_catalog` in the meantime.
    pub fn wait(&self) -> Result<(), String> {
        // Hold the lock until all threads exit so a second caller does not shut down the pools while the server runs
        let mut threads = ignore_poison(self.threads.lock());
        let mut first_error = None;
        for thread in threads.drain(..) {
            if let Err(error) = read_join(thread.join()) {
                first_error.get_or_insert(error);
            }
        }
        self.disk_pool.shut_down();
        self.router_pool.shut_down();
        self.flush_summary_and_close_log();
        match first_error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    pub(crate) fn log(&self) -> &Log {
        &self.log
    }

    pub(crate) fn request_stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
        self.shared.wake_all_workers();
    }

    /// Returns whether this call closed the log. A later call waits until the lines of the first one are out.
    pub(crate) fn flush_summary_and_close_log(&self) -> bool {
        let mut log_closed = ignore_poison(self.log_closed.lock());
        if mem::replace(&mut *log_closed, true) {
            return false;
        }
        for line in self.shared.take_pending_summary(Instant::now()) {
            self.log.push(line);
        }
        self.log.close();
        true
    }

    pub(crate) fn format_status(&self) -> String {
        let apps = (self.reloader.as_ref()).map_or(0, |reloader| ignore_poison(reloader.served.lock()).apps().len());
        self.shared.format_status(apps, Instant::now())
    }

    fn launch(launch: Launch, mut configs: ServerConfigs, sizing: &ServerSizing) -> Result<Self, String> {
        let Launch {
            worker_sockets,
            port,
            catalog,
            source,
            disk_pool,
            notices,
            log_requests,
        } = launch;
        let log = Log::start(io::stdout(), is_journal())
            .map_err(|error| format!("failed to spawn the log thread: {error}"))?;
        let log = Arc::new(log);
        configs.request_log = log_requests.then(|| Arc::new(RequestLog::new(log.clone(), configs.shared.clone())));
        let router_pool = start_router_pool(sizing.router_workers)?;
        let stop = Arc::new(AtomicBool::new(false));
        let mut wakers = Vec::with_capacity(worker_sockets.len());
        let mut loops = Vec::with_capacity(worker_sockets.len());
        let mut updates = Vec::with_capacity(worker_sockets.len());
        for (index, sockets) in worker_sockets.into_iter().enumerate() {
            let poll = Poll::new().map_err(|error| error.to_string())?;
            let waker = Arc::new(Waker::new(poll.registry(), WAKER).map_err(|error| error.to_string())?);
            let (update_tx, update_rx) = channel();
            let io_loop = IoLoop::new(
                poll,
                waker.clone(),
                disk_pool.clone(),
                router_pool.clone(),
                sockets,
                catalog.clone(),
                update_rx,
                &configs,
                index,
                stop.clone(),
                sizing.idle_upstream_sockets,
                log.clone(),
            )
            .map_err(|error| error.to_string())?;
            updates.push((update_tx, waker.clone()));
            wakers.push(waker);
            loops.push(io_loop);
        }
        let reloader = source.map(|source| Reloader {
            source,
            router: configs.router.clone(),
            served: Mutex::new(catalog),
            updates,
        });
        configs.shared.register_wakers(wakers);
        let mut threads = Vec::with_capacity(loops.len());
        let total = loops.len();
        for (index, io_loop) in loops.into_iter().enumerate() {
            let name = if total == 1 {
                "nakd-io".to_owned()
            } else {
                format!("nakd-io-{index}")
            };
            let exit_guard = WorkerExitGuard {
                stop: stop.clone(),
                shared: configs.shared.clone(),
            };
            match thread::Builder::new().name(name).spawn(move || {
                let _guard = exit_guard;
                io_loop.run()
            }) {
                Ok(handle) => threads.push(handle),
                Err(error) => {
                    stop.store(true, Ordering::Relaxed);
                    configs.shared.wake_all_workers();
                    for handle in threads {
                        let _ = handle.join();
                    }
                    disk_pool.shut_down();
                    router_pool.shut_down();
                    return Err(format!("failed to spawn I/O thread: {error}"));
                }
            }
        }
        Ok(Self {
            port,
            stop,
            shared: configs.shared,
            disk_pool,
            router_pool,
            reloader,
            threads: Mutex::new(threads),
            notices,
            log,
            log_closed: Mutex::new(false),
        })
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.request_stop();
        let _ = self.wait();
    }
}

impl fmt::Debug for Server {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Server")
            .field("port", &self.port)
            .finish_non_exhaustive()
    }
}

#[rustfmt::skip]
struct Launch {
    worker_sockets : Vec<Sockets>,
    port           : u16,
    catalog        : Arc<Catalog>,
    source         : Option<Arc<CatalogSource>>,
    disk_pool      : Arc<WorkerPool<DiskRequest>>,
    notices        : Vec<String>,
    log_requests   : bool,
}

struct CatalogUpdate {
    catalog: Arc<Catalog>,
    replaced: Sender<Arc<Catalog>>,
}

struct Reloader {
    source: Arc<CatalogSource>,
    router: Arc<Router>,
    /// Held across the entire reload so every I/O thread applies concurrent reloads in the same order.
    served: Mutex<Arc<Catalog>>,
    updates: Vec<(Sender<CatalogUpdate>, Arc<Waker>)>,
}

impl Reloader {
    fn reload(&self) -> Result<Vec<String>, String> {
        let mut served = ignore_poison(self.served.lock());
        let (catalog, lines) = self.source.reload(&served, &self.router)?;
        *served = Arc::new(catalog);
        let (replaced, replaced_rx) = channel();
        let mut woken = 0;
        for (update_tx, waker) in &self.updates {
            let update = CatalogUpdate {
                catalog: served.clone(),
                replaced: replaced.clone(),
            };
            if update_tx.send(update).is_ok() && waker.wake().is_ok() {
                woken += 1;
            }
        }
        drop(replaced);
        // Every worker returns the old catalog, so its images are freed here and do not hold up an I/O thread
        let returned = iter::from_fn(|| replaced_rx.recv().ok()).take(woken).count();
        if returned < self.updates.len() {
            return Err("an I/O thread of the server has stopped".to_owned());
        }
        Ok(lines)
    }
}

struct PoolJob<J> {
    job: J,
    reply: CompletionSender,
}

#[rustfmt::skip]
struct PoolQueue<J> {
    jobs        : VecDeque<PoolJob<J>>,
    stop        : bool,
    parked      : usize,
    last_submit : Option<PoolInstant>,
    submit_gap  : Duration,
}

#[rustfmt::skip]
struct PoolState<J> {
    queue       : Mutex<PoolQueue<J>>,
    wake        : Condvar,
    queued      : AtomicUsize,
    has_spinner : AtomicBool,
    is_dense    : AtomicBool,
    is_quick    : AtomicBool,
    can_spin    : bool,
}

struct WorkerPool<J> {
    state: Arc<PoolState<J>>,
    threads: Mutex<Vec<JoinHandle<()>>>,
}

impl<J: Send + 'static> WorkerPool<J> {
    fn start(
        name: &str,
        count: usize,
        run_job: impl Fn(J, &CompletionSender) -> Option<Completion> + Send + Sync + 'static,
    ) -> Result<Arc<Self>, String> {
        let state = Arc::new(PoolState {
            queue: Mutex::new(PoolQueue {
                jobs: VecDeque::new(),
                stop: false,
                parked: 0,
                last_submit: None,
                submit_gap: MAX_AVERAGE_SAMPLE,
            }),
            wake: Condvar::new(),
            queued: AtomicUsize::new(0),
            has_spinner: AtomicBool::new(false),
            is_dense: AtomicBool::new(false),
            is_quick: AtomicBool::new(true),
            can_spin: thread::available_parallelism().is_ok_and(|cpus| can_spin_on(cpus.get())),
        });
        let run_job = Arc::new(run_job);
        let mut threads = Vec::with_capacity(count);
        for index in 0..count {
            let worker_state = state.clone();
            let worker_run_job = run_job.clone();
            match thread::Builder::new()
                .name(format!("nakd-{name}-{index}"))
                .spawn(move || run_pool_worker(&worker_state, &*worker_run_job))
            {
                Ok(handle) => threads.push(handle),
                Err(error) => {
                    state.lock_queue().stop = true;
                    state.wake.notify_all();
                    for handle in threads {
                        let _ = handle.join();
                    }
                    return Err(format!("failed to spawn {name} worker thread: {error}"));
                }
            }
        }
        Ok(Arc::new(Self {
            state,
            threads: Mutex::new(threads),
        }))
    }
}

impl<J> WorkerPool<J> {
    /// Queues a job and wakes a parked worker after the lock is released, when the spinners cannot take every job.
    fn submit(&self, job: PoolJob<J>) {
        let state = &*self.state;
        let wakes = {
            let mut guard = state.lock_queue();
            if guard.stop {
                return;
            }
            let now = PoolInstant::now();
            if let Some(last) = guard.last_submit {
                guard.submit_gap = calculate_average(guard.submit_gap, now - last);
                state.is_dense.store(
                    state.can_spin && state.is_quick.load(Ordering::Relaxed) && guard.submit_gap <= DENSE_SUBMIT_GAP,
                    Ordering::Relaxed,
                );
            }
            guard.last_submit = Some(now);
            guard.jobs.push_back(job);
            state.queued.fetch_add(1, Ordering::SeqCst);
            wakes_parked_worker(guard.parked, guard.jobs.len(), state.has_spinner.load(Ordering::SeqCst))
        };
        if wakes {
            state.wake.notify_one();
        }
    }

    fn is_dense(&self) -> bool {
        self.state.is_dense.load(Ordering::Relaxed)
    }

    fn shut_down(&self) {
        {
            let mut guard = self.state.lock_queue();
            guard.stop = true;
            guard.jobs.clear();
            self.state.queued.store(0, Ordering::SeqCst);
            self.state.wake.notify_all();
        }
        let mut threads = ignore_poison(self.threads.lock());
        for handle in threads.drain(..) {
            let _ = handle.join();
        }
    }
}

impl<J> Drop for WorkerPool<J> {
    fn drop(&mut self) {
        self.shut_down();
    }
}

impl<J> PoolState<J> {
    /// Polls for a job for `POOL_SPIN` while submits are dense, jobs are quick and another worker is not spinning. A
    /// spinner that takes a job lowers `has_spinner` under the lock, so a submit sees only a spinner still free. One
    /// that does not find a job lowers it before `wait_for_job` takes the lock, which reads the queue and the stop
    /// flag again.
    fn spin_for_job(&self) -> Option<PoolJob<J>> {
        if !self.is_dense.load(Ordering::Relaxed) || self.has_spinner.swap(true, Ordering::SeqCst) {
            return None;
        }
        let deadline = PoolInstant::now() + POOL_SPIN;
        loop {
            if self.queued.load(Ordering::SeqCst) > 0
                && let Ok(mut guard) = self.queue.try_lock()
                && let Some(job) = guard.jobs.pop_front()
            {
                self.queued.fetch_sub(1, Ordering::SeqCst);
                self.has_spinner.store(false, Ordering::SeqCst);
                return Some(job);
            }
            if PoolInstant::now() >= deadline {
                break;
            }
            std::hint::spin_loop();
        }
        self.has_spinner.store(false, Ordering::SeqCst);
        None
    }

    /// Reads the queue under the lock and parks until a job comes, or returns `None` once the pool stops.
    fn wait_for_job(&self) -> Option<PoolJob<J>> {
        let mut guard = self.lock_queue();
        loop {
            if guard.stop {
                return None;
            }
            if let Some(job) = guard.jobs.pop_front() {
                self.queued.fetch_sub(1, Ordering::SeqCst);
                return Some(job);
            }
            guard.parked += 1;
            guard = self.wait_for_wake(guard);
            guard.parked -= 1;
        }
    }

    #[expect(
        clippy::expect_used,
        reason = "a worker that panicked between its writes leaves queued and parked off the jobs of the queue"
    )]
    fn lock_queue(&self) -> MutexGuard<'_, PoolQueue<J>> {
        self.queue.lock().expect("pool queue poisoned")
    }

    #[expect(
        clippy::expect_used,
        reason = "a worker that panicked between its writes leaves queued and parked off the jobs of the queue"
    )]
    fn wait_for_wake<'a>(&self, guard: MutexGuard<'a, PoolQueue<J>>) -> MutexGuard<'a, PoolQueue<J>> {
        self.wake.wait(guard).expect("pool queue poisoned")
    }
}

struct WorkerExitGuard {
    stop: Arc<AtomicBool>,
    shared: Arc<SharedLimits>,
}

impl Drop for WorkerExitGuard {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.shared.wake_all_workers();
    }
}

struct Sockets {
    udp: Vec<UdpSocket>,
    listeners: Vec<Listener>,
    port: u16,
}

enum Listener {
    Tcp(TcpListener),
    #[cfg(unix)]
    Unix(UnixListener),
}

impl Listener {
    fn accept(&self) -> io::Result<(StreamSocket, Option<SocketAddr>)> {
        match self {
            Self::Tcp(listener) => listener
                .accept()
                .map(|(socket, remote)| (StreamSocket::Tcp(socket), Some(remote))),
            #[cfg(unix)]
            Self::Unix(listener) => listener.accept().map(|(socket, _)| (StreamSocket::Unix(socket), None)),
        }
    }
}

impl Source for Listener {
    fn register(&mut self, registry: &Registry, token: Token, interests: Interest) -> io::Result<()> {
        match self {
            Self::Tcp(listener) => listener.register(registry, token, interests),
            #[cfg(unix)]
            Self::Unix(listener) => listener.register(registry, token, interests),
        }
    }

    fn reregister(&mut self, registry: &Registry, token: Token, interests: Interest) -> io::Result<()> {
        match self {
            Self::Tcp(listener) => listener.reregister(registry, token, interests),
            #[cfg(unix)]
            Self::Unix(listener) => listener.reregister(registry, token, interests),
        }
    }

    fn deregister(&mut self, registry: &Registry) -> io::Result<()> {
        match self {
            Self::Tcp(listener) => listener.deregister(registry),
            #[cfg(unix)]
            Self::Unix(listener) => listener.deregister(registry),
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum BindOrder {
    TcpFirst,
    UdpFirst,
}

enum StreamSocket {
    Tcp(TcpStream),
    #[cfg(unix)]
    Unix(UnixStream),
}

impl StreamSocket {
    fn set_nodelay(&self) -> io::Result<()> {
        match self {
            Self::Tcp(socket) => socket.set_nodelay(true),
            #[cfg(unix)]
            Self::Unix(_) => Ok(()),
        }
    }

    /// Reads the outcome of a non-blocking connect on its first event. `Ok(false)` means the connect still runs.
    fn check_connect(&mut self) -> io::Result<bool> {
        let (error, peer) = match self {
            Self::Tcp(socket) => (socket.take_error(), socket.peer_addr().map(drop)),
            #[cfg(unix)]
            Self::Unix(socket) => (socket.take_error(), socket.peer_addr().map(drop)),
        };
        match (error, peer) {
            (Ok(Some(error)) | Err(error), _) => Err(error),
            (Ok(None), Err(error)) if error.kind() == ErrorKind::NotConnected => Ok(false),
            (Ok(None), Err(error)) => Err(error),
            (Ok(None), Ok(())) => {
                match self {
                    Self::Tcp(socket) => {
                        let _ = socket.set_nodelay(true);
                    }
                    #[cfg(unix)]
                    Self::Unix(_) => {}
                }
                Ok(true)
            }
        }
    }
}

impl Read for StreamSocket {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Tcp(socket) => socket.read(buffer),
            #[cfg(unix)]
            Self::Unix(socket) => socket.read(buffer),
        }
    }
}

impl Write for StreamSocket {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        match self {
            Self::Tcp(socket) => socket.write(bytes),
            #[cfg(unix)]
            Self::Unix(socket) => socket.write(bytes),
        }
    }

    // rustls hands up to 64 records to one `write_vectored`, and the default of `Write` sends one record per syscall
    fn write_vectored(&mut self, slices: &[IoSlice<'_>]) -> io::Result<usize> {
        match self {
            Self::Tcp(socket) => socket.write_vectored(slices),
            #[cfg(unix)]
            Self::Unix(socket) => socket.write_vectored(slices),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Source for StreamSocket {
    fn register(&mut self, registry: &Registry, token: Token, interests: Interest) -> io::Result<()> {
        match self {
            Self::Tcp(socket) => socket.register(registry, token, interests),
            #[cfg(unix)]
            Self::Unix(socket) => socket.register(registry, token, interests),
        }
    }

    fn reregister(&mut self, registry: &Registry, token: Token, interests: Interest) -> io::Result<()> {
        match self {
            Self::Tcp(socket) => socket.reregister(registry, token, interests),
            #[cfg(unix)]
            Self::Unix(socket) => socket.reregister(registry, token, interests),
        }
    }

    fn deregister(&mut self, registry: &Registry) -> io::Result<()> {
        match self {
            Self::Tcp(socket) => socket.deregister(registry),
            #[cfg(unix)]
            Self::Unix(socket) => socket.deregister(registry),
        }
    }
}

/// A stream socket of the loop. `read_room` is the room of its next read, as the core returned it last.
#[rustfmt::skip]
struct LoopLink {
    socket         : StreamSocket,
    id             : LinkId,
    read_room      : usize,
    is_write_armed : bool,
    is_read_queued : bool,
    is_read_closed : bool,
}

#[rustfmt::skip]
struct UpstreamLink {
    socket         : StreamSocket,
    id             : UpstreamId,
    is_connected   : bool,
    is_write_armed : bool,
    wants_read     : bool,
    wants_write    : bool,
    is_queued      : bool,
}

/// `Fin` is for the passive side, after the upstream closed first, and for an idle socket that reached its TTL, so an
/// idle upstream reads an EOF.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum CloseKind {
    Reset,
    Fin,
}

/// The idle sockets of one I/O thread, a LIFO for each upstream address with its oldest socket at the bottom. An idle
/// socket holds neither a conn nor a slot, and stays registered `READABLE` under the token of its last id, so the EOF
/// of an upstream closes it early.
struct IdlePool {
    sockets: HashMap<UpstreamAddress, Vec<IdleSocket>>,
    capacity: usize,
}

impl IdlePool {
    fn new(capacity: usize) -> Self {
        Self {
            sockets: HashMap::new(),
            capacity,
        }
    }

    /// A full LIFO closes its oldest socket with a reset.
    fn park(
        &mut self,
        registry: &Registry,
        address: UpstreamAddress,
        token: Token,
        mut socket: StreamSocket,
        now: Instant,
    ) {
        if registry.reregister(&mut socket, token, Interest::READABLE).is_err() {
            close_socket(registry, socket, CloseKind::Reset);
            return;
        }
        let sockets = self.sockets.entry(address).or_default();
        if sockets.len() == self.capacity {
            close_socket(registry, sockets.remove(0).socket, CloseKind::Reset);
        }
        sockets.push(IdleSocket {
            socket,
            token,
            idle_since: now,
        });
    }

    /// Takes the newest socket of `address` that a 1-byte read finds in step, and closes the ones above it that hold an
    /// EOF, a stray byte or an error.
    fn take(
        &mut self,
        registry: &Registry,
        address: &UpstreamAddress,
        shared: &SharedLimits,
        now: Instant,
    ) -> Option<StreamSocket> {
        let sockets = self.sockets.get_mut(address)?;
        while let Some(mut idle) = sockets.pop() {
            match probe_idle(&mut idle.socket) {
                None => return Some(idle.socket),
                Some(end) => end_idle(registry, idle.socket, end, address, shared, now),
            }
        }
        None
    }

    fn handle_event(&mut self, registry: &Registry, token: Token, shared: &SharedLimits, now: Instant) {
        for (address, sockets) in &mut self.sockets {
            let Some((index, idle)) = sockets.iter_mut().enumerate().find(|(_, idle)| idle.token == token) else {
                continue;
            };
            if let Some(end) = probe_idle(&mut idle.socket) {
                let idle = sockets.remove(index);
                end_idle(registry, idle.socket, end, address, shared, now);
            }
            return;
        }
    }

    fn expire(&mut self, registry: &Registry, now: Instant) {
        for sockets in self.sockets.values_mut() {
            let expired = sockets
                .iter()
                .take_while(|idle| idle.idle_since + IDLE_UPSTREAM_TTL <= now)
                .count();
            for idle in sockets.drain(..expired) {
                close_socket(registry, idle.socket, CloseKind::Fin);
            }
        }
    }

    fn find_next_expiry(&self) -> Option<Instant> {
        self.sockets
            .values()
            .filter_map(|sockets| sockets.first())
            .map(|idle| idle.idle_since + IDLE_UPSTREAM_TTL)
            .min()
    }
}

struct IdleSocket {
    socket: StreamSocket,
    token: Token,
    idle_since: Instant,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum IdleEnd {
    Eof,
    StrayByte,
    Failed,
}

#[rustfmt::skip]
struct IoLoop {
    poll                : Poll,
    disk_pool           : Arc<WorkerPool<DiskRequest>>,
    router_pool         : Arc<WorkerPool<RouterJob>>,
    completions         : CompletionSender,
    completion_rx       : CompletionReceiver,

    udp                 : Vec<UdpPort>,
    udp_queued          : Vec<bool>,
    ready_udp           : VecDeque<usize>,
    listeners           : Vec<Listener>,
    listener_queued     : Vec<bool>,
    ready_listeners     : VecDeque<usize>,

    links               : HashMap<Token, LoopLink>,
    ready_reads         : VecDeque<Token>,
    upstream_links      : HashMap<Token, UpstreamLink>,
    upstream_events     : VecDeque<Token>,
    idle_upstreams      : IdlePool,

    core                : ServerCore,
    catalog_updates     : Receiver<CatalogUpdate>,

    recv_buffer         : Vec<u8>,
    send_buffer         : Vec<u8>,
    stream_buffer       : Vec<u8>,

    accept_paused_until : Option<Instant>,
    udp_paused_until    : Option<Instant>,
    is_primary          : bool,
    stop                : Arc<AtomicBool>,
    log                 : Arc<Log>,
}

impl IoLoop {
    fn new(
        poll: Poll,
        waker: Arc<Waker>,
        disk_pool: Arc<WorkerPool<DiskRequest>>,
        router_pool: Arc<WorkerPool<RouterJob>>,
        sockets: Sockets,
        catalog: Arc<Catalog>,
        catalog_updates: Receiver<CatalogUpdate>,
        configs: &ServerConfigs,
        worker: usize,
        stop: Arc<AtomicBool>,
        idle_upstream_sockets: usize,
        log: Arc<Log>,
    ) -> io::Result<Self> {
        let (completion_tx, completion_rx) = channel();
        let is_waiting = Arc::new(AtomicBool::new(false));
        let mut udp = Vec::new();
        for (index, socket) in sockets.udp.into_iter().enumerate() {
            udp.push(UdpPort::new(socket, poll.registry(), Token(FIRST_UDP + index))?);
        }
        let udp_count = udp.len();
        let allow_mtud = udp.iter().all(|port| !port.may_fragment());
        let core = ServerCore::new(catalog, configs, worker, allow_mtud);
        let mut listeners = Vec::new();
        for (index, mut listener) in sockets.listeners.into_iter().enumerate() {
            poll.registry()
                .register(&mut listener, Token(FIRST_LISTENER + index), Interest::READABLE)?;
            listeners.push(listener);
        }
        let listener_count = listeners.len();
        Ok(Self {
            poll,
            disk_pool,
            router_pool,
            completions: CompletionSender::with_wait_flag(completion_tx, waker, is_waiting.clone()),
            completion_rx: CompletionReceiver::new(completion_rx, is_waiting),
            udp,
            udp_queued: vec![false; udp_count],
            ready_udp: VecDeque::new(),
            listeners,
            listener_queued: vec![false; listener_count],
            ready_listeners: VecDeque::new(),
            links: HashMap::new(),
            ready_reads: VecDeque::new(),
            upstream_links: HashMap::new(),
            upstream_events: VecDeque::new(),
            idle_upstreams: IdlePool::new(idle_upstream_sockets),
            core,
            catalog_updates,
            recv_buffer: vec![0; UDP_RECV_BUFFER_BYTES],
            send_buffer: Vec::new(),
            stream_buffer: vec![0; STREAM_READ_BUFFER_BYTES],
            accept_paused_until: None,
            udp_paused_until: None,
            is_primary: worker == 0,
            stop,
            log,
        })
    }

    fn run(mut self) -> io::Result<()> {
        let mut events = Events::with_capacity(EVENT_CAPACITY);
        loop {
            let now = Instant::now();
            let timeout = if self.take_completions_before_wait(now) {
                Some(Duration::ZERO)
            } else {
                self.find_next_deadline(now).map(|at| at.saturating_duration_since(now))
            };
            let polled = self.poll.poll(&mut events, timeout);
            self.completion_rx.end_wait();
            match polled {
                Ok(()) => {}
                // An interrupted poll runs an empty turn, which sends what the completions taken before it produced
                Err(error) if error.kind() == ErrorKind::Interrupted => events.clear(),
                Err(error) => return Err(error),
            }
            if self.stop.load(Ordering::Relaxed) {
                return Ok(());
            }
            self.run_turn(&events, Instant::now(), STREAM_READ_BUDGET);
        }
    }

    fn run_turn(&mut self, events: &Events, now: Instant, read_budget: usize) {
        self.resume_paused(now);
        for event in events.iter() {
            let runs_read = is_read_event(event);
            let runs_write = is_write_event(event);
            match event.token() {
                WAKER => {
                    self.take_catalog_updates();
                    self.core.resume_memory_paused(now);
                }
                Token(index) if index < FIRST_LISTENER => {
                    self.serve_udp(index - FIRST_UDP, runs_read, runs_write);
                }
                Token(index) if index < FIRST_STREAM => {
                    if runs_read && self.accept_paused_until.is_none() {
                        self.enqueue_listener(index - FIRST_LISTENER);
                    }
                }
                Token(index) if index & UPSTREAM_TOKEN_BIT != 0 => {
                    let token = event.token();
                    if self.upstream_links.contains_key(&token) {
                        self.enqueue_upstream_events(token, runs_read, runs_write);
                    } else {
                        let registry = self.poll.registry();
                        let shared = self.core.shared();
                        self.idle_upstreams.handle_event(registry, token, shared, now);
                    }
                }
                token => self.enqueue_link_events(token, runs_read, runs_write, event.is_read_closed()),
            }
        }
        // @PERF A router thread that a release freed takes the job of the line walk at once, without the rest of the
        // turn, and so does one that a completion freed
        let mut has_router_job = self.submit_granted_jobs(now);
        self.drain_accepts(now);
        self.drain_udp_reads(now);
        self.drain_reads_with(now, read_budget);
        self.drain_upstream_events(now, read_budget);
        self.core.handle_timeout(now);
        self.drain_completions(now);
        has_router_job |= self.submit_granted_jobs(now);
        // A socket past its TTL closes before a request of the same turn can take it
        self.idle_upstreams.expire(self.poll.registry(), now);
        self.serve_ready_upstreams(now, read_budget);
        if self.is_primary
            && let Some(unix_secs) = SystemClock.unix_secs()
        {
            for line in self.core.shared().run_housekeeping(now, unix_secs) {
                self.log.push(line);
            }
        }
        self.flush_links(now);
        self.flush_udp(now);
        if self.core.has_queued_incoming() {
            has_router_job |= self.submit_jobs();
            let sent_at = self.run_accept_slice(now, Instant::now() + ACCEPT_SLICE);
            self.flush_udp(sent_at);
        }
        // @INVARIANT Submit jobs after `flush_links` and `flush_udp` so `ReadChunk` requests queued inside
        // `poll_link_bytes` leave in the same turn without waiting for another socket event
        has_router_job |= self.submit_jobs();
        // @PERF A spin opens only while a router job of this thread is out, since without one it spins its whole length
        // for a completion that does not come
        if has_router_job && self.core.has_router_jobs_out() && self.router_pool.is_dense() {
            self.spin_for_completions();
        }
    }

    fn take_catalog_updates(&mut self) {
        while let Ok(CatalogUpdate { catalog, replaced }) = self.catalog_updates.try_recv() {
            let _ = replaced.send(self.core.replace_catalog(catalog));
        }
    }

    fn take_completions_before_wait(&mut self, now: Instant) -> bool {
        self.completion_rx
            .take_before_wait(|completion| self.core.handle_completion(completion, now))
    }

    /// Polls the channel for `COMPLETION_SPIN` after a turn that handed a dense router pool a job while a router job is
    /// still out, and sends what a completion produced in the same turn.
    fn spin_for_completions(&mut self) {
        let deadline = Instant::now() + COMPLETION_SPIN;
        let completion = loop {
            match self.completion_rx.try_recv() {
                Ok(completion) => break completion,
                Err(_) if Instant::now() >= deadline => return,
                Err(_) => std::hint::spin_loop(),
            }
        };
        let now = Instant::now();
        self.core.handle_completion(completion, now);
        self.drain_completions(now);
        self.submit_granted_jobs(now);
        self.flush_links(now);
        self.flush_udp(now);
        self.submit_jobs();
    }

    fn run_accept_slice(&mut self, now: Instant, deadline: Instant) -> Instant {
        self.core.accept_queued(now);
        while self.core.has_queued_incoming() && Instant::now() < deadline {
            self.core.accept_queued(now);
        }
        let sent_at = Instant::now();
        self.core.drive_received(sent_at);
        sent_at
    }

    fn drain_completions(&mut self, now: Instant) {
        while let Ok(completion) = self.completion_rx.try_recv() {
            self.core.handle_completion(completion, now);
        }
    }

    /// Serves the passes that walks of other threads left for this thread before the jobs go, so a job that such a pass
    /// starts leaves in the same turn.
    fn submit_granted_jobs(&mut self, now: Instant) -> bool {
        self.core.apply_grants(now);
        self.submit_jobs()
    }

    /// Hands the jobs of the core to the pools and returns `true` when one went to the router pool.
    fn submit_jobs(&mut self) -> bool {
        let mut has_router_job = false;
        while let Some(job) = self.core.poll_job() {
            match job {
                Job::Disk(request) => self.disk_pool.submit(PoolJob {
                    job: request,
                    reply: self.completions.clone(),
                }),
                Job::Router(job) => {
                    has_router_job = true;
                    self.router_pool.submit(PoolJob {
                        job,
                        reply: self.completions.clone(),
                    });
                }
            }
        }
        has_router_job
    }

    fn find_next_deadline(&self, now: Instant) -> Option<Instant> {
        let has_ready_listeners = !self.ready_listeners.is_empty() && self.accept_paused_until.is_none();
        let has_ready_udp = !self.ready_udp.is_empty() && self.udp_paused_until.is_none();
        if !self.ready_reads.is_empty()
            || has_ready_listeners
            || has_ready_udp
            || self.core.has_queued_incoming()
            || self.core.has_ready_links()
            || !self.upstream_events.is_empty()
            || self.core.has_ready_upstreams()
        {
            return Some(now);
        }
        let housekeeping = self.is_primary.then(|| {
            SystemClock
                .unix_secs()
                .and_then(|unix_secs| self.core.shared().find_next_housekeeping_at(now, unix_secs))
        });
        [
            self.core.poll_timeout(),
            self.accept_paused_until,
            self.udp_paused_until,
            housekeeping.flatten(),
            self.idle_upstreams.find_next_expiry(),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    fn resume_paused(&mut self, now: Instant) {
        if self.accept_paused_until.is_some_and(|at| now >= at) {
            self.accept_paused_until = None;
            for listener in 0..self.listeners.len() {
                self.enqueue_listener(listener);
            }
        }
        if self.udp_paused_until.is_some_and(|at| now >= at) {
            self.udp_paused_until = None;
            for port in 0..self.udp.len() {
                self.enqueue_udp(port);
            }
        }
    }

    fn serve_udp(&mut self, port: usize, runs_read: bool, runs_write: bool) {
        if runs_read && self.udp_paused_until.is_none() {
            self.enqueue_udp(port);
        }
        if runs_write && let Some(udp) = self.udp.get_mut(port) {
            udp.flush_blocked();
        }
    }

    fn enqueue_udp(&mut self, port: usize) {
        if let Some(queued) = self.udp_queued.get_mut(port)
            && !*queued
        {
            *queued = true;
            self.ready_udp.push_back(port);
        }
    }

    fn drain_udp_reads(&mut self, now: Instant) {
        for _ in 0..self.ready_udp.len() {
            if self.udp_paused_until.is_some() {
                break;
            }
            let Some(port) = self.ready_udp.pop_front() else {
                break;
            };
            let Some(queued) = self.udp_queued.get_mut(port) else {
                break;
            };
            *queued = false;
            match self.receive(port, now) {
                UdpRecvOutcome::Drained => {}
                UdpRecvOutcome::BudgetReached => self.enqueue_udp(port),
                UdpRecvOutcome::Failed => {
                    self.udp_paused_until = Some(now + RETRY_PAUSE);
                }
            }
        }
    }

    fn receive(&mut self, port: usize, now: Instant) -> UdpRecvOutcome {
        let Self {
            udp, core, recv_buffer, ..
        } = self;
        let Some(udp) = udp.get_mut(port) else {
            return UdpRecvOutcome::Drained;
        };
        let outcome = udp.receive_bounded(recv_buffer, UDP_RECV_BATCH_BUDGET, |addr, dst_ip, ecn, datagram| {
            core.receive_datagram(now, addr, dst_ip, ecn, datagram);
        });
        core.drive_received(now);
        outcome
    }

    fn flush_udp(&mut self, now: Instant) {
        while !self.udp.iter().any(UdpPort::has_blocked) {
            let max_datagrams = self.udp.iter().map(UdpPort::max_datagrams).min().unwrap_or(1);
            let Some(transmit) = self.core.poll_transmit(now, max_datagrams, &mut self.send_buffer) else {
                break;
            };
            let Some(port) = pick_port(&self.udp, &transmit).and_then(|port| self.udp.get_mut(port)) else {
                break;
            };
            #[expect(clippy::indexing_slicing, reason = "poll_transmit wrote transmit.size bytes")]
            let bytes = &self.send_buffer[..transmit.size];
            if !port.send(transmit, bytes) {
                break;
            }
        }
        for (index, port) in self.udp.iter_mut().enumerate() {
            port.rearm(self.poll.registry(), Token(FIRST_UDP + index));
        }
    }

    fn enqueue_listener(&mut self, listener: usize) {
        if let Some(queued) = self.listener_queued.get_mut(listener)
            && !*queued
        {
            *queued = true;
            self.ready_listeners.push_back(listener);
        }
    }

    fn drain_accepts(&mut self, now: Instant) {
        for _ in 0..self.ready_listeners.len() {
            if self.accept_paused_until.is_some() {
                break;
            }
            let Some(listener) = self.ready_listeners.pop_front() else {
                break;
            };
            #[expect(clippy::indexing_slicing, reason = "enqueue_listener queues only listeners it holds")]
            let queued = &mut self.listener_queued[listener];
            *queued = false;
            if self.accept_from(listener, now, LINK_ACCEPT_BUDGET, Listener::accept) {
                self.enqueue_listener(listener);
            }
        }
    }

    fn accept_from(
        &mut self,
        listener: usize,
        now: Instant,
        budget: usize,
        mut next_socket: impl FnMut(&Listener) -> io::Result<(StreamSocket, Option<SocketAddr>)>,
    ) -> bool {
        let mut accepted_attempts = 0;
        while accepted_attempts < budget {
            #[expect(clippy::indexing_slicing, reason = "enqueue_listener queues only listeners it holds")]
            let accepted = next_socket(&self.listeners[listener]);
            let (mut socket, remote) = match accepted {
                Ok(accepted) => accepted,
                Err(error) if error.kind() == ErrorKind::WouldBlock => return false,
                Err(error) if is_skipped_accept_error(&error) => {
                    accepted_attempts += 1;
                    continue;
                }
                Err(error) => {
                    self.core.shared().record_accept_pause(&error, now);
                    self.accept_paused_until = Some(now + RETRY_PAUSE);
                    return false;
                }
            };
            accepted_attempts += 1;
            let Some(AcceptedLink { id, read_room }) = self.core.accept_link(remote, now) else {
                continue;
            };
            let token = link_token(id);
            let registered = socket
                .set_nodelay()
                .and_then(|()| self.poll.registry().register(&mut socket, token, Interest::READABLE));
            if registered.is_err() {
                self.core.handle_link_eof(id, now);
                continue;
            }
            self.links.insert(
                token,
                LoopLink {
                    socket,
                    id,
                    read_room,
                    is_write_armed: false,
                    is_read_queued: false,
                    is_read_closed: false,
                },
            );
        }
        true
    }

    fn enqueue_link_events(&mut self, token: Token, runs_read: bool, runs_write: bool, is_read_closed: bool) {
        if let Some(link) = self.links.get_mut(&token) {
            link.is_read_closed |= is_read_closed;
            if runs_write {
                self.core.enqueue_link(link.id);
            }
        }
        if runs_read {
            self.enqueue_read(token);
        }
    }

    fn enqueue_read(&mut self, token: Token) {
        if let Some(link) = self.links.get_mut(&token)
            && !link.is_read_queued
        {
            link.is_read_queued = true;
            self.ready_reads.push_back(token);
        }
    }

    fn drain_reads_with(&mut self, now: Instant, budget: usize) {
        for _ in 0..self.ready_reads.len() {
            let Some(token) = self.ready_reads.pop_front() else {
                break;
            };
            let Some(link) = self.links.get_mut(&token) else {
                continue;
            };
            link.is_read_queued = false;
            if self.read_link(token, now, budget) {
                self.enqueue_read(token);
            }
        }
    }

    /// Reads up to `budget` bytes from `token`, each read sized by the core, returning `true` when the budget stopped the
    /// loop before `WouldBlock`. A link whose read room is zero ends once its peer closed, since the bytes it waits
    /// for will not come.
    fn read_link(&mut self, token: Token, now: Instant, budget: usize) -> bool {
        let Some(link) = self.links.get_mut(&token) else {
            return false;
        };
        let mut total_read = 0;
        while total_read < budget {
            let room = (budget - total_read).min(self.stream_buffer.len()).min(link.read_room);
            if room == 0 {
                if !link.is_read_closed {
                    return false;
                }
                break;
            }
            match read_socket(&mut link.socket, &mut self.stream_buffer, room) {
                Ok([]) => break,
                Ok(bytes) => {
                    total_read += bytes.len();
                    match self.core.handle_link_bytes(link.id, bytes, now) {
                        Some(read_room) => link.read_room = read_room,
                        None => return false,
                    }
                }
                Err(error) if error.kind() == ErrorKind::WouldBlock => return false,
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
        if total_read >= budget {
            return true;
        }
        self.core.handle_link_eof(link.id, now);
        if let Some(mut link) = self.links.remove(&token) {
            let _ = self.poll.registry().deregister(&mut link.socket);
        }
        false
    }

    fn enqueue_upstream_events(&mut self, token: Token, runs_read: bool, runs_write: bool) {
        if let Some(link) = self.upstream_links.get_mut(&token) {
            link.wants_read |= runs_read;
            link.wants_write |= runs_write;
            if !link.is_queued {
                link.is_queued = true;
                self.upstream_events.push_back(token);
            }
        }
    }

    fn drain_upstream_events(&mut self, now: Instant, budget: usize) {
        for _ in 0..self.upstream_events.len() {
            let Some(token) = self.upstream_events.pop_front() else {
                break;
            };
            let Some(link) = self.upstream_links.get_mut(&token) else {
                continue;
            };
            link.is_queued = false;
            let wants_read = mem::take(&mut link.wants_read);
            let wants_write = mem::take(&mut link.wants_write);
            if !link.is_connected {
                match link.socket.check_connect() {
                    Ok(true) => {
                        link.is_connected = true;
                        self.core.handle_upstream_connected(link.id, false, now);
                    }
                    Ok(false) => {
                        // Windows AFD clears WRITABLE when it delivers an event without `WouldBlock`, so rearm restores it
                        link.is_write_armed = false;
                        rearm_writable(
                            self.poll.registry(),
                            &mut link.socket,
                            token,
                            &mut link.is_write_armed,
                            true,
                        );
                        continue;
                    }
                    Err(error) => {
                        let id = link.id;
                        self.core.handle_upstream_failed(id, &error, now);
                        self.close_upstream(token, CloseKind::Reset);
                        continue;
                    }
                }
                self.write_upstream(token, now, budget);
                self.read_upstream(token, now, budget, false);
                continue;
            }
            if wants_write {
                self.write_upstream(token, now, budget);
            }
            if wants_read {
                self.read_upstream(token, now, budget, false);
            }
        }
    }

    fn serve_ready_upstreams(&mut self, now: Instant, budget: usize) {
        while let Some(ready) = self.core.poll_ready_upstream(now) {
            match ready {
                UpstreamReady::Open { id, address, may_reuse } => {
                    let token = upstream_token(id);
                    if self.upstream_links.contains_key(&token) {
                        self.read_upstream(token, now, budget, false);
                    } else if !(may_reuse && self.reuse_upstream(id, &address, now, budget)) {
                        self.dial_upstream(id, &address, now);
                    }
                }
                UpstreamReady::Idle { id, address } => {
                    let token = upstream_token(id);
                    if let Some(link) = self.upstream_links.remove(&token) {
                        let registry = self.poll.registry();
                        self.idle_upstreams.park(registry, address, token, link.socket, now);
                    }
                }
                UpstreamReady::Close(id) => {
                    self.close_upstream(upstream_token(id), CloseKind::Reset);
                }
            }
        }
    }

    fn reuse_upstream(&mut self, id: UpstreamId, address: &UpstreamAddress, now: Instant, budget: usize) -> bool {
        let token = upstream_token(id);
        let registry = self.poll.registry();
        let shared = self.core.shared();
        let Some(mut socket) = self.idle_upstreams.take(registry, address, shared, now) else {
            return false;
        };
        if registry.reregister(&mut socket, token, Interest::READABLE).is_err() {
            close_socket(registry, socket, CloseKind::Reset);
            return false;
        }
        self.upstream_links.insert(
            token,
            UpstreamLink {
                socket,
                id,
                is_connected: true,
                is_write_armed: false,
                wants_read: false,
                wants_write: false,
                is_queued: false,
            },
        );
        self.core.handle_upstream_connected(id, true, now);
        self.write_upstream(token, now, budget);
        self.read_upstream(token, now, budget, false);
        true
    }

    fn dial_upstream(&mut self, id: UpstreamId, address: &UpstreamAddress, now: Instant) {
        let token = upstream_token(id);
        let dialed = dial_socket(address).and_then(|mut socket| {
            self.poll
                .registry()
                .register(&mut socket, token, Interest::READABLE | Interest::WRITABLE)?;
            Ok(socket)
        });
        match dialed {
            Ok(socket) => {
                self.upstream_links.insert(
                    token,
                    UpstreamLink {
                        socket,
                        id,
                        is_connected: false,
                        is_write_armed: true,
                        wants_read: false,
                        wants_write: false,
                        is_queued: false,
                    },
                );
            }
            Err(error) => self.core.handle_upstream_failed(id, &error, now),
        }
    }

    fn write_upstream(&mut self, token: Token, now: Instant, budget: usize) {
        let Some(link) = self.upstream_links.get_mut(&token) else {
            return;
        };
        match self.core.poll_upstream_bytes(link.id, &mut link.socket, now) {
            UpstreamState::Closed => self.close_upstream(token, CloseKind::Reset),
            UpstreamState::ReadOnce => {
                rearm_writable(
                    self.poll.registry(),
                    &mut link.socket,
                    token,
                    &mut link.is_write_armed,
                    false,
                );
                self.read_upstream(token, now, budget, true);
            }
            state => rearm_writable(
                self.poll.registry(),
                &mut link.socket,
                token,
                &mut link.is_write_armed,
                state == UpstreamState::Blocked,
            ),
        }
    }

    /// A `WouldBlock` after a failed write tells the core that the socket held zero bytes more.
    fn read_upstream(&mut self, token: Token, now: Instant, budget: usize, is_after_write_error: bool) {
        let Some(link) = self.upstream_links.get_mut(&token) else {
            return;
        };
        let id = link.id;
        let mut total_read = 0;
        while total_read < budget {
            let room = self
                .core
                .poll_upstream_read(id, now)
                .min(self.stream_buffer.len())
                .min(budget - total_read);
            if room == 0 {
                return;
            }
            match read_socket(&mut link.socket, &mut self.stream_buffer, room) {
                Ok([]) => {
                    self.core.handle_upstream_eof(id, now);
                    self.close_upstream(token, CloseKind::Fin);
                    return;
                }
                Ok(bytes) => {
                    total_read += bytes.len();
                    self.core.handle_upstream_bytes(id, bytes, now);
                }
                Err(error) if error.kind() == ErrorKind::WouldBlock => {
                    if is_after_write_error {
                        self.core.handle_upstream_failed(id, &error, now);
                    }
                    return;
                }
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(error) => {
                    self.core.handle_upstream_failed(id, &error, now);
                    self.close_upstream(token, CloseKind::Reset);
                    return;
                }
            }
        }
        self.enqueue_upstream_events(token, true, false);
    }

    fn close_upstream(&mut self, token: Token, kind: CloseKind) {
        if let Some(link) = self.upstream_links.remove(&token) {
            close_socket(self.poll.registry(), link.socket, kind);
        }
    }

    fn flush_one_link(&mut self, token: Token, now: Instant) {
        if let Some(mut link) = self.links.remove(&token)
            && let Some(read) = flush_link(&mut self.core, self.poll.registry(), token, &mut link, now)
        {
            link.read_room = read.room;
            self.links.insert(token, link);
            if read.needs_read {
                self.enqueue_read(token);
            }
        }
    }

    fn flush_links(&mut self, now: Instant) {
        for _ in 0..self.core.ready_links_len() {
            let Some(id) = self.core.poll_ready_link() else {
                break;
            };
            self.flush_one_link(link_token(id), now);
        }
    }
}

fn start_disk_pool(static_files: Arc<StaticFiles>, count: usize) -> Result<Arc<WorkerPool<DiskRequest>>, String> {
    WorkerPool::start("disk", count, move |request: DiskRequest, _| {
        Some(request.execute(&static_files))
    })
}

/// The disk pool of a `Router` served as a backend, which reads no files, so the pool holds no thread.
fn start_idle_disk_pool() -> Result<Arc<WorkerPool<DiskRequest>>, String> {
    WorkerPool::start("disk", 0, |_: DiskRequest, _| None)
}

fn start_router_pool(count: usize) -> Result<Arc<WorkerPool<RouterJob>>, String> {
    WorkerPool::start("router", count, |job: RouterJob, ready| {
        job.start().map(|job| job.run(Instant::now(), ready))
    })
}

fn run_pool_worker<J>(state: &PoolState<J>, run_job: &impl Fn(J, &CompletionSender) -> Option<Completion>) {
    let mut job_time = Duration::ZERO;
    while let Some(job) = state.spin_for_job().or_else(|| state.wait_for_job()) {
        let started = PoolInstant::now();
        if let Some(completion) = run_job(job.job, &job.reply) {
            job.reply.send(completion);
        }
        job_time = calculate_average(job_time, started.elapsed());
        // Each worker keeps its average and writes the shared flag only when its verdict differs, so the cache line
        // of the flag stays read-only between two changes
        let is_quick = job_time <= COMPLETION_SPIN;
        if state.is_quick.load(Ordering::Relaxed) != is_quick {
            state.is_quick.store(is_quick, Ordering::Relaxed);
        }
    }
}

/// A pool spins, and its network thread spins for completions, only on a machine of `MIN_SPIN_CPUS` or more.
fn can_spin_on(cpus: usize) -> bool {
    cpus >= MIN_SPIN_CPUS
}

/// A parked worker is woken when the queue holds more jobs than the spinner can take.
fn wakes_parked_worker(parked: usize, queued: usize, has_spinner: bool) -> bool {
    parked > 0 && queued > usize::from(has_spinner)
}

/// The average of the gaps between submits, or of the job times of a worker, after one more sample, seven parts old
/// to one part new.
fn calculate_average(average: Duration, sample: Duration) -> Duration {
    (average * 7 + sample.min(MAX_AVERAGE_SAMPLE)) / 8
}

/// Locks both kernel buffers of a TCP socket at `UPSTREAM_BUFFER_BYTES` before a byte moves, which also turns the
/// autotuning of Linux off.
fn dial_socket(address: &UpstreamAddress) -> io::Result<StreamSocket> {
    match address {
        UpstreamAddress::Ip(address) => {
            let socket = TcpStream::connect(*address)?;
            let socket_ref = SockRef::from(&socket);
            let _ = socket_ref.set_recv_buffer_size(UPSTREAM_BUFFER_BYTES);
            let _ = socket_ref.set_send_buffer_size(UPSTREAM_BUFFER_BYTES);
            Ok(StreamSocket::Tcp(socket))
        }
        #[cfg(unix)]
        UpstreamAddress::Unix(path) => UnixStream::connect(path).map(StreamSocket::Unix),
    }
}

/// Reads one byte of an idle socket. A `WouldBlock` returns `None`, which leaves the socket in step for the next
/// request.
fn probe_idle(socket: &mut impl Read) -> Option<IdleEnd> {
    loop {
        match socket.read(&mut [0u8; 1]) {
            Err(error) if error.kind() == ErrorKind::WouldBlock => return None,
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(_) => return Some(IdleEnd::Failed),
            Ok(0) => return Some(IdleEnd::Eof),
            Ok(_) => return Some(IdleEnd::StrayByte),
        }
    }
}

/// A byte left unread at the end of an exchange counts as a failure of its upstream.
fn end_idle(
    registry: &Registry,
    socket: StreamSocket,
    end: IdleEnd,
    address: &UpstreamAddress,
    shared: &SharedLimits,
    now: Instant,
) {
    let kind = match end {
        IdleEnd::Eof => CloseKind::Fin,
        IdleEnd::StrayByte => {
            shared.record_upstream_failure(address.to_string(), PAST_BODY_TEXT.to_owned(), now);
            CloseKind::Reset
        }
        IdleEnd::Failed => CloseKind::Reset,
    };
    close_socket(registry, socket, kind);
}

fn close_socket(registry: &Registry, mut socket: StreamSocket, kind: CloseKind) {
    let _ = registry.deregister(&mut socket);
    if kind == CloseKind::Reset {
        arm_reset(&socket);
    }
}

/// Makes the drop of a TCP socket send a reset, so `nakd` keeps zero `TIME_WAIT` for it.
fn arm_reset(socket: &StreamSocket) {
    match socket {
        StreamSocket::Tcp(socket) => {
            let _ = SockRef::from(socket).set_linger(Some(Duration::ZERO));
        }
        #[cfg(unix)]
        StreamSocket::Unix(_) => {}
    }
}

// @INVARIANT Link ids grow from `FIRST_STREAM` without reuse, and the targets of `nakd` hold 64-bit tokens, so a link
// token stays below `UPSTREAM_TOKEN_BIT`
fn upstream_token(id: UpstreamId) -> Token {
    Token(UPSTREAM_TOKEN_BIT | id.0)
}

#[expect(
    clippy::expect_used,
    reason = "link ids grow from FIRST_STREAM by one per link, far below the 64-bit tokens of mio"
)]
fn link_token(id: LinkId) -> Token {
    Token(FIRST_STREAM.checked_add(id.0).expect("a link id fits in mio Token"))
}

/// Returns the next read of a link that stays, or `None` once its socket closed.
fn flush_link(
    core: &mut ServerCore,
    registry: &Registry,
    token: Token,
    link: &mut LoopLink,
    now: Instant,
) -> Option<LinkRead> {
    let (read, is_blocked) = match core.poll_link_bytes(link.id, &mut link.socket, now) {
        LinkState::Open(read) => (read, false),
        LinkState::Blocked(read) => (read, true),
        LinkState::Closed => {
            let _ = registry.deregister(&mut link.socket);
            return None;
        }
    };
    rearm_writable(registry, &mut link.socket, token, &mut link.is_write_armed, is_blocked);
    Some(read)
}

/// Whether `path` holds a socket file that a stopped listener left, which refuses a connect. A live listener accepts
/// the connect and keeps its file.
#[cfg(unix)]
fn is_stale_socket(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_socket())
        && std::os::unix::net::UnixStream::connect(path)
            .is_err_and(|error| error.kind() == ErrorKind::ConnectionRefused)
}

fn is_skipped_accept_error(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        ErrorKind::Interrupted | ErrorKind::ConnectionAborted | ErrorKind::ConnectionReset
    )
}

fn read_join(joined: thread::Result<io::Result<()>>) -> Result<(), String> {
    match joined {
        Ok(Ok(())) => Ok(()),
        Ok(Err(error)) => Err(format!("I/O loop failed: {error}")),
        Err(payload) => Err(format!("I/O thread panicked: {}", read_panic_message(&*payload))),
    }
}

fn read_panic_message(payload: &(dyn Any + Send)) -> &str {
    if let Some(message) = payload.downcast_ref::<&str>() {
        message
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message
    } else {
        "non-string panic payload"
    }
}

/// Selects the UDP socket matching `transmit.src_ip`, falling back to a wildcard or same-family socket and then to the
/// first socket. Returns `None` for an empty `ports`.
fn pick_port(ports: &[UdpPort], transmit: &quinn_proto::Transmit) -> Option<usize> {
    let is_v6 = transmit.destination.is_ipv6();
    let find = |is_match: &dyn Fn(&UdpPort) -> bool| ports.iter().position(is_match);
    find(&|port| Some(port.local_addr().ip()) == transmit.src_ip)
        .or_else(|| find(&|port| port.local_addr().is_ipv6() == is_v6 && port.local_addr().ip().is_unspecified()))
        .or_else(|| find(&|port| port.local_addr().is_ipv6() == is_v6))
        .or_else(|| (!ports.is_empty()).then_some(0))
}

/// Reads from `socket` into the first `room` bytes of `buffer` and returns the bytes it read.
#[expect(
    clippy::indexing_slicing,
    reason = "callers cap room at buffer.len(), and a read returns at most room bytes"
)]
fn read_socket<'a>(socket: &mut impl Read, buffer: &'a mut [u8], room: usize) -> io::Result<&'a [u8]> {
    let len = socket.read(&mut buffer[..room])?;
    Ok(&buffer[..len])
}

fn bind_worker_sockets(binds: &[IpAddr], port: u16, worker_count: usize) -> io::Result<(Vec<Sockets>, u16)> {
    let reuse_port = worker_count > 1;
    let attempts = if port == 0 { BIND_ATTEMPTS } else { 1 };
    let mut last_error = None;
    for attempt in 0..attempts {
        let order = if ALTERNATES_BIND_ORDER && attempt % 2 == 1 {
            BindOrder::UdpFirst
        } else {
            BindOrder::TcpFirst
        };
        match bind_all_workers(binds, port, worker_count, reuse_port, order) {
            Ok(bound) => return Ok(bound),
            // Windows rejects binds in excluded port ranges with `PermissionDenied`, so ephemeral port 0 retries on both errors
            Err(error) if matches!(error.kind(), ErrorKind::AddrInUse | ErrorKind::PermissionDenied) => {
                last_error = Some(error)
            }
            Err(error) => return Err(error),
        }
    }
    Err(last_error.unwrap_or_else(|| io::Error::from(ErrorKind::AddrInUse)))
}

fn bind_all_workers(
    binds: &[IpAddr],
    port: u16,
    worker_count: usize,
    reuse_port: bool,
    order: BindOrder,
) -> io::Result<(Vec<Sockets>, u16)> {
    #[cfg(target_os = "linux")]
    if reuse_port && port != 0 {
        // Probe without SO_REUSEPORT before opening worker sockets so a second daemon under the same UID fails with AddrInUse
        for &ip in binds {
            probe_port_available(SocketAddr::new(ip, port))?;
        }
    }
    let mut workers = Vec::with_capacity(worker_count);
    let first = bind_all(binds, port, reuse_port, order)?;
    let resolved_port = first.port;
    workers.push(first);
    for _ in 1..worker_count {
        workers.push(bind_all(binds, resolved_port, reuse_port, order)?);
    }
    Ok((workers, resolved_port))
}

#[cfg(target_os = "linux")]
fn probe_port_available(address: SocketAddr) -> io::Result<()> {
    probe_tcp_available(address).map_err(|error| label_bind_error(error, TCP_LABEL, address))?;
    probe_udp_available(address).map_err(|error| label_bind_error(error, UDP_LABEL, address))
}

#[cfg(target_os = "linux")]
fn probe_tcp_available(address: SocketAddr) -> io::Result<()> {
    let probe = Socket::new(Domain::for_address(address), Type::STREAM, Some(Protocol::TCP))?;
    if address.is_ipv6() {
        probe.set_only_v6(true)?;
    }
    probe.set_reuse_address(true)?;
    probe.bind(&address.into())
}

#[cfg(target_os = "linux")]
fn probe_udp_available(address: SocketAddr) -> io::Result<()> {
    let probe = Socket::new(Domain::for_address(address), Type::DGRAM, Some(Protocol::UDP))?;
    if address.is_ipv6() {
        probe.set_only_v6(true)?;
    }
    probe.bind(&address.into())
}

// TCP first on port 0 lets Windows skip its excluded TCP ranges without probing blocked UDP ports, and Linux keeps that
// order with its probes. Windows retries UDP first, since its TCP ports in a row can sit inside one excluded UDP range
fn bind_all(binds: &[IpAddr], initial_port: u16, reuse_port: bool, order: BindOrder) -> io::Result<Sockets> {
    match order {
        BindOrder::TcpFirst => bind_tcp_first(binds, initial_port, reuse_port),
        BindOrder::UdpFirst => bind_udp_first(binds, initial_port, reuse_port),
    }
}

fn bind_tcp_first(binds: &[IpAddr], initial_port: u16, reuse_port: bool) -> io::Result<Sockets> {
    let mut tcp = Vec::new();
    let mut port = initial_port;
    for &ip in binds {
        let address = SocketAddr::new(ip, port);
        #[cfg(target_os = "linux")]
        if reuse_port && initial_port == 0 && port != 0 {
            probe_tcp_available(address).map_err(|error| label_bind_error(error, TCP_LABEL, address))?;
        }
        let listener = bind_tcp(address, reuse_port).map_err(|error| label_bind_error(error, TCP_LABEL, address))?;
        port = listener.local_addr()?.port();
        tcp.push(listener);
    }
    #[cfg(target_os = "linux")]
    if reuse_port && initial_port == 0 {
        // @SECURITY Probe the ephemeral UDP port without SO_REUSEPORT before worker 0 binds it so an existing same-UID
        // UDP listener on that port cannot split incoming QUIC datagrams with nakd
        for &ip in binds {
            let address = SocketAddr::new(ip, port);
            probe_udp_available(address).map_err(|error| label_bind_error(error, UDP_LABEL, address))?;
        }
    }
    let mut udp = Vec::new();
    for &ip in binds {
        let address = SocketAddr::new(ip, port);
        udp.push(bind_udp(address, reuse_port).map_err(|error| label_bind_error(error, UDP_LABEL, address))?);
    }
    Ok(Sockets {
        udp,
        listeners: tcp.into_iter().map(Listener::Tcp).collect(),
        port,
    })
}

fn bind_udp_first(binds: &[IpAddr], initial_port: u16, reuse_port: bool) -> io::Result<Sockets> {
    let mut udp = Vec::new();
    let mut port = initial_port;
    for &ip in binds {
        let address = SocketAddr::new(ip, port);
        let socket = bind_udp(address, reuse_port).map_err(|error| label_bind_error(error, UDP_LABEL, address))?;
        port = socket.local_addr()?.port();
        udp.push(socket);
    }
    let mut tcp = Vec::new();
    for &ip in binds {
        let address = SocketAddr::new(ip, port);
        tcp.push(bind_tcp(address, reuse_port).map_err(|error| label_bind_error(error, TCP_LABEL, address))?);
    }
    Ok(Sockets {
        udp,
        listeners: tcp.into_iter().map(Listener::Tcp).collect(),
        port,
    })
}

fn label_bind_error(error: io::Error, protocol: &str, address: SocketAddr) -> io::Error {
    let text = match address.port() {
        0 => format!("{protocol} on {}, {error}", address.ip()),
        _ => format!("{protocol} on {address}, {error}"),
    };
    io::Error::new(error.kind(), text)
}

fn bind_udp(address: SocketAddr, reuse_port: bool) -> io::Result<UdpSocket> {
    #[cfg(not(target_os = "linux"))]
    let _ = reuse_port;
    let socket = Socket::new(Domain::for_address(address), Type::DGRAM, Some(Protocol::UDP))?;
    // Linux defaults IPv6 sockets to dual-stack, which causes `AddrInUse` when binding both wildcard IPv4 and IPv6
    if address.is_ipv6() {
        socket.set_only_v6(true)?;
    }
    #[cfg(target_os = "linux")]
    if reuse_port {
        socket.set_reuse_port(true)?;
    }
    socket.set_nonblocking(true)?;
    socket.bind(&address.into())?;
    Ok(UdpSocket::from_std(socket.into()))
}

fn bind_tcp(address: SocketAddr, reuse_port: bool) -> io::Result<TcpListener> {
    #[cfg(not(target_os = "linux"))]
    let _ = reuse_port;
    let socket = Socket::new(Domain::for_address(address), Type::STREAM, Some(Protocol::TCP))?;
    if address.is_ipv6() {
        socket.set_only_v6(true)?;
    }
    #[cfg(unix)]
    socket.set_reuse_address(true)?;
    #[cfg(target_os = "linux")]
    if reuse_port {
        socket.set_reuse_port(true)?;
    }
    socket.set_nonblocking(true)?;
    socket.bind(&address.into())?;
    socket.listen(LISTEN_BACKLOG)?;
    Ok(TcpListener::from_std(socket.into()))
}

fn bind_gateway_listeners(address: &UpstreamAddress, worker_count: usize) -> io::Result<(Vec<Sockets>, u16)> {
    let into_sockets = |listener, port| Sockets {
        udp: Vec::new(),
        listeners: vec![listener],
        port,
    };
    match address {
        UpstreamAddress::Ip(address) => {
            let reuse_port = worker_count > 1;
            #[cfg(target_os = "linux")]
            if reuse_port && address.port() != 0 {
                probe_tcp_available(*address)?;
            }
            let mut bound = *address;
            let mut workers = Vec::with_capacity(worker_count);
            for _ in 0..worker_count {
                let listener = bind_tcp(bound, reuse_port)?;
                bound.set_port(listener.local_addr()?.port());
                workers.push(into_sockets(Listener::Tcp(listener), bound.port()));
            }
            Ok((workers, bound.port()))
        }
        #[cfg(unix)]
        UpstreamAddress::Unix(path) => {
            let listener = match UnixListener::bind(path) {
                Err(error) if error.kind() == ErrorKind::AddrInUse && is_stale_socket(path) => {
                    fs::remove_file(path)?;
                    UnixListener::bind(path)?
                }
                bound => bound?,
            };
            Ok((vec![into_sockets(Listener::Unix(listener), 0)], 0))
        }
    }
}

#[cfg(test)]
#[cfg(not(loom))]
fn bind_sockets(binds: &[IpAddr], port: u16) -> io::Result<Sockets> {
    let (mut workers, _) = bind_worker_sockets(binds, port, 1)?;
    Ok(workers.pop().expect("one worker socket set"))
}

#[cfg(test)]
#[cfg(not(loom))]
mod tests;

#[cfg(test)]
#[cfg(loom)]
mod loom_tests;
