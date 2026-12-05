use nak_abi::queue::{CQE_OUTCOME_OK, CQE_OUTCOME_TRANSPORT_ERROR};
use nak_abi::wire::{
    ERR_OVERSIZED, ERR_PREFETCH_UNUSED, ERR_VIEW_CLOSED, OUTCOME_OK, ResponseHeader,
    TRANSPORT_ERR_OVERSIZED, TRANSPORT_ERR_TIMEOUT,
};

use super::calls::start_rig;
use super::tcp_peer::RESPONSE_HEAD_LEN;
use super::*;
use crate::net::RouteClaim;

const ROUTE: &str = "/app/items";
const BIG_REPLY_LEN: usize = 2 << 20;
const CLAIM_TIMEOUT: Duration = Duration::from_secs(10);

// Catches a reply of a route that a load reads past one chunk before a guest claims it, a result of that reply before
// its claim, a query of the route without the pin of the publisher its connection showed, and a claim that does not open
// the window for the rest of the reply
#[test]
fn a_reply_of_2_mib_waits_at_one_chunk_past_the_image_until_its_claim_reads_the_rest() {
    let started = Instant::now();
    let mut rig = start_rig(vec![Job::new(1, JobKind::Load, ROUTE, started)], started);
    rig.run_until(|rig| rig.tcp.held_len() == 1);
    let body: Vec<u8> = (0..BIG_REPLY_LEN).map(|at| at as u8).collect();
    rig.tcp
        .answer_route_loads(build_ok(BIG_REPLY_LEN as u32), &body, true);
    rig.run_until(|rig| rig.results.len() == 1);
    assert!(
        rig.find_job(1).pin.is_some(),
        "the query of a route is pinned to the publisher its connection showed"
    );
    for _ in 0..8 {
        rig.turn();
    }
    let sent = BIG_REPLY_LEN - rig.tcp.count_queued_bytes();
    let window = MAX_STREAM_CHUNK_LEN as usize + 1 + RESPONSE_HEAD_LEN;
    assert!(
        sent <= window,
        "{sent} bytes of the reply left before its claim"
    );
    assert!(rig.calls.is_empty());
    rig.net_loop
        .claim_route(1, build_claim(BIG_REPLY_LEN as u32), rig.now);
    rig.run_until(|rig| rig.calls.len() == 1);
    let (ticket, result) = &rig.calls[0];
    assert_eq!((*ticket, result.outcome), (1, CQE_OUTCOME_OK));
    assert!(result.body == body);
    assert!(matches!(rig.results[..], [(1, Ok(()))]));
}

// Catches a claim that reads a reply its head announced past the `recv_len` of the guest, and an oversized reply that
// does not tell the guest its length
#[test]
fn a_claim_below_the_announced_length_ends_oversized_with_the_length() {
    let started = Instant::now();
    let mut rig = start_rig(vec![Job::new(1, JobKind::Load, ROUTE, started)], started);
    rig.run_until(|rig| rig.tcp.held_len() == 1);
    rig.tcp
        .answer_route_loads(build_ok(BIG_REPLY_LEN as u32), &[], false);
    rig.run_until(|rig| rig.results.len() == 1 && rig.find_job(1).rx_bytes > 0);
    rig.net_loop.claim_route(1, build_claim(1 << 20), rig.now);
    rig.run_until(|rig| rig.calls.len() == 1);
    let result = &rig.calls[0].1;
    assert_eq!(
        (result.outcome, result.code, result.body_len_hint),
        (
            CQE_OUTCOME_TRANSPORT_ERROR,
            TRANSPORT_ERR_OVERSIZED,
            BIG_REPLY_LEN as u32
        )
    );
    rig.run_until(|rig| rig.tcp.collect_stop_codes() == [ERR_OVERSIZED]);
}

// Catches a reply that a cancel or its deadline stops with another code than `ERR_PREFETCH_UNUSED` before its claim, a
// cancel that reports a result, and a closed View that stops a claimed reply with another code than `ERR_VIEW_CLOSED`
#[test]
fn a_reply_stops_with_prefetch_unused_before_its_claim_and_with_view_closed_after_it() {
    let started = Instant::now();
    let jobs = (1..=3)
        .map(|ticket| Job::new(ticket, JobKind::Load, ROUTE, started))
        .collect();
    let mut rig = start_rig(jobs, started);
    rig.run_until(|rig| rig.tcp.held_len() == 3);
    rig.tcp
        .answer_route_loads(build_ok(BIG_REPLY_LEN as u32), &[0; 64], false);
    rig.run_until(|rig| rig.results.len() == 3);
    rig.net_loop.cancel_job(1);
    rig.net_loop
        .claim_route(2, build_claim(BIG_REPLY_LEN as u32), rig.now);
    rig.net_loop.drop_instance(9, rig.now);
    rig.run_until(|rig| rig.tcp.collect_stop_codes().len() == 2);
    assert_eq!(
        rig.tcp.collect_stop_codes(),
        sort_codes([ERR_VIEW_CLOSED, ERR_PREFETCH_UNUSED])
    );
    assert!(rig.calls.is_empty());
    rig.now = started + Duration::from_millis(u64::from(crate::net::DEFAULT_CALL_TIMEOUT_MS));
    rig.run_until(|rig| rig.calls.len() == 1);
    let (ticket, result) = &rig.calls[0];
    assert_eq!(
        (*ticket, result.outcome, result.code),
        (3, CQE_OUTCOME_TRANSPORT_ERROR, TRANSPORT_ERR_TIMEOUT)
    );
    rig.run_until(|rig| rig.tcp.collect_stop_codes().len() == 3);
    let codes = sort_codes([ERR_VIEW_CLOSED, ERR_PREFETCH_UNUSED, ERR_PREFETCH_UNUSED]);
    assert_eq!(rig.tcp.collect_stop_codes(), codes);
}

fn build_ok(body_len_hint: u32) -> ResponseHeader {
    ResponseHeader {
        outcome: OUTCOME_OK,
        body_len_hint,
        ..ResponseHeader::default()
    }
}

fn sort_codes<const N: usize>(mut codes: [u32; N]) -> [u32; N] {
    codes.sort_unstable();
    codes
}

fn build_claim(recv_len: u32) -> RouteClaim {
    RouteClaim {
        instance: 9,
        flags: 0,
        recv_len,
        timeout: CLAIM_TIMEOUT,
        deadline: Instant::now() + CLAIM_TIMEOUT,
    }
}
