extern crate std;

use core::fmt;
use core::ptr;
use core::sync::atomic::{AtomicPtr, Ordering};
use std::boxed::Box;
use std::format;
use std::string::String;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::vec;
use std::vec::Vec;

use nak_abi::frame::{FRAME_OUTPUT_HOLD, FRAME_OUTPUT_REQUEST_REDRAW, FrameContext, MAX_HOLD_US};
use nak_abi::queue::{
    CQE_DEGRADED, CQE_MORE, CQE_OUTCOME_APP_ERROR, CQE_OUTCOME_CANCELLED, CQE_OUTCOME_OK, CQE_OUTCOME_TRANSPORT_ERROR,
    CQE_UTF8, Cqe, MAX_LOG_BYTES, OP_ACTION, OP_CANCEL, OP_LOG_ERROR, OP_LOG_INFO, OP_LOG_WARNING, OP_NAVIGATE_ROUTE,
    OP_QUERY, OP_STREAM_OPEN, OP_STREAM_READ, SQE_DROP_ERROR_BODY, SQE_NO_0RTT, SQE_QUIC_ONLY,
};
use nak_abi::wire::{
    CONTENT_JSON, CONTENT_UTF8, MAX_ROUTE_BYTES, MAX_SQE_RECV_BYTES, MAX_SQE_SEND_BYTES_PER_FRAME,
    MAX_STREAM_CHUNK_BYTES, TRANSPORT_ERR_NOT_FOUND, TRANSPORT_ERR_OVERSIZED, TRANSPORT_ERR_RESET_OR_TRUNCATED,
    TRANSPORT_ERR_TOO_MANY_OPS,
};
use nak_ui::ButtonState;

use super::*;
use crate::host_sim::GUEST_MEMORY;
use crate::tests::lock_statics;
use crate::{HEAP_USED, Ui, find_address, locate, run_frame};

const MEMORY_BYTES: u32 = 48 * MIB;
const MIB: u32 = 1024 * 1024;
const ARENA_AT: u32 = 0x1000;
const ARENA_BYTES: u32 = 0x2F_F000;
const INPUT_BYTES: u32 = 0x10_0000;
const INPUT_AT: u32 = ARENA_AT + ARENA_BYTES - INPUT_BYTES;
const HEAP_AT: u32 = 0x30_0000;
const HEAP_BYTES: u32 = 0x20_0000;
const BORROWED_AT: u32 = 0x60_0000;
const RESERVED_VIEW_SQES: u32 = 2;
const FILLER_USER_DATA: u64 = u64::MAX;
const DEFAULT_BYTES: u32 = 32 * 1024;
const STREAM_BYTES: u32 = 64 * 1024;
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
    let answered = run(2, &[answer(&first.sqes[0], b"[1]")], |ui| query.fetch(ui, "/items"));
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
    assert_eq!((b[0].op, b[0].recv_offset), (OP_QUERY, a.recv_offset));
    assert!(query.data().is_none());
    let pair = run(3, &[], |ui| query.fetch(ui, "/c")).sqes;
    assert_eq!(pair.len(), 2);
    assert_eq!(pair[0], cancel_of(&b[0]));
    assert_eq!((pair[1].op, pair[1].recv_offset), (OP_QUERY, a.recv_offset));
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

// Catches a change swallowed by a hidden or non-fetching frame, reported twice, reported before the first reply or
// after a failed refresh that retains data, and cleared or replaced data failing to report a change.
#[test]
fn query_take_changed_reports_arrival_and_clearing_once() {
    let _guest = start_guest();
    let mut query = Query::new();
    assert!(!query.take_changed());
    let first = run(0, &[], |ui| query.fetch(ui, "/a")).sqes[0];
    assert!(!query.take_changed());
    run(1, &[answer(&first, b"a")], |_hidden| {});
    run(2, &[], |_hidden| {});
    run(3, &[], |ui| {
        assert!(query.take_changed());
        assert_eq!(read_text(query.data()), Some("a"));
        assert!(!query.take_changed());
        query.fetch(ui, "/a");
    });
    assert!(!query.take_changed());

    query.invalidate();
    let refresh = run(4, &[], |ui| query.fetch_swr(ui, "/a")).sqes[0];
    let failed = [complete(&refresh, CQE_OUTCOME_TRANSPORT_ERROR, TRANSPORT_ERR_NOT_FOUND)];
    run(5, &failed, |ui| query.fetch_swr(ui, "/a"));
    assert!(query.error().is_some() && query.data().is_some());
    assert!(!query.take_changed());

    let second = run(6, &[], |ui| query.fetch(ui, "/b")).sqes[0];
    assert!(query.data().is_none() && query.take_changed() && !query.take_changed());
    run(7, &[answer(&second, b"b")], |ui| query.fetch(ui, "/b"));
    assert!(query.take_changed());
    query.invalidate();
    let third = run(8, &[], |ui| query.fetch(ui, "/b")).sqes[0];
    run(9, &[app_error(&third, b"gone", 404)], |ui| query.fetch(ui, "/b"));
    assert!(query.data().is_none() && query.take_changed() && !query.take_changed());
    query.invalidate();
    let fourth = run(10, &[], |ui| query.fetch(ui, "/b")).sqes[0];
    run(11, &[app_error(&fourth, b"gone", 404)], |ui| query.fetch(ui, "/b"));
    assert!(!query.take_changed());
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
    assert_eq!(grows.error(), Some(NetError::Transport(TransportError::Oversized)));
    assert_eq!(unknown.error(), Some(NetError::Transport(TransportError::Oversized)));
}

// Catches a `TooManyOps` of a server that puts a `Query` back to waiting, which would send it again in every frame
#[test]
fn a_query_ends_with_too_many_ops_from_the_server() {
    let _guest = start_guest();
    let mut query = Query::new();
    let sent = run(0, &[], |ui| query.fetch(ui, "/a")).sqes[0];
    let refused = [complete(&sent, CQE_OUTCOME_TRANSPORT_ERROR, TRANSPORT_ERR_TOO_MANY_OPS)];
    let after = run(1, &refused, |ui| query.fetch(ui, "/a"));
    assert!(after.sqes.is_empty());
    assert_eq!(query.error(), Some(NetError::Transport(TransportError::TooManyOps)));
}

// Catches a second send that blanks the data of an invalidated `fetch`, a changed request that sends into the class of an
// earlier `Oversized`, and a block that shrinks back to the default at a change without a new `set_buffer_bytes`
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
        (changed.recv_offset, changed.recv_len),
        (resend.recv_offset, resend.recv_len)
    );
    run(6, &[answer(&changed, b"b")], |ui| query.fetch(ui, "/b"));
    query.set_buffer_bytes(1024);
    let shrunk = run(7, &[], |ui| query.fetch(ui, "/c")).sqes[0];
    assert_eq!(shrunk.recv_len, 1024);
    let mut other = Query::new();
    let x = run(8, &[], |ui| other.fetch(ui, "/x")).sqes[0];
    let y = run(9, &[oversize(&x, 40_000)], |ui| other.fetch(ui, "/y")).sqes[0];
    assert_eq!((y.recv_offset, y.recv_len), (x.recv_offset, DEFAULT_BYTES));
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
    let answers = [app_error(&first[0], b"refused", 409), answer(&first[1], b"items")];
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
    assert_eq!(resent[0].recv_offset, first[0].recv_offset);
    let mut late = Action::new();
    run(3, &[answer(&resent[0], b"saved")], |ui| {
        let taken = find_raw(save.take_completed().unwrap().unwrap().bytes());
        assert!(late.send(ui, "/late", b"3"));
        assert_eq!(read_raw(taken), b"saved");
    });
    let mut next = Action::new();
    let reused = run(4, &[], |ui| assert!(next.send(ui, "/next", b"4"))).sqes[0];
    assert_eq!(reused.recv_offset, resent[0].recv_offset);
}

// Catches stale length and UTF-8 flags surviving a cancelled completion writeback, or pending cancels omitting redraw
#[test]
fn an_answer_that_lands_on_a_block_with_a_waiting_cancel_empties_it() {
    let _guest = start_guest();
    let mut query = Query::new();
    let too_long = String::from("/") + &"a".repeat(MAX_ROUTE_BYTES);
    let a = run(0, &[], |ui| query.fetch_swr(ui, "/a")).sqes[0];
    let b = run(1, &[answer(&a, b"a")], |ui| query.fetch_swr(ui, "/b")).sqes[0];
    let failed = run(2, &[], |ui| {
        fill_sqe_list(0);
        query.fetch_swr(ui, too_long.as_str());
    });
    assert!(failed.asks_redraw);
    assert_eq!(read_text(query.data()), Some("a"));
    assert_eq!(query.error(), Some(NetError::Transport(TransportError::InvalidArg)));
    let landed = run(3, &[answer(&b, b"bbbb")], |ui| query.fetch_swr(ui, too_long.as_str()));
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
    assert_eq!(save.error(), Some(NetError::Transport(TransportError::InvalidArg)));
}

// Catches a refused route that reaches the Host, leaves an earlier navigation of the frame in place or ends without a
// warning in the Console
#[test]
fn an_empty_or_overlong_route_takes_back_the_navigation_of_the_frame_and_logs_a_warning() {
    let _guest = start_guest();
    let too_long = String::from("/") + &"a".repeat(MAX_ROUTE_BYTES);
    for (index, route) in ["", too_long.as_str()].into_iter().enumerate() {
        let frame = run(index as u64, &[], |_| {
            crate::log::info("before");
            navigate("/next");
            crate::log::info("after");
            navigate(route);
        });
        let ops: Vec<u16> = frame.sqes.iter().map(|sqe| sqe.op).collect();
        assert_eq!(ops, [OP_LOG_INFO, OP_LOG_INFO, OP_LOG_WARNING]);
        assert_eq!(crate::log::read_line(&frame.sqes[1]), "after");
        let warning = format!("skipped a route outside 1 to {MAX_ROUTE_BYTES} bytes");
        assert_eq!(crate::log::read_line(&frame.sqes[2]), warning);
    }
}

