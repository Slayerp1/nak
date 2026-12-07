use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, BTreeSet};
use std::hash::Hasher;
use std::panic::{self, AssertUnwindSafe};
use std::sync::Mutex;

use quinn_proto::WriteError;

use nak_abi::wire::{MAX_SQE_SEND_BYTES_PER_FRAME, NAK1_WIRE_VERSION, WIRE_OP_OPEN_APP, WIRE_OP_STREAM};

use super::memory::count_parked_bodies;
use super::upstreams::{Client, Key, Link, PREFIXED, Seen, UPSTREAM};
use super::*;
use crate::limits::{OpenFileGuard, RouterJobSlot};
use crate::router::{AppError, Reply as RouteReply};
use crate::startup::BackendOptions;
use crate::stream::StreamWriter;
use crate::test_support::{LoopSocket, build_test_backend, flush_ready_links};

const STOP_CODE: u32 = 77;
const RESET_CODE: u32 = 55;
const KIB64: usize = 64 * 1024;
const MIB1: usize = 1 << 20;
const MIB16: usize = MAX_SQE_SEND_BYTES_PER_FRAME as usize;
const PUSH_BYTES: usize = 300 * 1024;
const PARKED_BODY_BYTES: usize = 1024;
const BIG_PART_BYTES: usize = 200_000;
const HEAD_PREFIX_BYTES: usize = 12;
const ACT_LABEL_BYTES: usize = 40;
const MAX_READ_ROUNDS: usize = 2048;
const MAX_READ_STALLS: usize = 8;
const READ_STALL_STEP: Duration = Duration::from_millis(30);
const QUIC_PING_EVERY_SECS: u64 = 20;
const MAX_FEED_ROUNDS: usize = 64;
const MAX_TCP_WRITE_ROUNDS: usize = 4096;
const MAX_QUIC_BLOCKED_ROUNDS: usize = 4;
const MAX_CLOSE_TIMERS: usize = 64;
const MAX_TIMER_STEPS: usize = 64;
/// The bytes one direction of a socket between the gateway and the backend holds, as the kernel buffers of loopback do.
const PIPE_BYTES: usize = 64 * 1024;
const MAX_BRIDGE_ROUNDS: usize = 4096;
const ROUTER_PATHS: [&[u8]; 5] = [b"/q", b"/err", b"/missing", b"/a", b"/s"];

