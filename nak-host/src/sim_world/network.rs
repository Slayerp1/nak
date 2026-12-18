use std::cell::Cell;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use quinn_proto::TimeSource;
use rustls::time_provider::TimeProvider;
use rustls_pki_types::UnixTime;

use crate::net::{
    Fetched, MemorySocket, NetClient, NetEvent, NetEventKind, NetLoop, PictureProbe, RemoteAddress, Transports,
};
use nak_transport::Transport;

pub(crate) use request::Answer;
pub(crate) use server::SimServer;

mod pictures;
mod request;
mod scenario;
mod server;
mod traces;

/// The Unix time every simulated network starts at, so its delegations and tickets read the same on every machine.
const BASE_UNIX_SECS: u64 = 1_795_737_600;
const SERVER_PORT: u16 = 4433;
const MAX_ROUNDS: usize = 10_000;
const QUIET_ROUNDS: usize = 2;
const WAIT_SALT: u64 = 0x5157_a17e_0b5e_55ed;
const SPLIT_MIX_GAMMA: u64 = 0x9e37_79b9_7f4a_7c15;
const SPLIT_MIX_FACTORS: [u64; 2] = [0xbf58_476d_1ce4_e5b9, 0x94d0_49bb_1331_11eb];
const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0100_0000_01b3;

thread_local! {
    /// The draws of the `Busy` waits of the loop of this test thread, seeded by the network it runs.
    static WAIT_DRAWS: Cell<SplitMix64> = const { Cell::new(SplitMix64::new(0)) };
}

/// A deterministic network of one origin, whose loop, server and clock move only when its test moves them. The loop runs
/// on the thread of the test and reaches the server through connections in memory.
#[rustfmt::skip]
pub(crate) struct SimNet {
    clock     : Arc<SimClock>,
    client    : NetClient,
    net_loop  : NetLoop,
    results   : Receiver<NetEvent>,
    delivered : Vec<NetEvent>,
    server    : SimServer,
    remote    : RemoteAddress,
    transport : Transport,
    trace     : Vec<String>,
}

impl SimNet {
    /// A network over `transport` whose `Busy` waits and QUIC endpoints draw from `seed`.
    pub(crate) fn new(seed: u64, transport: Transport) -> Self {
        let clock = Arc::new(SimClock::new(Instant::now()));
        WAIT_DRAWS.with(|draws| draws.set(SplitMix64::new(seed ^ WAIT_SALT)));
        let (sender, results) = mpsc::channel();
        let transports = Transports {
            quic: transport == Transport::Quic,
            tcp: false,
        };
        let (client, net_loop) = NetClient::with_simulated_loop(sender, clock.clone(), draw_seeded_wait, transports);
        let link = format!("nak://127.0.0.1:{SERVER_PORT}/");
        Self {
            server: SimServer::new(Arc::clone(&clock), seed),
            clock,
            client,
            net_loop,
            results,
            delivered: Vec::new(),
            remote: RemoteAddress::parse(&link).expect("an IP literal parses"),
            transport,
            trace: Vec::new(),
        }
    }

    /// The client of the network, whose commands reach the loop at its next turn.
    pub(crate) fn client(&self) -> &NetClient {
        &self.client
    }

    /// The address of the one origin the server answers for.
    pub(crate) fn remote(&self) -> &RemoteAddress {
        &self.remote
    }

    /// The time of the network.
    pub(crate) fn now(&self) -> Instant {
        self.clock.now()
    }

    /// The scripted server of the origin.
    pub(crate) fn server(&mut self) -> &mut SimServer {
        &mut self.server
    }

    /// Runs the loop and the server at the current time until neither of them moves.
    pub(crate) fn settle(&mut self) {
        let mut quiet = 0;
        for _ in 0..MAX_ROUNDS {
            if self.run_round() == 0 {
                quiet += 1;
                if quiet == QUIET_ROUNDS {
                    return;
                }
            } else {
                quiet = 0;
            }
        }
        panic!("the simulated network settles within {MAX_ROUNDS} rounds");
    }

