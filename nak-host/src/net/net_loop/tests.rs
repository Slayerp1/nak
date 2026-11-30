use std::io::Write;
use std::net::{TcpListener, UdpSocket as StdUdpSocket};

use rustls::{ServerConnection, StreamOwned};

use nak_abi::delegation::DelegationSan;
use nak_abi::wire::{MUX_FILE_INITIAL_CREDIT, MUX_KIND_PING, MuxFrameHeader};
use nak_pack::{build_delegation, derive_pubkey};
use nak_transport::{FALLBACK_DELAY, build_server_tls_config};

use super::*;
use crate::net::LoadPayload;
use crate::sandbox::test_support::TEST_KEY;

mod hostile;
mod promotion;
mod tcp_peer;

const NOW_SECS: u64 = 1_795_737_600;
const TEST_BUDGET: TurnBudget = TurnBudget {
    tcp_bytes: 4 * 1024,
    udp_datagrams: 1,
};
const FLOOD_BUDGETS: usize = 8;
const FLOOD_LEN: usize = FLOOD_BUDGETS * TEST_BUDGET.tcp_bytes;
const JUNK_DATAGRAMS: usize = 100;

#[test]
fn a_lost_address_reports_a_tls_failure_and_moves_on_with_the_tcp_error_after_a_connect_failure() {
    let tls = |alert: &str| Some(AttemptError::Tls(alert.to_owned()));
    let connect = |reason: &str| Some(AttemptError::Connect(reason.to_owned()));
    let earlier = Some(LoadError::Connect("earlier".to_owned()));
    let rows = [
        (
            "a key mismatch before another TLS error",
            tls("DecryptError"),
            Some(AttemptError::KeyMismatch),
            None,
            LostStep::Fail(LoadError::KeyMismatch),
        ),
        (
            "a TLS error before a connect error",
            connect("refused"),
            tls("CertificateExpired"),
            None,
            LostStep::Fail(LoadError::Tls("CertificateExpired".to_owned())),
        ),
        (
            "a TLS error on QUIC",
            tls("NoApplicationProtocol"),
            connect("refused"),
            earlier.clone(),
            LostStep::Fail(LoadError::Tls("NoApplicationProtocol".to_owned())),
        ),
        (
            "the refusal of TCP over the timeout of QUIC",
            connect("the handshake timed out"),
            Some(AttemptError::Refused("refused".to_owned())),
            earlier.clone(),
            LostStep::TryNext(LoadError::Connect("refused".to_owned())),
        ),
        (
            "an earlier connect error kept",
            None,
            None,
            earlier.clone(),
            LostStep::TryNext(LoadError::Connect("earlier".to_owned())),
        ),
    ];
    for (name, quic, tcp, last_error, expected) in rows {
        assert_eq!(decide_after_lost(quic, tcp, last_error), expected, "{name}");
    }
}

#[test]
fn a_refused_tcp_connect_ends_a_quic_attempt_that_has_not_received_a_datagram() {
    let (_commands, received) = mpsc::channel();
    let (results, _loads) = mpsc::channel();
    let mut net_loop =
        NetLoop::new(received, results, WakeProxy::default(), Transports::BOTH).unwrap();
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, 9));
    let key = OriginKey {
        host: Host::Ip(address.ip()),
        port: address.port(),
        expected: None,
    };
    let now = Instant::now();
    let mut race = net_loop
        .start_race(&key, address, VecDeque::new(), None, now)
        .unwrap();
    let action = race.racer.handle_timeout(now + FALLBACK_DELAY);
    net_loop.act_on(&mut race, action, now);
    let tcp = race.tcp.take().expect("the fallback starts TCP");
    let mut origin = Origin {
        jobs: Vec::new(),
        phase: Phase::Resolving,
    };
    let refused = AttemptError::Refused("refused".to_owned());
    net_loop.lose(&mut race, Transport::Tcp, refused, &mut origin, tcp, now);
    assert!(race.quic.is_none());
    assert_eq!(race.racer, ConnectRacer::Lost);
}

