use std::ops::Range;
use std::time::Duration;

use bytes::Bytes;

use super::traces::{
    EARLY_DATA_CLEANUP, SLUG, build_call, check_handler_ran_at_most_once, check_oracle,
};
use super::{Answer, SimNet, SplitMix64};
use crate::net::{Fetched, LoadPayload, RouteClaim};
use nak_abi::queue::CQE_MORE;
use nak_abi::wire::{
    TRANSPORT_ERR_BUSY, TRANSPORT_ERR_NO_NETWORK_ORIGIN, TRANSPORT_ERR_NOT_FOUND,
    TRANSPORT_ERR_OUT_OF_MEMORY, TRANSPORT_ERR_OVERSIZED, TRANSPORT_ERR_QUIC_UNAVAILABLE,
    TRANSPORT_ERR_RATE_LIMITED, TRANSPORT_ERR_REQUEST_TOO_LARGE, WIRE_OP_ACTION, WIRE_OP_QUERY,
    WIRE_OP_STREAM,
};
use nak_transport::{FALLBACK_DELAY, KEEP_ALIVE_INTERVAL, Transport};

const SEEDS: Range<u64> = 0..20;
const STEPS: usize = 24;
const CALL_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_BODY_LEN: u64 = 3000;
const MAX_RECV_LEN: u64 = 4096;
const MAX_WAIT_MS: u64 = 2000;
/// The longest delay of the datagrams of the server, inside the wait of the probe of a lost server.
const MAX_DELAY_MS: u64 = 150;
const SPLITS: [usize; 4] = [1, 3, 1000, 64 * 1024];
const ROUTE_PREFETCH_LENS: [usize; 5] = [0, 1024, 524_289, 700_000, 1 << 20];
const READ_LENS: [u32; 5] = [0, 1, 7, 4096, 64 * 1024];
const GATEWAY_CODES: [u32; 8] = [
    TRANSPORT_ERR_BUSY,
    TRANSPORT_ERR_OVERSIZED,
    TRANSPORT_ERR_REQUEST_TOO_LARGE,
    TRANSPORT_ERR_NO_NETWORK_ORIGIN,
    TRANSPORT_ERR_OUT_OF_MEMORY,
    TRANSPORT_ERR_QUIC_UNAVAILABLE,
    TRANSPORT_ERR_RATE_LIMITED,
    TRANSPORT_ERR_NOT_FOUND,
];
const HINTS: [u32; 3] = [0, 100, u32::MAX];
const TEXT: &str = "a\u{e9}\u{20ac}\u{1f600}";
const BURST_CALLS: u64 = 121;
const FINAL_READ_LEN: u32 = 64 * 1024;
const FINAL_READ_WAIT: Duration = Duration::from_millis(100);
/// Longer than every deadline a scenario sets, the 30 s of a Load included.
const FINAL_WAIT: Duration = Duration::from_secs(60);

// Catches a world whose events depend on anything other than its seed, such as the wall clock, a thread or the order of
// a map, which would make every trace of a failure impossible to replay
#[test]
fn a_random_scenario_gives_the_same_trace_on_every_run_of_its_seed() {
    for seed in SEEDS {
        let first = run_random_scenario(seed);
        let second = run_random_scenario(seed);
        assert_eq!(first, second, "seed {seed}");
    }
}

/// Runs a scenario of calls, streams, cancels, loads and network trouble drawn from `seed` and returns the trace of the
/// network. It checks that every request ends once, that every `ACTION` handler runs at most once, and that the QUIC
/// connections keep request bytes and read allowances only for the streams of their jobs.
fn run_random_scenario(seed: u64) -> Vec<String> {
    let transport = if seed.is_multiple_of(2) {
        Transport::Quic
    } else {
        Transport::Tcp
    };
    let mut scenario = Scenario {
        sim: SimNet::new(seed, transport),
        draws: SplitMix64::new(seed),
        tickets: Vec::new(),
        is_quic: transport == Transport::Quic,
    };
    for _ in 0..STEPS {
        scenario.take_step();
    }
    scenario.finish();
    scenario.check_endings(seed);
    scenario.sim.take_trace()
}

struct Scenario {
    sim: SimNet,
    draws: SplitMix64,
    tickets: Vec<Ticket>,
    is_quic: bool,
}

impl Scenario {
    fn take_step(&mut self) {
        match self.draws.below(11) {
            0..=2 => self.send_call(WIRE_OP_QUERY),
            3 => self.send_call(WIRE_OP_ACTION),
            4 => self.open_stream(),
            5 => self.read_streams(),
            6 => self.cancel_or_drop(),
            7 => self.load(),
            8 => self.claim_or_abandon_route(),
            9 => self.disturb(),
            _ => {
                let wait = if self.draws.below(4) == 0 {
                    KEEP_ALIVE_INTERVAL + Duration::from_millis(self.draws.below(500))
                } else {
                    Duration::from_millis(self.draws.below(MAX_WAIT_MS))
                };
                self.sim.advance(wait);
            }
        }
        self.sim.settle();
        self.collect();
        let is_clean = self.sim.count_stray_stream_entries() == 0;
        check_oracle(&mut self.sim, is_clean, EARLY_DATA_CLEANUP);
    }

