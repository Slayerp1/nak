use std::env;
use std::hint::black_box;
use std::time::Duration;

use nak_abi::wire::MAX_SQE_RECV_LEN;

use super::upstreams::UPSTREAM;
use super::*;
use crate::router::Reply as RouteReply;

const SAMPLES_VARIABLE: &str = "NAK_MEASURE_SAMPLES";
const DEFAULT_SAMPLES: usize = 10;
const TRANSPORTS: [(&str, Transport); 2] = [("QUIC", Transport::Quic), ("TCP", Transport::Tcp)];
const SMALL_QUERIES: usize = 10_000;
const STATIC_FILE_LEN: usize = 64 * 1024;
const STATIC_QUERIES: usize = 1_000;
const ACTION_BODY_LEN: usize = 1 << 20;
const ACTIONS: usize = 100;
const LARGE_REPLY_LEN: usize = MAX_SQE_RECV_LEN as usize;
const LARGE_REPLIES: usize = 10;
const NEW_CONNECTIONS: usize = 1_000;
const CLIENT_IPS: usize = 250;
const UPSTREAM_QUERIES: usize = 1_000;

#[test]
#[ignore]
fn measure_net_nakd_small_queries_to_a_route() {
    let router = Router::new().query("/small", |_| Ok(RouteReply::text("small")));
    let query = build_request(WIRE_OP_QUERY, b"", b"/small", b"", 0);
    let reply_len = build_reply(OUTCOME_OK, CONTENT_UTF8, 0, b"small").len();
    let mut harness = Harness::with_router(ServerLimits::default(), router);
    for (transport, kind) in TRANSPORTS {
        let mut conn = Conn::connect(&mut harness, kind, CLIENT);
        let name = format!("nakd small query to a route on an open connection, {transport}");
        measure(&name, "query", || {
            for _ in 0..SMALL_QUERIES {
                assert_eq!(conn.ask(&mut harness, &query, &Bytes::new()), reply_len);
            }
            SMALL_QUERIES as u64
        });
    }
}

#[test]
#[ignore]
fn measure_net_nakd_queries_of_a_64_kib_static_file() {
    let file: Vec<u8> = (0..STATIC_FILE_LEN).map(|index| index as u8).collect();
    let query = build_request(WIRE_OP_QUERY, b"", b"/asset.bin", b"", 0);
    let reply_len = build_unary_ok(&file).len();
    let mut harness = Harness::new();
    harness.dir.write("asset.bin", &file);
    for (transport, kind) in TRANSPORTS {
        let mut conn = Conn::connect(&mut harness, kind, CLIENT);
        let name = format!("nakd query of a 64 KiB static file on an open connection, {transport}");
        measure(&name, "query", || {
            for _ in 0..STATIC_QUERIES {
                assert_eq!(conn.ask(&mut harness, &query, &Bytes::new()), reply_len);
            }
            STATIC_QUERIES as u64
        });
    }
}

#[test]
#[ignore]
fn measure_net_nakd_actions_with_a_1_mib_body() {
    let router = Router::new().action("/upload", |_| Ok(RouteReply::text("stored")));
    let head = build_request(WIRE_OP_ACTION, b"", b"/upload", b"", ACTION_BODY_LEN as u32);
    let body = Bytes::from(vec![7u8; ACTION_BODY_LEN]);
    let reply_len = build_reply(OUTCOME_OK, CONTENT_UTF8, 0, b"stored").len();
    let mut harness = Harness::with_router(ServerLimits::default(), router);
    for (transport, kind) in TRANSPORTS {
        let mut conn = Conn::connect(&mut harness, kind, CLIENT);
        let name = format!("nakd action with a 1 MiB body on an open connection, {transport}");
        measure(&name, "action", || {
            for _ in 0..ACTIONS {
                assert_eq!(conn.ask(&mut harness, &head, &body), reply_len);
            }
            ACTIONS as u64
        });
    }
}

#[test]
#[ignore]
fn measure_net_nakd_router_replies_of_16_mib() {
    let large = Bytes::from(vec![7u8; LARGE_REPLY_LEN]);
    let router = Router::new().query("/large", move |_| Ok(RouteReply::bytes(large.clone())));
    let query = build_request(WIRE_OP_QUERY, b"", b"/large", b"", 0);
    let reply_len = RESPONSE_SIZE + LARGE_REPLY_LEN;
    let mut harness = Harness::with_router(ServerLimits::default(), router);
    for (transport, kind) in TRANSPORTS {
        let mut conn = Conn::connect(&mut harness, kind, CLIENT);
        let name = format!("nakd router reply of 16 MiB on an open connection, {transport}");
        measure(&name, "reply", || {
            for _ in 0..LARGE_REPLIES {
                assert_eq!(conn.ask(&mut harness, &query, &Bytes::new()), reply_len);
            }
            LARGE_REPLIES as u64
        });
    }
}

