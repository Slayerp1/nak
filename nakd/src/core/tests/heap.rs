use std::io;
use std::sync::Mutex;
use std::time::Duration;

use nak_abi::wire::{MAX_STREAM_CHUNK_LEN, MUX_MAX_DATA_PAYLOAD, WIRE_OP_STREAM};
use nak_transport::KEEP_ALIVE_INTERVAL;

use super::hostile::{drain_closed_quic, drain_server_flight, send_client_flight};
use super::memory::{count_parked_bodies, fill_memory_of_another_ip};
use super::upstreams::UPSTREAM;
use super::*;
use crate::counting_allocator::read_live_bytes;
use crate::limits::{OpenFileGuard, RouterJobSlot};
use crate::router::Reply as RouteReply;
use crate::stream::StreamWriter;

/// The bytes by which the uncounted part of one point may differ between the two sizes of a path.
const SLACK: usize = 4 * 1024;
/// The stream window of the QUIC client of `nak-transport`.
const QUIC_WINDOW: usize = MAX_STREAM_CHUNK_LEN as usize;
const PER_CONNECTION_BOUND: usize = 512 * 1024;
const PUSHES: usize = 16;

#[test]
fn a_static_file_to_a_slow_reader_leaves_an_uncounted_part_flat_in_the_size_of_the_file() {
    for transport in [Transport::Quic, Transport::Tcp] {
        assert_flat(
            &format!("static file {transport:?}"),
            [1 << 20, 4 << 20],
            1,
            |size, stop| run_static_file(transport, size, stop),
        );
    }
}

#[test]
fn an_upload_held_for_its_handler_leaves_an_uncounted_part_flat_in_the_size_of_the_body() {
    for transport in [Transport::Quic, Transport::Tcp] {
        assert_flat(
            &format!("upload {transport:?}"),
            [256 << 10, 1 << 20],
            1,
            |size, stop| run_upload(transport, size, stop),
        );
    }
}

#[test]
fn a_reply_read_to_its_last_byte_but_one_stays_counted_whole_up_to_64_kib_and_past_it() {
    for transport in [Transport::Quic, Transport::Tcp] {
        for sizes in [[16 << 10, RESPONSE_CHUNK_SIZE], [1 << 20, 4 << 20]] {
            assert_flat(&format!("reply {transport:?}"), sizes, 1, |size, stop| {
                run_reply(transport, size, stop)
            });
        }
    }
}

#[test]
fn a_stream_to_a_slow_reader_and_from_a_fast_producer_leaves_an_uncounted_part_flat() {
    for transport in [Transport::Quic, Transport::Tcp] {
        assert_flat(
            &format!("stream chunk {transport:?}"),
            [128 << 10, QUIC_WINDOW],
            1,
            |size, stop| run_stream_chunk(transport, size, stop),
        );
        assert_flat(
            &format!("stream burst {transport:?}"),
            [4 << 10, 28 << 10],
            1,
            |push_len, stop| run_stream_burst(transport, push_len, stop),
        );
    }
}

#[test]
fn a_request_held_at_each_gate_leaves_an_uncounted_part_flat_in_its_size() {
    for transport in [Transport::Quic, Transport::Tcp] {
        assert_flat(
            &format!("read gate {transport:?}"),
            [256 << 10, 1 << 20],
            1,
            |size, stop| run_read_gate(transport, size, stop),
        );
        assert_flat(
            &format!("open gate {transport:?}"),
            [64, MAX_ROUTE_LEN - 1],
            1,
            |route_len, stop| run_open_gate(transport, route_len, stop),
        );
        assert_flat(
            &format!("start gate {transport:?}"),
            [64 << 10, 1 << 20],
            1,
            |size, stop| run_start_gate(transport, size, stop),
        );
        assert_flat(
            &format!("socket gate {transport:?}"),
            [64 << 10, 1 << 20],
            1,
            |size, stop| run_socket_gate(transport, size, stop),
        );
        assert_flat(
            &format!("body gate {transport:?}"),
            [64 << 10, 1 << 20],
            1,
            |size, stop| run_body_gate(transport, size, stop),
        );
    }
}

#[test]
fn the_upstream_path_leaves_an_uncounted_part_flat_in_each_phase() {
    for transport in [Transport::Quic, Transport::Tcp] {
        assert_flat(
            &format!("upstream unsent, sent, answered, parked {transport:?}"),
            [1 << 20, 4 << 20],
            4,
            |size, stop| run_upstream_answer(transport, size, stop),
        );
        for leave in [Leave::Stop, Leave::Close] {
            assert_flat(
                &format!("upstream {leave:?} {transport:?}"),
                [64 << 10, 1 << 20],
                1,
                |size, stop| run_upstream_leave(transport, leave, size, stop),
            );
        }
    }
}

#[test]
fn a_client_that_stops_or_leaves_a_reply_leaves_an_uncounted_part_flat() {
    for transport in [Transport::Quic, Transport::Tcp] {
        for leave in [Leave::Stop, Leave::Close] {
            assert_flat(
                &format!("reply {leave:?} {transport:?}"),
                [1 << 20, 4 << 20],
                1,
                |size, stop| run_reply_leave(transport, leave, size, stop),
            );
        }
    }
}

