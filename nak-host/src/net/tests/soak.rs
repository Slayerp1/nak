use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr};
use std::ops::Range;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use bytes::Bytes;

use nak_abi::queue::CQE_MORE;
use nak_abi::wire::{CONTENT_BYTES, WIRE_OP_ACTION, WIRE_OP_QUERY, WIRE_OP_STREAM};
use nakd::{BackendOptions, Reply, Router, SendError, Server, ServerLimits};

use super::*;

const SOAK_TIME: Duration = Duration::from_secs(1);
const DRAIN_WAIT: Duration = Duration::from_secs(30);
const STOP_WAIT: Duration = Duration::from_secs(15);
const CALL_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_IN_FLIGHT: usize = 160;
const RESULT_WAIT: Duration = Duration::from_millis(5);
const STREAM_PIECES: usize = 24;
const PIECE_BYTES: usize = 16 * 1024;
const READ_LENS: [u32; 4] = [1, 7, 4096, 64 * 1024];
const RECV_BYTES: u32 = 64;
const ORPHANS: u64 = 8;
const ORPHAN_HANDLER_TIME: Duration = Duration::from_millis(300);
const ORPHAN_INSTANCE: u64 = u64::MAX;
const SEED: u64 = 0x5EED;

// Catches a request that ends twice or does not end, an `ACTION` that runs twice, a stream that stalls while the guest
// reads it in pieces, and a network thread that does not stop while it keeps orphan actions, over real sockets of both
// transports with cancels, dropped instances and connections closed under the requests, to an embedded `Router` and to
// a `Router` behind a `nakd --upstream`
#[test]
#[ignore]
fn a_soak_over_loopback_ends_every_request_once_and_runs_every_action_at_most_once() {
    let image = counted_loop_image(1);
    let folder = create_folder("soak", &[("index.nak", &image)]);
    let runs = Arc::new(Mutex::new(HashMap::<Bytes, u32>::new()));
    let started_orphans = Arc::new(AtomicUsize::new(0));
    let router = build_router(&runs, &started_orphans);
    let embedded = LocalServer::start_with_router(&folder.path, &TEST_KEY, ServerLimits::default(), router);
    let backend = Server::start_backend(
        &BackendOptions::new("127.0.0.1:0"),
        build_router(&runs, &started_orphans),
    )
    .expect("a Router served as a backend");
    let backend_address = SocketAddr::from((Ipv4Addr::LOCALHOST, backend.port()));
    let gateway = LocalServer::start_with_upstream(
        &folder.path,
        &TEST_KEY,
        ServerLimits::default(),
        &backend_address.to_string(),
    );
    let mut seed = SEED;
    let mut next_ticket = 1;
    for server in [&embedded, &gateway] {
        let remote = server.parse_link("/");
        for transports in [Transports::QUIC_ONLY, Transports::TCP_ONLY] {
            let (net, loads) = connect_client(transports);
            let mut soak = Soak {
                net,
                loads,
                remote: remote.clone(),
                seed,
                tickets: HashMap::new(),
                next_ticket,
                instance: 1,
            };
            soak.run();
            soak.drain();
            seed = soak.seed;
            started_orphans.store(0, Ordering::SeqCst);
            let tickets = soak.next_ticket..soak.next_ticket + ORPHANS;
            next_ticket = tickets.end;
            stop_with_orphans(soak.net, &remote, tickets, &started_orphans);
        }
    }
    let runs = runs.lock().unwrap();
    let twice = runs.iter().find(|(_, count)| **count > 1);
    assert_eq!(twice, None, "an action ran more than once");
}

#[rustfmt::skip]
struct Soak {
    net         : NetClient,
    loads       : mpsc::Receiver<NetEvent>,
    remote      : RemoteAddress,
    seed        : u64,
    tickets     : HashMap<u64, Ticket>,
    next_ticket : u64,
    instance    : u64,
}

impl Soak {
    fn run(&mut self) {
        let ends_at = Instant::now() + SOAK_TIME;
        while Instant::now() < ends_at {
            if self.count_waiting() < MAX_IN_FLIGHT {
                self.take_step();
            }
            self.collect(RESULT_WAIT);
        }
    }

    fn drain(&mut self) {
        let ends_at = Instant::now() + DRAIN_WAIT;
        while self.count_waiting() > 0 {
            assert!(
                Instant::now() < ends_at,
                "{} requests did not end",
                self.count_waiting()
            );
            self.collect(RESULT_WAIT);
        }
        for (ticket, kept) in &self.tickets {
            let ends = if kept.is_stopped { 0..=1 } else { 1..=1 };
            assert!(
                ends.contains(&kept.endings),
                "ticket {ticket} ended {} times",
                kept.endings
            );
        }
    }

    fn take_step(&mut self) {
        match self.draw(10) {
            0..=3 => self.send(WIRE_OP_QUERY, "/q"),
            4 | 5 => self.send(WIRE_OP_ACTION, "/a"),
            6 => self.send(WIRE_OP_STREAM, "/s"),
            7 => self.cancel_one(),
            8 => self.cancel_instance(),
            _ => self.net.close_connections(),
        }
    }

