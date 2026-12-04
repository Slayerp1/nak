extern crate std;

use core::ptr;
use core::sync::atomic::Ordering;
use std::boxed::Box;
use std::string::String;
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};
use std::vec;
use std::vec::Vec;

use nak_abi::frame::{FRAME_OUTPUT_HOLD, FRAME_OUTPUT_REQUEST_REDRAW, FrameContext, MAX_HOLD_US};
use nak_abi::queue::{
    CQE_DEGRADED, CQE_OUTCOME_APP_ERROR, CQE_OUTCOME_CANCELLED, CQE_OUTCOME_OK,
    CQE_OUTCOME_TRANSPORT_ERROR, CQE_UTF8, Cqe, OP_ACTION, OP_CANCEL, OP_NAVIGATE_ROUTE, OP_QUERY,
    SQE_DROP_ERROR_BODY, SQE_NO_0RTT, SQE_QUIC_ONLY,
};
use nak_abi::wire::{
    CONTENT_JSON, CONTENT_UTF8, MAX_ROUTE_LEN, MAX_SQE_META_LEN, MAX_SQE_RECV_LEN,
    MAX_SQE_SEND_BYTES_PER_FRAME, TRANSPORT_ERR_OVERSIZED, TRANSPORT_ERR_TOO_MANY_OPS,
};
use nak_ui::ButtonState;

use super::*;
use crate::tests::{GUEST_MEMORY, lock_statics};
use crate::{HEAP_USED, Ui, find_address, locate, run_frame};

const MEMORY_BYTES: u32 = 48 * MIB;
const MIB: u32 = 1024 * 1024;
const ARENA_AT: u32 = 0x1000;
const ARENA_SIZE: u32 = 0x2F_F000;
const INPUT_BYTES: u32 = 0x10_0000;
const INPUT_AT: u32 = ARENA_AT + ARENA_SIZE - INPUT_BYTES;
const HEAP_AT: u32 = 0x30_0000;
const HEAP_BYTES: u32 = 0x20_0000;
const BORROWED_AT: u32 = 0x60_0000;
const RESERVED_VIEW_SQES: u32 = 2;
const FILLER_USER_DATA: u64 = u64::MAX;
const DEFAULT_BYTES: u32 = 32 * 1024;
const SEND_AT_US: u64 = 1_000_000;
const BUSY_AT_US: u64 = SEND_AT_US + 150_000;
const ANSWER_AT_US: u64 = 1_200_000;
const READY_AT_US: u64 = ANSWER_AT_US + 1_500_000;

static OPEN_RECVS: Mutex<Vec<OpenRecv>> = Mutex::new(Vec::new());

// Catches a fetch that sends its request again in every frame, or that leaves the bytes of an unsent request in the arena
#[test]
fn a_fetch_of_the_request_in_flight_writes_no_sqe_and_gives_its_arena_back() {
    let _guest = start_guest();
    let mut query = Query::new();
    let first = run(0, &[], |ui| query.fetch(ui, "/items"));
    assert_eq!(first.sqes.len(), 1);
    assert!(first.arena_bytes > 0);
    let again = run(1, &[], |ui| query.fetch(ui, "/items"));
    assert!(again.sqes.is_empty());
    assert_eq!(again.arena_bytes, 0);
    assert!(query.is_loading());
    let answered = run(2, &[answer(&first.sqes[0], b"[1]")], |ui| {
        query.fetch(ui, "/items")
    });
    assert!(answered.sqes.is_empty());
    assert_eq!(answered.arena_bytes, 0);
    assert!(!query.is_loading());
    assert_eq!(read_text(query.data()), Some("[1]"));
}

// Catches a changed request that takes a second block, cancels an op that already ended, sends its pair with one place left,
// or takes the answer of the old op for the new request
#[test]
fn a_changed_request_cancels_the_old_op_and_queries_over_the_same_block() {
    let _guest = start_guest();
    let mut query = Query::new();
    let a = run(0, &[], |ui| query.fetch(ui, "/a")).sqes[0];
    let waiting = run(1, &[], |ui| {
        fill_sqe_list(1);
        query.fetch(ui, "/b");
    });
    assert!(find_own(&waiting.sqes).is_empty());
    assert!(waiting.asks_redraw);
    assert!(query.is_loading());
    let alone = run(2, &[answer(&a, b"a")], |ui| {
        assert_eq!(read_text(query.data()), Some("a"));
        fill_sqe_list(1);
        query.fetch(ui, "/b");
    });
    let b = find_own(&alone.sqes);
    assert_eq!(b.len(), 1);
    assert_eq!((b[0].op, b[0].recv_ptr), (OP_QUERY, a.recv_ptr));
    assert!(query.data().is_none());
    let pair = run(3, &[], |ui| query.fetch(ui, "/c")).sqes;
    assert_eq!(pair.len(), 2);
    assert_eq!(pair[0], cancel_of(&b[0]));
    assert_eq!((pair[1].op, pair[1].recv_ptr), (OP_QUERY, a.recv_ptr));
    run(4, &[complete(&b[0], CQE_OUTCOME_CANCELLED, 0)], |ui| {
        query.fetch(ui, "/c")
    });
    assert!(query.is_loading());
    run(5, &[answer(&pair[1], b"c")], |ui| query.fetch(ui, "/c"));
    assert_eq!(read_text(query.data()), Some("c"));
}

// Catches unmatched or stale `Cqe`s mutating active slots, `fetch` retaining stale data on `AppError`, or `fetch_swr`
// dropping its held data on `AppError`
#[test]
fn an_error_body_replaces_the_data_under_fetch_and_leaves_it_under_fetch_swr() {
    let _guest = start_guest();
    let mut plain = Query::new();
    let mut kept = Query::new();
    let render = |ui: &mut Ui, plain: &mut Query, kept: &mut Query| {
        plain.fetch(ui, "/plain");
        kept.fetch_swr(ui, "/kept");
    };
    let first = run(0, &[], |ui| render(ui, &mut plain, &mut kept)).sqes;
    assert_eq!(first[1].flags, SQE_DROP_ERROR_BODY);
    let answers = [answer(&first[0], b"plain"), answer(&first[1], b"kept")];
    run(1, &answers, |ui| render(ui, &mut plain, &mut kept));
    plain.invalidate();
    kept.invalidate();
    let second = run(2, &[], |ui| render(ui, &mut plain, &mut kept)).sqes;
    assert_eq!(second.len(), 2);
    assert_eq!(read_text(plain.data()), Some("plain"));
    let foreign = Cqe {
        user_data: second[0].user_data + (1 << 16),
        ..answer(&second[0], b"x")
    };
    let unclaimed = Sqe {
        user_data: 200,
        ..second[0]
    };
    let errors = [
        foreign,
        complete(&unclaimed, CQE_OUTCOME_OK, 0),
        app_error(&second[0], b"gone", 404),
        app_error(&second[1], b"", 409),
    ];
    run(3, &errors, |ui| render(ui, &mut plain, &mut kept));
    assert!(plain.data().is_none());
    assert_eq!(plain.error(), Some(NetError::App(404)));
    assert_eq!(read_text(plain.error_body()), Some("gone"));
    assert_eq!(read_text(kept.data()), Some("kept"));
    assert_eq!(kept.error(), Some(NetError::App(409)));
    assert!(kept.error_body().is_none());
    plain.invalidate();
    run(4, &[], |ui| render(ui, &mut plain, &mut kept));
    assert!(plain.is_loading());
    assert!(plain.error_body().is_none());
}

