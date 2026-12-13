use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use bytes::Bytes;

use nak_abi::queue::CQE_OUTCOME_OK;
use nak_abi::wire::{CONTENT_BYTES, MAX_SQE_RECV_BYTES, MAX_SQE_SEND_BYTES_PER_FRAME, WIRE_OP_ACTION, WIRE_OP_QUERY};
use nak_pack::derive_pubkey;
use nakd::{BackendOptions, Reply, Router, Server, ServerLimits};

use super::net_loop::{BUSY_RETRIES, LOWEST_BUSY_TOKEN_HALVES};
use super::test_support::{DelayProxy, LocalServer, connect_client, create_folder, wait_for_event};
use super::{CallRequest, CallResult, Fetched, NetClient, NetEvent, NetEventKind, RemoteAddress, Transports};
use crate::measure::{measure, measure_timed_batch};
use crate::pipeline::read_guest_elf;
use crate::sandbox::test_support::{NOP, TEST_KEY, add_prefetch_record, sign_code};

const TRANSPORTS: [(&str, Transports); 2] = [("QUIC", Transports::QUIC_ONLY), ("TCP", Transports::TCP_ONLY)];
#[rustfmt::skip]
const OPEN_CONNECTION_IMAGES: [ImageRow; 3] = [
    ImageRow { label: "1 KiB",  code_words: 256,         loads: 200 },
    ImageRow { label: "64 KiB", code_words: 16 * 1024,   loads: 100 },
    ImageRow { label: "4 MiB",  code_words: 1024 * 1024, loads: 10  },
];
const SMALL_CODE_WORDS: usize = 256;
const NEW_CONNECTION_LOADS: usize = 20;
const RESUMED_LOADS: usize = 50;
const PAGE_ACTIONS: usize = 16;
const BUSY_PAGES: usize = 20;
const BUSY_BODY_BYTES: usize = 256 * 1024;
const BUSY_SERVER_MEMORIES: [usize; 3] = [1024 * 1024, 2 * 1024 * 1024, 4 * 1024 * 1024];
const PICTURE_COUNTS: [usize; 4] = [8, 16, 24, 32];
const PICTURE_BUDGETS: [usize; 3] = [8 << 20, 16 << 20, 32 << 20];
const PICTURE_ROUNDS: usize = 5;
const PICTURE_SLUG: &str = "gallery";
const THUMBNAILS: usize = 60;
const THUMBNAIL_BYTES: usize = 30 * 1024;
const PHOTO_BYTES: [usize; 4] = [3 << 20, 4 << 20, 5 << 20, 6 << 20];
const PHOTO_STRIDE: usize = 16;
const PICTURE_TIMEOUT: Duration = Duration::from_secs(30);
const WARM_PATH: &str = "/warm.bin";
const WARM_BYTES: usize = 1024;
const FIRST_PAGE_TICKET: u64 = 16;
const NOISE_SEED: u64 = 0x5EED;
const NETEM_VARIABLE: &str = "NAK_MEASURE_NETEM";
const UPLOAD_TIMEOUT: Duration = Duration::from_secs(60);
const UPLOAD_WAIT: Duration = Duration::from_secs(90);
const ROUTE_PAIRS: usize = 5;
const ROUTE_REPLY_BYTES: usize = 4096;
const ROUTE_TIMEOUT: Duration = Duration::from_secs(10);
const CACHED_LOADS: usize = 5;
const UPSTREAM_QUERIES: usize = 50;
const DOOM_IMAGE_BYTES: usize = 4_635_722;

