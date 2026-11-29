use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr};
use std::sync::mpsc;

use rustls::ClientConnection;
use rustls_pki_types::ServerName;

use nak_abi::wire::{
    CONTENT_BYTES, MUX_FILE_INITIAL_CREDIT, OUTCOME_GATEWAY_ERROR, ResponseHeader,
    TRANSPORT_ERR_UPSTREAM_UNAVAILABLE, WIRE_OP_ACTION, WIRE_OP_LIST_APPS, WIRE_OP_QUERY,
    WIRE_OP_STREAM,
};
use nak_transport::{
    Clock, IDLE_TIMEOUT, MuxEvent, TLS_MUX_SCRATCH_SIZE, TlsMux, build_client_tls_config,
};

use crate::limits::REJECTION_SUMMARY_INTERVAL;
use crate::router::{AppError, Reply};
use crate::startup::{KeyFiles, ServeOptions, ServerLimits};
use crate::test_support::{PUBLISHER_KEY, TempDir, build_image, build_request, build_test_sizing};

use super::*;

const ACCEPT_ERROR_CODE: i32 = 24;

#[test]
fn an_accept_error_pauses_the_listener_counts_the_pause_and_drains_the_backlog_at_expiry() {
    let (_dir, _keys, mut io_loop, addr) = start_test_loop("accept-pause");

    let _first = std::net::TcpStream::connect(addr).unwrap();
    let _second = std::net::TcpStream::connect(addr).unwrap();
    let mut events = Events::with_capacity(16);
    io_loop
        .poll
        .poll(&mut events, Some(Duration::from_secs(2)))
        .unwrap();
    assert!(
        events
            .iter()
            .any(|event| event.token() == Token(FIRST_LISTENER))
    );

    let started = Instant::now();
    io_loop.accept_from(0, started, TCP_ACCEPT_BUDGET, |_| {
        Err(io::Error::from_raw_os_error(ACCEPT_ERROR_CODE))
    });
    assert_eq!(io_loop.accept_paused_until, Some(started + RETRY_PAUSE));
    let now_secs = SystemClock.unix_secs().unwrap();
    let lines = io_loop
        .core
        .shared()
        .run_housekeeping(started + REJECTION_SUMMARY_INTERVAL, now_secs);
    let os_text = io::Error::from_raw_os_error(ACCEPT_ERROR_CODE).to_string();
    assert!(
        lines
            .iter()
            .any(|line| line.starts_with("TCP accept paused 1 time ") && line.ends_with(&os_text)),
        "{lines:?}"
    );
    assert_eq!(
        io_loop.find_next_deadline(started),
        Some(started + RETRY_PAUSE)
    );
    assert!(io_loop.links.is_empty());

    io_loop.resume_paused(started + Duration::from_millis(50));
    assert_eq!(io_loop.accept_paused_until, Some(started + RETRY_PAUSE));
    assert!(io_loop.links.is_empty());

    io_loop.resume_paused(started + RETRY_PAUSE);
    assert!(io_loop.accept_paused_until.is_none());
    assert_eq!(
        io_loop.find_next_deadline(started + RETRY_PAUSE),
        Some(started + RETRY_PAUSE)
    );
    io_loop.drain_accepts(started + RETRY_PAUSE);
    assert_eq!(io_loop.links.len(), 2);

    // Per-turn accept budget stops before WouldBlock, re-queues the listener, and drains the rest next turn
    let _third = std::net::TcpStream::connect(addr).unwrap();
    let _fourth = std::net::TcpStream::connect(addr).unwrap();
    while io_loop.links.len() < 3 {
        if io_loop.accept_from(0, started + RETRY_PAUSE, 1, TcpListener::accept) {
            io_loop.enqueue_listener(0);
        }
    }
    while io_loop.links.len() < 4 {
        io_loop.enqueue_listener(0);
        assert_eq!(
            io_loop.find_next_deadline(started + RETRY_PAUSE),
            Some(started + RETRY_PAUSE)
        );
        io_loop.drain_accepts(started + RETRY_PAUSE);
    }
    assert_eq!(io_loop.links.len(), 4);
}

