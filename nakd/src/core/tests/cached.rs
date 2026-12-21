use sha2::{Digest, Sha256};

use nak_abi::nak_file::parse_nak_envelope;
use nak_abi::wire::{FLIGHT1_HAS_ROUTE_PAYLOAD, FLIGHT1_NAK_FOLLOWS, FLIGHT1_NAK_UP_TO_DATE};

use super::prefetch::{build_head, build_shop_harness, send_flight1};
use super::upstreams::{Client, Key, Link, Seen};
use super::*;
use crate::router::Reply as RouteReply;
use crate::test_support::{build_cached_open, build_rotated_image, build_rotated_key};

const SHOP_CODE_BYTES: usize = 4096;

// Catches a hash compared with an app other than the one the path routes to, a zero hash that matches, and an answer of
// `NakUpToDate` that carries bytes past its slug
#[test]
fn a_load_with_the_hash_of_its_routed_app_gets_nak_up_to_date_and_any_other_hash_gets_the_image() {
    let hello = build_image(&PUBLISHER_KEY, Some("hello"));
    let index = build_image_with_symbols(&PUBLISHER_KEY, None, SYMBOL_TABLE);
    let hello_whole = [build_head(FLIGHT1_NAK_FOLLOWS, 0, "hello", &hello), hello.clone()].concat();
    for transport in [Transport::Quic, Transport::Tcp] {
        let mut harness = Harness::new();
        let rows = [
            Row {
                name: "the hash of the routed app",
                path: b"/hello/x?y=1",
                sha256: hash(&hello),
                expected: build_head(FLIGHT1_NAK_UP_TO_DATE, 0, "hello", &[]),
            },
            Row {
                name: "the hash of another app",
                path: b"/hello",
                sha256: hash(&index),
                expected: hello_whole.clone(),
            },
            Row {
                name: "a zero hash",
                path: b"/hello",
                sha256: [0; 32],
                expected: hello_whole.clone(),
            },
            Row {
                name: "the hash of an app the path does not route to",
                path: b"/",
                sha256: hash(&hello),
                expected: [build_head(FLIGHT1_NAK_FOLLOWS, 0, "", &index), index.clone()].concat(),
            },
        ];
        for row in rows {
            let mut client = Client::connect(&mut harness, transport);
            let key = send_flight1(&mut harness, &mut client, build_cached_open(row.path, 0, row.sha256));
            assert_eq!(
                client.read(&mut harness, key),
                Seen::Done(row.expected),
                "{transport:?} {}",
                row.name
            );
        }
    }
}

// Catches a hash of the payload, under which a client keeps an image whose key chain the server replaced
#[test]
fn an_image_signed_again_with_a_new_key_chain_over_the_same_payload_is_sent_whole() {
    let rotated = build_rotated_key();
    let old = build_image(&PUBLISHER_KEY, Some("hello"));
    let new = build_rotated_image(&rotated, Some("hello"));
    let read_payload = |image: &[u8]| parse_nak_envelope(image).unwrap().payload.to_vec();
    assert_eq!(read_payload(&old), read_payload(&new));
    let dir = TempDir::create("resigned");
    let index = build_rotated_image(&rotated, None);
    dir.write("index.nak", &index);
    dir.write("hello.nak", &new);
    let keys = TempDir::create("resigned-keys");
    let key_file = keys.write("rotated.key", &[rotated.seed.as_slice(), &rotated.chain].concat());
    let options = ServeOptions {
        target: dir.path().to_owned(),
        binds: vec![SERVER.ip()],
        port: Some(SERVER.port()),
        keys: KeyFiles::Publisher(key_file),
        limits: ServerLimits::default(),
        upstreams: Vec::new(),
        statics: Vec::new(),
        log_requests: false,
    };
    let mut harness = Harness::from_options(dir, keys, &options, index, Router::new());
    for transport in [Transport::Quic, Transport::Tcp] {
        let mut client = Client::connect(&mut harness, transport);
        let key = send_flight1(&mut harness, &mut client, build_cached_open(b"/hello", 0, hash(&old)));
        assert_eq!(
            client.read(&mut harness, key),
            Seen::Done([build_head(FLIGHT1_NAK_FOLLOWS, 0, "hello", &new), new.clone()].concat()),
            "{transport:?}"
        );
    }
}

// Catches a `NakUpToDate` that drops the flag of the route or its reply, and a head of the reply that leaves on TCP in
// a `DATA` frame where the second `HEADERS` is due
#[test]
fn nak_up_to_date_of_an_app_with_the_record_carries_the_flag_and_the_reply_of_its_route_on_quic_and_tcp() {
    for transport in [Transport::Quic, Transport::Tcp] {
        let shop = Router::new().query("/items", |_| Ok(RouteReply::text("items")));
        let (mut harness, image) = build_shop_harness(Router::new().app("shop", shop), &[], SHOP_CODE_BYTES);
        harness.hold_jobs = true;
        let mut client = Client::connect(&mut harness, transport);
        let key = send_flight1(
            &mut harness,
            &mut client,
            build_cached_open(b"/shop/items", 0, hash(&image)),
        );
        let lead = build_head(FLIGHT1_NAK_UP_TO_DATE, FLIGHT1_HAS_ROUTE_PAYLOAD, "shop", &[]);
        if transport == Transport::Quic {
            assert_eq!(client.read(&mut harness, key), Seen::Open(lead.clone()));
        }
        let Some(Job::Router(job)) = harness.core.poll_job() else {
            panic!("{transport:?} the route of the load is a router job");
        };
        let completion = job.start().unwrap().run(harness.now, &harness.ready);
        harness.core.handle_completion(completion, harness.now);
        let kinds = collect_frame_kinds(&mut harness, &mut client, key);
        let reply = build_reply(OUTCOME_OK, CONTENT_UTF8, 0, b"items");
        assert_eq!(
            client.read(&mut harness, key),
            Seen::Done([lead, reply].concat()),
            "{transport:?}"
        );
        if transport == Transport::Tcp {
            assert_eq!(kinds, ["headers", "headers", "data", "fin"]);
        }
    }
}

struct Row {
    name: &'static str,
    path: &'static [u8],
    sha256: [u8; 32],
    expected: Vec<u8>,
}

fn hash(image: &[u8]) -> [u8; 32] {
    Sha256::digest(image).into()
}

fn collect_frame_kinds(harness: &mut Harness, client: &mut Client, key: Key) -> Vec<&'static str> {
    let (Link::Tcp(tcp, events), Key::Tcp(stream)) = (&mut client.link, key) else {
        return Vec::new();
    };
    events.extend(harness.pump_tcp(tcp));
    (events.iter())
        .filter_map(|event| match event {
            MuxEvent::Headers { stream_id, .. } if *stream_id == stream => Some("headers"),
            MuxEvent::Data { stream_id, .. } if *stream_id == stream => Some("data"),
            MuxEvent::Fin { stream_id } if *stream_id == stream => Some("fin"),
            _ => None,
        })
        .collect()
}
