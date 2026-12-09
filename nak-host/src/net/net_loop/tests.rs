use std::io::Write;
use std::net::{TcpListener, UdpSocket as StdUdpSocket};

use mio::net::TcpStream;
use rustls::{ServerConnection, StreamOwned};

use nak_abi::delegation::DelegationSan;
use nak_abi::wire::{
    Flight1RequestHeader, MUX_FILE_INITIAL_CREDIT, MUX_KIND_PING, MuxFrameHeader, TRANSPORT_ERR_CONNECT_FAILED,
    TRANSPORT_ERR_RESET_OR_TRUNCATED, WIRE_OP_QUERY,
};
use nak_pack::{build_delegation, derive_pubkey};
use nak_transport::{FALLBACK_DELAY, ValidityRefusal, build_server_tls_config};

use super::*;
use crate::net::job::LOAD_TIMEOUT;
use crate::net::test_support::{bind_silent_port, build_host_pin, build_pin};
use crate::net::{KeySource, NetEventKind};
use crate::sandbox::test_support::TEST_KEY;

use tcp_peer::{ClientRig, SECS_PER_DAY, TcpPeer};

mod calls;
mod hostile;
mod prefetch;
mod promotion;
mod streams;
mod tcp_peer;

const NOW_SECS: u64 = 1_795_737_600;
const TEST_BUDGET: TurnBudget = TurnBudget {
    tcp_bytes: 4 * 1024,
    udp_datagrams: 1,
};
const FLOOD_BUDGETS: usize = 8;
const FLOOD_BYTES: usize = FLOOD_BUDGETS * TEST_BUDGET.tcp_bytes;
const JUNK_DATAGRAMS: usize = 100;
const OTHER_KEY: [u8; 32] = [0x5c; 32];

#[test]
fn a_lost_address_reports_a_tls_failure_and_moves_on_with_the_tcp_error_after_a_connect_failure() {
    let tls = |alert: &str| Some(AttemptError::Tls(alert.to_owned()));
    let connect = |reason: &str| Some(AttemptError::Connect(reason.to_owned()));
    let earlier = Some(LoadError::Connect("earlier".to_owned()));
    let expired = ValidityRefusal::Expired { not_after: 1, now: 2 };
    let refused = LoadError::PinMismatch {
        saved: build_host_pin(OTHER_KEY),
        shown: [3; 32],
        source: KeySource::Server,
    };
    let rows = [
        (
            "a pin mismatch before a key mismatch",
            Some(AttemptError::PinRefused(refused.clone())),
            Some(AttemptError::KeyMismatch),
            None,
            LossVerdict::Fail(refused),
        ),
        (
            "a key mismatch before another TLS error",
            tls("DecryptError"),
            Some(AttemptError::KeyMismatch),
            None,
            LossVerdict::Fail(LoadError::KeyMismatch),
        ),
        (
            "a TLS error before a connect error",
            connect("refused"),
            tls("CertificateExpired"),
            None,
            LossVerdict::Fail(LoadError::Tls("CertificateExpired".to_owned())),
        ),
        (
            "the dates of a delegation on QUIC before another TLS error on TCP",
            Some(AttemptError::Validity(expired)),
            tls("BadCertificate"),
            None,
            LossVerdict::Fail(LoadError::Validity(expired)),
        ),
        (
            "a TLS error on QUIC",
            tls("NoApplicationProtocol"),
            connect("refused"),
            earlier.clone(),
            LossVerdict::Fail(LoadError::Tls("NoApplicationProtocol".to_owned())),
        ),
        (
            "the refusal of TCP over the timeout of QUIC",
            connect("the handshake timed out"),
            Some(AttemptError::Refused("refused".to_owned())),
            earlier.clone(),
            LossVerdict::TryNext(LoadError::Connect("refused".to_owned())),
        ),
        (
            "an earlier connect error kept",
            None,
            None,
            earlier.clone(),
            LossVerdict::TryNext(LoadError::Connect("earlier".to_owned())),
        ),
        (
            "no answer on both transports",
            Some(AttemptError::Unanswered),
            Some(AttemptError::Unanswered),
            None,
            LossVerdict::TryNext(LoadError::Unanswered),
        ),
        (
            "a stalled TLS handshake over a transport without an answer",
            Some(AttemptError::Unanswered),
            connect("connection handshake timed out"),
            None,
            LossVerdict::TryNext(LoadError::Connect("connection handshake timed out".to_owned())),
        ),
        (
            "an earlier connect error over an address without an answer",
            Some(AttemptError::Unanswered),
            Some(AttemptError::Unanswered),
            earlier.clone(),
            LossVerdict::TryNext(LoadError::Connect("earlier".to_owned())),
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
    let mut net_loop = NetLoop::new(received, results, WakeProxy::default(), Transports::BOTH).unwrap();
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, 9));
    let key = OriginKey {
        host: Host::Ip(address.ip()),
        port: address.port(),
        expected: None,
    };
    let now = Instant::now();
    let mut race = net_loop.start_race(&key, address, VecDeque::new(), None, now).unwrap();
    let action = race.racer.handle_timeout(now + FALLBACK_DELAY);
    net_loop.apply_racer_action(&key, &mut race, action, now);
    let tcp = race.tcp.take().expect("the fallback starts TCP");
    let mut origin = Origin {
        jobs: Vec::new(),
        phase: Phase::Resolving,
        pin: None,
        busy_tokens: BUSY_BUCKET_HALVES,
        quic_lost_at: None,
    };
    let refused = AttemptError::Refused("refused".to_owned());
    net_loop.lose(&key, &mut race, Transport::Tcp, refused, &mut origin, tcp, now);
    assert!(race.quic.is_none());
    assert_eq!(race.racer, ConnectRacer::Lost);
}