    /// Moves the clock to `at` through every deadline on the way and settles at each.
    pub(crate) fn advance_to(&mut self, at: Instant) {
        self.settle();
        while let Some(next) = self.find_next_deadline().filter(|next| *next <= at) {
            self.clock.move_to(next);
            self.settle();
        }
        if at > self.clock.now() {
            self.clock.move_to(at);
            self.settle();
        }
    }

    /// Moves the clock `by` forward through every deadline on the way.
    pub(crate) fn advance(&mut self, by: Duration) {
        self.advance_to(self.clock.now() + by);
    }

    /// The next time after now when the loop or the server has work.
    pub(crate) fn find_next_deadline(&mut self) -> Option<Instant> {
        let now = self.clock.now();
        let of_loop = self.net_loop.find_simulated_deadline(now);
        assert!(
            of_loop.is_none_or(|at| at > now),
            "a deadline of the loop stays due after the network settled"
        );
        [of_loop, self.server.find_next_deadline()]
            .into_iter()
            .flatten()
            .filter(|at| *at > now)
            .min()
    }

    /// The events the loop delivered since the last take, in order.
    pub(crate) fn take_events(&mut self) -> Vec<NetEvent> {
        std::mem::take(&mut self.delivered)
    }

    /// Moves the wall clock to the end of the delegation of the server, while the time of the network stays.
    pub(crate) fn expire_delegation(&mut self) {
        self.clock.move_unix_secs_to(self.server.find_not_after());
    }

    /// The request bytes and read allowances the QUIC connections keep for streams outside every job.
    pub(crate) fn count_stray_stream_entries(&mut self) -> usize {
        self.net_loop.count_stray_stream_entries()
    }

    pub(crate) fn collect_pictures(&self) -> Vec<PictureProbe> {
        self.net_loop.collect_pictures()
    }

    /// The observable events so far, each with its time in microseconds since the start of the network.
    pub(crate) fn take_trace(&mut self) -> Vec<String> {
        self.record_server_events();
        std::mem::take(&mut self.trace)
    }

    /// One turn of the loop, then one step of the server, and the count of what moved.
    fn run_round(&mut self) -> usize {
        let now = self.clock.now();
        let mut moved = 0;
        if self.net_loop.needs_attempt(&self.remote) {
            self.dial(now);
            moved += 1;
        }
        self.net_loop.run_simulated_turn(now);
        moved += self.collect_results();
        let connections = self.net_loop.collect_quic_connections();
        moved += self.server.step(connections);
        self.record_server_events();
        moved
    }

    fn dial(&mut self, now: Instant) {
        self.server.renew_expired_delegation();
        match self.transport {
            Transport::Quic => {
                let config = self.net_loop.find_quic_config(&self.remote);
                let (handle, connection) = self.server.connect_quic(config);
                (self.net_loop).attach_quic_attempt(&self.remote, handle, connection, now);
            }
            Transport::Tcp => {
                let (near, far) = MemorySocket::pair();
                self.server.accept_tcp(far);
                self.net_loop.attach_tcp_attempt(&self.remote, near, now);
            }
        }
    }

    fn collect_results(&mut self) -> usize {
        let arrived: Vec<NetEvent> = self.results.try_iter().collect();
        for result in &arrived {
            let line = format_result(result);
            self.record(line);
        }
        let count = arrived.len();
        self.delivered.extend(arrived);
        count
    }

    fn record_server_events(&mut self) {
        for line in self.server.take_events() {
            self.record(line);
        }
    }

    fn record(&mut self, line: String) {
        let micros = self.clock.now().duration_since(self.clock.base).as_micros();
        self.trace.push(format!("{micros:>12} {line}"));
    }
}

/// A seeded generator of 64-bit draws (SplitMix64), the same on every machine.
#[derive(Copy, Clone, Debug)]
pub(crate) struct SplitMix64 {
    state: u64,
}

