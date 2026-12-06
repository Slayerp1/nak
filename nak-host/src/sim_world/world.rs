//! The whole `SimWorld`. The guest of `nak_sdk` and the guest of raw `Sqe`s share one origin of `SimNet`, so their calls
//! pass through the real Pass 0, `GuestNet`, network thread, transport and a scripted server. The open bugs of the
//! network half stay out of the draws, as in its own random scenario.

use std::collections::HashMap;
use std::time::Duration;

use nak_abi::frame::FRAME_OUTPUT_REQUEST_REDRAW;
use nak_abi::queue::{CQE_MORE, OP_QUERY, Sqe};
use nak_abi::wire::{
    TRANSPORT_ERR_BUSY, TRANSPORT_ERR_NO_NETWORK_ORIGIN, TRANSPORT_ERR_NOT_FOUND,
    TRANSPORT_ERR_OUT_OF_MEMORY, TRANSPORT_ERR_OVERSIZED, TRANSPORT_ERR_QUIC_UNAVAILABLE,
};
use nak_sdk::net::{Action, Query, Stream};
use nak_transport::{KEEP_ALIVE_INTERVAL, Transport};

use super::guest::{RawGuest, SdkGuest};
use super::lock_sdk_statics;
use super::network::{Answer, SimNet, SplitMix64};
use super::oracles::{WORK_WITHOUT_WAKE, check_held_bytes, check_text};
use crate::net::LoadPayload;
use crate::view::CallOrigin;

const FRAMES: usize = 60;
const QUERIES: usize = 4;
const ACTIONS: usize = 2;
const FRAME: Duration = Duration::from_millis(16);
const RAW_RECV_LEN: u32 = 4096;
const SPLITS: [usize; 4] = [1, 3, 1000, 64 * 1024];
const TEXTS: [&str; 4] = ["", "a", "héllo 日本語", "🦀 crab and plain text"];
const GATEWAY_CODES: [u32; 6] = [
    TRANSPORT_ERR_BUSY,
    TRANSPORT_ERR_OVERSIZED,
    TRANSPORT_ERR_NOT_FOUND,
    TRANSPORT_ERR_NO_NETWORK_ORIGIN,
    TRANSPORT_ERR_OUT_OF_MEMORY,
    TRANSPORT_ERR_QUIC_UNAVAILABLE,
];

/// The panic of an `ACTION` whose handler ran more than once for one send.
pub(super) const ACTION_RAN_TWICE: &str = "an Action ran its handler more than once for one send";
/// The panic of a request whose last result reached its guest twice.
pub(super) const REQUEST_ENDED_TWICE: &str = "a request ended twice";

/// Runs the whole world of `seed`, QUIC on even seeds and TCP on odd ones, and returns what the guests saw.
pub(super) fn run_world(seed: u64) -> Vec<String> {
    let _statics = lock_sdk_statics();
    let transport = if seed.is_multiple_of(2) {
        Transport::Quic
    } else {
        Transport::Tcp
    };
    let sim = SimNet::new(seed, transport);
    let origin = CallOrigin {
        net: sim.client().clone(),
        remote: sim.remote().clone(),
        pin: None,
        slug: String::from("app"),
    };
    let mut world = World {
        guest: SdkGuest::new(Some(origin.clone())),
        raw: RawGuest::new(Some(origin)),
        sim,
        draws: SplitMix64::new(seed),
        is_quic: transport == Transport::Quic,
        queries: (0..QUERIES).map(|_| Query::new()).collect(),
        actions: (0..ACTIONS).map(|_| Action::new()).collect(),
        stream: Stream::new(),
        sent_actions: Vec::new(),
        endings: HashMap::new(),
        raw_sends: 0,
        timestamp_us: 0,
        seen: Vec::new(),
    };
    for _ in 0..FRAMES {
        world.step();
    }
    world.seen
}

#[rustfmt::skip]
struct World {
    sim          : SimNet,
    guest        : SdkGuest,
    raw          : RawGuest,
    draws        : SplitMix64,
    is_quic      : bool,
    queries      : Vec<Query>,
    actions      : Vec<Action>,
    stream       : Stream,
    sent_actions : Vec<String>,
    endings      : HashMap<u64, u32>,
    raw_sends    : u64,
    timestamp_us : u64,
    seen         : Vec<String>,
}

