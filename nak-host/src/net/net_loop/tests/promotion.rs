use std::collections::HashSet;
use std::ops::{Deref, DerefMut};

use bytes::{Bytes, BytesMut};
use quinn_proto::crypto::rustls::QuicServerConfig;
use quinn_proto::{Connection, ConnectionHandle, Dir, Event, ServerConfig, StreamEvent, StreamId};

use nak_abi::queue::SQE_QUIC_ONLY;
use nak_abi::wire::{
    MAX_RESPONSE_BYTES, OUTCOME_OK, ResponseHeader, TRANSPORT_ERR_CONNECT_FAILED, TRANSPORT_ERR_QUIC_UNAVAILABLE,
    WIRE_OP_QUERY,
};
use nak_transport::{KEEP_ALIVE_INTERVAL, ServerSessionStore, build_server_quic_config};

use super::calls::{build_call_job, build_quic_only_call};
use super::streams::{build_head, build_stream_job};
use super::tcp_peer::{ClientRig, POLL_WAIT, SECS_PER_DAY, SERVER_KEY, WAIT_TURNS, build_test_delegation};
use super::*;
use crate::net::KeySource;
use crate::net::job::PictureFetch;
use crate::net::test_support::build_pin;

const QUIC_SERVER: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 9000);
const QUIC_CLIENT: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 50_000);
const OTHER_PUBLISHER_KEY: [u8; 32] = [0x2a; 32];
const DEADLINE_TURNS: usize = 100;
const SMALL_PICTURE_BYTES: usize = 4;

#[test]
fn a_tcp_win_keeps_an_unanswered_quic_attempt_until_its_handshake_timeout_and_loads_on_tcp() {
    let mut rig = Rig::start(Some(derive_pubkey(&TEST_KEY)), build_quic_server(&TEST_KEY));
    let started = rig.now;
    rig.race(vec![rig.create_job(1)], rig.build_quic_client());
    rig.win_on_tcp();
    rig.tcp.answer_all();
    rig.run_until(|rig| rig.loads_len() == 1);
    assert_eq!(rig.take_results(), [(1, Ok(()))]);
    assert_eq!(rig.live_transports(), Some((Transport::Tcp, Some(Transport::Quic))));
    for _ in 0..DEADLINE_TURNS {
        if rig.live_transports() == Some((Transport::Tcp, None)) {
            break;
        }
        let next = rig.find_next_deadline().expect("the loop holds a deadline");
        rig.now = rig.now.max(next);
        rig.turn();
    }
    assert_eq!(rig.live_transports(), Some((Transport::Tcp, None)));
    assert_eq!(rig.now, started + HANDSHAKE_TIMEOUT);
    assert!(rig.take_results().is_empty());
}

#[test]
fn a_quic_handshake_after_a_tcp_win_takes_the_next_job_while_the_job_in_flight_completes_on_tcp() {
    let mut rig = Rig::start(Some(derive_pubkey(&TEST_KEY)), build_quic_server(&TEST_KEY));
    rig.race(vec![rig.create_job(1)], rig.build_quic_client());
    rig.win_on_tcp();
    rig.run_until(|rig| rig.tcp.held_len() == 1);
    rig.exchange_quic();
    rig.turn();
    assert_eq!(rig.live_transports(), Some((Transport::Quic, Some(Transport::Tcp))));
    rig.add_job(2);
    rig.turn();
    assert_eq!(rig.find_sent_transport(2), Some(Transport::Quic));
    rig.tcp.answer_all();
    rig.run_until(|rig| rig.loads_len() == 1);
    assert_eq!(rig.take_results(), [(1, Ok(()))]);
    assert_eq!(rig.live_transports(), Some((Transport::Quic, None)));
    assert_eq!(rig.find_sent_transport(2), Some(Transport::Quic));
}

#[test]
fn a_tcp_connection_without_a_job_leaves_in_the_turn_quic_takes_over() {
    let mut rig = Rig::start(Some(derive_pubkey(&TEST_KEY)), build_quic_server(&TEST_KEY));
    rig.race(vec![rig.create_job(1)], rig.build_quic_client());
    rig.win_on_tcp();
    rig.tcp.answer_all();
    rig.run_until(|rig| rig.loads_len() == 1);
    assert_eq!(rig.take_results(), [(1, Ok(()))]);
    rig.exchange_quic();
    rig.turn();
    assert_eq!(rig.live_transports(), Some((Transport::Quic, None)));
}

#[test]
fn a_quic_attempt_that_fails_after_a_tcp_win_leaves_the_load_on_tcp_without_an_error() {
    let rows = [
        ("a crypto alert of the peer", build_quic_server_without_nak_1()),
        ("a key the pin refuses", build_quic_server(&OTHER_PUBLISHER_KEY)),
    ];
    for (name, quic_server) in rows {
        let mut rig = Rig::start(Some(derive_pubkey(&TEST_KEY)), quic_server);
        rig.race(vec![rig.create_job(1)], rig.build_quic_client());
        rig.win_on_tcp();
        rig.run_until(|rig| rig.tcp.held_len() == 1);
        rig.exchange_quic();
        assert!(rig.is_quic_side_closed(), "{name}");
        rig.turn();
        assert_eq!(rig.live_transports(), Some((Transport::Tcp, None)), "{name}");
        assert!(rig.take_results().is_empty(), "{name}");
        rig.tcp.answer_all();
        rig.run_until(|rig| rig.loads_len() == 1);
        assert_eq!(rig.take_results(), [(1, Ok(()))], "{name}");
    }
}

#[test]
fn a_quic_attempt_of_another_publisher_leaves_an_unpinned_origin_on_tcp() {
    let mut rig = Rig::start(None, build_quic_server(&OTHER_PUBLISHER_KEY));
    rig.race(vec![rig.create_job(1)], rig.build_quic_client());
    rig.win_on_tcp();
    rig.run_until(|rig| rig.tcp.held_len() == 1);
    rig.exchange_quic();
    rig.turn();
    assert_eq!(rig.live_transports(), Some((Transport::Tcp, None)));
    assert_eq!(rig.net_loop.closing.len(), 1);
    rig.tcp.answer_all();
    rig.run_until(|rig| rig.loads_len() == 1);
    assert_eq!(rig.take_results(), [(1, Ok(()))]);
}

#[test]
fn a_lost_quic_connection_hands_the_origin_back_to_the_draining_tcp_connection_with_its_job() {
    let mut rig = Rig::start(Some(derive_pubkey(&TEST_KEY)), build_quic_server(&TEST_KEY));
    rig.race(vec![rig.create_job(1)], rig.build_quic_client());
    rig.win_on_tcp();
    rig.run_until(|rig| rig.tcp.held_len() == 1);
    rig.take_over_on_quic(2);
    rig.quic.close_all(rig.now);
    rig.exchange_quic();
    rig.turn();
    assert_eq!(rig.live_transports(), Some((Transport::Tcp, None)));
    assert_eq!(rig.find_sent_transport(2), Some(Transport::Tcp));
    rig.tcp.answer_all();
    rig.run_until(|rig| rig.loads_len() == 2);
    let mut results = rig.take_results();
    results.sort_by_key(|(ticket, _)| *ticket);
    assert_eq!(results, [(1, Ok(())), (2, Ok(()))]);
}

