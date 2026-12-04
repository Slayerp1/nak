use std::time::Duration;

use bytes::Bytes;

use super::{Answer, SimNet};
use crate::net::{CallRequest, CallResult, LoadPayload, LoadResult, PICTURE_BYTES_BUDGET};
use nak_abi::queue::{CQE_OUTCOME_OK, CQE_OUTCOME_TRANSPORT_ERROR, CQE_UTF8, SQE_DROP_ERROR_BODY};
use nak_abi::wire::{
    MAX_RESPONSE_LEN, MUX_FILE_INITIAL_CREDIT, ResponseHeader, TRANSPORT_ERR_BUSY,
    TRANSPORT_ERR_RESET_OR_TRUNCATED, TRANSPORT_ERR_TIMEOUT, WIRE_OP_QUERY,
};
use nak_transport::Transport;

const PICTURE_TIMEOUT: Duration = Duration::from_secs(30);
const PHOTO_LEN: usize = 2 << 20;
const OPEN_BODY_LEN: usize = 1024;
const PAST_BUDGET_LEN: usize = PICTURE_BYTES_BUDGET as usize + (64 << 10);
const PAST_WINDOW_LEN: usize = 2 * HELD_WINDOW;
/// A held picture reads its head and at most the credit of a load, the most a TCP stream opens with.
const HELD_WINDOW: usize = size_of::<ResponseHeader>() + MUX_FILE_INITIAL_CREDIT as usize;
const PICTURES_OF_A_GALLERY: u64 = 120;
const PICTURES_ON_A_CONNECTION: usize = 112;
const LOAD_TICKET: u64 = 500;
const CALL_TICKET: u64 = 501;
const LONG_CALL: Duration = Duration::from_secs(300);
const BUDGET_PHOTO_LEN: usize = 10 << 20;

// Catches a picture that the budget of its instance does not fit and that reads its whole body anyway, a held picture
// that does not take its body once the admitted one ends, and the body of a picture that passes the UTF-8 check of an
// answer.
#[test]
fn a_picture_past_the_budget_of_its_instance_holds_one_window_until_the_admitted_one_ends() {
    for transport in [Transport::Quic, Transport::Tcp] {
        let mut sim = SimNet::new(11, transport);
        let photo = vec![b'7'; PHOTO_LEN];
        let open = Answer::Open {
            body: vec![1; OPEN_BODY_LEN],
            split: OPEN_BODY_LEN,
        };
        sim.server().script("/open.jpg", [open]);
        sim.server().script("/photo.jpg", [Answer::ok(&photo)]);
        fetch_picture(&sim, "/open.jpg", 1);
        sim.settle();
        fetch_picture(&sim, "/photo.jpg", 2);
        sim.settle();
        let pictures = sim.collect_pictures();
        let [open, held] = pictures[..] else {
            panic!("{transport:?} the origin carries both pictures");
        };
        assert!(open.is_admitted, "{transport:?} {open:?}");
        assert!(held.is_held, "{transport:?} {held:?}");
        assert!(held.rx_bytes <= HELD_WINDOW, "{transport:?} {held:?}");
        let results = sim.take_results();
        assert!(
            results.iter().any(|result| result.ticket == 2
                && matches!(&result.payload, LoadPayload::PicturePrefix(prefix) if prefix.len() >= 64 * 1024)),
            "{transport:?} the held picture hands its prefix"
        );
        sim.client().cancel(1);
        sim.settle();
        let results = sim.take_results();
        let answer = find_answer(&results, 2);
        assert_eq!(answer.outcome, CQE_OUTCOME_OK, "{transport:?}");
        assert!(answer.body == photo, "{transport:?} the whole body arrives");
        assert_eq!(answer.flags & CQE_UTF8, 0, "{transport:?}");
        assert_eq!(sim.server().count_handler_runs("/photo.jpg"), 1);
    }
}

// Catches a held picture that waits on its credit past half of `IDLE_TIMEOUT`, after which `nakd` resets it with `Busy`,
// and a picture sent back after its hold that does not open again once the budget has room.
#[test]
fn a_held_picture_goes_back_unsent_after_30_s_and_opens_again_once_the_admitted_one_timed_out() {
    for transport in [Transport::Quic, Transport::Tcp] {
        let mut sim = SimNet::new(12, transport);
        let photo = vec![b'7'; PHOTO_LEN];
        let open = Answer::Open {
            body: vec![1; OPEN_BODY_LEN],
            split: OPEN_BODY_LEN,
        };
        sim.server().script("/open.jpg", [open]);
        sim.server()
            .script("/photo.jpg", [Answer::ok(&photo), Answer::ok(&photo)]);
        fetch_picture(&sim, "/open.jpg", 1);
        sim.settle();
        fetch_picture(&sim, "/photo.jpg", 2);
        sim.settle();
        sim.take_results();
        sim.advance(PICTURE_TIMEOUT);
        let results = sim.take_results();
        let open = find_answer(&results, 1);
        assert_eq!(
            (open.outcome, open.code),
            (CQE_OUTCOME_TRANSPORT_ERROR, TRANSPORT_ERR_TIMEOUT),
            "{transport:?}"
        );
        let answer = find_answer(&results, 2);
        assert_eq!(answer.outcome, CQE_OUTCOME_OK, "{transport:?}");
        assert!(answer.body == photo, "{transport:?} the whole body arrives");
        assert_eq!(
            sim.server().count_handler_runs("/photo.jpg"),
            2,
            "{transport:?}"
        );
    }
}