// Catches a server that drops every packet failing with the text of a stalled handshake, or before TCP had its 5 s
#[test]
fn a_server_silent_on_both_transports_fails_the_load_as_unanswered_when_the_tcp_handshake_times_out() {
    let mut rig = ClientRig::start(Instant::now());
    let started = rig.now;
    rig.race_to_peer();
    for at in [FALLBACK_DELAY, HANDSHAKE_TIMEOUT] {
        rig.now = started + at;
        rig.turn_without_events();
    }
    assert!(rig.take_results().is_empty());
    rig.now = started + FALLBACK_DELAY + HANDSHAKE_TIMEOUT;
    rig.turn_without_events();
    assert_eq!(rig.take_results(), [(1, Err(LoadError::Unanswered))]);
}

// Catches a server that accepts TCP and stalls in TLS reported as a server that did not answer
#[test]
fn a_server_that_accepts_tcp_and_stalls_in_tls_keeps_the_handshake_timeout_of_its_connect_error() {
    let mut rig = ClientRig::start(Instant::now());
    let started = rig.now;
    rig.race_to_peer();
    rig.now = started + FALLBACK_DELAY;
    rig.run_mute_until(|rig| match &rig.find_origin().phase {
        Phase::Racing(race) => race.tcp.as_ref().is_some_and(|tcp| !tcp.is_unanswered()),
        Phase::Resolving | Phase::Live { .. } => false,
    });
    rig.now = started + FALLBACK_DELAY + HANDSHAKE_TIMEOUT;
    rig.turn_without_events();
    let stalled = LoadError::Connect("connection handshake timed out".to_owned());
    assert_eq!(rig.take_results(), [(1, Err(stalled))]);
}