#[test]
fn a_cached_config_lasts_until_the_end_of_its_delegation_and_the_least_used_of_64_goes_first() {
    let key = |port: u16| OriginKey {
        host: Host::Ip(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        port,
        expected: None,
    };
    let mut cache = ConfigCache::default();
    let first = cache.find_or_build(&key(1), NOW_SECS).unwrap();
    cache.record_not_after(&key(1), NOW_SECS + 10);
    let kept = cache.find_or_build(&key(1), NOW_SECS + 9).unwrap();
    assert!(Arc::ptr_eq(&first.tcp, &kept.tcp));
    let fresh = cache.find_or_build(&key(1), NOW_SECS + 10).unwrap();
    assert!(!Arc::ptr_eq(&first.tcp, &fresh.tcp));

    let mut cache = ConfigCache::default();
    let full = MAX_CACHED_ORIGINS as u16;
    for port in 0..full {
        cache.find_or_build(&key(port), NOW_SECS).unwrap();
    }
    cache.find_or_build(&key(0), NOW_SECS).unwrap();
    cache.find_or_build(&key(full), NOW_SECS).unwrap();
    assert!(!cache.entries.contains_key(&key(1)));
    assert!(cache.entries.contains_key(&key(0)));
}

#[test]
fn an_expired_job_abandons_its_stream_before_its_headers_leave() {
    let now = Instant::now();
    let (mut conn, _listener) = build_tcp_conn(now);
    let stream = conn
        .tcp_mut()
        .unwrap()
        .mux_mut()
        .open_stream(vec![1; 40], MUX_FILE_INITIAL_CREDIT, true)
        .unwrap();
    let mut job = Job::new(7, JobKind::Image, "/", now);
    job.mark_sent(
        Sent {
            stream: StreamKey::Tcp(stream),
            is_early: false,
        },
        40,
    );
    let mut origin = Origin {
        jobs: vec![job],
        phase: Phase::Live {
            main: conn,
            side: None,
        },
    };
    let (results, loads) = mpsc::channel();
    origin.expire_jobs(now + LOAD_TIMEOUT, &results, &WakeProxy::default());
    let expired = loads.try_recv().unwrap();
    assert_eq!(expired.ticket, 7);
    assert!(matches!(
        expired.payload,
        LoadPayload::Image(Err(LoadError::TimedOut))
    ));
    let Phase::Live { main: conn, .. } = &mut origin.phase else {
        unreachable!("the phase stays live");
    };
    let mut scratch = vec![0; TLS_MUX_SCRATCH_SIZE];
    assert_eq!(
        conn.tcp_mut().unwrap().mux_mut().poll_write(&mut scratch),
        0
    );
}

#[test]
fn a_loop_that_stops_on_a_poll_error_fails_the_loads_it_holds_and_the_ones_it_has_not_taken() {
    let (commands, received) = mpsc::channel();
    let (results, loads) = mpsc::channel();
    let mut net_loop = NetLoop::new(
        received,
        results,
        WakeProxy::default(),
        Transports::QUIC_ONLY,
    )
    .unwrap();
    let remote = RemoteAddress::parse("nak://127.0.0.1:9/").unwrap();
    net_loop.start_job(1, &remote, JobKind::Image, Instant::now());
    commands
        .send(Command::Load {
            ticket: 2,
            remote,
            kind: JobKind::Symbols {
                slug: "hello".to_owned(),
            },
        })
        .unwrap();
    net_loop.shut_down(&LoadError::Io("the poll failed".to_owned()));
    let mut failed: Vec<u64> = loads.try_iter().map(|result| result.ticket).collect();
    failed.sort();
    assert_eq!(failed, [1, 2]);
}

#[test]
fn a_flooded_socket_reads_one_budget_a_turn_and_the_other_connection_reads_in_between() {
    let (mut net_loop, _commands, _loads) = build_loop();
    let peers = [
        spawn_flooding_peer(FLOOD_LEN),
        spawn_flooding_peer(FLOOD_LEN),
    ];
    let tokens: Vec<Token> = peers
        .iter()
        .map(|peer| connect_live(&mut net_loop, peer.address, Vec::new()))
        .collect();
    complete_handshakes(&mut net_loop);
    for peer in &peers {
        peer.flood();
    }
    for &token in &tokens {
        wait_unread(&mut net_loop, token, FLOOD_LEN);
        net_loop.serve_tcp(token, true, false);
    }
    let events = Events::with_capacity(1);
    let now = Instant::now();
    assert!(net_loop.run_turn(&events, now, TEST_BUDGET));
    assert_eq!(Vec::from(net_loop.ready_reads.clone()), tokens);
    let mut turns = 1;
    while !net_loop.ready_reads.is_empty() {
        assert!(net_loop.run_turn(&events, now, TEST_BUDGET));
        turns += 1;
        assert!(turns <= 64 * FLOOD_BUDGETS, "the flood does not drain");
    }
    assert!(turns >= FLOOD_BUDGETS, "{turns} turns");
}

#[test]
fn a_load_times_out_at_its_bound_while_its_socket_stays_readable() {
    let (mut net_loop, _commands, loads) = build_loop();
    let peer = spawn_flooding_peer(FLOOD_LEN);
    let started = Instant::now();
    let job = Job::new(1, JobKind::Image, "/", started);
    let token = connect_live(&mut net_loop, peer.address, vec![job]);
    complete_handshakes(&mut net_loop);
    peer.flood();
    wait_unread(&mut net_loop, token, FLOOD_LEN);
    net_loop.serve_tcp(token, true, false);
    let events = Events::with_capacity(1);
    assert!(net_loop.run_turn(&events, started + LOAD_TIMEOUT, TEST_BUDGET));
    let expired = loads.try_recv().unwrap();
    assert_eq!(expired.ticket, 1);
    assert!(matches!(
        expired.payload,
        LoadPayload::Image(Err(LoadError::TimedOut))
    ));
    assert_eq!(Vec::from(net_loop.ready_reads.clone()), [token]);
}

#[test]
fn a_flooded_udp_socket_reads_one_batch_a_turn() {
    let (mut net_loop, _commands, _loads) = build_loop();
    let port = net_loop.bind_udp(0).unwrap().port.local_addr().port();
    let peer = StdUdpSocket::bind("127.0.0.1:0").unwrap();
    for index in 0..JUNK_DATAGRAMS {
        let mut junk = vec![0u8; 20 + index];
        junk[0] = 0x40;
        peer.send_to(&junk, ("127.0.0.1", port)).unwrap();
    }
    wait_udp_readable(&mut net_loop);
    net_loop.serve_udp(0, true, false);
    let events = Events::with_capacity(1);
    let now = Instant::now();
    assert!(net_loop.run_turn(&events, now, TEST_BUDGET));
    assert_eq!(Vec::from(net_loop.ready_udp.clone()), [0]);
    let mut turns = 1;
    while !net_loop.ready_udp.is_empty() {
        assert!(net_loop.run_turn(&events, now, TEST_BUDGET));
        turns += 1;
        assert!(turns <= JUNK_DATAGRAMS + 1, "the datagrams do not drain");
    }
    assert!(turns >= 2, "{turns} turns");
}

/// A `nak/1` TLS server of `TEST_KEY` on loopback that writes its `PING` frames once `flood` is called, and holds its
/// connection until the row drops it.
struct FloodingPeer {
    address: SocketAddr,
    go: Sender<()>,
    written: Receiver<()>,
}

impl FloodingPeer {
    fn flood(&self) {
        self.go.send(()).unwrap();
        self.written.recv().unwrap();
    }
}

fn build_tcp_conn(now: Instant) -> (Conn, TcpListener) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let socket = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let config = build_client_tls_config(None, Arc::new(SystemClock)).unwrap();
    let name = ServerName::try_from("127.0.0.1").unwrap();
    let tls = ClientConnection::new(config, name).unwrap();
    let tcp = TcpConn::new(Token(FIRST_TCP), socket, TlsMux::new(tls, now));
    (Conn::new(Link::Tcp(Box::new(tcp)), now), listener)
}