// Catches a picture that retries a gateway `Busy` or a reset with `ERR_BUSY` on the network thread, where the main
// thread fetches it again after its own wait.
#[test]
fn a_picture_ends_at_a_gateway_busy_and_at_a_busy_reset_without_a_retry() {
    for transport in [Transport::Quic, Transport::Tcp] {
        let mut sim = SimNet::new(13, transport);
        let busy = Answer::Gateway {
            code: TRANSPORT_ERR_BUSY,
            body_len_hint: 0,
        };
        sim.server().script("/busy.png", [busy]);
        let reset = Answer::BusyReset { after_head: false };
        sim.server().script("/reset.png", [reset]);
        fetch_picture(&sim, "/busy.png", 1);
        fetch_picture(&sim, "/reset.png", 2);
        sim.settle();
        let results = sim.take_results();
        let codes = [1, 2].map(|ticket| find_answer(&results, ticket).code);
        let expected = [TRANSPORT_ERR_BUSY, TRANSPORT_ERR_RESET_OR_TRUNCATED];
        assert_eq!(codes, expected, "{transport:?}");
        assert_eq!(
            sim.server().count_handler_runs("/reset.png"),
            1,
            "{transport:?}"
        );
    }
}

// Catches a gallery that takes every stream the calls of the guests may use, so the call and the load that come after
// it wait for the pictures.
#[test]
fn pictures_leave_sixteen_streams_of_a_connection_to_the_calls_and_loads_that_come_after_them() {
    for transport in [Transport::Quic, Transport::Tcp] {
        let mut sim = SimNet::new(14, transport);
        sim.server().answer_unscripted(Answer::Hold);
        sim.server().script("/", [Answer::ok(b"image")]);
        for ticket in 1..=PICTURES_OF_A_GALLERY {
            fetch_picture(&sim, "/p.png", ticket);
        }
        sim.settle();
        let held = sim.server().count_held("/p.png");
        assert_eq!(held, PICTURES_ON_A_CONNECTION, "{transport:?}");
        let call = CallRequest {
            recv_len: 4096,
            flags: 0,
            ..build_picture_request(&sim, "/q")
        };
        sim.client().call(sim.remote(), None, call, CALL_TICKET);
        sim.client().load(sim.remote(), None, LOAD_TICKET);
        sim.settle();
        assert_eq!(sim.server().count_held("/q"), 1, "{transport:?}");
        let results = sim.take_results();
        let has_loaded = (results.iter()).any(|result| {
            result.ticket == LOAD_TICKET && matches!(result.payload, LoadPayload::Load(Ok(_)))
        });
        assert!(has_loaded, "{transport:?}");
    }
}

// Catches a picture whose announced body passes the budget of its instance and stops at its reserved part, a held
// picture the budget admits beside it while the first reads past the budget, and a body whose memory doubles past its
// bytes, past the announced length or past the end of a body of an unknown length
#[test]
fn a_picture_past_the_budget_reads_its_whole_body_before_the_next_held_one_opens() {
    for transport in [Transport::Quic, Transport::Tcp] {
        let mut sim = SimNet::new(14, transport);
        let large = vec![b'7'; PAST_BUDGET_LEN];
        let small = vec![b'2'; PAST_WINDOW_LEN];
        let open = Answer::Open {
            body: vec![1; OPEN_BODY_LEN],
            split: OPEN_BODY_LEN,
        };
        sim.server().script("/open.jpg", [open]);
        sim.server().script("/large.jpg", [Answer::ok(&large)]);
        sim.server().script("/small.jpg", [Answer::ok(&small)]);
        for (ticket, path) in [(1, "/open.jpg"), (2, "/large.jpg"), (3, "/small.jpg")] {
            fetch_picture(&sim, path, ticket);
            sim.settle();
        }
        let pictures = sim.collect_pictures();
        assert!(
            pictures[1..].iter().all(|picture| picture.is_held),
            "{transport:?} {pictures:?}"
        );
        sim.client().cancel(1);
        sim.settle();
        let results = sim.take_results();
        let ends: Vec<u64> = (results.iter())
            .filter(|result| matches!(result.payload, LoadPayload::Call(_)) && result.ticket > 1)
            .map(|result| result.ticket)
            .collect();
        assert_eq!(ends, [2, 3], "{transport:?}");
        let large_answer = find_answer(&results, 2);
        assert!(large_answer.body == large, "{transport:?}");
        assert_eq!(large_answer.body.capacity(), large.len(), "{transport:?}");
        assert!(find_answer(&results, 3).body == small, "{transport:?}");
        let unsized_body = Answer::Ok {
            body: small.clone(),
            split: small.len(),
            is_sized: false,
        };
        sim.server().script("/unsized.jpg", [unsized_body]);
        fetch_picture(&sim, "/unsized.jpg", 4);
        sim.settle();
        let results = sim.take_results();
        let unsized_answer = find_answer(&results, 4);
        assert!(unsized_answer.body == small, "{transport:?}");
        assert_eq!(unsized_answer.body.capacity(), small.len(), "{transport:?}");
    }
}

