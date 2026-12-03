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

use crate::core::ExchangeTarget;
use crate::counting_allocator::read_live_bytes;
use crate::limits::REJECTION_SUMMARY_INTERVAL;
use crate::router::{AppError, Reply};
use crate::startup::{KeyFiles, ServeOptions, ServerLimits};
use crate::test_support::{
    NOW, PUBLISHER_KEY, TempDir, build_image, build_request, build_test_sizing,
};

use super::*;

const ACCEPT_ERROR_CODE: i32 = 24;

#[test]
fn an_accept_error_pauses_the_listener_counts_the_pause_and_drains_the_backlog_at_expiry() {
    let (_dir, _keys, mut io_loop, addr) = start_test_loop("accept-pause", Vec::new());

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
    assert_eq!(io_loop.find_next_deadline(started), Some(started));
    let now_secs = SystemClock.unix_secs().unwrap();
    let lines = io_loop
        .core
        .shared()
        .run_housekeeping(started + REJECTION_SUMMARY_INTERVAL, now_secs);
    let os_text = io::Error::from_raw_os_error(ACCEPT_ERROR_CODE).to_string();
    assert!(
        lines
            .iter()
            .any(|line| line.starts_with("TCP accept paused 1 time, ") && line.ends_with(&os_text)),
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
    let (_dir, _keys, mut io_loop, addr) = start_test_loop("tcp-budget", Vec::new());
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
    let (_dir, _keys, mut io_loop, addr) = start_test_loop("tcp-idle", Vec::new());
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
    let (_dir, _keys, mut io_loop, _addr) = start_test_loop("udp-pause", Vec::new());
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
fn a_handler_that_panics_on_a_router_thread_answers_and_leaves_the_thread_serving() {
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
    assert_eq!(
        client.read_reply(stream, usize::MAX),
        b"ab\x01\x00\x00\x00c"
    );
}

#[test]
fn a_real_server_dials_for_an_action_and_hands_the_idle_sockets_to_the_queries_that_follow() {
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
    let mut sockets: Vec<std::net::TcpStream> = Vec::new();
    for (op, body, extra, socket) in [
        (WIRE_OP_QUERY, &b""[..], &b""[..], 0),
        (WIRE_OP_ACTION, &b"amount=7"[..], &b""[..], 1),
        (WIRE_OP_QUERY, &b""[..], &b"!"[..], 1),
        (WIRE_OP_QUERY, &b""[..], &b""[..], 0),
    ] {
        let request = [
            build_request(op, b"", b"/feed?x=1", b"", body.len() as u32),
            body.to_vec(),
        ]
        .concat();
        let stream = client.open(request);
        if sockets.len() == socket {
            let upstream = accept_within(&listener, Duration::from_secs(30));
            // A request on another socket would leave this read waiting, so the row fails at the timeout
            upstream
                .set_read_timeout(Some(Duration::from_secs(30)))
                .unwrap();
            sockets.push(upstream);
        }
        let upstream = &mut sockets[socket];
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
        upstream
            .write_all(&[&reply.to_le_bytes()[..], b"fresh", extra].concat())
            .unwrap();
        let received = client.read_reply(stream, usize::MAX);
        assert_eq!(&received[head_size..], b"fresh");
    }
    assert_eq!(
        sockets[1].read(&mut [0; 1]).unwrap_err().kind(),
        ErrorKind::ConnectionReset,
        "nakd resets the socket after the stray byte"
    );
    listener.set_nonblocking(true).unwrap();
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        ErrorKind::WouldBlock,
        "two dials for four requests"
    );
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

#[test]
fn the_idle_pool_hands_out_its_newest_socket_and_resets_its_oldest_when_it_is_full() {
    let bench = PoolBench::new();
    let mut pool = IdlePool::new(2);
    let now = Instant::now();
    let mut upstreams = Vec::new();
    for index in 0..3 {
        let (socket, upstream) = bench.connect(Token(index));
        let at = now + Duration::from_secs(index as u64);
        pool.park(
            bench.registry(),
            bench.address.clone(),
            Token(index),
            socket,
            at,
        );
        upstreams.push(upstream);
    }
    assert_eq!(
        upstreams[0].read(&mut [0; 1]).unwrap_err().kind(),
        ErrorKind::ConnectionReset,
        "the oldest socket of a full pool closes with a reset"
    );
    for newest in [2, 1] {
        let socket = pool
            .take(bench.registry(), &bench.address, &bench.shared, now)
            .unwrap();
        assert_eq!(
            find_local_addr(&socket),
            upstreams[newest].peer_addr().unwrap()
        );
    }
    assert!(
        pool.take(bench.registry(), &bench.address, &bench.shared, now)
            .is_none()
    );
}

#[test]
fn an_idle_socket_holds_the_same_heap_whatever_its_upstream_writes_to_it() {
    let mut left = Vec::new();
    for size in [1, UPSTREAM_BUFFER_SIZE] {
        let stray = vec![0x21u8; size];
        let mut bench = PoolBench::new();
        let mut pool = IdlePool::new(8);
        let now = Instant::now();
        let baseline = read_live_bytes();
        let (socket, mut upstream) = bench.connect(Token(0));
        pool.park(
            bench.registry(),
            bench.address.clone(),
            Token(0),
            socket,
            now,
        );
        println!("an idle socket {} B", read_live_bytes() - baseline);
        upstream.write_all(&stray).unwrap();
        bench.wait_readable(Token(0));
        pool.handle_event(bench.registry(), Token(0), &bench.shared, now);
        assert!(
            pool.take(bench.registry(), &bench.address, &bench.shared, now)
                .is_none()
        );
        left.push(read_live_bytes() - baseline);
    }
    assert!(left[0].abs_diff(left[1]) <= 4096, "{left:?}");
}

#[test]
fn the_idle_pool_closes_a_socket_idle_for_25_seconds_with_a_fin() {
    let bench = PoolBench::new();
    let mut pool = IdlePool::new(2);
    let now = Instant::now();
    let (first, mut first_upstream) = bench.connect(Token(0));
    let (second, second_upstream) = bench.connect(Token(1));
    pool.park(
        bench.registry(),
        bench.address.clone(),
        Token(0),
        first,
        now,
    );
    let later = now + Duration::from_secs(10);
    pool.park(
        bench.registry(),
        bench.address.clone(),
        Token(1),
        second,
        later,
    );
    assert_eq!(pool.find_next_expiry(), Some(now + IDLE_UPSTREAM_TTL));
    pool.expire(
        bench.registry(),
        now + IDLE_UPSTREAM_TTL - Duration::from_millis(1),
    );
    assert_eq!(pool.find_next_expiry(), Some(now + IDLE_UPSTREAM_TTL));
    pool.expire(bench.registry(), now + IDLE_UPSTREAM_TTL);
    assert_eq!(
        first_upstream.read(&mut [0; 1]).unwrap(),
        0,
        "an idle upstream reads an EOF"
    );
    assert_eq!(pool.find_next_expiry(), Some(later + IDLE_UPSTREAM_TTL));
    let socket = pool
        .take(bench.registry(), &bench.address, &bench.shared, now)
        .unwrap();
    assert_eq!(
        find_local_addr(&socket),
        second_upstream.peer_addr().unwrap()
    );
}

#[test]
fn an_idle_socket_closes_at_the_eof_or_the_stray_byte_of_its_upstream_and_counts_the_byte_as_a_failure()
 {
    let mut bench = PoolBench::new();
    let mut pool = IdlePool::new(8);
    let now = Instant::now();
    let (socket, upstream) = bench.connect(Token(0));
    pool.park(
        bench.registry(),
        bench.address.clone(),
        Token(0),
        socket,
        now,
    );
    drop(upstream);
    bench.wait_readable(Token(0));
    pool.handle_event(bench.registry(), Token(0), &bench.shared, now);
    let (socket, mut upstream) = bench.connect(Token(1));
    pool.park(
        bench.registry(),
        bench.address.clone(),
        Token(1),
        socket,
        now,
    );
    upstream.write_all(b"!").unwrap();
    bench.wait_readable(Token(1));
    pool.handle_event(bench.registry(), Token(1), &bench.shared, now);
    assert_eq!(
        upstream.read(&mut [0; 1]).unwrap_err().kind(),
        ErrorKind::ConnectionReset,
        "a stray byte on an idle socket closes it with a reset"
    );
    assert!(
        pool.take(bench.registry(), &bench.address, &bench.shared, now)
            .is_none(),
        "the events closed both sockets"
    );

    let (in_step, in_step_upstream) = bench.connect(Token(2));
    let (stray, mut stray_upstream) = bench.connect(Token(3));
    let (ended, ended_upstream) = bench.connect(Token(4));
    for (token, socket) in [(2, in_step), (3, stray), (4, ended)] {
        pool.park(
            bench.registry(),
            bench.address.clone(),
            Token(token),
            socket,
            now,
        );
    }
    stray_upstream.write_all(b"!").unwrap();
    bench.wait_readable(Token(3));
    drop(ended_upstream);
    bench.wait_readable(Token(4));
    let socket = pool
        .take(bench.registry(), &bench.address, &bench.shared, now)
        .unwrap();
    assert_eq!(
        find_local_addr(&socket),
        in_step_upstream.peer_addr().unwrap(),
        "the read before a reuse passes over an EOF and a stray byte"
    );
    assert_eq!(
        stray_upstream.read(&mut [0; 1]).unwrap_err().kind(),
        ErrorKind::ConnectionReset
    );
    let at = now + 2 * REJECTION_SUMMARY_INTERVAL + Duration::from_secs(3600);
    let summary: Vec<String> = bench
        .shared
        .run_housekeeping(at, 0)
        .into_iter()
        .filter(|line| line.starts_with("upstream "))
        .collect();
    assert_eq!(
        summary,
        [format!(
            "upstream {} failed 2 times, last: a byte past the end of the response body",
            bench.address
        )]
    );
}

#[test]
fn an_upstream_socket_idles_after_an_exact_body_serves_the_next_request_and_closes_with_a_fin_at_its_ttl()
 {
    let listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let (_dir, _keys, mut io_loop, addr) = start_test_loop("upstream-idle", vec![address]);
    let mut events = Events::with_capacity(16);
    let now = Instant::now();
    let (mut client_socket, mut client) =
        connect_handshaked_tcp(&mut io_loop, &mut events, addr, now);
    let mut scratch = vec![0; TLS_MUX_SCRATCH_SIZE];
    let reply = ResponseHeader {
        outcome: nak_abi::wire::OUTCOME_OK,
        reserved: 0,
        content_type: CONTENT_BYTES,
        code: 0,
        body_len_hint: 2,
    };
    let mut upstream: Option<std::net::TcpStream> = None;
    let started = Instant::now();
    let guard = || {
        // A missing mechanism leaves these loops waiting, so the row fails at a bound of wall time
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "the loop stalls"
        );
    };
    for _ in 0..2 {
        let stream = client
            .mux_mut()
            .open_stream(
                build_request(WIRE_OP_QUERY, b"", b"/feed", b"", 0),
                MUX_FILE_INITIAL_CREDIT,
                true,
            )
            .unwrap();
        client.write_tls(&mut scratch, &mut client_socket).unwrap();
        while io_loop.upstream_links.is_empty() {
            guard();
            step_io_loop_with_budget(&mut io_loop, &mut events, now, TCP_READ_BUDGET);
        }
        let upstream = upstream.get_or_insert_with(|| {
            let (upstream, _) = listener.accept().unwrap();
            upstream.set_nonblocking(true).unwrap();
            upstream
        });
        let mut request = Vec::new();
        while request.len() < 16 || request.len() < find_forwarded_len(&request) {
            guard();
            step_io_loop_with_budget(&mut io_loop, &mut events, now, TCP_READ_BUDGET);
            let mut buffer = [0u8; 1024];
            match upstream.read(&mut buffer) {
                Ok(0) => panic!("nakd closed the upstream socket"),
                Ok(len) => request.extend_from_slice(&buffer[..len]),
                Err(error) if error.kind() == ErrorKind::WouldBlock => {}
                Err(error) => panic!("{error}"),
            }
        }
        upstream
            .write_all(&[&reply.to_le_bytes()[..], b"ok"].concat())
            .unwrap();
        let mut is_done = false;
        while !is_done {
            guard();
            step_io_loop_with_budget(&mut io_loop, &mut events, now, TCP_READ_BUDGET);
            let mut rx_buf = [0u8; 16 * 1024];
            let mut decoded = Vec::new();
            while let Ok(len) = client_socket.read(&mut rx_buf) {
                if len == 0 {
                    break;
                }
                client.feed_tls(&rx_buf[..len], now, &mut decoded).unwrap();
            }
            is_done = decoded
                .iter()
                .any(|event| matches!(event, MuxEvent::Fin { stream_id } if *stream_id == stream));
        }
        step_io_loop_with_budget(&mut io_loop, &mut events, now, TCP_READ_BUDGET);
        assert!(io_loop.upstream_links.is_empty());
        assert_eq!(io_loop.core.shared().upstream_sockets(), 0);
    }
    listener.set_nonblocking(true).unwrap();
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        ErrorKind::WouldBlock,
        "the second request takes the idle socket"
    );
    io_loop.is_primary = false;
    assert_eq!(
        io_loop.find_next_deadline(now),
        Some(now + IDLE_UPSTREAM_TTL),
        "a loop without housekeeping wakes for the TTL"
    );
    let upstream = upstream.unwrap();
    upstream.set_nonblocking(false).unwrap();
    upstream
        .set_read_timeout(Some(Duration::from_secs(30)))
        .unwrap();
    let later = now + IDLE_UPSTREAM_TTL;
    client
        .mux_mut()
        .open_stream(
            build_request(WIRE_OP_QUERY, b"", b"/feed", b"", 0),
            MUX_FILE_INITIAL_CREDIT,
            true,
        )
        .unwrap();
    client.write_tls(&mut scratch, &mut client_socket).unwrap();
    let (&link_token, link) = io_loop.links.iter().next().unwrap();
    while link.socket.peek(&mut [0; 1]).unwrap_or(0) == 0 {
        guard();
        thread::yield_now();
    }
    loop {
        guard();
        io_loop
            .poll
            .poll(&mut events, Some(Duration::from_secs(2)))
            .unwrap();
        if events.iter().any(|event| event.token() == link_token) {
            break;
        }
    }
    io_loop.run_turn(&events, later, TCP_READ_BUDGET);
    assert_eq!(
        (&upstream).read(&mut [0; 1]).unwrap(),
        0,
        "the TTL closes the idle socket with a FIN before the request of its turn can take it"
    );
    listener.set_nonblocking(false).unwrap();
    listener.accept().unwrap();

    let address = UpstreamAddress::Ip(listener.local_addr().unwrap());
    let token = upstream_token(UpstreamId(usize::MAX >> 1));
    let mut socket = UpstreamSocket::dial(&address).unwrap();
    let registry = io_loop.poll.registry();
    registry
        .register(&mut socket, token, Interest::READABLE)
        .unwrap();
    let (mut stray_upstream, _) = listener.accept().unwrap();
    stray_upstream
        .set_read_timeout(Some(Duration::from_secs(30)))
        .unwrap();
    io_loop
        .idle_upstreams
        .park(registry, address.clone(), token, socket, later);
    stray_upstream.write_all(b"!").unwrap();
    while !io_loop.idle_upstreams.sockets[&address].is_empty() {
        guard();
        step_io_loop_with_budget(&mut io_loop, &mut events, later, TCP_READ_BUDGET);
    }
    assert_eq!(
        stray_upstream.read(&mut [0; 1]).unwrap_err().kind(),
        ErrorKind::ConnectionReset,
        "the event of an idle socket reaches the pool in the turn of the loop"
    );
}

