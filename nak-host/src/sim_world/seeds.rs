//! The random runs of the guest half. A seed picks the requests of an app of `nak_sdk` and the answers of a server at
//! the edge of the network thread, and the properties of `oracles` hold after every frame. The open bugs of the whole
//! review stay out of the choices until the commit that fixes each one.

use std::array;
use std::collections::{HashMap, VecDeque};
use std::env;
use std::time::Instant;

use nak_abi::frame::FRAME_OUTPUT_REQUEST_REDRAW;
use nak_abi::queue::{
    CQE_DEGRADED, CQE_OUTCOME_APP_ERROR, CQE_OUTCOME_OK, CQE_OUTCOME_TRANSPORT_ERROR, CQE_UTF8,
    SQE_DROP_ERROR_BODY,
};
use nak_abi::wire::{
    CONTENT_BYTES, CONTENT_UTF8, TRANSPORT_ERR_RESET_OR_TRUNCATED, TRANSPORT_ERR_TIMEOUT,
    WIRE_OP_QUERY, WIRE_OP_STREAM,
};
use nak_sdk::net::{Action, Query, Stream};

use super::boundary::{BoundaryNet, answer_text, stream_chunk, stream_head};
use super::guest::SdkGuest;
use super::lock_sdk_statics;
use super::network::SplitMix64;
use super::oracles::{HeldAnswer, WORK_WITHOUT_WAKE, check_held_answer, check_text};
use crate::net::CallResult;

/// The bugs of the whole review that a random run still steps around, by their names in the plan. C6, C7, C10 and L2
/// lie past what a run reaches, a full list of `Sqe`s, 256 handles, a `reserve` after `Oversized` and a cancel of a
/// read by its `user_data`, and their traces cover them.
pub(super) const OPEN_BUGS: &[&str] = &["C8"];
pub(super) const STRESS_SEEDS: u64 = 5000;

const STEPS: usize = 120;
const QUERIES: usize = 6;
const ACTIONS: usize = 3;
const STREAMS: usize = 3;
const FRAME_US: u64 = 16_000;
const MAX_MESSAGE: usize = 3000;
const MAX_HELD_BYTES: u64 = 48 * 1024 * 1024;
const TEXTS: [&str; 6] = ["", "a", "héllo", "日本語", "🦀 crab", "plain ascii text"];

pub(super) fn run_seed(seed: u64) -> Vec<String> {
    let _statics = lock_sdk_statics();
    let mut world = GuestWorld::new(seed);
    for _ in 0..STEPS {
        world.step();
    }
    world.seen
}

pub(super) fn count_stress_seeds() -> u64 {
    env::var("NAK_NET_SIM_SEEDS")
        .ok()
        .and_then(|text| text.parse().ok())
        .unwrap_or(STRESS_SEEDS)
}

fn find_query(path: &str) -> Option<usize> {
    let rest = path.strip_prefix("/q")?;
    rest.split('/').next()?.parse().ok()
}

enum Served {
    Unary {
        recv_len: u32,
        wire_op: u8,
        flags: u16,
        query: Option<usize>,
    },
    Stream(ServedStream),
}

struct ServedStream {
    path: String,
    is_open: bool,
    bytes: VecDeque<u8>,
    demand: u32,
}

#[rustfmt::skip]
struct GuestWorld {
    rng            : SplitMix64,
    net            : BoundaryNet,
    guest          : SdkGuest,
    base           : Instant,
    now_us         : u64,
    queries        : Vec<Query>,
    actions        : Vec<Action>,
    streams        : Vec<Stream>,
    stream_paths   : Vec<String>,
    stream_reopens : Vec<u32>,
    query_paths    : [u8; QUERIES],
    invalidated    : [bool; QUERIES],
    landed         : [bool; QUERIES],
    served         : HashMap<u64, Served>,
    sent_messages  : HashMap<String, Vec<Vec<u8>>>,
    taken_messages : Vec<Vec<Vec<u8>>>,
    seen           : Vec<String>,
}

impl GuestWorld {
    fn new(seed: u64) -> Self {
        let net = BoundaryNet::new();
        let guest = SdkGuest::new(Some(net.origin()));
        Self {
            rng: SplitMix64::new(seed),
            net,
            guest,
            base: Instant::now(),
            now_us: FRAME_US,
            queries: (0..QUERIES).map(|_| Query::new()).collect(),
            actions: (0..ACTIONS).map(|_| Action::new()).collect(),
            streams: (0..STREAMS).map(|_| Stream::new()).collect(),
            stream_paths: (0..STREAMS).map(|at| format!("/s{at}/0")).collect(),
            stream_reopens: vec![0; STREAMS],
            query_paths: [u8::MAX; QUERIES],
            invalidated: [false; QUERIES],
            landed: [false; QUERIES],
            served: HashMap::new(),
            sent_messages: HashMap::new(),
            taken_messages: vec![Vec::new(); STREAMS],
            seen: Vec::new(),
        }
    }