#[test]
#[ignore]
fn measure_net_nakd_new_connections_with_one_list_apps() {
    let list = build_request(WIRE_OP_LIST_APPS, b"", b"", b"", 0);
    let mut reference = Harness::new();
    let mut conn = Conn::connect(&mut reference, Transport::Tcp, CLIENT);
    let reply_len = conn.ask(&mut reference, &list, &Bytes::new());
    drop(conn);
    drop(reference);
    for (transport, kind) in TRANSPORTS {
        let name = format!("nakd new connection with one LIST_APPS, full handshake, {transport}");
        measure_timed_batch(&name, "connection", NEW_CONNECTIONS as u64, |samples| {
            (0..samples)
                .map(|_| {
                    let mut harness = Harness::new();
                    let started = Instant::now();
                    for index in 0..NEW_CONNECTIONS {
                        let mut conn = Conn::connect(&mut harness, kind, spread_client(index));
                        assert_eq!(conn.ask(&mut harness, &list, &Bytes::new()), reply_len);
                    }
                    started.elapsed()
                })
                .collect()
        });
    }
    let early = mark_early(list.clone());
    let name = "nakd new connection with one LIST_APPS, resumed in 0-RTT, QUIC";
    measure_timed_batch(name, "connection", NEW_CONNECTIONS as u64, |samples| {
        (0..samples)
            .map(|_| {
                let mut harness = Harness::new();
                let config = build_client_quic_config(None, Arc::new(SystemClock)).unwrap();
                let mut warm = Conn::Quic(harness.connect_quic(config.clone()));
                assert_eq!(warm.ask(&mut harness, &list, &Bytes::new()), reply_len);
                let started = Instant::now();
                for index in 0..NEW_CONNECTIONS {
                    // @INVARIANT Each resumption takes the ticket the one before it left, since the server sends one
                    // ticket per connection and the client spends it
                    let client = harness.start_quic_at(config.clone(), spread_client(index));
                    assert!(client.connection.has_0rtt());
                    let mut conn = Conn::Quic(client);
                    assert_eq!(conn.ask(&mut harness, &early, &Bytes::new()), reply_len);
                }
                started.elapsed()
            })
            .collect()
    });
}

#[test]
#[ignore]
fn measure_net_nakd_queries_through_an_upstream() {
    let query = build_request(WIRE_OP_QUERY, b"", b"/feed", b"", 0);
    let reply = build_reply(OUTCOME_OK, CONTENT_UTF8, 0, b"feed");
    for (transport, kind) in TRANSPORTS {
        let mut harness = Harness::with_upstreams(ServerLimits::default(), &[UPSTREAM]);
        let mut conn = Conn::connect(&mut harness, kind, CLIENT);
        let name = format!("nakd query through an upstream on an open connection, {transport}");
        measure(&name, "query", || {
            for _ in 0..UPSTREAM_QUERIES {
                let stream = conn.send(&mut harness, &query, &Bytes::new());
                let id = take_upstream(&mut harness);
                let mut forwarded = Vec::new();
                let state = harness
                    .core
                    .poll_upstream_bytes(id, &mut forwarded, harness.now);
                assert_eq!(state, UpstreamState::Open);
                let mut fed = 0;
                let len = conn.relay(&mut harness, stream, |harness| {
                    let step = harness.feed_upstream(id, &reply[fed..]);
                    fed += step;
                    step
                });
                assert_eq!(len, reply.len());
            }
            UPSTREAM_QUERIES as u64
        });
    }
}

/// Spreads the clients of a row over the addresses of `CLIENT_IPS` hosts, so the caps per IP stay out of the row.
fn spread_client(index: usize) -> SocketAddr {
    ipv4_client(
        (index % CLIENT_IPS) as u8 + 1,
        50_000 + (index / CLIENT_IPS) as u16,
    )
}

fn take_upstream(harness: &mut Harness) -> UpstreamId {
    loop {
        match harness.core.poll_ready_upstream(harness.now) {
            Some(UpstreamReady::Open { id, may_reuse, .. }) => {
                harness
                    .core
                    .handle_upstream_connected(id, may_reuse, harness.now);
                return id;
            }
            Some(UpstreamReady::Idle { .. } | UpstreamReady::Close(_)) => {}
            None => panic!("the request waits for an upstream socket"),
        }
    }
}

/// `run` returns the units of work it did. `NAK_MEASURE_SAMPLES=0` skips every run.
fn measure(name: &str, unit: &str, mut run: impl FnMut() -> u64) {
    let Some(samples) = prepare_samples(name) else {
        return;
    };
    let units = black_box(run());
    let times = (0..samples)
        .map(|_| {
            let started = Instant::now();
            black_box(run());
            started.elapsed()
        })
        .collect();
    report_times(name, unit, units, times);
}

/// `run` takes the count of samples and returns one time each, the first of them a warm-up that the report drops.
fn measure_timed_batch(
    name: &str,
    unit: &str,
    units: u64,
    run: impl FnOnce(usize) -> Vec<Duration>,
) {
    let Some(samples) = prepare_samples(name) else {
        return;
    };
    let mut times = run(samples + 1);
    times.remove(0);
    report_times(name, unit, units, times);
}