#[test]
fn quic_and_the_draining_tcp_connection_failing_together_race_again_with_the_jobs_without_a_byte() {
    let mut rig = Rig::start(Some(derive_pubkey(&TEST_KEY)), build_quic_server(&TEST_KEY));
    rig.race(vec![rig.create_job(1)], rig.build_quic_client());
    rig.win_on_tcp();
    rig.run_until(|rig| rig.tcp.held_len() == 1);
    rig.tcp.answer_heads();
    rig.run_until(|rig| rig.find_job(1).first_byte_at.is_some());
    rig.add_job(3);
    rig.run_until(|rig| rig.tcp.held_len() == 2);
    rig.take_over_on_quic(2);
    rig.fail_tcp();
    rig.quic.close_all(rig.now);
    rig.exchange_quic();
    rig.turn();
    assert!(matches!(rig.net_loop.origins[&rig.key].phase, Phase::Racing(_)));
    let results = rig.take_results();
    assert!(matches!(results[..], [(1, Err(LoadError::Io(_)))]), "{results:?}");
    rig.tcp.answer_all();
    rig.run_until(|rig| rig.loads_len() == 2);
    let mut results = rig.take_results();
    results.sort_by_key(|(ticket, _)| *ticket);
    assert_eq!(results, [(2, Ok(())), (3, Ok(()))]);
    assert_eq!(rig.tcp.session_count(), 2);
}

#[test]
fn a_lost_tcp_connection_retires_the_quic_attempt_in_its_handshake_and_races_again() {
    let mut rig = Rig::start(Some(derive_pubkey(&TEST_KEY)), build_quic_server(&TEST_KEY));
    rig.race(vec![rig.create_job(1)], rig.build_quic_client());
    rig.win_on_tcp();
    rig.run_until(|rig| rig.tcp.held_len() == 1);
    rig.fail_tcp();
    rig.turn();
    assert!(matches!(rig.net_loop.origins[&rig.key].phase, Phase::Racing(_)));
    assert_eq!(rig.net_loop.closing.len(), 1);
    assert!(rig.take_results().is_empty());
    rig.tcp.answer_all();
    rig.run_until(|rig| rig.loads_len() == 1);
    assert_eq!(rig.take_results(), [(1, Ok(()))]);
}

#[test]
fn an_early_quic_job_before_a_tcp_win_is_answered_once_from_tcp_and_its_quic_stream_is_stopped() {
    let mut rig = Rig::start(Some(derive_pubkey(&TEST_KEY)), build_quic_server(&TEST_KEY));
    let config = rig.build_quic_client();
    let mut first = rig.quic.connect(config.clone(), rig.now);
    rig.quic.exchange(vec![first.quic_mut().unwrap()], rig.now);
    assert!(!first.quic_mut().unwrap().connection.is_handshaking());
    rig.race(vec![rig.create_job(1)], config);
    rig.turn();
    let Some(Sent {
        stream: StreamKey::Quic(early),
        is_early: true,
    }) = rig.find_job(1).sent
    else {
        panic!("the job leaves in 0-RTT");
    };
    rig.win_on_tcp();
    assert_eq!(rig.find_sent_transport(1), Some(Transport::Tcp));
    rig.tcp.answer_all();
    rig.run_until(|rig| rig.loads_len() == 1);
    rig.exchange_quic();
    rig.turn();
    assert_eq!(rig.live_transports(), Some((Transport::Quic, None)));
    assert_eq!(rig.take_results(), [(1, Ok(()))]);
    assert!(rig.quic.stopped.contains(&early));
}

#[test]
fn a_quic_attempt_that_connects_and_closes_in_one_turn_falls_back_to_tcp() {
    let mut rig = Rig::start(Some(derive_pubkey(&TEST_KEY)), build_quic_server(&TEST_KEY));
    rig.race(vec![rig.create_job(1)], rig.build_quic_client());
    rig.exchange_quic();
    rig.quic.close_all(rig.now);
    rig.exchange_quic();
    rig.turn();
    let results = rig.take_results();
    assert!(results.is_empty(), "{results:?}");
    rig.tcp.answer_all();
    rig.run_until(|rig| rig.loads_len() == 1);
    assert_eq!(rig.take_results(), [(1, Ok(()))]);
}

#[test]
fn a_quic_attempt_that_connects_and_closes_in_one_turn_leaves_the_racing_tcp_attempt_to_load() {
    let mut rig = Rig::start(Some(derive_pubkey(&TEST_KEY)), build_quic_server(&TEST_KEY));
    rig.race(vec![rig.create_job(1)], rig.build_quic_client());
    rig.now += FALLBACK_DELAY;
    rig.turn();
    assert!(matches!(
        &rig.net_loop.origins[&rig.key].phase,
        Phase::Racing(race) if race.tcp.is_some()
    ));
    rig.exchange_quic();
    rig.quic.close_all(rig.now);
    rig.exchange_quic();
    rig.turn();
    let results = rig.take_results();
    assert!(results.is_empty(), "{results:?}");
    rig.tcp.answer_all();
    rig.run_until(|rig| rig.loads_len() == 1);
    assert_eq!(rig.take_results(), [(1, Ok(()))]);
}

#[test]
fn a_tcp_attempt_that_connects_and_fails_in_one_turn_leaves_the_racing_quic_attempt_to_win() {
    let mut rig = Rig::start(Some(derive_pubkey(&TEST_KEY)), build_quic_server(&TEST_KEY));
    rig.race(vec![rig.create_job(1)], rig.build_quic_client());
    rig.now += FALLBACK_DELAY;
    rig.send_server_flight();
    rig.fail_tcp_after_its_handshake();
    rig.turn();
    let results = rig.take_results();
    assert!(results.is_empty(), "{results:?}");
    rig.exchange_quic();
    rig.turn();
    assert_eq!(rig.live_transports(), Some((Transport::Quic, None)));
    assert_eq!(rig.find_sent_transport(1), Some(Transport::Quic));
}

#[test]
fn a_cancelled_quic_job_clears_its_probe_while_a_job_drains_on_tcp() {
    let mut rig = Rig::start(Some(derive_pubkey(&TEST_KEY)), build_quic_server(&TEST_KEY));
    rig.race(vec![rig.create_job(1)], rig.build_quic_client());
    rig.win_on_tcp();
    rig.run_until(|rig| rig.tcp.held_len() == 1);
    rig.take_over_on_quic(2);
    let deadline = rig
        .find_live_conn(Transport::Quic)
        .probe_deadline()
        .expect("a job on a reused connection arms the probe");
    rig.net_loop.cancel_job(2);
    rig.now = deadline;
    rig.turn();
    assert_eq!(rig.live_transports(), Some((Transport::Quic, Some(Transport::Tcp))));
    assert!(rig.take_results().is_empty());
}

// Catches a pinned load that opens a stream to a server of another key, and a ticket of that server that a reload uses
#[test]
fn a_quic_server_of_another_key_than_the_pin_fails_before_a_stream_and_takes_its_ticket_with_it() {
    let mut rig = Rig::start(None, build_quic_server(&OTHER_PUBLISHER_KEY));
    let pin = build_pin(derive_pubkey(&TEST_KEY));
    rig.race_on_cached_config(vec![rig.create_job(1)], Some(pin));
    rig.exchange_quic();
    rig.turn();
    let refused = LoadError::PinMismatch {
        saved: pin.host.unwrap(),
        shown: derive_pubkey(&OTHER_PUBLISHER_KEY),
        source: KeySource::Server,
    };
    assert_eq!(rig.take_results(), [(1, Err(refused))]);
    rig.exchange_quic();
    assert_eq!(rig.quic.opened, 0);
    assert!(!rig.net_loop.configs.entries.contains_key(&rig.key));
    let config = rig.find_cached_quic_config();
    let conn = rig.quic.connect(config, rig.now);
    assert!(!conn.can_send_early());
}

