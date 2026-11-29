//! Non-blocking `mio` worker loops driving per-core UDP and TCP sockets alongside the shared `WorkerPool` threads.
//! Bounds per-turn accept, UDP receive, TCP read, and TCP write budgets so bursts on one socket cannot starve peers.
#![forbid(unsafe_code)]

use std::any::Any;
use std::collections::{HashMap, VecDeque};
use std::io::{self, ErrorKind, Read};
use std::net::{IpAddr, SocketAddr};
use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use mio::net::{TcpListener, TcpStream, UdpSocket};
use mio::{Events, Interest, Poll, Registry, Token, Waker};
use socket2::{Domain, Protocol, Socket, Type};

use nak_transport::{
    Clock, SystemClock, UDP_RECV_BUFFER_SIZE, UdpPort, UdpRecvOutcome, event_runs_read,
    event_runs_write, rearm_writable,
};

use crate::core::{Completion, Job, ServerConfigs, ServerCore, TcpId, TcpState};
use crate::limits::SharedLimits;
use crate::os::raise_open_file_limit;
use crate::router::{Router, RouterJob, install_panic_hook};
use crate::startup::{ServerSizing, Site};
use crate::static_files::{DiskRequest, StaticDir};

const WAKER: Token = Token(0);
const FIRST_UDP: usize = 1;
const FIRST_LISTENER: usize = 1 << 16;
const FIRST_STREAM: usize = 1 << 20;
const EVENT_CAPACITY: usize = 256;
const LISTEN_BACKLOG: i32 = 1024;
const BIND_ATTEMPTS: usize = 64;
const TCP_READ_BUFFER_SIZE: usize = 64 * 1024;
const TCP_READ_BUDGET: usize = TCP_READ_BUFFER_SIZE;
const TCP_ACCEPT_BUDGET: usize = 64;
const UDP_RECV_BATCH_BUDGET: usize = 64;
const RETRY_PAUSE: Duration = Duration::from_millis(100);
const LOG_PREFIX: &str = "[nakd]";

#[rustfmt::skip]
pub struct Server {
    port        : u16,
    stop        : Arc<AtomicBool>,
    shared      : Arc<SharedLimits>,
    disk_pool   : Arc<WorkerPool<DiskRequest>>,
    router_pool : Arc<WorkerPool<RouterJob>>,
    threads     : Vec<JoinHandle<io::Result<()>>>,
    notices     : Vec<String>,
}

impl Server {
    /// Binds TCP and UDP sockets on every address in `site` and spawns the I/O, disk-read and router threads, the last
    /// only when `router` holds routes. A `Router::new()` without routes serves the folder of `site` as `nakd` does.
    /// When `site.port` is `0`, worker `0` binds TCP first to pick an ephemeral port shared across all workers and UDP.
    /// Raises the open file limit and sizes the server from it before the first socket opens.
    pub fn start(site: &Site, router: Router) -> Result<Self, String> {
        router.check(&site.catalog, site.single_file.as_deref())?;
        let parallelism = thread::available_parallelism().map_or(1, NonZeroUsize::get);
        let worker_count = if cfg!(target_os = "linux") {
            parallelism
        } else {
            1
        };
        let sizing = ServerSizing::calculate(
            &site.limits,
            site.binds.len(),
            worker_count,
            parallelism,
            raise_open_file_limit(),
            router.calculate_workers(parallelism),
        )?;
        if sizing.router_workers > 0 {
            install_panic_hook();
        }
        let configs = ServerConfigs::build(site, &sizing, Arc::new(SystemClock), Arc::new(router))?;
        let (worker_sockets, port) = bind_worker_sockets(&site.binds, site.port, sizing.io_workers)
            .map_err(|error| match error.kind() {
                ErrorKind::AddrInUse => format!(
                    "port {} is already in use (choose another port with --port <N>): {error}",
                    site.port
                ),
                _ => format!("cannot bind port {}: {error}", site.port),
            })?;
        let disk_pool = start_disk_pool(configs.static_dir.clone(), sizing.disk_workers)?;
        let router_pool = start_router_pool(sizing.router_workers)?;
        let stop = Arc::new(AtomicBool::new(false));
        let mut wakers = Vec::with_capacity(worker_sockets.len());
        let mut loops = Vec::with_capacity(worker_sockets.len());
        for (index, sockets) in worker_sockets.into_iter().enumerate() {
            let poll = Poll::new().map_err(|error| error.to_string())?;
            let waker =
                Arc::new(Waker::new(poll.registry(), WAKER).map_err(|error| error.to_string())?);
            let core = ServerCore::new(site.catalog.clone(), &configs, index);
            let io_loop = IoLoop::new(
                poll,
                waker.clone(),
                disk_pool.clone(),
                router_pool.clone(),
                sockets,
                core,
                stop.clone(),
                index == 0,
            )
            .map_err(|error| error.to_string())?;
            wakers.push(waker);
            loops.push(io_loop);
        }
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
            threads,
            notices: sizing.format_notices(),
        })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn notices(&self) -> &[String] {
        &self.notices
    }

    pub fn wait(mut self) -> Result<(), String> {
        let mut first_error = None;
        for thread in self.threads.drain(..) {
            if let Err(error) = read_join(thread.join()) {
                first_error.get_or_insert(error);
            }
        }
        self.disk_pool.shut_down();
        self.router_pool.shut_down();
        match first_error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.shared.wake_all_workers();
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
        self.disk_pool.shut_down();
        self.router_pool.shut_down();
    }
}

