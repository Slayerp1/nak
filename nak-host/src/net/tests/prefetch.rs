use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use bytes::Bytes;

use nak_abi::queue::CQE_OUTCOME_OK;
use nakd::{Reply, Router, ServerLimits};

use super::*;
use crate::net::RouteClaim;
use crate::sandbox::test_support::add_prefetch_record;

const CLAIM_TIMEOUT: Duration = Duration::from_secs(10);
const BIG_REPLY_LEN: usize = 1 << 20;

// Catches a reply of a route that does not reach the main thread as the result of a call for the ticket of its load,
// a handler that runs twice for one load, and a load that tells the wrong transport
#[test]
fn the_reply_of_the_route_reaches_the_main_thread_with_the_ticket_of_the_load_on_quic_and_tcp() {
    let image = add_prefetch_record(&counted_loop_image(1));
    let folder = create_folder("prefetch-reply", &[("index.nak", &image)]);
    let calls = Arc::new(AtomicUsize::new(0));
    let router = Router::new().query("/items", count_calls(&calls, Bytes::from_static(b"items")));
    let server =
        LocalServer::start_with_router(&folder.path, &TEST_KEY, ServerLimits::default(), router);
    let remote = server.parse_link("/items?page=2#top");
    for (ticket, transports) in [(1, Transports::QUIC_ONLY), (2, Transports::TCP_ONLY)] {
        calls.store(0, Ordering::SeqCst);
        let (net, loads) = connect_client(transports);
        let fetched = load_app(&net, &loads, &remote, ticket);
        assert!(fetched.has_route_payload, "{transports:?}");
        assert_eq!(fetched.was_tcp, transports == Transports::TCP_ONLY);
        let result = wait_for_call(&loads, ticket);
        assert_eq!(
            (result.outcome, &result.body[..]),
            (CQE_OUTCOME_OK, &b"items"[..])
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1, "{transports:?}");
    }
}

// Catches a reply past one chunk that ends before its claim, a claim that does not open the window of the guest, and a
// handler that runs again for the claim
#[test]
fn a_reply_of_1_mib_to_a_guest_that_reserves_2_mib_arrives_in_one_run_of_the_handler() {
    let image = add_prefetch_record(&counted_loop_image(1));
    let folder = create_folder("prefetch-big", &[("index.nak", &image)]);
    let calls = Arc::new(AtomicUsize::new(0));
    let big: Bytes = (0..BIG_REPLY_LEN)
        .map(|at| at as u8)
        .collect::<Vec<_>>()
        .into();
    let router = Router::new().query("/big", count_calls(&calls, big.clone()));
    let server =
        LocalServer::start_with_router(&folder.path, &TEST_KEY, ServerLimits::default(), router);
    let remote = server.parse_link("/big");
    for (ticket, transports) in [(1, Transports::QUIC_ONLY), (2, Transports::TCP_ONLY)] {
        calls.store(0, Ordering::SeqCst);
        let (net, loads) = connect_client(transports);
        assert!(load_app(&net, &loads, &remote, ticket).has_route_payload);
        let claim = RouteClaim {
            instance: 1,
            flags: 0,
            recv_len: 2 << 20,
            timeout: CLAIM_TIMEOUT,
            deadline: Instant::now() + CLAIM_TIMEOUT,
        };
        net.claim_route(ticket, claim);
        let result = wait_for_call(&loads, ticket);
        assert!(result.body == big, "{transports:?}");
        assert_eq!(calls.load(Ordering::SeqCst), 1, "{transports:?}");
    }
}

// Catches a 0-RTT retry of the route that drops the image or does not send its query again on 1-RTT
#[test]
fn a_retry_of_the_route_in_0rtt_sends_one_query_on_1rtt_and_keeps_the_image() {
    let image = add_prefetch_record(&counted_loop_image(1));
    let folder = create_folder("prefetch-retry", &[("index.nak", &image)]);
    let calls = Arc::new(AtomicUsize::new(0));
    let router = Router::new().query("/me", {
        let calls = Arc::clone(&calls);
        move |request| {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok(if request.is_0rtt() {
                Reply::retry_1rtt()
            } else {
                Reply::text("me")
            })
        }
    });
    let server =
        LocalServer::start_with_router(&folder.path, &TEST_KEY, ServerLimits::default(), router);
    let remote = server.parse_link("/me");
    let (net, loads) = connect_client(Transports::QUIC_ONLY);
    assert!(!load_app(&net, &loads, &remote, 1).sent_early);
    assert_eq!(wait_for_call(&loads, 1).body, b"me");
    net.close_connections();
    let resumed = load_app(&net, &loads, &remote, 2);
    assert!(resumed.sent_early && resumed.has_route_payload);
    assert_eq!(resumed.body, image);
    assert_eq!(wait_for_call(&loads, 2).body, b"me");
    assert_eq!(calls.load(Ordering::SeqCst), 3);
}

fn count_calls(
    calls: &Arc<AtomicUsize>,
    body: Bytes,
) -> impl Fn(&nakd::Request) -> Result<Reply, nakd::AppError> + Send + Sync + 'static {
    let calls = Arc::clone(calls);
    move |_| {
        calls.fetch_add(1, Ordering::SeqCst);
        Ok(Reply::bytes(body.clone()))
    }
}

fn load_app(
    net: &NetClient,
    loads: &Receiver<LoadResult>,
    remote: &RemoteAddress,
    ticket: u64,
) -> FetchedBody {
    net.load(remote, None, ticket);
    let (received, payload) = wait_for_result(loads);
    assert_eq!(received, ticket);
    let LoadPayload::Load(Ok(Fetched::App(fetched))) = payload else {
        panic!("load {ticket} fails");
    };
    fetched
}

fn wait_for_call(loads: &Receiver<LoadResult>, ticket: u64) -> CallResult {
    let (received, payload) = wait_for_result(loads);
    assert_eq!(received, ticket);
    let LoadPayload::Call(result) = payload else {
        panic!("the reply of the route of {ticket} ends with the result of a call");
    };
    result
}