#[test]
fn each_bind_order_gives_one_port_to_tcp_and_udp_on_every_bind_address() {
    let binds = [
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V4(Ipv4Addr::new(127, 0, 0, 2)),
    ];
    for order in [BindOrder::TcpFirst, BindOrder::UdpFirst] {
        // An excluded UDP range of Windows can hold the TCP ports of many binds in a row
        let sockets = (0..BIND_ATTEMPTS * 64)
            .find_map(|_| match bind_all(&binds, 0, false, order) {
                Ok(sockets) => Some(sockets),
                Err(error)
                    if matches!(
                        error.kind(),
                        ErrorKind::AddrInUse | ErrorKind::PermissionDenied
                    ) =>
                {
                    None
                }
                Err(error) => panic!("{order:?}: {error}"),
            })
            .unwrap_or_else(|| panic!("{order:?} found a port"));
        assert_ne!(sockets.port, 0);
        assert_eq!(sockets.tcp.len(), binds.len());
        assert_eq!(sockets.udp.len(), binds.len());
        for (listener, &ip) in sockets.tcp.iter().zip(&binds) {
            assert_eq!(
                listener.local_addr().unwrap(),
                SocketAddr::new(ip, sockets.port)
            );
        }
        for (socket, &ip) in sockets.udp.iter().zip(&binds) {
            assert_eq!(
                socket.local_addr().unwrap(),
                SocketAddr::new(ip, sockets.port)
            );
        }
    }
}