struct PoolJob<J> {
    job: J,
    reply_tx: Sender<Completion>,
    waker: Arc<Waker>,
}

struct PoolQueue<J> {
    jobs: VecDeque<PoolJob<J>>,
    stop: bool,
}

struct WorkerPool<J> {
    queue: Arc<(Mutex<PoolQueue<J>>, Condvar)>,
    threads: Mutex<Vec<JoinHandle<()>>>,
}

impl<J: Send + 'static> WorkerPool<J> {
    fn start(
        name: &str,
        count: usize,
        run_job: impl Fn(J) -> Option<Completion> + Send + Sync + 'static,
    ) -> Result<Arc<Self>, String> {
        let queue = Arc::new((
            Mutex::new(PoolQueue {
                jobs: VecDeque::new(),
                stop: false,
            }),
            Condvar::new(),
        ));
        let run_job = Arc::new(run_job);
        let mut threads = Vec::with_capacity(count);
        for index in 0..count {
            let worker_queue = queue.clone();
            let worker_run_job = run_job.clone();
            match thread::Builder::new()
                .name(format!("nakd-{name}-{index}"))
                .spawn(move || run_pool_worker(&worker_queue, &*worker_run_job))
            {
                Ok(handle) => threads.push(handle),
                Err(error) => {
                    {
                        let (lock, cvar) = &*queue;
                        lock.lock().expect("pool queue poisoned").stop = true;
                        cvar.notify_all();
                    }
                    for handle in threads {
                        let _ = handle.join();
                    }
                    return Err(format!("failed to spawn {name} worker thread: {error}"));
                }
            }
        }
        Ok(Arc::new(Self {
            queue,
            threads: Mutex::new(threads),
        }))
    }
}

impl<J> WorkerPool<J> {
    fn submit(&self, job: PoolJob<J>) {
        let (lock, cvar) = &*self.queue;
        let mut guard = lock.lock().expect("pool queue poisoned");
        if guard.stop {
            return;
        }
        guard.jobs.push_back(job);
        cvar.notify_one();
    }