fn build_loop() -> (NetLoop, Sender<Command>, Receiver<LoadResult>) {
    let (commands, received) = mpsc::channel();
    let (results, loads) = mpsc::channel();
    let net_loop = NetLoop::new(
        received,
        results,
        WakeProxy::default(),
        Transports::TCP_ONLY,
    )
    .unwrap();
    (net_loop, commands, loads)
}

fn spawn_flooding_peer(flood: usize) -> FloodingPeer {
    let server_key = [0x44; 32];
    let now_secs = SystemClock.unix_secs().unwrap();
    let cert = build_delegation(
        &TEST_KEY,
        9,
        now_secs - 60,
        now_secs + 86_400,
        derive_pubkey(&server_key),
        &[DelegationSan::Ipv4([127, 0, 0, 1])],
    )
    .unwrap();
    let config = build_server_tls_config(cert, &server_key, Arc::new(SystemClock)).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let (go, go_rx) = mpsc::channel();
    let (written_tx, written) = mpsc::channel();
    thread::spawn(move || {
        let (socket, _) = listener.accept().unwrap();
        let mut tls = StreamOwned::new(ServerConnection::new(config).unwrap(), socket);
        while tls.conn.is_handshaking() {
            if tls.conn.complete_io(&mut tls.sock).is_err() {
                return;
            }
        }
        if go_rx.recv().is_err() {
            return;
        }
        let ping = MuxFrameHeader::new(0, MUX_KIND_PING, 0)
            .unwrap()
            .to_le_bytes();
        let pings: Vec<u8> = ping.iter().copied().cycle().take(flood).collect();
        tls.write_all(&pings).unwrap();
        tls.flush().unwrap();
        written_tx.send(()).unwrap();
        let _ = go_rx.recv();
    });
    FloodingPeer {
        address,
        go,
        written,
    }
}