#[test]
fn the_gap_of_submits_turns_dense_under_short_gaps_and_sparse_under_long_ones_with_a_sample_capped_at_1_ms()
 {
    let mut gap = MAX_SUBMIT_GAP_SAMPLE;
    for _ in 0..64 {
        gap = calculate_submit_gap(gap, Duration::from_micros(5));
    }
    assert!(gap <= DENSE_SUBMIT_GAP, "{gap:?}");
    for _ in 0..64 {
        gap = calculate_submit_gap(gap, Duration::from_micros(200));
    }
    assert!(gap > DENSE_SUBMIT_GAP, "{gap:?}");
    assert_eq!(
        calculate_submit_gap(Duration::ZERO, Duration::from_secs(5)),
        MAX_SUBMIT_GAP_SAMPLE / 8
    );
}

#[test]
fn a_pool_spins_only_on_a_machine_of_4_or_more_cpus() {
    for cpus in [1, 2, 3] {
        assert!(!can_spin_on(cpus), "{cpus}");
    }
    for cpus in [4, 12, 64] {
        assert!(can_spin_on(cpus), "{cpus}");
    }
}

#[test]
fn a_submit_wakes_a_parked_worker_when_the_queue_holds_more_jobs_than_the_spinner() {
    assert!(wakes_parked_worker(1, 2, true));
    assert!(!wakes_parked_worker(1, 1, true));
    assert!(wakes_parked_worker(1, 1, false));
    assert!(!wakes_parked_worker(0, 2, false));
}