    fn shut_down(&self) {
        {
            let (lock, cvar) = &*self.queue;
            let mut guard = lock.lock().expect("pool queue poisoned");
            guard.stop = true;
            guard.jobs.clear();
            cvar.notify_all();
        }
        let mut threads = self.threads.lock().expect("pool threads poisoned");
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
    tcp: Vec<TcpListener>,
    port: u16,
}

struct TcpLink {
    socket: TcpStream,
    id: TcpId,
    is_write_armed: bool,
    is_read_queued: bool,
}

#[rustfmt::skip]
struct IoLoop {
    poll                : Poll,
    waker               : Arc<Waker>,
    disk_pool           : Arc<WorkerPool<DiskRequest>>,
    router_pool         : Arc<WorkerPool<RouterJob>>,
    completion_tx       : Sender<Completion>,
    completion_rx       : Receiver<Completion>,
    udp                 : Vec<UdpPort>,
    udp_queued          : Vec<bool>,
    ready_udp           : VecDeque<usize>,
    listeners           : Vec<TcpListener>,
    listener_queued     : Vec<bool>,
    ready_listeners     : VecDeque<usize>,
    links               : HashMap<Token, TcpLink>,
    ready_reads         : VecDeque<Token>,
    core                : ServerCore,
    recv_buffer         : Vec<u8>,
    send_buffer         : Vec<u8>,
    tcp_buffer          : Vec<u8>,
    accept_paused_until : Option<Instant>,
    udp_paused_until    : Option<Instant>,
    is_primary          : bool,
    stop                : Arc<AtomicBool>,
}

impl IoLoop {
    fn new(
        poll: Poll,
        waker: Arc<Waker>,
        disk_pool: Arc<WorkerPool<DiskRequest>>,
        router_pool: Arc<WorkerPool<RouterJob>>,
        sockets: Sockets,
        core: ServerCore,
        stop: Arc<AtomicBool>,
        is_primary: bool,
    ) -> io::Result<Self> {
        let (completion_tx, completion_rx) = mpsc::channel();
        let mut udp = Vec::new();
        for (index, socket) in sockets.udp.into_iter().enumerate() {
            udp.push(UdpPort::new(
                socket,
                poll.registry(),
                Token(FIRST_UDP + index),
            )?);
        }
        let udp_count = udp.len();
        let mut listeners = Vec::new();
        for (index, mut listener) in sockets.tcp.into_iter().enumerate() {
            poll.registry().register(
                &mut listener,
                Token(FIRST_LISTENER + index),
                Interest::READABLE,
            )?;
            listeners.push(listener);
        }
        let listener_count = listeners.len();
        Ok(Self {
            poll,
            waker,
            disk_pool,
            router_pool,
            completion_tx,
            completion_rx,
            udp,
            udp_queued: vec![false; udp_count],
            ready_udp: VecDeque::new(),
            listeners,
            listener_queued: vec![false; listener_count],
            ready_listeners: VecDeque::new(),
            links: HashMap::new(),
            ready_reads: VecDeque::new(),
            core,
            recv_buffer: vec![0; UDP_RECV_BUFFER_SIZE],
            send_buffer: Vec::new(),
            tcp_buffer: vec![0; TCP_READ_BUFFER_SIZE],
            accept_paused_until: None,
            udp_paused_until: None,
            is_primary,
            stop,
        })
    }

    fn run(mut self) -> io::Result<()> {
        let mut events = Events::with_capacity(EVENT_CAPACITY);
        loop {
            let now = Instant::now();
            let timeout = self
                .find_next_deadline(now)
                .map(|at| at.saturating_duration_since(now));
            match self.poll.poll(&mut events, timeout) {
                Ok(()) => {}
                Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            }
            if self.stop.load(Ordering::Relaxed) {
                return Ok(());
            }
            self.run_turn(&events, Instant::now(), TCP_READ_BUDGET);
        }
    }

    fn run_turn(&mut self, events: &Events, now: Instant, read_budget: usize) {
        self.resume_paused(now);
        for event in events.iter() {
            let runs_read = event_runs_read(event);
            let runs_write = event_runs_write(event);
            match event.token() {
                WAKER => self.core.resume_memory_paused(now),
                Token(index) if index < FIRST_LISTENER => {
                    self.serve_udp(index - FIRST_UDP, runs_read, runs_write);
                }
                Token(index) if index < FIRST_STREAM => {
                    if runs_read && self.accept_paused_until.is_none() {
                        self.enqueue_listener(index - FIRST_LISTENER);
                    }
                }
                token => self.queue_link(token, runs_read, runs_write),
            }
        }
        self.drain_accepts(now);
        self.drain_udp_reads(now);
        self.drain_reads_with(now, read_budget);
        self.core.handle_timeout(now);
        self.drain_completions(now);
        if self.is_primary
            && let Some(now_secs) = SystemClock.unix_secs()
        {
            for line in self.core.shared().run_housekeeping(now, now_secs) {
                println!("{LOG_PREFIX} {line}");
            }
        }
        self.flush_links(now);
        self.flush_udp(now);
        // @INVARIANT Submit jobs after `flush_links` and `flush_udp` so `ReadChunk` requests queued inside
        // `poll_tcp_bytes` leave in the same turn without waiting for another socket event
        self.submit_jobs();
    }

