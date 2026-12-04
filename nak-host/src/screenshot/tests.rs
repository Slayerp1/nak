use std::sync::mpsc;
use std::time::Duration;

use super::*;
use crate::encoded_images::tests::PNG;
use crate::net::CallResult;
use crate::sandbox::test_support::build_request;
use crate::view::tests::{open_path_picture_view, open_picture_view};
use nak_abi::queue::OP_QUERY;
use nak_abi::wire::TRANSPORT_ERR_BUSY;

const SETTLE: Duration = Duration::from_secs(10);

// Catches a completion the guest did not read that waits behind the network, which holds the screenshot for the whole
// settle ahead of the frame that hands it.
#[test]
fn a_completion_the_guest_did_not_read_renders_ahead_of_a_wait() {
    let mut view = open_picture_view(PNG);
    view.apply_test_requests(&[build_request(OP_QUERY, 1)]);
    assert!(view.has_unsent_completions());
    let now = Instant::now();
    let settle = find_settle(&view, false, true, now, now + SETTLE);
    assert_eq!(settle, Settle::Render);
}

// Catches a network thread whose sender dropped, which answers every wait at once and spins the draws for the whole
// settle, and a due retry left waiting after a wait that timed out, whose deadline stays in the past.
#[test]
fn a_dropped_sender_ends_the_waits_and_a_due_retry_wakes_after_a_timeout() {
    let (mut view, sent) = open_path_picture_view(&["/a.png"]);
    let ticket = sent.collect().pictures[0].0;
    view.finish_call(ticket, CallResult::fail(TRANSPORT_ERR_BUSY));
    let later = Instant::now() + SETTLE;
    let (results, loads) = mpsc::channel();
    assert!(take_network_results(
        &mut view,
        &loads,
        later,
        later + SETTLE
    ));
    assert_eq!(view.find_picture_retry(), None);
    drop(results);
    assert!(!take_network_results(
        &mut view,
        &loads,
        later,
        later + SETTLE
    ));
}
