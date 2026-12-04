use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use nakd::ServerLimits;

use super::test_support::{LocalServer, connect_client, create_folder, wait_for_result};
use super::{Fetched, LoadPayload, LoadResult, NetClient, RemoteAddress, Transports};
use crate::measure::{measure, measure_timed_batch};
use crate::sandbox::test_support::{NOP, TEST_KEY, sign_code};

const TRANSPORTS: [(&str, Transports); 2] = [
    ("QUIC", Transports::QUIC_ONLY),
    ("TCP", Transports::TCP_ONLY),
];
#[rustfmt::skip]
const OPEN_CONNECTION_IMAGES: [ImageRow; 3] = [
    ImageRow { label: "1 KiB",  code_words: 256,         loads: 200 },
    ImageRow { label: "64 KiB", code_words: 16 * 1024,   loads: 100 },
    ImageRow { label: "4 MiB",  code_words: 1024 * 1024, loads: 10  },
];
const SMALL_CODE_WORDS: usize = 256;
const NEW_CONNECTION_LOADS: usize = 20;
const RESUMED_LOADS: usize = 50;

#[test]
#[ignore]
fn measure_net_loads_on_an_open_connection() {
    for row in OPEN_CONNECTION_IMAGES {
        let image = sign_code(&vec![NOP; row.code_words]);
        let folder = create_folder(
            &format!("measure-{}", row.code_words),
            &[("index.nak", &image)],
        );
        let server = LocalServer::start(&folder.path, &TEST_KEY);
        let remote = server.parse_link("/");
        for (transport, transports) in TRANSPORTS {
            let (net, loads) = connect_client(transports);
            let mut ticket = 0;
            let name = format!(
                "net load of a {} image on an open connection, {transport}",
                row.label
            );
            measure(&name, "load", || {
                for _ in 0..row.loads {
                    ticket += 1;
                    load(&net, &loads, &remote, ticket, image.len());
                }
                row.loads as u64
            });
        }
    }
}

#[test]
#[ignore]
fn measure_net_first_load_on_a_new_connection() {
    let image = sign_code(&vec![NOP; SMALL_CODE_WORDS]);
    let folder = create_folder("measure-handshake", &[("index.nak", &image)]);
    let server = LocalServer::start_with_limits(&folder.path, &TEST_KEY, build_loopback_limits());
    let warm = LocalServer::start_with_limits(&folder.path, &TEST_KEY, build_loopback_limits());
    let remote = server.parse_link("/");
    let warm_remote = warm.parse_link("/");
    for (transport, transports) in TRANSPORTS {
        let name = format!("net first load of a 1 KiB image on a new connection, {transport}");
        measure_timed_batch(&name, "load", NEW_CONNECTION_LOADS as u64, |samples| {
            (0..samples)
                .map(|_| {
                    // @INVARIANT A load to another origin starts the thread of each client, so the timed load holds
                    // the race and the whole handshake of its origin
                    let clients: Vec<(NetClient, Receiver<LoadResult>)> = (0..NEW_CONNECTION_LOADS)
                        .map(|_| {
                            let (net, loads) = connect_client(transports);
                            load(&net, &loads, &warm_remote, 1, image.len());
                            (net, loads)
                        })
                        .collect();
                    let started = Instant::now();
                    for (net, loads) in &clients {
                        assert!(!load(net, loads, &remote, 2, image.len()));
                    }
                    started.elapsed()
                })
                .collect()
        });
    }
}

#[test]
#[ignore]
fn measure_net_first_load_resumed_with_0rtt() {
    let image = sign_code(&vec![NOP; SMALL_CODE_WORDS]);
    let folder = create_folder("measure-0rtt", &[("index.nak", &image)]);
    let server = LocalServer::start_with_limits(&folder.path, &TEST_KEY, build_loopback_limits());
    let remote = server.parse_link("/");
    let (net, loads) = connect_client(Transports::QUIC_ONLY);
    let mut ticket = 1;
    load(&net, &loads, &remote, ticket, image.len());
    let name = "net first load of a 1 KiB image on a new connection resumed with 0-RTT, QUIC";
    measure_timed_batch(name, "load", RESUMED_LOADS as u64, |samples| {
        (0..samples)
            .map(|_| {
                let mut elapsed = Duration::ZERO;
                for _ in 0..RESUMED_LOADS {
                    net.close_connections();
                    ticket += 1;
                    let started = Instant::now();
                    let is_early = load(&net, &loads, &remote, ticket, image.len());
                    elapsed += started.elapsed();
                    assert!(is_early, "load {ticket} sends in 1-RTT");
                    // @INVARIANT The server sends the next ticket after the Finished of the client, which can arrive
                    // after the reply to a request sent in 0-RTT, so a second load on the open connection waits for it
                    ticket += 1;
                    load(&net, &loads, &remote, ticket, image.len());
                }
                elapsed
            })
            .collect()
    });
}

/// Loads `remote` once, checks that the image of `len` bytes arrived, and returns whether its request left in 0-RTT.
fn load(
    net: &NetClient,
    loads: &Receiver<LoadResult>,
    remote: &RemoteAddress,
    ticket: u64,
    len: usize,
) -> bool {
    net.load(remote, None, ticket);
    let (received, payload) = wait_for_result(loads);
    assert_eq!(received, ticket);
    let fetched = match payload {
        LoadPayload::Load(Ok(Fetched::App(fetched))) => fetched,
        LoadPayload::Load(Ok(Fetched::Catalog(_))) => panic!("load {ticket} returns a catalog"),
        LoadPayload::Load(Err(error)) => panic!("load {ticket} fails with {error}"),
        LoadPayload::Symbol(_) => panic!("load {ticket} returns a symbol file"),
    };
    assert_eq!(fetched.body.len(), len);
    fetched.sent_early
}

// @INVARIANT Every client of a row connects from 127.0.0.1, so the caps per IP sit at the cap of the whole server
fn build_loopback_limits() -> ServerLimits {
    let defaults = ServerLimits::default();
    ServerLimits {
        max_connections_per_ip: defaults.max_connections,
        max_handshakes_per_ip: u32::MAX,
        ..defaults
    }
}

#[derive(Copy, Clone)]
struct ImageRow {
    label: &'static str,
    code_words: usize,
    loads: usize,
}