// Catches a server that connects and closes in one batch of datagrams, which would leave the ticket of an unjudged key
#[test]
fn a_quic_server_that_connects_and_closes_in_one_batch_is_judged_before_its_close() {
    let mut rig = Rig::start(None, build_quic_server(&OTHER_PUBLISHER_KEY));
    rig.race_on_cached_config(vec![rig.create_job(1)], Some(build_pin(derive_pubkey(&TEST_KEY))));
    rig.exchange_quic();
    rig.quic.close_all(rig.now);
    rig.exchange_quic();
    rig.turn();
    let results = rig.take_results();
    assert!(
        matches!(results[..], [(1, Err(LoadError::PinMismatch { .. }))]),
        "{results:?}"
    );
    assert!(!rig.net_loop.configs.entries.contains_key(&rig.key));

    let mut rig = Rig::start(None, build_quic_server(&TEST_KEY));
    rig.race_on_cached_config(vec![rig.create_job(1)], None);
    rig.client
        .set_cached_identity(&rig.key, Some(derive_pubkey(&OTHER_PUBLISHER_KEY)));
    rig.exchange_quic();
    rig.quic.close_all(rig.now);
    rig.exchange_quic();
    rig.turn();
    assert!(!rig.net_loop.configs.entries.contains_key(&rig.key));
}

// Catches a connection lost on its handshake timeout after its handshake ended, whose ticket was not judged
#[test]
fn a_quic_connection_retired_after_its_handshake_without_a_judged_key_takes_its_config_with_it() {
    let mut rig = Rig::start(None, build_quic_server(&TEST_KEY));
    rig.race_on_cached_config(vec![rig.create_job(1)], None);
    rig.exchange_quic();
    rig.now += HANDSHAKE_TIMEOUT;
    rig.turn();
    assert!(!rig.net_loop.configs.entries.contains_key(&rig.key));

    let mut rig = Rig::start(None, build_quic_server(&TEST_KEY));
    rig.race_on_cached_config(vec![rig.create_job(1)], None);
    rig.now += HANDSHAKE_TIMEOUT;
    rig.turn();
    assert!(rig.net_loop.configs.entries.contains_key(&rig.key));
}

// Catches a pinned load that sends its request in 0-RTT on a ticket whose key the config did not record
#[test]
fn a_pinned_origin_does_not_send_an_early_request_on_a_ticket_of_an_unrecorded_key() {
    let mut rig = Rig::start(None, build_quic_server(&TEST_KEY));
    let config = rig.find_cached_quic_config();
    let mut first = rig.quic.connect(config.clone(), rig.now);
    rig.quic.exchange(vec![first.quic_mut().unwrap()], rig.now);
    let mut job = rig.create_job(1);
    job.pin = Some(build_pin(derive_pubkey(&TEST_KEY)));
    rig.race(vec![job], config);
    rig.turn();
    assert!(rig.find_job(1).sent.is_none());
}

// Catches a QUIC side whose key differs from its TCP main and leaves its ticket in the config of the main
#[test]
fn a_quic_side_of_another_key_than_its_tcp_main_takes_the_config_of_the_origin_with_it() {
    let mut rig = Rig::start(None, build_quic_server(&OTHER_PUBLISHER_KEY));
    rig.race_on_cached_config(vec![rig.create_job(1)], None);
    rig.win_on_tcp();
    rig.run_until(|rig| rig.tcp.held_len() == 1);
    assert!(rig.net_loop.configs.entries.contains_key(&rig.key));
    rig.exchange_quic();
    rig.turn();
    assert_eq!(rig.live_transports(), Some((Transport::Tcp, None)));
    assert!(!rig.net_loop.configs.entries.contains_key(&rig.key));
}

// Catches a `quic_only` call that goes out on TCP while a QUIC attempt is in its handshake, and one that fails while that
// attempt may still connect
#[test]
fn a_quic_only_call_waits_for_the_quic_handshake_under_way_and_goes_out_on_quic() {
    let mut rig = Rig::start(Some(derive_pubkey(&TEST_KEY)), build_quic_server(&TEST_KEY));
    rig.race(vec![rig.create_job(1)], rig.build_quic_client());
    rig.win_on_tcp();
    rig.net_loop.transports = Transports::BOTH;
    rig.add_quic_only_call(2);
    rig.turn();
    assert_eq!(rig.find_sent_transport(2), None);
    assert!(rig.calls.is_empty());
    rig.exchange_quic();
    rig.turn();
    assert_eq!(rig.find_sent_transport(2), Some(Transport::Quic));
}

// Catches an attempt inside the pause, which costs a network that blocks UDP 5 s on every call
#[test]
fn a_quic_only_call_inside_the_pause_after_a_lost_quic_attempt_fails_at_once_and_starts_no_side() {
    let mut rig = Rig::start(Some(derive_pubkey(&TEST_KEY)), build_quic_server(&TEST_KEY));
    let lost_at = rig.lose_quic_attempt();
    rig.now = lost_at + QUIC_RETRY_PAUSE - Duration::from_millis(1);
    rig.add_quic_only_call(2);
    rig.turn();
    assert_eq!(rig.collect_ended_calls(), [(2, TRANSPORT_ERR_QUIC_UNAVAILABLE)]);
    assert_eq!(rig.live_transports(), Some((Transport::Tcp, None)));
}

// Catches a call held past `HANDSHAKE_TIMEOUT` or failed before it, and a pause that does not start again
#[test]
fn a_new_quic_side_that_reaches_its_handshake_timeout_fails_its_call_and_the_next_call_at_once() {
    let mut rig = Rig::start(Some(derive_pubkey(&TEST_KEY)), build_quic_server(&TEST_KEY));
    let lost_at = rig.lose_quic_attempt();
    rig.now = lost_at + QUIC_RETRY_PAUSE;
    rig.add_quic_only_call(2);
    rig.turn();
    assert_eq!(rig.live_transports(), Some((Transport::Tcp, Some(Transport::Quic))));
    rig.now += HANDSHAKE_TIMEOUT - Duration::from_millis(1);
    rig.turn();
    assert!(rig.calls.is_empty());
    rig.now += Duration::from_millis(1);
    rig.turn();
    assert_eq!(rig.collect_ended_calls(), [(2, TRANSPORT_ERR_QUIC_UNAVAILABLE)]);
    rig.add_quic_only_call(3);
    rig.turn();
    let ended = [(2, TRANSPORT_ERR_QUIC_UNAVAILABLE), (3, TRANSPORT_ERR_QUIC_UNAVAILABLE)];
    assert_eq!(rig.collect_ended_calls(), ended);
    assert_eq!(rig.live_transports(), Some((Transport::Tcp, None)));
}

// Catches a side that fails in the turn after its start and finds the earlier loss, so its call waits
#[test]
fn a_new_quic_side_that_fails_in_the_turn_after_its_start_fails_its_call_and_the_next_call_at_once() {
    let mut rig = Rig::start(Some(derive_pubkey(&TEST_KEY)), build_quic_server_without_nak_1());
    let lost_at = rig.lose_quic_attempt();
    rig.now = lost_at + QUIC_RETRY_PAUSE;
    rig.add_quic_only_call(2);
    rig.turn();
    rig.attach_quic_side();
    rig.exchange_quic();
    rig.turn();
    assert_eq!(rig.collect_ended_calls(), [(2, TRANSPORT_ERR_QUIC_UNAVAILABLE)]);
    rig.add_quic_only_call(3);
    rig.turn();
    let ended = [(2, TRANSPORT_ERR_QUIC_UNAVAILABLE), (3, TRANSPORT_ERR_QUIC_UNAVAILABLE)];
    assert_eq!(rig.collect_ended_calls(), ended);
    assert_eq!(rig.live_transports(), Some((Transport::Tcp, None)));
}