// Catches an `Oversized` that sends again past its second send or without a known length, and a block too small for the
// length, two classes past the default included
#[test]
fn a_query_sends_once_more_after_an_oversized_answer_of_known_length() {
    let _guest = start_guest();
    let mut grows = Query::new();
    let mut huge = Query::new();
    let mut unknown = Query::new();
    let mut render = |ui: &mut Ui| {
        grows.fetch(ui, "/grows");
        huge.fetch(ui, "/huge");
        unknown.fetch(ui, "/unknown");
    };
    let first = run(0, &[], &mut render).sqes;
    assert_eq!(first[0].recv_len, DEFAULT_BYTES);
    let oversized = [
        oversize(&first[0], 40_000),
        oversize(&first[1], 200_000),
        oversize(&first[2], u32::MAX),
    ];
    let second = run(1, &oversized, &mut render).sqes;
    assert_eq!(second.len(), 2);
    assert!(second[0].recv_len >= 40_000 && second[1].recv_len >= 200_000);
    let third = run(2, &[oversize(&second[0], 50_000)], &mut render).sqes;
    assert!(third.is_empty());
    drop(render);
    assert!(huge.is_loading() && huge.error().is_none());
    assert_eq!(
        grows.error(),
        Some(NetError::Transport(TransportError::Oversized))
    );
    assert_eq!(
        unknown.error(),
        Some(NetError::Transport(TransportError::Oversized))
    );
}

// Catches a `TooManyOps` of a server that puts a `Query` back to waiting, which would send it again in every frame
#[test]
fn a_query_ends_with_too_many_ops_from_the_server() {
    let _guest = start_guest();
    let mut query = Query::new();
    let sent = run(0, &[], |ui| query.fetch(ui, "/a")).sqes[0];
    let refused = [complete(
        &sent,
        CQE_OUTCOME_TRANSPORT_ERROR,
        TRANSPORT_ERR_TOO_MANY_OPS,
    )];
    let after = run(1, &refused, |ui| query.fetch(ui, "/a"));
    assert!(after.sqes.is_empty());
    assert_eq!(
        query.error(),
        Some(NetError::Transport(TransportError::TooManyOps))
    );
}

// Catches a second send that blanks the data of an invalidated `fetch`, a changed request that sends into the class of an
// earlier `Oversized`, and a block that shrinks back to the default at a change without a new `reserve`
#[test]
fn a_query_keeps_its_data_through_a_second_send_and_its_block_across_changes() {
    let _guest = start_guest();
    let mut query = Query::new();
    let a = run(0, &[], |ui| query.fetch(ui, "/a")).sqes[0];
    run(1, &[answer(&a, b"old")], |ui| query.fetch(ui, "/a"));
    query.invalidate();
    let stale = run(2, &[], |ui| query.fetch(ui, "/a")).sqes[0];
    let resend = run(3, &[oversize(&stale, 200_000)], |ui| query.fetch(ui, "/a")).sqes[0];
    assert!(resend.recv_len >= 200_000);
    assert_eq!(read_text(query.data()), Some("old"));
    run(4, &[answer(&resend, b"big")], |ui| query.fetch(ui, "/a"));
    let changed = run(5, &[], |ui| query.fetch(ui, "/b")).sqes[0];
    assert_eq!(
        (changed.recv_ptr, changed.recv_len),
        (resend.recv_ptr, resend.recv_len)
    );
    run(6, &[answer(&changed, b"b")], |ui| query.fetch(ui, "/b"));
    query.reserve(1024);
    let shrunk = run(7, &[], |ui| query.fetch(ui, "/c")).sqes[0];
    assert_eq!(shrunk.recv_len, 1024);
    let mut other = Query::new();
    let x = run(8, &[], |ui| other.fetch(ui, "/x")).sqes[0];
    let y = run(9, &[oversize(&x, 40_000)], |ui| other.fetch(ui, "/y")).sqes[0];
    assert_eq!((y.recv_ptr, y.recv_len), (x.recv_ptr, DEFAULT_BYTES));
    let mut late = Query::new();
    let z = run(10, &[], |ui| late.fetch(ui, "/z")).sqes[0];
    run(11, &[oversize(&z, 40_000)], |ui| {
        fill_sqe_list(0);
        late.fetch(ui, "/w");
    });
    let w = run(12, &[], |ui| late.fetch(ui, "/w")).sqes[0];
    assert_eq!(w.recv_len, DEFAULT_BYTES);
}

// Catches a block freed while a text of the frame still points into it, through the send of an `Action` that read its
// error body, a `Query` replaced after its data was read, and an `Action` whose answer was taken, and a taken answer whose
// block stays with its handle
#[test]
fn an_answer_read_in_a_frame_keeps_its_bytes_when_its_block_is_freed_in_that_frame() {
    let _guest = start_guest();
    let mut save = Action::new();
    let mut items = Query::new();
    let mut other = Query::new();
    let first = run(0, &[], |ui| {
        assert!(save.send(ui, "/save", b"1"));
        items.fetch(ui, "/items");
    })
    .sqes;
    let answers = [
        app_error(&first[0], b"refused", 409),
        answer(&first[1], b"items"),
    ];
    run(1, &answers, |ui| items.fetch(ui, "/items"));
    let resent = run(2, &[], |ui| {
        let refused = find_raw(save.error_body().unwrap().bytes());
        let data = find_raw(items.data().unwrap().bytes());
        assert!(save.send(ui, "/save", b"2"));
        items = Query::new();
        other.fetch(ui, "/other");
        assert_eq!(read_raw(refused), b"refused");
        assert_eq!(read_raw(data), b"items");
    })
    .sqes;
    assert_eq!(resent[0].recv_ptr, first[0].recv_ptr);
    let mut late = Action::new();
    run(3, &[answer(&resent[0], b"saved")], |ui| {
        let taken = find_raw(save.take_completed().unwrap().unwrap().bytes());
        assert!(late.send(ui, "/late", b"3"));
        assert_eq!(read_raw(taken), b"saved");
    });
    let mut next = Action::new();
    let reused = run(4, &[], |ui| assert!(next.send(ui, "/next", b"4"))).sqes[0];
    assert_eq!(reused.recv_ptr, resent[0].recv_ptr);
}