fn connect_live(net_loop: &mut NetLoop, address: SocketAddr, jobs: Vec<Job>) -> Token {
    let config =
        build_client_tls_config(Some(derive_pubkey(&TEST_KEY)), Arc::new(SystemClock)).unwrap();
    let conn = net_loop
        .connect_tcp(address, config, "127.0.0.1", Instant::now())
        .unwrap();
    let token = Token(net_loop.next_token - 1);
    let key = OriginKey {
        host: Host::Ip(address.ip()),
        port: address.port(),
        expected: Some(derive_pubkey(&TEST_KEY)),
    };
    net_loop.origins.insert(
        key,
        Origin {
            jobs,
            phase: Phase::Live {
                main: conn,
                side: None,
            },
        },
    );
    token
}

/// Runs turns on real readiness until every live connection holds the delegation of its server.
fn complete_handshakes(net_loop: &mut NetLoop) {
    let mut events = Events::with_capacity(EVENT_CAPACITY);
    for _ in 0..1000 {
        let is_connected = net_loop.origins.values().all(
            |origin| matches!(&origin.phase, Phase::Live { main, .. } if main.publisher.is_some()),
        );
        if is_connected {
            return;
        }
        net_loop
            .poll
            .poll(&mut events, Some(Duration::from_millis(10)))
            .unwrap();
        assert!(net_loop.run_turn(&events, Instant::now(), TURN_BUDGET));
    }
    panic!("the handshakes end");
}

/// Waits on the poll of the loop until the socket of `token` holds `len` unread bytes, so a row reads the flood
/// whatever the moment the kernel delivers it.
fn wait_unread(net_loop: &mut NetLoop, token: Token, len: usize) {
    let mut events = Events::with_capacity(EVENT_CAPACITY);
    let mut buffer = vec![0; len];
    for _ in 0..1000 {
        let unread = find_tcp(&mut net_loop.origins, token)
            .unwrap()
            .peek_unread_len(&mut buffer);
        if unread >= len {
            return;
        }
        net_loop
            .poll
            .poll(&mut events, Some(Duration::from_millis(10)))
            .unwrap();
    }
    panic!("the flood arrives");
}

fn wait_udp_readable(net_loop: &mut NetLoop) {
    let mut events = Events::with_capacity(EVENT_CAPACITY);
    for _ in 0..1000 {
        net_loop
            .poll
            .poll(&mut events, Some(Duration::from_millis(10)))
            .unwrap();
        if events
            .iter()
            .any(|event| event.token() == UDP_TOKENS[0] && event.is_readable())
        {
            return;
        }
    }
    panic!("the datagrams arrive");
}