    fn step(&mut self) {
        self.landed = [false; QUERIES];
        self.answer_some();
        self.change_handles();
        self.now_us += FRAME_US + self.rng.pick(4) as u64 * 250_000;
        let before: Vec<HeldAnswer> = self.queries.iter().map(HeldAnswer::read).collect();
        let picks = Picks::draw(&mut self.rng);
        let touched: [bool; QUERIES] = array::from_fn(|at| {
            picks.query_paths[at] != self.query_paths[at] || self.invalidated[at]
        });
        self.query_paths = picks.query_paths;
        let mut ended = [false; STREAMS];
        let Self {
            guest,
            queries,
            actions,
            streams,
            stream_paths,
            taken_messages,
            seen,
            base,
            now_us,
            ..
        } = self;
        let output = guest.run_frame(*base, *now_us, |ui| {
            for (at, query) in queries.iter_mut().enumerate() {
                let path = format!("/q{at}/{}", picks.query_paths[at]);
                if picks.uses_swr[at] {
                    query.fetch_swr(ui, path.as_str());
                } else {
                    query.fetch(ui, path.as_str());
                }
                if let Some(body) = query.error_body() {
                    check_text(&body);
                }
            }
            for (at, action) in actions.iter_mut().enumerate() {
                if let Some(result) = action.take_completed() {
                    let shown = result.map(|payload| {
                        check_text(&payload);
                        payload.bytes().len()
                    });
                    seen.push(format!("action {at} {shown:?}"));
                }
                if picks.sends[at] {
                    let body = TEXTS[at % TEXTS.len()].as_bytes();
                    let has_sent = action.send(ui, format_args!("/act{at}"), body);
                    seen.push(format!("send {at} {has_sent}"));
                }
            }
            for (at, stream) in streams.iter_mut().enumerate() {
                stream.open(ui, stream_paths[at].as_str());
                while let Some(message) = stream.next_msg(ui) {
                    match message {
                        Ok(payload) => {
                            check_text(&payload);
                            taken_messages[at].push(payload.bytes().to_vec());
                        }
                        Err(error) => seen.push(format!("stream {at} {error:?}")),
                    }
                }
                ended[at] = stream.is_ended() || stream.error().is_some();
            }
        });
        if output.output_flags & FRAME_OUTPUT_REQUEST_REDRAW != 0 {
            assert!(output.wake_at_us != 0, "{WORK_WITHOUT_WAKE}, {output:?}");
        }
        for (at, query) in self.queries.iter().enumerate() {
            let after = HeldAnswer::read(query);
            if !touched[at] {
                check_held_answer(&before[at], &after, self.landed[at]);
            }
            self.seen
                .push(format!("query {at} {:?} {:?}", after, query.error()));
        }
        for at in 0..STREAMS {
            let sent = self.sent_messages.get(&self.stream_paths[at]);
            let taken = &self.taken_messages[at];
            let is_prefix = sent.is_some_and(|sent| sent.starts_with(taken)) || taken.is_empty();
            assert!(
                is_prefix,
                "a Stream gave its messages out of the order the server wrote them"
            );
        }
        let [held_send, held_recv] = self.guest.net.held_bytes();
        assert!(
            held_send + held_recv <= MAX_HELD_BYTES,
            "GuestNet holds more bytes than its budget"
        );
        self.seen
            .push(format!("frame {} {}", output.sqes, output.cqes));
        self.take_requests();
        for (at, query) in self.queries.iter_mut().enumerate() {
            if picks.invalidates[at] {
                query.invalidate();
            }
        }
        self.invalidated = picks.invalidates;
        for at in (0..STREAMS).filter(|&at| ended[at]) {
            self.streams[at].close();
            self.reopen(at);
        }
    }

    fn change_handles(&mut self) {
        for at in 0..STREAMS {
            if self.rng.chance(3) {
                self.streams[at].close();
                self.reopen(at);
            } else if self.rng.chance(3) {
                self.streams[at].reconnect();
                self.reopen(at);
            }
        }
        if self.rng.chance(2) {
            let at = self.rng.pick(ACTIONS);
            self.actions[at].reset();
        }
        if self.rng.chance(2) {
            let at = self.rng.pick(QUERIES);
            self.queries[at] = Query::new();
        }
    }

    fn reopen(&mut self, at: usize) {
        self.stream_reopens[at] += 1;
        self.stream_paths[at] = format!("/s{at}/{}", self.stream_reopens[at]);
        self.taken_messages[at].clear();
    }

    fn take_requests(&mut self) {
        let sent = self.net.take_sent();
        for (ticket, request) in sent.calls {
            let path = String::from_utf8_lossy(&request.path).into_owned();
            let served = if request.wire_op == WIRE_OP_STREAM {
                Served::Stream(ServedStream {
                    path,
                    is_open: false,
                    bytes: VecDeque::new(),
                    demand: 0,
                })
            } else {
                Served::Unary {
                    recv_len: request.recv_len,
                    wire_op: request.wire_op,
                    flags: request.flags,
                    query: find_query(&path),
                }
            };
            self.served.insert(ticket, served);
        }
        for ticket in sent.cancels {
            self.served.remove(&ticket);
        }
        for read in sent.reads {
            if let Some(Served::Stream(stream)) = self.served.get_mut(&read.ticket) {
                stream.demand = read.max_len;
            }
        }
    }