// Catches stale length and UTF-8 flags surviving a cancelled completion writeback, or pending cancels omitting redraw
#[test]
fn an_answer_that_lands_on_a_block_with_a_waiting_cancel_empties_it() {
    let _guest = start_guest();
    let mut query = Query::new();
    let too_long = String::from("/") + &"a".repeat(MAX_ROUTE_LEN);
    let a = run(0, &[], |ui| query.fetch_swr(ui, "/a")).sqes[0];
    let b = run(1, &[answer(&a, b"a")], |ui| query.fetch_swr(ui, "/b")).sqes[0];
    let failed = run(2, &[], |ui| {
        fill_sqe_list(0);
        query.fetch_swr(ui, too_long.as_str());
    });
    assert!(failed.asks_redraw);
    assert_eq!(read_text(query.data()), Some("a"));
    assert_eq!(
        query.error(),
        Some(NetError::Transport(TransportError::InvalidArg))
    );
    let landed = run(3, &[answer(&b, b"bbbb")], |ui| {
        query.fetch_swr(ui, too_long.as_str())
    });
    assert!(landed.sqes.is_empty());
    assert!(query.data().is_none());
}

// Catches a call that takes one of the two places a `navigate` and a `scroll_into_view` keep in the list of the frame
#[test]
fn calls_leave_two_places_of_the_list_for_the_view() {
    let _guest = start_guest();
    let mut query = Query::new();
    let frame = run(0, &[], |ui| {
        fill_sqe_list(0);
        query.fetch(ui, "/a");
        navigate("/next");
    });
    let own: Vec<u16> = find_own(&frame.sqes).iter().map(|sqe| sqe.op).collect();
    assert_eq!(own, [OP_NAVIGATE_ROUTE]);
    assert!(frame.asks_redraw);
    let mut save = Action::new();
    let body = find_borrowed(MAX_SQE_SEND_BYTES_PER_FRAME - 2);
    let full = run(1, &[], |ui| {
        assert!(save.send_borrowed(ui, "/x", body));
        navigate("/next");
    });
    assert_eq!(full.sqes.len(), 1);
    assert_eq!(
        save.error(),
        Some(NetError::Transport(TransportError::InvalidArg))
    );
}

// Catches a smaller `reserve` lost while the data of `fetch_swr` does not fit it
#[test]
fn a_smaller_reserve_waits_until_the_data_fits_its_class() {
    let _guest = start_guest();
    let mut query = Query::new();
    query.reserve(40_000);
    let a = run(0, &[], |ui| query.fetch_swr(ui, "/a")).sqes[0];
    run(1, &[answer(&a, &vec![b'x'; 40_000])], |ui| {
        query.fetch_swr(ui, "/a")
    });
    query.reserve(1024);
    let b = run(2, &[], |ui| query.fetch_swr(ui, "/b")).sqes[0];
    assert_eq!(b.recv_ptr, a.recv_ptr);
    run(3, &[answer(&b, b"0123456789")], |ui| {
        query.fetch_swr(ui, "/b")
    });
    let c = run(4, &[], |ui| query.fetch_swr(ui, "/c")).sqes[0];
    assert_eq!(c.recv_len, 1024);
}

// Catches a degraded mark that turns off while the answer it belongs to stays on screen, and one that stays after its
// answer left the block
#[test]
fn the_degraded_mark_follows_the_answer_the_handle_holds() {
    let _guest = start_guest();
    let mut kept = Query::new();
    let mut plain = Query::new();
    let first = run(0, &[], |ui| {
        kept.fetch_swr(ui, "/k");
        plain.fetch(ui, "/p");
    })
    .sqes;
    let degraded = |sqe: &Sqe, body: &[u8]| Cqe {
        flags: CQE_UTF8 | CQE_DEGRADED,
        ..answer(sqe, body)
    };
    run(
        1,
        &[degraded(&first[0], b"k"), degraded(&first[1], b"p")],
        |_| {},
    );
    kept.invalidate();
    let second = run(2, &[], |ui| {
        kept.fetch_swr(ui, "/k");
        plain.fetch(ui, "/q");
    })
    .sqes;
    assert!(kept.is_degraded() && !plain.is_degraded());
    run(3, &[answer(&second[0], b"k2")], |_| {});
    assert!(!kept.is_degraded());
}

// Catches a page of handles replaced in one frame that ends with `OutOfMemory`, while the blocks of the old page come
// back at the next frame
#[test]
fn a_page_of_handles_replaced_in_one_frame_waits_for_the_blocks_it_freed() {
    let _guest = start_guest();
    let paths: Vec<String> = (1..HEAP_BYTES / DEFAULT_BYTES)
        .map(|at| std::format!("/item/{at}"))
        .collect();
    let mut page: Vec<Query> = paths.iter().map(|_| Query::new()).collect();
    let mut save = Action::new();
    let first = run(0, &[], |ui| {
        for (query, path) in page.iter_mut().zip(&paths) {
            query.fetch(ui, path.as_str());
        }
        assert!(save.send(ui, "/save", b"1"));
    })
    .sqes;
    assert_eq!(first.len(), paths.len() + 1);
    let answers: Vec<Cqe> = first.iter().map(|sqe| answer(sqe, b"old")).collect();
    let replaced = run(1, &answers, |ui| {
        page = paths.iter().map(|_| Query::new()).collect();
        for (query, path) in page.iter_mut().zip(&paths) {
            query.fetch(ui, path.as_str());
        }
        assert!(save.take_completed().is_some());
        assert!(!save.send(ui, "/save", b"2"));
    });
    assert!(replaced.sqes.is_empty() && replaced.asks_redraw);
    assert!(
        page.iter()
            .all(|query| query.is_loading() && query.error().is_none())
    );
    let sent = run(2, &[], |ui| {
        for (query, path) in page.iter_mut().zip(&paths) {
            query.fetch(ui, path.as_str());
        }
        assert!(save.send(ui, "/save", b"2"));
    })
    .sqes;
    assert_eq!(sent.len(), paths.len() + 1);
    let answers: Vec<Cqe> = sent.iter().map(|sqe| answer(sqe, b"new")).collect();
    run(3, &answers, |_| {});
    assert!(
        page.iter()
            .all(|query| read_text(query.data()) == Some("new"))
    );
}

// Catches an `invalidate` between an `Oversized` and its second send that sends into the block of the first one
#[test]
fn an_invalidate_before_the_second_send_keeps_the_class_of_the_known_length() {
    let _guest = start_guest();
    let mut query = Query::new();
    let a = run(0, &[], |ui| query.fetch(ui, "/a")).sqes[0];
    run(1, &[oversize(&a, 40_000)], |_| {});
    query.invalidate();
    let b = run(2, &[], |ui| query.fetch(ui, "/a")).sqes[0];
    assert!(b.recv_len >= 40_000);
}