fn prepare_samples(name: &str) -> Option<usize> {
    if cfg!(debug_assertions) {
        panic!(
            "{name} is timing a debug build. Run the measure tests with `cargo test --profile measure`."
        );
    }
    let samples = read_sample_count();
    (samples > 0).then_some(samples)
}

fn report_times(name: &str, unit: &str, units: u64, mut times: Vec<Duration>) {
    let samples = times.len();
    times.sort_unstable();
    let best = times[0].as_secs_f64();
    let median = times[samples / 2].as_secs_f64();
    let rate = units as f64 / best;
    println!(
        "{name}: {:.3} ms best, {:.3} ms median, {:.3} ns per {unit}, {:.1} M {unit}s/s",
        best * 1e3,
        median * 1e3,
        1e9 / rate,
        rate / 1e6
    );
    println!(
        "{name}: {} {unit}s in {} runs",
        units * (samples as u64 + 1),
        samples + 1
    );
}

fn read_sample_count() -> usize {
    env::var(SAMPLES_VARIABLE).map_or(DEFAULT_SAMPLES, |value| {
        value
            .parse()
            .unwrap_or_else(|_| panic!("{SAMPLES_VARIABLE} must be a count, found {value:?}"))
    })
}

enum Conn {
    Quic(QuicClient),
    Tcp(TcpClient),
}

impl Conn {
    fn connect(harness: &mut Harness, transport: Transport, addr: SocketAddr) -> Self {
        match transport {
            Transport::Quic => {
                let config = build_client_quic_config(None, Arc::new(SystemClock)).unwrap();
                Self::Quic(harness.connect_quic_at(config, addr))
            }
            Transport::Tcp => Self::Tcp(harness.connect_tcp_at(addr).expect("TCP client admitted")),
        }
    }

    fn ask(&mut self, harness: &mut Harness, head: &[u8], body: &Bytes) -> usize {
        let stream = self.send(harness, head, body);
        self.read(harness, stream)
    }

    /// The bytes of a TCP body past the credit of the server go while `read` pumps the connection.
    fn send(&mut self, harness: &mut Harness, head: &[u8], body: &Bytes) -> SentStream {
        match self {
            Self::Quic(client) if body.is_empty() => {
                let stream = client.write(head, true);
                harness.pump_quic(client);
                SentStream::Quic(stream)
            }
            Self::Quic(client) => {
                let stream = harness.send_quic(client, head, false);
                harness.write_quic(client, stream, body, true);
                SentStream::Quic(stream)
            }
            Self::Tcp(client) => {
                let mux = client.link.mux_mut();
                let stream = mux
                    .open_stream(head.to_vec(), MUX_FILE_INITIAL_CREDIT, body.is_empty())
                    .expect("the request opens a stream");
                if !body.is_empty() {
                    mux.send_data(stream, body.clone(), true);
                }
                harness.push_tcp(client);
                SentStream::Tcp(stream)
            }
        }
    }

    fn read(&mut self, harness: &mut Harness, stream: SentStream) -> usize {
        self.relay(harness, stream, |_| 0)
    }

    /// Runs `feed` before each pump, since the server takes the bytes of an upstream reply as the room of its socket
    /// opens, the head first and the body in a later turn. `feed` returns the count of bytes it gave.
    fn relay(
        &mut self,
        harness: &mut Harness,
        stream: SentStream,
        mut feed: impl FnMut(&mut Harness) -> usize,
    ) -> usize {
        let mut len = 0;
        match (self, stream) {
            (Self::Quic(client), SentStream::Quic(stream)) => {
                let mut chunk = Vec::new();
                loop {
                    let fed = feed(harness);
                    harness.pump_quic(client);
                    let is_done = client.drain_available(stream, &mut chunk);
                    len += chunk.len();
                    if is_done {
                        return len;
                    }
                    assert!(
                        fed > 0 || !chunk.is_empty(),
                        "the reply stalls at {len} bytes"
                    );
                    chunk.clear();
                }
            }
            (Self::Tcp(client), SentStream::Tcp(stream)) => loop {
                let fed = feed(harness);
                let events = harness.pump_tcp(client);
                assert!(!client.is_closed, "the server closes the connection");
                assert!(
                    fed > 0 || !events.is_empty(),
                    "the reply stalls at {len} bytes"
                );
                for event in events {
                    match event {
                        MuxEvent::Headers { stream_id, payload } if stream_id == stream => {
                            len += payload.len();
                        }
                        MuxEvent::Data { stream_id, payload } if stream_id == stream => {
                            client.link.mux_mut().on_bytes_consumed(
                                stream,
                                payload.len() as u32,
                                MUX_FILE_INITIAL_CREDIT,
                                false,
                                harness.now,
                            );
                            len += payload.len();
                        }
                        MuxEvent::Fin { stream_id } if stream_id == stream => return len,
                        _ => {}
                    }
                }
            },
            _ => unreachable!("a stream of the other transport"),
        }
    }
}

#[derive(Copy, Clone)]
enum SentStream {
    Quic(StreamId),
    Tcp(u32),
}