// Catches a route dropping or swapping parts of its `TextSource`, or sending a truncated route past the limit.
#[test]
fn route_accepts_text_sources_and_rejects_overlong_input() {
    let _guest = start_guest();
    let read = |frame: FrameOut| {
        let len = frame.sqes[0].path_len as usize;
        // @SAFETY the lock is held, and the frame wrote `len` bytes of `ROUTE_BUF`
        let bytes = unsafe { core::slice::from_raw_parts((&raw const ROUTE_BUF).cast::<u8>(), len) };
        (frame.sqes[0].op, String::from_utf8(bytes.to_vec()).unwrap())
    };
    let tag = String::from("γάτες");
    let parts = read(run(0, &[], |_| navigate(("?tag=", &tag, '&', -12i32))));
    assert_eq!(parts, (OP_NAVIGATE_ROUTE, String::from("?tag=γάτες&-12")));
    let formatted = read(run(1, &[], |_| {
        replace_route(format_args!("/photo/{}#{}", 70_000, "top"))
    }));
    assert_eq!(formatted, (OP_NAVIGATE_ROUTE, String::from("/photo/70000#top")));
    let longest = "a".repeat(MAX_ROUTE_BYTES - 1);
    let full = run(2, &[], |_| navigate(("/", &longest)));
    assert_eq!(full.sqes[0].path_len as usize, MAX_ROUTE_BYTES);
    for at in 0..2 {
        let refused = run(3 + at, &[], |_| match at {
            0 => navigate(("/", &longest, 7u32)),
            _ => navigate(format_args!("/{longest}b")),
        });
        let ops: Vec<u16> = refused.sqes.iter().map(|sqe| sqe.op).collect();
        assert_eq!(ops, [OP_LOG_WARNING]);
    }
}

// Catches a line that a later line or a change of its source overwrites before the Host reads it, a long line cut inside
// a character or past `MAX_LOG_BYTES`, an empty line that takes a place, and a macro or a tuple that loses a part
#[test]
fn each_log_line_keeps_a_copy_of_its_text_cut_at_a_character_boundary() {
    let _guest = start_guest();
    let long = "€".repeat(MAX_LOG_BYTES / 2);
    let frame = run(0, &[], |_| {
        let mut on_stack = *b"aaa";
        crate::log::info(core::str::from_utf8(&on_stack).unwrap());
        on_stack[0] = b'z';
        crate::warn!("{} of {}", on_stack.len(), "three");
        crate::log::error("");
        crate::log::error(&long);
        crate::log::info(("loaded ", 12u32, " of ", -7));
    });
    let lines: Vec<(u16, &str)> = (frame.sqes.iter())
        .map(|sqe| (sqe.op, crate::log::read_line(sqe)))
        .collect();
    let cut = MAX_LOG_BYTES / 3 * 3;
    assert_eq!(
        lines,
        [
            (OP_LOG_INFO, "aaa"),
            (OP_LOG_WARNING, "3 of three"),
            (OP_LOG_ERROR, &long[..cut]),
            (OP_LOG_INFO, "loaded 12 of -7"),
        ]
    );
}

// Catches a title on the stack that the Host reads after its bytes are gone, and one past 4096 bytes that ends the frame
#[test]
fn a_title_keeps_a_copy_of_its_text() {
    let _guest = start_guest();
    let frame = run(0, &[], |ui| ui.title(&String::from("on the stack")));
    let [offset, len] = frame.title;
    assert_eq!(read_guest(offset, len), b"on the stack");
    let frame = run(1, &[], |ui| ui.title(&"a".repeat(MAX_ROUTE_BYTES + 1)));
    assert_eq!(frame.title, [0; 2]);
}

// Catches lines past the limits of a frame that take a place a `navigate` keeps or vanish without the warning that counts
// them, counts that carry into the next frame, and log lines that push the text of a frame past the limit of Pass 0
#[test]
fn lines_past_the_limits_of_a_frame_end_in_one_warning_that_counts_them() {
    let _guest = start_guest();
    let frame = run(0, &[], |_| {
        for index in 0..40 {
            crate::info!("line {index}");
        }
        navigate("/next");
    });
    let ops: Vec<u16> = frame.sqes.iter().map(|sqe| sqe.op).collect();
    assert_eq!(ops.len(), 34);
    assert!(ops[..32].iter().all(|&op| op == OP_LOG_INFO));
    assert_eq!(ops[32..], [OP_NAVIGATE_ROUTE, OP_LOG_WARNING]);
    assert_eq!(crate::log::read_line(&frame.sqes[31]), "line 31");
    assert_eq!(
        crate::log::read_line(&frame.sqes[33]),
        "8 more log lines did not fit in this frame"
    );
    let next = run(1, &[], |_| crate::log::info("again"));
    assert_eq!(next.sqes.len(), 1);
    assert_eq!(crate::log::read_line(&next.sqes[0]), "again");
    assert_eq!(
        (next.sqes[0].op, next.sqes[0].path_offset),
        (OP_LOG_INFO, frame.sqes[0].path_offset)
    );

    let crowded = run(2, &[], |_| {
        fill_sqe_list(1);
        crate::log::info("a");
        crate::log::info("b");
        navigate("/next");
    });
    let own = find_own(&crowded.sqes);
    let ops: Vec<u16> = own.iter().map(|sqe| sqe.op).collect();
    assert_eq!(ops, [OP_LOG_INFO, OP_NAVIGATE_ROUTE, OP_LOG_WARNING]);
    assert_eq!(
        crate::log::read_line(&own[2]),
        "1 more log line did not fit in this frame"
    );

    let mut save = Action::new();
    let body = find_borrowed(slots::MAX_FRAME_SEND_BYTES - 2);
    let line = "x".repeat(256);
    let full = run(3, &[], |ui| {
        assert!(save.send_borrowed(ui, "/x", body));
        for _ in 0..33 {
            crate::log::warn(&line);
        }
        navigate(&["/", &"y".repeat(MAX_ROUTE_BYTES - 1)].concat());
    });
    assert_eq!(full.sqes.len(), 1 + 32 + 1 + 1);
    assert_eq!(save.error(), None);
}

// Catches a line cut at the end of the text of a frame without a count, and a log call made while the arguments of
// another one are formatted that writes over that line
#[test]
fn a_line_past_the_text_of_a_frame_or_inside_the_arguments_of_another_counts_as_dropped() {
    struct Cart;

    impl fmt::Display for Cart {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            crate::warn!("inside the {}", "cart");
            f.write_str("cart")
        }
    }

    let _guest = start_guest();
    let long = "x".repeat(1000);
    let frame = run(0, &[], |_| {
        crate::info!("the {}", Cart);
        for _ in 0..9 {
            crate::log::info(&long);
        }
        crate::log::info("short");
    });
    let lines: Vec<&str> = frame.sqes.iter().map(crate::log::read_line).collect();
    let mut expected = vec!["the cart"];
    expected.extend([long.as_str(); 8]);
    expected.extend(["short", "2 more log lines did not fit in this frame"]);
    assert_eq!(lines, expected);
}

// Catches a dropped line that reaches the Console only in a later frame, when the frame that dropped it submitted no
// entry
#[test]
fn a_frame_without_entries_still_ends_in_the_count_of_its_dropped_lines() {
    struct Empty;

    impl fmt::Display for Empty {
        fn fmt(&self, _: &mut fmt::Formatter<'_>) -> fmt::Result {
            crate::log::info("inside");
            Ok(())
        }
    }

    let _guest = start_guest();
    let frame = run(0, &[], |_| crate::info!("{}", Empty));
    let lines: Vec<&str> = frame.sqes.iter().map(crate::log::read_line).collect();
    assert_eq!(lines, ["1 more log line did not fit in this frame"]);
    assert!(run(1, &[], |_| {}).sqes.is_empty());
}

// Catches a panic that loses the count of the lines its frame dropped, a list of a panic that drops the entries before
// it or writes past a full list, and a guest without a list that does not point the Host at its line
#[test]
fn a_panic_adds_the_dropped_count_and_its_line_after_the_entries_of_the_frame() {
    let _guest = start_guest();
    let read_list = || {
        // @SAFETY the lock is held, and `run_frame` stored the FrameContext of the frame that runs
        unsafe {
            let context = (&raw const crate::log::FRAME_CONTEXT).read();
            [(*context).sqe_offset, u32::from((*context).sqe_count)]
        }
    };
    let mut list = [0; 2];
    run(0, &[], |_| {
        crate::log::write_panic();
        list = read_list();
    });
    assert_eq!(list[1], 1);
    assert_ne!(list[0], (&raw const SQE_BUF).addr() as u32);

    let mut query = Query::new();
    run(1, &[], |ui| {
        query.fetch(ui, "/a");
        for index in 0..40 {
            crate::info!("line {index}");
        }
        crate::log::write_panic();
        list = read_list();
    });
    assert_eq!(list, [(&raw const SQE_BUF).addr() as u32, 1 + 32 + 2]);
    // @SAFETY the lock is held, and the list holds 35 entries
    let tail = unsafe { [SQE_BUF[0], SQE_BUF[32], SQE_BUF[33], SQE_BUF[34]] };
    assert_eq!(tail[0].op, OP_QUERY);
    let tail_lines: Vec<&str> = tail[1..].iter().map(crate::log::read_line).collect();
    let panic_line = "the app panicked";
    assert_eq!(
        tail_lines,
        ["line 31", "8 more log lines did not fit in this frame", panic_line]
    );

    let line = tail[3];
    run(2, &[], |_| {
        fill_sqe_list(0);
        // @SAFETY the lock is held, and the frame has not closed its list, which goes back to its fillers after the call
        unsafe {
            (&raw mut SQE_LEN).write(MAX_SQES);
            list = submit_panic_lines(&[tail[2], line]);
            (&raw mut SQE_LEN).write(MAX_SQES - RESERVED_VIEW_SQES);
        }
    });
    assert_eq!(list[1], MAX_SQES);
    // @SAFETY the lock is held, and the list holds `MAX_SQES` entries
    let last = unsafe { [SQE_BUF[MAX_SQES as usize - 2], SQE_BUF[MAX_SQES as usize - 1]] };
    assert_eq!(last, [tail[2], line]);
}