// Catches a changed request near 32 MiB of open send bytes that counts the op it replaces against the limit
#[test]
fn a_changed_request_counts_the_bytes_of_the_op_it_replaces_as_free() {
    let _guest = start_guest();
    let [mut a, mut b] = [(); 2].map(|()| Action::new());
    let body = find_borrowed(MAX_SQE_SEND_BYTES_PER_FRAME - 4096 - 2);
    run(0, &[], |ui| assert!(a.send_borrowed(ui, "/a", body)));
    run(1, &[], |ui| assert!(b.send_borrowed(ui, "/b", body)));
    let value = vec![b'v'; 3990];
    let first = String::from("/") + &"a".repeat(3999);
    let second = String::from("/") + &"b".repeat(3999);
    let mut query = Query::new();
    let sent = run(2, &[], |ui| {
        query.fetch(ui, req(first.as_str()).meta("k", value.as_slice()))
    });
    assert_eq!(sent.sqes.len(), 1);
    let changed = run(3, &[], |ui| {
        query.fetch(ui, req(second.as_str()).meta("k", value.as_slice()))
    });
    assert_eq!(changed.sqes.len(), 2);
}

// Catches the old block of a move or of a failed send freed while a text of the frame still points into it
#[test]
fn a_moved_or_failed_block_keeps_its_bytes_to_the_end_of_the_frame() {
    let _guest = start_guest();
    let mut kept = Query::new();
    let mut save = Action::new();
    let [mut one, mut two] = [(); 2].map(|()| Query::new());
    let first = run(0, &[], |ui| {
        kept.fetch_swr(ui, "/k");
        assert!(save.send(ui, "/s", b"1"));
    })
    .sqes;
    let answers = [
        answer(&first[0], b"kept"),
        app_error(&first[1], b"refused", 409),
    ];
    run(1, &answers, |ui| kept.fetch_swr(ui, "/k"));
    let too_long = String::from("/") + &"a".repeat(MAX_ROUTE_LEN);
    run(2, &[], |ui| {
        let data = find_raw(kept.data().unwrap().bytes());
        let refused = find_raw(save.error_body().unwrap().bytes());
        kept.reserve(64 * 1024);
        kept.fetch_swr(ui, "/k2");
        assert!(save.send(ui, too_long.as_str(), b"2"));
        one.fetch(ui, "/one");
        two.fetch(ui, "/two");
        assert_eq!(read_raw(data), b"kept");
        assert_eq!(read_raw(refused), b"refused");
    });
    assert_eq!(read_text(kept.data()), Some("kept"));
}

// Catches open requests past 32 MiB of bytes that the Host answers with `Busy`, a wait that asks a frame a completion
// brings, and a body past the bytes of a frame that ends with `OutOfMemory` from its copy
#[test]
fn sends_past_32_mib_of_open_requests_wait_for_a_completion() {
    let _guest = start_guest();
    let [mut a, mut b, mut c, mut huge] = [(); 4].map(|()| Action::new());
    let first = run(0, &[], |ui| {
        assert!(a.send_borrowed(ui, "/a", find_borrowed(15 * MIB)))
    })
    .sqes[0];
    run(1, &[], |ui| {
        assert!(b.send_borrowed(ui, "/b", find_borrowed(15 * MIB)))
    });
    let waiting = run(2, &[], |ui| {
        assert!(!c.send_borrowed(ui, "/c", find_borrowed(3 * MIB)))
    });
    assert!(waiting.sqes.is_empty());
    assert!(!waiting.asks_redraw);
    assert_eq!(slots::read_held_send(), 30 * MIB + 4);
    let sent = run(3, &[answer(&first, b"")], |ui| {
        assert!(c.send_borrowed(ui, "/c", find_borrowed(3 * MIB)))
    });
    assert_eq!(sent.sqes.len(), 1);
    let replaced = run(4, &[], |ui| {
        b.reset();
        assert!(b.send_borrowed(ui, "/b", find_borrowed(15 * MIB)));
    });
    assert_eq!(replaced.sqes.len(), 2);
    let refused = run(4, &[], |ui| {
        assert!(huge.send(ui, "/huge", find_borrowed(16 * MIB)))
    });
    assert_eq!(refused.arena_bytes, 0);
    assert_eq!(
        huge.error(),
        Some(NetError::Transport(TransportError::InvalidArg))
    );
}

// Catches `Action::reset` omitting redraw on a deferred cancel, `send` bypassing a pending cancel, or idle blocks leaking
#[test]
fn a_reset_cancels_the_op_and_its_block_goes_back_once_the_cancel_is_written() {
    let _guest = start_guest();
    let mut save = Action::new();
    let mut other = Action::new();
    let sent = run(0, &[], |ui| assert!(save.send(ui, "/save", b"1"))).sqes[0];
    let reset = run(1, &[], |ui| {
        fill_sqe_list(0);
        save.reset();
        assert!(!save.send(ui, "/save", b"2"));
    });
    assert!(find_own(&reset.sqes).is_empty());
    assert!(reset.asks_redraw);
    assert!(!save.is_pending() && save.error().is_none());
    let next = run(2, &[], |ui| assert!(other.send(ui, "/other", b"3"))).sqes;
    assert_eq!(next[0], cancel_of(&sent));
    assert_eq!(next[1].recv_ptr, sent.recv_ptr);
}

// Catches an error, an error body or a degraded mark that outlives its request, a block kept by a send that failed before
// its `Sqe`, and the code, content type and text of an answer
#[test]
fn an_action_reads_its_error_and_the_fields_of_its_answer() {
    let _guest = start_guest();
    let mut save = Action::new();
    let mut other = Action::new();
    let first = run(0, &[], |ui| assert!(save.send(ui, "/save", b"1"))).sqes[0];
    let refused = Cqe {
        flags: CQE_UTF8 | CQE_DEGRADED,
        ..app_error(&first, b"why", 422)
    };
    run(1, &[refused], |_| {});
    assert_eq!(save.error(), Some(NetError::App(422)));
    assert_eq!(read_text(save.error_body()), Some("why"));
    assert!(save.is_degraded());
    let too_long = String::from("/") + &"a".repeat(MAX_ROUTE_LEN);
    let failed = run(2, &[], |ui| assert!(save.send(ui, too_long.as_str(), b"2")));
    assert!(failed.asks_redraw);
    assert_eq!(
        save.error(),
        Some(NetError::Transport(TransportError::InvalidArg))
    );
    assert!(save.error_body().is_none() && !save.is_degraded());
    let second = run(3, &[], |ui| assert!(other.send(ui, "/other", b"3"))).sqes[0];
    assert_eq!(second.recv_ptr, first.recv_ptr);
    let json = Cqe {
        flags: CQE_DEGRADED,
        content_type: CONTENT_JSON,
        code: 201,
        ..answer(&second, b"{}")
    };
    run(4, &[json], |_| {});
    assert!(other.is_degraded());
    let taken = other.take_completed().unwrap().unwrap();
    let fields = (
        taken.bytes(),
        taken.content_type(),
        taken.code(),
        taken.text(),
    );
    assert_eq!(fields, (&b"{}"[..], CONTENT_JSON, 201, None));
    let third = run(5, &[], |ui| assert!(other.send(ui, "/other", b"4"))).sqes[0];
    assert!(!other.is_degraded());
    let degraded = Cqe {
        flags: CQE_DEGRADED,
        ..answer(&third, b"")
    };
    run(6, &[degraded], |_| {});
    assert!(other.is_degraded());
    other.reset();
    assert!(!other.is_degraded());
}