    fn answer_some(&mut self) {
        let mut tickets: Vec<u64> = self.served.keys().copied().collect();
        tickets.sort_unstable();
        for ticket in tickets {
            if !self.rng.chance(60) {
                continue;
            }
            let Some(served) = self.served.remove(&ticket) else {
                continue;
            };
            match served {
                Served::Unary {
                    recv_len,
                    wire_op,
                    flags,
                    query,
                } => {
                    let mut result = self.draw_unary(recv_len, wire_op);
                    if flags & SQE_DROP_ERROR_BODY != 0 && result.outcome != CQE_OUTCOME_OK {
                        result.body.clear();
                    }
                    if let Some(at) =
                        query.filter(|_| result.outcome != CQE_OUTCOME_TRANSPORT_ERROR)
                    {
                        self.landed[at] = true;
                    }
                    self.guest.finish_call(ticket, result);
                }
                Served::Stream(stream) => {
                    if let Some(stream) = self.serve_stream(ticket, stream) {
                        self.served.insert(ticket, Served::Stream(stream));
                    }
                }
            }
        }
    }

    // An answer over the TCP fallback, once C8 no longer clears its mark on a failed refresh
    fn draw_degraded(&mut self) -> u16 {
        if !OPEN_BUGS.contains(&"C8") && self.rng.chance(30) {
            CQE_DEGRADED
        } else {
            0
        }
    }

    fn draw_unary(&mut self, recv_len: u32, wire_op: u8) -> CallResult {
        let text = TEXTS[self.rng.pick(TEXTS.len())].as_bytes();
        let fits = text.len() <= recv_len as usize;
        match self.rng.pick(10) {
            0 => CallResult::fail(TRANSPORT_ERR_TIMEOUT),
            1 if fits => CallResult {
                outcome: CQE_OUTCOME_APP_ERROR,
                code: 400 + self.rng.pick(100) as u32,
                ..answer_text(text, CQE_UTF8)
            },
            2 if wire_op == WIRE_OP_QUERY => CallResult {
                content_type: CONTENT_BYTES,
                ..answer_text(&[0xFF, 0xFE, 0x80][..recv_len.min(3) as usize], 0)
            },
            _ if fits => answer_text(text, CQE_UTF8 | self.draw_degraded()),
            _ => CallResult::fail(TRANSPORT_ERR_TIMEOUT),
        }
    }

    // Opens the stream at its first answer, then writes whole messages and hands out bytes up to the demand of a read
    fn serve_stream(&mut self, ticket: u64, mut stream: ServedStream) -> Option<ServedStream> {
        if !stream.is_open {
            stream.is_open = true;
            self.guest.finish_call(
                ticket,
                CallResult {
                    content_type: CONTENT_UTF8,
                    ..stream_head()
                },
            );
            return Some(stream);
        }
        if self.rng.chance(40) {
            let len = self.rng.pick(MAX_MESSAGE);
            let text = TEXTS[self.rng.pick(TEXTS.len())];
            let message: Vec<u8> = text.bytes().cycle().take(len).collect();
            stream.bytes.extend((message.len() as u32).to_le_bytes());
            stream.bytes.extend(message.iter().copied());
            let sent = self.sent_messages.entry(stream.path.clone()).or_default();
            sent.push(message);
        }
        if stream.demand == 0 || stream.bytes.is_empty() {
            if self.rng.chance(2) {
                let end = if self.rng.chance(50) {
                    stream_chunk(b"", false)
                } else {
                    CallResult::fail(TRANSPORT_ERR_RESET_OR_TRUNCATED)
                };
                self.guest.finish_call(ticket, end);
                return None;
            }
            return Some(stream);
        }
        let most = (stream.demand as usize).min(stream.bytes.len());
        let len = 1 + self.rng.pick(most);
        let chunk: Vec<u8> = stream.bytes.drain(..len).collect();
        stream.demand = 0;
        self.guest.finish_call(ticket, stream_chunk(&chunk, true));
        Some(stream)
    }
}

struct Picks {
    query_paths: [u8; QUERIES],
    uses_swr: [bool; QUERIES],
    invalidates: [bool; QUERIES],
    sends: [bool; ACTIONS],
}

impl Picks {
    fn draw(rng: &mut SplitMix64) -> Self {
        let mut picks = Self {
            query_paths: [0; QUERIES],
            uses_swr: [false; QUERIES],
            invalidates: [false; QUERIES],
            sends: [false; ACTIONS],
        };
        for at in 0..QUERIES {
            picks.query_paths[at] = (at as u8 + (rng.pick(8) == 0) as u8) % 3;
            picks.uses_swr[at] = at % 2 == 1;
            picks.invalidates[at] = rng.chance(5);
        }
        for send in &mut picks.sends {
            *send = rng.chance(20);
        }
        picks
    }
}