    fn send_call(&mut self, wire_op: u8) {
        let answer = self.draw_call_answer();
        let ticket = self.add_ticket(TicketKind::from_wire_op(wire_op));
        let name = self.tickets.last().expect("added above").name.clone();
        self.sim.server().script(&name, [answer]);
        let mut request = build_call(&self.sim, wire_op, &name, CALL_TIMEOUT);
        request.instance = self.tickets.last().expect("added above").instance;
        request.recv_len = 1 + self.draws.below(MAX_RECV_LEN) as u32;
        request.body = Bytes::from(self.draw_body());
        self.sim
            .client()
            .call(self.sim.remote(), None, request, ticket);
    }

    fn open_stream(&mut self) {
        let split = self.draw_split();
        let body = self.draw_text();
        let answer = match self.draws.below(7) {
            0 | 1 => Answer::Open { body, split },
            2 => Answer::Ok {
                body,
                split,
                is_sized: false,
            },
            3 => Answer::AppError { body },
            4 => Answer::Gateway {
                code: TRANSPORT_ERR_BUSY,
                body_len_hint: 0,
            },
            5 => Answer::BusyReset {
                after_head: self.draws.below(2) == 0,
            },
            _ => Answer::Hold,
        };
        let ticket = self.add_ticket(TicketKind::Stream);
        let name = self.tickets.last().expect("added above").name.clone();
        self.sim.server().script(&name, [answer]);
        let mut request = build_call(&self.sim, WIRE_OP_STREAM, &name, CALL_TIMEOUT);
        request.instance = self.tickets.last().expect("added above").instance;
        self.sim
            .client()
            .call(self.sim.remote(), None, request, ticket);
    }

    fn read_streams(&mut self) {
        let open: Vec<u64> = (self.tickets.iter())
            .filter(|ticket| ticket.is_open_stream())
            .map(|ticket| ticket.ticket)
            .collect();
        for ticket in open {
            let max_len = READ_LENS[self.draws.below(READ_LENS.len() as u64) as usize];
            self.sim.client().read_stream(ticket, max_len);
        }
    }

    fn cancel_or_drop(&mut self) {
        if self.draws.below(4) == 0 {
            let instance = 1 + self.draws.below(2);
            self.sim.client().drop_instance(instance);
            (self.tickets.iter_mut())
                .filter(|ticket| ticket.kind.is_guest_request() && ticket.instance == instance)
                .for_each(|ticket| ticket.is_dropped = true);
            return;
        }
        let waiting: Vec<usize> = (0..self.tickets.len())
            .filter(|&at| self.tickets[at].endings == 0 && !self.tickets[at].is_dropped)
            .collect();
        if waiting.is_empty() {
            return;
        }
        let at = waiting[self.draws.below(waiting.len() as u64) as usize];
        self.tickets[at].is_dropped = true;
        self.sim.client().cancel(self.tickets[at].ticket);
    }

    fn load(&mut self) {
        let is_symbols = self.draws.below(3) == 0;
        let busy_reset = Answer::BusyReset { after_head: false };
        let answer = match self.draws.below(6) {
            0 => Answer::Hold,
            1 if !is_symbols => Answer::Kill {
                after_head: self.draws.below(2) == 0,
            },
            2 => busy_reset,
            3 | 4 if !is_symbols => {
                let route_len = ROUTE_PREFETCH_LENS
                    [self.draws.below(ROUTE_PREFETCH_LENS.len() as u64) as usize];
                let route = (0..route_len).map(|i| (i % 251) as u8).collect();
                Answer::AppAndRoute {
                    image: self.draw_body(),
                    route,
                    split: 64 * 1024,
                    is_sized: self.draws.below(2) == 0,
                }
            }
            _ => Answer::Ok {
                body: self.draw_body(),
                split: self.draw_split(),
                is_sized: true,
            },
        };
        let kind = if is_symbols {
            TicketKind::Symbols
        } else {
            TicketKind::Load
        };
        let ticket = self.add_ticket(kind);
        self.sim
            .server()
            .script(&kind.format_name(ticket), [answer]);
        if is_symbols {
            self.sim
                .client()
                .fetch_symbols(self.sim.remote(), None, SLUG, ticket);
        } else {
            self.sim.client().load(self.sim.remote(), None, ticket);
        }
    }