// Catches a slot taken from an `Action` whose success is younger than 1.5 s, and an idle or spent `Action` that keeps its
// slot when every slot is taken
#[test]
fn a_spent_or_idle_action_gives_its_slot_to_a_new_handle() {
    let _guest = start_guest();
    let too_long = String::from("/") + &"a".repeat(MAX_ROUTE_LEN);
    let mut failed: Vec<Action> = (0..slots::SLOT_COUNT - 1).map(|_| Action::new()).collect();
    let mut done = Action::new();
    let sent = run(0, &[], |ui| {
        for action in &mut failed {
            assert!(action.send(ui, too_long.as_str(), b""));
        }
        assert!(done.send(ui, "/done", b""));
    })
    .sqes[0];
    run(0, &[answer(&sent, b"ok")], |_| {});
    let [mut early, mut spent, mut idle] = [(); 3].map(|()| Query::new());
    let mut refused = Action::new();
    let full = run(1_000_000, &[], |ui| {
        early.fetch(ui, "/early");
        assert!(refused.send(ui, "/refused", b""));
    });
    assert!(full.asks_redraw);
    assert_eq!(
        refused.take_completed().map(|result| result.err()),
        Some(Some(NetError::Transport(TransportError::OutOfMemory)))
    );
    assert_eq!(
        early.error(),
        Some(NetError::Transport(TransportError::OutOfMemory))
    );
    let taken = run(2_000_000, &[], |ui| spent.fetch(ui, "/spent")).sqes;
    assert_eq!(taken.len(), 1);
    assert!(done.take_completed().is_none());
    let reused = run(2_000_000, &[], |ui| {
        failed[0].reset();
        idle.fetch(ui, "/idle");
    });
    assert_eq!(reused.sqes.len(), 1);
}

// Catches an Action that sends again while one request is in flight, a result given twice, a body left out of the arena,
// and the fields of an empty, a borrowed and an unread send that Pass 0 refuses
#[test]
fn an_action_sends_one_request_at_a_time_and_gives_its_result_once() {
    let _guest = start_guest();
    let mut save = Action::new();
    let request = req("/save")
        .content_type(CONTENT_JSON)
        .no_0rtt()
        .quic_only();
    let first = run(0, &[], |ui| {
        assert!(save.send(ui, request, b"{\"a\":1}"));
        assert!(!save.send(ui, request, b"{}"));
    });
    assert_eq!(first.sqes.len(), 1);
    let sent = first.sqes[0];
    assert_eq!(
        (sent.op, sent.flags, sent.content_type),
        (OP_ACTION, SQE_QUIC_ONLY, CONTENT_JSON)
    );
    assert_eq!(read_guest(sent.send_ptr, sent.send_len), b"{\"a\":1}");
    assert!(save.is_pending());
    run(1, &[answer(&sent, b"saved")], |_| {});
    assert_eq!(
        save.take_completed().map(|result| read_text(result.ok())),
        Some(Some("saved"))
    );
    assert!(save.take_completed().is_none());
    let mut unread = Action::new();
    unread.reserve(0);
    let more = run(2, &[], |ui| {
        assert!(save.send_borrowed(ui, request, find_borrowed(3)));
        assert!(unread.send(ui, request, b""));
    });
    assert_eq!(
        (more.sqes[0].send_ptr, more.sqes[0].send_len),
        (BORROWED_AT, 3)
    );
    let empty = more.sqes[1];
    let fields = [
        empty.send_ptr,
        empty.send_len,
        empty.recv_ptr,
        empty.recv_len,
    ];
    assert_eq!(fields, [0; 4]);
    assert_eq!(empty.content_type, 0);
}

// Catches params written after a fragment, a second `?`, bytes left unencoded, meta pairs out of the packed layout, and a
// request past 32 params or with a value past 65 535 bytes that reaches Pass 0
#[test]
fn a_request_writes_its_params_ahead_of_the_fragment_and_its_meta_after_the_path() {
    let _guest = start_guest();
    let mut query = Query::new();
    let request = req("/find?x=1#top")
        .param("q", "a b&c")
        .meta("lang", "el")
        .timeout_ms(500);
    let sqe = run(0, &[], |ui| query.fetch(ui, request)).sqes[0];
    assert_eq!(
        read_guest(sqe.path_ptr, sqe.path_len),
        b"/find?x=1&q=a%20b%26c#top"
    );
    assert_eq!(
        read_guest(sqe.meta_ptr, sqe.meta_len),
        b"\x04\x00\x02\x00langel"
    );
    assert_eq!(sqe.timeout_ms, 500);
    let encoded = std::format!("/users/{}", encode("ü /"));
    assert_eq!(encoded, "/users/%C3%BC%20%2F");
    let mut too_long = Query::new();
    let path = String::from("/") + &"a".repeat(MAX_ROUTE_LEN);
    let frame = run(1, &[], |ui| {
        query.fetch(ui, req("/find").no_0rtt());
        too_long.fetch(ui, path.as_str());
    });
    assert_eq!(
        frame.sqes.iter().filter(|sqe| sqe.op == OP_QUERY).count(),
        1
    );
    assert_eq!(frame.sqes[1].flags, SQE_NO_0RTT);
    assert_eq!(
        too_long.error(),
        Some(NetError::Transport(TransportError::InvalidArg))
    );
    let value = vec![b'v'; 70_000];
    let [mut params, mut more_params, mut long_meta] = [(); 3].map(|()| Query::new());
    let frame = run(2, &[], |ui| {
        params.fetch(
            ui,
            (0..32).fold(req("/p"), |request, _| request.param("k", "v")),
        );
        more_params.fetch(
            ui,
            (0..33).fold(req("/p"), |request, _| request.param("k", "v")),
        );
        long_meta.fetch(ui, req("/m").meta("k", value.as_slice()));
    });
    assert_eq!(frame.sqes.len(), 1);
    let refused = Some(NetError::Transport(TransportError::InvalidArg));
    assert_eq!([more_params.error(), long_meta.error()], [refused; 2]);
}