#[test]
fn a_sender_with_a_wait_flag_wakes_its_loop_once_while_the_flag_is_up_and_queues_every_completion()
{
    let mut poll = Poll::new().unwrap();
    let waker = Arc::new(Waker::new(poll.registry(), WAKER).unwrap());
    let (tx, rx) = mpsc::channel();
    let is_waiting = Arc::new(AtomicBool::new(true));
    let sender = CompletionSender::with_wait_flag(tx, waker, is_waiting.clone());
    let ready = || {
        Completion::StreamReady(ExchangeTarget::Tcp {
            id: TcpId(0),
            stream_id: 1,
        })
    };
    let mut events = Events::with_capacity(4);

    sender.send(ready());
    assert!(!is_waiting.load(Ordering::SeqCst));
    poll.poll(&mut events, Some(Duration::ZERO)).unwrap();
    assert_eq!(
        events.iter().filter(|event| event.token() == WAKER).count(),
        1
    );

    sender.send(ready());
    poll.poll(&mut events, Some(Duration::ZERO)).unwrap();
    assert_eq!(events.iter().count(), 0);
    assert_eq!(rx.try_iter().count(), 2);
}

#[test]
fn a_pool_with_every_worker_parked_runs_a_submitted_job_and_joins_its_workers_at_shut_down() {
    let (ran_tx, ran_rx) = mpsc::channel();
    let pool = WorkerPool::start("test", 2, move |job: u32, _: &CompletionSender| {
        ran_tx.send(job).unwrap();
        None
    })
    .unwrap();
    while pool.state.queue.lock().unwrap().parked < 2 {
        std::hint::spin_loop();
    }
    let poll = Poll::new().unwrap();
    let waker = Arc::new(Waker::new(poll.registry(), WAKER).unwrap());
    let (reply_tx, _reply_rx) = mpsc::channel();
    pool.submit(PoolJob {
        job: 7,
        reply: CompletionSender::new(reply_tx, waker),
    });
    assert_eq!(ran_rx.recv().unwrap(), 7);

    pool.shut_down();
    assert!(pool.threads.lock().unwrap().is_empty());
}