impl SplitMix64 {
    pub(crate) const fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    pub(crate) fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(SPLIT_MIX_GAMMA);
        let mut mixed = self.state;
        mixed = (mixed ^ (mixed >> 30)).wrapping_mul(SPLIT_MIX_FACTORS[0]);
        mixed = (mixed ^ (mixed >> 27)).wrapping_mul(SPLIT_MIX_FACTORS[1]);
        mixed ^ (mixed >> 31)
    }

    /// A draw in `0..bound`.
    pub(crate) fn below(&mut self, bound: u64) -> u64 {
        self.next_u64() % bound.max(1)
    }

    /// An index into a list of `len` items.
    pub(crate) fn pick(&mut self, len: usize) -> usize {
        self.below(len as u64) as usize
    }

    /// Whether a draw falls under `percent` out of 100.
    pub(crate) fn chance(&mut self, percent: u64) -> bool {
        self.below(100) < percent
    }
}

/// The clock of a simulated network, whose time and wall-clock time move only when its test moves them.
#[derive(Debug)]
struct SimClock {
    base: Instant,
    elapsed_nanos: AtomicU64,
    skipped_secs: AtomicU64,
}

impl SimClock {
    fn new(base: Instant) -> Self {
        Self {
            base,
            elapsed_nanos: AtomicU64::new(0),
            skipped_secs: AtomicU64::new(0),
        }
    }

    fn now(&self) -> Instant {
        self.base + self.read_elapsed()
    }

    fn unix_secs(&self) -> u64 {
        self.read_unix_time().as_secs()
    }

    fn move_to(&self, at: Instant) {
        assert!(at >= self.now(), "the clock of a simulated network moves forward");
        let elapsed = at.duration_since(self.base).as_nanos() as u64;
        self.elapsed_nanos.store(elapsed, Ordering::Relaxed);
    }

    fn move_unix_secs_to(&self, secs: u64) {
        let skip = secs.saturating_sub(self.unix_secs());
        self.skipped_secs.fetch_add(skip, Ordering::Relaxed);
    }

    fn read_elapsed(&self) -> Duration {
        Duration::from_nanos(self.elapsed_nanos.load(Ordering::Relaxed))
    }

    fn read_unix_time(&self) -> Duration {
        let skipped = self.skipped_secs.load(Ordering::Relaxed);
        Duration::from_secs(BASE_UNIX_SECS + skipped) + self.read_elapsed()
    }
}

impl TimeProvider for SimClock {
    fn current_time(&self) -> Option<UnixTime> {
        Some(UnixTime::since_unix_epoch(self.read_unix_time()))
    }
}

impl TimeSource for SimClock {
    fn now(&self) -> SystemTime {
        UNIX_EPOCH + self.read_unix_time()
    }
}

fn draw_seeded_wait(cap: Duration) -> Duration {
    let random = WAIT_DRAWS.with(|draws| {
        let mut generator = draws.get();
        let random = generator.next_u64();
        draws.set(generator);
        random
    });
    let cap_nanos = cap.as_nanos() as u64;
    Duration::from_nanos(random % (cap_nanos + 1))
}

fn format_result(result: &NetEvent) -> String {
    let ticket = result.ticket;
    match &result.kind {
        NetEventKind::Load(Ok(Fetched::App(app))) => {
            format!("load {ticket} ok {}", hash_bytes(&app.body))
        }
        NetEventKind::Load(Ok(Fetched::Catalog(catalog))) => {
            format!("load {ticket} catalog {}", catalog.apps.len())
        }
        NetEventKind::Load(Err(error)) => format!("load {ticket} failed {error}"),
        NetEventKind::Symbols(table) => {
            let table = table.as_deref().map(hash_bytes);
            format!("symbols {ticket} {table:?}")
        }
        NetEventKind::PicturePrefix(prefix) => {
            format!("prefix {ticket} {}", hash_bytes(prefix))
        }
        NetEventKind::FilesChanged { instance, paths } => format!("files {instance} {paths:?}"),
        NetEventKind::Call(call) => format!(
            "call {ticket} outcome {} code {} flags {:#x} hint {} body {}",
            call.outcome,
            call.code,
            call.flags,
            call.body_len_hint,
            hash_bytes(&call.body)
        ),
    }
}

/// The length and an FNV-1a hash of `bytes`, which name a body in a trace.
fn hash_bytes(bytes: &[u8]) -> String {
    let hash = (bytes.iter()).fold(FNV_OFFSET, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(FNV_PRIME)
    });
    format!("{}:{hash:016x}", bytes.len())
}