    fn claim_or_abandon_route(&mut self) {
        let pending: Vec<usize> = (0..self.tickets.len())
            .filter(|&at| self.tickets[at].is_unclaimed_route())
            .collect();
        if pending.is_empty() {
            return;
        }
        let at = pending[self.draws.below(pending.len() as u64) as usize];
        let ticket = self.tickets[at].ticket;
        if self.draws.below(4) == 0 {
            self.tickets[at].is_dropped = true;
            self.sim.client().cancel(ticket);
            return;
        }
        let recv_lens = [512, 524_289, 1 << 20, 2 << 20];
        let recv_len = recv_lens[self.draws.below(recv_lens.len() as u64) as usize];
        self.tickets[at].route_claimed = true;
        let claim = RouteClaim {
            instance: self.tickets[at].instance,
            flags: 0,
            recv_len,
            timeout: CALL_TIMEOUT,
            deadline: self.sim.now() + CALL_TIMEOUT,
        };
        self.sim.client().claim_route(ticket, claim);
    }

    fn disturb(&mut self) {
        match self.draws.below(8) {
            0 => self.sim.server().kill_connections(),
            1 if self.is_quic => {
                let delay = Duration::from_millis(self.draws.below(MAX_DELAY_MS));
                self.sim.server().delay_datagrams(delay);
            }
            2 if self.is_quic => self.sim.server().drop_datagrams(1),
            3 if self.is_quic => {
                let gap = FALLBACK_DELAY + Duration::from_millis(self.draws.below(MAX_DELAY_MS));
                self.sim.server().hold_datagrams(gap);
            }
            4 => self.sim.expire_delegation(),
            5 if self.is_quic => self.sim.server().reject_next_early_data(),
            6 => self.send_burst(),
            _ => self.answer_one_held(),
        }
    }

    /// Calls past the guest share of a connection that the server holds, then a Load beside them.
    fn send_burst(&mut self) {
        for _ in 0..BURST_CALLS {
            let ticket = self.add_ticket(TicketKind::Query);
            let name = TicketKind::Query.format_name(ticket);
            self.sim.server().script(&name, [Answer::Hold]);
            let mut request = build_call(&self.sim, WIRE_OP_QUERY, &name, CALL_TIMEOUT);
            request.instance = self.tickets.last().expect("added above").instance;
            self.sim
                .client()
                .call(self.sim.remote(), None, request, ticket);
        }
        let ticket = self.add_ticket(TicketKind::Load);
        self.sim.server().script("/", [Answer::ok(b"image")]);
        self.sim.client().load(self.sim.remote(), None, ticket);
    }

    fn answer_one_held(&mut self) {
        let Some(at) = (self.tickets.iter()).rposition(|ticket| ticket.endings == 0) else {
            return;
        };
        let name = self.tickets[at].name.clone();
        let answer = Answer::Ok {
            body: self.draw_text(),
            split: self.draw_split(),
            is_sized: self.draws.below(2) == 0,
        };
        self.sim.server().answer_held(&name, answer);
    }

    /// Reads the open streams until every stream open has its head or its deadline, cancels the streams the server keeps
    /// open, and waits past every deadline.
    fn finish(&mut self) {
        self.sim.server().delay_datagrams(Duration::ZERO);
        let opens_end_at = self.sim.now() + CALL_TIMEOUT;
        while self.sim.now() <= opens_end_at {
            let open: Vec<u64> = (self.tickets.iter())
                .filter(|ticket| ticket.is_open_stream())
                .map(|ticket| ticket.ticket)
                .collect();
            for ticket in open {
                self.sim.client().read_stream(ticket, FINAL_READ_LEN);
            }
            self.sim.advance(FINAL_READ_WAIT);
            self.collect();
        }
        for ticket in self
            .tickets
            .iter_mut()
            .filter(|ticket| ticket.is_open_stream() || ticket.is_unclaimed_route())
        {
            ticket.is_dropped = true;
            self.sim.client().cancel(ticket.ticket);
        }
        self.sim.advance(FINAL_WAIT);
        self.collect();
    }

    fn collect(&mut self) {
        for result in self.sim.take_results() {
            let Some(ticket) = self
                .tickets
                .iter_mut()
                .find(|ticket| ticket.ticket == result.ticket)
            else {
                continue;
            };
            match &result.payload {
                LoadPayload::Call(call) if call.flags & CQE_MORE != 0 => ticket.has_head = true,
                LoadPayload::Call(_) if ticket.kind == TicketKind::Load => {
                    ticket.route_endings += 1;
                }
                LoadPayload::Load(Ok(Fetched::App(app))) => {
                    ticket.has_route_payload = app.has_route_payload;
                    ticket.endings += 1;
                }
                _ => ticket.endings += 1,
            }
        }
    }