#[test]
fn a_tcp_burst_past_the_read_budget_yields_between_turns_and_rearms_socket_readiness() {
    let (_dir, _keys, mut io_loop, addr) = start_test_loop("tcp-budget");
    let mut events = Events::with_capacity(16);
    let now = Instant::now();

    let (mut client_socket, mut client) =
        connect_handshaked_tcp(&mut io_loop, &mut events, addr, now);
    let mut scratch = vec![0; TLS_MUX_SCRATCH_SIZE];
    let mut rx_buf = [0u8; 16 * 1024];
    assert_eq!(io_loop.links.len(), 1);
    assert!(io_loop.ready_reads.is_empty());

    // Queue ~48 KiB of encrypted mux frames (within every OS's 64 KiB initial TCP window, above a 16 KiB test budget)
    let test_budget = 16 * 1024;
    for _ in 0..3 {
        let body = vec![b'x'; 16 * 1024];
        let payload = build_request(WIRE_OP_ACTION, b"", b"/post", b"", body.len() as u32);
        let stream = client
            .mux_mut()
            .open_stream(payload, MUX_FILE_INITIAL_CREDIT, false)
            .unwrap();
        client.mux_mut().send_data(stream, body.into(), true);
    }
    let mut burst = Vec::new();
    client.write_tls(&mut scratch, &mut burst).unwrap();
    assert!(burst.len() > 2 * test_budget);
    client_socket.set_nonblocking(false).unwrap();
    client_socket.write_all(&burst).unwrap();
    client_socket.set_nonblocking(true).unwrap();

    let mut peek_buf = vec![0u8; 2 * test_budget];
    while io_loop
        .links
        .values()
        .next()
        .unwrap()
        .socket
        .peek(&mut peek_buf)
        .unwrap_or(0)
        < 2 * test_budget
    {
        thread::yield_now();
    }

    // First turn stops at `test_budget` before `WouldBlock` and leaves the link scheduled with a zero-duration poll deadline
    step_io_loop_with_budget(&mut io_loop, &mut events, Instant::now(), test_budget);
    assert_eq!(io_loop.ready_reads.len(), 1);
    let check_now = Instant::now();
    assert_eq!(io_loop.find_next_deadline(check_now), Some(check_now));

    // Subsequent turns drain the socket to `WouldBlock` and clear `ready_reads`
    while !io_loop.ready_reads.is_empty() {
        while let Ok(len) = client_socket.read(&mut rx_buf) {
            if len == 0 {
                break;
            }
            client
                .feed_tls(&rx_buf[..len], Instant::now(), &mut Vec::new())
                .unwrap();
        }
        step_io_loop_with_budget(&mut io_loop, &mut events, Instant::now(), test_budget);
    }

    // A fresh request on the same socket wakes mio Poll again (verifying Windows `AFD_POLL` re-armed on `WouldBlock`)
    let list_stream = client
        .mux_mut()
        .open_stream(
            build_request(WIRE_OP_LIST_APPS, b"", b"", b"", 0),
            MUX_FILE_INITIAL_CREDIT,
            true,
        )
        .unwrap();
    client.write_tls(&mut scratch, &mut client_socket).unwrap();

    let mut saw_fin = false;
    while !saw_fin {
        step_io_loop_with_budget(&mut io_loop, &mut events, Instant::now(), TCP_READ_BUDGET);
        let mut decoded = Vec::new();
        while let Ok(len) = client_socket.read(&mut rx_buf) {
            if len == 0 {
                break;
            }
            client
                .feed_tls(&rx_buf[..len], Instant::now(), &mut decoded)
                .unwrap();
        }
        saw_fin = decoded
            .iter()
            .any(|event| matches!(event, MuxEvent::Fin { stream_id } if *stream_id == list_stream));
    }
}