#[test]
#[ignore]
fn measure_net_loads_on_an_open_connection() {
    for row in OPEN_CONNECTION_IMAGES {
        let image = sign_code(&vec![NOP; row.code_words]);
        let folder = create_folder(&format!("measure-{}", row.code_words), &[("index.nak", &image)]);
        let server = LocalServer::start(&folder.path, &TEST_KEY);
        let remote = server.parse_link("/");
        for (transport, transports) in TRANSPORTS {
            let (net, loads) = connect_client(transports);
            let mut ticket = 0;
            let name = format!("net load of a {} image on an open connection, {transport}", row.label);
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
                    let clients: Vec<(NetClient, Receiver<NetEvent>)> = (0..NEW_CONNECTION_LOADS)
                        .map(|_| {
                            let (net, loads) = connect_client(transports);
                            load(&net, &loads, &warm_remote, 1, image.len());
                            (net, loads)
                        })
                        .collect();
                    let started = Instant::now();
                    for (net, loads) in &clients {
                        assert!(!load(net, loads, &remote, 2, image.len()).is_early);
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
                    let is_early = load(&net, &loads, &remote, ticket, image.len()).is_early;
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

// Sends bursts of 16 concurrent actions with bodies exceeding the server memory limit so excess uploads park or receive
// gateway `Busy` and exercise client `Busy` retries
#[test]
#[ignore]
fn measure_net_busy_retries_of_a_page_of_16_actions() {
    let image = sign_code(&vec![NOP; SMALL_CODE_WORDS]);
    let folder = create_folder("measure-busy", &[("index.nak", &image)]);
    let body = Bytes::from(vec![7; BUSY_BODY_BYTES]);
    for memory in BUSY_SERVER_MEMORIES {
        let router = Router::new().action("/save", |_| Ok(Reply::bytes(Bytes::new())));
        let limits = ServerLimits {
            max_memory_bytes: memory,
            ..build_loopback_limits()
        };
        let server = LocalServer::start_with_router(&folder.path, &TEST_KEY, limits, router);
        let remote = server.parse_link("/");
        for (transport, transports) in TRANSPORTS {
            let (net, loads) = connect_client(transports);
            LOWEST_BUSY_TOKEN_HALVES.store(u32::MAX, Ordering::Relaxed);
            let mut codes = BTreeMap::new();
            let mut pages = Vec::with_capacity(BUSY_PAGES);
            let mut ticket = 0;
            for _ in 0..BUSY_PAGES {
                BUSY_RETRIES.store(0, Ordering::Relaxed);
                let started = Instant::now();
                for _ in 0..PAGE_ACTIONS {
                    ticket += 1;
                    let request = CallRequest {
                        wire_op: WIRE_OP_ACTION,
                        flags: 0,
                        instance: 1,
                        slug: String::new(),
                        path: Bytes::from_static(b"/save"),
                        meta: Vec::new(),
                        body: body.clone(),
                        content_type: CONTENT_BYTES,
                        recv_len: 64,
                        timeout: Duration::from_secs(15),
                        deadline: Instant::now() + Duration::from_secs(15),
                        takes_digest: false,
                        renews_deadline: false,
                    };
                    net.call(&remote, None, request, ticket);
                }
                let mut failed = 0;
                for _ in 0..PAGE_ACTIONS {
                    let NetEventKind::Call(result) = wait_for_event(&loads).1 else {
                        panic!("a call ends with the result of a call");
                    };
                    if result.outcome != CQE_OUTCOME_OK {
                        failed += 1;
                        *codes.entry((result.outcome, result.code)).or_insert(0) += 1;
                    }
                }
                pages.push(format!(
                    "{:.0} ms {}r {failed}f",
                    started.elapsed().as_secs_f64() * 1000.0,
                    BUSY_RETRIES.load(Ordering::Relaxed)
                ));
            }
            let lowest = LOWEST_BUSY_TOKEN_HALVES.load(Ordering::Relaxed);
            println!(
                "{PAGE_ACTIONS} actions of {} KiB at once to a server with {} KiB of memory, {transport}, {BUSY_PAGES} pages",
                BUSY_BODY_BYTES / 1024,
                memory / 1024
            );
            println!("  failed calls by (outcome, code) {codes:?}");
            println!(
                "  lowest bucket {}",
                if lowest == u32::MAX {
                    "untouched".to_owned()
                } else {
                    format!("{:.1} tokens", f64::from(lowest) / 2.0)
                }
            );
            println!("  pages in order, time, retries and failed calls {pages:?}");
        }
    }
}

#[test]
#[ignore]
fn measure_net_an_action_of_16_mib_at_a_round_trip_of_120_ms() {
    let image = sign_code(&vec![NOP; SMALL_CODE_WORDS]);
    let folder = create_folder("measure-upload", &[("index.nak", &image)]);
    let router = Router::new().action("/sink", |request| {
        let len = request.body().len() as u32;
        Ok(Reply::bytes(Bytes::copy_from_slice(&len.to_le_bytes())))
    });
    let limits = build_loopback_limits();
    let server = LocalServer::start_with_router(&folder.path, &TEST_KEY, limits, router);
    let path = DelayedPath::open(&server);
    let body = Bytes::from(vec![9; MAX_SQE_SEND_BYTES_PER_FRAME as usize]);
    for (transport, transports) in TRANSPORTS {
        let (net, loads) = connect_client(transports);
        let mut ticket = 0;
        let name = format!("net action of 16 MiB at a round trip of 120 ms, {transport}");
        measure(&name, "action", || {
            ticket += 1;
            let request = CallRequest {
                wire_op: WIRE_OP_ACTION,
                flags: 0,
                instance: 1,
                slug: String::new(),
                path: Bytes::from_static(b"/sink"),
                meta: Vec::new(),
                body: body.clone(),
                content_type: CONTENT_BYTES,
                recv_len: 64,
                timeout: UPLOAD_TIMEOUT,
                deadline: Instant::now() + UPLOAD_TIMEOUT,
                takes_digest: false,
                renews_deadline: false,
            };
            net.call(&path.link, None, request, ticket);
            let result = loads.recv_timeout(UPLOAD_WAIT).expect("the action ends");
            assert_eq!(result.ticket, ticket);
            let NetEventKind::Call(result) = result.kind else {
                panic!("an action ends with the result of a call");
            };
            assert_eq!(result.outcome, CQE_OUTCOME_OK);
            assert_eq!(result.body[..], MAX_SQE_SEND_BYTES_PER_FRAME.to_le_bytes());
            1
        });
    }
}

// Times the load of an app with the `QUERY` of its route sent when the image arrives, where the reply of the route comes
// with the image for the app with the record and takes a second round trip for the app without it
#[test]
#[ignore]
fn measure_net_route_prefetch_at_a_round_trip_of_120_ms() {
    let plain = sign_code(&vec![NOP; SMALL_CODE_WORDS]);
    let images = [("with the record", add_prefetch_record(&plain)), ("without it", plain)];
    let modes = [
        ("QUIC", Transports::QUIC_ONLY, false),
        ("QUIC resumed in 0-RTT", Transports::QUIC_ONLY, true),
        ("TCP", Transports::TCP_ONLY, false),
    ];
    for (label, image) in images {
        let has_record = label == "with the record";
        let folder = create_folder(&format!("measure-prefetch-{has_record}"), &[("index.nak", &image)]);
        let router = Router::new().query("/items", |_| Ok(Reply::bytes(Bytes::from(vec![7; ROUTE_REPLY_BYTES]))));
        let limits = build_loopback_limits();
        let server = LocalServer::start_with_router(&folder.path, &TEST_KEY, limits, router);
        let path = DelayedPath::open(&server);
        let link = path.find_link(&server, "/items");
        for (transport, transports, is_resumed) in modes {
            let (net, loads) = connect_client(transports);
            let mut ticket = 1;
            load_with_route(&net, &loads, &link, ticket, has_record);
            let name = format!("net load and query of the route at a round trip of 120 ms, {label}, {transport}");
            measure_timed_batch(&name, "load", ROUTE_PAIRS as u64, |samples| {
                (0..samples)
                    .map(|_| {
                        let mut elapsed = Duration::ZERO;
                        for _ in 0..ROUTE_PAIRS {
                            if is_resumed {
                                net.close_connections();
                            }
                            ticket += 4;
                            let started = Instant::now();
                            load_with_route(&net, &loads, &link, ticket, has_record);
                            elapsed += started.elapsed();
                            // @INVARIANT The server sends the next ticket after the Finished of the client, so a load
                            // on the open connection waits for it before the next sample resumes
                            if is_resumed {
                                load_with_route(&net, &loads, &link, ticket + 2, has_record);
                            }
                        }
                        elapsed
                    })
                    .collect()
            });
        }
    }
}

// Times full vs. cached loads at a 120 ms round trip. Uses a synthetic `doom.nak`-sized image signed by `TEST_KEY`,
// since `nakd` refuses images signed by another publisher.
#[test]
#[ignore]
fn measure_net_cached_load_at_a_round_trip_of_120_ms() {
    let hello = nak_pack::pack(&read_guest_elf("hello"), &TEST_KEY).unwrap().image;
    let large = sign_code(&vec![NOP; DOOM_IMAGE_BYTES / size_of::<u32>()]);
    let images = [("hello.nak", hello), ("an image of the size of doom.nak", large)];
    let modes = [
        ("QUIC", Transports::QUIC_ONLY, false),
        ("QUIC resumed in 0-RTT", Transports::QUIC_ONLY, true),
        ("TCP", Transports::TCP_ONLY, false),
    ];
    for (label, image) in images {
        let folder = create_folder(&format!("measure-cached-{}", image.len()), &[("index.nak", &image)]);
        let server = LocalServer::start_with_limits(&folder.path, &TEST_KEY, build_loopback_limits());
        let path = DelayedPath::open(&server);
        for (transport, transports, is_resumed) in modes {
            for is_cached in [false, true] {
                let (net, loads) = connect_client(transports);
                let mut ticket = 1;
                load(&net, &loads, &path.link, ticket, image.len());
                if is_cached {
                    net.insert_image(&path.link, "", derive_pubkey(&TEST_KEY), &image);
                }
                let source = if is_cached { "from the cache" } else { "whole" };
                let name = format!(
                    "net load of {label} of {} bytes at a round trip of 120 ms, {source}, {transport}",
                    image.len()
                );
                measure_timed_batch(&name, "load", CACHED_LOADS as u64, |samples| {
                    (0..samples)
                        .map(|_| {
                            let mut elapsed = Duration::ZERO;
                            for _ in 0..CACHED_LOADS {
                                if is_resumed {
                                    net.close_connections();
                                }
                                ticket += 2;
                                let started = Instant::now();
                                let loaded = load(&net, &loads, &path.link, ticket, image.len());
                                elapsed += started.elapsed();
                                assert_eq!(loaded.is_cached, is_cached, "{name}");
                                assert_eq!(loaded.is_early, is_resumed, "{name}");
                                // @INVARIANT The server sends the next ticket after the Finished of the client, so a load
                                // on the open connection waits for it before the next sample resumes
                                if is_resumed {
                                    load(&net, &loads, &path.link, ticket + 1, image.len());
                                }
                            }
                            elapsed
                        })
                        .collect()
                });
            }
        }
    }
}

#[test]
#[ignore]
fn measure_net_picture_fetches_by_count_and_byte_budget() {
    let image = sign_code(&vec![NOP; SMALL_CODE_WORDS]);
    let folder = create_folder("measure-pictures", &[("gallery.nak", &image)]);
    let pictures = write_pictures(&folder.path.join(PICTURE_SLUG));
    let server = LocalServer::start_with_limits(&folder.path, &TEST_KEY, build_loopback_limits());
    let path = DelayedPath::open(&server);
    let site = PictureSite {
        direct: path.proxy.is_some().then(|| server.parse_link("/")),
        delayed: path.link.clone(),
        pictures,
    };
    let mut rows = Vec::new();
    for (transport, transports) in TRANSPORTS {
        let (net, loads) = connect_client(transports);
        if let Some(direct) = &site.direct {
            fetch_picture(&net, &loads, direct, WARM_PATH, WARM_BYTES, 1);
        }
        let started = Instant::now();
        fetch_picture(&net, &loads, &site.delayed, WARM_PATH, WARM_BYTES, 2);
        let first = started.elapsed();
        let started = Instant::now();
        let rtt_us = fetch_picture(&net, &loads, &site.delayed, WARM_PATH, WARM_BYTES, 3).rtt_us;
        let second = started.elapsed();
        println!("{transport}: first request {first:?}, second {second:?}, rtt {rtt_us} us");
        for is_warm in [false, true] {
            for count in PICTURE_COUNTS {
                for budget in PICTURE_BUDGETS {
                    rows.push(PictureRow {
                        transport,
                        transports,
                        is_warm,
                        count,
                        budget,
                    });
                }
            }
        }
        let largest = rows.last().copied().expect("a row of this transport");
        fetch_page(&site, &largest);
    }
    let mut times = vec![Vec::new(); rows.len()];
    for round in 0..PICTURE_ROUNDS {
        for (row, samples) in rows.iter().zip(&mut times) {
            let sample = fetch_page(&site, row);
            println!(
                "raw,{round},{},{},{},{},{:.1},{:.1},{}",
                row.transport,
                if row.is_warm { "warm" } else { "cold" },
                row.count,
                row.budget >> 20,
                sample.page.as_secs_f64() * 1000.0,
                sample.thumbnails.as_secs_f64() * 1000.0,
                sample.failed
            );
            samples.push(sample);
        }
    }
    for (row, samples) in rows.iter().zip(times) {
        let failed: usize = samples.iter().map(|sample| sample.failed).sum();
        println!(
            "{} {} count {} budget {} MiB: page {}, thumbnails {}, failed {failed}",
            row.transport,
            if row.is_warm { "warm" } else { "cold" },
            row.count,
            row.budget >> 20,
            format_spread(samples.iter().map(|sample| sample.page).collect()),
            format_spread(samples.iter().map(|sample| sample.thumbnails).collect()),
        );
    }
}

#[test]
#[ignore]
fn measure_net_router_queries_embedded_and_behind_an_upstream() {
    let image = sign_code(&vec![NOP; SMALL_CODE_WORDS]);
    let folder = create_folder("measure-upstream", &[("index.nak", &image)]);
    let build_router = || Router::new().query("/items", |_| Ok(Reply::bytes(Bytes::from(vec![7; ROUTE_REPLY_BYTES]))));
    let embedded = LocalServer::start_with_router(&folder.path, &TEST_KEY, build_loopback_limits(), build_router());
    let mut options = BackendOptions::new("127.0.0.1:0");
    options.max_memory_per_ip_bytes = Some(options.max_memory_bytes);
    let backend = Server::start_backend(&options, build_router()).expect("a Router served as a backend");
    let backend_address = SocketAddr::from((Ipv4Addr::LOCALHOST, backend.port()));
    let gateway = LocalServer::start_with_upstream(
        &folder.path,
        &TEST_KEY,
        build_loopback_limits(),
        &backend_address.to_string(),
    );
    for (place, server) in [("embedded", &embedded), ("behind nakd --upstream", &gateway)] {
        let remote = server.parse_link("/");
        for (transport, transports) in TRANSPORTS {
            let (net, loads) = connect_client(transports);
            let mut ticket = 0;
            let name = format!("net router query of 4 KiB on an open connection, {place}, {transport}");
            measure(&name, "query", || {
                for _ in 0..UPSTREAM_QUERIES {
                    ticket += 1;
                    send_route_query(&net, &remote, ticket);
                    let NetEventKind::Call(result) = wait_for_event(&loads).1 else {
                        panic!("a call ends with the result of a call");
                    };
                    assert_eq!(result.outcome, CQE_OUTCOME_OK);
                }
                UPSTREAM_QUERIES as u64
            });
        }
    }
}

/// Loads `remote` once and checks that the image of `len` bytes arrived.
fn load(net: &NetClient, loads: &Receiver<NetEvent>, remote: &RemoteAddress, ticket: u64, len: usize) -> Loaded {
    net.load(remote, None, ticket);
    let (received, kind) = wait_for_event(loads);
    assert_eq!(received, ticket);
    let fetched = match kind {
        NetEventKind::Load(Ok(Fetched::App(fetched))) => fetched,
        NetEventKind::Load(Ok(Fetched::Catalog(_))) => panic!("load {ticket} returns a catalog"),
        NetEventKind::Load(Err(error)) => panic!("load {ticket} fails with {error}"),
        NetEventKind::Symbols(_) | NetEventKind::Call(_) | NetEventKind::PicturePrefix(_) => {
            panic!("load {ticket} returns another kind of result")
        }
    };
    assert_eq!(fetched.body.len(), len);
    Loaded {
        is_early: fetched.sent_early,
        is_cached: fetched.load.is_cached,
    }
}

/// Loads `remote` and waits for the reply of its route, which comes with the ticket of the load for the app with the
/// record and takes a `QUERY` sent when the image arrives for the app without it.
fn load_with_route(net: &NetClient, loads: &Receiver<NetEvent>, remote: &RemoteAddress, ticket: u64, has_record: bool) {
    net.load(remote, None, ticket);
    let (received, kind) = wait_for_event(loads);
    assert_eq!(received, ticket);
    let NetEventKind::Load(Ok(Fetched::App(fetched))) = kind else {
        panic!("load {ticket} fails");
    };
    assert_eq!(fetched.has_route_payload, has_record);
    let call_ticket = if has_record { ticket } else { ticket + 1 };
    if !has_record {
        send_route_query(net, remote, call_ticket);
    }
    let (received, kind) = wait_for_event(loads);
    assert_eq!(received, call_ticket);
    let NetEventKind::Call(result) = kind else {
        panic!("the query of the route ends with the result of a call");
    };
    assert_eq!((result.outcome, result.body.len()), (CQE_OUTCOME_OK, ROUTE_REPLY_BYTES));
}

fn send_route_query(net: &NetClient, remote: &RemoteAddress, call_ticket: u64) {
    let request = CallRequest {
        wire_op: WIRE_OP_QUERY,
        flags: 0,
        instance: 1,
        slug: String::new(),
        path: Bytes::from_static(b"/items"),
        meta: Vec::new(),
        body: Bytes::new(),
        content_type: CONTENT_BYTES,
        recv_len: ROUTE_REPLY_BYTES as u32,
        timeout: ROUTE_TIMEOUT,
        deadline: Instant::now() + ROUTE_TIMEOUT,
        takes_digest: false,
        renews_deadline: false,
    };
    net.call(remote, None, request, call_ticket);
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

fn fetch_page(site: &PictureSite, row: &PictureRow) -> PageTimes {
    let (net, loads) = connect_client(row.transports);
    if let Some(direct) = &site.direct {
        fetch_picture(&net, &loads, direct, WARM_PATH, WARM_BYTES, 1);
    }
    if row.is_warm {
        fetch_picture(&net, &loads, &site.delayed, WARM_PATH, WARM_BYTES, 2);
    }
    let pictures = &site.pictures;
    let mut times = PageTimes::default();
    let (mut next, mut in_flight, mut held, mut thumbnails) = (0, 0, 0, 0);
    let started = Instant::now();
    for _ in 0..pictures.len() {
        while next < pictures.len()
            && in_flight < row.count
            && (in_flight == 0 || held + pictures[next].len <= row.budget)
        {
            let ticket = FIRST_PAGE_TICKET + next as u64;
            let request = build_picture_query(&pictures[next].path);
            net.call(&site.delayed, None, request, ticket);
            in_flight += 1;
            held += pictures[next].len;
            next += 1;
        }
        let (ticket, kind) = wait_for_event(&loads);
        let picture = &pictures[(ticket - FIRST_PAGE_TICKET) as usize];
        let NetEventKind::Call(result) = kind else {
            panic!("a picture ends with the result of a call");
        };
        if result.outcome != CQE_OUTCOME_OK || result.body.len() != picture.len {
            times.failed += 1;
        }
        in_flight -= 1;
        held -= picture.len;
        if !picture.is_photo {
            thumbnails += 1;
            if thumbnails == THUMBNAILS {
                times.thumbnails = started.elapsed();
            }
        }
    }
    times.page = started.elapsed();
    times
}

fn fetch_picture(
    net: &NetClient,
    loads: &Receiver<NetEvent>,
    remote: &RemoteAddress,
    path: &str,
    len: usize,
    ticket: u64,
) -> CallResult {
    net.call(remote, None, build_picture_query(path), ticket);
    let (received, kind) = wait_for_event(loads);
    assert_eq!(received, ticket);
    let NetEventKind::Call(result) = kind else {
        panic!("a picture ends with the result of a call");
    };
    assert_eq!((result.outcome, result.body.len()), (CQE_OUTCOME_OK, len));
    result
}

fn build_picture_query(path: &str) -> CallRequest {
    CallRequest {
        wire_op: WIRE_OP_QUERY,
        flags: 0,
        instance: 1,
        slug: PICTURE_SLUG.to_owned(),
        path: Bytes::from(path.to_owned()),
        meta: Vec::new(),
        body: Bytes::new(),
        content_type: CONTENT_BYTES,
        recv_len: MAX_SQE_RECV_BYTES,
        timeout: PICTURE_TIMEOUT,
        deadline: Instant::now() + PICTURE_TIMEOUT,
        takes_digest: false,
        renews_deadline: false,
    }
}

fn write_pictures(folder: &Path) -> Vec<Picture> {
    fs::create_dir(folder).unwrap();
    let mut seed = NOISE_SEED;
    let warm = create_noise(&mut seed, WARM_BYTES);
    fs::write(folder.join(WARM_PATH.trim_start_matches('/')), warm).unwrap();
    let mut photos = PHOTO_BYTES.into_iter();
    (0..THUMBNAILS + PHOTO_BYTES.len())
        .map(|position| {
            let is_photo = position % PHOTO_STRIDE == 0;
            let (kind, len) = if is_photo {
                ("photo", photos.next().expect("a photo size"))
            } else {
                ("thumb", THUMBNAIL_BYTES)
            };
            let name = format!("{kind}-{position}.bin");
            fs::write(folder.join(&name), create_noise(&mut seed, len)).unwrap();
            Picture {
                path: format!("/{name}"),
                len,
                is_photo,
            }
        })
        .collect()
}

fn create_noise(seed: &mut u64, len: usize) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(len + 8);
    while bytes.len() < len {
        *seed = seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut mixed = (*seed ^ (*seed >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        bytes.extend_from_slice(&(mixed ^ (mixed >> 31)).to_le_bytes());
    }
    bytes.truncate(len);
    bytes
}

fn format_spread(mut samples: Vec<Duration>) -> String {
    samples.sort_unstable();
    let ms = |time: Duration| time.as_secs_f64() * 1000.0;
    format!(
        "{:.0} ms ({:.0}..{:.0})",
        ms(samples[samples.len() / 2]),
        ms(samples[0]),
        ms(samples[samples.len() - 1])
    )
}

/// With `NAK_MEASURE_NETEM` set, `tc netem` delays the loopback device and the link goes to the port of the server.
struct DelayedPath {
    link: RemoteAddress,
    proxy: Option<DelayProxy>,
}

impl DelayedPath {
    fn open(server: &LocalServer) -> Self {
        if env::var_os(NETEM_VARIABLE).is_some() {
            return Self {
                link: server.parse_link("/"),
                proxy: None,
            };
        }
        let proxy = DelayProxy::start(server.port());
        Self {
            link: server.parse_link_at(proxy.port(), "/"),
            proxy: Some(proxy),
        }
    }

    fn find_link(&self, server: &LocalServer, route: &str) -> RemoteAddress {
        match &self.proxy {
            Some(proxy) => server.parse_link_at(proxy.port(), route),
            None => server.parse_link(route),
        }
    }
}

/// Under `tc netem` the direct link is absent, since it would share and warm the origin of the delayed one.
struct PictureSite {
    direct: Option<RemoteAddress>,
    delayed: RemoteAddress,
    pictures: Vec<Picture>,
}

struct Picture {
    path: String,
    len: usize,
    is_photo: bool,
}

#[rustfmt::skip]
#[derive(Copy, Clone)]
struct PictureRow {
    transport  : &'static str,
    transports : Transports,
    is_warm    : bool,
    count      : usize,
    budget     : usize,
}

#[derive(Clone, Default)]
struct PageTimes {
    page: Duration,
    thumbnails: Duration,
    failed: usize,
}

#[derive(Copy, Clone)]
struct ImageRow {
    label: &'static str,
    code_words: usize,
    loads: usize,
}

struct Loaded {
    is_early: bool,
    is_cached: bool,
}
