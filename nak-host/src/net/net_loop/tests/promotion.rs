use std::collections::HashSet;
use std::ops::{Deref, DerefMut};

use bytes::{Bytes, BytesMut};
use quinn_proto::crypto::rustls::QuicServerConfig;
use quinn_proto::{Connection, ConnectionHandle, Dir, Event, ServerConfig, StreamEvent, StreamId};

use nak_abi::queue::SQE_QUIC_ONLY;
use nak_abi::wire::{TRANSPORT_ERR_CONNECT_FAILED, WIRE_OP_QUERY};
use nak_transport::{KEEP_ALIVE_INTERVAL, ServerSessionStore, build_server_quic_config};

use super::calls::build_call_job;
use super::tcp_peer::{
    ClientRig, POLL_WAIT, SECS_PER_DAY, SERVER_KEY, WAIT_TURNS, build_test_delegation,
};
use super::*;
use crate::net::KeySource;
use crate::net::test_support::build_pin;

const QUIC_SERVER: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 9000);
const QUIC_CLIENT: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 50_000);
const OTHER_PUBLISHER_KEY: [u8; 32] = [0x2a; 32];
const DEADLINE_TURNS: usize = 100;

#[test]
fn a_tcp_win_keeps_an_unanswered_quic_attempt_until_its_handshake_timeout_and_loads_on_tcp() {
    let mut rig = Rig::start(Some(derive_pubkey(&TEST_KEY)), build_quic_server(&TEST_KEY));
    let started = rig.now;
    rig.race(vec![rig.create_job(1)], rig.build_quic_client());
    rig.win_on_tcp();
    rig.tcp.answer_all();
    rig.run_until(|rig| rig.loads_len() == 1);
    assert_eq!(rig.take_results(), [(1, Ok(()))]);
    assert_eq!(
        rig.live_transports(),
        Some((Transport::Tcp, Some(Transport::Quic)))
    );
    for _ in 0..DEADLINE_TURNS {
        if rig.live_transports() == Some((Transport::Tcp, None)) {
            break;
        }
        let next = rig
            .net_loop
            .find_next_deadline()
            .expect("the loop holds a deadline");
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
    assert_eq!(
        rig.live_transports(),
        Some((Transport::Quic, Some(Transport::Tcp)))
    );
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
        (
            "a crypto alert of the peer",
            build_quic_server_without_nak_1(),
        ),
        (
            "a key the pin refuses",
            build_quic_server(&OTHER_PUBLISHER_KEY),
        ),
    ];
    for (name, quic_server) in rows {
        let mut rig = Rig::start(Some(derive_pubkey(&TEST_KEY)), quic_server);
        rig.race(vec![rig.create_job(1)], rig.build_quic_client());
        rig.win_on_tcp();
        rig.run_until(|rig| rig.tcp.held_len() == 1);
        rig.exchange_quic();
        assert!(rig.is_quic_side_closed(), "{name}");
        rig.turn();
        assert_eq!(
            rig.live_transports(),
            Some((Transport::Tcp, None)),
            "{name}"
        );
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
    assert!(matches!(
        rig.net_loop.origins[&rig.key].phase,
        Phase::Racing(_)
    ));
    let results = rig.take_results();
    assert!(
        matches!(results[..], [(1, Err(LoadError::Io(_)))]),
        "{results:?}"
    );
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
    assert!(matches!(
        rig.net_loop.origins[&rig.key].phase,
        Phase::Racing(_)
    ));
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
        .find_probe_deadline()
        .expect("a job on a reused connection arms the probe");
    rig.net_loop.cancel_job(2);
    rig.now = deadline;
    rig.turn();
    assert_eq!(
        rig.live_transports(),
        Some((Transport::Quic, Some(Transport::Tcp)))
    );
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
        saved: pin,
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
    rig.race_on_cached_config(
        vec![rig.create_job(1)],
        Some(build_pin(derive_pubkey(&TEST_KEY))),
    );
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
    let mut quic_only = build_call_job(2, WIRE_OP_QUERY, 1, rig.now);
    if let JobKind::Call(call) = &mut quic_only.kind {
        call.flags = SQE_QUIC_ONLY;
    }
    rig.net_loop.transports = Transports::BOTH;
    rig.find_origin().jobs.push(quic_only);
    rig.turn();
    assert_eq!(rig.find_sent_transport(2), None);
    assert!(rig.calls.is_empty());
    rig.exchange_quic();
    rig.turn();
    assert_eq!(rig.find_sent_transport(2), Some(Transport::Quic));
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
    let ended: Vec<_> = rig
        .calls
        .iter()
        .map(|(ticket, call)| (*ticket, call.code))
        .collect();
    assert_eq!(ended, [(2, TRANSPORT_ERR_CONNECT_FAILED)]);
}

// Catches a QUIC connection that stays silent past the idle time of a NAT while a long call is out
#[test]
fn a_quic_connection_pings_at_its_keep_alive_time_while_a_long_call_is_out() {
    let mut rig = Rig::start(Some(derive_pubkey(&TEST_KEY)), build_quic_server(&TEST_KEY));
    rig.race(vec![rig.create_job(1)], rig.build_quic_client());
    rig.win_on_tcp();
    rig.take_over_on_quic(2);
    assert_eq!(
        rig.find_live_conn(Transport::Quic).find_ping_deadline(),
        None
    );
    let mut long = build_call_job(3, WIRE_OP_QUERY, 1, rig.now);
    long.deadline = rig.now + Duration::from_secs(60);
    if let JobKind::Call(call) = &mut long.kind {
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
    let deadline = (rig.find_live_conn(Transport::Quic).find_ping_deadline()).unwrap();
    let pings = count_pings(&mut rig);
    rig.now = deadline;
    rig.turn();
    let next = rig.find_live_conn(Transport::Quic).find_ping_deadline();
    assert_eq!(next, Some(deadline + KEEP_ALIVE_INTERVAL));
    rig.exchange_quic();
    assert!(count_pings(&mut rig) > pings);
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
        build_client_quic_config(self.key.expected, Arc::new(SystemClock)).unwrap()
    }

    fn race(&mut self, jobs: Vec<Job>, quic_config: ClientConfig) {
        let tcp_config = build_client_tls_config(self.key.expected, Arc::new(SystemClock)).unwrap();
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
        });
        let key = self.key.clone();
        self.net_loop.origins.insert(
            key,
            Origin {
                jobs,
                phase: Phase::Racing(race),
                pin: None,
                busy_tokens: BUSY_BUCKET_HALVES,
            },
        );
    }

    fn race_on_cached_config(&mut self, jobs: Vec<Job>, pin: Option<HostPin>) {
        let config = self.find_cached_quic_config();
        self.race(jobs, config);
        self.find_origin().pin = pin;
    }

    fn find_cached_quic_config(&mut self) -> ClientConfig {
        let now_secs = SystemClock.unix_secs().unwrap();
        let configs = self
            .client
            .net_loop
            .configs
            .find_or_build(&self.key, now_secs);
        configs.unwrap().quic
    }

    fn win_on_tcp(&mut self) {
        self.now += FALLBACK_DELAY;
        self.run_until(|rig| rig.live_transports().is_some());
        assert_eq!(
            self.live_transports(),
            Some((Transport::Tcp, Some(Transport::Quic)))
        );
    }

    fn take_over_on_quic(&mut self, ticket: u64) {
        self.exchange_quic();
        self.turn();
        assert_eq!(
            self.live_transports(),
            Some((Transport::Quic, Some(Transport::Tcp)))
        );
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
        tcp.fail(AttemptError::Connect(
            "the row drops the connection".to_owned(),
        ));
    }

    /// The client turn runs before `serve`, so the client has not read the flight when this returns.
    fn send_server_flight(&mut self) {
        let mut events = Events::with_capacity(EVENT_CAPACITY);
        let now = self.now;
        for _ in 0..WAIT_TURNS {
            self.net_loop
                .poll
                .poll(&mut events, Some(POLL_WAIT))
                .unwrap();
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
        let mut buffer = vec![0; TCP_READ_BUFFER_SIZE];
        let mut events = Events::with_capacity(EVENT_CAPACITY);
        let now = self.now;
        for _ in 0..WAIT_TURNS {
            let tcp = self.find_live_conn(Transport::Tcp).tcp_mut().unwrap();
            tcp.read_socket(&mut buffer, now, TURN_BUDGET.tcp_bytes);
            if tcp.is_handshake_done() {
                tcp.fail(AttemptError::Connect(
                    "the server closes after its flight".to_owned(),
                ));
                return;
            }
            self.net_loop
                .poll
                .poll(&mut events, Some(POLL_WAIT))
                .unwrap();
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
        self.find_job(ticket)
            .sent
            .map(|sent| sent.stream.transport())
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
    client  : Endpoint,
    server  : Endpoint,
    conns   : Vec<(ConnectionHandle, Connection)>,
    stopped : HashSet<StreamId>,
    opened  : usize,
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
        }
    }

    fn connect(&mut self, config: ClientConfig, now: Instant) -> Conn {
        let (handle, connection) = self
            .client
            .connect(now, config, QUIC_SERVER, "127.0.0.1")
            .unwrap();
        Conn::new(Link::Quic(QuicConn::new(0, handle, connection)), now)
    }

    fn exchange(&mut self, mut clients: Vec<&mut QuicConn>, now: Instant) {
        let Self {
            client: client_endpoint,
            server: server_endpoint,
            conns,
            stopped,
            opened,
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
                    let event =
                        server_endpoint.handle(now, QUIC_CLIENT, None, None, datagram, &mut buffer);
                    match event {
                        Some(DatagramEvent::NewConnection(incoming)) => {
                            match server_endpoint.accept(incoming, now, &mut buffer, None) {
                                Ok(accepted) => conns.push(accepted),
                                Err(error) => to_client.extend(
                                    error
                                        .response
                                        .map(|reply| BytesMut::from(&buffer[..reply.size])),
                                ),
                            }
                        }
                        Some(DatagramEvent::ConnectionEvent(handle, event)) => {
                            if let Some((_, server)) =
                                conns.iter_mut().find(|(at, _)| *at == handle)
                            {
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
                            while server.streams().accept(Dir::Bi).is_some() {
                                *opened += 1;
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
                let event =
                    client_endpoint.handle(now, QUIC_SERVER, None, None, datagram, &mut buffer);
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