#[cfg(target_os = "linux")]
#[test]
fn a_small_request_over_tcp_takes_one_socket_read_on_linux() {
    let (_dir, _keys, mut io_loop, addr) = start_test_loop("tcp-one-read", Vec::new());
    let mut events = Events::with_capacity(16);
    let (mut client_socket, mut client) =
        connect_handshaked_tcp(&mut io_loop, &mut events, addr, Instant::now());
    let mut scratch = vec![0; TLS_MUX_SCRATCH_SIZE];
    client
        .mux_mut()
        .open_stream(
            build_request(WIRE_OP_LIST_APPS, b"", b"", b"", 0),
            MUX_FILE_INITIAL_CREDIT,
            true,
        )
        .unwrap();
    io_loop.socket_reads = 0;
    client.write_tls(&mut scratch, &mut client_socket).unwrap();

    let token = *io_loop.links.keys().next().unwrap();
    wait_for_link_event(&mut io_loop, &mut events, token, |_| true);
    io_loop.run_turn(&events, Instant::now(), TCP_READ_BUDGET);
    assert_eq!(io_loop.socket_reads, 1);
}

#[cfg(target_os = "linux")]
#[test]
fn a_fin_that_comes_with_the_last_bytes_closes_the_tcp_link_in_the_same_turn() {
    let (_dir, _keys, mut io_loop, addr) = start_test_loop("tcp-fin-with-bytes", Vec::new());
    let mut events = Events::with_capacity(16);
    let (mut client_socket, mut client) =
        connect_handshaked_tcp(&mut io_loop, &mut events, addr, Instant::now());
    let mut scratch = vec![0; TLS_MUX_SCRATCH_SIZE];
    client
        .mux_mut()
        .open_stream(
            build_request(WIRE_OP_LIST_APPS, b"", b"", b"", 0),
            MUX_FILE_INITIAL_CREDIT,
            true,
        )
        .unwrap();
    client.write_tls(&mut scratch, &mut client_socket).unwrap();
    client_socket.shutdown(std::net::Shutdown::Write).unwrap();

    let token = *io_loop.links.keys().next().unwrap();
    wait_for_link_event(&mut io_loop, &mut events, token, |event| {
        event.is_read_closed()
    });
    io_loop.run_turn(&events, Instant::now(), TCP_READ_BUDGET);
    assert!(io_loop.links.is_empty());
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
                            Instant::now(),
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

fn start_test_loop(name: &str, upstreams: Vec<String>) -> (TempDir, TempDir, IoLoop, SocketAddr) {
    let dir = TempDir::create(name);
    dir.write("index.nak", &build_image(&PUBLISHER_KEY, None));
    let keys = TempDir::create(&format!("{name}-keys"));
    let options = ServeOptions {
        target: dir.path().to_owned(),
        binds: vec![IpAddr::V4(Ipv4Addr::LOCALHOST)],
        port: Some(0),
        keys: KeyFiles::Publisher(keys.write("publisher.key", &PUBLISHER_KEY)),
        limits: ServerLimits::default(),
        upstreams,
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
        sizing.idle_upstream_sockets,
    )
    .unwrap();
    (dir, keys, io_loop, addr)
}

struct PoolBench {
    poll: Poll,
    listener: std::net::TcpListener,
    address: UpstreamAddress,
    shared: Arc<SharedLimits>,
}

impl PoolBench {
    fn new() -> Self {
        let listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let address = UpstreamAddress::Ip(listener.local_addr().unwrap());
        let limits = ServerLimits::default();
        let shared = SharedLimits::new(limits, &build_test_sizing(&limits), NOW + 3600, NOW);
        Self {
            poll: Poll::new().unwrap(),
            listener,
            address,
            shared,
        }
    }

    fn registry(&self) -> &Registry {
        self.poll.registry()
    }

    fn connect(&self, token: Token) -> (UpstreamSocket, std::net::TcpStream) {
        let mut socket = UpstreamSocket::dial(&self.address).unwrap();
        self.registry()
            .register(&mut socket, token, Interest::READABLE | Interest::WRITABLE)
            .unwrap();
        let (upstream, _) = self.listener.accept().unwrap();
        upstream
            .set_read_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        (socket, upstream)
    }

    fn wait_readable(&mut self, token: Token) {
        let mut events = Events::with_capacity(16);
        loop {
            self.poll
                .poll(&mut events, Some(Duration::from_secs(30)))
                .unwrap();
            assert!(!events.is_empty(), "the event of {token:?} arrives");
            if events
                .iter()
                .any(|event| event.token() == token && event_runs_read(event))
            {
                return;
            }
        }
    }
}

/// A dial that does not come fails the row at `bound` of wall time.
fn accept_within(listener: &std::net::TcpListener, bound: Duration) -> std::net::TcpStream {
    let started = Instant::now();
    listener.set_nonblocking(true).unwrap();
    let upstream = loop {
        match listener.accept() {
            Ok((upstream, _)) => break upstream,
            Err(error) if error.kind() == ErrorKind::WouldBlock => {
                assert!(started.elapsed() < bound, "the dial comes");
                thread::yield_now();
            }
            Err(error) => panic!("{error}"),
        }
    };
    listener.set_nonblocking(false).unwrap();
    upstream.set_nonblocking(false).unwrap();
    upstream
}

fn find_local_addr(socket: &UpstreamSocket) -> SocketAddr {
    match socket {
        UpstreamSocket::Tcp(socket) => socket.local_addr().unwrap(),
        #[cfg(unix)]
        UpstreamSocket::Unix(_) => unreachable!("an IP address dials TCP"),
    }
}

fn find_forwarded_len(request: &[u8]) -> usize {
    let header = nak_abi::wire::RequestHeader::from_le_bytes(request[..16].try_into().unwrap());
    16 + usize::from(header.path_len) + usize::from(header.meta_len) + header.body_len as usize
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

#[cfg(target_os = "linux")]
fn wait_for_link_event(
    io_loop: &mut IoLoop,
    events: &mut Events,
    token: Token,
    is_wanted: impl Fn(&mio::event::Event) -> bool,
) {
    loop {
        io_loop
            .poll
            .poll(events, Some(Duration::from_secs(2)))
            .unwrap();
        if events
            .iter()
            .any(|event| event.token() == token && is_wanted(event))
        {
            return;
        }
    }
}