// Catches a dropped handle whose op keeps running, whose block stays taken, whose cancel waits past a full list, or whose
// block another handle takes in the frame of the drop
#[test]
fn a_dropped_handle_cancels_its_op_and_frees_its_block_for_the_next_frame() {
    let _guest = start_guest();
    let mut first = Query::new();
    let sent = run(0, &[], |ui| first.fetch(ui, "/a")).sqes[0];
    let dropped = run(1, &[], |_| {
        fill_sqe_list(0);
        drop(first);
    });
    assert!(find_own(&dropped.sqes).is_empty());
    assert!(dropped.asks_redraw);
    let mut second = Query::new();
    let next = run(2, &[], |ui| second.fetch(ui, "/b")).sqes;
    assert_eq!(next[0], cancel_of(&sent));
    assert_eq!((next[1].op, next[1].recv_ptr), (OP_QUERY, sent.recv_ptr));
    let mut third = Query::new();
    let freed = run(3, &[], |ui| {
        drop(core::mem::take(&mut second));
        third.fetch(ui, "/c");
    });
    assert_eq!(freed.sqes[0], cancel_of(&next[1]));
    assert_ne!(freed.sqes[1].recv_ptr, next[1].recv_ptr);
    let mut fourth = Query::new();
    let reused = run(4, &[], |ui| fourth.fetch(ui, "/d")).sqes[0];
    assert_eq!(reused.recv_ptr, next[1].recv_ptr);
}

// Catches `Busy` appearing before 150 ms, `Success` ending early or lingering past 1.5 s, or timed transitions omitting
// scheduled redraws
#[test]
fn an_action_shows_busy_after_150_ms_and_success_for_1_5_s() {
    let _guest = start_guest();
    let mut save = Action::new();
    let mut states = Vec::new();
    let sent = run(SEND_AT_US, &[], |ui| {
        states.push(save.button_state(ui));
        assert!(save.send(ui, "/save", b"{}"));
    });
    assert_eq!(sent.redraw_at_us, BUSY_AT_US);
    let mut read_at = |now_us: u64, cqes: &[Cqe]| {
        let frame = run(now_us, cqes, |ui| states.push(save.button_state(ui)));
        frame.redraw_at_us
    };
    read_at(BUSY_AT_US - 1, &[]);
    read_at(BUSY_AT_US, &[]);
    let success_redraw_at = read_at(ANSWER_AT_US, &[answer(&sent.sqes[0], b"ok")]);
    read_at(READY_AT_US - 1, &[]);
    read_at(READY_AT_US, &[]);
    assert_eq!(success_redraw_at, READY_AT_US);
    let expected = [
        ButtonState::Ready,
        ButtonState::Ready,
        ButtonState::Busy,
        ButtonState::Success,
        ButtonState::Success,
        ButtonState::Ready,
    ];
    assert_eq!(states, expected);
}

// Catches `fetch` dropping `FRAME_OUTPUT_HOLD` before `MAX_HOLD_US` elapses, holding past it, or holding after completion
#[test]
fn a_query_under_fetch_holds_its_frames_until_max_hold_us_of_its_send() {
    let _guest = start_guest();
    let mut query = Query::new();
    let sent = run(SEND_AT_US, &[], |ui| query.fetch(ui, "/items"));
    assert!(sent.asks_hold);
    let last = run(SEND_AT_US + MAX_HOLD_US - 1, &[], |ui| {
        query.fetch(ui, "/items")
    });
    assert!(last.asks_hold);
    let late = run(SEND_AT_US + MAX_HOLD_US, &[], |ui| {
        query.fetch(ui, "/items")
    });
    assert!(!late.asks_hold);
    let mut other = Query::new();
    let first = run(0, &[], |ui| other.fetch(ui, "/a"));
    let answered = run(1, &[answer(&first.sqes[0], b"[1]")], |ui| {
        other.fetch(ui, "/a")
    });
    assert!(!answered.asks_hold);
}

// Catches `fetch_swr` or an idle frame setting `FRAME_OUTPUT_HOLD`
#[test]
fn fetch_swr_and_a_frame_without_a_query_do_not_hold() {
    let _guest = start_guest();
    let mut query = Query::new();
    let swr = run(SEND_AT_US, &[], |ui| query.fetch_swr(ui, "/items"));
    assert_eq!(swr.sqes.len(), 1);
    assert!(!swr.asks_hold);
    let plain = run(SEND_AT_US + 1, &[], |_| {});
    assert!(!plain.asks_hold);
}

// Catches a `Query` waiting for SQE room omitting `FRAME_OUTPUT_HOLD` or resetting its `MAX_HOLD_US` start time each frame
#[test]
fn a_query_waiting_for_room_holds_until_max_hold_us_of_its_first_wait() {
    let _guest = start_guest();
    let mut query = Query::new();
    let waits = run(SEND_AT_US, &[], |ui| {
        fill_sqe_list(0);
        query.fetch(ui, "/a");
    });
    assert!(find_own(&waits.sqes).is_empty());
    assert!(waits.asks_hold);
    let late = run(SEND_AT_US + MAX_HOLD_US, &[], |ui| {
        fill_sqe_list(0);
        query.fetch(ui, "/a");
    });
    assert!(query.is_loading());
    assert!(!late.asks_hold);
}

// Catches `invalidate` followed by `fetch` holding the frame while existing `Ok` data stays visible
#[test]
fn a_query_whose_data_stays_on_screen_does_not_hold() {
    let _guest = start_guest();
    let mut query = Query::new();
    let first = run(SEND_AT_US, &[], |ui| query.fetch(ui, "/items"));
    let answer = [answer(&first.sqes[0], b"[1]")];
    run(SEND_AT_US + 1, &answer, |ui| query.fetch(ui, "/items"));
    query.invalidate();
    let refresh = run(SEND_AT_US + 2, &[], |ui| query.fetch(ui, "/items"));
    assert_eq!(refresh.sqes.len(), 1);
    assert!(!refresh.asks_hold);
}

// Catches `fetch` holding the frame when joining an identical request already sent by `fetch_swr`
#[test]
fn a_fetch_of_a_request_that_a_fetch_swr_already_sent_does_not_hold() {
    let _guest = start_guest();
    let mut search = Query::new();
    run(SEND_AT_US, &[], |ui| search.fetch_swr(ui, "/search"));
    let same = run(SEND_AT_US + 1, &[], |ui| search.fetch(ui, "/search"));
    assert!(same.sqes.is_empty());
    assert!(!same.asks_hold);
}

