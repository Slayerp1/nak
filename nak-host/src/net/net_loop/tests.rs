use std::net::TcpListener;

use nak_abi::wire::MUX_FILE_INITIAL_CREDIT;

use nak_transport::FALLBACK_DELAY;

use super::*;
use crate::net::LoadPayload;

const NOW_SECS: u64 = 1_795_737_600;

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
        phase: Phase::Live(conn),
    };
    let (results, loads) = mpsc::channel();
    origin.expire_jobs(now + LOAD_TIMEOUT, &results, &WakeProxy::default());
    let expired = loads.try_recv().unwrap();
    assert_eq!(expired.ticket, 7);
    assert!(matches!(
        expired.payload,
        LoadPayload::Image(Err(LoadError::TimedOut))
    ));
    let Phase::Live(conn) = &mut origin.phase else {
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

fn build_tcp_conn(now: Instant) -> (Conn, TcpListener) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let socket = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let config = build_client_tls_config(None, Arc::new(SystemClock)).unwrap();
    let name = ServerName::try_from("127.0.0.1").unwrap();
    let tls = ClientConnection::new(config, name).unwrap();
    let tcp = TcpConn::new(Token(FIRST_TCP), socket, TlsMux::new(tls, now));
    (Conn::new(Link::Tcp(Box::new(tcp)), now), listener)
}