#[test]
fn a_closed_quic_peer_keeps_its_unacked_chunks_counted_until_drained() {
    assert_flat(
        "closed QUIC peer",
        [2 * STATIC_CHUNK_SIZE, 8 * STATIC_CHUNK_SIZE],
        1,
        run_closed_peer,
    );
}

#[test]
fn a_connection_with_its_full_count_of_streams_fits_the_bound_of_512_kib() {
    for transport in [Transport::Quic, Transport::Tcp] {
        let cost = measure_connection(transport);
        let full = cost.warm + MUX_MAX_STREAMS * cost.stream;
        println!(
            "{transport:?}: a connection {} B, warm {} B, a stream {} B, warm with {MUX_MAX_STREAMS} streams {full} B",
            cost.cold, cost.warm, cost.stream
        );
        assert!(
            full <= PER_CONNECTION_BOUND,
            "{transport:?}: {full} B past {PER_CONNECTION_BOUND} B"
        );
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Stop {
    At(usize),
    End,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Leave {
    Stop,
    Close,
}

struct HeapMeter {
    baseline: isize,
    counted: isize,
}

impl HeapMeter {
    fn start(harness: &Harness) -> Self {
        Self {
            baseline: read_live_bytes(),
            counted: harness.core.shared().memory_used() as isize,
        }
    }

    /// Drops the clients first, so the part that the row reads is what the server holds.
    fn read_uncounted<C>(&self, harness: &Harness, clients: C) -> isize {
        drop(clients);
        let counted = harness.core.shared().memory_used() as isize - self.counted;
        read_live_bytes() - self.baseline - counted
    }
}

/// A TCP link gives back credit only on `read`, and keeps the streams that ended while it pumped for another reason.
enum Link {
    Quic(QuicClient),
    Tcp(TcpClient, Vec<u32>),
}

#[derive(Copy, Clone, Debug)]
enum Key {
    Quic(StreamId),
    Tcp(u32),
}

impl Link {
    /// A TCP connection carries one exchange of the largest frames first, so the buffers of its mux and its TLS
    /// session already hold the capacity that the largest frames need before a row reads a baseline.
    fn connect(harness: &mut Harness, transport: Transport) -> Self {
        match transport {
            Transport::Quic => Self::Quic(harness.connect_quic(build_quic_config())),
            Transport::Tcp => {
                let mut link = Self::Tcp(harness.connect_tcp(), Vec::new());
                let stream = link.send(harness, &build_warm_request());
                link.finish(harness, stream);
                link
            }
        }
    }

    fn send(&mut self, harness: &mut Harness, request: &[u8]) -> Key {
        match self {
            Self::Quic(client) => Key::Quic(harness.send_quic(client, request, true)),
            Self::Tcp(client, ended) => {
                let head =
                    RequestHeader::from_le_bytes(request[..REQUEST_SIZE].try_into().unwrap());
                let head_len = REQUEST_SIZE
                    + usize::from(head.slug_len)
                    + usize::from(head.path_len)
                    + usize::from(head.meta_len);
                let is_head_only = head_len == request.len();
                let mux = client.link.mux_mut();
                let stream = mux
                    .open_stream(
                        request[..head_len].to_vec(),
                        MUX_FILE_INITIAL_CREDIT,
                        is_head_only,
                    )
                    .unwrap();
                if !is_head_only {
                    mux.send_data(stream, Bytes::copy_from_slice(&request[head_len..]), true);
                }
                let mut rounds = 0;
                while harness.push_tcp(client) {
                    if take_tcp_discarding(harness, client, stream).1 {
                        ended.push(stream);
                    }
                    rounds += 1;
                    assert!(rounds < 10_000, "the request stalls");
                }
                Key::Tcp(stream)
            }
        }
    }

    /// Lets a TCP server read one small record last, as the next record of a connection does.
    fn settle(&mut self, harness: &mut Harness) {
        if let Self::Tcp(client, _) = self {
            settle_tcp(harness, client);
        }
    }

    fn pump(&mut self, harness: &mut Harness, key: Key) {
        match (self, key) {
            (Self::Quic(client), Key::Quic(_)) => harness.pump_quic(client),
            (Self::Tcp(client, ended), Key::Tcp(stream)) => {
                if take_tcp_discarding(harness, client, stream).1 {
                    ended.push(stream);
                }
            }
            _ => unreachable!("a key of the other transport"),
        }
    }

    fn read(&mut self, harness: &mut Harness, key: Key) -> bool {
        match (self, key) {
            (Self::Quic(client), Key::Quic(stream)) => {
                harness.pump_quic(client);
                read_quic_discarding(client, stream, usize::MAX).1
            }
            (Self::Tcp(client, ended), Key::Tcp(stream)) => {
                let is_end =
                    take_tcp_discarding(harness, client, stream).1 || ended.contains(&stream);
                consume_tcp(client, stream, harness.now);
                is_end
            }
            _ => unreachable!("a key of the other transport"),
        }
    }

    fn finish(&mut self, harness: &mut Harness, key: Key) {
        match (self, key) {
            (Self::Quic(client), Key::Quic(stream)) => finish_quic(harness, client, stream),
            (Self::Tcp(client, ended), Key::Tcp(stream)) => {
                if !ended.contains(&stream) {
                    finish_tcp(harness, client, stream);
                }
            }
            _ => unreachable!("a key of the other transport"),
        }
    }

    /// Returns the address of a QUIC client that closed.
    fn leave(&mut self, harness: &mut Harness, key: Key, leave: Leave) -> Option<SocketAddr> {
        match (self, key, leave) {
            (Self::Quic(client), Key::Quic(stream), Leave::Stop) => {
                let _ = client
                    .connection
                    .recv_stream(stream)
                    .stop(VarInt::from_u32(ERR_CANCELLED));
                harness.pump_quic(client);
                None
            }
            (Self::Quic(client), Key::Quic(_), Leave::Close) => {
                client
                    .connection
                    .close(harness.now, VarInt::from_u32(0), Bytes::new());
                harness.pump_quic(client);
                Some(client.addr)
            }
            (Self::Tcp(client, _), Key::Tcp(stream), Leave::Stop) => {
                client.link.mux_mut().stop_recv(stream, ERR_CANCELLED);
                harness.pump_tcp(client);
                None
            }
            (Self::Tcp(client, _), Key::Tcp(_), Leave::Close) => {
                harness.core.handle_tcp_eof(client.id, harness.now);
                None
            }
            _ => unreachable!("a key of the other transport"),
        }
    }
}

/// Runs `path` to its end at both sizes, then to each of its `points` at both sizes, and holds the uncounted part of
/// each point within `SLACK` across the sizes. The runs to the end come first, so a one-time allocation of the
/// thread falls outside the points.
fn assert_flat(
    name: &str,
    sizes: [usize; 2],
    points: usize,
    path: impl Fn(usize, Stop) -> Option<isize>,
) {
    for size in sizes {
        assert_eq!(path(size, Stop::End), None, "{name} at {size} B");
    }
    for point in 0..points {
        let [small, large] = sizes.map(|size| {
            path(size, Stop::At(point)).unwrap_or_else(|| panic!("{name} reaches point {point}"))
        });
        assert!(
            small.abs_diff(large) <= SLACK,
            "{name}, point {point}: {small} B uncounted at {} B and {large} B at {} B",
            sizes[0],
            sizes[1]
        );
    }
}

fn run_static_file(transport: Transport, size: usize, stop: Stop) -> Option<isize> {
    let mut harness = Harness::new();
    harness.dir.write("big.bin", &vec![0x42u8; size]);
    let request = build_request(WIRE_OP_QUERY, b"", b"/big.bin", b"", 0);
    match transport {
        Transport::Quic => {
            let mut client = harness.connect_quic(build_quic_config());
            let meter = HeapMeter::start(&harness);
            let stream = client.write(&request, true);
            harness.pump_quic(&mut client);
            if stop == Stop::At(0) {
                return Some(meter.read_uncounted(&harness, client));
            }
            finish_quic(&mut harness, &mut client, stream);
        }
        Transport::Tcp => {
            let Link::Tcp(mut client, _) = Link::connect(&mut harness, Transport::Tcp) else {
                unreachable!("a TCP link");
            };
            let meter = HeapMeter::start(&harness);
            let stream = open_tcp(&mut client, request, MUX_FILE_INITIAL_CREDIT);
            take_tcp_discarding(&mut harness, &mut client, stream);
            if stop == Stop::At(0) {
                settle_tcp(&mut harness, &mut client);
                return Some(meter.read_uncounted(&harness, client));
            }
            finish_tcp(&mut harness, &mut client, stream);
        }
    }
    assert_eq!(harness.core.shared().memory_used(), 0);
    None
}

fn run_upload(transport: Transport, size: usize, stop: Stop) -> Option<isize> {
    let router = Router::new().action("/sink", |_| Ok(RouteReply::text("ok")));
    let mut harness = Harness::with_router(ServerLimits::default(), router);
    let request = build_upload(WIRE_OP_ACTION, b"/sink", &vec![5u8; size]);
    harness.hold_jobs = true;
    let mut link = Link::connect(&mut harness, transport);
    let meter = HeapMeter::start(&harness);
    let stream = link.send(&mut harness, &request);
    assert_eq!(harness.core.jobs.pending.len(), 1);
    if stop == Stop::At(0) {
        link.settle(&mut harness);
        return Some(meter.read_uncounted(&harness, link));
    }
    harness.hold_jobs = false;
    link.finish(&mut harness, stream);
    assert_eq!(harness.core.shared().memory_used(), 0);
    None
}

fn run_reply(transport: Transport, size: usize, stop: Stop) -> Option<isize> {
    let router = Router::new().query("/reply", move |_| Ok(RouteReply::bytes(vec![7u8; size])));
    let mut harness = Harness::with_router(ServerLimits::default(), router);
    let request = build_request(WIRE_OP_QUERY, b"", b"/reply", b"", 0);
    match transport {
        Transport::Quic => {
            let mut client = harness.connect_quic(build_quic_config());
            let meter = HeapMeter::start(&harness);
            let stream = client.write(&request, true);
            let target = (RESPONSE_SIZE + size).saturating_sub(1 + QUIC_WINDOW);
            read_quic_up_to(&mut harness, &mut client, stream, target);
            if stop == Stop::At(0) {
                return Some(meter.read_uncounted(&harness, client));
            }
            finish_quic(&mut harness, &mut client, stream);
        }
        Transport::Tcp => {
            let Link::Tcp(mut client, _) = Link::connect(&mut harness, Transport::Tcp) else {
                unreachable!("a TCP link");
            };
            let meter = HeapMeter::start(&harness);
            let stream = open_tcp(&mut client, request, size as u32 - 1);
            take_tcp_discarding(&mut harness, &mut client, stream);
            if stop == Stop::At(0) {
                settle_tcp(&mut harness, &mut client);
                return Some(meter.read_uncounted(&harness, client));
            }
            finish_tcp(&mut harness, &mut client, stream);
        }
    }
    assert_eq!(harness.core.shared().memory_used(), 0);
    None
}

/// One chunk of `size` bytes that the client reads to its last byte but one.
fn run_stream_chunk(transport: Transport, size: usize, stop: Stop) -> Option<isize> {
    let (hub, mut harness) = build_hub();
    let request = build_request(WIRE_OP_STREAM, b"", b"/room", b"", 0);
    match transport {
        Transport::Quic => {
            let mut client = harness.connect_quic(build_quic_config());
            let meter = HeapMeter::start(&harness);
            let stream = client.write(&request, true);
            harness.pump_quic(&mut client);
            let writer = hub.lock().unwrap().pop().unwrap();
            assert_eq!(writer.try_send_chunk(vec![6u8; size]), Ok(()));
            deliver_stream_ready(&mut harness);
            let target = (RESPONSE_SIZE + size).saturating_sub(1 + QUIC_WINDOW);
            read_quic_up_to(&mut harness, &mut client, stream, target);
            if stop == Stop::At(0) {
                return Some(meter.read_uncounted(&harness, (client, writer)));
            }
            drop(writer);
            finish_quic(&mut harness, &mut client, stream);
        }
        Transport::Tcp => {
            let Link::Tcp(mut client, _) = Link::connect(&mut harness, Transport::Tcp) else {
                unreachable!("a TCP link");
            };
            let meter = HeapMeter::start(&harness);
            let stream = open_tcp(&mut client, request, size as u32 - 1);
            take_tcp_discarding(&mut harness, &mut client, stream);
            let writer = hub.lock().unwrap().pop().unwrap();
            assert_eq!(writer.try_send_chunk(vec![6u8; size]), Ok(()));
            deliver_stream_ready(&mut harness);
            take_tcp_discarding(&mut harness, &mut client, stream);
            if stop == Stop::At(0) {
                settle_tcp(&mut harness, &mut client);
                return Some(meter.read_uncounted(&harness, (client, writer)));
            }
            drop(writer);
            finish_tcp(&mut harness, &mut client, stream);
        }
    }
    assert_eq!(harness.core.shared().memory_used(), 0);
    None
}

/// A burst of `PUSHES` pushes of `push_len` bytes behind a stream whose window the client holds full.
fn run_stream_burst(transport: Transport, push_len: usize, stop: Stop) -> Option<isize> {
    let (hub, mut harness) = build_hub();
    let request = build_request(WIRE_OP_STREAM, b"", b"/room", b"", 0);
    let mut link = Link::connect(&mut harness, transport);
    let meter = HeapMeter::start(&harness);
    let stream = match &mut link {
        Link::Quic(client) => {
            let stream = client.write(&request, true);
            harness.pump_quic(client);
            Key::Quic(stream)
        }
        Link::Tcp(client, _) => {
            let stream = open_tcp(client, request, 0);
            take_tcp_discarding(&mut harness, client, stream);
            Key::Tcp(stream)
        }
    };
    let writer = hub.lock().unwrap().pop().unwrap();
    if let Link::Quic(client) = &mut link {
        assert_eq!(writer.try_send_chunk(vec![1u8; QUIC_WINDOW]), Ok(()));
        deliver_stream_ready(&mut harness);
        harness.pump_quic(client);
    }
    for _ in 0..PUSHES {
        assert_eq!(writer.try_send_chunk(vec![2u8; push_len]), Ok(()));
        deliver_stream_ready(&mut harness);
        link.pump(&mut harness, stream);
    }
    if stop == Stop::At(0) {
        link.settle(&mut harness);
        return Some(meter.read_uncounted(&harness, (link, writer)));
    }
    drop(writer);
    link.finish(&mut harness, stream);
    assert_eq!(harness.core.shared().memory_used(), 0);
    None
}

/// The next chunk of a file waits at the read gate, which a full share of another IP closes after the open.
fn run_read_gate(transport: Transport, size: usize, stop: Stop) -> Option<isize> {
    let mut harness = Harness::new();
    harness.dir.write("big.bin", &vec![0x42u8; size]);
    let request = build_request(WIRE_OP_QUERY, b"", b"/big.bin", b"", 0);
    let mut link = Link::connect(&mut harness, transport);
    let meter = HeapMeter::start(&harness);
    harness.hold_jobs = true;
    let stream = link.send(&mut harness, &request);
    let Some(Job::Disk(open)) = harness.core.poll_job() else {
        panic!("the query opens its file");
    };
    let completion = open.execute(&harness.configs.static_dir);
    let filler = fill_memory_of_another_ip(&harness, 0);
    harness.core.handle_completion(completion, harness.now);
    link.pump(&mut harness, stream);
    let is_paused = |exchange: &Exchange| matches!(exchange.body_flow, BodyFlow::PausedRead(..));
    let is_held = match stream {
        Key::Quic(id) => harness
            .core
            .quic
            .values()
            .any(|peer| peer.exchanges.get(&id).is_some_and(is_paused)),
        Key::Tcp(id) => harness
            .core
            .tcp
            .values()
            .any(|peer| peer.exchanges.get(&id).is_some_and(is_paused)),
    };
    assert!(is_held);
    if stop == Stop::At(0) {
        link.settle(&mut harness);
        return Some(meter.read_uncounted(&harness, link));
    }
    drop(filler);
    harness.hold_jobs = false;
    harness.core.resume_memory_paused(harness.now);
    link.finish(&mut harness, stream);
    assert_eq!(harness.core.shared().memory_used(), 0);
    None
}

fn run_open_gate(transport: Transport, route_len: usize, stop: Stop) -> Option<isize> {
    let mut harness = Harness::new();
    let route = [b"/".as_slice(), &vec![b'w'; route_len - 1]].concat();
    let request = build_request(WIRE_OP_QUERY, b"", &route, b"", 0);
    let mut link = Link::connect(&mut harness, transport);
    let slots: Vec<OpenFileGuard> =
        std::iter::from_fn(|| harness.core.shared().try_acquire_file(None).ok()).collect();
    let meter = HeapMeter::start(&harness);
    let stream = link.send(&mut harness, &request);
    assert!(harness.core.jobs.pending.is_empty());
    if stop == Stop::At(0) {
        link.settle(&mut harness);
        return Some(meter.read_uncounted(&harness, link));
    }
    drop(slots);
    harness.core.resume_memory_paused(harness.now);
    link.finish(&mut harness, stream);
    assert_eq!(harness.core.shared().memory_used(), 0);
    None
}

fn run_start_gate(transport: Transport, size: usize, stop: Stop) -> Option<isize> {
    let router = Router::new().action("/sink", |_| Ok(RouteReply::text("ok")));
    let mut harness = Harness::with_router(ServerLimits::default(), router);
    let request = build_upload(WIRE_OP_ACTION, b"/sink", &vec![5u8; size]);
    let mut link = Link::connect(&mut harness, transport);
    let slots: Vec<RouterJobSlot> = std::iter::from_fn(|| {
        harness
            .core
            .shared()
            .try_acquire_router_job(None, STATIC_CHUNK_SIZE)
            .ok()
    })
    .collect();
    let meter = HeapMeter::start(&harness);
    let stream = link.send(&mut harness, &request);
    assert!(harness.core.jobs.pending.is_empty());
    if stop == Stop::At(0) {
        link.settle(&mut harness);
        return Some(meter.read_uncounted(&harness, link));
    }
    drop(slots);
    harness.core.resume_memory_paused(harness.now);
    link.finish(&mut harness, stream);
    assert_eq!(harness.core.shared().memory_used(), 0);
    None
}

fn run_socket_gate(transport: Transport, size: usize, stop: Stop) -> Option<isize> {
    let mut harness = Harness::with_upstreams(ServerLimits::default(), &[UPSTREAM]);
    let request = build_upload(WIRE_OP_ACTION, b"/sink", &vec![5u8; size]);
    let mut link = Link::connect(&mut harness, transport);
    let slots: Vec<UpstreamSlot> = std::iter::from_fn(|| {
        match harness
            .core
            .shared()
            .try_acquire_upstream_socket(None, false)
        {
            SocketAcquire::Acquired(slot) => Some(slot),
            _ => None,
        }
    })
    .collect();
    let meter = HeapMeter::start(&harness);
    let stream = link.send(&mut harness, &request);
    assert!(harness.core.jobs.upstreams.conns.is_empty());
    if stop == Stop::At(0) {
        link.settle(&mut harness);
        return Some(meter.read_uncounted(&harness, link));
    }
    drop(slots);
    harness.core.resume_memory_paused(harness.now);
    let id = harness.dial_upstream();
    harness
        .core
        .poll_upstream_bytes(id, &mut io::sink(), harness.now);
    harness.feed_upstream(id, &build_unary_ok(b""));
    link.finish(&mut harness, stream);
    assert_eq!(harness.core.shared().memory_used(), 0);
    None
}

/// An upload of `size` bytes parked at the gate of bodies, read while the client holds its stream window full. The
/// counter stays under the cap, so the credit of a TCP connection does not pause.
fn run_body_gate(transport: Transport, size: usize, stop: Stop) -> Option<isize> {
    let router = Router::new().action("/sink", |_| Ok(RouteReply::text("ok")));
    let mut harness = Harness::with_router(ServerLimits::default(), router);
    let request = build_upload(WIRE_OP_ACTION, b"/sink", &vec![5u8; size]);
    let mut link = Link::connect(&mut harness, transport);
    let filler = fill_memory_of_another_ip(&harness, size / 2);
    let meter = HeapMeter::start(&harness);
    let (stream, sent) = match &mut link {
        Link::Quic(client) => {
            let stream = client.connection.streams().open(Dir::Bi).unwrap();
            let mut sent = 0;
            for _ in 0..PUSHES {
                let mut send = client.connection.send_stream(stream);
                sent += send.write(&request[sent..]).unwrap_or(0);
                harness.pump_quic(client);
            }
            assert!(sent < request.len());
            (Key::Quic(stream), sent)
        }
        Link::Tcp(..) => (link.send(&mut harness, &request), request.len()),
    };
    assert_eq!(count_parked_bodies(&harness), 1);
    if stop == Stop::At(0) {
        link.settle(&mut harness);
        return Some(meter.read_uncounted(&harness, link));
    }
    drop(filler);
    harness.core.resume_memory_paused(harness.now);
    if let (Link::Quic(client), Key::Quic(id)) = (&mut link, stream) {
        harness.write_quic(client, id, &request[sent..], true);
    }
    link.finish(&mut harness, stream);
    assert_eq!(harness.core.shared().memory_used(), 0);
    None
}

/// An upstream action with a body and a reply of `size` bytes each, read before the dial, after the write, after the
/// head and parked on a client that holds its window full.
fn run_upstream_answer(transport: Transport, size: usize, stop: Stop) -> Option<isize> {
    let mut harness = Harness::with_upstreams(ServerLimits::default(), &[UPSTREAM]);
    let request = build_upload(WIRE_OP_ACTION, b"/feed", &vec![5u8; size]);
    let reply = build_unary_ok(&vec![9u8; size]);
    let mut link = Link::connect(&mut harness, transport);
    let meter = HeapMeter::start(&harness);
    let stream = link.send(&mut harness, &request);
    if stop == Stop::At(0) {
        link.settle(&mut harness);
        return Some(meter.read_uncounted(&harness, link));
    }
    let id = harness.dial_upstream();
    let state = harness
        .core
        .poll_upstream_bytes(id, &mut io::sink(), harness.now);
    assert_eq!(state, UpstreamState::Open);
    if stop == Stop::At(1) {
        link.settle(&mut harness);
        return Some(meter.read_uncounted(&harness, link));
    }
    let mut fed = harness.feed_upstream(id, &reply[..RESPONSE_SIZE]);
    if stop == Stop::At(2) {
        link.settle(&mut harness);
        return Some(meter.read_uncounted(&harness, link));
    }
    loop {
        let step = harness.feed_upstream(id, &reply[fed..]);
        fed += step;
        link.pump(&mut harness, stream);
        if step == 0 {
            break;
        }
    }
    assert!(fed < reply.len());
    if stop == Stop::At(3) {
        link.settle(&mut harness);
        return Some(meter.read_uncounted(&harness, link));
    }
    let mut rounds = 0;
    let mut is_end = false;
    while fed < reply.len() {
        fed += harness.feed_upstream(id, &reply[fed..]);
        is_end |= link.read(&mut harness, stream);
        rounds += 1;
        assert!(rounds < 10_000, "the reply stalls at {fed} bytes");
    }
    if !is_end {
        link.finish(&mut harness, stream);
    }
    assert_eq!(harness.core.shared().memory_used(), 0);
    None
}

fn run_upstream_leave(
    transport: Transport,
    leave: Leave,
    size: usize,
    stop: Stop,
) -> Option<isize> {
    let mut harness = Harness::with_upstreams(ServerLimits::default(), &[UPSTREAM]);
    let request = build_upload(WIRE_OP_ACTION, b"/feed", &vec![5u8; size]);
    let mut link = Link::connect(&mut harness, transport);
    let meter = HeapMeter::start(&harness);
    let stream = link.send(&mut harness, &request);
    let id = harness.dial_upstream();
    harness
        .core
        .poll_upstream_bytes(id, &mut io::sink(), harness.now);
    let addr = link.leave(&mut harness, stream, leave);
    let expected = match leave {
        Leave::Stop => ConnPhase::Stopped(VarInt::from_u32(ERR_CANCELLED)),
        Leave::Close => ConnPhase::Orphaned,
    };
    assert_eq!(harness.core.jobs.upstreams.conns[&id].phase, expected);
    if stop == Stop::At(0) {
        link.settle(&mut harness);
        return Some(meter.read_uncounted(&harness, link));
    }
    harness.feed_upstream(id, &build_unary_ok(b""));
    assert!(harness.core.jobs.upstreams.conns.is_empty());
    link.pump(&mut harness, stream);
    if let Some(addr) = addr {
        drain_closed_quic(&mut harness, &[addr]);
    }
    assert_eq!(harness.core.shared().memory_used(), 0);
    None
}

fn run_reply_leave(transport: Transport, leave: Leave, size: usize, stop: Stop) -> Option<isize> {
    let router = Router::new().query("/reply", move |_| Ok(RouteReply::bytes(vec![7u8; size])));
    let mut harness = Harness::with_router(ServerLimits::default(), router);
    let request = build_request(WIRE_OP_QUERY, b"", b"/reply", b"", 0);
    let mut link = Link::connect(&mut harness, transport);
    let meter = HeapMeter::start(&harness);
    let stream = link.send(&mut harness, &request);
    let addr = link.leave(&mut harness, stream, leave);
    if stop == Stop::At(0) {
        link.settle(&mut harness);
        return Some(meter.read_uncounted(&harness, link));
    }
    link.pump(&mut harness, stream);
    if let Some(addr) = addr {
        drain_closed_quic(&mut harness, &[addr]);
    }
    assert_eq!(harness.core.shared().memory_used(), 0);
    None
}

/// A file of `size` bytes inside the window of a client whose ACKs do not reach the server, closed by the client.
fn run_closed_peer(size: usize, stop: Stop) -> Option<isize> {
    let mut harness = Harness::new();
    harness.dir.write("chunks.bin", &vec![0x42u8; size]);
    let request = build_request(WIRE_OP_QUERY, b"", b"/chunks.bin", b"", 0);
    let mut client = harness.connect_quic(build_quic_config());
    let addr = client.addr;
    let meter = HeapMeter::start(&harness);
    client.write(&request, true);
    send_client_flight(&mut harness.core, &mut client, harness.now);
    harness.drain_jobs();
    drop(drain_server_flight(&mut harness.core, harness.now));
    client
        .connection
        .close(harness.now, VarInt::from_u32(0), Bytes::new());
    send_client_flight(&mut harness.core, &mut client, harness.now);
    assert!(
        harness
            .core
            .quic
            .values()
            .all(|peer| peer.connection.is_closed())
    );
    if stop == Stop::At(0) {
        return Some(meter.read_uncounted(&harness, client));
    }
    drain_closed_quic(&mut harness, &[addr]);
    assert_eq!(harness.core.shared().memory_used(), 0);
    None
}

/// The uncounted bytes of a connection before a byte of a client, of a connection that carried the largest frames, and
/// of one stream among `MUX_MAX_STREAMS` that each wait at the router gate with an empty body.
fn measure_connection(transport: Transport) -> ConnectionCost {
    let router = Router::new().query("/wait", |_| Ok(RouteReply::text("ok")));
    let mut harness = Harness::with_router(ServerLimits::default(), router);
    let request = build_request(WIRE_OP_QUERY, b"", b"/wait", b"", 0);
    let slots: Vec<RouterJobSlot> = std::iter::from_fn(|| {
        harness
            .core
            .shared()
            .try_acquire_router_job(None, STATIC_CHUNK_SIZE)
            .ok()
    })
    .collect();
    let connect_cold = |harness: &mut Harness| match transport {
        Transport::Quic => Link::Quic(harness.connect_quic(build_quic_config())),
        Transport::Tcp => Link::Tcp(harness.connect_tcp(), Vec::new()),
    };
    drop(Link::connect(&mut harness, transport));
    let meter = HeapMeter::start(&harness);
    let link = connect_cold(&mut harness);
    let cold = meter.read_uncounted(&harness, link);
    let meter = HeapMeter::start(&harness);
    let mut link = Link::connect(&mut harness, transport);
    link.settle(&mut harness);
    let warm = meter.read_uncounted(&harness, link);
    let mut link = connect_cold(&mut harness);
    let meter = HeapMeter::start(&harness);
    for _ in 0..MUX_MAX_STREAMS {
        link.send(&mut harness, &request);
    }
    assert!(harness.core.jobs.pending.is_empty());
    link.settle(&mut harness);
    let streams = meter.read_uncounted(&harness, link);
    drop(slots);
    ConnectionCost {
        cold: cold as usize,
        warm: warm as usize,
        stream: streams as usize / MUX_MAX_STREAMS,
    }
}

struct ConnectionCost {
    cold: usize,
    warm: usize,
    stream: usize,
}

/// An action of the largest head and a body of four of the largest frames, to a route that the app `hello` lacks.
fn build_warm_request() -> Vec<u8> {
    let route = [b"/".as_slice(), &vec![b'w'; MAX_ROUTE_LEN - 1]].concat();
    let meta = build_meta(b"warm", &vec![b'm'; MAX_SQE_META_LEN - 8]);
    let body = vec![3u8; 4 * MUX_MAX_DATA_PAYLOAD as usize];
    let head = build_request(WIRE_OP_ACTION, b"hello", &route, &meta, body.len() as u32);
    [head, body].concat()
}

fn build_quic_config() -> ClientConfig {
    build_client_quic_config(None, Arc::new(SystemClock)).unwrap()
}

fn build_hub() -> (Arc<Mutex<Vec<StreamWriter>>>, Harness) {
    let hub: Arc<Mutex<Vec<StreamWriter>>> = Arc::default();
    let room = hub.clone();
    let router = Router::new().stream("/room", CONTENT_BYTES, move |_, writer| {
        room.lock().unwrap().push(writer);
        Ok(())
    });
    (hub, Harness::with_router(ServerLimits::default(), router))
}

fn deliver_stream_ready(harness: &mut Harness) {
    let ready: Vec<Completion> = harness.ready_rx.try_iter().collect();
    for completion in ready {
        harness.core.handle_completion(completion, harness.now);
    }
}

fn open_tcp(client: &mut TcpClient, request: Vec<u8>, credit: u32) -> u32 {
    client
        .link
        .mux_mut()
        .open_stream(request, credit, true)
        .unwrap()
}

/// Reads `target` bytes of `stream` and drops them, so the window of the client ends `QUIC_WINDOW` bytes past them.
fn read_quic_up_to(
    harness: &mut Harness,
    client: &mut QuicClient,
    stream: StreamId,
    target: usize,
) {
    let mut read = 0;
    let mut rounds = 0;
    loop {
        harness.pump_quic(client);
        read += read_quic_discarding(client, stream, target - read).0;
        if read == target {
            break;
        }
        rounds += 1;
        assert!(rounds < 10_000, "the stream stalls at {read} bytes");
    }
    harness.pump_quic(client);
}

/// Reads at most `limit` bytes of `stream` and drops them, so the client holds only the bytes it left unread.
fn read_quic_discarding(client: &mut QuicClient, stream: StreamId, limit: usize) -> (usize, bool) {
    let mut read = 0;
    let mut is_fin = false;
    let mut recv = client.connection.recv_stream(stream);
    if let Ok(mut chunks) = recv.read(true) {
        while read < limit {
            match chunks.next(limit - read) {
                Ok(Some(chunk)) => read += chunk.bytes.len(),
                Ok(None) => {
                    is_fin = true;
                    break;
                }
                Err(_) => break,
            }
        }
        let _ = chunks.finalize();
    }
    (read, is_fin)
}

/// Counts the data bytes of `stream` that arrive and drops them, without the credit that a read gives back.
fn take_tcp_discarding(
    harness: &mut Harness,
    client: &mut TcpClient,
    stream: u32,
) -> (usize, bool) {
    let mut read = 0;
    let mut is_end = false;
    for event in harness.pump_tcp(client) {
        match event {
            MuxEvent::Data { stream_id, payload } if stream_id == stream => read += payload.len(),
            MuxEvent::Fin { stream_id } | MuxEvent::Reset { stream_id, .. }
                if stream_id == stream =>
            {
                is_end = true
            }
            _ => {}
        }
    }
    (read, is_end)
}

/// Sends one `PING`, so the TLS session of the server reads a small record last and holds the buffer of its next read
/// at the size that follows any record.
fn settle_tcp(harness: &mut Harness, client: &mut TcpClient) {
    let mux = client.link.mux_mut();
    mux.set_keep_alive(true, harness.now);
    mux.handle_timeout(harness.now + KEEP_ALIVE_INTERVAL)
        .unwrap();
    mux.set_keep_alive(false, harness.now);
    harness.push_tcp(client);
}

fn consume_tcp(client: &mut TcpClient, stream: u32, now: Instant) {
    client
        .link
        .mux_mut()
        .on_bytes_consumed(stream, u32::MAX, MUX_FILE_INITIAL_CREDIT, true, now);
}

fn finish_quic(harness: &mut Harness, client: &mut QuicClient, stream: StreamId) {
    let mut rounds = 0;
    loop {
        harness.pump_quic(client);
        if read_quic_discarding(client, stream, usize::MAX).1 {
            break;
        }
        rounds += 1;
        assert!(rounds < 10_000, "the stream does not end");
    }
    harness.now += Duration::from_millis(30);
    client.connection.handle_timeout(harness.now);
    harness.pump_quic(client);
}

fn finish_tcp(harness: &mut Harness, client: &mut TcpClient, stream: u32) {
    let mut rounds = 0;
    loop {
        consume_tcp(client, stream, harness.now);
        if take_tcp_discarding(harness, client, stream).1 {
            break;
        }
        rounds += 1;
        assert!(rounds < 10_000, "the stream does not end");
    }
}