// Catches a smaller `set_buffer_bytes` lost while the data of `fetch_swr` does not fit it
#[test]
fn a_smaller_buffer_size_waits_until_the_data_fits_its_class() {
    let _guest = start_guest();
    let mut query = Query::new();
    query.set_buffer_bytes(40_000);
    let a = run(0, &[], |ui| query.fetch_swr(ui, "/a")).sqes[0];
    run(1, &[answer(&a, &vec![b'x'; 40_000])], |ui| query.fetch_swr(ui, "/a"));
    query.set_buffer_bytes(1024);
    let b = run(2, &[], |ui| query.fetch_swr(ui, "/b")).sqes[0];
    assert_eq!(b.recv_offset, a.recv_offset);
    run(3, &[answer(&b, b"0123456789")], |ui| query.fetch_swr(ui, "/b"));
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
    run(1, &[degraded(&first[0], b"k"), degraded(&first[1], b"p")], |_| {});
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
    assert!(page.iter().all(|query| query.is_loading() && query.error().is_none()));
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
    assert!(page.iter().all(|query| read_text(query.data()) == Some("new")));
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
    let answers = [answer(&first[0], b"kept"), app_error(&first[1], b"refused", 409)];
    run(1, &answers, |ui| kept.fetch_swr(ui, "/k"));
    let too_long = String::from("/") + &"a".repeat(MAX_ROUTE_BYTES);
    run(2, &[], |ui| {
        let data = find_raw(kept.data().unwrap().bytes());
        let refused = find_raw(save.error_body().unwrap().bytes());
        kept.set_buffer_bytes(64 * 1024);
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
    let first = run(0, &[], |ui| assert!(a.send_borrowed(ui, "/a", find_borrowed(15 * MIB)))).sqes[0];
    run(1, &[], |ui| assert!(b.send_borrowed(ui, "/b", find_borrowed(15 * MIB))));
    let waiting = run(2, &[], |ui| assert!(!c.send_borrowed(ui, "/c", find_borrowed(3 * MIB))));
    assert!(waiting.sqes.is_empty());
    assert!(!waiting.asks_redraw);
    assert_eq!(
        slots::count_active_usage(None).send_kib,
        2 * (15 * MIB + 2).div_ceil(1024)
    );
    let sent = run(3, &[answer(&first, b"")], |ui| {
        assert!(c.send_borrowed(ui, "/c", find_borrowed(3 * MIB)))
    });
    assert_eq!(sent.sqes.len(), 1);
    let replaced = run(4, &[], |ui| {
        b.reset();
        assert!(b.send_borrowed(ui, "/b", find_borrowed(15 * MIB)));
    });
    assert_eq!(replaced.sqes.len(), 2);
    let refused = run(4, &[], |ui| assert!(huge.send(ui, "/huge", find_borrowed(16 * MIB))));
    assert_eq!(refused.arena_bytes, 0);
    assert_eq!(huge.error(), Some(NetError::Transport(TransportError::InvalidArg)));
}

// Catches `Action::reset` omitting redraw on a deferred cancel, `send` bypassing a pending cancel, `is_pending` reading
// false while that cancel refuses a send, or idle blocks leaking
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
    assert_eq!((reset.asks_redraw, reset.wake_at_us), (true, 2));
    assert!(save.is_pending() && save.error().is_none());
    let next = run(2, &[], |ui| assert!(other.send(ui, "/other", b"3"))).sqes;
    assert_eq!(next[0], cancel_of(&sent));
    assert_eq!(next[1].recv_offset, sent.recv_offset);
    assert!(!save.is_pending());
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
    let too_long = String::from("/") + &"a".repeat(MAX_ROUTE_BYTES);
    let failed = run(2, &[], |ui| assert!(save.send(ui, too_long.as_str(), b"2")));
    assert!(failed.asks_redraw);
    assert_eq!(save.error(), Some(NetError::Transport(TransportError::InvalidArg)));
    assert!(save.error_body().is_none() && !save.is_degraded());
    let second = run(3, &[], |ui| assert!(other.send(ui, "/other", b"3"))).sqes[0];
    assert_eq!(second.recv_offset, first.recv_offset);
    let json = Cqe {
        flags: CQE_DEGRADED,
        content_type: CONTENT_JSON,
        code: 201,
        ..answer(&second, b"{}")
    };
    run(4, &[json], |_| {});
    assert!(other.is_degraded());
    let taken = other.take_completed().unwrap().unwrap();
    let fields = (taken.bytes(), taken.content_type(), taken.code(), taken.text());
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
    let too_long = String::from("/") + &"a".repeat(MAX_ROUTE_BYTES);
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
    assert_eq!(early.error(), Some(NetError::Transport(TransportError::OutOfMemory)));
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
    let request = req("/save").content_type(CONTENT_JSON).no_0rtt().quic_only();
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
    assert_eq!(read_guest(sent.send_offset, sent.send_len), b"{\"a\":1}");
    assert!(save.is_pending());
    run(1, &[answer(&sent, b"saved")], |_| {});
    assert_eq!(
        save.take_completed().map(|result| read_text(result.ok())),
        Some(Some("saved"))
    );
    assert!(save.take_completed().is_none());
    let mut unread = Action::new();
    unread.set_buffer_bytes(0);
    let more = run(2, &[], |ui| {
        assert!(save.send_borrowed(ui, request, find_borrowed(3)));
        assert!(unread.send(ui, request, b""));
    });
    assert_eq!((more.sqes[0].send_offset, more.sqes[0].send_len), (BORROWED_AT, 3));
    let empty = more.sqes[1];
    let fields = [empty.send_offset, empty.send_len, empty.recv_offset, empty.recv_len];
    assert_eq!(fields, [0; 4]);
    assert_eq!(empty.content_type, 0);
}

// Catches a path in parts that loses one, params written after a fragment, a second `?`, bytes left unencoded, meta
// pairs out of the packed layout, and a request past 32 params or with a value past 65 535 bytes that reaches Pass 0
#[test]
fn a_request_writes_its_params_ahead_of_the_fragment_and_its_meta_after_the_path() {
    let _guest = start_guest();
    let mut query = Query::new();
    let request = req("/find?x=1#top")
        .param("q", "a b&c")
        .meta("lang", "el")
        .timeout_ms(500);
    let sqe = run(0, &[], |ui| query.fetch(ui, request)).sqes[0];
    assert_eq!(read_guest(sqe.path_offset, sqe.path_len), b"/find?x=1&q=a%20b%26c#top");
    assert_eq!(read_guest(sqe.meta_offset, sqe.meta_len), b"\x04\x00\x02\x00langel");
    assert_eq!(sqe.timeout_ms, 500);
    let mut in_parts = Query::new();
    let sqe = run(0, &[], |ui| in_parts.fetch(ui, ("/react/", 70_000u32, '/', -7))).sqes[0];
    assert_eq!(read_guest(sqe.path_offset, sqe.path_len), b"/react/70000/-7");
    let encoded = std::format!("/users/{}", encode_percent("ü /"));
    assert_eq!(encoded, "/users/%C3%BC%20%2F");
    let mut too_long = Query::new();
    let path = String::from("/") + &"a".repeat(MAX_ROUTE_BYTES);
    let frame = run(1, &[], |ui| {
        query.fetch(ui, req("/find").no_0rtt());
        too_long.fetch(ui, path.as_str());
    });
    assert_eq!(frame.sqes.iter().filter(|sqe| sqe.op == OP_QUERY).count(), 1);
    assert_eq!(frame.sqes[1].flags, SQE_NO_0RTT);
    assert_eq!(too_long.error(), Some(NetError::Transport(TransportError::InvalidArg)));
    let value = vec![b'v'; 70_000];
    let [mut params, mut more_params, mut long_meta] = [(); 3].map(|()| Query::new());
    let frame = run(2, &[], |ui| {
        params.fetch(ui, (0..32).fold(req("/p"), |request, _| request.param("k", "v")));
        more_params.fetch(ui, (0..33).fold(req("/p"), |request, _| request.param("k", "v")));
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
    assert_eq!((next[1].op, next[1].recv_offset), (OP_QUERY, sent.recv_offset));
    let mut third = Query::new();
    let freed = run(3, &[], |ui| {
        drop(core::mem::take(&mut second));
        third.fetch(ui, "/c");
    });
    assert_eq!(freed.sqes[0], cancel_of(&next[1]));
    assert_ne!(freed.sqes[1].recv_offset, next[1].recv_offset);
    let mut fourth = Query::new();
    let reused = run(4, &[], |ui| fourth.fetch(ui, "/d")).sqes[0];
    assert_eq!(reused.recv_offset, next[1].recv_offset);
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
    let last = run(SEND_AT_US + MAX_HOLD_US - 1, &[], |ui| query.fetch(ui, "/items"));
    assert!(last.asks_hold);
    let late = run(SEND_AT_US + MAX_HOLD_US, &[], |ui| query.fetch(ui, "/items"));
    assert!(!late.asks_hold);
    let mut other = Query::new();
    let first = run(0, &[], |ui| other.fetch(ui, "/a"));
    let answered = run(1, &[answer(&first.sqes[0], b"[1]")], |ui| other.fetch(ui, "/a"));
    assert!(!answered.asks_hold);
}

// Catches `fetch_swr` that skips the hold of a load without data or holds over kept data, and an idle frame that holds
#[test]
fn fetch_swr_holds_only_a_load_without_data_and_a_frame_without_a_query_does_not_hold() {
    let _guest = start_guest();
    let mut query = Query::new();
    let first = run(SEND_AT_US, &[], |ui| query.fetch_swr(ui, "/items"));
    assert_eq!(first.sqes.len(), 1);
    assert!(first.asks_hold);
    let answered = run(SEND_AT_US + 1, &[answer(&first.sqes[0], b"[1]")], |ui| {
        query.fetch_swr(ui, "/items")
    });
    assert!(!answered.asks_hold);
    let changed = run(SEND_AT_US + 2, &[], |ui| query.fetch_swr(ui, "/items?page=2"));
    assert_eq!(changed.sqes.len(), 1);
    assert!(!changed.asks_hold);
    let plain = run(SEND_AT_US + 3, &[], |_| {});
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

// Catches `fetch` that sends again or opens a new hold window when joining an identical request already sent by `fetch_swr`
#[test]
fn a_fetch_of_a_request_that_a_fetch_swr_already_sent_holds_within_the_window_of_that_send() {
    let _guest = start_guest();
    let mut search = Query::new();
    run(SEND_AT_US, &[], |ui| search.fetch_swr(ui, "/search"));
    let same = run(SEND_AT_US + 1, &[], |ui| search.fetch(ui, "/search"));
    assert!(same.sqes.is_empty());
    assert!(same.asks_hold);
    let late = run(SEND_AT_US + MAX_HOLD_US, &[], |ui| search.fetch(ui, "/search"));
    assert!(!late.asks_hold);
}

// Catches a stale retry resetting its hold window on every waiting frame, or a changed `fetch` after `fetch_swr` that
// skips its hold while waiting for SQE room
#[test]
fn a_request_that_waits_holds_from_its_first_wait_and_a_changed_fetch_after_fetch_swr_holds() {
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
    let late = run(SEND_AT_US + MAX_HOLD_US, &oversized, |ui| slow.fetch(ui, "/slow"));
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

// Catches an open sent again for the request it holds, a change that leaves the old stream open or opens over a second
// block, a close and an open sent together with one place left, request flags or body type leaking onto the open, and an
// ended stream that opens again before `reconnect`
#[test]
fn an_open_of_the_same_request_writes_one_open_and_a_change_closes_and_opens() {
    let _guest = start_guest();
    let mut stream = Stream::new();
    let a = run(0, &[], |ui| stream.open(ui, "/a")).sqes;
    assert_eq!(a.len(), 1);
    let fields = (a[0].op, a[0].flags, a[0].recv_len, a[0].timeout_ms);
    assert_eq!(fields, (OP_STREAM_OPEN, 0, STREAM_BYTES, 0));
    assert!(run(1, &[], |ui| stream.open(ui, "/a")).sqes.is_empty());
    let b = run(2, &[], |ui| stream.open(ui, "/b")).sqes;
    assert_eq!(b[0], cancel_of(&a[0]));
    assert_eq!((b[1].op, b[1].recv_offset), (OP_STREAM_OPEN, a[0].recv_offset));
    let opened = run(3, &[stream_bytes(&b[1], 7, b"")], |ui| stream.open(ui, "/b"));
    assert!(opened.sqes.is_empty());
    let request = req("/c")
        .quic_only()
        .no_0rtt()
        .content_type(CONTENT_JSON)
        .timeout_ms(500);
    let c = run(4, &[], |ui| stream.open(ui, request)).sqes;
    assert_eq!(c[0], close_of(7));
    let fields = (c[1].flags, c[1].content_type, c[1].timeout_ms, c[1].recv_offset);
    assert_eq!(fields, (SQE_QUIC_ONLY, 0, 500, a[0].recv_offset));
    let waiting = run(5, &[stream_bytes(&c[1], 8, b"")], |ui| {
        fill_sqe_list(1);
        stream.open(ui, "/d");
    });
    assert_eq!(find_own(&waiting.sqes), [close_of(8)]);
    assert!(waiting.asks_redraw);
    let d = run(6, &[], |ui| stream.open(ui, "/d")).sqes;
    assert_eq!((d.len(), d[0].op), (1, OP_STREAM_OPEN));
    run(7, &[stream_end(&d[0])], |ui| stream.open(ui, "/d"));
    assert!(run(8, &[], |ui| stream.open(ui, "/d")).sqes.is_empty());
    stream.reconnect();
    let again = run(9, &[], |ui| stream.open(ui, "/d")).sqes;
    assert_eq!(again.len(), 1);
    assert_eq!(again[0].op, OP_STREAM_OPEN);
}

// Catches a read written while a chunk waits for the app, a second read while one is out, a chunk given twice, and a read
// whose fields Pass 0 refuses or whose range passes the chunk cap
#[test]
fn next_chunk_writes_one_read_at_a_time_and_pauses_while_a_chunk_waits() {
    let _guest = start_guest();
    let mut stream = Stream::new();
    let open = run(0, &[], |ui| stream.open(ui, "/s")).sqes[0];
    let read = run(1, &[stream_bytes(&open, 5, b"ab")], |ui| {
        stream.open(ui, "/s");
        assert_eq!(read_text(stream.next_chunk(ui)), Some("ab"));
        assert!(stream.next_chunk(ui).is_none());
    })
    .sqes;
    assert_eq!(read.len(), 1);
    let fields = (read[0].op, read[0].handle, read[0].recv_offset, read[0].recv_len);
    assert_eq!(fields, (OP_STREAM_READ, 5, open.recv_offset, STREAM_BYTES));
    let idle = run(2, &[], |ui| assert!(stream.next_chunk(ui).is_none()));
    assert!(idle.sqes.is_empty());
    let paused = run(3, &[stream_bytes(&read[0], 5, b"cd")], |ui| stream.open(ui, "/s"));
    assert!(paused.sqes.is_empty());
    let next = run(4, &[], |ui| {
        assert_eq!(read_text(stream.next_chunk(ui)), Some("cd"));
    })
    .sqes;
    assert_eq!(next.len(), 1);
    run(5, &[stream_end(&next[0])], |ui| {
        assert!(stream.next_chunk(ui).is_none())
    });
    assert!(stream.error().is_none());
    let mut wide = Stream::new();
    wide.set_buffer_bytes(MIB);
    let open = run(6, &[], |ui| wide.open(ui, "/wide")).sqes[0];
    assert_eq!(open.recv_len, MAX_STREAM_CHUNK_BYTES);
    let read = run(7, &[stream_bytes(&open, 6, b"w")], |ui| {
        assert_eq!(read_text(wide.next_chunk(ui)), Some("w"));
    })
    .sqes[0];
    assert_eq!(read.recv_len, MAX_STREAM_CHUNK_BYTES);
}

// Catches a message lost at a chunk border, a message read past its length, a read written over bytes the block holds, a
// leftover that stays in place after its read lands, and a text check that trusts the UTF-8 mark of the chunk
#[test]
fn next_message_joins_messages_split_over_chunks_and_packed_in_one_chunk() {
    let _guest = start_guest();
    let mut stream = Stream::new();
    let open = run(0, &[], |ui| stream.open(ui, "/m")).sqes[0];
    let long = vec![b'x'; 200];
    let packed = [&frame_msgs(&[b"abc", &long])[..], &frame_msgs(&[b"fghi"])[..6]].concat();
    let mut msgs = Vec::new();
    let read = run(1, &[stream_bytes(&open, 3, &packed)], |ui| {
        msgs = read_msgs(&mut stream, ui);
    })
    .sqes[0];
    let long_text = String::from_utf8(long).unwrap();
    assert_eq!(msgs, [Ok(Some(String::from("abc"))), Ok(Some(long_text))]);
    let held = packed.len() as u32;
    let range = (read.recv_offset, read.recv_len);
    assert_eq!(range, (open.recv_offset + held, STREAM_BYTES - held));
    let rest = [&b"hi"[..], &frame_msgs(&[&[0xFF]])].concat();
    let next = run(2, &[stream_bytes(&read, 3, &rest)], |ui| {
        msgs = read_msgs(&mut stream, ui);
    })
    .sqes[0];
    assert_eq!(msgs, [Ok(Some(String::from("fghi"))), Ok(None)]);
    assert_eq!(next.recv_offset, open.recv_offset + 13);
}

// Catches a full block whose leftover stays in place, a move in the frame whose messages still point into the block, a
// full block that does not ask the frame of its move, and a moved leftover that keeps the UTF-8 mark of its chunk
#[test]
fn a_full_block_moves_the_rest_of_its_message_to_the_start_in_the_next_frame() {
    let _guest = start_guest();
    let [mut stream, mut chunked] = [(); 2].map(|()| Stream::new());
    stream.set_buffer_bytes(1024);
    chunked.set_buffer_bytes(1024);
    let opens = run(0, &[], |ui| {
        stream.open(ui, "/m");
        chunked.open(ui, "/c");
    })
    .sqes;
    assert_eq!(opens[0].recv_len, 1024);
    let first = vec![b'a'; 880];
    let second = vec![b'b'; 257];
    let mut bytes = frame_msgs(&[&first, &second]);
    bytes.truncate(1024);
    let heads = [stream_bytes(&opens[0], 2, &bytes), stream_bytes(&opens[1], 3, &bytes)];
    assert_ne!(heads[1].flags & CQE_UTF8, 0);
    let full = run(1, &heads, |ui| {
        let taken = find_raw(stream.next_message(ui).unwrap().unwrap().bytes());
        assert!(stream.next_message(ui).is_none());
        assert_eq!(read_raw(taken), first.as_slice());
        assert!(chunked.next_message(ui).is_some_and(|message| message.is_ok()));
        assert!(chunked.next_message(ui).is_none());
    });
    assert!(full.sqes.is_empty());
    assert!(full.asks_redraw);
    let moved = run(2, &[], |ui| {
        assert!(stream.next_message(ui).is_none());
        let rest = chunked.next_chunk(ui).unwrap();
        assert_eq!(rest.bytes(), &bytes[884..]);
        assert!(rest.text().is_none());
    })
    .sqes;
    assert_eq!(
        (moved[0].recv_offset, moved[0].recv_len),
        (opens[0].recv_offset + 140, 884)
    );
    run(3, &[stream_bytes(&moved[0], 2, &second[136..])], |ui| {
        let message = stream.next_message(ui).unwrap().unwrap();
        assert_eq!(message.bytes(), second.as_slice());
    });
}

// Catches a length past the block that waits for bytes it cannot hold or wraps past `u32::MAX` into a short message, an
// oversized stream left open, and the longest length the block holds refused
#[test]
fn a_message_longer_than_the_block_ends_the_stream_with_oversized_and_a_cancel() {
    let _guest = start_guest();
    let [mut fits, mut wraps] = [(); 2].map(|()| Stream::new());
    let opens = run(0, &[], |ui| {
        fits.open(ui, "/f");
        wraps.open(ui, "/w");
    })
    .sqes;
    let longest = (STREAM_BYTES - 4).to_le_bytes();
    let wrapping = [&(u32::MAX - 2).to_le_bytes()[..], b"x"].concat();
    let heads = [
        stream_bytes(&opens[0], 1, &longest),
        stream_bytes(&opens[1], 2, &wrapping),
    ];
    let frame = run(1, &heads, |ui| {
        assert!(fits.next_message(ui).is_none());
        let oversized = Some(Some(NetError::Transport(TransportError::Oversized)));
        assert_eq!(wraps.next_message(ui).map(|message| message.err()), oversized);
        assert!(wraps.next_message(ui).is_none());
    });
    let ops: Vec<(u16, u32)> = frame.sqes.iter().map(|sqe| (sqe.op, sqe.handle)).collect();
    assert_eq!(ops, [(OP_STREAM_READ, 1), (OP_CANCEL, 2)]);
}

// Catches an error that `next_message` gives again, a stream that ends inside a message read as a clean end by
// `next_message` or by `error`, and a failed open that `next_message` and `error` do not report
#[test]
fn an_error_comes_out_of_next_message_once() {
    let _guest = start_guest();
    let [mut reset, mut cut, mut missing] = [(); 3].map(|()| Stream::new());
    let opens = run(0, &[], |ui| {
        reset.open(ui, "/r");
        cut.open(ui, "/c");
        missing.open(ui, "/m");
    })
    .sqes;
    let heads = [
        stream_bytes(&opens[0], 1, b""),
        stream_bytes(&opens[1], 2, &frame_msgs(&[b"abcde"])[..6]),
        complete(&opens[2], CQE_OUTCOME_TRANSPORT_ERROR, TRANSPORT_ERR_NOT_FOUND),
    ];
    let reads = run(1, &heads, |ui| {
        assert!(reset.next_message(ui).is_none());
        assert!(cut.next_message(ui).is_none());
    })
    .sqes;
    let ends = [
        complete(&reads[0], CQE_OUTCOME_TRANSPORT_ERROR, TRANSPORT_ERR_RESET_OR_TRUNCATED),
        stream_end(&reads[1]),
    ];
    let read_errors =
        |stream: &mut Stream, ui: &mut Ui| [(); 2].map(|()| stream.next_message(ui).map(|message| message.err()));
    run(2, &ends, |ui| {
        let truncated = Some(Some(NetError::Transport(TransportError::ResetOrTruncated)));
        let not_found = Some(Some(NetError::Transport(TransportError::NotFound)));
        assert_eq!(read_errors(&mut reset, ui), [truncated, None]);
        assert_eq!(read_errors(&mut cut, ui), [truncated, None]);
        assert_eq!(read_errors(&mut missing, ui), [not_found, None]);
    });
    assert_eq!(missing.error(), Some(NetError::Transport(TransportError::NotFound)));
    assert_eq!(cut.error(), Some(NetError::Transport(TransportError::ResetOrTruncated)));
}

// Catches a waiting cancel that the head of its stream clears, which leaves the stream open on the Host, a close sent by the
// `user_data` of an open that already answered, and send bytes or ops in flight still counted after the close
#[test]
fn a_cancel_that_waits_for_room_closes_the_stream_its_open_started() {
    let _guest = start_guest();
    let mut closed = Stream::new();
    let mut dropped = Stream::new();
    let opens = run(0, &[], |ui| {
        closed.open(ui, "/c");
        dropped.open(ui, "/d");
    })
    .sqes;
    let full = run(1, &[], |_| {
        fill_sqe_list(0);
        closed.close();
        drop(core::mem::take(&mut dropped));
    });
    assert!(find_own(&full.sqes).is_empty());
    assert!(full.asks_redraw);
    let heads = [stream_bytes(&opens[0], 3, b"x"), stream_bytes(&opens[1], 4, b"")];
    let next = run(2, &heads, |ui| assert!(closed.next_chunk(ui).is_none()));
    assert_eq!(next.sqes, [close_of(3), close_of(4)]);
    let usage = slots::count_active_usage(None);
    assert_eq!((usage.send_kib, usage.ops, usage.streams), (0, 0, 0));
}

// Catches the send bytes of an open freed at its head or at a read, and an op kept in flight after its head or read landed
#[test]
fn the_send_bytes_of_an_open_stay_held_until_its_stream_ends() {
    let _guest = start_guest();
    let mut stream = Stream::new();
    let counts = || {
        let usage = slots::count_active_usage(None);
        (usage.send_kib, usage.ops)
    };
    let open = run(0, &[], |ui| stream.open(ui, "/abc")).sqes[0];
    assert_eq!(counts(), (1, 1));
    let read = run(1, &[stream_bytes(&open, 1, b"")], |ui| {
        assert!(stream.next_chunk(ui).is_none())
    })
    .sqes[0];
    assert_eq!(counts(), (1, 1));
    run(2, &[stream_bytes(&read, 1, b"a")], |_| {});
    assert_eq!(counts(), (1, 0));
    let last = run(3, &[], |ui| assert!(stream.next_chunk(ui).is_some())).sqes[0];
    run(4, &[stream_end(&last)], |_| {});
    assert_eq!(counts(), (0, 0));
}

// Catches a read that waits for the next frame and asks only a redraw, which a hidden View does not run, so its stream
// stops reading until the server resets it
#[test]
fn a_read_that_waits_for_the_next_frame_asks_a_wake_for_a_hidden_view() {
    let _guest = start_guest();
    let [mut full, mut crowded] = [(); 2].map(|()| Stream::new());
    full.set_buffer_bytes(1024);
    let opens = run(0, &[], |ui| {
        full.open(ui, "/f");
        crowded.open(ui, "/c");
    })
    .sqes;
    let mut bytes = frame_msgs(&[&[b'a'; 1000], &[b'b'; 100]]);
    bytes.truncate(1024);
    let heads = [stream_bytes(&opens[0], 1, &bytes), stream_bytes(&opens[1], 2, b"x")];
    let moving = run(10, &heads, |ui| {
        assert!(full.next_message(ui).is_some_and(|message| message.is_ok()));
        assert!(full.next_message(ui).is_none());
    });
    assert_eq!((moving.asks_redraw, moving.wake_at_us), (true, 11));
    let waiting = run(20, &[], |ui| {
        fill_sqe_list(0);
        assert_eq!(read_text(crowded.next_chunk(ui)), Some("x"));
    });
    assert!(find_own(&waiting.sqes).is_empty());
    assert_eq!((waiting.asks_redraw, waiting.wake_at_us), (true, 21));
}

// Catches an app that takes one message a frame and stalls with messages left in the block or with its last message taken
// and the next read unwritten, a drain in a loop that asks for frames it does not need, and a request for frames that
// goes on after the app stops calling `next_message`
#[test]
fn next_message_taken_once_a_frame_asks_frames_until_it_gives_none() {
    let _guest = start_guest();
    let mut stream = Stream::new();
    let take_one = |stream: &mut Stream, now: u64, cqes: &[Cqe]| {
        let mut text = None;
        let frame = run(now, cqes, |ui| {
            let message = stream.next_message(ui);
            text = message.map(|message| String::from(message.unwrap().text().unwrap()));
        });
        (text, frame)
    };
    let open = run(0, &[], |ui| stream.open(ui, "/m")).sqes[0];
    let packed = stream_bytes(&open, 3, &frame_msgs(&[b"a", b"b"]));
    let (a, first) = take_one(&mut stream, 1, &[packed]);
    assert_eq!(a.as_deref(), Some("a"));
    assert_eq!((first.asks_redraw, first.wake_at_us), (true, 2));
    assert!(first.sqes.is_empty());
    let (b, second) = take_one(&mut stream, 2, &[]);
    assert_eq!(b.as_deref(), Some("b"));
    assert!(second.asks_redraw);
    let (none, third) = take_one(&mut stream, 3, &[]);
    assert!(none.is_none());
    assert!(!third.asks_redraw);
    assert_eq!(third.sqes[0].op, OP_STREAM_READ);
    let pair = stream_bytes(&third.sqes[0], 3, &frame_msgs(&[b"c", b"d"]));
    let drained = run(4, &[pair], |ui| {
        assert_eq!(read_msgs(&mut stream, ui).len(), 2);
    });
    assert_eq!((drained.asks_redraw, drained.wake_at_us), (false, 0));
    let single = stream_bytes(&drained.sqes[0], 3, &frame_msgs(&[b"e"]));
    let (e, last) = take_one(&mut stream, 5, &[single]);
    assert_eq!(e.as_deref(), Some("e"));
    assert!(last.asks_redraw);
    assert!(!run(6, &[], |_| {}).asks_redraw);
    let (none, next) = take_one(&mut stream, 7, &[]);
    assert!(none.is_none());
    assert_eq!(next.sqes[0].op, OP_STREAM_READ);
}

// Catches a `next_chunk` after `next_message` that gives the bytes already taken or leaves the read position that wraps
// the move of the next chunk into a copy past the block, and a UTF-8 mark trusted for bytes that do not start at its
// chunk
#[test]
fn next_chunk_after_next_message_gives_only_the_bytes_left() {
    let _guest = start_guest();
    let mut stream = Stream::new();
    let open = run(0, &[], |ui| stream.open(ui, "/m")).sqes[0];
    let split = [&frame_msgs(&[&[b'a', 0xC3]])[..], &[0xA9, 0, 0, 0]].concat();
    let read = run(1, &[stream_bytes(&open, 4, &split)], |ui| {
        assert!(stream.next_message(ui).is_some_and(|message| message.is_ok()));
        assert!(stream.next_message(ui).is_none());
    })
    .sqes[0];
    let joined = run(2, &[stream_bytes(&read, 4, b"zz")], |ui| {
        let chunk = stream.next_chunk(ui).unwrap();
        assert_eq!(chunk.bytes(), [0xA9, 0, 0, 0, b'z', b'z']);
        assert!(chunk.text().is_none());
    })
    .sqes[0];
    let taken = [&frame_msgs(&[&[b'q', 0xC3]])[..], &[0xA9, b'r']].concat();
    let rest = run(3, &[stream_bytes(&joined, 4, &taken)], |ui| {
        assert!(stream.next_message(ui).is_some_and(|message| message.is_ok()));
        let chunk = stream.next_chunk(ui).unwrap();
        assert_eq!(chunk.bytes(), [0xA9, b'r']);
        assert!(chunk.text().is_none());
    })
    .sqes[0];
    run(4, &[stream_bytes(&rest, 4, b"ok")], |ui| {
        assert_eq!(read_text(stream.next_chunk(ui)), Some("ok"));
    });
}

// Catches a `set_buffer_bytes` that a reconnect or a change of an open stream leaves on the old block, and a move that
// fails for memory and leaves the old stream open on the Host
#[test]
fn a_new_buffer_size_moves_the_block_of_an_open_stream_at_reconnect_or_a_change() {
    let _guest = start_guest();
    let mut stream = Stream::new();
    let open = run(0, &[], |ui| stream.open(ui, "/s")).sqes[0];
    run(1, &[stream_bytes(&open, 4, b"")], |ui| stream.open(ui, "/s"));
    stream.set_buffer_bytes(1024);
    stream.reconnect();
    let small = run(2, &[], |ui| stream.open(ui, "/s")).sqes;
    assert_eq!(small[0], close_of(4));
    assert_eq!((small[1].op, small[1].recv_len), (OP_STREAM_OPEN, 1024));
    assert_ne!(small[1].recv_offset, open.recv_offset);
    run(3, &[stream_bytes(&small[1], 5, b"")], |ui| stream.open(ui, "/s"));
    stream.set_buffer_bytes(128 * 1024);
    let large = run(4, &[], |ui| stream.open(ui, "/t")).sqes;
    assert_eq!(large[0], close_of(5));
    assert_eq!((large[1].op, large[1].recv_len), (OP_STREAM_OPEN, 128 * 1024));
    run(5, &[stream_bytes(&large[1], 6, b"")], |ui| stream.open(ui, "/t"));
    stream.set_buffer_bytes(MAX_SQE_RECV_BYTES);
    stream.reconnect();
    let failed = run(6, &[], |ui| stream.open(ui, "/t")).sqes;
    assert_eq!(failed, [close_of(6)]);
    assert_eq!(stream.error(), Some(NetError::Transport(TransportError::OutOfMemory)));
}

// Catches a Stream that finds every slot taken and stays stuck after `close`, the error of the missing slot given twice by
// `next_message`, and a degraded mark that a Stream without a slot reports or that a read of the stream drops
#[test]
fn a_stream_without_a_slot_gives_out_of_memory_until_close() {
    let _guest = start_guest();
    let too_long = String::from("/") + &"a".repeat(MAX_ROUTE_BYTES);
    let mut taken: Vec<Stream> = (0..slots::SLOT_COUNT).map(|_| Stream::new()).collect();
    let mut late = Stream::new();
    let out_of_memory = NetError::Transport(TransportError::OutOfMemory);
    let full = run(0, &[], |ui| {
        for stream in &mut taken {
            stream.open(ui, too_long.as_str());
        }
        late.open(ui, "/late");
        let errors = [(); 2].map(|()| late.next_message(ui).map(|message| message.err()));
        assert_eq!(errors, [Some(Some(out_of_memory)), None]);
    });
    assert!(full.sqes.is_empty());
    assert_eq!(late.error(), Some(out_of_memory));
    assert!(late.is_ended());
    assert!(!late.is_connecting() && !late.is_degraded());
    drop(taken.pop());
    late.close();
    let opened = run(1, &[], |ui| late.open(ui, "/late")).sqes;
    assert_eq!(opened.len(), 1);
    assert!(late.error().is_none());
    let head = Cqe {
        flags: CQE_MORE | CQE_DEGRADED,
        ..stream_bytes(&opened[0], 9, b"")
    };
    let read = run(2, &[head], |ui| assert!(late.next_chunk(ui).is_none())).sqes[0];
    assert!(late.is_degraded());
    run(3, &[stream_bytes(&read, 9, b"x")], |_| {});
    assert!(late.is_degraded());
}

// Catches a stream that reads as connecting past its head or as ended while it runs, a clean end that reads as a failure,
// the error body of an open lost or given as a chunk or a message, and an error body that a reconnect keeps in place of
// the chunks of the next stream
#[test]
fn a_stream_connects_runs_and_ends_and_keeps_the_error_body_of_its_open() {
    let _guest = start_guest();
    let [mut clean, mut refused] = [(); 2].map(|()| Stream::new());
    let states = |stream: &Stream| (stream.is_connecting(), stream.is_ended(), stream.error());
    assert_eq!(states(&clean), (false, false, None));
    let opens = run(0, &[], |ui| {
        clean.open(ui, "/c");
        refused.open(ui, "/r");
    })
    .sqes;
    assert_eq!(states(&clean), (true, false, None));
    let body = frame_msgs(&[b"denied"]);
    let heads = [stream_bytes(&opens[0], 1, b""), app_error(&opens[1], &body, 403)];
    let reads = run(1, &heads, |ui| {
        assert!(clean.next_chunk(ui).is_none());
        assert!(refused.next_chunk(ui).is_none());
        let errors = [(); 2].map(|()| refused.next_message(ui).map(|message| message.err()));
        assert_eq!(errors, [Some(Some(NetError::App(403))), None]);
    })
    .sqes;
    assert_eq!(reads.len(), 1);
    assert_eq!(states(&clean), (false, false, None));
    assert_eq!(states(&refused), (false, true, Some(NetError::App(403))));
    let error_body = refused.error_body().unwrap();
    assert_eq!(error_body.bytes(), body.as_slice());
    assert_eq!(error_body.code(), 403);
    run(2, &[stream_end(&reads[0])], |_| {});
    assert_eq!(states(&clean), (false, true, None));
    assert!(clean.error_body().is_none());
    refused.reconnect();
    let reopened = run(3, &[], |ui| refused.open(ui, "/r")).sqes;
    assert_eq!((reopened.len(), reopened[0].op), (1, OP_STREAM_OPEN));
    run(4, &[stream_bytes(&reopened[0], 2, b"ok")], |ui| {
        assert_eq!(read_text(refused.next_chunk(ui)), Some("ok"));
    });
    assert!(refused.error_body().is_none());
    assert_eq!(states(&refused), (false, false, None));
}

// Catches an empty head given as an empty chunk or left without its first read, and a head that ends the stream with its
// bytes that loses them, cuts its message or writes a read after the end
#[test]
fn the_head_of_an_open_gives_its_bytes_once_and_may_end_the_stream() {
    let _guest = start_guest();
    let [mut empty, mut whole, mut msgs] = [(); 3].map(|()| Stream::new());
    let opens = run(0, &[], |ui| {
        empty.open(ui, "/e");
        whole.open(ui, "/w");
        msgs.open(ui, "/m");
    })
    .sqes;
    let ended = |sqe: &Sqe, body: &[u8]| Cqe {
        flags: CQE_UTF8,
        ..stream_bytes(sqe, 0, body)
    };
    let heads = [
        stream_bytes(&opens[0], 1, b""),
        ended(&opens[1], b"all"),
        ended(&opens[2], &frame_msgs(&[b"m"])),
    ];
    let frame = run(1, &heads, |ui| {
        assert!(empty.next_chunk(ui).is_none());
        assert_eq!(read_text(whole.next_chunk(ui)), Some("all"));
        assert!(whole.next_chunk(ui).is_none());
        assert_eq!(read_msgs(&mut msgs, ui), [Ok(Some(String::from("m")))]);
    });
    let ops: Vec<(u16, u32, u32)> = (frame.sqes.iter())
        .map(|sqe| (sqe.op, sqe.handle, sqe.recv_offset))
        .collect();
    assert_eq!(ops, [(OP_STREAM_READ, 1, opens[0].recv_offset)]);
    assert!(!empty.is_ended());
    for stream in [&whole, &msgs] {
        assert!(stream.is_ended() && stream.error().is_none());
    }
}

// Catches a read refused with `TooManyOps` or cancelled by its `user_data` that ends the stream it leaves open, or that
// leaves the stream without its next read
#[test]
fn a_read_that_ends_with_more_keeps_its_stream_open() {
    let _guest = start_guest();
    let [mut refused, mut cancelled] = [(); 2].map(|()| Stream::new());
    let opens = run(0, &[], |ui| {
        refused.open(ui, "/r");
        cancelled.open(ui, "/c");
    })
    .sqes;
    let heads = [stream_bytes(&opens[0], 1, b""), stream_bytes(&opens[1], 2, b"")];
    let read_both = |ui: &mut Ui, refused: &mut Stream, cancelled: &mut Stream| {
        assert!(refused.next_chunk(ui).is_none());
        assert!(cancelled.next_chunk(ui).is_none());
    };
    let reads = run(1, &heads, |ui| read_both(ui, &mut refused, &mut cancelled)).sqes;
    let kept = |sqe: &Sqe, handle: u32, outcome: u8, code: u32| Cqe {
        flags: CQE_MORE,
        handle,
        ..complete(sqe, outcome, code)
    };
    let ends = [
        kept(&reads[0], 1, CQE_OUTCOME_TRANSPORT_ERROR, TRANSPORT_ERR_TOO_MANY_OPS),
        kept(&reads[1], 2, CQE_OUTCOME_CANCELLED, 0),
    ];
    let again = run(2, &ends, |ui| read_both(ui, &mut refused, &mut cancelled)).sqes;
    let ops: Vec<(u16, u32, u32)> = (again.iter())
        .map(|sqe| (sqe.op, sqe.handle, sqe.recv_offset))
        .collect();
    let expected = [
        (OP_STREAM_READ, 1, opens[0].recv_offset),
        (OP_STREAM_READ, 2, opens[1].recv_offset),
    ];
    assert_eq!(ops, expected);
    for stream in [&refused, &cancelled] {
        assert!(!stream.is_ended() && stream.error().is_none());
    }
    assert_eq!(slots::count_active_usage(None).ops, 2);
}

// Catches a stream that keeps its draining mark counted when a message is followed in the same frame by an error, a close,
// a changed request, a drop, or `next_chunk`, scheduling a spurious redraw and wake
#[test]
fn a_draining_mark_dropped_in_its_frame_asks_no_frame() {
    let _guest = start_guest();
    let mut streams: Vec<Stream> = (0..5).map(|_| Stream::new()).collect();
    let opens = run(0, &[], |ui| {
        for (at, stream) in streams.iter_mut().enumerate() {
            stream.open(ui, ["/0", "/1", "/2", "/3", "/4"][at]);
        }
    })
    .sqes;
    let two = frame_msgs(&[b"a", b"b"]);
    let cut = [&frame_msgs(&[b"a"])[..], &frame_msgs(&[b"bc"])[..5]].concat();
    let mut heads = vec![Cqe {
        flags: CQE_UTF8,
        ..stream_bytes(&opens[0], 0, &cut)
    }];
    heads.extend((1..5).map(|at| stream_bytes(&opens[at], at as u32, &two)));
    run(1, &heads, |_| {});
    let take_then = |now: u64, stream: &mut Stream, then: &mut dyn FnMut(&mut Ui, &mut Stream)| {
        let frame = run(now, &[], |ui| {
            assert!(stream.next_message(ui).is_some_and(|message| message.is_ok()));
            then(ui, stream);
        });
        (frame.asks_redraw, frame.wake_at_us)
    };
    let mut errs = |ui: &mut Ui, stream: &mut Stream| {
        assert!(stream.next_message(ui).is_some_and(|message| message.is_err()));
    };
    assert_eq!(take_then(2, &mut streams[0], &mut errs), (false, 0));
    let mut closes = |_: &mut Ui, stream: &mut Stream| stream.close();
    assert_eq!(take_then(3, &mut streams[1], &mut closes), (false, 0));
    let mut changes = |ui: &mut Ui, stream: &mut Stream| stream.open(ui, "/changed");
    assert_eq!(take_then(4, &mut streams[2], &mut changes), (false, 0));
    let mut drops = |_: &mut Ui, stream: &mut Stream| drop(core::mem::take(stream));
    assert_eq!(take_then(5, &mut streams[3], &mut drops), (false, 0));
    let mut chunks = |ui: &mut Ui, stream: &mut Stream| assert!(stream.next_chunk(ui).is_some());
    assert_eq!(take_then(6, &mut streams[4], &mut chunks), (false, 0));
}

// Catches a `next_chunk` with a read out that empties the block under that read, so the read lands past the start and the
// next chunk gives the stale bytes at the start under the UTF-8 mark of the new ones
#[test]
fn next_chunk_with_a_read_out_gives_exactly_the_bytes_that_read_lands() {
    let _guest = start_guest();
    let mut stream = Stream::new();
    let open = run(0, &[], |ui| stream.open(ui, "/m")).sqes[0];
    let head = [&frame_msgs(&[b"a"])[..], &[9, 0, 0]].concat();
    let read = run(1, &[stream_bytes(&open, 4, &head)], |ui| {
        assert!(stream.next_message(ui).is_some_and(|message| message.is_ok()));
        assert!(stream.next_message(ui).is_none());
        assert_eq!(stream.next_chunk(ui).unwrap().bytes(), [9, 0, 0]);
    })
    .sqes;
    assert_eq!(read.len(), 1);
    assert_eq!(read[0].recv_offset, open.recv_offset + 8);
    run(2, &[stream_bytes(&read[0], 4, b"zz")], |ui| {
        let chunk = stream.next_chunk(ui).unwrap();
        assert_eq!(chunk.bytes(), b"zz");
        assert_eq!(chunk.text(), Some("zz"));
    });
}

// Catches a read refused with `CQE_MORE` that keeps the UTF-8 mark of an earlier chunk over a leftover that starts inside
// a code point, which `next_chunk` then gives as text
#[test]
fn a_read_refused_with_more_drops_the_utf8_mark_of_the_leftover() {
    let _guest = start_guest();
    let mut stream = Stream::new();
    let open = run(0, &[], |ui| stream.open(ui, "/m")).sqes[0];
    let split = [&frame_msgs(&[&[b'a', 0xC3]])[..], &[0xA9, 0, 0, 0]].concat();
    let head = stream_bytes(&open, 4, &split);
    assert_ne!(head.flags & CQE_UTF8, 0);
    let read = run(1, &[head], |ui| {
        assert!(stream.next_message(ui).is_some_and(|message| message.is_ok()));
        assert!(stream.next_message(ui).is_none());
    })
    .sqes[0];
    let refused = Cqe {
        flags: CQE_MORE,
        handle: 4,
        ..complete(&read, CQE_OUTCOME_TRANSPORT_ERROR, TRANSPORT_ERR_TOO_MANY_OPS)
    };
    run(2, &[refused], |ui| {
        let chunk = stream.next_chunk(ui).unwrap();
        assert_eq!(chunk.bytes(), [0xA9, 0, 0, 0]);
        assert!(chunk.text().is_none());
    });
}

// Catches a chunk taken past the read position of `next_message` that validates UTF-8 for `text`, whereas the same
// bytes shifted to the start of the block in a later frame return `None` for `text`
#[test]
fn a_chunk_past_the_messages_of_next_message_has_no_text() {
    let _guest = start_guest();
    let mut stream = Stream::new();
    let open = run(0, &[], |ui| stream.open(ui, "/m")).sqes[0];
    let head = [&frame_msgs(&[b"a"])[..], b"rest"].concat();
    run(1, &[stream_bytes(&open, 4, &head)], |ui| {
        assert!(stream.next_message(ui).is_some_and(|message| message.is_ok()));
        let chunk = stream.next_chunk(ui).unwrap();
        assert_eq!(chunk.bytes(), b"rest");
        assert!(chunk.text().is_none());
    });
}

// Catches a change or a reconnect of an open stream whose new open waits for room and leaves the old stream open, so the
// app reads bytes of the old request after it changed it, and a stream that does not read as connecting while it waits
#[test]
fn a_change_that_waits_for_room_closes_the_old_stream_in_its_frame() {
    let _guest = start_guest();
    let [mut changed, mut reconnected] = [(); 2].map(|()| Stream::new());
    let opens = run(0, &[], |ui| {
        changed.open(ui, "/a");
        reconnected.open(ui, "/r");
    })
    .sqes;
    let heads = [stream_bytes(&opens[0], 5, b"old"), stream_bytes(&opens[1], 6, b"old")];
    run(1, &heads, |_| {});
    let full = run(2, &[], |ui| {
        fill_sqe_list(0);
        changed.open(ui, "/b");
        assert!(changed.next_chunk(ui).is_none());
        assert!(changed.is_connecting());
    });
    assert!(find_own(&full.sqes).is_empty());
    let next = run(3, &[], |ui| changed.open(ui, "/b")).sqes;
    assert_eq!(next[0], close_of(5));
    assert_eq!((next.len(), next[1].op), (2, OP_STREAM_OPEN));
    reconnected.reconnect();
    let one_place = run(4, &[], |ui| {
        fill_sqe_list(1);
        reconnected.open(ui, "/r");
        assert!(reconnected.next_chunk(ui).is_none());
        assert!(reconnected.is_connecting());
    });
    assert_eq!(find_own(&one_place.sqes), [close_of(6)]);
    let reopened = run(5, &[], |ui| reconnected.open(ui, "/r")).sqes;
    assert_eq!((reopened.len(), reopened[0].op), (1, OP_STREAM_OPEN));
}

// Catches a pending cancel, a stream open or a query that waits for the next frame and asks only a redraw, which a hidden
// View does not run, so the call stalls until the View shows again
#[test]
fn calls_that_wait_for_the_next_frame_ask_a_wake_for_a_hidden_view() {
    let _guest = start_guest();
    let [mut old_query, mut fresh_query, mut crowded_query] = [(); 3].map(|()| Query::new());
    let [mut old_stream, mut fresh_stream, mut crowded_stream, mut closed] = [(); 4].map(|()| Stream::new());
    run(0, &[], |ui| {
        old_query.fetch_swr(ui, "/q");
        old_stream.open(ui, "/s");
        closed.open(ui, "/c");
    });
    HEAP_USED.store(HEAP_BYTES, Ordering::Relaxed);
    let wake_of = |frame: FrameOut| (frame.asks_redraw, frame.wake_at_us);
    let query_waits = run(10, &[], |ui| {
        drop(core::mem::take(&mut old_query));
        fresh_query.fetch_swr(ui, "/fresh");
    });
    assert!(find_own(&query_waits.sqes).iter().all(|sqe| sqe.op == OP_CANCEL));
    assert_eq!(wake_of(query_waits), (true, 11));
    let stream_waits = run(20, &[], |ui| {
        drop(core::mem::take(&mut old_stream));
        fresh_stream.open(ui, "/fresh");
    });
    assert!(find_own(&stream_waits.sqes).iter().all(|sqe| sqe.op == OP_CANCEL));
    assert_eq!(wake_of(stream_waits), (true, 21));
    let query_crowded = run(30, &[], |ui| {
        fill_sqe_list(0);
        crowded_query.fetch_swr(ui, "/crowded");
    });
    assert_eq!(wake_of(query_crowded), (true, 31));
    let stream_crowded = run(40, &[], |ui| {
        fill_sqe_list(0);
        crowded_stream.open(ui, "/crowded");
    });
    assert_eq!(wake_of(stream_crowded), (true, 41));
    let cancel_waits = run(50, &[], |_| {
        fill_sqe_list(0);
        closed.close();
    });
    assert_eq!(wake_of(cancel_waits), (true, 51));
}

// Catches an ended stream that reads as ended while it holds bytes the app did not take, so an app that reconnects on
// `is_ended` drops them, and an end inside a message that reads as a clean end before `next_message` reaches the cut
#[test]
fn an_ended_stream_reads_as_ended_once_the_app_took_its_bytes() {
    let _guest = start_guest();
    let [mut cut, mut clean, mut chunked] = [(); 3].map(|()| Stream::new());
    let opens = run(0, &[], |ui| {
        cut.open(ui, "/cut");
        clean.open(ui, "/clean");
        chunked.open(ui, "/chunked");
    })
    .sqes;
    let ended = |sqe: &Sqe, body: &[u8]| Cqe {
        flags: CQE_UTF8,
        ..stream_bytes(sqe, 0, body)
    };
    let cut_bytes = [&frame_msgs(&[b"a", b"b"])[..], &frame_msgs(&[b"cd"])[..5]].concat();
    let heads = [
        ended(&opens[0], &cut_bytes),
        ended(&opens[1], &frame_msgs(&[b"c"])),
        ended(&opens[2], b"xy"),
    ];
    let states = |stream: &Stream| (stream.is_ended(), stream.error());
    run(1, &heads, |_| {});
    for stream in [&cut, &clean, &chunked] {
        assert_eq!(states(stream), (false, None));
    }
    run(2, &[], |ui| {
        assert!(cut.next_message(ui).is_some_and(|message| message.is_ok()));
        assert!(clean.next_message(ui).is_some_and(|message| message.is_ok()));
        assert_eq!(read_text(chunked.next_chunk(ui)), Some("xy"));
    });
    assert_eq!(states(&cut), (false, None));
    assert_eq!(states(&clean), (true, None));
    assert_eq!(states(&chunked), (true, None));
    run(3, &[], |ui| {
        assert!(cut.next_message(ui).is_some_and(|message| message.is_ok()))
    });
    assert_eq!(states(&cut), (false, None));
    run(4, &[], |ui| {
        assert!(cut.next_message(ui).is_some_and(|message| message.is_err()))
    });
    let truncated = Some(NetError::Transport(TransportError::ResetOrTruncated));
    assert_eq!(states(&cut), (true, truncated));
}

// Catches a handle that loses `error`, `error_body` or `is_degraded`, or reads one of them in another shape than the
// other two handles, so an app reads how any request ended the same way
const _: () = {
    const fn check_surface<H>(
        _error: fn(&H) -> Option<NetError>,
        _error_body: for<'a> fn(&'a H) -> Option<Payload<'a>>,
        _is_degraded: fn(&H) -> bool,
    ) {
    }
    check_surface::<Query>(Query::error, Query::error_body, Query::is_degraded);
    check_surface::<Action>(Action::error, Action::error_body, Action::is_degraded);
    check_surface::<Stream>(Stream::error, Stream::error_body, Stream::is_degraded);
};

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
    handle: u32,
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
    wake_at_us   : u64,
    title        : [u32; 2],
}

// The bytes past `BORROWED_AT` keep what an earlier test wrote, since a body read in place does not need zeros
fn start_guest() -> Guest {
    static MEMORY: AtomicPtr<u128> = AtomicPtr::new(ptr::null_mut());
    let statics = lock_statics();
    if MEMORY.load(Ordering::Relaxed).is_null() {
        let words = vec![0u128; (MEMORY_BYTES / 16) as usize].into_boxed_slice();
        MEMORY.store(Box::leak(words).as_mut_ptr(), Ordering::Relaxed);
    }
    let base = MEMORY.load(Ordering::Relaxed).expose_provenance();
    // @SAFETY the memory was leaked above with MEMORY_BYTES bytes, and the lock keeps other tests out of it
    unsafe { ptr::write_bytes(ptr::with_exposed_provenance_mut::<u8>(base), 0, BORROWED_AT as usize) };
    GUEST_MEMORY.store(base, Ordering::Relaxed);
    HEAP_USED.store(0, Ordering::Relaxed);
    OPEN_RECVS.lock().unwrap_or_else(PoisonError::into_inner).clear();
    slots::reset_statics();
    crate::log::reset_statics();
    // @SAFETY the lock is held
    unsafe {
        (&raw mut SQE_BUF).write([Sqe::default(); MAX_SQES as usize]);
        (&raw mut SQE_LEN).write(0);
        (&raw mut START_FRAME).write(None);
        (&raw mut FINISH_FRAME).write(None);
        (&raw mut PANIC_SUBMIT).write(None);
    }
    Guest { _statics: statics }
}

fn run(now_us: u64, cqes: &[Cqe], render: impl FnOnce(&mut Ui)) -> FrameOut {
    for (at, cqe) in cqes.iter().enumerate() {
        write_guest(INPUT_AT + at as u32 * size_of::<Cqe>() as u32, bytemuck::bytes_of(cqe));
    }
    let mut context = FrameContext {
        frame_arena_offset: ARENA_AT,
        frame_arena_size: ARENA_BYTES,
        host_input_bytes: INPUT_BYTES,
        heap_offset: HEAP_AT,
        heap_size: HEAP_BYTES,
        timestamp_us: now_us,
        cqe_offset: if cqes.is_empty() { 0 } else { INPUT_AT },
        cqe_count: cqes.len() as u32,
        ..FrameContext::default()
    };
    // @SAFETY context lives on the stack for the frame, and its arena, input region and heap lie in the guest memory
    unsafe { run_frame(&mut context, |_, ui| render(ui)) };
    assert_eq!(context.sqe_count == 0, context.sqe_offset == 0);
    assert_eq!(context.sqe_offset % 8, 0);
    // @SAFETY the lock is held, and the list holds `sqe_count` Sqes
    let sqes: Vec<Sqe> = (0..usize::from(context.sqe_count))
        .map(|at| unsafe { SQE_BUF[at] })
        .collect();
    let mut open = OPEN_RECVS.lock().unwrap_or_else(PoisonError::into_inner);
    for cqe in cqes {
        open.retain(|recv| recv.user_data != cqe.user_data);
    }
    let mut sent = 0;
    for sqe in &sqes {
        match sqe.op {
            OP_NAVIGATE_ROUTE => sent += u64::from(sqe.path_len),
            OP_LOG_INFO | OP_LOG_WARNING | OP_LOG_ERROR => sent += u64::from(sqe.path_len),
            OP_CANCEL if sqe.handle != 0 => open.retain(|recv| recv.handle != sqe.handle),
            OP_CANCEL => open.retain(|recv| recv.user_data != sqe.user_data),
            OP_QUERY | OP_ACTION | OP_STREAM_OPEN | OP_STREAM_READ if sqe.recv_len > 0 => {
                let end = sqe.recv_offset + sqe.recv_len;
                let overlaps = (open.iter()).any(|recv| sqe.recv_offset < recv.end && recv.start < end);
                assert!(!overlaps, "{sqe:?}");
                open.push(OpenRecv {
                    user_data: sqe.user_data,
                    handle: sqe.handle,
                    start: sqe.recv_offset,
                    end,
                });
            }
            _ => {}
        }
        let is_request = matches!(sqe.op, OP_QUERY | OP_ACTION | OP_STREAM_OPEN | OP_STREAM_READ);
        if is_request || sqe.op == OP_CANCEL {
            sent += u64::from(sqe.path_len) + u64::from(sqe.meta_len) + u64::from(sqe.send_len);
        }
    }
    assert!(sent <= u64::from(MAX_SQE_SEND_BYTES_PER_FRAME));
    FrameOut {
        sqes,
        arena_bytes: context.frame_bytes_used,
        asks_redraw: context.output_flags & FRAME_OUTPUT_REQUEST_REDRAW != 0,
        asks_hold: context.output_flags & FRAME_OUTPUT_HOLD != 0,
        redraw_at_us: context.redraw_at_us,
        wake_at_us: context.wake_at_us,
        title: [context.title_offset, u32::from(context.title_len)],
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

fn close_of(handle: u32) -> Sqe {
    Sqe {
        op: OP_CANCEL,
        handle,
        ..Sqe::default()
    }
}

// The head of an open or a read of a stream that stays open, marked UTF-8 only when the bytes of the chunk are valid
fn stream_bytes(sqe: &Sqe, handle: u32, body: &[u8]) -> Cqe {
    write_guest(sqe.recv_offset, body);
    let utf8 = if core::str::from_utf8(body).is_ok() {
        CQE_UTF8
    } else {
        0
    };
    Cqe {
        flags: CQE_MORE | utf8,
        handle,
        bytes_written: body.len() as u32,
        ..complete(sqe, CQE_OUTCOME_OK, 200)
    }
}

fn stream_end(sqe: &Sqe) -> Cqe {
    complete(sqe, CQE_OUTCOME_OK, 0)
}

fn frame_msgs(msgs: &[&[u8]]) -> Vec<u8> {
    let mut bytes = Vec::new();
    for message in msgs {
        bytes.extend_from_slice(&(message.len() as u32).to_le_bytes());
        bytes.extend_from_slice(message);
    }
    bytes
}

fn read_msgs(stream: &mut Stream, ui: &mut Ui) -> Vec<Result<Option<String>, NetError>> {
    let mut msgs = Vec::new();
    while let Some(message) = stream.next_message(ui) {
        msgs.push(message.map(|payload| payload.text().map(String::from)));
    }
    msgs
}

fn answer(sqe: &Sqe, body: &[u8]) -> Cqe {
    write_guest(sqe.recv_offset, body);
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