#[test]
fn an_idle_timeout_closes_and_deregisters_the_expired_tcp_socket_without_touching_live_links() {
    let (_dir, _keys, mut io_loop, addr) = start_test_loop("tcp-idle");
    let mut events = Events::with_capacity(16);
    let t0 = Instant::now();

    let (mut expired, _expired_tls) = connect_handshaked_tcp(&mut io_loop, &mut events, addr, t0);
    assert_eq!(io_loop.links.len(), 1);

    let (_alive, _alive_tls) = connect_handshaked_tcp(
        &mut io_loop,
        &mut events,
        addr,
        t0 + Duration::from_secs(20),
    );
    assert_eq!(io_loop.links.len(), 2);

    let expired_at = t0 + IDLE_TIMEOUT;
    io_loop.core.handle_timeout(expired_at);
    io_loop.flush_links(expired_at);
    assert_eq!(io_loop.links.len(), 1);

    expired.set_nonblocking(false).unwrap();
    let mut probe = [0u8; 1];
    assert_eq!(expired.read(&mut probe).unwrap(), 0);
}

#[test]
fn paused_udp_ports_ignore_readable_events_sleep_until_retry_pause_and_resume_all_ports() {
    let (_dir, _keys, mut io_loop, _addr) = start_test_loop("udp-pause");
    let extra_socket =
        bind_udp(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0), false).unwrap();
    let extra_port =
        UdpPort::new(extra_socket, io_loop.poll.registry(), Token(FIRST_UDP + 1)).unwrap();
    io_loop.udp.push(extra_port);
    io_loop.udp_queued.push(false);

    let t0 = Instant::now();
    io_loop.enqueue_udp(1);
    io_loop.udp_paused_until = Some(t0 + RETRY_PAUSE);

    // Readable events on port 0 are ignored while paused, and queued port 1 sleeps until RETRY_PAUSE
    io_loop.serve_udp(0, true, false);
    assert!(!io_loop.udp_queued[0]);
    io_loop.drain_udp_reads(t0);
    assert!(io_loop.udp_queued[1]);
    assert_eq!(io_loop.find_next_deadline(t0), Some(t0 + RETRY_PAUSE));

    io_loop.resume_paused(t0 + Duration::from_millis(50));
    assert_eq!(io_loop.udp_paused_until, Some(t0 + RETRY_PAUSE));

    io_loop.resume_paused(t0 + RETRY_PAUSE);
    assert!(io_loop.udp_paused_until.is_none());
    assert!(io_loop.udp_queued[0] && io_loop.udp_queued[1]);
    assert_eq!(
        io_loop.find_next_deadline(t0 + RETRY_PAUSE),
        Some(t0 + RETRY_PAUSE)
    );
    io_loop.drain_udp_reads(t0 + RETRY_PAUSE);
    assert!(io_loop.ready_udp.is_empty());
}

#[test]
fn server_streams_multi_chunk_static_query_over_real_disk_pool_threads() {
    let dir = TempDir::create("disk-pool-e2e");
    dir.write("index.nak", &build_image(&PUBLISHER_KEY, None));
    let asset: Vec<u8> = (0..(256 * 1024)).map(|i| (i * 13 + 9) as u8).collect();
    dir.write("bundle.bin", &asset);
    let keys = TempDir::create("disk-pool-keys");
    let server = start_server(&dir, &keys, Router::new());
    let mut client = RealClient::connect(server.port());
    let received = client.ask(build_request(WIRE_OP_QUERY, b"", b"/bundle.bin", b"", 0));
    let head_size = size_of::<nak_abi::wire::ResponseHeader>();
    assert_eq!(&received[head_size..], &asset[..]);
}