type Writers = Arc<Mutex<Vec<StreamWriter>>>;
type ActRow = (&'static str, &'static [Act], &'static [Field]);

#[test]
fn every_scenario_plays_the_same_on_quic_and_tcp_and_through_a_gateway_apart_from_the_expected_differences() {
    let scenarios = build_scenarios();
    let threads = thread::available_parallelism().map_or(1, usize::from);
    let failures: Vec<String> = thread::scope(|scope| {
        let workers: Vec<_> = scenarios
            .chunks(scenarios.len().div_ceil(threads))
            .map(|chunk| scope.spawn(|| chunk.iter().filter_map(judge_scenario).collect::<Vec<_>>()))
            .collect();
        workers.into_iter().flat_map(|worker| worker.join().unwrap()).collect()
    });
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Leg {
    Quic,
    Tcp,
    /// A TCP client of a `nakd` that sends the request through `--upstream` to the same `Router` served as a backend.
    Gateway,
}

#[derive(Copy, Clone, Debug)]
enum Rule {
    /// The client window of a QUIC stream holds `MAX_STREAM_CHUNK_BYTES` bytes with the 12 bytes of the response head,
    /// and the TCP credit holds `MUX_FILE_INITIAL_CREDIT` bytes after the head, which travels in `HEADERS`.
    ResponseWindow,
    /// TCP carries no early data, so the early flag on a TCP request breaks the framing and closes the connection.
    EarlyFlagOverTcp,
    /// The gateway ends a request whose backend sends no byte for `UPSTREAM_TIMEOUT` with `Timeout`, where an embedded
    /// `Router` keeps the request at its gate until the gate opens.
    UpstreamTimeout,
    /// A route that the `Router` does not match reads the folder of an embedded server behind the gate of files. The
    /// backend has no folder and answers `NotFound` at once.
    BackendWithoutFolder,
    /// The gateway relays a reply in the pieces of its reads of the upstream socket, so a slow reader counts other
    /// bytes on the way.
    RelayPieces,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Field {
    Received,
    Closed,
    Counters,
    Timeline,
}

enum Expected {
    Same,
    Differs(Rule, BTreeSet<Field>),
}

#[derive(Copy, Clone, Debug)]
enum Act {
    SendAll,
    SendHead,
    SendFirstHalf,
    SendSecondHalf,
    SendBody,
    Fin,
    Stop,
    ResetRequest,
    Leave,
    Read,
    Pump,
    Advance(u64),
    AdvanceQuiet(u64),
    /// Moves the clock this many milliseconds through every timer, without a read or a ping.
    Wait(u64),
    HoldJobs,
    RunJobs,
    Dial,
    FindDial,
    WriteUp,
    FeedUp(UpstreamBytes),
    EofUp,
    FailUp,
    Push(&'static [u8]),
    PushFill(u8),
    DropWriters,
    CloseMemoryGate,
    FillIpShare(usize),
    OpenMemoryGate,
    ParkTwoBodies,
    ParkBeside,
    HoldFiles,
    HoldJobSlots,
    HoldSockets,
    HoldStreamShare,
    ReleaseHeld,
    Quiet(bool),
}

impl Act {
    fn reads_the_front(&self) -> bool {
        matches!(self, Self::ParkTwoBodies | Self::ParkBeside)
    }
}

#[derive(Copy, Clone, Debug)]
enum UpstreamBytes {
    Small,
    Early,
    HelloHead,
    HelloFirstFive,
    HelloAndByte,
    Big,
    BigPart,
    StreamHead,
    StreamOpen,
}

impl UpstreamBytes {
    fn build(self) -> Vec<u8> {
        let reply = |body: &[u8]| build_reply(OUTCOME_OK, CONTENT_BYTES, 0, body);
        let big = || reply(&(0..MIB1).map(|index| (index % 249) as u8).collect::<Vec<u8>>());
        let mut stream_head = reply(b"");
        stream_head[offset_of!(ResponseHeader, body_len_hint)..RESPONSE_BYTES].copy_from_slice(&u32::MAX.to_le_bytes());
        match self {
            Self::Small => reply(b"ok"),
            Self::Early => reply(b"early"),
            Self::HelloHead => reply(b"hello")[..RESPONSE_BYTES + 2].to_vec(),
            Self::HelloFirstFive => reply(b"hello")[..5].to_vec(),
            Self::HelloAndByte => [reply(b"hello"), b"!".to_vec()].concat(),
            Self::Big => big(),
            Self::BigPart => big()[..BIG_PART_BYTES].to_vec(),
            Self::StreamHead => stream_head,
            Self::StreamOpen => [stream_head, b"abc".to_vec()].concat(),
        }
    }
}

#[rustfmt::skip]
struct Scenario {
    name        : String,
    request     : Vec<u8>,
    head_len    : usize,
    acts        : Vec<Act>,
    expected    : Expected,
    limits      : ServerLimits,
    has_gateway : bool,
    through     : Expected,
}

impl Scenario {
    fn new(name: impl Into<String>, request: Vec<u8>, acts: &[Act]) -> Self {
        let is_open_app = request.first() == Some(&NAK1_WIRE_VERSION) && request.get(1) == Some(&WIRE_OP_OPEN_APP);
        let head_len = if is_open_app {
            request.len()
        } else {
            calculate_head_len(&request)
        };
        Self {
            name: name.into(),
            head_len,
            acts: acts.to_vec(),
            expected: Expected::Same,
            limits: ServerLimits::default(),
            has_gateway: is_router_request(&request) && !acts.iter().any(Act::reads_the_front),
            through: Expected::Same,
            request,
        }
    }

    fn with_limits(mut self, limits: ServerLimits) -> Self {
        self.limits = limits;
        self
    }

    fn differs_through_gateway(&mut self, rule: Rule, fields: &[Field]) {
        self.through = Expected::Differs(rule, fields.iter().copied().collect());
    }

    fn differs(mut self, rule: Rule, fields: &[Field]) -> Self {
        if !fields.is_empty() {
            self.expected = Expected::Differs(rule, fields.iter().copied().collect());
        }
        self
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Sum {
    None,
    Open(Digest),
    Done(Digest),
    Reset { len: usize, code: u32 },
    Stopped,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Digest {
    len: usize,
    hash: u64,
    head: Vec<u8>,
}

impl Digest {
    fn of(bytes: &[u8]) -> Self {
        let mut hasher = DefaultHasher::new();
        hasher.write(bytes);
        Self {
            len: bytes.len(),
            hash: hasher.finish(),
            head: bytes[..bytes.len().min(HEAD_PREFIX_BYTES)].to_vec(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Moment {
    second: u64,
    received: Sum,
    closed: bool,
}

#[rustfmt::skip]
#[derive(Debug, PartialEq, Eq)]
struct Step {
    act      : String,
    received : Sum,
    closed   : bool,
    counters : CounterSnapshot,
    timeline : Vec<Moment>,
}

#[derive(Default)]
struct Held {
    files: Vec<OpenFileGuard>,
    jobs: Vec<RouterJobSlot>,
    sockets: Vec<UpstreamSlot>,
    filler: Option<PeerGuard>,
}

#[rustfmt::skip]
struct Run {
    harness  : Harness,
    client   : Client,
    writers  : Writers,
    key      : Option<Key>,
    upstream : Option<UpstreamId>,
    held     : Held,
    has_left : bool,
    is_quiet : bool,
    unsent   : Option<(Vec<u8>, bool)>,
}

impl Run {
    fn new(leg: Leg, limits: ServerLimits) -> Self {
        let writers = Writers::default();
        let mut harness = if leg == Leg::Gateway {
            let mut harness = Harness::with_backends(limits, Router::new(), &[UPSTREAM]);
            harness.bridge = Some(Box::new(GatewayBridge::new(limits, build_router(&writers))));
            harness
        } else {
            Harness::with_backends(limits, build_router(&writers), &[PREFIXED])
        };
        let transport = if leg == Leg::Quic {
            Transport::Quic
        } else {
            Transport::Tcp
        };
        for (name, len) in [
            ("f0.bin", 0),
            ("f1.bin", 1),
            ("f64k.bin", KIB64),
            ("f64k1.bin", KIB64 + 1),
            ("f1m.bin", MIB1),
        ] {
            let bytes: Vec<u8> = (0..len).map(|index| (index % 251) as u8).collect();
            harness.dir.write(name, &bytes);
        }
        let client = Client::connect(&mut harness, transport);
        Self {
            harness,
            client,
            writers,
            key: None,
            upstream: None,
            held: Held::default(),
            has_left: false,
            is_quiet: false,
            unsent: None,
        }
    }

    fn apply(&mut self, scenario: &Scenario, act: Act) -> Vec<Moment> {
        let (head, body) = scenario.request.split_at(scenario.head_len);
        let now = self.harness.now;
        match act {
            Act::SendAll => {
                self.open(head, body.is_empty());
                if !body.is_empty() {
                    self.send(body, true);
                }
            }
            Act::SendHead => self.open(head, false),
            Act::SendFirstHalf => self.send(&body[..body.len() / 2], false),
            Act::SendSecondHalf => self.send(&body[body.len() / 2..], false),
            Act::SendBody => self.send(body, false),
            Act::Fin => self.send(&[], true),
            Act::Stop => {
                let key = self.key.unwrap();
                self.client.stop(&mut self.harness, key, STOP_CODE);
            }
            Act::ResetRequest => match (&mut self.client.link, self.key.unwrap()) {
                (Link::Quic(client), Key::Quic(stream)) => {
                    let _ = client
                        .connection
                        .send_stream(stream)
                        .reset(VarInt::from_u32(RESET_CODE));
                    self.harness.pump_quic(client);
                }
                (Link::Tcp(client, events), Key::Tcp(stream)) => {
                    client.link.mux_mut().reset_send(stream, RESET_CODE);
                    events.extend(self.harness.pump_tcp(client));
                }
                _ => unreachable!("a key of the other transport"),
            },
            Act::Leave => self.leave(),
            Act::Read => self.read_all(),
            Act::Pump => self.pump(),
            Act::Advance(secs) => return self.advance(secs, true),
            Act::AdvanceQuiet(secs) => return self.advance(secs, false),
            Act::Wait(millis) => self.tick(Duration::from_millis(millis)),
            Act::HoldJobs => self.harness.hold_jobs = true,
            Act::RunJobs => {
                self.harness.hold_jobs = false;
                self.pump();
            }
            Act::Dial => {
                self.upstream = Some(self.harness.dial_upstream());
                self.pump();
            }
            Act::FindDial => self.upstream = Some(self.harness.find_dial()),
            Act::WriteUp => {
                let id = self.upstream.unwrap();
                let _ = self.harness.core.poll_upstream_bytes(id, &mut Vec::new(), now);
                self.pump();
            }
            Act::FeedUp(reply) => self.feed_upstream(&reply.build()),
            Act::EofUp => {
                self.harness.core.handle_upstream_eof(self.upstream.unwrap(), now);
                self.pump();
            }
            Act::FailUp => {
                let error = io::Error::from(ErrorKind::ConnectionReset);
                self.harness
                    .core
                    .handle_upstream_failed(self.upstream.unwrap(), &error, now);
                self.pump();
            }
            Act::Push(bytes) => self.push(bytes),
            Act::PushFill(byte) => self.push(&[byte; PUSH_BYTES]),
            Act::DropWriters => {
                self.writers.lock().unwrap().clear();
                self.pump();
            }
            Act::CloseMemoryGate => {
                let cap = self.find_router_shared().rules().cap;
                self.hold_memory(ipv4_client(200, 1), cap);
            }
            Act::FillIpShare(short) => {
                let ip_cap = self.find_router_shared().rules().ip_cap;
                self.hold_memory(CLIENT, ip_cap - short);
            }
            Act::OpenMemoryGate => {
                if let Some(mut filler) = self.held.filler.take() {
                    filler.sync_memory(0, 0);
                }
                self.resume_memory_paused(now);
                self.pump();
            }
            Act::ParkTwoBodies => {
                let upload = build_body_request(WIRE_OP_ACTION, b"", b"/a", PARKED_BODY_BYTES);
                for _ in 0..2 {
                    self.send_beside(&upload);
                }
                assert_eq!(count_parked_bodies(&self.harness), 2);
            }
            Act::ParkBeside => {
                self.send_beside(&build_query(b"", b"/f1.bin"));
                assert_eq!(self.harness.core.shared().line_count(Gate::Open), 1);
            }
            Act::HoldFiles => {
                let shared = self.find_router_shared();
                self.held
                    .files
                    .extend(std::iter::from_fn(|| shared.try_acquire_file(None).ok()));
            }
            Act::HoldJobSlots => {
                let shared = self.find_router_shared();
                self.held.jobs.extend(std::iter::from_fn(|| {
                    shared.try_acquire_router_job(None, STATIC_CHUNK_BYTES).ok()
                }));
            }
            Act::HoldSockets => self.hold_sockets(false),
            Act::HoldStreamShare => self.hold_sockets(true),
            Act::ReleaseHeld => {
                self.held.files.clear();
                self.held.jobs.clear();
                self.held.sockets.clear();
                self.resume_memory_paused(now);
                self.pump();
            }
            Act::Quiet(is_quiet) => self.is_quiet = is_quiet,
        }
        Vec::new()
    }

    fn open(&mut self, head: &[u8], fin: bool) {
        match &mut self.client.link {
            Link::Quic(client) => {
                let stream = client.connection.streams().open(Dir::Bi).unwrap();
                self.key = Some(Key::Quic(stream));
                self.unsent = write_quic(&mut self.harness, client, stream, head, fin);
            }
            Link::Tcp(client, events) => {
                let stream = client
                    .link
                    .mux_mut()
                    .open_stream(head.to_vec(), MUX_FILE_INITIAL_CREDIT, fin)
                    .unwrap();
                self.key = Some(Key::Tcp(stream));
                events.extend(self.harness.pump_tcp(client));
            }
        }
    }

    fn send(&mut self, bytes: &[u8], fin: bool) {
        match (&mut self.client.link, self.key.unwrap()) {
            (Link::Quic(client), Key::Quic(stream)) => {
                let bytes = match self.unsent.take() {
                    Some((unsent, _)) => [unsent.as_slice(), bytes].concat(),
                    None => bytes.to_vec(),
                };
                self.unsent = write_quic(&mut self.harness, client, stream, &bytes, fin);
            }
            (Link::Tcp(client, events), Key::Tcp(stream)) => {
                client
                    .link
                    .mux_mut()
                    .send_data(stream, Bytes::copy_from_slice(bytes), fin);
                for _ in 0..MAX_TCP_WRITE_ROUNDS {
                    let arrived = self.harness.pump_tcp(client);
                    let has_moved = !arrived.is_empty();
                    for event in arrived {
                        if let MuxEvent::Data { stream_id, payload } = &event {
                            client.link.mux_mut().handle_bytes_consumed(
                                *stream_id,
                                payload.len() as u32,
                                MUX_FILE_INITIAL_CREDIT,
                                false,
                                self.harness.now,
                            );
                        }
                        events.push(event);
                    }
                    if !has_moved || client.is_closed || !client.link.mux().has_pending_write() {
                        break;
                    }
                }
            }
            _ => unreachable!("a key of the other transport"),
        }
    }

    /// Sends `request` whole on a stream beside the stream of the scenario.
    fn send_beside(&mut self, request: &[u8]) {
        match &mut self.client.link {
            Link::Quic(client) => {
                let stream = client.connection.streams().open(Dir::Bi).unwrap();
                let unsent = write_quic(&mut self.harness, client, stream, request, true);
                assert!(unsent.is_none());
            }
            Link::Tcp(client, events) => {
                let head_len = calculate_head_len(request);
                let mux = client.link.mux_mut();
                let stream = mux
                    .open_stream(request[..head_len].to_vec(), MUX_FILE_INITIAL_CREDIT, false)
                    .unwrap();
                mux.send_data(stream, Bytes::copy_from_slice(&request[head_len..]), true);
                events.extend(self.harness.pump_tcp(client));
            }
        }
    }

    fn leave(&mut self) {
        self.has_left = true;
        match &mut self.client.link {
            Link::Quic(client) => {
                client
                    .connection
                    .close(self.harness.now, VarInt::from_u32(0), Bytes::new());
                self.harness.pump_quic(client);
            }
            Link::Tcp(client, _) => {
                client.is_closed = true;
                self.harness.core.handle_link_eof(client.id, self.harness.now);
            }
        }
    }

    fn feed_upstream(&mut self, bytes: &[u8]) {
        let id = self.upstream.unwrap();
        let mut fed = 0;
        for _ in 0..MAX_FEED_ROUNDS {
            fed += self.harness.feed_upstream(id, &bytes[fed..]);
            self.pump();
            if fed == bytes.len() {
                return;
            }
            self.read_once();
        }
    }

    fn push(&mut self, bytes: &[u8]) {
        for writer in self.writers.lock().unwrap().iter() {
            let _ = writer.try_send_chunk(Bytes::copy_from_slice(bytes));
        }
        self.pump();
    }

    fn hold_memory(&mut self, addr: SocketAddr, bytes: usize) {
        let shared = self.find_router_shared();
        let mut filler = shared.admit_tcp(IpKey::from_ip(addr.ip()), self.harness.now).unwrap();
        filler.sync_memory(bytes, 0);
        self.held.filler = Some(filler);
    }

    fn hold_sockets(&mut self, is_stream: bool) {
        let shared = self.harness.core.shared().clone();
        while let Ok(Some(slot)) = shared.try_acquire_upstream_socket(None, is_stream) {
            self.held.sockets.push(slot);
        }
    }

    fn send_unsent(&mut self) {
        if let (Some((unsent, fin)), Some(Key::Quic(stream)), Link::Quic(client)) =
            (self.unsent.take(), self.key, &mut self.client.link)
            && !self.has_left
        {
            self.unsent = write_quic(&mut self.harness, client, stream, &unsent, fin);
        }
    }

    fn pump(&mut self) {
        self.send_unsent();
        match &mut self.client.link {
            Link::Quic(client) => self.harness.pump_quic(client),
            Link::Tcp(client, events) => events.extend(self.harness.pump_tcp(client)),
        }
    }

    fn read_once(&mut self) {
        self.send_unsent();
        if let Some(key) = self.key
            && !self.has_left
        {
            self.client.read(&mut self.harness, key);
        }
    }

    fn read_all(&mut self) {
        let Some(key) = self.key else {
            self.pump();
            return;
        };
        if self.has_left {
            return;
        }
        let mut last_len = None;
        let mut stalls = 0;
        for _ in 0..MAX_READ_ROUNDS {
            self.send_unsent();
            let Seen::Open(bytes) = self.client.read(&mut self.harness, key) else {
                self.pump();
                return;
            };
            if last_len != Some(bytes.len()) {
                last_len = Some(bytes.len());
                continue;
            }
            self.pump();
            if stalls == MAX_READ_STALLS {
                return;
            }
            stalls += 1;
            self.tick(READ_STALL_STEP);
        }
    }

    fn tick(&mut self, step: Duration) {
        self.move_clock(self.harness.now + step, false);
    }

    fn advance(&mut self, secs: u64, keeps_alive: bool) -> Vec<Moment> {
        let mut timeline = Vec::new();
        let mut last = (self.summarize(), self.is_closed());
        if let Link::Tcp(client, _) = &mut self.client.link {
            client.link.mux_mut().set_keep_alive(keeps_alive, self.harness.now);
        }
        for second in 1..=secs {
            self.send_unsent();
            let pings = keeps_alive && second % QUIC_PING_EVERY_SECS == 0;
            self.move_clock(self.harness.now + Duration::from_secs(1), pings);
            if !self.is_quiet {
                self.read_once();
            }
            let current = (self.summarize(), self.is_closed());
            if current != last {
                timeline.push(Moment {
                    second,
                    received: current.0.clone(),
                    closed: current.1,
                });
                last = current;
            }
        }
        timeline
    }

    /// Moves the clock to `target` through every deadline of the client and of the core before it, as a client on a
    /// real clock runs its timers, and pings over QUIC at `target` when `pings` holds.
    fn move_clock(&mut self, target: Instant, pings: bool) {
        for _ in 0..MAX_TIMER_STEPS {
            let Some(at) = self
                .find_next_deadline()
                .filter(|&at| at > self.harness.now && at < target)
            else {
                break;
            };
            self.run_timers(at);
        }
        if let Link::Quic(client) = &mut self.client.link
            && pings
            && !self.has_left
        {
            client.connection.ping();
        }
        self.run_timers(target);
    }

    fn find_next_deadline(&mut self) -> Option<Instant> {
        let client = match &mut self.client.link {
            Link::Quic(client) => client.connection.poll_timeout(),
            Link::Tcp(client, _) if !client.is_closed => client.link.mux().poll_timeout(),
            Link::Tcp(..) => None,
        };
        let backend = self
            .harness
            .bridge
            .as_ref()
            .and_then(|bridge| bridge.backend.poll_timeout());
        client
            .into_iter()
            .chain(self.harness.core.poll_timeout())
            .chain(backend)
            .min()
    }

    fn run_timers(&mut self, now: Instant) {
        self.harness.now = now;
        match &mut self.client.link {
            Link::Quic(client) => {
                client.connection.handle_timeout(now);
                self.harness.core.handle_timeout(now);
                self.harness.pump_quic(client);
            }
            Link::Tcp(client, events) => {
                if !self.has_left && !client.is_closed && client.link.mux_mut().handle_timeout(now).is_err() {
                    client.is_closed = true;
                }
                self.harness.core.handle_timeout(now);
                if let Some(bridge) = &mut self.harness.bridge {
                    bridge.backend.handle_timeout(now);
                }
                if !self.has_left && !client.is_closed {
                    events.extend(self.harness.pump_tcp(client));
                } else {
                    self.harness.drain_jobs();
                }
            }
        }
    }

    fn find_router_shared(&self) -> Arc<SharedLimits> {
        match &self.harness.bridge {
            Some(bridge) => bridge.backend.shared().clone(),
            None => self.harness.core.shared().clone(),
        }
    }

    fn resume_memory_paused(&mut self, now: Instant) {
        if let Some(bridge) = &mut self.harness.bridge {
            bridge.backend.resume_memory_paused(now);
        }
        self.harness.core.resume_memory_paused(now);
    }

    fn finish(&mut self) {
        self.writers.lock().unwrap().clear();
        self.held = Held::default();
        self.harness.hold_jobs = false;
        self.resume_memory_paused(self.harness.now);
        if !self.has_left {
            self.leave();
        }
        for _ in 0..MAX_CLOSE_TIMERS {
            if self.harness.core.quic.is_empty() {
                break;
            }
            let Some(at) = self.harness.core.poll_timeout() else {
                break;
            };
            self.harness.now = self.harness.now.max(at);
            self.harness.core.handle_timeout(self.harness.now);
        }
        self.harness.drain_jobs();
        if let Some(bridge) = &mut self.harness.bridge {
            bridge.close_idle(self.harness.now);
            assert!(bridge.backend.links.is_empty(), "the backend keeps a socket at the end");
            assert_eq!(
                bridge.configs.shared.collect_counters(),
                CounterSnapshot::default(),
                "the backend keeps counters at the end"
            );
        }
    }

    fn summarize(&self) -> Sum {
        let Some(key) = self.key else {
            return Sum::None;
        };
        if self.client.stops.contains_key(&key) {
            return Sum::Stopped;
        }
        match self.client.seen.get(&key) {
            None => Sum::Open(Digest::of(&[])),
            Some(Seen::Open(bytes)) => Sum::Open(Digest::of(bytes)),
            Some(Seen::Done(bytes)) => Sum::Done(Digest::of(bytes)),
            Some(Seen::Reset(bytes, code)) => Sum::Reset {
                len: bytes.len(),
                code: *code,
            },
        }
    }

    fn is_closed(&self) -> bool {
        match &self.client.link {
            Link::Quic(client) => client.connection.is_closed(),
            Link::Tcp(client, _) => client.is_closed,
        }
    }

    /// The step after `act`, or the end when `act` is `None`. The bytes count only after an act that reads, so the end
    /// holds the close and the counters.
    fn observe(&self, act: Option<Act>, timeline: Vec<Moment>) -> Step {
        let reads =
            act.is_some_and(|act| matches!(act, Act::Read | Act::Advance(_) | Act::AdvanceQuiet(_))) && !self.has_left;
        Step {
            act: act.map_or("End".to_owned(), |act| {
                format!("{act:?}").chars().take(ACT_LABEL_BYTES).collect()
            }),
            received: if reads { self.summarize() } else { Sum::None },
            closed: self.is_closed(),
            counters: self
                .harness
                .configs
                .shared
                .collect_counters()
                .without_connections_and_memory(),
            timeline,
        }
    }
}

fn judge_scenario(scenario: &Scenario) -> Option<String> {
    let quic = play(scenario, Leg::Quic);
    let tcp = play(scenario, Leg::Tcp);
    let mut failures: Vec<String> = judge(scenario, &quic, &tcp).into_iter().collect();
    if scenario.has_gateway {
        failures.extend(judge_gateway(scenario, &tcp, &play(scenario, Leg::Gateway)));
    }
    (!failures.is_empty()).then(|| format!("== {}\n{}", scenario.name, failures.join("\n")))
}

fn play(scenario: &Scenario, leg: Leg) -> Result<Vec<Step>, String> {
    panic::catch_unwind(AssertUnwindSafe(|| {
        let mut run = Run::new(leg, scenario.limits);
        let mut steps = Vec::new();
        for &act in &scenario.acts {
            let timeline = run.apply(scenario, act);
            steps.push(run.observe(Some(act), timeline));
        }
        run.finish();
        steps.push(run.observe(None, Vec::new()));
        steps
    }))
    .map_err(|error| {
        error
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| error.downcast_ref::<&str>().map(|text| (*text).to_owned()))
            .unwrap_or_default()
    })
}

fn judge(scenario: &Scenario, quic: &Result<Vec<Step>, String>, tcp: &Result<Vec<Step>, String>) -> Option<String> {
    let (quic, tcp) = match (quic, tcp) {
        (Ok(quic), Ok(tcp)) => (quic, tcp),
        (quic, tcp) => {
            return Some(format!(
                "a panic, QUIC {:?} TCP {:?}",
                quic.as_ref().err(),
                tcp.as_ref().err()
            ));
        }
    };
    let mut differing = BTreeSet::new();
    let mut lines = Vec::new();
    for (index, (q, t)) in quic.iter().zip(tcp).enumerate() {
        let fields = [
            (Field::Received, q.received != t.received),
            (Field::Closed, q.closed != t.closed),
            (Field::Counters, q.counters != t.counters),
            (Field::Timeline, q.timeline != t.timeline),
        ];
        for (field, is_different) in fields {
            if is_different {
                differing.insert(field);
                lines.push(format!(
                    "  step {index} {} {field:?}\n    QUIC {q:?}\n    TCP  {t:?}",
                    q.act
                ));
            }
        }
    }
    let (rule, expected) = match &scenario.expected {
        Expected::Same => (None, BTreeSet::new()),
        Expected::Differs(rule, fields) => (Some(*rule), fields.clone()),
    };
    (differing != expected).then(|| {
        format!(
            "differs in {differing:?} where {rule:?} expects {expected:?}\n{}",
            lines.join("\n")
        )
    })
}

/// Compares the gateway leg with the TCP leg, whose client it shares. The counters of the two servers of the gateway
/// leg read differently while a request runs, so they count at the end only, where `Run::finish` also checks that the
/// backend holds zero counters.
fn judge_gateway(
    scenario: &Scenario,
    tcp: &Result<Vec<Step>, String>,
    gateway: &Result<Vec<Step>, String>,
) -> Option<String> {
    let (tcp, gateway) = match (tcp, gateway) {
        (Ok(tcp), Ok(gateway)) => (tcp, gateway),
        (tcp, gateway) => {
            return Some(format!(
                "a panic, TCP {:?} gateway {:?}",
                tcp.as_ref().err(),
                gateway.as_ref().err()
            ));
        }
    };
    let last = tcp.len() - 1;
    let mut differing = BTreeSet::new();
    let mut lines = Vec::new();
    for (index, (t, g)) in tcp.iter().zip(gateway).enumerate() {
        let fields = [
            (Field::Received, t.received != g.received),
            (Field::Closed, t.closed != g.closed),
            (Field::Counters, index == last && t.counters != g.counters),
            (Field::Timeline, t.timeline != g.timeline),
        ];
        for (field, _) in fields.into_iter().filter(|&(_, is_different)| is_different) {
            differing.insert(field);
            lines.push(format!(
                "  gateway step {index} {} {field:?}\n    TCP     {t:?}\n    gateway {g:?}",
                t.act
            ));
        }
    }
    let (rule, expected) = match &scenario.through {
        Expected::Same => (None, BTreeSet::new()),
        Expected::Differs(rule, fields) => (Some(*rule), fields.clone()),
    };
    (differing != expected).then(|| {
        format!(
            "the gateway leg differs in {differing:?} where {rule:?} expects {expected:?}\n{}",
            lines.join("\n")
        )
    })
}

fn write_quic(
    harness: &mut Harness,
    client: &mut QuicClient,
    stream: StreamId,
    bytes: &[u8],
    fin: bool,
) -> Option<(Vec<u8>, bool)> {
    let mut sent = 0;
    let mut blocked_rounds = 0;
    while sent < bytes.len() && blocked_rounds < MAX_QUIC_BLOCKED_ROUNDS {
        match client.connection.send_stream(stream).write(&bytes[sent..]) {
            Ok(written) => {
                sent += written;
                blocked_rounds = 0;
            }
            Err(WriteError::Blocked) => blocked_rounds += 1,
            Err(_) => {
                harness.pump_quic(client);
                return None;
            }
        }
        harness.pump_quic(client);
    }
    if sent < bytes.len() {
        return Some((bytes[sent..].to_vec(), fin));
    }
    if fin {
        let _ = client.connection.send_stream(stream).finish();
    }
    harness.pump_quic(client);
    None
}

fn build_router(writers: &Writers) -> Router {
    let writers = writers.clone();
    Router::new()
        .query("/q", |request| {
            let len = request.query_param("n").and_then(|len| len.parse().ok()).unwrap_or(2);
            Ok(RouteReply::bytes(vec![b'q'; len]))
        })
        .query("/err", |_| Err(AppError::new(9).with_body(CONTENT_UTF8, "bad")))
        .action("/a", |request| {
            Ok(RouteReply::text(format!("len {}", request.body().len())))
        })
        .stream("/s", CONTENT_BYTES, move |_, writer| {
            let _ = writer.try_send_chunk(&b"first"[..]);
            writers.lock().unwrap().push(writer);
            Ok(())
        })
}

fn is_router_request(request: &[u8]) -> bool {
    let Some(head) = request.first_chunk::<REQUEST_BYTES>() else {
        return false;
    };
    let header = RequestHeader::from_le_bytes(head);
    let path_start = REQUEST_BYTES + usize::from(header.slug_len);
    let path = request
        .get(path_start..path_start + usize::from(header.path_len))
        .unwrap_or_default();
    let route = path.split(|&byte| byte == b'?').next().unwrap_or_default();
    request.get(1) != Some(&WIRE_OP_OPEN_APP) && header.slug_len == 0 && ROUTER_PATHS.contains(&route)
}

fn calculate_head_len(request: &[u8]) -> usize {
    let Some(head) = request.first_chunk() else {
        return request.len();
    };
    let header = RequestHeader::from_le_bytes(head);
    (REQUEST_BYTES + usize::from(header.slug_len) + usize::from(header.path_len) + usize::from(header.meta_len))
        .min(request.len())
}

fn build_query(slug: &[u8], path: &[u8]) -> Vec<u8> {
    build_request(WIRE_OP_QUERY, slug, path, b"", 0)
}

fn build_body_request(op: u8, slug: &[u8], path: &[u8], len: usize) -> Vec<u8> {
    let body: Vec<u8> = (0..len).map(|index| (index % 253) as u8).collect();
    [build_request(op, slug, path, b"", len as u32), body].concat()
}

/// One scenario for each row of `acts` on `request`, named after `kind` and the row. A row lists the fields where a
/// response past one client window differs by `Rule::ResponseWindow`, which applies when `is_past_window` holds.
fn add_rows(rows: &mut Vec<Scenario>, kind: &str, request: &[u8], acts: &[ActRow], is_past_window: bool) {
    for &(label, acts, fields) in acts {
        let scenario = Scenario::new(format!("{kind} {label}"), request.to_vec(), acts);
        rows.push(if is_past_window {
            scenario.differs(Rule::ResponseWindow, fields)
        } else {
            scenario
        });
    }
}

fn build_scenarios() -> Vec<Scenario> {
    use Act::*;
    use Field::{Closed, Received, Timeline};
    use UpstreamBytes::{Big, BigPart, Early, HelloAndByte, HelloFirstFive, HelloHead, Small, StreamHead, StreamOpen};

    #[rustfmt::skip]
    let unary_kinds: [(&str, Vec<u8>, bool); 16] = [
        ("static 0",           build_query(b"", b"/f0.bin"),                       false),
        ("static 1",           build_query(b"", b"/f1.bin"),                       false),
        ("static 64k",         build_query(b"", b"/f64k.bin"),                     false),
        ("static 64k+1",       build_query(b"", b"/f64k1.bin"),                    false),
        ("static 1m",          build_query(b"", b"/f1m.bin"),                      true),
        ("static absent",      build_query(b"", b"/absent.bin"),                   false),
        ("open root",          build_open(b"/", 0),                                false),
        ("open hello",         build_open(b"/hello", 0),                           false),
        ("list apps",          build_request(WIRE_OP_LIST_APPS, b"", b"", b"", 0), false),
        ("fetch sym",          build_request(WIRE_OP_FETCH_SYM, b"", b"", b"", 0), false),
        ("router query 0",     build_query(b"", b"/q?n=0"),                        false),
        ("router query 64k",   build_query(b"", b"/q?n=65536"),                    false),
        ("router query 64k+1", build_query(b"", b"/q?n=65537"),                    false),
        ("router query 1m",    build_query(b"", b"/q?n=1048576"),                  true),
        ("router app error",   build_query(b"", b"/err"),                          false),
        ("router absent",      build_query(b"", b"/missing"),                      false),
    ];
    #[rustfmt::skip]
    let unary_acts: [ActRow; 13] = [
        ("plain",                              &[SendAll, Read],                                                          &[]),
        ("head without fin then fin",          &[SendHead, Read, Fin, Read],                                              &[]),
        ("stop after head",                    &[SendHead, Stop, Read, Fin, Read],                                        &[]),
        ("stop after the response",            &[SendAll, Pump, Stop, Read],                                              &[]),
        ("reset of the request after fin",     &[SendAll, ResetRequest, Read],                                            &[]),
        ("reset of the request before fin",    &[SendHead, ResetRequest, Read],                                           &[]),
        ("leave after the head",               &[SendAll, Leave],                                                         &[]),
        ("slow reader 70s",                    &[SendAll, Pump, Advance(70), Read],                                       &[Timeline]),
        ("jobs held then stop",                &[HoldJobs, SendAll, Stop, RunJobs, Read],                                 &[]),
        ("jobs held then leave",               &[HoldJobs, SendAll, Leave, RunJobs],                                      &[]),
        ("memory gate closed then opened",     &[CloseMemoryGate, SendAll, Read, OpenMemoryGate, Read],                   &[]),
        ("file and job slots held then freed", &[HoldFiles, HoldJobSlots, SendAll, Read, Advance(70), ReleaseHeld, Read], &[]),
        ("memory gate closed 70s",             &[CloseMemoryGate, SendAll, Advance(70), OpenMemoryGate, Read],            &[]),
    ];
    #[rustfmt::skip]
    let large_acts: [ActRow; 7] = [
        ("stop mid-response",                               &[SendAll, Pump, Stop, Read, Read],                                             &[]),
        ("leave mid-response",                              &[SendAll, Pump, Leave],                                                        &[]),
        ("reader that stops reading 75s",                   &[SendAll, Pump, Quiet(true), Advance(75), Quiet(false), Read],                 &[Received]),
        ("reader that stops reading without keepalive 75s", &[SendAll, Pump, Quiet(true), Wait(500), AdvanceQuiet(75), Quiet(false), Read], &[Received]),
        ("ip share short by 0",                             &[FillIpShare(0), SendAll, Read, OpenMemoryGate, Read],                         &[]),
        ("ip share short by 64",                            &[FillIpShare(64), SendAll, Read, OpenMemoryGate, Read],                        &[]),
        ("ip share short by 64k",                           &[FillIpShare(KIB64), SendAll, Read, OpenMemoryGate, Read],                     &[]),
    ];
    #[rustfmt::skip]
    let body_acts: [ActRow; 7] = [
        ("stop mid-body",                &[SendHead, SendFirstHalf, Stop, Read, SendSecondHalf, Fin, Read],             &[]),
        ("reset mid-body",               &[SendHead, SendFirstHalf, ResetRequest, Read],                                &[]),
        ("leave mid-body",               &[SendHead, SendFirstHalf, Leave],                                             &[]),
        ("body stalls 70s",              &[SendHead, SendFirstHalf, Advance(70), Read],                                 &[]),
        ("whole body without fin",       &[SendHead, SendBody, Read, Advance(15), Fin, Read],                           &[]),
        ("parked body 70s",              &[CloseMemoryGate, SendAll, Advance(70), OpenMemoryGate, Read],                &[]),
        ("third body beside two parked", &[CloseMemoryGate, ParkTwoBodies, SendAll, Read, OpenMemoryGate, Read],        &[]),
    ];
    #[rustfmt::skip]
    let action_acts: [ActRow; 3] = [
        ("plain",              &[SendAll, Read],                                        &[]),
        ("stop after head",    &[SendHead, Stop, Read, SendBody, Fin, Read],            &[]),
        ("memory gate closed", &[CloseMemoryGate, SendAll, Read, OpenMemoryGate, Read], &[]),
    ];
    #[rustfmt::skip]
    let share_acts: [ActRow; 3] = [
        ("ip share short by 0",    &[FillIpShare(0), SendAll, Read, OpenMemoryGate, Read],            &[]),
        ("ip share short by 512k", &[FillIpShare(MIB1 / 2), SendAll, Read, OpenMemoryGate, Read],     &[]),
        ("ip share short by 1m+",  &[FillIpShare(MIB1 + KIB64), SendAll, Read, OpenMemoryGate, Read], &[]),
    ];
    #[rustfmt::skip]
    let upstream_action_acts: [ActRow; 4] = [
        ("plain",                   &[SendAll, Dial, WriteUp, FeedUp(Small), Read],                                 &[]),
        ("answers early",           &[SendAll, Dial, FeedUp(Early), Read, WriteUp, Read],                           &[]),
        ("sockets held then freed", &[HoldSockets, SendAll, Read, ReleaseHeld, Dial, WriteUp, FeedUp(Small), Read], &[]),
        ("sockets held 70s",        &[HoldSockets, SendAll, Advance(70), Read],                                     &[]),
    ];
    #[rustfmt::skip]
    let upstream_write_acts: [ActRow; 2] = [
        ("stop after write",  &[SendAll, Dial, WriteUp, Stop, Read, FeedUp(Small), Read],         &[]),
        ("reset after write", &[SendAll, Dial, WriteUp, ResetRequest, Read, FeedUp(Small), Read], &[]),
    ];
    #[rustfmt::skip]
    let stream_acts: [ActRow; 12] = [
        ("plain",                         &[SendAll, Read, Push(b"two"), Read, DropWriters, Read],                                        &[]),
        ("stop after open",               &[SendAll, Read, Stop, Push(b"two"), Read],                                                     &[]),
        ("leave after open",              &[SendAll, Read, Leave, Push(b"two")],                                                          &[]),
        ("slow reader",                   &[SendAll, Pump, PushFill(1), PushFill(2), Pump, Advance(70), Read],                            &[Timeline]),
        ("quiet 70s",                     &[SendAll, Read, Advance(70), Push(b"late"), Read],                                             &[]),
        ("quiet without keepalive 70s",   &[SendAll, Read, AdvanceQuiet(70), Push(b"late"), Read],                                        &[]),
        ("jobs held stop",                &[HoldJobs, SendAll, Stop, RunJobs, Read],                                                      &[]),
        ("fin withheld",                  &[SendHead, Read, Push(b"two"), Read, DropWriters, Read],                                       &[]),
        ("reader that stops reading 75s", &[SendAll, Pump, PushFill(1), PushFill(2), Pump, Quiet(true), Advance(75), Quiet(false), Read], &[Received]),
        ("ip share short by 0",           &[FillIpShare(0), SendAll, Read, Push(b"x"), Read, OpenMemoryGate, Push(b"y"), Read],           &[]),
        ("ip share short by 64",          &[FillIpShare(64), SendAll, Read, Push(b"x"), Read, OpenMemoryGate, Push(b"y"), Read],          &[]),
        ("ip share short by 64k",         &[FillIpShare(KIB64), SendAll, Read, Push(b"x"), Read, OpenMemoryGate, Push(b"y"), Read],       &[]),
    ];
    #[rustfmt::skip]
    let upstream_query_acts: [ActRow; 26] = [
        ("plain",                                           &[SendAll, Dial, WriteUp, FeedUp(Small), Read],                                                  &[]),
        ("1m reply",                                        &[SendAll, Dial, WriteUp, FeedUp(Big), Read],                                                    &[]),
        ("fails before dial ends",                          &[SendAll, FindDial, FailUp, Read],                                                              &[]),
        ("fails after write",                               &[SendAll, Dial, WriteUp, FailUp, Read],                                                         &[]),
        ("fails after head",                                &[SendAll, Dial, WriteUp, FeedUp(HelloHead), Read, FailUp, Read],                                &[]),
        ("eof before head",                                 &[SendAll, Dial, WriteUp, FeedUp(HelloFirstFive), EofUp, Read],                                  &[]),
        ("eof mid body",                                    &[SendAll, Dial, WriteUp, FeedUp(HelloHead), Read, EofUp, Read],                                 &[]),
        ("byte past body",                                  &[SendAll, Dial, WriteUp, FeedUp(HelloAndByte), Read],                                           &[]),
        ("silent before head 70s",                          &[SendAll, Dial, WriteUp, Advance(70), Read],                                                    &[]),
        ("silent after head 70s",                           &[SendAll, Dial, WriteUp, FeedUp(HelloHead), Read, Advance(70), Read],                           &[]),
        ("dial does not connect",                           &[SendAll, Advance(10), Read],                                                                   &[]),
        ("stop before dial",                                &[SendAll, Stop, Read, Advance(70), Read],                                                       &[]),
        ("stop after write",                                &[SendAll, Dial, WriteUp, Stop, Read, FeedUp(Small), Read],                                      &[]),
        ("stop after write silent",                         &[SendAll, Dial, WriteUp, Stop, Read, Advance(70), Read],                                        &[]),
        ("stop after head",                                 &[SendAll, Dial, WriteUp, FeedUp(HelloHead), Read, Stop, Read],                                  &[]),
        ("stop mid 1m",                                     &[SendAll, Dial, WriteUp, FeedUp(BigPart), Pump, Stop, Read],                                    &[]),
        ("leave after write",                               &[SendAll, Dial, WriteUp, Leave, FeedUp(Small), Advance(70)],                                    &[]),
        ("leave after write silent",                        &[SendAll, Dial, WriteUp, Leave, Advance(70)],                                                   &[]),
        ("leave after head",                                &[SendAll, Dial, WriteUp, FeedUp(HelloHead), Leave, Advance(5)],                                 &[]),
        ("slow reader 1m",                                  &[SendAll, Dial, WriteUp, FeedUp(Big), Advance(70), Read],                                       &[Timeline]),
        ("memory gate closed",                              &[CloseMemoryGate, SendAll, Read, OpenMemoryGate, Dial, WriteUp, FeedUp(Small), Read],           &[]),
        ("sockets held 70s",                                &[HoldSockets, SendAll, Advance(70), Read],                                                      &[]),
        ("sockets held stop",                               &[HoldSockets, SendAll, Stop, Read, ReleaseHeld, Read],                                          &[]),
        ("jobs held",                                       &[HoldJobs, SendAll, Dial, WriteUp, FeedUp(Small), Read],                                        &[]),
        ("reader that stops reading 75s",                   &[SendAll, Pump, Dial, WriteUp, FeedUp(Big), Quiet(true), Advance(75), Quiet(false), Read],      &[Received]),
        ("reader that stops reading without keepalive 75s", &[SendAll, Pump, Dial, WriteUp, FeedUp(Big), Quiet(true), AdvanceQuiet(75), Quiet(false), Read], &[Received, Timeline]),
    ];
    #[rustfmt::skip]
    let upstream_stream_acts: [ActRow; 5] = [
        ("plain",               &[SendAll, Dial, WriteUp, FeedUp(StreamOpen), Read, EofUp, Read],       &[]),
        ("stop",                &[SendAll, Dial, WriteUp, FeedUp(StreamOpen), Read, Stop, Read],        &[]),
        ("quiet 70s",           &[SendAll, Dial, WriteUp, FeedUp(StreamHead), Read, Advance(70), Read], &[]),
        ("sockets held",        &[HoldSockets, SendAll, Read, Advance(70), Read],                       &[]),
        ("at the stream share", &[HoldStreamShare, SendAll, Read],                                      &[]),
    ];
    #[rustfmt::skip]
    let split_acts: [ActRow; 4] = [
        ("split 10s",                                 &[SendHead, Advance(12), Read],                                            &[]),
        ("in two parts then wait",                    &[SendHead, Advance(12), SendBody, Read],                                  &[]),
        ("in two parts, memory gate closed 12s",      &[SendHead, CloseMemoryGate, SendBody, Advance(12), OpenMemoryGate, Read], &[]),
        ("memory gate closed, then in two parts 12s", &[CloseMemoryGate, SendHead, Advance(12), OpenMemoryGate, SendBody, Read], &[]),
    ];

    let mut rows = Vec::new();
    for (kind, request, is_past_window) in &unary_kinds {
        add_rows(&mut rows, kind, request, &unary_acts, *is_past_window);
        if *is_past_window {
            add_rows(&mut rows, kind, request, &large_acts, true);
        }
    }
    for len in [0, 1, KIB64, KIB64 + 1, MIB1] {
        let action = build_body_request(WIRE_OP_ACTION, b"", b"/a", len);
        let upstream_action = build_body_request(WIRE_OP_ACTION, b"hello", b"/up/a", len);
        add_rows(&mut rows, &format!("action {len}"), &action, &action_acts, false);
        if len > 1 {
            add_rows(&mut rows, &format!("action {len}"), &action, &body_acts, false);
        }
        add_rows(
            &mut rows,
            &format!("upstream action {len}"),
            &upstream_action,
            &upstream_action_acts,
            false,
        );
        let stream_body = build_body_request(WIRE_OP_STREAM, b"", b"/s", len);
        add_rows(
            &mut rows,
            &format!("router stream body {len}"),
            &stream_body,
            &stream_acts[..1],
            false,
        );
    }
    for len in [KIB64 + 1, MIB1] {
        let upstream_action = build_body_request(WIRE_OP_ACTION, b"hello", b"/up/a", len);
        add_rows(
            &mut rows,
            &format!("upstream action {len}"),
            &upstream_action,
            &body_acts,
            false,
        );
        add_rows(
            &mut rows,
            &format!("upstream action {len}"),
            &upstream_action,
            &upstream_write_acts,
            false,
        );
        let stream_body = build_body_request(WIRE_OP_STREAM, b"", b"/s", len);
        add_rows(
            &mut rows,
            &format!("router stream body {len}"),
            &stream_body,
            &body_acts,
            false,
        );
    }
    for len in [MIB1, MIB16] {
        add_rows(
            &mut rows,
            &format!("action {len}"),
            &build_body_request(WIRE_OP_ACTION, b"", b"/a", len),
            &share_acts,
            false,
        );
        add_rows(
            &mut rows,
            &format!("upstream action {len}"),
            &build_body_request(WIRE_OP_ACTION, b"hello", b"/up/a", len),
            &share_acts,
            false,
        );
    }
    let stream = build_request(WIRE_OP_STREAM, b"", b"/s", b"", 0);
    add_rows(&mut rows, "router stream", &stream, &stream_acts, true);
    let upstream_query = build_query(b"hello", b"/up/q");
    add_rows(&mut rows, "upstream query", &upstream_query, &upstream_query_acts, true);
    let upstream_stream = build_request(WIRE_OP_STREAM, b"hello", b"/up/s", b"", 0);
    add_rows(
        &mut rows,
        "upstream stream",
        &upstream_stream,
        &upstream_stream_acts,
        false,
    );
    let split_at = rows.len();
    add_rows(&mut rows, "head", &build_query(b"", b"/f1.bin"), &split_acts, false);
    for row in &mut rows[split_at..] {
        row.head_len = 10;
    }

    let meta_at = build_meta(b"k", &vec![b'v'; MAX_SQE_META_BYTES - 5]);
    let meta_past = build_meta(b"k", &vec![b'v'; MAX_SQE_META_BYTES - 4]);
    let upstream_ok: &[Act] = &[SendAll, Dial, WriteUp, FeedUp(Small), Read];
    let cap_of_1m = ServerLimits {
        max_memory_bytes: MIB1,
        ..ServerLimits::default()
    };
    #[rustfmt::skip]
    let one_offs = [
        Scenario::new("idle connection keepalive 130s",                          build_query(b"", b"/f1.bin"),                                          &[Advance(130), SendAll, Read]),
        Scenario::new("oversized body len",                                      build_request(WIRE_OP_ACTION, b"", b"/a", b"", MIB16 as u32 + 1),      &[SendAll, Read]),
        Scenario::new("body past its len",                                       [build_body_request(WIRE_OP_ACTION, b"", b"/a", 4), vec![1]].concat(), &[SendAll, Read]),
        Scenario::new("router meta at limit",                                    build_request(WIRE_OP_QUERY, b"", b"/q", &meta_at, 0),                 &[SendAll, Read]),
        Scenario::new("router meta past limit",                                  build_request(WIRE_OP_QUERY, b"", b"/q", &meta_past, 0),               &[SendAll, Read]),
        Scenario::new("upstream meta at limit",                                  build_request(WIRE_OP_QUERY, b"hello", b"/up/q", &meta_at, 0),         upstream_ok),
        Scenario::new("upstream meta past limit",                                build_request(WIRE_OP_QUERY, b"hello", b"/up/q", &meta_past, 0),       &[SendAll, Read]),
        Scenario::new("upstream query at the stream share",                      upstream_query.clone(),                                                &[HoldStreamShare, SendAll, Dial, WriteUp, FeedUp(Small), Read]),
        Scenario::new("upstream stream body at the stream share",                build_body_request(WIRE_OP_STREAM, b"hello", b"/up/s", MIB1),          &[HoldStreamShare, SendAll, Read]),
        Scenario::new("early flag",                                              mark_early(build_query(b"", b"/f1.bin")),                              &[SendAll, Read])
            .differs(Rule::EarlyFlagOverTcp, &[Received, Closed]),
        Scenario::new("action body past the bounds by its head",                 build_body_request(WIRE_OP_ACTION, b"", b"/a", MIB1),                  &[SendAll, Read])
            .with_limits(cap_of_1m),
        Scenario::new("router query 16m to a quiet client beside a parked open", build_query(b"", b"/q?n=16777216"),                                    &[SendAll, Pump, Quiet(true), CloseMemoryGate, ParkBeside, AdvanceQuiet(3), Quiet(false), Read])
            .differs(Rule::ResponseWindow, &[Received]),
        Scenario::new("upstream body past the bounds by its head",               build_body_request(WIRE_OP_ACTION, b"hello", b"/up/a", MIB1),          &[SendAll, Read])
            .with_limits(cap_of_1m),
    ];
    rows.extend(one_offs);
    for row in rows.iter_mut().filter(|row| row.has_gateway) {
        let is_long = row.name.ends_with("70s");
        let waits_at_a_gate =
            row.name.ends_with(" memory gate closed 70s") || row.name.ends_with(" file and job slots held then freed");
        if row.name.starts_with("router absent ") && (waits_at_a_gate || row.name.contains("memory gate")) {
            let fields: &[Field] = if is_long { &[Received, Timeline] } else { &[Received] };
            row.differs_through_gateway(Rule::BackendWithoutFolder, fields);
        } else if waits_at_a_gate {
            row.differs_through_gateway(Rule::UpstreamTimeout, &[Received, Timeline]);
        } else if row.name == "router query 1m slow reader 70s" {
            row.differs_through_gateway(Rule::RelayPieces, &[Timeline]);
        }
    }
    rows
}

/// The sockets between the `nakd` of a test and a backend core that serves a `Router` behind its `--upstream`, with
/// the work that the loops of the two processes do for them.
#[rustfmt::skip]
pub(super) struct GatewayBridge {
    pub(super) backend : ServerCore,
    configs            : ServerConfigs,
    pipes              : BTreeMap<UpstreamId, Pipe>,
    idle               : Vec<Pipe>,
    ready              : CompletionSender,
    ready_rx           : Receiver<Completion>,
    _poll              : Poll,
}

impl GatewayBridge {
    fn new(limits: ServerLimits, router: Router) -> Self {
        let options = BackendOptions {
            max_memory_bytes: limits.max_memory_bytes,
            max_connections: limits.max_connections,
            ..BackendOptions::new("127.0.0.1:0")
        };
        let configs = build_test_backend(&options, None, router).configs;
        let backend = ServerCore::new(Arc::default(), &configs, 0, true);
        let poll = Poll::new().unwrap();
        let waker = Arc::new(Waker::new(poll.registry(), Token(0)).unwrap());
        let (ready_tx, ready_rx) = mpsc::channel();
        Self {
            backend,
            configs,
            pipes: BTreeMap::new(),
            idle: Vec::new(),
            ready: CompletionSender::new(ready_tx, waker),
            ready_rx,
            _poll: poll,
        }
    }

    /// Runs turns of the two loops until bytes stop moving. A turn writes the requests of the gateway, reads them on
    /// the backend, flushes the ready sockets of the backend and reads the responses on the gateway.
    pub(super) fn step(&mut self, front: &mut ServerCore, now: Instant, hold_jobs: bool) -> bool {
        let mut has_moved = false;
        for _ in 0..MAX_BRIDGE_ROUNDS {
            let mut moved = self.serve_ready(front, now);
            if !hold_jobs {
                moved |= self.run_jobs(now);
            }
            let ids: Vec<UpstreamId> = self.pipes.keys().copied().collect();
            for &id in &ids {
                moved |= self.send_up(front, id, now);
            }
            moved |= self.flush_backend(now);
            for id in ids {
                moved |= self.send_down(front, id, now);
            }
            if !moved {
                break;
            }
            has_moved = true;
        }
        has_moved
    }

    fn close_idle(&mut self, now: Instant) {
        for mut pipe in mem::take(&mut self.idle) {
            pipe.socket.reset();
            pipe.socket.read(&mut self.backend, now);
        }
        self.run_jobs(now);
    }

    fn serve_ready(&mut self, front: &mut ServerCore, now: Instant) -> bool {
        let mut moved = false;
        while let Some(ready) = front.poll_ready_upstream(now) {
            moved = true;
            match ready {
                UpstreamReady::Open { id, may_reuse, .. } => {
                    if self.pipes.contains_key(&id) {
                        continue;
                    }
                    let reused = if may_reuse { self.idle.pop() } else { None };
                    let is_reused = reused.is_some();
                    match reused.or_else(|| self.backend.accept_link(None, now).map(Pipe::new)) {
                        Some(pipe) => {
                            self.pipes.insert(id, pipe);
                            front.handle_upstream_connected(id, is_reused, now);
                        }
                        None => front.handle_upstream_failed(id, &io::Error::from(ErrorKind::ConnectionRefused), now),
                    }
                }
                UpstreamReady::Idle { id, .. } => {
                    if let Some(pipe) = self.pipes.remove(&id)
                        && pipe.socket.is_held()
                    {
                        self.idle.push(pipe);
                    }
                }
                UpstreamReady::Close(id) => {
                    if let Some(mut pipe) = self.pipes.remove(&id) {
                        pipe.socket.reset();
                        pipe.socket.read(&mut self.backend, now);
                    }
                }
            }
        }
        moved
    }

    fn run_jobs(&mut self, now: Instant) -> bool {
        let mut ran = false;
        loop {
            let completion = match self.backend.poll_job() {
                Some(Job::Router(job)) => job.start().map(|job| job.run(now, &self.ready)),
                Some(Job::Disk(_)) => panic!("a Router served as a backend reads files"),
                None => match self.ready_rx.try_recv() {
                    Ok(completion) => Some(completion),
                    Err(_) => return ran,
                },
            };
            if let Some(completion) = completion {
                self.backend.handle_completion(completion, now);
            }
            ran = true;
        }
    }

    /// Writes the requests of the gateway into the pipe and reads them on the backend once the pipe is readable.
    fn send_up(&mut self, front: &mut ServerCore, id: UpstreamId, now: Instant) -> bool {
        let Some(pipe) = self.pipes.get_mut(&id) else {
            return false;
        };
        let mut written = Vec::new();
        let room = PIPE_BYTES - pipe.socket.unread_len();
        let state = front.poll_upstream_bytes(id, &mut CappedWriter::new(&mut written, room), now);
        let mut moved = !written.is_empty();
        pipe.socket.deliver(&written);
        if state == UpstreamState::Closed {
            let mut pipe = self.pipes.remove(&id).expect("the pipe of the socket");
            pipe.socket.reset();
            pipe.socket.read(&mut self.backend, now);
            return true;
        }
        moved |= pipe.socket.read(&mut self.backend, now) > 0;
        moved
    }

    /// Flushes the ready sockets of the backend as its loop does, keeps the read room that each flush returns, reads
    /// again the sockets whose flush asks for a read and checks that each socket the bridge holds keeps its peer or its
    /// place on the queue.
    fn flush_backend(&mut self, now: Instant) -> bool {
        let Self {
            backend, pipes, idle, ..
        } = self;
        let mut moved = false;
        flush_ready_links(backend, |backend, link| {
            let mut held = pipes.values_mut().chain(idle.iter_mut());
            let Some(pipe) = held.find(|pipe| pipe.socket.id() == link && pipe.socket.is_held()) else {
                return;
            };
            let mut out = Vec::new();
            let room = PIPE_BYTES - pipe.down.len();
            let state = pipe.socket.flush(backend, &mut CappedWriter::new(&mut out, room), now);
            moved |= !out.is_empty();
            pipe.down.extend(out);
            moved |= match state {
                LinkState::Open(read) | LinkState::Blocked(read) => read.needs_read,
                LinkState::Closed => true,
            };
        });
        let held = pipes.values().chain(idle.iter()).filter(|pipe| pipe.socket.is_held());
        backend.check_links(held.map(|pipe| pipe.socket.id()));
        moved
    }

    /// Reads the responses of the backend on the gateway, which gives the backend its writable readiness, and ends the
    /// socket once the backend closed it and the gateway read its last byte.
    fn send_down(&mut self, front: &mut ServerCore, id: UpstreamId, now: Instant) -> bool {
        let Some(pipe) = self.pipes.get_mut(&id) else {
            return false;
        };
        let mut moved = false;
        loop {
            let room = front.poll_upstream_read(id, now).min(pipe.down.len());
            if room == 0 {
                break;
            }
            front.handle_upstream_bytes(id, &pipe.down[..room], now);
            pipe.down.drain(..room);
            moved = true;
        }
        if moved {
            pipe.socket.wake_writable(&mut self.backend);
        }
        if !pipe.socket.is_held() && pipe.down.is_empty() && front.poll_upstream_read(id, now) > 0 {
            self.pipes.remove(&id);
            front.handle_upstream_eof(id, now);
            moved = true;
        }
        moved
    }
}

/// A socket between the gateway and the backend, as the loop of the backend holds it, with the bytes that the backend
/// wrote and the gateway has not read.
struct Pipe {
    socket: LoopSocket,
    down: Vec<u8>,
}

impl Pipe {
    fn new(accepted: AcceptedLink) -> Self {
        Self {
            socket: LoopSocket::new(accepted),
            down: Vec::new(),
        }
    }
}