    fn send(&mut self, wire_op: u8, path: &str) {
        let ticket = self.next_ticket;
        self.next_ticket += 1;
        let request = CallRequest {
            wire_op,
            flags: 0,
            instance: self.instance,
            slug: String::new(),
            path: Bytes::copy_from_slice(path.as_bytes()),
            meta: Vec::new(),
            body: Bytes::copy_from_slice(&ticket.to_le_bytes()),
            content_type: 0,
            recv_len: if wire_op == WIRE_OP_STREAM {
                PIECE_BYTES as u32
            } else {
                RECV_BYTES
            },
            timeout: CALL_TIMEOUT,
            deadline: Instant::now() + CALL_TIMEOUT,
            takes_digest: false,
            renews_deadline: false,
        };
        self.net.call(&self.remote, None, request, ticket);
        let ticket_state = Ticket {
            instance: self.instance,
            is_stopped: false,
            endings: 0,
        };
        self.tickets.insert(ticket, ticket_state);
    }

    fn cancel_one(&mut self) {
        let mut waiting: Vec<u64> = (self.tickets.iter())
            .filter(|(_, kept)| kept.endings == 0 && !kept.is_stopped)
            .map(|(&ticket, _)| ticket)
            .collect();
        if waiting.is_empty() {
            return;
        }
        waiting.sort_unstable();
        let ticket = waiting[self.draw(waiting.len() as u64) as usize];
        self.net.cancel(ticket);
        self.tickets.get_mut(&ticket).expect("listed above").is_stopped = true;
    }

    fn cancel_instance(&mut self) {
        self.net.cancel_instance(self.instance);
        for kept in self.tickets.values_mut() {
            kept.is_stopped |= kept.instance == self.instance;
        }
        self.instance += 1;
    }

    fn collect(&mut self, wait: Duration) {
        let Ok(first) = self.loads.recv_timeout(wait) else {
            return;
        };
        let rest: Vec<NetEvent> = self.loads.try_iter().collect();
        for result in [first].into_iter().chain(rest) {
            let kept = (self.tickets.get_mut(&result.ticket))
                .unwrap_or_else(|| panic!("a result of ticket {} that was not sent", result.ticket));
            let NetEventKind::Call(call) = result.kind else {
                panic!("a call ends with the result of a call");
            };
            if call.flags & CQE_MORE == 0 {
                kept.endings += 1;
                continue;
            }
            if !kept.is_stopped {
                let max_len = READ_LENS[self.draw(READ_LENS.len() as u64) as usize];
                self.net.read_stream(result.ticket, max_len);
            }
        }
    }

    fn count_waiting(&self) -> usize {
        (self.tickets.values())
            .filter(|kept| kept.endings == 0 && !kept.is_stopped)
            .count()
    }

    fn draw(&mut self, bound: u64) -> u64 {
        self.seed = self.seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut mixed = self.seed;
        mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        (mixed ^ (mixed >> 31)) % bound
    }
}

struct Ticket {
    instance: u64,
    /// Whether the soak cancelled the request or dropped its instance, which leaves it without a result or with one.
    is_stopped: bool,
    endings: u32,
}

fn build_router(runs: &Arc<Mutex<HashMap<Bytes, u32>>>, started_orphans: &Arc<AtomicUsize>) -> Router {
    let counted = Arc::clone(runs);
    let counted_orphans = Arc::clone(runs);
    let started = Arc::clone(started_orphans);
    Router::new()
        .query("/q", |request| Ok(Reply::bytes(request.body().clone())))
        .action("/a", move |request| {
            *counted.lock().unwrap().entry(request.body().clone()).or_default() += 1;
            Ok(Reply::bytes(Bytes::new()))
        })
        .action("/orphan", move |request| {
            *counted_orphans
                .lock()
                .unwrap()
                .entry(request.body().clone())
                .or_default() += 1;
            started.fetch_add(1, Ordering::SeqCst);
            thread::sleep(ORPHAN_HANDLER_TIME);
            Ok(Reply::bytes(Bytes::new()))
        })
        .stream("/s", CONTENT_BYTES, |_, writer| {
            thread::spawn(move || {
                let piece = Bytes::from(vec![7u8; PIECE_BYTES]);
                for _ in 0..STREAM_PIECES {
                    loop {
                        match writer.try_send_chunk(piece.clone()) {
                            Ok(()) => break,
                            Err(SendError::Full(_) | SendError::Busy(_)) => thread::yield_now(),
                            Err(_) => return,
                        }
                    }
                }
            });
            Ok(())
        })
}

// Sends actions that the server holds, drops their instance so they stay as orphans, and drops the client, whose network
// thread stops once the orphans are answered
fn stop_with_orphans(net: NetClient, remote: &RemoteAddress, tickets: Range<u64>, started_orphans: &AtomicUsize) {
    for ticket in tickets {
        let request = CallRequest {
            wire_op: WIRE_OP_ACTION,
            flags: 0,
            instance: ORPHAN_INSTANCE,
            slug: String::new(),
            path: Bytes::from_static(b"/orphan"),
            meta: Vec::new(),
            body: Bytes::copy_from_slice(&ticket.to_le_bytes()),
            content_type: 0,
            recv_len: 0,
            timeout: CALL_TIMEOUT,
            deadline: Instant::now() + CALL_TIMEOUT,
            takes_digest: false,
            renews_deadline: false,
        };
        net.call(remote, None, request, ticket);
    }
    let ends_at = Instant::now() + STOP_WAIT;
    while started_orphans.load(Ordering::SeqCst) < ORPHANS as usize {
        assert!(Instant::now() < ends_at, "the orphan actions did not reach the server");
        thread::yield_now();
    }
    net.cancel_instance(ORPHAN_INSTANCE);
    let (stopped, has_stopped) = mpsc::channel();
    thread::spawn(move || {
        drop(net);
        let _ = stopped.send(());
    });
    assert!(
        has_stopped.recv_timeout(STOP_WAIT).is_ok(),
        "the network thread did not stop"
    );
}