// Catches a stale retry resetting its hold window on every waiting frame, or a changed `fetch` after `fetch_swr` keeping
// `MARK_KEEPS_DATA` while waiting for SQE room and skipping its hold
#[test]
fn a_request_that_waits_holds_from_its_first_wait_with_the_mark_of_its_own_fetch() {
    let _guest = start_guest();
    let mut retry = Query::new();
    let sent = run(SEND_AT_US, &[], |ui| retry.fetch(ui, "/a"));
    let failed = [complete(
        &sent.sqes[0],
        CQE_OUTCOME_TRANSPORT_ERROR,
        TRANSPORT_ERR_TOO_MANY_OPS,
    )];
    run(SEND_AT_US + 1, &failed, |ui| retry.fetch(ui, "/a"));
    retry.invalidate();
    let wait = |now_us: u64, query: &mut Query, request: &str| {
        run(now_us, &[], |ui| {
            fill_sqe_list(0);
            query.fetch(ui, request);
        })
    };
    assert!(wait(SEND_AT_US + 2, &mut retry, "/a").asks_hold);
    let late = wait(SEND_AT_US + 2 + MAX_HOLD_US, &mut retry, "/a");
    assert!(retry.is_loading());
    assert!(!late.asks_hold);

    let mut search = Query::new();
    let sent = run(SEND_AT_US, &[], |ui| search.fetch_swr(ui, "/b"));
    let answer = [answer(&sent.sqes[0], b"[1]")];
    run(SEND_AT_US + 1, &answer, |ui| search.fetch_swr(ui, "/b"));
    assert!(wait(SEND_AT_US + 2, &mut search, "/c").asks_hold);
}

// Catches an automatic `Oversized` resend opening a fresh `MAX_HOLD_US` window, or a changed request waiting for SQE room
// inheriting the replaced request's hold window
#[test]
fn a_second_send_keeps_the_window_of_the_first_and_a_change_opens_a_new_one() {
    let _guest = start_guest();
    let mut fast = Query::new();
    let mut slow = Query::new();
    let sent = run(SEND_AT_US, &[], |ui| {
        fast.fetch(ui, "/fast");
        slow.fetch(ui, "/slow");
    });
    let oversized = [oversize(&sent.sqes[0], 40_000)];
    let resent = run(SEND_AT_US + 10, &oversized, |ui| fast.fetch(ui, "/fast"));
    assert_eq!(resent.sqes.len(), 1);
    assert!(resent.asks_hold);
    let oversized = [oversize(&sent.sqes[1], 40_000)];
    let late = run(SEND_AT_US + MAX_HOLD_US, &oversized, |ui| {
        slow.fetch(ui, "/slow")
    });
    assert_eq!(late.sqes.len(), 1);
    assert!(!late.asks_hold);
    let mut query = Query::new();
    run(SEND_AT_US, &[], |ui| {
        fill_sqe_list(0);
        query.fetch(ui, "/a");
    });
    let changed = run(SEND_AT_US + MAX_HOLD_US, &[], |ui| {
        fill_sqe_list(0);
        query.fetch(ui, "/b");
    });
    assert!(query.is_loading());
    assert!(changed.asks_hold);
    let mut moved = Query::new();
    run(SEND_AT_US, &[], |ui| {
        fill_sqe_list(0);
        moved.fetch(ui, "/c");
    });
    let sent = run(SEND_AT_US + MAX_HOLD_US, &[], |ui| moved.fetch(ui, "/d"));
    assert_eq!(sent.sqes.len(), 1);
    assert!(sent.asks_hold);
}

struct Guest {
    _statics: MutexGuard<'static, ()>,
}

impl Drop for Guest {
    fn drop(&mut self) {
        // @SAFETY the guard still holds the lock of the statics
        unsafe {
            (&raw mut START_FRAME).write(None);
            (&raw mut FINISH_FRAME).write(None);
        }
        GUEST_MEMORY.store(0, Ordering::Relaxed);
    }
}

struct OpenRecv {
    user_data: u64,
    start: u32,
    end: u32,
}

#[rustfmt::skip]
struct FrameOut {
    sqes         : Vec<Sqe>,
    arena_bytes  : u32,
    asks_redraw  : bool,
    asks_hold    : bool,
    redraw_at_us : u64,
}

// The bytes past `BORROWED_AT` keep what an earlier test wrote, since a body read in place does not need zeros
fn start_guest() -> Guest {
    static MEMORY: OnceLock<usize> = OnceLock::new();
    let statics = lock_statics();
    let base = *MEMORY.get_or_init(|| {
        let words = vec![0u128; (MEMORY_BYTES / 16) as usize].into_boxed_slice();
        Box::leak(words).as_mut_ptr().expose_provenance()
    });
    // @SAFETY the memory was leaked above with MEMORY_BYTES bytes, and the lock keeps other tests out of it
    unsafe {
        ptr::write_bytes(
            ptr::with_exposed_provenance_mut::<u8>(base),
            0,
            BORROWED_AT as usize,
        )
    };
    GUEST_MEMORY.store(base, Ordering::Relaxed);
    HEAP_USED.store(0, Ordering::Relaxed);
    OPEN_RECVS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clear();
    slots::reset_statics();
    // @SAFETY the lock is held
    unsafe {
        (&raw mut SQE_LEN).write(0);
        (&raw mut START_FRAME).write(None);
        (&raw mut FINISH_FRAME).write(None);
    }
    Guest { _statics: statics }
}

fn run(now_us: u64, cqes: &[Cqe], render: impl FnOnce(&mut Ui)) -> FrameOut {
    for (at, cqe) in cqes.iter().enumerate() {
        write_guest(
            INPUT_AT + at as u32 * size_of::<Cqe>() as u32,
            bytemuck::bytes_of(cqe),
        );
    }
    let mut ctx = FrameContext {
        frame_arena_offset: ARENA_AT,
        frame_arena_size: ARENA_SIZE,
        host_input_bytes: INPUT_BYTES,
        heap_offset: HEAP_AT,
        heap_size: HEAP_BYTES,
        timestamp_us: now_us,
        cqe_offset: if cqes.is_empty() { 0 } else { INPUT_AT },
        cqe_count: cqes.len() as u32,
        ..FrameContext::default()
    };
    // @SAFETY ctx lives on the stack for the frame, and its arena, input region and heap lie in the guest memory
    unsafe { run_frame(&mut ctx, |_, ui| render(ui)) };
    assert_eq!(ctx.sqe_count == 0, ctx.sqe_offset == 0);
    assert_eq!(ctx.sqe_offset % 8, 0);
    // @SAFETY the lock is held, and the list holds `sqe_count` Sqes
    let sqes: Vec<Sqe> = (0..usize::from(ctx.sqe_count))
        .map(|at| unsafe { SQE_BUF[at] })
        .collect();
    let readable_from = INPUT_AT - ctx.frame_bytes_used;
    let mut open = OPEN_RECVS.lock().unwrap_or_else(PoisonError::into_inner);
    for cqe in cqes {
        open.retain(|recv| recv.user_data != cqe.user_data);
    }
    let mut sent = 0;
    for sqe in &sqes {
        match sqe.op {
            OP_NAVIGATE_ROUTE if sqe.path_ptr != 0 => sent += u64::from(sqe.path_len),
            OP_CANCEL => open.retain(|recv| recv.user_data != sqe.user_data),
            OP_QUERY | OP_ACTION if sqe.recv_len > 0 => {
                let end = sqe.recv_ptr + sqe.recv_len;
                let overlaps =
                    (open.iter()).any(|recv| sqe.recv_ptr < recv.end && recv.start < end);
                assert!(!overlaps, "{sqe:?}");
                open.push(OpenRecv {
                    user_data: sqe.user_data,
                    start: sqe.recv_ptr,
                    end,
                });
            }
            _ => {}
        }
        if matches!(sqe.op, OP_QUERY | OP_ACTION | OP_CANCEL) {
            assert!(passes_pass_0(sqe, readable_from), "{sqe:?}");
            sent += u64::from(sqe.path_len) + u64::from(sqe.meta_len) + u64::from(sqe.send_len);
        }
    }
    assert!(sent <= u64::from(MAX_SQE_SEND_BYTES_PER_FRAME));
    FrameOut {
        sqes,
        arena_bytes: ctx.frame_bytes_used,
        asks_redraw: ctx.output_flags & FRAME_OUTPUT_REQUEST_REDRAW != 0,
        asks_hold: ctx.output_flags & FRAME_OUTPUT_HOLD != 0,
        redraw_at_us: ctx.redraw_at_us,
    }
}

