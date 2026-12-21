use std::sync::atomic::AtomicUsize;

use nak_abi::wire::{ERR_PREFETCH_UNUSED, FLIGHT1_HAS_ROUTE_PAYLOAD, OUTCOME_RETRY_1RTT};

use super::upstreams::{Client, Key, Link, Seen};
use super::*;
use crate::router::Reply as RouteReply;
use crate::test_support::build_prefetch_image;

const SHOP_CODE_BYTES: usize = 4096;
const LARGE_SHOP_CODE_BYTES: usize = 1100 * 1024;

// Catches an image that waits on the handler of its route, a reply that leaves ahead of the image, and a head without the
// flag or with a `FIN` that ends the stream before the reply
#[test]
fn a_load_of_an_app_with_the_record_sends_the_image_and_then_the_reply_of_its_route_on_quic_and_tcp() {
    for transport in [Transport::Quic, Transport::Tcp] {
        let calls = Arc::new(AtomicUsize::new(0));
        let shop = Router::new().query("/items", {
            let calls = Arc::clone(&calls);
            move |request| {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok(RouteReply::text(format!("items {}", request.query())))
            }
        });
        let router = Router::new().app("shop", shop);
        let (mut harness, image) = build_shop_harness(router, &[], SHOP_CODE_BYTES);
        harness.hold_jobs = true;
        let mut client = Client::connect(&mut harness, transport);
        let key = open_app(&mut harness, &mut client, b"/shop/items?page=2", 0);
        let lead = build_lead(FLIGHT1_HAS_ROUTE_PAYLOAD, &image);
        assert_eq!(
            client.read(&mut harness, key),
            Seen::Open(lead.clone()),
            "{transport:?}"
        );
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        let Some(Job::Router(job)) = harness.core.poll_job() else {
            panic!("{transport:?} the route of the load is a router job");
        };
        let completion = job.start().unwrap().run(harness.now, &harness.ready);
        harness.core.handle_completion(completion, harness.now);
        let reply = build_reply(OUTCOME_OK, CONTENT_UTF8, 0, b"items page=2");
        assert_eq!(
            client.read(&mut harness, key),
            Seen::Done([lead, reply].concat()),
            "{transport:?}"
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }
}

// Catches a reply of an upstream whose head jumps ahead of the bytes of the image still unsent, and a body read of the
// upstream that a parked image does not hold back
#[test]
fn an_upstream_reply_whose_head_comes_before_the_end_of_the_image_leaves_after_it() {
    for transport in [Transport::Quic, Transport::Tcp] {
        let upstreams = ["shop:/items=127.0.0.1:9001"];
        let (mut harness, image) = build_shop_harness(Router::new(), &upstreams, LARGE_SHOP_CODE_BYTES);
        let mut client = Client::connect(&mut harness, transport);
        let key = open_app(&mut harness, &mut client, b"/shop/items", 0);
        let id = harness.dial_upstream();
        let forwarded = harness.write_upstream(id);
        let header = RequestHeader::from_le_bytes(forwarded[..REQUEST_BYTES].try_into().unwrap());
        assert_eq!(header.wire_op, WIRE_OP_QUERY, "{transport:?}");
        let reply = build_reply(OUTCOME_OK, CONTENT_UTF8, 0, b"from upstream");
        let lead = build_lead(FLIGHT1_HAS_ROUTE_PAYLOAD, &image);
        let fed = harness.feed_upstream(id, &reply);
        assert!(
            fed < reply.len(),
            "{transport:?} the body of the upstream waits behind the image"
        );
        let Seen::Open(first) = client.read(&mut harness, key) else {
            panic!("{transport:?} the stream stays open for the reply");
        };
        assert!(first.len() < lead.len(), "{transport:?} the image is still in transit");
        assert_eq!(
            client.relay(&mut harness, key, id, &reply[fed..]),
            Seen::Done([lead, reply].concat()),
            "{transport:?}"
        );
    }
}

// Catches a flag that promises a reply which does not come, for an app without the record and for a route that its slug
// serves from a file or answers with `NotFound`
#[test]
fn the_flag_stays_off_for_an_app_without_the_record_and_for_a_route_that_a_backend_does_not_match() {
    for transport in [Transport::Quic, Transport::Tcp] {
        let shop = Router::new().query("/items", |_| Ok(RouteReply::text("items")));
        let hello = Router::new().query("/items", |_| Ok(RouteReply::text("items")));
        let router = Router::new().app("shop", shop).app("hello", hello);
        let (mut harness, image) = build_shop_harness(router, &[], SHOP_CODE_BYTES);
        let hello_image = build_image(&PUBLISHER_KEY, Some("hello"));
        let rows: [(&str, &[u8], &[u8]); 2] = [
            ("an app without the record", b"/hello/items", &hello_image),
            ("a route without a backend", b"/shop/about", &image),
        ];
        for (name, path, image) in rows {
            let mut client = Client::connect(&mut harness, transport);
            let key = open_app(&mut harness, &mut client, path, 0);
            let slug = if name.starts_with("an app") { "hello" } else { "shop" };
            let lead = [build_head(FLIGHT1_NAK_FOLLOWS, 0, slug, image), image.to_vec()].concat();
            assert_eq!(client.read(&mut harness, key), Seen::Done(lead), "{transport:?} {name}");
        }
    }
}

// Catches a replayed Flight-1 whose handler does not learn the request came in 0-RTT, and a retry that does not reach
// the client as the reply of the route
#[test]
fn a_flight1_in_0rtt_tells_its_route_handler_and_its_retry_reaches_the_client_as_the_reply() {
    let shop = Router::new().query("/me", |request| {
        Ok(if request.is_0rtt() {
            RouteReply::retry_1rtt()
        } else {
            RouteReply::text("me")
        })
    });
    let (mut harness, image) = build_shop_harness(Router::new().app("shop", shop), &[], SHOP_CODE_BYTES);
    let config = build_client_quic_config(None, Arc::new(SystemClock), Arc::default()).unwrap();
    let mut warm = harness.connect_quic(config.clone());
    assert!(matches!(
        harness.ask_quic(&mut warm, &build_open(b"/", 0)),
        Reply::Bytes(_)
    ));
    let mut early = harness.start_quic(config);
    assert!(early.connection.has_0rtt());
    let stream = early.write(&build_open(b"/shop/me", REQ_FLAG_0RTT), true);
    harness.pump_quic(&mut early);
    assert!(early.connection.accepted_0rtt());
    let retry = build_reply(OUTCOME_RETRY_1RTT, 0, 0, b"");
    assert_eq!(
        early.read(stream),
        Reply::Bytes([build_lead(FLIGHT1_HAS_ROUTE_PAYLOAD, &image), retry].concat())
    );
}

// Catches an unused reply whose handler still runs from the queue, and a route parked in the line of the router that keeps
// its place after the client stopped it
#[test]
fn a_stop_with_prefetch_unused_cancels_a_queued_route_job_and_takes_a_parked_one_out_of_its_line() {
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = {
        let calls = Arc::clone(&calls);
        move |_: &crate::router::Request| {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok(RouteReply::text("items"))
        }
    };
    let shop = Router::new().query("/items", counted.clone());
    let router = Router::new().query("/slow", counted).app("shop", shop);
    let (mut harness, _) = build_shop_harness(router, &[], SHOP_CODE_BYTES);
    harness.hold_jobs = true;
    let mut client = Client::connect(&mut harness, Transport::Quic);
    let queued = open_app(&mut harness, &mut client, b"/shop/items", 0);
    client.read(&mut harness, queued);
    client.stop(&mut harness, queued, ERR_PREFETCH_UNUSED);
    let Some(Job::Router(job)) = harness.core.poll_job() else {
        panic!("the cancelled job stays queued");
    };
    assert!(job.start().is_none());
    assert_eq!(harness.core.shared().router_jobs(), 0);

    let Link::Quic(quic) = &mut client.link else {
        panic!("a QUIC client");
    };
    let slow = build_request(WIRE_OP_QUERY, b"", b"/slow", b"", 0);
    for _ in 0..=harness.core.shared().max_router_jobs() {
        quic.write(&slow, true);
    }
    harness.pump_quic(quic);
    let parked = open_app(&mut harness, &mut client, b"/shop/items", 0);
    client.read(&mut harness, parked);
    let lined = harness.core.shared().line_count(Gate::Start);
    let Key::Quic(stream) = parked else {
        panic!("a QUIC stream");
    };
    let Link::Quic(quic) = &client.link else {
        panic!("a QUIC client");
    };
    let exchanges = &harness.core.quic[&quic.handle].exchanges;
    assert!(matches!(exchanges[&stream].body_flow, BodyFlow::PausedStart(..)));
    client.stop(&mut harness, parked, ERR_PREFETCH_UNUSED);
    assert_eq!(harness.core.shared().line_count(Gate::Start), lined - 1);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

pub(super) fn build_shop_harness(router: Router, upstreams: &[&str], code_len: usize) -> (Harness, Vec<u8>) {
    let dir = TempDir::create("prefetch");
    let index = build_image(&PUBLISHER_KEY, None);
    let shop = build_prefetch_image(&PUBLISHER_KEY, "shop", code_len);
    dir.write("index.nak", &index);
    dir.write("hello.nak", &build_image(&PUBLISHER_KEY, Some("hello")));
    dir.write("shop.nak", &shop);
    let keys = TempDir::create("prefetch-keys");
    let options = ServeOptions {
        target: dir.path().to_owned(),
        binds: vec![SERVER.ip()],
        port: Some(SERVER.port()),
        keys: KeyFiles::Publisher(keys.write("publisher.key", &PUBLISHER_KEY)),
        limits: ServerLimits::default(),
        upstreams: upstreams.iter().map(|text| (*text).to_owned()).collect(),
        statics: Vec::new(),
        log_requests: false,
    };
    let harness = Harness::from_options(dir, keys, &options, index, router);
    (harness, shop)
}

pub(super) fn send_flight1(harness: &mut Harness, client: &mut Client, request: Vec<u8>) -> Key {
    match &mut client.link {
        Link::Quic(quic) => Key::Quic(harness.send_quic(quic, &request, true)),
        Link::Tcp(tcp, events) => {
            let mux = tcp.link.mux_mut();
            let stream = mux.open_stream(request, MUX_FILE_INITIAL_CREDIT, true).unwrap();
            events.extend(harness.pump_tcp(tcp));
            Key::Tcp(stream)
        }
    }
}

pub(super) fn build_head(status: u8, flags: u8, slug: &str, image: &[u8]) -> Vec<u8> {
    let header = Flight1ResponseHeader {
        status,
        flags,
        slug_len: slug.len() as u16,
        nak_len: image.len() as u32,
    };
    [&header.to_le_bytes()[..], slug.as_bytes()].concat()
}

fn open_app(harness: &mut Harness, client: &mut Client, path: &[u8], flags: u16) -> Key {
    send_flight1(harness, client, build_open(path, flags))
}

fn build_lead(flags: u8, image: &[u8]) -> Vec<u8> {
    [build_head(FLIGHT1_NAK_FOLLOWS, flags, "shop", image), image.to_vec()].concat()
}