// Catches a picture sent back unsent after its hold that waits without a deadline while it cannot open again, here
// behind 112 long calls on its connection.
#[test]
fn a_picture_sent_back_after_its_hold_times_out_when_it_cannot_open_again() {
    for transport in [Transport::Quic, Transport::Tcp] {
        let mut sim = SimNet::new(15, transport);
        let open = Answer::Open {
            body: vec![1; OPEN_BODY_LEN],
            split: OPEN_BODY_LEN,
        };
        sim.server().script("/open.jpg", [open]);
        sim.server()
            .script("/photo.jpg", [Answer::ok(&vec![b'7'; PHOTO_LEN])]);
        sim.server().answer_unscripted(Answer::Hold);
        fetch_picture(&sim, "/open.jpg", 1);
        sim.settle();
        fetch_picture(&sim, "/photo.jpg", 2);
        sim.settle();
        for ticket in 0..PICTURES_ON_A_CONNECTION as u64 {
            let call = CallRequest {
                recv_len: 4096,
                flags: 0,
                timeout: LONG_CALL,
                deadline: sim.now() + LONG_CALL,
                ..build_picture_request(&sim, "/q")
            };
            sim.client()
                .call(sim.remote(), None, call, CALL_TICKET + ticket);
        }
        sim.settle();
        sim.take_results();
        sim.advance(PICTURE_TIMEOUT);
        let results = sim.take_results();
        assert!(
            results.iter().all(|result| result.ticket != 2),
            "{transport:?}"
        );
        sim.advance(PICTURE_TIMEOUT);
        let results = sim.take_results();
        let photo = find_answer(&results, 2);
        assert_eq!(
            (photo.outcome, photo.code),
            (CQE_OUTCOME_TRANSPORT_ERROR, TRANSPORT_ERR_TIMEOUT),
            "{transport:?}"
        );
    }
}

// Catches pictures of a known length that open together while their instance has no admitted picture, past the
// budget that their admission keeps to.
#[test]
fn pictures_of_a_known_length_open_one_alone_and_the_rest_within_the_budget() {
    for transport in [Transport::Quic, Transport::Tcp] {
        let mut sim = SimNet::new(16, transport);
        let photo = vec![b'7'; BUDGET_PHOTO_LEN];
        let open = Answer::Open {
            body: vec![1; OPEN_BODY_LEN],
            split: OPEN_BODY_LEN,
        };
        sim.server().script("/open.jpg", [open]);
        sim.server()
            .script("/a.jpg", [Answer::ok(&photo), Answer::Hold]);
        for path in ["/b.jpg", "/c.jpg"] {
            sim.server()
                .script(path, [Answer::ok(&photo), Answer::ok(&photo)]);
        }
        fetch_picture(&sim, "/open.jpg", 1);
        sim.settle();
        for (ticket, path) in [(2, "/a.jpg"), (3, "/b.jpg"), (4, "/c.jpg")] {
            fetch_picture(&sim, path, ticket);
        }
        sim.settle();
        sim.advance(PICTURE_TIMEOUT);
        let sent: Vec<u64> = (sim.collect_pictures().iter())
            .filter(|picture| picture.is_sent)
            .map(|picture| picture.ticket)
            .collect();
        assert_eq!(sent, [2], "{transport:?}");
        assert_eq!(
            sim.server().count_handler_runs("/b.jpg"),
            1,
            "{transport:?}"
        );
    }
}

fn fetch_picture(sim: &SimNet, path: &str, ticket: u64) {
    let request = build_picture_request(sim, path);
    sim.client()
        .fetch_picture(sim.remote(), None, request, ticket);
}

fn build_picture_request(sim: &SimNet, path: &str) -> CallRequest {
    CallRequest {
        wire_op: WIRE_OP_QUERY,
        flags: SQE_DROP_ERROR_BODY,
        instance: 1,
        slug: String::new(),
        path: Bytes::copy_from_slice(path.as_bytes()),
        meta: Vec::new(),
        body: Bytes::new(),
        content_type: 0,
        recv_len: MAX_RESPONSE_LEN,
        timeout: PICTURE_TIMEOUT,
        deadline: sim.now() + PICTURE_TIMEOUT,
    }
}

fn find_answer(results: &[LoadResult], ticket: u64) -> &CallResult {
    (results.iter())
        .find_map(|result| match &result.payload {
            LoadPayload::Call(answer) if result.ticket == ticket => Some(answer),
            _ => None,
        })
        .unwrap_or_else(|| panic!("the picture of ticket {ticket} ends"))
}