impl World {
    fn step(&mut self) {
        let answer = self.draw_answer();
        self.sim.server().answer_unscripted(answer);
        if self.is_quic && self.draws.chance(5) {
            match self.draws.below(3) {
                0 => {
                    let delay = Duration::from_millis(self.draws.below(150));
                    self.sim.server().delay_datagrams(delay);
                }
                1 => {
                    let gap = Duration::from_millis(300 + self.draws.below(200));
                    self.sim.server().hold_datagrams(gap);
                }
                _ => self.sim.server().drop_datagrams(1),
            }
        }
        self.run_guest_frame();
        if self.draws.chance(20) {
            self.send_raw_query();
        }
        for completion in self.raw.take_completions() {
            self.seen.push(format!(
                "raw {} {}",
                completion.cqe.outcome,
                completion.body.len()
            ));
        }
        let step = if self.draws.chance(5) {
            KEEP_ALIVE_INTERVAL
        } else {
            FRAME
        };
        self.sim.advance(step);
        self.timestamp_us += step.as_micros() as u64;
        self.hand_out_results();
        check_held_bytes(&self.guest.net);
        let server = self.sim.server();
        for path in &self.sent_actions {
            assert!(
                server.count_handler_runs(path) <= 1,
                "{ACTION_RAN_TWICE}, {path}"
            );
        }
    }

    fn draw_answer(&mut self) -> Answer {
        let text = TEXTS[self.draws.pick(TEXTS.len())].as_bytes().to_vec();
        match self.draws.below(10) {
            0 => Answer::AppError { body: text },
            1 => Answer::Gateway {
                code: GATEWAY_CODES[self.draws.pick(GATEWAY_CODES.len())],
                body_len_hint: 0,
            },
            _ => Answer::Ok {
                body: text,
                split: SPLITS[self.draws.pick(SPLITS.len())],
                is_sized: self.draws.chance(50),
            },
        }
    }

    fn run_guest_frame(&mut self) {
        let paths: Vec<u64> = (0..QUERIES).map(|_| self.draws.below(3)).collect();
        let sends: Vec<bool> = (0..ACTIONS).map(|_| self.draws.chance(15)).collect();
        let Self {
            guest,
            queries,
            actions,
            stream,
            sent_actions,
            seen,
            sim,
            timestamp_us,
            ..
        } = self;
        let output = guest.run_frame(sim.now(), *timestamp_us, |ui| {
            for (at, query) in queries.iter_mut().enumerate() {
                query.fetch(ui, format_args!("/q{at}/{}", paths[at]));
                if let Some(data) = query.data() {
                    check_text(&data);
                }
            }
            for (at, action) in actions.iter_mut().enumerate() {
                if let Some(Ok(payload)) = action.take_completed() {
                    check_text(&payload);
                }
                if sends[at] {
                    let path = format!("/act/{}", sent_actions.len());
                    if action.send(ui, path.as_str(), b"body") {
                        sent_actions.push(path);
                    }
                }
            }
            stream.open(ui, "/feed");
            while let Some(chunk) = stream.next_chunk(ui) {
                check_text(&chunk);
                seen.push(format!("chunk {}", chunk.bytes().len()));
            }
        });
        if output.output_flags & FRAME_OUTPUT_REQUEST_REDRAW != 0 {
            assert!(output.wake_at_us != 0, "{WORK_WITHOUT_WAKE}, {output:?}");
        }
        for query in &self.queries {
            self.seen.push(format!("query {:?}", query.error()));
        }
    }

    fn send_raw_query(&mut self) {
        self.raw_sends += 1;
        let path = format!("/raw/{}", self.raw_sends);
        let sqe = Sqe {
            user_data: self.raw_sends,
            op: OP_QUERY,
            path_ptr: 1,
            path_len: path.len() as u32,
            recv_ptr: (self.raw_sends as u32) * RAW_RECV_LEN,
            recv_len: RAW_RECV_LEN,
            ..Sqe::default()
        };
        self.raw
            .submit(sqe, path.as_bytes(), &[], Vec::new(), self.sim.now());
    }

    fn hand_out_results(&mut self) {
        for result in self.sim.take_results() {
            let LoadPayload::Call(call) = result.payload else {
                continue;
            };
            if call.flags & CQE_MORE == 0 {
                let endings = self.endings.entry(result.ticket).or_default();
                *endings += 1;
                assert!(
                    *endings <= 1,
                    "{REQUEST_ENDED_TWICE}, ticket {}",
                    result.ticket
                );
            }
            if !self.guest.finish_call(result.ticket, call.clone()) {
                self.raw.finish_call(result.ticket, call);
            }
        }
    }
}