#[test]
fn a_handler_that_panics_on_a_router_thread_answers_and_leaves_the_thread_serving_with_one_summary_line()
 {
    let dir = TempDir::create("router-panic");
    dir.write("index.nak", &build_image(&PUBLISHER_KEY, None));
    let keys = TempDir::create("router-panic-keys");
    let router = Router::new()
        .router_workers(1)
        .query("/boom", |_| -> Result<Reply, AppError> {
            panic!("boom on a router thread")
        })
        .query("/ok", |_| Ok(Reply::text("ok")));
    let server = start_server(&dir, &keys, router);
    let mut client = RealClient::connect(server.port());
    let head_size = size_of::<nak_abi::wire::ResponseHeader>();
    let boom = client.ask(build_request(WIRE_OP_QUERY, b"", b"/boom", b"", 0));
    let header =
        nak_abi::wire::ResponseHeader::from_le_bytes(boom[..head_size].try_into().unwrap());
    assert_eq!(
        (header.outcome, header.code),
        (OUTCOME_GATEWAY_ERROR, TRANSPORT_ERR_UPSTREAM_UNAVAILABLE)
    );
    let ok = client.ask(build_request(WIRE_OP_QUERY, b"", b"/ok", b"", 0));
    assert_eq!(&ok[head_size..], b"ok");
    let lines = server.shared.run_housekeeping(
        Instant::now() + REJECTION_SUMMARY_INTERVAL,
        SystemClock.unix_secs().unwrap(),
    );
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(
        lines[0].contains("handler panicked 1 time in last 60s, last: boom on a router thread at "),
        "{lines:?}"
    );
}

#[test]
fn a_hub_thread_pushes_into_an_open_stream_of_a_real_server_and_its_dropped_writer_ends_the_stream()
{
    let dir = TempDir::create("router-stream");
    dir.write("index.nak", &build_image(&PUBLISHER_KEY, None));
    let keys = TempDir::create("router-stream-keys");
    let (hub_tx, hub_rx) = mpsc::channel();
    let router =
        Router::new()
            .router_workers(1)
            .stream("/room", CONTENT_BYTES, move |_, writer| {
                let _ = hub_tx.send(writer);
                Ok(())
            });
    let server = start_server(&dir, &keys, router);
    let mut client = RealClient::connect(server.port());
    let stream = client.open(build_request(WIRE_OP_STREAM, b"", b"/room", b"", 0));
    let head = client.read_reply(stream, size_of::<ResponseHeader>());
    assert_eq!(
        ResponseHeader::from_le_bytes(head[..].try_into().unwrap()).body_len_hint,
        u32::MAX
    );

    let writer = hub_rx.recv().unwrap();
    assert_eq!(writer.try_send_chunk(&b"ab"[..]), Ok(()));
    assert_eq!(writer.try_send_msg(&b"c"[..]), Ok(()));
    drop(writer);
    assert_eq!(client.read_reply(stream, usize::MAX), b"ab   c");
}

#[test]
fn a_real_server_forwards_a_query_and_an_action_to_an_upstream_that_the_test_thread_accepts_and_answers()
 {
    let dir = TempDir::create("upstream-real");
    dir.write("index.nak", &build_image(&PUBLISHER_KEY, None));
    let keys = TempDir::create("upstream-real-keys");
    let listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let server = start_server_with_upstreams(&dir, &keys, Router::new(), vec![address]);
    assert!(
        server.notices()[0].contains("upstream sockets"),
        "{:?}",
        server.notices()
    );
    let mut client = RealClient::connect(server.port());
    let head_size = size_of::<ResponseHeader>();
    for (op, body) in [
        (WIRE_OP_QUERY, &b""[..]),
        (WIRE_OP_ACTION, &b"amount=7"[..]),
    ] {
        let request = [
            build_request(op, b"", b"/feed?x=1", b"", body.len() as u32),
            body.to_vec(),
        ]
        .concat();
        let stream = client.open(request);
        let (mut upstream, _) = listener.accept().unwrap();
        let mut header = [0u8; 16];
        upstream.read_exact(&mut header).unwrap();
        let header = nak_abi::wire::RequestHeader::from_le_bytes(&header);
        assert_eq!((header.wire_op, header.slug_len), (op, 0));
        let mut rest =
            vec![0; usize::from(header.path_len) + usize::from(header.meta_len) + body.len()];
        upstream.read_exact(&mut rest).unwrap();
        assert!(rest.starts_with(b"/feed?x=1"));
        assert!(rest.ends_with(&[b"nak-client-ip127.0.0.1".as_slice(), body].concat()));
        let reply = ResponseHeader {
            outcome: nak_abi::wire::OUTCOME_OK,
            reserved: 0,
            content_type: CONTENT_BYTES,
            code: 0,
            body_len_hint: 5,
        };
        upstream.write_all(&reply.to_le_bytes()).unwrap();
        upstream.write_all(b"fresh").unwrap();
        let received = client.read_reply(stream, usize::MAX);
        assert_eq!(&received[head_size..], b"fresh");
        assert_eq!(
            upstream.read(&mut [0; 1]).unwrap_err().kind(),
            ErrorKind::ConnectionReset,
            "nakd closes the socket with a reset"
        );
    }
}