    fn drain_completions(&mut self, now: Instant) {
        while let Ok(completion) = self.completion_rx.try_recv() {
            self.core.handle_completion(completion, now);
        }
    }

    fn submit_jobs(&mut self) {
        while let Some(job) = self.core.poll_job() {
            match job {
                Job::Disk(request) => self.disk_pool.submit(PoolJob {
                    job: request,
                    reply_tx: self.completion_tx.clone(),
                    waker: self.waker.clone(),
                }),
                Job::Router(job) => self.router_pool.submit(PoolJob {
                    job,
                    reply_tx: self.completion_tx.clone(),
                    waker: self.waker.clone(),
                }),
            }
        }
    }

    fn find_next_deadline(&self, now: Instant) -> Option<Instant> {
        let has_ready_listeners =
            !self.ready_listeners.is_empty() && self.accept_paused_until.is_none();
        let has_ready_udp = !self.ready_udp.is_empty() && self.udp_paused_until.is_none();
        if !self.ready_reads.is_empty()
            || has_ready_listeners
            || has_ready_udp
            || self.core.has_ready_tcp()
        {
            return Some(now);
        }
        let housekeeping = self.is_primary.then(|| {
            SystemClock
                .unix_secs()
                .and_then(|now_secs| self.core.shared().find_next_housekeeping_at(now, now_secs))
        });
        [
            self.core.poll_timeout(),
            self.accept_paused_until,
            self.udp_paused_until,
            housekeeping.flatten(),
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
        if runs_write {
            self.udp[port].flush_blocked();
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
            self.udp_queued[port] = false;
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
            udp,
            core,
            recv_buffer,
            ..
        } = self;
        udp[port].receive_bounded(
            recv_buffer,
            UDP_RECV_BATCH_BUDGET,
            |addr, dst_ip, ecn, datagram| {
                core.handle_datagram(now, addr, dst_ip, ecn, datagram);
            },
        )
    }

    fn flush_udp(&mut self, now: Instant) {
        while !self.udp.iter().any(UdpPort::has_blocked) {
            let max_datagrams = self
                .udp
                .iter()
                .map(UdpPort::max_datagrams)
                .min()
                .unwrap_or(1);
            let Some(transmit) = self
                .core
                .poll_transmit(now, max_datagrams, &mut self.send_buffer)
            else {
                break;
            };
            let port = pick_port(&self.udp, &transmit);
            let bytes = &self.send_buffer[..transmit.size];
            if !self.udp[port].send(transmit, bytes) {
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
            self.listener_queued[listener] = false;
            if self.accept_from(listener, now, TCP_ACCEPT_BUDGET, TcpListener::accept) {
                self.enqueue_listener(listener);
            }
        }
    }

    fn accept_from(
        &mut self,
        listener: usize,
        now: Instant,
        budget: usize,
        mut next_socket: impl FnMut(&TcpListener) -> io::Result<(TcpStream, SocketAddr)>,
    ) -> bool {
        let mut accepted_attempts = 0;
        while accepted_attempts < budget {
            let (mut socket, peer_addr) = match next_socket(&self.listeners[listener]) {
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
            let Some(id) = self.core.accept_tcp(peer_addr, now) else {
                continue;
            };
            let token = link_token(id);
            let registered = socket.set_nodelay(true).and_then(|()| {
                self.poll
                    .registry()
                    .register(&mut socket, token, Interest::READABLE)
            });
            if registered.is_err() {
                self.core.handle_tcp_eof(id, now);
                continue;
            }
            self.links.insert(
                token,
                TcpLink {
                    socket,
                    id,
                    is_write_armed: false,
                    is_read_queued: false,
                },
            );
        }
        true
    }

    fn queue_link(&mut self, token: Token, runs_read: bool, runs_write: bool) {
        if runs_write && let Some(link) = self.links.get(&token) {
            self.core.schedule_tcp_flush(link.id);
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

    /// Reads up to `budget` bytes from `token`, returning `true` when the budget stopped the loop before `WouldBlock`.
    fn read_link(&mut self, token: Token, now: Instant, budget: usize) -> bool {
        let Some(link) = self.links.get_mut(&token) else {
            return false;
        };
        let mut total_read = 0;
        while total_read < budget {
            let room = (budget - total_read).min(self.tcp_buffer.len());
            match link.socket.read(&mut self.tcp_buffer[..room]) {
                Ok(0) => break,
                Ok(len) => {
                    total_read += len;
                    if !self
                        .core
                        .handle_tcp_bytes(link.id, &self.tcp_buffer[..len], now)
                    {
                        return false;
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
        self.core.handle_tcp_eof(link.id, now);
        if let Some(mut link) = self.links.remove(&token) {
            let _ = self.poll.registry().deregister(&mut link.socket);
        }
        false
    }

    fn flush_one_link(&mut self, token: Token, now: Instant) {
        if let Some(mut link) = self.links.remove(&token)
            && flush_link(&mut self.core, self.poll.registry(), token, &mut link, now)
        {
            self.links.insert(token, link);
        }
    }

    fn flush_links(&mut self, now: Instant) {
        for _ in 0..self.core.ready_tcp_len() {
            let Some(id) = self.core.poll_ready_tcp() else {
                break;
            };
            self.flush_one_link(link_token(id), now);
        }
    }
}

fn start_disk_pool(
    static_dir: Arc<StaticDir>,
    count: usize,
) -> Result<Arc<WorkerPool<DiskRequest>>, String> {
    WorkerPool::start("disk", count, move |request: DiskRequest| {
        Some(request.execute(&static_dir))
    })
}

fn start_router_pool(count: usize) -> Result<Arc<WorkerPool<RouterJob>>, String> {
    WorkerPool::start("router", count, |job: RouterJob| {
        job.start().map(|job| job.run(Instant::now()))
    })
}

fn run_pool_worker<J>(
    queue: &(Mutex<PoolQueue<J>>, Condvar),
    run_job: &impl Fn(J) -> Option<Completion>,
) {
    let (lock, cvar) = queue;
    loop {
        let job = {
            let mut guard = lock.lock().expect("pool queue poisoned");
            while guard.jobs.is_empty() && !guard.stop {
                guard = cvar.wait(guard).expect("pool queue poisoned");
            }
            if guard.stop {
                return;
            }
            guard.jobs.pop_front()
        };
        if let Some(job) = job
            && let Some(completion) = run_job(job.job)
            && job.reply_tx.send(completion).is_ok()
        {
            let _ = job.waker.wake();
        }
    }
}

fn link_token(id: TcpId) -> Token {
    Token(
        FIRST_STREAM
            .checked_add(id.0)
            .expect("TCP connection id fits in mio Token"),
    )
}

fn flush_link(
    core: &mut ServerCore,
    registry: &Registry,
    token: Token,
    link: &mut TcpLink,
    now: Instant,
) -> bool {
    let state = core.poll_tcp_bytes(link.id, &mut link.socket, now);
    if state == TcpState::Closed {
        let _ = registry.deregister(&mut link.socket);
        return false;
    }
    rearm_writable(
        registry,
        &mut link.socket,
        token,
        &mut link.is_write_armed,
        state == TcpState::Blocked,
    );
    true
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
        Err(payload) => Err(format!(
            "I/O thread panicked: {}",
            read_panic_message(&*payload)
        )),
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

/// Selects the UDP socket matching `transmit.src_ip`, falling back to a wildcard or same-family socket.
fn pick_port(ports: &[UdpPort], transmit: &quinn_proto::Transmit) -> usize {
    let is_v6 = transmit.destination.is_ipv6();
    let find = |is_match: &dyn Fn(&UdpPort) -> bool| ports.iter().position(is_match);
    find(&|port| Some(port.local_addr().ip()) == transmit.src_ip)
        .or_else(|| {
            find(&|port| {
                port.local_addr().is_ipv6() == is_v6 && port.local_addr().ip().is_unspecified()
            })
        })
        .or_else(|| find(&|port| port.local_addr().is_ipv6() == is_v6))
        .unwrap_or(0)
}

fn bind_worker_sockets(
    binds: &[IpAddr],
    port: u16,
    worker_count: usize,
) -> io::Result<(Vec<Sockets>, u16)> {
    let reuse_port = worker_count > 1;
    let attempts = if port == 0 { BIND_ATTEMPTS } else { 1 };
    let mut last_error = None;
    for _ in 0..attempts {
        match bind_all_workers(binds, port, worker_count, reuse_port) {
            Ok(bound) => return Ok(bound),
            // Windows rejects binds in excluded port ranges with `PermissionDenied`, so ephemeral port 0 retries on both errors
            Err(error)
                if matches!(
                    error.kind(),
                    ErrorKind::AddrInUse | ErrorKind::PermissionDenied
                ) =>
            {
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
) -> io::Result<(Vec<Sockets>, u16)> {
    #[cfg(target_os = "linux")]
    if reuse_port && port != 0 {
        // Probe without SO_REUSEPORT before opening worker sockets so a second daemon under the same UID fails with AddrInUse
        for &ip in binds {
            probe_port_available(SocketAddr::new(ip, port))?;
        }
    }
    let mut workers = Vec::with_capacity(worker_count);
    let first = bind_all(binds, port, reuse_port)?;
    let resolved_port = first.port;
    workers.push(first);
    for _ in 1..worker_count {
        workers.push(bind_all(binds, resolved_port, reuse_port)?);
    }
    Ok((workers, resolved_port))
}

#[cfg(target_os = "linux")]
fn probe_port_available(address: SocketAddr) -> io::Result<()> {
    probe_tcp_available(address)?;
    probe_udp_available(address)
}

#[cfg(target_os = "linux")]
fn probe_tcp_available(address: SocketAddr) -> io::Result<()> {
    let probe = Socket::new(
        Domain::for_address(address),
        Type::STREAM,
        Some(Protocol::TCP),
    )?;
    if address.is_ipv6() {
        probe.set_only_v6(true)?;
    }
    probe.set_reuse_address(true)?;
    probe.bind(&address.into())
}

#[cfg(target_os = "linux")]
fn probe_udp_available(address: SocketAddr) -> io::Result<()> {
    let probe = Socket::new(
        Domain::for_address(address),
        Type::DGRAM,
        Some(Protocol::UDP),
    )?;
    if address.is_ipv6() {
        probe.set_only_v6(true)?;
    }
    probe.bind(&address.into())
}

fn bind_all(binds: &[IpAddr], initial_port: u16, reuse_port: bool) -> io::Result<Sockets> {
    // Binding TCP first on port 0 lets Windows skip Hyper-V excluded TCP port ranges without probing blocked UDP ports
    let mut tcp = Vec::new();
    let mut port = initial_port;
    for &ip in binds {
        let address = SocketAddr::new(ip, port);
        #[cfg(target_os = "linux")]
        if reuse_port && initial_port == 0 && port != 0 {
            probe_tcp_available(address)?;
        }
        let listener = bind_tcp(address, reuse_port)?;
        port = listener.local_addr()?.port();
        tcp.push(listener);
    }
    #[cfg(target_os = "linux")]
    if reuse_port && initial_port == 0 {
        // @SECURITY Probe the ephemeral UDP port without SO_REUSEPORT before worker 0 binds it so an existing same-UID
        // UDP listener on that port cannot split incoming QUIC datagrams with nakd
        for &ip in binds {
            probe_udp_available(SocketAddr::new(ip, port))?;
        }
    }
    let mut udp = Vec::new();
    for &ip in binds {
        udp.push(bind_udp(SocketAddr::new(ip, port), reuse_port)?);
    }
    Ok(Sockets { udp, tcp, port })
}

fn bind_udp(address: SocketAddr, reuse_port: bool) -> io::Result<UdpSocket> {
    #[cfg(not(target_os = "linux"))]
    let _ = reuse_port;
    let socket = Socket::new(
        Domain::for_address(address),
        Type::DGRAM,
        Some(Protocol::UDP),
    )?;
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
    let socket = Socket::new(
        Domain::for_address(address),
        Type::STREAM,
        Some(Protocol::TCP),
    )?;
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

#[cfg(test)]
fn bind_sockets(binds: &[IpAddr], port: u16) -> io::Result<Sockets> {
    let (mut workers, _) = bind_worker_sockets(binds, port, 1)?;
    Ok(workers.pop().expect("one worker socket set"))
}

#[cfg(test)]
mod tests;