#[test]
fn a_cached_config_lasts_until_the_end_of_its_delegation_and_the_least_used_of_64_goes_first() {
    let key = |port: u16| OriginKey {
        host: Host::Ip(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        port,
        expected: None,
    };
    let mut cache = ConfigCache::new(Arc::new(SystemClock));
    let first = cache.find_or_build(&key(1), NOW_SECS).unwrap();
    cache.record_not_after(&key(1), NOW_SECS + 10);
    let kept = cache.find_or_build(&key(1), NOW_SECS + 9).unwrap();
    assert!(Arc::ptr_eq(&first.tcp, &kept.tcp));
    let fresh = cache.find_or_build(&key(1), NOW_SECS + 10).unwrap();
    assert!(!Arc::ptr_eq(&first.tcp, &fresh.tcp));

    let mut cache = ConfigCache::new(Arc::new(SystemClock));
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
    let mut job = Job::new(7, JobKind::Load, "/", now);
    job.mark_sent(
        Sent {
            stream: StreamKey::Tcp(stream),
            is_early: false,
        },
        40,
        Instant::now(),
    );
    let mut origin = Origin {
        jobs: vec![job],
        phase: Phase::Live { main: conn, side: None },
        pin: None,
        busy_tokens: BUSY_BUCKET_HALVES,
        quic_lost_at: None,
    };
    let (results, loads) = mpsc::channel();
    origin.expire_jobs(now + LOAD_TIMEOUT, &results, &WakeProxy::default());
    let expired = loads.try_recv().unwrap();
    assert_eq!(expired.ticket, 7);
    assert!(matches!(expired.kind, NetEventKind::Load(Err(LoadError::TimedOut))));
    let Phase::Live { main: conn, .. } = &mut origin.phase else {
        panic!("the phase stays live");
    };
    let mut scratch = vec![0; TLS_MUX_SCRATCH_BYTES];
    assert_eq!(conn.tcp_mut().unwrap().mux_mut().poll_write(&mut scratch), 0);
}

#[test]
fn a_loop_that_stops_on_a_poll_error_fails_the_loads_it_holds_and_the_ones_it_has_not_taken() {
    let (commands, received) = mpsc::channel();
    let (results, loads) = mpsc::channel();
    let mut net_loop = NetLoop::new(received, results, WakeProxy::default(), Transports::QUIC_ONLY).unwrap();
    let remote = RemoteAddress::parse("nak://127.0.0.1:9/").unwrap();
    net_loop.start_job(1, &remote, None, JobKind::Load, None, Instant::now());
    commands
        .send(Command::Load {
            ticket: 2,
            remote,
            pin: None,
            kind: JobKind::Symbols {
                slug: "hello".to_owned(),
            },
            cached_image: None,
        })
        .unwrap();
    net_loop.shut_down("the poll failed");
    let mut failed: Vec<u64> = loads.try_iter().map(|result| result.ticket).collect();
    failed.sort();
    assert_eq!(failed, [1, 2]);
}

// Catches unsent calls reported as stream resets, sent calls reported as connect failures, or unsent loads carrying a
// nested lost-connection prefix
#[test]
fn a_loop_that_stops_on_a_poll_error_fails_what_did_not_leave_as_a_connect_failure_and_what_left_as_a_lost_connection()
{
    let (mut net_loop, commands, loads) = build_loop();
    let remote = RemoteAddress::parse("nak://127.0.0.1:9/").unwrap();
    let now = Instant::now();
    net_loop.start_job(1, &remote, None, JobKind::Load, None, now);
    let call = |ticket| calls::build_call_job(ticket, WIRE_OP_QUERY, 1, now).kind;
    net_loop.start_job(2, &remote, None, call(2), None, now);
    net_loop.start_job(3, &remote, None, call(3), None, now);
    let origin = net_loop.origins.values_mut().next().unwrap();
    let sent = Sent {
        stream: StreamKey::Tcp(1),
        is_early: false,
    };
    origin.jobs[2].mark_sent(sent, 10, Instant::now());
    let JobKind::Query(request) = call(4) else {
        panic!("the helper builds a call");
    };
    let command = Command::Call {
        ticket: 4,
        remote,
        pin: None,
        request,
    };
    commands.send(command).unwrap();
    net_loop.shut_down("the poll failed");
    let mut ended: Vec<(u64, String)> = loads
        .try_iter()
        .map(|result| {
            let ended = match result.kind {
                NetEventKind::Load(Err(error)) => error.to_string(),
                NetEventKind::Call(call) => call.code.to_string(),
                _ => panic!("a load or a call fails"),
            };
            (result.ticket, ended)
        })
        .collect();
    ended.sort();
    let connect_failed = TRANSPORT_ERR_CONNECT_FAILED.to_string();
    let expected = [
        (1, LoadError::Connect("the poll failed".to_owned()).to_string()),
        (2, connect_failed.clone()),
        (3, TRANSPORT_ERR_RESET_OR_TRUNCATED.to_string()),
        (4, connect_failed),
    ];
    assert_eq!(ended, expected);
}

#[test]
fn a_flooded_socket_reads_one_budget_a_turn_and_the_other_connection_reads_in_between() {
    let (mut net_loop, _commands, _loads) = build_loop();
    let peers = [spawn_flooding_peer(FLOOD_BYTES), spawn_flooding_peer(FLOOD_BYTES)];
    let tokens: Vec<Token> = peers
        .iter()
        .map(|peer| connect_live(&mut net_loop, peer.address, Vec::new()))
        .collect();
    complete_handshakes(&mut net_loop);
    for peer in &peers {
        peer.flood();
    }
    for &token in &tokens {
        wait_unread(&mut net_loop, token, FLOOD_BYTES);
        net_loop.serve_tcp(token, true, false, Instant::now());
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
    let peer = spawn_flooding_peer(FLOOD_BYTES);
    let started = Instant::now();
    let job = Job::new(1, JobKind::Load, "/", started);
    let token = connect_live(&mut net_loop, peer.address, vec![job]);
    complete_handshakes(&mut net_loop);
    peer.flood();
    wait_unread(&mut net_loop, token, FLOOD_BYTES);
    net_loop.serve_tcp(token, true, false, Instant::now());
    let events = Events::with_capacity(1);
    assert!(net_loop.run_turn(&events, started + LOAD_TIMEOUT, TEST_BUDGET));
    let expired = loads.try_recv().unwrap();
    assert_eq!(expired.ticket, 1);
    assert!(matches!(expired.kind, NetEventKind::Load(Err(LoadError::TimedOut))));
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

// Catches a request that carries the fragment of its address to the server
#[test]
fn the_request_of_an_address_with_a_fragment_leaves_the_fragment_in_the_client() {
    let mut rig = ClientRig::start(Instant::now());
    let link = format!("nak://127.0.0.1:{}/app#secret", rig.tcp.address.port());
    let remote = RemoteAddress::parse(&link).unwrap();
    rig.net_loop.start_job(1, &remote, None, JobKind::Load, None, rig.now);
    rig.run_until(|rig| rig.tcp.held_len() == 1);
    let payloads = rig.tcp.collect_held_payloads();
    assert_eq!(&payloads[0][size_of::<Flight1RequestHeader>()..], b"/app");
}

// Catches a pinned load that writes its request to a server of another key, and a config of that server that outlives it
#[test]
fn a_tcp_server_of_another_key_than_the_pin_fails_the_load_before_its_request_and_drops_its_config() {
    let mut rig = ClientRig::start(Instant::now());
    let remote = format_peer_remote(rig.tcp.address);
    let pin = build_pin(OTHER_KEY);
    rig.net_loop
        .start_job(1, &remote, Some(pin), JobKind::Load, None, rig.now);
    rig.run_until(|rig| rig.loads_len() == 1);
    let refused = LoadError::PinMismatch {
        saved: pin.host.unwrap(),
        shown: derive_pubkey(&TEST_KEY),
        source: KeySource::Server,
    };
    assert_eq!(rig.take_results(), [(1, Err(refused))]);
    rig.turn();
    assert_eq!(rig.tcp.held_len(), 0);
    assert!(rig.net_loop.configs.entries.is_empty());
    assert!(rig.net_loop.origins.is_empty());
}

// Catches a pin changed by another window that the live connection of an old key keeps serving
#[test]
fn a_job_whose_pin_refuses_a_live_connection_races_a_fresh_handshake_and_shows_its_key() {
    let mut rig = ClientRig::start(Instant::now());
    let remote = format_peer_remote(rig.tcp.address);
    rig.net_loop.start_job(1, &remote, None, JobKind::Load, None, rig.now);
    rig.tcp.answer_all();
    rig.run_until(|rig| rig.loads_len() == 1);
    assert_eq!(rig.take_results(), [(1, Ok(()))]);
    assert_eq!(rig.tcp.session_count(), 1);
    let pin = build_pin(OTHER_KEY);
    rig.net_loop
        .start_job(2, &remote, Some(pin), JobKind::Load, None, rig.now);
    rig.run_until(|rig| rig.loads_len() == 1);
    let refused = LoadError::PinMismatch {
        saved: pin.host.unwrap(),
        shown: derive_pubkey(&TEST_KEY),
        source: KeySource::Server,
    };
    assert_eq!(rig.take_results(), [(2, Err(refused))]);
    assert_eq!(rig.tcp.session_count(), 2);
}

// Catches a retire that drops a job with half its reply, or answers it twice, when a pinned job meets its live connection
#[test]
fn a_job_with_half_its_reply_gets_one_result_when_a_pinned_job_retires_its_connection() {
    let mut rig = ClientRig::start(Instant::now());
    let remote = format_peer_remote(rig.tcp.address);
    rig.net_loop.start_job(1, &remote, None, JobKind::Load, None, rig.now);
    rig.run_until(|rig| rig.tcp.held_len() == 1);
    rig.tcp.answer_heads();
    rig.run_until(|rig| rig.find_job(1).first_byte_at.is_some());
    let pin = build_pin(OTHER_KEY);
    rig.net_loop
        .start_job(2, &remote, Some(pin), JobKind::Load, None, rig.now);
    rig.run_until(|rig| rig.loads_len() == 2);
    for _ in 0..3 {
        rig.turn();
    }
    let mut results = rig.take_results();
    results.sort_by_key(|(ticket, _)| *ticket);
    let refused = LoadError::PinMismatch {
        saved: pin.host.unwrap(),
        shown: derive_pubkey(&TEST_KEY),
        source: KeySource::Server,
    };
    assert_eq!(
        results,
        [
            (1, Err(LoadError::Io(RETIRED_CONNECTION.to_owned()))),
            (2, Err(refused))
        ]
    );
    assert_eq!(rig.tcp.session_count(), 2);
}

// Catches a refused key that moves the load on to the next address of the host, where the same server answers again
#[test]
fn a_pin_mismatch_on_the_first_address_fails_at_once_and_leaves_the_next_address_untried() {
    let mut rig = ClientRig::start(Instant::now());
    let mut second = TcpPeer::start();
    let key = build_peer_key(rig.tcp.address);
    let remaining = VecDeque::from([second.address]);
    let race = (rig.net_loop)
        .start_race(&key, rig.tcp.address, remaining, None, rig.now)
        .unwrap();
    let origin = Origin {
        jobs: vec![rig.create_job(1)],
        phase: Phase::Racing(race),
        pin: Some(build_pin(OTHER_KEY)),
        busy_tokens: BUSY_BUCKET_HALVES,
        quic_lost_at: None,
    };
    rig.net_loop.origins.insert(key, origin);
    rig.run_until(|rig| rig.loads_len() == 1);
    let results = rig.take_results();
    assert!(
        matches!(results[..], [(1, Err(LoadError::PinMismatch { .. }))]),
        "{results:?}"
    );
    for _ in 0..3 {
        rig.turn();
        second.serve();
    }
    assert_eq!(second.session_count(), 0);
}

// Catches a refusal for the time of the delegation that reaches the person without its dates, and the dates of a key
// other than the pinned one, which would send the person to their clock on the word of a stranger
#[test]
fn a_delegation_outside_its_dates_fails_the_load_with_those_dates_for_the_pinned_key_only() {
    let unix_secs = SystemClock.unix_secs().unwrap();
    let expired = (unix_secs - 2 * SECS_PER_DAY, unix_secs - SECS_PER_DAY);
    let rows = [
        (expired, None),
        ((unix_secs + SECS_PER_DAY, unix_secs + 2 * SECS_PER_DAY), None),
        (expired, Some(build_pin(OTHER_KEY))),
    ];
    for ((not_before, not_after), pin) in rows {
        let mut rig = ClientRig::start(Instant::now());
        rig.tcp = TcpPeer::start_valid_within(not_before, not_after);
        let key = build_peer_key(rig.tcp.address);
        let race = (rig.net_loop)
            .start_race(&key, rig.tcp.address, VecDeque::new(), None, rig.now)
            .unwrap();
        let origin = Origin {
            jobs: vec![rig.create_job(1)],
            phase: Phase::Racing(race),
            pin,
            busy_tokens: BUSY_BUCKET_HALVES,
            quic_lost_at: None,
        };
        rig.net_loop.origins.insert(key, origin);
        rig.run_until(|rig| rig.loads_len() == 1);
        let results = rig.take_results();
        if pin.is_some() {
            assert!(matches!(results[..], [(1, Err(LoadError::Tls(_)))]), "{results:?}");
            continue;
        }
        let is_dated = match &results[..] {
            [(1, Err(LoadError::Validity(ValidityRefusal::Expired { not_after: bound, .. })))] => *bound == not_after,
            [(1, Err(LoadError::Validity(ValidityRefusal::NotYetValid { not_before: bound, .. })))] => {
                *bound == not_before
            }
            _ => false,
        };
        assert!(is_dated, "{results:?}");
    }
}

// Catches a pin that reaches a racing origin on a config of another key and races on, and a resolving origin that a
// pinned job sends to a second lookup
#[test]
fn a_pinned_job_retires_a_race_on_a_config_of_another_key_and_joins_a_resolving_origin() {
    let mut rig = ClientRig::start(Instant::now());
    let remote = format_peer_remote(rig.tcp.address);
    let key = build_peer_key(rig.tcp.address);
    let pin = build_pin(derive_pubkey(&TEST_KEY));
    rig.net_loop.start_job(1, &remote, None, JobKind::Load, None, rig.now);
    assert!(matches!(rig.find_origin().phase, Phase::Racing(_)));
    rig.set_cached_identity(&key, Some(OTHER_KEY));
    let first_token = rig.net_loop.next_token;
    rig.net_loop
        .start_job(2, &remote, Some(pin), JobKind::Load, None, rig.now);
    assert_eq!(rig.net_loop.next_token, first_token + 1);
    assert_eq!(rig.net_loop.configs.entries[&key].last_identity, None);
    assert_eq!(rig.find_origin().pin, Some(pin));
    rig.tcp.answer_all();
    rig.run_until(|rig| rig.loads_len() == 2);
    assert!(rig.take_results().iter().all(|(_, result)| result.is_ok()));

    let mut rig = ClientRig::start(Instant::now());
    let remote = format_peer_remote(rig.tcp.address);
    let key = build_peer_key(rig.tcp.address);
    let unix_secs = SystemClock.unix_secs().unwrap();
    rig.net_loop.configs.find_or_build(&key, unix_secs).unwrap();
    rig.set_cached_identity(&key, Some(OTHER_KEY));
    let origin = Origin {
        jobs: vec![rig.create_job(1)],
        phase: Phase::Resolving,
        pin: None,
        busy_tokens: BUSY_BUCKET_HALVES,
        quic_lost_at: None,
    };
    rig.net_loop.origins.insert(key.clone(), origin);
    rig.net_loop
        .start_job(2, &remote, Some(pin), JobKind::Load, None, rig.now);
    let origin = rig.find_origin();
    assert!(matches!(origin.phase, Phase::Resolving));
    assert_eq!((origin.jobs.len(), origin.pin), (2, Some(pin)));
    assert!(!rig.net_loop.configs.entries.contains_key(&key));
}

// Catches a TCP connection that records a key in a config whose tickets it cannot hold, and one that keeps a config of
// another key
#[test]
fn a_tcp_connection_does_not_record_its_key_and_drops_a_config_that_holds_another_one() {
    let mut rig = ClientRig::start(Instant::now());
    let remote = format_peer_remote(rig.tcp.address);
    let key = build_peer_key(rig.tcp.address);
    rig.net_loop.start_job(1, &remote, None, JobKind::Load, None, rig.now);
    rig.tcp.answer_all();
    rig.run_until(|rig| rig.loads_len() == 1);
    assert_eq!(rig.net_loop.configs.entries[&key].last_identity, None);
    rig.net_loop.close_idle_connections(rig.now);
    rig.set_cached_identity(&key, Some(OTHER_KEY));
    rig.net_loop.start_job(2, &remote, None, JobKind::Load, None, rig.now);
    rig.run_until(|rig| rig.loads_len() == 2);
    assert!(!rig.net_loop.configs.entries.contains_key(&key));
}

// Catches a config that keeps a second key, so a ticket of one key could serve a load pinned to the other
#[test]
fn a_config_that_meets_a_second_key_on_quic_is_dropped() {
    let key = OriginKey {
        host: Host::Ip(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        port: 1,
        expected: None,
    };
    let mut cache = ConfigCache::new(Arc::new(SystemClock));
    cache.find_or_build(&key, NOW_SECS).unwrap();
    cache.record_identity(&key, PublisherIdentity::unrotated([1; 32]), Transport::Quic);
    assert_eq!(
        cache.entries[&key].last_identity,
        Some(PublisherIdentity::unrotated([1; 32]))
    );
    cache.record_identity(&key, PublisherIdentity::unrotated([1; 32]), Transport::Quic);
    assert!(cache.entries.contains_key(&key));
    cache.record_identity(&key, PublisherIdentity::unrotated([2; 32]), Transport::Quic);
    assert!(!cache.entries.contains_key(&key));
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
    let config = build_client_tls_config(None, Arc::new(SystemClock), Arc::default()).unwrap();
    let name = ServerName::try_from("127.0.0.1").unwrap();
    let tls = ClientConnection::new(config, name).unwrap();
    let tcp = TcpConn::new(Token(FIRST_TCP), socket, TlsMux::new(tls, now), now);
    (Conn::new(Link::Tcp(Box::new(tcp)), now), listener)
}

fn build_loop() -> (NetLoop, Sender<Command>, Receiver<NetEvent>) {
    let (commands, received) = mpsc::channel();
    let (results, loads) = mpsc::channel();
    let net_loop = NetLoop::new(received, results, WakeProxy::default(), Transports::TCP_ONLY).unwrap();
    (net_loop, commands, loads)
}

fn spawn_flooding_peer(flood: usize) -> FloodingPeer {
    let server_key = [0x44; 32];
    let unix_secs = SystemClock.unix_secs().unwrap();
    let cert = build_delegation(
        &TEST_KEY,
        9,
        unix_secs - 60,
        unix_secs + 86_400,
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
        let ping = MuxFrameHeader::new(0, MUX_KIND_PING, 0).unwrap().to_le_bytes();
        let pings: Vec<u8> = ping.iter().copied().cycle().take(flood).collect();
        tls.write_all(&pings).unwrap();
        tls.flush().unwrap();
        written_tx.send(()).unwrap();
        let _ = go_rx.recv();
    });
    FloodingPeer { address, go, written }
}

fn connect_live(net_loop: &mut NetLoop, address: SocketAddr, jobs: Vec<Job>) -> Token {
    let config =
        build_client_tls_config(Some(derive_pubkey(&TEST_KEY)), Arc::new(SystemClock), Arc::default()).unwrap();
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
            phase: Phase::Live { main: conn, side: None },
            pin: None,
            busy_tokens: BUSY_BUCKET_HALVES,
            quic_lost_at: None,
        },
    );
    token
}

/// Runs turns on real readiness until every live connection holds the delegation of its server.
fn complete_handshakes(net_loop: &mut NetLoop) {
    let mut events = Events::with_capacity(EVENT_CAPACITY);
    for _ in 0..1000 {
        let is_connected = net_loop
            .origins
            .values()
            .all(|origin| matches!(&origin.phase, Phase::Live { main, .. } if main.publisher.is_some()));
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

fn format_peer_remote(address: SocketAddr) -> RemoteAddress {
    RemoteAddress::parse(&format!("nak://127.0.0.1:{}/", address.port())).unwrap()
}

fn build_peer_key(address: SocketAddr) -> OriginKey {
    OriginKey {
        host: Host::Ip(address.ip()),
        port: address.port(),
        expected: None,
    }
}