#[test]
fn an_upstream_socket_locks_64_kib_of_kernel_buffer_in_each_direction() {
    let listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let socket =
        UpstreamSocket::dial(&UpstreamAddress::Ip(listener.local_addr().unwrap())).unwrap();
    let socket = match &socket {
        UpstreamSocket::Tcp(socket) => SockRef::from(socket),
        #[cfg(unix)]
        UpstreamSocket::Unix(_) => unreachable!("an IP address dials TCP"),
    };
    let sizes = (
        socket.recv_buffer_size().unwrap(),
        socket.send_buffer_size().unwrap(),
    );
    // Linux reports twice the size that was set, for its bookkeeping
    assert!(
        matches!(sizes, (65536, 65536) | (131072, 131072)),
        "{sizes:?}"
    );
}

fn start_server(dir: &TempDir, keys: &TempDir, router: Router) -> Server {
    start_server_with_upstreams(dir, keys, router, Vec::new())
}

fn start_server_with_upstreams(
    dir: &TempDir,
    keys: &TempDir,
    router: Router,
    upstreams: Vec<String>,
) -> Server {
    let options = ServeOptions {
        target: dir.path().to_owned(),
        binds: vec![IpAddr::V4(Ipv4Addr::LOCALHOST)],
        port: Some(0),
        keys: KeyFiles::Publisher(keys.write("publisher.key", &PUBLISHER_KEY)),
        limits: ServerLimits::default(),
        upstreams,
    };
    let site = Site::prepare(&options, SystemClock.unix_secs().unwrap()).unwrap();
    Server::start(&site, router).unwrap()
}

struct RealClient {
    socket: std::net::TcpStream,
    link: TlsMux,
    scratch: Vec<u8>,
}

impl RealClient {
    fn connect(port: u16) -> Self {
        let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
        let mut socket = std::net::TcpStream::connect(addr).unwrap();
        let tls_config = build_client_tls_config(None, Arc::new(SystemClock)).unwrap();
        let mut link = TlsMux::new(
            ClientConnection::new(tls_config, ServerName::try_from("127.0.0.1").unwrap()).unwrap(),
            Instant::now(),
        );
        let mut scratch = vec![0; TLS_MUX_SCRATCH_SIZE];
        let mut rx_buf = [0u8; 32 * 1024];
        while !link.is_ready() || link.has_unsent() {
            if link.has_unsent() {
                link.write_tls(&mut scratch, &mut socket).unwrap();
            }
            if !link.is_ready() {
                let len = socket.read(&mut rx_buf).unwrap();
                assert!(len > 0);
                link.feed_tls(&rx_buf[..len], Instant::now(), &mut Vec::new())
                    .unwrap();
            }
        }
        Self {
            socket,
            link,
            scratch,
        }
    }

    fn ask(&mut self, request: Vec<u8>) -> Vec<u8> {
        let stream = self.open(request);
        self.read_reply(stream, usize::MAX)
    }

    fn open(&mut self, request: Vec<u8>) -> u32 {
        let stream = self
            .link
            .mux_mut()
            .open_stream(request, MUX_FILE_INITIAL_CREDIT, true)
            .unwrap();
        self.link
            .write_tls(&mut self.scratch, &mut self.socket)
            .unwrap();
        stream
    }