// Catches an attempt that does not start and leaves its call waiting on the earlier loss
#[test]
fn a_quic_side_that_does_not_start_fails_its_call_in_that_turn_and_starts_the_pause() {
    let (_commands, received) = mpsc::channel();
    let (results, loads) = mpsc::channel();
    let mut net_loop = NetLoop::new(received, results, WakeProxy::default(), Transports::BOTH).unwrap();
    let lost_at = Instant::now();
    let now = lost_at + QUIC_RETRY_PAUSE;
    let config = build_client_tls_config(None, Arc::new(SystemClock), Arc::default()).unwrap();
    let tls = ClientConnection::new(config, ServerName::try_from("127.0.0.1").unwrap()).unwrap();
    let (socket, _peer) = MemorySocket::pair();
    let tcp = TcpConn::new_in_memory(Token(FIRST_TCP), socket, TlsMux::new(tls, lost_at), lost_at);
    let mut origin = Origin {
        jobs: vec![build_quic_only_call(1, now)],
        phase: Phase::Live {
            main: Conn::new(Link::Tcp(Box::new(tcp)), lost_at),
            side: None,
        },
        pin: None,
        busy_tokens: BUSY_BUCKET_HALVES,
        quic_lost_at: Some(lost_at),
    };
    let key = OriginKey {
        host: Host::Ip(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        port: 1,
        expected: None,
    };
    assert!(net_loop.step_origin(&key, &mut origin, now));
    assert!(matches!(origin.phase, Phase::Live { side: None, .. }));
    assert_eq!(origin.quic_lost_at, Some(now));
    let ended: Vec<_> = (loads.try_iter())
        .map(|result| match result.kind {
            NetEventKind::Call(call) => (result.ticket, call.code),
            _ => panic!("the row sends a call"),
        })
        .collect();
    assert_eq!(ended, [(1, TRANSPORT_ERR_QUIC_UNAVAILABLE)]);
}

// Catches a call lacking the bit that sends Initials behind every call of an app on a network that blocks UDP
#[test]
fn a_call_without_quic_only_past_the_pause_starts_no_quic_side() {
    let mut rig = Rig::start(Some(derive_pubkey(&TEST_KEY)), build_quic_server(&TEST_KEY));
    let lost_at = rig.lose_quic_attempt();
    rig.now = lost_at + QUIC_RETRY_PAUSE;
    let mut call = build_call_job(2, WIRE_OP_QUERY, 1, rig.now);
    call.retry_at = Some(rig.now + Duration::from_secs(1));
    rig.find_origin().jobs.push(call);
    rig.turn();
    assert_eq!(rig.find_sent_transport(2), None);
    assert_eq!(rig.live_transports(), Some((Transport::Tcp, None)));
}

// Catches a call of another key that starts an attempt before it fails
#[test]
fn a_quic_only_call_of_another_key_past_the_pause_fails_and_starts_no_quic_side() {
    let mut rig = Rig::start(Some(derive_pubkey(&TEST_KEY)), build_quic_server(&TEST_KEY));
    let lost_at = rig.lose_quic_attempt();
    rig.now = lost_at + QUIC_RETRY_PAUSE;
    let mut call = build_quic_only_call(2, rig.now);
    call.pin = Some(build_pin(derive_pubkey(&OTHER_PUBLISHER_KEY)));
    rig.find_origin().jobs.push(call);
    rig.turn();
    assert_eq!(rig.collect_ended_calls(), [(2, TRANSPORT_ERR_CONNECT_FAILED)]);
    assert_eq!(rig.live_transports(), Some((Transport::Tcp, None)));
}

// Catches a hand-back to the TCP side that skips the pause, or one after which the origin does not try QUIC again
#[test]
fn a_lost_quic_main_handed_back_to_its_tcp_side_starts_the_pause() {
    let mut rig = Rig::start(Some(derive_pubkey(&TEST_KEY)), build_quic_server(&TEST_KEY));
    rig.net_loop.transports = Transports::BOTH;
    rig.race(vec![rig.create_job(1)], rig.build_quic_client());
    rig.win_on_tcp();
    rig.run_until(|rig| rig.tcp.held_len() == 1);
    rig.take_over_on_quic(2);
    rig.quic.close_all(rig.now);
    rig.exchange_quic();
    rig.turn();
    assert_eq!(rig.live_transports(), Some((Transport::Tcp, None)));
    rig.add_quic_only_call(3);
    rig.turn();
    assert_eq!(rig.collect_ended_calls(), [(3, TRANSPORT_ERR_QUIC_UNAVAILABLE)]);
    rig.now += QUIC_RETRY_PAUSE;
    rig.add_quic_only_call(4);
    rig.turn();
    assert_eq!(rig.live_transports(), Some((Transport::Tcp, Some(Transport::Quic))));
    assert_eq!(rig.collect_ended_calls(), [(3, TRANSPORT_ERR_QUIC_UNAVAILABLE)]);
}

// Catches a client started on TCP only that opens a QUIC attempt once the pause is over
#[test]
fn a_quic_only_call_past_the_pause_on_a_client_without_quic_fails_and_starts_no_quic_side() {
    let mut rig = Rig::start(Some(derive_pubkey(&TEST_KEY)), build_quic_server(&TEST_KEY));
    let lost_at = rig.lose_quic_attempt();
    rig.net_loop.transports = Transports::TCP_ONLY;
    rig.now = lost_at + QUIC_RETRY_PAUSE;
    rig.add_quic_only_call(2);
    rig.turn();
    assert_eq!(rig.collect_ended_calls(), [(2, TRANSPORT_ERR_QUIC_UNAVAILABLE)]);
    assert_eq!(rig.live_transports(), Some((Transport::Tcp, None)));
}

// Catches a TCP `main` past its delegation that starts a QUIC attempt while it drains its sent jobs
#[test]
fn a_tcp_main_past_its_delegation_starts_no_quic_side() {
    let mut rig = Rig::start(Some(derive_pubkey(&TEST_KEY)), build_quic_server(&TEST_KEY));
    let lost_at = rig.lose_quic_attempt();
    rig.now = lost_at + QUIC_RETRY_PAUSE;
    rig.find_live_conn(Transport::Tcp).not_after = Some(0);
    rig.add_quic_only_call(2);
    rig.turn();
    assert_eq!(rig.live_transports(), Some((Transport::Tcp, None)));
    assert_eq!(rig.collect_ended_calls(), [(2, TRANSPORT_ERR_QUIC_UNAVAILABLE)]);
}

// Catches a mismatched-key call stalling behind a handshaking QUIC `side` connection that `step_quic_side` cannot promote
#[test]
fn a_call_of_another_key_fails_at_once_beside_a_quic_side_in_its_handshake() {
    let mut rig = Rig::start(Some(derive_pubkey(&TEST_KEY)), build_quic_server(&TEST_KEY));
    rig.race(vec![rig.create_job(1)], rig.build_quic_client());
    rig.win_on_tcp();
    let mut other = build_call_job(2, WIRE_OP_QUERY, 1, rig.now);
    other.pin = Some(build_pin(OTHER_KEY));
    rig.net_loop.transports = Transports::BOTH;
    rig.find_origin().jobs.push(other);
    rig.turn();
    assert_eq!(rig.collect_ended_calls(), [(2, TRANSPORT_ERR_CONNECT_FAILED)]);
}

// Catches a QUIC connection that stays silent past the idle time of a NAT while a long call is out
#[test]
fn a_quic_connection_pings_at_its_keep_alive_time_while_a_long_call_is_out() {
    let mut rig = Rig::start(Some(derive_pubkey(&TEST_KEY)), build_quic_server(&TEST_KEY));
    rig.race(vec![rig.create_job(1)], rig.build_quic_client());
    rig.win_on_tcp();
    rig.take_over_on_quic(2);
    assert_eq!(rig.find_live_conn(Transport::Quic).ping_deadline(), None);
    let mut long = build_call_job(3, WIRE_OP_QUERY, 1, rig.now);
    long.deadline = Some(rig.now + Duration::from_secs(60));
    if let JobKind::Query(call) = &mut long.kind {
        call.timeout = Duration::from_secs(60);
    }
    rig.find_origin().jobs.push(long);
    rig.turn();
    assert_eq!(rig.find_sent_transport(3), Some(Transport::Quic));
    // The peer in memory runs no timer of its delayed ACKs, so the probe of the reused connection gets no answer here
    rig.find_live_conn(Transport::Quic).clear_probe();
    let count_pings = |rig: &mut Rig| {
        let conn = rig.find_live_conn(Transport::Quic).quic_mut().unwrap();
        conn.connection.stats().frame_tx.ping
    };
    let deadline = (rig.find_live_conn(Transport::Quic).ping_deadline()).unwrap();
    let pings = count_pings(&mut rig);
    rig.now = deadline;
    rig.turn();
    let next = rig.find_live_conn(Transport::Quic).ping_deadline();
    assert_eq!(next, Some(deadline + KEEP_ALIVE_INTERVAL));
    rig.exchange_quic();
    assert!(count_pings(&mut rig) > pings);
}

// Catches a QUIC keep-alive PING that does not arm the 5 s liveness probe (leaving an open stream silent until the
// 60 s IDLE_TIMEOUT when the server dies or restarts) or that uses the 250 ms idle-reuse floor and drops a live stream
// over a 500 ms ACK gap
#[test]
fn a_silent_server_after_a_quic_keep_alive_ping_fails_at_the_probe_deadline() {
    let mut rig = Rig::start(Some(derive_pubkey(&TEST_KEY)), build_quic_server(&TEST_KEY));
    rig.race(vec![rig.create_job(1)], rig.build_quic_client());
    rig.win_on_tcp();
    rig.take_over_on_quic(2);
    open_quic_stream(&mut rig, 3);
    rig.quic.write_streams(&build_head(0).to_le_bytes());
    rig.exchange_quic();
    rig.turn();
    assert_eq!(rig.calls.len(), 1);
    assert_eq!(rig.calls[0].0, 3);
    assert_eq!(rig.calls[0].1.code, 0);

    let ping_at = (rig.find_live_conn(Transport::Quic).ping_deadline()).unwrap();
    rig.now = ping_at;
    rig.turn();
    let probe_at =
        (rig.find_live_conn(Transport::Quic).probe_deadline()).expect("a keep-alive PING arms the liveness probe");
    assert_eq!(probe_at, ping_at + HANDSHAKE_TIMEOUT);

    // A 500 ms ACK gap past the old 250 ms idle-reuse floor must leave the open stream live and clear the probe once a
    // peer frame arrives
    rig.now = ping_at + Duration::from_millis(500);
    rig.turn();
    assert_eq!(rig.calls.len(), 1);
    rig.quic.write_streams(b"ok");
    rig.exchange_quic();
    rig.turn();
    assert_eq!(rig.find_live_conn(Transport::Quic).probe_deadline(), None);

    // On the next silent interval, the server drops every datagram after the PING, so the open stream must end at
    // `next_ping_at + HANDSHAKE_TIMEOUT` rather than waiting for the full 60 s idle timeout
    let next_ping_at = (rig.find_live_conn(Transport::Quic).ping_deadline()).unwrap();
    rig.now = next_ping_at;
    rig.turn();
    let next_probe_at = (rig.find_live_conn(Transport::Quic).probe_deadline())
        .expect("the next keep-alive PING arms the liveness probe");
    assert_eq!(next_probe_at, next_ping_at + HANDSHAKE_TIMEOUT);

    rig.now = next_probe_at - Duration::from_millis(1);
    rig.turn();
    assert_eq!(rig.calls.len(), 1);

    rig.now = next_probe_at;
    rig.turn();
    assert_eq!(
        rig.collect_ended_calls(),
        [(3, 0), (3, TRANSPORT_ERR_RESET_OR_TRUNCATED)]
    );
}

// Catches a QUIC read that hands on the first packet of a batch, which halves the speed of a bulk stream
#[test]
fn a_quic_read_hands_on_the_bytes_of_its_whole_batch() {
    let mut rig = Rig::start(Some(derive_pubkey(&TEST_KEY)), build_quic_server(&TEST_KEY));
    rig.race(vec![rig.create_job(1)], rig.build_quic_client());
    rig.win_on_tcp();
    rig.take_over_on_quic(2);
    open_quic_stream(&mut rig, 3);
    rig.quic.write_streams(&build_head(0).to_le_bytes());
    rig.exchange_quic();
    rig.turn();
    assert_eq!(rig.calls.last().unwrap().1.body.len(), 0);
    rig.quic.write_streams(&[b'q'; 256 * 1024]);
    rig.exchange_quic();
    for _ in 0..2 {
        rig.commands
            .send(Command::ReadStream {
                ticket: 3,
                max_len: 64 * 1024,
            })
            .unwrap();
        rig.turn();
        assert_eq!(rig.calls.last().unwrap().1.body.len(), 64 * 1024);
    }
    assert_eq!(rig.calls.len(), 3);
}

// Catches a stream open on TCP that the promotion to QUIC ends, while a new call goes out on QUIC
#[test]
fn a_stream_open_on_tcp_keeps_its_connection_past_the_promotion_to_quic_and_ends_there() {
    let mut rig = Rig::start(Some(derive_pubkey(&TEST_KEY)), build_quic_server(&TEST_KEY));
    rig.race(vec![build_stream_job(1, 64, rig.now)], rig.build_quic_client());
    rig.win_on_tcp();
    rig.run_until(|rig| rig.tcp.held_len() == 1);
    rig.tcp.answer_calls(build_head(0), b"", false);
    rig.run_until(|rig| rig.calls.len() == 1);
    rig.take_over_on_quic(2);
    rig.turn();
    assert_eq!(rig.find_sent_transport(1), Some(Transport::Tcp));
    assert_eq!(rig.calls.len(), 1);
    rig.tcp.answer_calls(build_head(0), b"tail", true);
    rig.commands
        .send(Command::ReadStream { ticket: 1, max_len: 64 })
        .unwrap();
    rig.run_until(|rig| rig.calls.len() == 3);
    let ends: Vec<_> = (rig.calls.iter())
        .map(|(_, result)| (result.body.len(), result.flags & CQE_MORE))
        .collect();
    assert_eq!(ends, [(0, CQE_MORE), (4, CQE_MORE), (0, 0)]);
    rig.run_until(|rig| rig.live_transports() == Some((Transport::Quic, None)));
}

// Catches a TCP side past its delegation that keeps its streams, and an expiry that waits on a later turn, such as the
// ping of a quiet stream
#[test]
fn a_tcp_side_past_its_delegation_ends_its_streams_and_the_expiry_wakes_the_loop() {
    let mut rig = Rig::start(Some(derive_pubkey(&TEST_KEY)), build_quic_server(&TEST_KEY));
    rig.race(vec![build_stream_job(1, 64, rig.now)], rig.build_quic_client());
    rig.win_on_tcp();
    rig.run_until(|rig| rig.tcp.held_len() == 1);
    rig.tcp.answer_calls(build_head(0), b"", false);
    rig.run_until(|rig| rig.calls.len() == 1);
    let unix_secs = SystemClock.unix_secs().unwrap();
    let not_after = rig.find_live_conn(Transport::Tcp).not_after.replace(unix_secs);
    assert_eq!(rig.find_next_deadline(), Some(rig.now));
    rig.find_live_conn(Transport::Tcp).not_after = not_after;
    rig.take_over_on_quic(2);
    rig.find_live_conn(Transport::Tcp).not_after = Some(0);
    rig.turn();
    assert_eq!(
        rig.collect_ended_calls(),
        [(1, 0), (1, TRANSPORT_ERR_RESET_OR_TRUNCATED)]
    );
}

// Catches a connection past its delegation that hands on the bytes of the turn of its expiry before it ends its streams
#[test]
fn a_quic_connection_past_its_delegation_ends_its_stream_before_the_bytes_of_that_turn() {
    let mut rig = Rig::start(Some(derive_pubkey(&TEST_KEY)), build_quic_server(&TEST_KEY));
    rig.race(vec![rig.create_job(1)], rig.build_quic_client());
    rig.win_on_tcp();
    rig.take_over_on_quic(2);
    open_quic_stream(&mut rig, 3);
    rig.quic.write_streams(&build_head(0).to_le_bytes());
    rig.exchange_quic();
    rig.turn();
    rig.commands
        .send(Command::ReadStream { ticket: 3, max_len: 64 })
        .unwrap();
    rig.turn();
    rig.quic.write_streams(b"abc");
    rig.exchange_quic();
    rig.find_live_conn(Transport::Quic).not_after = Some(0);
    rig.turn();
    let results: Vec<_> = (rig.calls.iter())
        .filter(|(ticket, _)| *ticket == 3)
        .map(|(_, result)| (result.code, result.body.len()))
        .collect();
    assert_eq!(results, [(0, 0), (TRANSPORT_ERR_RESET_OR_TRUNCATED, 0)]);
}

// Catches an end that arrives in the turn its connection closes and stays in the job, so the guest gets
// `ResetOrTruncated` for a stream that ended
#[test]
fn a_stream_that_ends_as_its_quic_connection_closes_hands_on_its_last_chunk_and_its_end() {
    let mut rig = Rig::start(Some(derive_pubkey(&TEST_KEY)), build_quic_server(&TEST_KEY));
    rig.race(vec![rig.create_job(1)], rig.build_quic_client());
    rig.win_on_tcp();
    rig.take_over_on_quic(2);
    open_quic_stream(&mut rig, 3);
    rig.quic.write_streams(&build_head(0).to_le_bytes());
    rig.exchange_quic();
    rig.turn();
    rig.commands
        .send(Command::ReadStream { ticket: 3, max_len: 64 })
        .unwrap();
    rig.turn();
    let calls = rig.calls.len();
    rig.quic.write_streams(b"tail");
    rig.quic.finish_streams();
    rig.exchange_quic();
    let now = rig.now;
    rig.quic.close_all(now);
    rig.exchange_quic();
    rig.turn();
    let results: Vec<_> = (rig.calls[calls..].iter())
        .filter(|(ticket, _)| *ticket == 3)
        .map(|(_, result)| (result.body.len(), result.flags & CQE_MORE))
        .collect();
    assert_eq!(results, [(4, CQE_MORE), (0, 0)]);
}

// Catches a head that arrives in the turn its connection expires and reaches the guest as an open stream, and a read
// that reads fresh bytes from a connection past its delegation
#[test]
fn a_quic_connection_past_its_delegation_hands_on_no_head_and_no_read_of_that_turn() {
    for has_head in [false, true] {
        let mut rig = Rig::start(Some(derive_pubkey(&TEST_KEY)), build_quic_server(&TEST_KEY));
        rig.race(vec![rig.create_job(1)], rig.build_quic_client());
        rig.win_on_tcp();
        rig.take_over_on_quic(2);
        open_quic_stream(&mut rig, 3);
        rig.quic.write_streams(&build_head(0).to_le_bytes());
        rig.exchange_quic();
        if has_head {
            rig.turn();
            rig.quic.write_streams(b"fresh");
            rig.exchange_quic();
            rig.commands
                .send(Command::ReadStream { ticket: 3, max_len: 64 })
                .unwrap();
        }
        rig.find_live_conn(Transport::Quic).not_after = Some(0);
        rig.turn();
        let results: Vec<_> = (rig.calls.iter())
            .filter(|(ticket, _)| *ticket == 3)
            .map(|(_, result)| (result.code, result.body.len()))
            .collect();
        let expected = if has_head {
            vec![(0, 0), (TRANSPORT_ERR_RESET_OR_TRUNCATED, 0)]
        } else {
            vec![(TRANSPORT_ERR_RESET_OR_TRUNCATED, 0)]
        };
        assert_eq!(results, expected, "{has_head}");
    }
}

// Catches a TCP connection that carries 112 streams and fails a stream that may go only on QUIC while a QUIC handshake
// runs
#[test]
fn a_stream_for_quic_only_waits_for_the_quic_side_of_a_crowded_tcp_connection() {
    let mut rig = Rig::start(Some(derive_pubkey(&TEST_KEY)), build_quic_server(&TEST_KEY));
    rig.race(vec![rig.create_job(1)], rig.build_quic_client());
    rig.win_on_tcp();
    let now = rig.now;
    let streams = (10..122).map(|ticket| build_stream_job(ticket, 64, now));
    rig.find_origin().jobs.extend(streams);
    rig.run_until(|rig| rig.tcp.held_len() == 113);
    let mut quic_only = build_stream_job(200, 64, now);
    if let JobKind::Stream(request) = &mut quic_only.kind {
        request.flags = SQE_QUIC_ONLY;
    }
    rig.net_loop.transports = Transports::BOTH;
    rig.find_origin().jobs.push(quic_only);
    rig.turn();
    assert!(rig.calls.iter().all(|(ticket, _)| *ticket != 200));
    rig.take_over_on_quic(2);
    assert_eq!(rig.find_sent_transport(200), Some(Transport::Quic));
}

// Catches a read of 0 bytes that hands on a chunk of a QUIC stream, and a QUIC keep-alive that stays on after the stream
// that needed it closes
#[test]
fn a_quic_read_of_0_bytes_hands_on_nothing_and_a_closed_stream_stops_the_pings() {
    let mut rig = Rig::start(Some(derive_pubkey(&TEST_KEY)), build_quic_server(&TEST_KEY));
    rig.race(vec![rig.create_job(1)], rig.build_quic_client());
    rig.win_on_tcp();
    rig.take_over_on_quic(2);
    open_quic_stream(&mut rig, 3);
    let head = build_head(0).to_le_bytes();
    rig.quic.write_streams(&[&head[..], &[b'q'; 128 * 1024]].concat());
    rig.exchange_quic();
    rig.turn();
    assert_eq!(rig.calls.len(), 1);
    assert!(rig.find_live_conn(Transport::Quic).ping_deadline().is_some());
    rig.commands
        .send(Command::ReadStream { ticket: 3, max_len: 0 })
        .unwrap();
    rig.turn();
    assert_eq!(rig.calls.len(), 1);
    rig.commands.send(Command::Cancel { ticket: 3 }).unwrap();
    rig.turn();
    assert_eq!(rig.find_live_conn(Transport::Quic).ping_deadline(), None);
}

// Catches a held picture on the TCP side that waits for the next event of that connection once the admitted picture on
// QUIC ends or its connection dies, which leaves the instance without an admitted picture until the hold runs out
#[test]
fn a_held_picture_on_the_tcp_side_is_admitted_in_the_turn_the_admitted_picture_on_quic_ends() {
    for is_lost in [false, true] {
        let mut rig = Rig::start(Some(derive_pubkey(&TEST_KEY)), build_quic_server(&TEST_KEY));
        rig.race(vec![build_picture_job(1, rig.now)], rig.build_quic_client());
        rig.win_on_tcp();
        rig.run_until(|rig| rig.tcp.held_len() == 1);
        rig.exchange_quic();
        rig.turn();
        let job = build_picture_job(2, rig.now);
        rig.find_origin().jobs.push(job);
        rig.turn();
        assert_eq!(rig.find_sent_transport(2), Some(Transport::Quic));
        rig.exchange_quic();
        let head = build_picture_head(SMALL_PICTURE_BYTES as u32);
        rig.quic.write_streams(&head.to_le_bytes());
        rig.exchange_quic();
        rig.turn();
        assert!(rig.find_job(2).is_admitted_picture(), "{is_lost}");
        let head = build_picture_head(PICTURE_BYTES_BUDGET as u32);
        rig.tcp.answer_calls(head, b"", false);
        rig.run_until(|rig| rig.find_job(1).is_held_picture());
        if is_lost {
            let now = rig.now;
            rig.quic.close_all(now);
        } else {
            rig.quic.write_streams(&[7; SMALL_PICTURE_BYTES]);
        }
        rig.exchange_quic();
        rig.turn();
        assert!(rig.find_job(1).is_admitted_picture(), "{is_lost}");
        let ended: Vec<_> = rig.calls.iter().map(|(ticket, _)| *ticket).collect();
        assert_eq!(ended, [2], "{is_lost}");
    }
}

fn open_quic_stream(rig: &mut Rig, ticket: u64) {
    let job = build_stream_job(ticket, 64 * 1024, rig.now);
    rig.find_origin().jobs.push(job);
    rig.turn();
    assert_eq!(rig.find_sent_transport(ticket), Some(Transport::Quic));
    rig.exchange_quic();
}

fn build_picture_job(ticket: u64, now: Instant) -> Job {
    let request = CallRequest {
        wire_op: WIRE_OP_QUERY,
        flags: 0,
        instance: 1,
        slug: String::new(),
        path: Bytes::from_static(b"/photo.jpg"),
        meta: Vec::new(),
        body: Bytes::new(),
        content_type: 0,
        recv_len: MAX_RESPONSE_BYTES,
        timeout: LOAD_TIMEOUT,
        deadline: now + LOAD_TIMEOUT,
        takes_digest: false,
        renews_deadline: false,
    };
    let kind = JobKind::Picture(Box::new(PictureFetch::new(request)));
    Job::new(ticket, kind, "/", now)
}

fn build_picture_head(body_len_hint: u32) -> ResponseHeader {
    ResponseHeader {
        outcome: OUTCOME_OK,
        body_len_hint,
        ..ResponseHeader::default()
    }
}

struct Rig {
    client: ClientRig,
    key: OriginKey,
    quic: QuicPeer,
}

impl Rig {
    fn start(expected: Option<[u8; 32]>, quic_server: Arc<ServerConfig>) -> Self {
        let client = ClientRig::start(Instant::now());
        let key = OriginKey {
            host: Host::Ip(IpAddr::V4(Ipv4Addr::LOCALHOST)),
            port: client.tcp.address.port(),
            expected,
        };
        Self {
            client,
            key,
            quic: QuicPeer::new(quic_server),
        }
    }

    fn build_quic_client(&self) -> ClientConfig {
        build_client_quic_config(self.key.expected, Arc::new(SystemClock), Arc::default()).unwrap()
    }

    fn race(&mut self, jobs: Vec<Job>, quic_config: ClientConfig) {
        let tcp_config = build_client_tls_config(self.key.expected, Arc::new(SystemClock), Arc::default()).unwrap();
        let now = self.now;
        let race = Box::new(Race {
            address: self.tcp.address,
            remaining: VecDeque::new(),
            server_name: "127.0.0.1".to_owned(),
            racer: ConnectRacer::new(now),
            quic: Some(self.quic.connect(quic_config, now)),
            tcp: None,
            quic_error: None,
            tcp_error: None,
            last_error: None,
            tcp_config,
            quic_refused: Arc::default(),
            tcp_refused: Arc::default(),
        });
        let key = self.key.clone();
        self.net_loop.origins.insert(
            key,
            Origin {
                jobs,
                phase: Phase::Racing(race),
                pin: None,
                busy_tokens: BUSY_BUCKET_HALVES,
                quic_lost_at: None,
            },
        );
    }

    fn race_on_cached_config(&mut self, jobs: Vec<Job>, pin: Option<PinExpectation>) {
        let config = self.find_cached_quic_config();
        self.race(jobs, config);
        self.find_origin().pin = pin;
    }

    fn find_cached_quic_config(&mut self) -> ClientConfig {
        let unix_secs = SystemClock.unix_secs().unwrap();
        let configs = self.client.net_loop.configs.find_or_build(&self.key, unix_secs);
        configs.unwrap().quic
    }

    fn win_on_tcp(&mut self) {
        self.now += FALLBACK_DELAY;
        self.run_until(|rig| rig.live_transports().is_some());
        assert_eq!(self.live_transports(), Some((Transport::Tcp, Some(Transport::Quic))));
    }

    /// Leaves load 1 held on TCP and the origin without QUIC from the returned time.
    fn lose_quic_attempt(&mut self) -> Instant {
        self.net_loop.transports = Transports::BOTH;
        self.race(vec![self.create_job(1)], self.build_quic_client());
        self.win_on_tcp();
        self.run_until(|rig| rig.tcp.held_len() == 1);
        self.now += HANDSHAKE_TIMEOUT;
        self.turn();
        assert_eq!(self.live_transports(), Some((Transport::Tcp, None)));
        self.now
    }

    /// Replaces the real QUIC side opened toward the silent port with an in-memory peer so the test drives its
    /// handshake.
    fn attach_quic_side(&mut self) {
        let config = self.build_quic_client();
        let now = self.now;
        let conn = self.quic.connect(config, now);
        let key = self.key.clone();
        let opened = match &mut self.find_origin().phase {
            Phase::Live { side, .. } => side.take().expect("the call opened a QUIC side"),
            Phase::Resolving | Phase::Racing(_) => panic!("the origin is live"),
        };
        self.net_loop.retire_conn(&key, opened, now);
        self.find_origin().install_quic_side(conn);
    }

    fn add_quic_only_call(&mut self, ticket: u64) {
        let call = build_quic_only_call(ticket, self.now);
        self.find_origin().jobs.push(call);
    }

    fn take_over_on_quic(&mut self, ticket: u64) {
        self.exchange_quic();
        self.turn();
        assert_eq!(self.live_transports(), Some((Transport::Quic, Some(Transport::Tcp))));
        self.add_job(ticket);
        self.turn();
        assert_eq!(self.find_sent_transport(ticket), Some(Transport::Quic));
    }

    fn exchange_quic(&mut self) {
        let Self { client, quic, .. } = self;
        let clients = client
            .net_loop
            .origins
            .values_mut()
            .flat_map(|origin| origin.phase.conns_mut())
            .filter_map(Conn::quic_mut)
            .collect();
        quic.exchange(clients, client.now);
    }

    fn fail_tcp(&mut self) {
        let tcp = self.find_live_conn(Transport::Tcp).tcp_mut().unwrap();
        tcp.fail(AttemptError::Connect("the row drops the connection".to_owned()));
    }

    /// The client turn runs before `serve`, so the client has not read the flight when this returns.
    fn send_server_flight(&mut self) {
        let mut events = Events::with_capacity(EVENT_CAPACITY);
        let now = self.now;
        for _ in 0..WAIT_TURNS {
            self.net_loop.poll.poll(&mut events, Some(POLL_WAIT)).unwrap();
            assert!(self.net_loop.run_turn(&events, now, TURN_BUDGET));
            self.tcp.serve();
            if self.tcp.has_sent_server_flight() {
                return;
            }
        }
        panic!("the server writes its flight");
    }

    /// Reads the flight outside a turn, so the next turn takes `Connected` and `Failed` from one `take_signals`.
    fn fail_tcp_after_its_handshake(&mut self) {
        let mut buffer = vec![0; TCP_READ_BUFFER_BYTES];
        let mut events = Events::with_capacity(EVENT_CAPACITY);
        let now = self.now;
        for _ in 0..WAIT_TURNS {
            let tcp = self.find_live_conn(Transport::Tcp).tcp_mut().unwrap();
            tcp.read_socket(&mut buffer, now, TURN_BUDGET.tcp_bytes);
            if tcp.is_handshake_done() {
                tcp.fail(AttemptError::Connect("the server closes after its flight".to_owned()));
                return;
            }
            self.net_loop.poll.poll(&mut events, Some(POLL_WAIT)).unwrap();
        }
        panic!("the client reads the flight of the server");
    }

    fn find_live_conn(&mut self, transport: Transport) -> &mut Conn {
        self.find_origin()
            .phase
            .conns_mut()
            .find(|conn| conn.transport() == transport)
            .expect("the origin holds a connection of this transport")
    }

    fn is_quic_side_closed(&mut self) -> bool {
        let conn = self.find_live_conn(Transport::Quic);
        conn.quic_mut().unwrap().connection.is_closed()
    }

    fn find_sent_transport(&self, ticket: u64) -> Option<Transport> {
        self.find_job(ticket).sent.map(|sent| sent.stream.transport())
    }
}

impl Deref for Rig {
    type Target = ClientRig;

    fn deref(&self) -> &ClientRig {
        &self.client
    }
}

impl DerefMut for Rig {
    fn deref_mut(&mut self) -> &mut ClientRig {
        &mut self.client
    }
}

/// A QUIC server in memory whose datagrams move only when the row calls `exchange`, so a handshake completes in the
/// turn the row picks.
#[rustfmt::skip]
struct QuicPeer {
    client   : Endpoint,
    server   : Endpoint,
    conns    : Vec<(ConnectionHandle, Connection)>,
    stopped  : HashSet<StreamId>,
    opened   : usize,
    accepted : Vec<StreamId>,
}

impl QuicPeer {
    fn new(server_config: Arc<ServerConfig>) -> Self {
        let config = Arc::new(EndpointConfig::default());
        Self {
            client: Endpoint::new(Arc::clone(&config), None, true, None),
            server: Endpoint::new(config, Some(server_config), true, None),
            conns: Vec::new(),
            stopped: HashSet::new(),
            opened: 0,
            accepted: Vec::new(),
        }
    }

    fn connect(&mut self, config: ClientConfig, now: Instant) -> Conn {
        let (handle, connection) = self.client.connect(now, config, QUIC_SERVER, "127.0.0.1").unwrap();
        Conn::new(Link::Quic(QuicConn::new(0, handle, connection)), now)
    }

    fn exchange(&mut self, mut clients: Vec<&mut QuicConn>, now: Instant) {
        let Self {
            client: client_endpoint,
            server: server_endpoint,
            conns,
            stopped,
            opened,
            accepted,
        } = self;
        let mut buffer = Vec::new();
        loop {
            let mut has_moved = false;
            let mut to_client = Vec::new();
            for client in &mut clients {
                while let Some(event) = client.connection.poll_endpoint_events() {
                    if let Some(reply) = client_endpoint.handle_event(client.handle, event) {
                        client.connection.handle_event(reply);
                    }
                }
                while let Some(transmit) = client.connection.poll_transmit(now, 1, &mut buffer) {
                    let datagram = BytesMut::from(&buffer[..transmit.size]);
                    buffer.clear();
                    has_moved = true;
                    let event = server_endpoint.handle(now, QUIC_CLIENT, None, None, datagram, &mut buffer);
                    match event {
                        Some(DatagramEvent::NewConnection(incoming)) => {
                            match server_endpoint.accept(incoming, now, &mut buffer, None) {
                                Ok(accepted) => conns.push(accepted),
                                Err(error) => {
                                    to_client.extend(error.response.map(|reply| BytesMut::from(&buffer[..reply.size])))
                                }
                            }
                        }
                        Some(DatagramEvent::ConnectionEvent(handle, event)) => {
                            if let Some((_, server)) = conns.iter_mut().find(|(at, _)| *at == handle) {
                                server.handle_event(event);
                            }
                        }
                        Some(DatagramEvent::Response(reply)) => {
                            to_client.push(BytesMut::from(&buffer[..reply.size]));
                        }
                        None => {}
                    }
                    buffer.clear();
                }
            }
            for (handle, server) in conns.iter_mut() {
                while let Some(event) = server.poll() {
                    match event {
                        Event::Stream(StreamEvent::Opened { dir: Dir::Bi }) => {
                            while let Some(id) = server.streams().accept(Dir::Bi) {
                                *opened += 1;
                                accepted.push(id);
                            }
                        }
                        Event::Stream(StreamEvent::Stopped { id, .. }) => {
                            stopped.insert(id);
                        }
                        _ => {}
                    }
                }
                while let Some(event) = server.poll_endpoint_events() {
                    if let Some(reply) = server_endpoint.handle_event(*handle, event) {
                        server.handle_event(reply);
                    }
                }
                while let Some(transmit) = server.poll_transmit(now, 1, &mut buffer) {
                    to_client.push(BytesMut::from(&buffer[..transmit.size]));
                    buffer.clear();
                }
            }
            has_moved |= !to_client.is_empty();
            for datagram in to_client {
                let event = client_endpoint.handle(now, QUIC_SERVER, None, None, datagram, &mut buffer);
                buffer.clear();
                if let Some(DatagramEvent::ConnectionEvent(handle, event)) = event
                    && let Some(client) = clients.iter_mut().find(|client| client.handle == handle)
                {
                    client.connection.handle_event(event);
                }
            }
            if !has_moved {
                return;
            }
        }
    }

    /// Writes `bytes` on every stream the peer accepted, as far as the window of the client lets it.
    fn write_streams(&mut self, bytes: &[u8]) {
        for (_, server) in &mut self.conns {
            for &id in &self.accepted {
                let _ = server.send_stream(id).write(bytes);
            }
        }
    }

    fn finish_streams(&mut self) {
        for (_, server) in &mut self.conns {
            for &id in &self.accepted {
                let _ = server.send_stream(id).finish();
            }
        }
    }

    fn close_all(&mut self, now: Instant) {
        for (_, server) in &mut self.conns {
            server.close(now, VarInt::from_u32(0), Bytes::new());
        }
    }
}

fn build_quic_server(publisher_key: &[u8; 32]) -> Arc<ServerConfig> {
    let clock: Arc<dyn Clock> = Arc::new(SystemClock);
    let not_after = clock.unix_secs().unwrap() + SECS_PER_DAY;
    let sessions = Arc::new(ServerSessionStore::new(not_after, 1024, Arc::clone(&clock)));
    let cert = build_test_delegation(publisher_key);
    build_server_quic_config(cert, &SERVER_KEY, sessions, 1000, clock).unwrap()
}

/// A QUIC server whose TLS offers another protocol, so its handshake ends with the crypto alert of a missing ALPN.
fn build_quic_server_without_nak_1() -> Arc<ServerConfig> {
    let cert = build_test_delegation(&TEST_KEY);
    let tls = build_server_tls_config(cert, &SERVER_KEY, Arc::new(SystemClock)).unwrap();
    let mut tls = (*tls).clone();
    tls.alpn_protocols = vec![b"nak/0".to_vec()];
    let crypto = QuicServerConfig::try_from(Arc::new(tls)).unwrap();
    Arc::new(ServerConfig::with_crypto(Arc::new(crypto)))
}
