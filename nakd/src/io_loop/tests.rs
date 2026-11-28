use std::io::Write;
use std::net::{IpAddr, Ipv4Addr};

use rustls::ClientConnection;
use rustls_pki_types::ServerName;

use nak_abi::wire::{MUX_FILE_INITIAL_CREDIT, WIRE_OP_ACTION, WIRE_OP_LIST_APPS, WIRE_OP_QUERY};
use nak_transport::{
    Clock, IDLE_TIMEOUT, MuxEvent, TLS_MUX_SCRATCH_SIZE, TlsMux, build_client_tls_config,
};

use crate::startup::{KeyFiles, ServeOptions, ServerLimits};
use crate::test_support::{PUBLISHER_KEY, TempDir, build_image, build_request};

use super::*;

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
    };
    let site = Site::prepare(&options, SystemClock.unix_secs().unwrap()).unwrap();
    let configs = ServerConfigs::build(&site, Arc::new(SystemClock)).unwrap();
    let sockets = bind_sockets(&site.binds, 0).unwrap();
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), sockets.port);
    let poll = Poll::new().unwrap();
    let waker = Arc::new(Waker::new(poll.registry(), WAKER).unwrap());
    let disk_pool = DiskPool::start(site.static_dir.clone()).unwrap();
    let core = ServerCore::new(site.catalog.clone(), &configs);
    let io_loop = IoLoop::new(
        poll,
        waker,
        disk_pool,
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
        .next_deadline(now)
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

#[test]
fn an_accept_error_pauses_the_listener_without_spinning_and_drains_the_backlog_at_expiry() {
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
    io_loop.accept_from(0, started, |_| Err(io::Error::other("descriptor limit")));
    assert_eq!(io_loop.accept_paused_until, Some(started + RETRY_PAUSE));
    assert_eq!(io_loop.next_deadline(started), Some(started + RETRY_PAUSE));
    assert!(io_loop.links.is_empty());

    io_loop.resume_paused(started + Duration::from_millis(50));
    assert_eq!(io_loop.accept_paused_until, Some(started + RETRY_PAUSE));
    assert!(io_loop.links.is_empty());

    io_loop.resume_paused(started + RETRY_PAUSE);
    assert!(io_loop.accept_paused_until.is_none());
    assert_eq!(io_loop.links.len(), 2);

    let _third = std::net::TcpStream::connect(addr).unwrap();
    io_loop
        .poll
        .poll(&mut events, Some(Duration::from_secs(2)))
        .unwrap();
    assert!(
        events
            .iter()
            .any(|event| event.token() == Token(FIRST_LISTENER))
    );
    io_loop.accept(0, started + RETRY_PAUSE);
    assert_eq!(io_loop.links.len(), 3);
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

    // First turn stops at `test_budget` before `WouldBlock` and leaves the link scheduled with a zero-duration poll deadline
    step_io_loop_with_budget(&mut io_loop, &mut events, Instant::now(), test_budget);
    assert_eq!(io_loop.ready_reads.len(), 1);
    let check_now = Instant::now();
    assert_eq!(io_loop.next_deadline(check_now), Some(check_now));

    // Subsequent turns drain the socket to `WouldBlock` and clear `ready_reads`
    for _ in 0..8 {
        while let Ok(len) = client_socket.read(&mut rx_buf) {
            if len == 0 {
                break;
            }
            client
                .feed_tls(&rx_buf[..len], Instant::now(), &mut Vec::new())
                .unwrap();
        }
        if io_loop.ready_reads.is_empty() {
            break;
        }
        step_io_loop_with_budget(&mut io_loop, &mut events, Instant::now(), test_budget);
    }
    assert!(io_loop.ready_reads.is_empty());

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
    for _ in 0..8 {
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
        if decoded
            .iter()
            .any(|event| matches!(event, MuxEvent::Fin { stream_id } if *stream_id == list_stream))
        {
            saw_fin = true;
            break;
        }
    }
    assert!(saw_fin);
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
    expired
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let mut probe = [0u8; 1];
    assert_eq!(expired.read(&mut probe).unwrap(), 0);
}

#[test]
fn server_streams_multi_chunk_static_query_over_real_disk_pool_threads() {
    let dir = TempDir::create("disk-pool-e2e");
    dir.write("index.nak", &build_image(&PUBLISHER_KEY, None));
    let asset: Vec<u8> = (0..(256 * 1024)).map(|i| (i * 13 + 9) as u8).collect();
    dir.write("bundle.bin", &asset);
    let keys = TempDir::create("disk-pool-keys");
    let options = ServeOptions {
        target: dir.path().to_owned(),
        binds: vec![IpAddr::V4(Ipv4Addr::LOCALHOST)],
        port: Some(0),
        keys: KeyFiles::Publisher(keys.write("publisher.key", &PUBLISHER_KEY)),
        limits: ServerLimits::default(),
    };
    let site = Site::prepare(&options, SystemClock.unix_secs().unwrap()).unwrap();
    let server = Server::start(&site).unwrap();
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), server.port());

    let mut socket = std::net::TcpStream::connect(addr).unwrap();
    socket.set_nonblocking(true).unwrap();

    let tls_config = build_client_tls_config(None, Arc::new(SystemClock)).unwrap();
    let mut client = TlsMux::new(
        ClientConnection::new(tls_config, ServerName::try_from("127.0.0.1").unwrap()).unwrap(),
        Instant::now(),
    );
    let mut scratch = vec![0; TLS_MUX_SCRATCH_SIZE];
    let mut rx_buf = [0u8; 32 * 1024];
    let deadline = Instant::now() + Duration::from_secs(5);
    while !client.is_ready() || client.has_unsent() {
        assert!(Instant::now() < deadline, "handshake timed out");
        let _ = client.write_tls(&mut scratch, &mut socket);
        while let Ok(len) = socket.read(&mut rx_buf) {
            if len == 0 {
                break;
            }
            client
                .feed_tls(&rx_buf[..len], Instant::now(), &mut Vec::new())
                .unwrap();
        }
        thread::sleep(Duration::from_millis(1));
    }

    let stream = client
        .mux_mut()
        .open_stream(
            build_request(WIRE_OP_QUERY, b"", b"/bundle.bin", b"", 0),
            MUX_FILE_INITIAL_CREDIT,
            true,
        )
        .unwrap();
    let _ = client.write_tls(&mut scratch, &mut socket);

    let mut received = Vec::new();
    let mut is_done = false;
    while !is_done {
        assert!(Instant::now() < deadline, "static stream timed out");
        let _ = client.write_tls(&mut scratch, &mut socket);
        let mut events = Vec::new();
        while let Ok(len) = socket.read(&mut rx_buf) {
            if len == 0 {
                break;
            }
            client
                .feed_tls(&rx_buf[..len], Instant::now(), &mut events)
                .unwrap();
        }
        for event in events {
            match event {
                MuxEvent::Headers { stream_id, payload } if stream_id == stream => {
                    received.extend_from_slice(&payload);
                }
                MuxEvent::Data { stream_id, payload } if stream_id == stream => {
                    client.mux_mut().on_bytes_consumed(
                        stream,
                        payload.len() as u32,
                        MUX_FILE_INITIAL_CREDIT,
                        false,
                    );
                    received.extend_from_slice(&payload);
                }
                MuxEvent::Fin { stream_id } if stream_id == stream => is_done = true,
                _ => {}
            }
        }
        if !is_done {
            thread::sleep(Duration::from_millis(1));
        }
    }
    let head_size = size_of::<nak_abi::wire::ResponseHeader>();
    assert_eq!(&received[head_size..], &asset[..]);
}