    fn read_reply(&mut self, stream: u32, len: usize) -> Vec<u8> {
        let mut rx_buf = [0u8; 32 * 1024];
        let mut received = Vec::new();
        while received.len() < len {
            if self.link.mux().has_pending_write() || self.link.has_unsent() {
                self.link
                    .write_tls(&mut self.scratch, &mut self.socket)
                    .unwrap();
            }
            let len = self.socket.read(&mut rx_buf).unwrap();
            assert!(len > 0);
            let mut events = Vec::new();
            self.link
                .feed_tls(&rx_buf[..len], Instant::now(), &mut events)
                .unwrap();
            for event in events {
                match event {
                    MuxEvent::Headers { stream_id, payload } if stream_id == stream => {
                        received.extend_from_slice(&payload);
                    }
                    MuxEvent::Data { stream_id, payload } if stream_id == stream => {
                        self.link.mux_mut().on_bytes_consumed(
                            stream,
                            payload.len() as u32,
                            MUX_FILE_INITIAL_CREDIT,
                            false,
                        );
                        received.extend_from_slice(&payload);
                    }
                    MuxEvent::Fin { stream_id } if stream_id == stream => return received,
                    _ => {}
                }
            }
        }
        received
    }
}

fn start_test_loop(name: &str) -> (TempDir, TempDir, IoLoop, SocketAddr) {
    let dir = TempDir::create(name);
    dir.write("index.nak", &build_image(&PUBLISHER_KEY, None));
    let keys = TempDir::create(&format!("{name}-keys"));
    let options = ServeOptions {
        target: dir.path().to_owned(),
        binds: vec![IpAddr::V4(Ipv4Addr::LOCALHOST)],
        port: Some(0),
        keys: KeyFiles::Publisher(keys.write("publisher.key", &PUBLISHER_KEY)),
        limits: ServerLimits::default(),
        upstreams: Vec::new(),
    };
    let site = Site::prepare(&options, SystemClock.unix_secs().unwrap()).unwrap();
    let sizing = build_test_sizing(&site.limits);
    let configs =
        ServerConfigs::build(&site, &sizing, Arc::new(SystemClock), Arc::default()).unwrap();
    let sockets = bind_sockets(&site.binds, 0).unwrap();
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), sockets.port);
    let poll = Poll::new().unwrap();
    let waker = Arc::new(Waker::new(poll.registry(), WAKER).unwrap());
    let disk_pool = start_disk_pool(site.static_dir.clone(), sizing.disk_workers).unwrap();
    let router_pool = start_router_pool(0).unwrap();
    let core = ServerCore::new(site.catalog.clone(), &configs, 0);
    let io_loop = IoLoop::new(
        poll,
        waker,
        disk_pool,
        router_pool,
        sockets,
        core,
        Arc::new(AtomicBool::new(false)),
        true,
    )
    .unwrap();
    (dir, keys, io_loop, addr)
}

fn step_io_loop_with_budget(
    io_loop: &mut IoLoop,
    events: &mut Events,
    now: Instant,
    budget: usize,
) {
    let timeout = io_loop
        .find_next_deadline(now)
        .map(|at| at.saturating_duration_since(now))
        .unwrap_or(Duration::from_secs(2))
        .min(Duration::from_secs(2));
    io_loop.poll.poll(events, Some(timeout)).unwrap();
    io_loop.run_turn(events, now, budget);
}

fn connect_handshaked_tcp(
    io_loop: &mut IoLoop,
    events: &mut Events,
    addr: SocketAddr,
    now: Instant,
) -> (std::net::TcpStream, TlsMux) {
    let mut socket = std::net::TcpStream::connect(addr).unwrap();
    socket.set_nonblocking(true).unwrap();
    let tls_config = build_client_tls_config(None, Arc::new(SystemClock)).unwrap();
    let mut client = TlsMux::new(
        ClientConnection::new(tls_config, ServerName::try_from("127.0.0.1").unwrap()).unwrap(),
        now,
    );
    let mut scratch = vec![0; TLS_MUX_SCRATCH_SIZE];
    let mut rx_buf = [0u8; 16 * 1024];
    while !client.is_ready() || client.has_unsent() {
        let _ = client.write_tls(&mut scratch, &mut socket);
        step_io_loop_with_budget(io_loop, events, now, TCP_READ_BUDGET);
        while let Ok(len) = socket.read(&mut rx_buf) {
            if len == 0 {
                break;
            }
            client
                .feed_tls(&rx_buf[..len], now, &mut Vec::new())
                .unwrap();
        }
    }
    (socket, client)
}