    fn check_endings(&mut self, seed: u64) {
        for at in 0..self.tickets.len() {
            let ticket = &self.tickets[at];
            let is_whole = ticket.endings == 1 || (ticket.is_dropped && ticket.endings == 0);
            let message = format!(
                "seed {seed}: ticket {} of {} ends {} times, head {}, dropped {}",
                ticket.ticket, ticket.name, ticket.endings, ticket.has_head, ticket.is_dropped
            );
            let is_action = ticket.kind == TicketKind::Action;
            let name = ticket.name.clone();
            let route_ok = !ticket.has_route_payload
                || (ticket.route_endings <= 1
                    && (!ticket.route_claimed || ticket.is_dropped || ticket.route_endings == 1));
            let route_message = format!(
                "seed {seed}: route of ticket {} ends {} times, claimed {}, dropped {}",
                ticket.ticket, ticket.route_endings, ticket.route_claimed, ticket.is_dropped
            );
            check_oracle(&mut self.sim, is_whole, &message);
            check_oracle(&mut self.sim, route_ok, &route_message);
            if is_action {
                check_handler_ran_at_most_once(&mut self.sim, &name);
            }
        }
    }

    fn add_ticket(&mut self, kind: TicketKind) -> u64 {
        let ticket = self.tickets.len() as u64 + 1;
        self.tickets.push(Ticket {
            ticket,
            name: kind.format_name(ticket),
            kind,
            instance: 1 + self.draws.below(2),
            is_dropped: false,
            has_head: false,
            has_route_payload: false,
            route_claimed: false,
            endings: 0,
            route_endings: 0,
        });
        ticket
    }

    fn draw_call_answer(&mut self) -> Answer {
        match self.draws.below(9) {
            0 | 1 => Answer::Ok {
                body: self.draw_body(),
                split: self.draw_split(),
                is_sized: true,
            },
            2 => Answer::Ok {
                body: self.draw_text(),
                split: self.draw_split(),
                is_sized: false,
            },
            3 => Answer::AppError {
                body: self.draw_body(),
            },
            4 => Answer::Gateway {
                code: GATEWAY_CODES[self.draws.below(GATEWAY_CODES.len() as u64) as usize],
                body_len_hint: HINTS[self.draws.below(HINTS.len() as u64) as usize],
            },
            5 => Answer::BusyReset {
                after_head: self.draws.below(2) == 0,
            },
            6 => Answer::Hold,
            7 => Answer::Kill {
                after_head: self.draws.below(2) == 0,
            },
            _ => Answer::ok(&self.draw_text()),
        }
    }

    fn draw_body(&mut self) -> Vec<u8> {
        if self.draws.below(2) == 0 {
            return self.draw_text();
        }
        let len = self.draws.below(MAX_BODY_LEN);
        (0..len).map(|_| self.draws.next_u64() as u8).collect()
    }

    /// Text of one to four bytes a character, so a split of the body can fall inside a character.
    fn draw_text(&mut self) -> Vec<u8> {
        let repeats = self.draws.below(MAX_BODY_LEN / TEXT.len() as u64) as usize;
        TEXT.repeat(repeats).into_bytes()
    }

    fn draw_split(&mut self) -> usize {
        SPLITS[self.draws.below(SPLITS.len() as u64) as usize]
    }
}

#[rustfmt::skip]
struct Ticket {
    ticket            : u64,
    name              : String,
    kind              : TicketKind,
    instance          : u64,
    /// Whether the scenario cancelled the request or dropped its instance, which leaves it without a result.
    is_dropped        : bool,
    has_head          : bool,
    has_route_payload : bool,
    route_claimed     : bool,
    /// The results without `CQE_MORE`, which end a request.
    endings           : u32,
    route_endings     : u32,
}

impl Ticket {
    fn is_open_stream(&self) -> bool {
        self.kind == TicketKind::Stream && self.has_head && self.endings == 0 && !self.is_dropped
    }

    fn is_unclaimed_route(&self) -> bool {
        self.has_route_payload && !self.route_claimed && self.route_endings == 0 && !self.is_dropped
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum TicketKind {
    Load,
    Symbols,
    Query,
    Action,
    Stream,
}

impl TicketKind {
    fn from_wire_op(wire_op: u8) -> Self {
        match wire_op {
            WIRE_OP_ACTION => Self::Action,
            WIRE_OP_STREAM => Self::Stream,
            _ => Self::Query,
        }
    }

    fn is_guest_request(self) -> bool {
        matches!(self, Self::Query | Self::Action | Self::Stream)
    }

    /// The name the server knows the request of `ticket` by, which every load and every symbol fetch shares.
    fn format_name(self, ticket: u64) -> String {
        match self {
            Self::Load => "/".to_owned(),
            Self::Symbols => format!("symbols/{SLUG}"),
            Self::Query => format!("/query/{ticket}"),
            Self::Action => format!("/action/{ticket}"),
            Self::Stream => format!("/stream/{ticket}"),
        }
    }
}