// A copy of the rules of `check_sqe` in `nak-host/src/layout/sqe.rs` for the ops a handle writes
fn passes_pass_0(sqe: &Sqe, readable_from: u32) -> bool {
    let ranges = [
        (sqe.path_ptr, sqe.path_len),
        (sqe.meta_ptr, sqe.meta_len),
        (sqe.send_ptr, sqe.send_len),
    ];
    let is_readable = |(ptr, len): (u32, u32)| {
        let in_arena = ptr >= readable_from && ptr + len <= INPUT_AT;
        let is_borrowed = ptr >= BORROWED_AT && ptr + len <= MEMORY_BYTES;
        len == 0 || in_arena || is_borrowed
    };
    let has_dangling_ptr = (ranges.iter().chain([&(sqe.recv_ptr, sqe.recv_len)]))
        .any(|&(ptr, len)| len == 0 && ptr != 0);
    let is_reserved_set = sqe.reserved0 != 0 || sqe.reserved1 != 0;
    if has_dangling_ptr || is_reserved_set || (sqe.content_type != 0 && sqe.send_len == 0) {
        return false;
    }
    let in_heap = sqe.recv_len == 0
        || (sqe.recv_ptr >= HEAP_AT && sqe.recv_ptr + sqe.recv_len <= HEAP_AT + HEAP_BYTES);
    if !ranges.into_iter().all(is_readable) || !in_heap {
        return false;
    }
    let has_path = (1..=MAX_ROUTE_LEN as u32).contains(&sqe.path_len);
    let has_recv = (1..=MAX_SQE_RECV_LEN).contains(&sqe.recv_len);
    let fits_meta = sqe.meta_len as usize <= MAX_SQE_META_LEN;
    let is_open = sqe.user_data != 0 && sqe.handle == 0;
    let moves_no_bytes = [sqe.path_len, sqe.meta_len, sqe.send_len, sqe.recv_len] == [0; 4];
    match sqe.op {
        OP_QUERY => {
            let flags = SQE_NO_0RTT | SQE_DROP_ERROR_BODY | SQE_QUIC_ONLY;
            is_open && has_path && fits_meta && has_recv && sqe.flags & !flags == 0
        }
        OP_ACTION => {
            let fits_recv = sqe.recv_len <= MAX_SQE_RECV_LEN;
            is_open && has_path && fits_meta && fits_recv && sqe.flags & !SQE_QUIC_ONLY == 0
        }
        _ => {
            let names_one = (sqe.handle != 0) != (sqe.user_data != 0);
            names_one && sqe.flags == 0 && sqe.timeout_ms == 0 && moves_no_bytes
        }
    }
}

// Fills `SQE_BUF` with dummy `OP_CANCEL` entries until `call_places` call slots remain below `MAX_SQES - RESERVED_VIEW_SQES`
fn fill_sqe_list(call_places: u32) {
    let len = MAX_SQES - RESERVED_VIEW_SQES - call_places;
    // @SAFETY the lock is held and the loop stays inside the list
    unsafe {
        for at in (&raw const SQE_LEN).read()..len {
            SQE_BUF[at as usize] = Sqe {
                user_data: FILLER_USER_DATA,
                op: OP_CANCEL,
                ..Sqe::default()
            };
        }
        (&raw mut SQE_LEN).write(len);
        (&raw mut FINISH_FRAME).write(Some(write_sqe_list));
    }
}

fn find_own(sqes: &[Sqe]) -> Vec<Sqe> {
    sqes.iter()
        .copied()
        .filter(|sqe| sqe.user_data != FILLER_USER_DATA)
        .collect()
}

fn cancel_of(sqe: &Sqe) -> Sqe {
    Sqe {
        user_data: sqe.user_data,
        op: OP_CANCEL,
        ..Sqe::default()
    }
}

fn answer(sqe: &Sqe, body: &[u8]) -> Cqe {
    write_guest(sqe.recv_ptr, body);
    Cqe {
        flags: CQE_UTF8,
        content_type: CONTENT_UTF8,
        bytes_written: body.len() as u32,
        code: 200,
        body_len_hint: body.len() as u32,
        ..complete(sqe, CQE_OUTCOME_OK, 200)
    }
}

fn app_error(sqe: &Sqe, body: &[u8], code: u32) -> Cqe {
    Cqe {
        outcome: CQE_OUTCOME_APP_ERROR,
        code,
        ..answer(sqe, body)
    }
}

fn oversize(sqe: &Sqe, hint: u32) -> Cqe {
    Cqe {
        body_len_hint: hint,
        ..complete(sqe, CQE_OUTCOME_TRANSPORT_ERROR, TRANSPORT_ERR_OVERSIZED)
    }
}

fn complete(sqe: &Sqe, outcome: u8, code: u32) -> Cqe {
    Cqe {
        user_data: sqe.user_data,
        op: sqe.op,
        outcome,
        code,
        body_len_hint: u32::MAX,
        ..Cqe::default()
    }
}

fn read_text<'a>(payload: Option<Payload<'a>>) -> Option<&'a str> {
    payload.and_then(|payload| payload.text())
}

fn find_raw(bytes: &[u8]) -> (u32, u32) {
    (find_address(bytes.as_ptr()), bytes.len() as u32)
}

fn read_raw((addr, len): (u32, u32)) -> &'static [u8] {
    read_guest(addr, len)
}

fn find_borrowed(len: u32) -> &'static [u8] {
    read_guest(BORROWED_AT, len)
}

fn read_guest(addr: u32, len: u32) -> &'static [u8] {
    // @SAFETY the tests leak the guest memory, and the range lies inside it
    unsafe { core::slice::from_raw_parts(locate(addr), len as usize) }
}

fn write_guest(addr: u32, bytes: &[u8]) {
    // @SAFETY the range lies inside the guest memory, and the lock keeps other tests out of it
    unsafe { ptr::copy_nonoverlapping(bytes.as_ptr(), locate(addr), bytes.len()) };
}
