use std::iter;

use super::*;
use crate::encoded_images::parse_header;
use crate::encoded_images::tests::{PNG, build_dnl_jpeg, encode_png};
use crate::gpu_primitive::GpuPrimitive;
use crate::layout::ClipRect;
use crate::layout::DeterministicFonts;
use crate::layout::tests::{PATH_RECORD, TestArena, build_column_root, build_path_picture, scroll_root};
use crate::net::RemoteAddress;
use crate::net::test_support::{SentCommands, build_recording_client};
use crate::view::{CallOrigin, PICTURE_ROW_OP};
use nak_abi::element::{CONTAINER_COL, LAYOUT_SCROLL_Y, UiElement};
use nak_abi::wire::{TRANSPORT_ERR_NOT_FOUND, TRANSPORT_ERR_OUT_OF_MEMORY};

const VIEW_HEIGHT: i32 = 200;
const ROW_HEIGHT: u16 = 20;
const LARGE_COPY: usize = 20 << 20;

// Catches a gallery that fetches past `MAX_PICTURE_FETCHES` or far pictures ahead of near ones, and a fetch that goes on
// after its picture scrolled past the stop clip, which keeps the count away from the pictures the View shows.
#[test]
fn the_wanted_paths_fetch_nearest_first_up_to_sixteen_and_a_fetch_past_the_stop_clip_stops() {
    let paths: Vec<String> = (0..60).map(|index| format!("/p{index:02}")).collect();
    let rows: Vec<&str> = paths.iter().map(String::as_str).collect();
    let mut solver = build_gallery(&rows);
    let (mut net, sent) = build_net();
    let mut images = PathImages::default();
    let now = Instant::now();
    bind_and_fetch(&mut images, &mut solver, &mut net, 0, now);
    let first = sent.collect().pictures;
    let first_paths: Vec<_> = first.iter().map(|(_, call)| call.path.clone()).collect();
    assert_eq!(first_paths, paths[..MAX_PICTURE_FETCHES]);
    bind_and_fetch(&mut images, &mut solver, &mut net, 600, now);
    let second = sent.collect();
    let mut cancels = second.cancels;
    cancels.sort_unstable();
    let stopped: Vec<u64> = first[..15].iter().map(|&(ticket, _)| ticket).collect();
    assert_eq!(cancels, stopped);
    let started: Vec<_> = (second.pictures.iter())
        .map(|(_, call)| String::from_utf8_lossy(&call.path).into_owned())
        .collect();
    let nearest: Vec<String> = (29..=40)
        .chain([28, 41, 27])
        .map(|index| format!("/p{index:02}"))
        .collect();
    assert_eq!(started, nearest);
}

// Catches a fetch of a path that two leaves share that stops once one leaf leaves the stop clip.
#[test]
fn a_shared_path_stops_only_when_every_leaf_is_past_the_stop_clip() {
    let rows: Vec<&str> = iter::once("/a")
        .chain(iter::repeat_n("", 58))
        .chain(iter::once("/a"))
        .collect();
    let mut solver = build_gallery(&rows);
    let (mut net, sent) = build_net();
    let mut images = PathImages::default();
    let now = Instant::now();
    bind_and_fetch(&mut images, &mut solver, &mut net, 0, now);
    assert_eq!(sent.collect().pictures.len(), 1);
    bind_and_fetch(&mut images, &mut solver, &mut net, 1000, now);
    assert!(sent.collect().cancels.is_empty());
    bind_and_fetch(&mut images, &mut solver, &mut net, 600, now);
    assert_eq!(sent.collect().cancels.len(), 1);
}

// Catches a failure that may pass which breaks a picture at once, a retry before its wait, a fourth try, and a picture
// the server does not have that fetches again.
#[test]
fn a_busy_fetch_tries_again_after_one_two_and_four_seconds_and_a_missing_file_breaks_at_once() {
    let mut solver = build_gallery(&["/r", "/n"]);
    let (mut net, sent) = build_net();
    let mut images = PathImages::default();
    let mut log = RequestLog::default();
    let start = Instant::now();
    bind_and_fetch(&mut images, &mut solver, &mut net, 0, start);
    let tickets: Vec<u64> = sent.collect().pictures.iter().map(|&(ticket, _)| ticket).collect();
    let [busy, missing] = tickets[..] else {
        panic!("both pictures fetch");
    };
    let not_found = CallResult::fail(TRANSPORT_ERR_NOT_FOUND);
    assert!(images.finish(missing, not_found, &mut log, start));
    let mut ticket = busy;
    let mut now = start;
    for wait in [1, 2, 4].map(Duration::from_secs) {
        assert!(!images.finish(ticket, CallResult::fail(TRANSPORT_ERR_BUSY), &mut log, now));
        assert_eq!(images.find_next_retry(), Some(now + wait));
        bind_and_fetch(&mut images, &mut solver, &mut net, 0, now + wait / 2);
        assert!(sent.collect().pictures.is_empty());
        now += wait;
        bind_and_fetch(&mut images, &mut solver, &mut net, 0, now);
        ticket = sent.collect().pictures[0].0;
    }
    assert!(images.finish(ticket, CallResult::fail(TRANSPORT_ERR_BUSY), &mut log, now));
    images.bind(&mut solver, Some(&net), &mut log, now);
    assert_eq!(count_broken_slots(&solver), 2);
    assert_eq!(images.find_next_retry(), None);
    let codes: Vec<_> = (log.rows().iter())
        .map(|row| (row.op, row.path.as_str(), row.code))
        .collect();
    let expected = [
        (PICTURE_ROW_OP, "/n", TRANSPORT_ERR_NOT_FOUND),
        (PICTURE_ROW_OP, "/r", TRANSPORT_ERR_BUSY),
    ];
    assert_eq!(codes, expected);
}

// Catches a file whose size waits for its header job, a header job that does not get the file, a prefix whose size does
// not reach the slot, a prefix the header walk refuses whose fetch goes on or whose row counts 0 B, and a first header
// of a file whose size the prefix already gave that asks for no frame, so its decode waits for other input.
#[test]
fn a_fetched_file_takes_the_size_of_its_leading_bytes_and_a_refused_prefix_stops_its_fetch() {
    let mut solver = build_gallery(&["/whole.png", "/prefix.png", "/bad.png"]);
    let (mut net, sent) = build_net();
    let mut images = PathImages::default();
    let mut log = RequestLog::default();
    let now = Instant::now();
    bind_and_fetch(&mut images, &mut solver, &mut net, 0, now);
    let tickets: Vec<u64> = sent.collect().pictures.iter().map(|&(ticket, _)| ticket).collect();
    let header = parse_header(PNG).unwrap();
    let size_word = header.to_size_word();
    assert!(images.finish(tickets[0], build_file(PNG.to_vec()), &mut log, now));
    assert!(images.take_prefix(tickets[1], PNG, &net, &mut log));
    assert!(!images.take_prefix(tickets[1], PNG, &net, &mut log));
    assert!(images.take_prefix(tickets[2], b"not a picture at all", &net, &mut log));
    assert_eq!(sent.collect().cancels, [tickets[2]]);
    images.bind(&mut solver, Some(&net), &mut log, now);
    let slots: Vec<u32> = (solver.encoded_pictures().iter())
        .map(|picture| picture.size_word)
        .collect();
    assert_eq!(slots, [size_word, size_word, 0]);
    let jobs = images.take_header_jobs(usize::MAX);
    assert_eq!(jobs.len(), 1);
    assert!(*jobs[0].bytes == PNG);
    assert!(images.accept_header(jobs[0].id, read_job_header(&jobs[0], Ok(header)), &mut log, Some(&net)));
    assert!(!images.accept_header(jobs[0].id, read_job_header(&jobs[0], Ok(header)), &mut log, Some(&net)));
    let refused = log.rows().iter().find(|row| row.path == "/bad.png");
    assert_eq!(refused.map(|row| row.bytes), Some(20));
    assert!(images.find_source(jobs[0].id).is_some());
    assert_eq!(count_broken_slots(&solver), 1);
}

// Catches a fragment that makes a second fetch of one file, a path whose syntax fails that fetches anyway, a fragment
// whose syntax fails that breaks the file of its path or passes when the path came first, and an instance without an
// origin that leaves its pictures pending.
#[test]
fn a_fragment_names_the_same_picture_and_a_bad_path_or_a_missing_origin_breaks_with_a_row() {
    let rows = [
        "/a.png#x",
        "/a.png",
        "/../b.png",
        "/a.png#bad space",
        "/c.png#bad space",
        "/c.png",
    ];
    let mut solver = build_gallery(&rows);
    let (net, _sent) = build_net();
    let mut images = PathImages::default();
    let mut log = RequestLog::default();
    images.bind(&mut solver, Some(&net), &mut log, Instant::now());
    let ids: Vec<u64> = (solver.encoded_pictures().iter())
        .map(|picture| picture.id.generation)
        .collect();
    assert_eq!(ids[0], ids[1]);
    assert_ne!(ids[0], 0);
    assert_eq!(ids[2..5], [0, 0, 0]);
    assert_ne!(ids[5], 0);
    let mut solver = build_gallery(&rows);
    let mut local = PathImages::default();
    local.bind(&mut solver, None, &mut log, Instant::now());
    assert_eq!(count_broken_slots(&solver), 6);
    let codes: Vec<_> = (log.rows().iter()).map(|row| (row.path.as_str(), row.code)).collect();
    let expected = [
        ("/../b.png", TRANSPORT_ERR_INVALID_ARG),
        ("/a.png#bad space", TRANSPORT_ERR_INVALID_ARG),
        ("/c.png#bad space", TRANSPORT_ERR_INVALID_ARG),
        ("/a.png", TRANSPORT_ERR_NO_NETWORK_ORIGIN),
        ("/../b.png", TRANSPORT_ERR_INVALID_ARG),
        ("/a.png#bad space", TRANSPORT_ERR_INVALID_ARG),
        ("/c.png#bad space", TRANSPORT_ERR_INVALID_ARG),
        ("/c.png", TRANSPORT_ERR_NO_NETWORK_ORIGIN),
    ];
    assert_eq!(codes, expected);
}

// Catches copies past the budget that stay, a decode of a picture whose copy left that does not fetch it again, and a
// file fetched again that a decode reads with the header of the copy before it, past the walk of its own bytes.
#[test]
fn a_copy_past_the_budget_leaves_and_its_picture_fetches_again_when_a_decode_asks_for_it() {
    let mut solver = build_gallery(&["/old.png", "/new.png"]);
    let (mut net, sent) = build_net();
    let mut images = PathImages::default();
    let mut log = RequestLog::default();
    let now = Instant::now();
    bind_and_fetch(&mut images, &mut solver, &mut net, 0, now);
    let tickets: Vec<u64> = sent.collect().pictures.iter().map(|&(ticket, _)| ticket).collect();
    let old_id = solver.encoded_pictures()[0].id;
    let mut large = PNG.to_vec();
    large.resize(LARGE_COPY, 0);
    images.finish(tickets[0], build_file(large.clone()), &mut log, now);
    images.accept_header(
        old_id,
        read_current_header(&images, old_id, parse_header(PNG)),
        &mut log,
        Some(&net),
    );
    let mut solver = build_gallery(&["/new.png"]);
    images.bind(&mut solver, Some(&net), &mut log, now);
    images.finish(tickets[1], build_file(large.clone()), &mut log, now);
    images.drop_copies(&solver, iter::empty(), LARGE_COPY, CopyTier::Drawn);
    assert!(images.find_source(old_id).is_none());
    images.start_fetches(&solver, iter::once(old_id), &mut net, now);
    let again = sent.collect().pictures;
    assert_eq!(again.len(), 1);
    assert_eq!(&again[0].1.path[..], b"/old.png");
    images.finish(again[0].0, build_file(large), &mut log, now);
    assert!(images.find_source(old_id).is_none());
    images.accept_header(
        old_id,
        read_current_header(&images, old_id, parse_header(PNG)),
        &mut log,
        Some(&net),
    );
    assert!(images.find_source(old_id).is_some());
}

// Catches copies of the current frame that stay past the limit, a drop that takes a copy whose decode is pending, which
// fetches it again in every frame, and a drop that takes a copy the page keeps ahead of one the frames left out, or a
// copy the View draws ahead of one in its stop margin.
#[test]
fn copies_past_the_limit_leave_unseen_then_outside_the_kept_slots_then_kept_then_drawn_and_a_pending_decode_stays() {
    const MIB: usize = 1 << 20;
    let mut rows = vec![""; 60];
    rows[0] = "/top.png";
    rows[15] = "/near.png";
    rows[30] = "/mid.png";
    rows[59] = "/far.png";
    let mut gallery = build_gallery(&rows);
    let (mut net, sent) = build_net();
    let mut images = PathImages::default();
    let mut log = RequestLog::default();
    let now = Instant::now();
    let mut file = PNG.to_vec();
    file.resize(MIB, 0);
    let mut unseen = build_gallery(&["/unseen.png"]);
    bind_and_fetch(&mut images, &mut unseen, &mut net, 0, now);
    let mut finish_all = |images: &mut PathImages| {
        for (ticket, _) in sent.collect().pictures {
            images.finish(ticket, build_file(file.clone()), &mut log, now);
        }
        for job in images.take_header_jobs(usize::MAX) {
            images.accept_header(job.id, read_job_header(&job, parse_header(PNG)), &mut log, None);
        }
    };
    finish_all(&mut images);
    for scroll in [1000, 600, 0] {
        bind_and_fetch(&mut images, &mut gallery, &mut net, scroll, now);
        finish_all(&mut images);
    }
    bind_and_fetch(&mut images, &mut gallery, &mut net, 0, now);
    let mid = gallery.encoded_pictures()[2].id;
    let collect_copies = |images: &PathImages| -> Vec<&str> {
        ["/unseen.png", "/top.png", "/near.png", "/mid.png", "/far.png"]
            .into_iter()
            .filter(|path| images.entries[&images.generations[*path]].bytes.is_some())
            .collect()
    };
    assert_eq!(images.copied_bytes(), 5 * MIB);
    let steps: [&[&str]; 4] = [
        &["/top.png", "/near.png", "/mid.png", "/far.png"],
        &["/top.png", "/near.png", "/mid.png"],
        &["/top.png", "/mid.png"],
        &["/mid.png"],
    ];
    for left in steps {
        assert_eq!(images.drop_copies(&gallery, iter::once(mid), MIB, CopyTier::Drawn), MIB);
        assert_eq!(collect_copies(&images), left);
    }
    assert_eq!(images.drop_copies(&gallery, iter::once(mid), MIB, CopyTier::Drawn), 0);
    assert_eq!(images.copied_bytes(), MIB);
    assert_eq!(images.count_pinned_bytes(iter::once(mid)), MIB);
}

// Catches a picture broken while a fetch of it is in flight whose fetch goes on, so its answer writes a body into the
// broken entry or turns it into a retry, a header that reaches a broken entry, and a whole file whose size waits for its
// header job that a second fetch starts over.
#[test]
fn a_broken_picture_stops_its_fetch_and_a_file_whose_header_is_out_does_not_fetch_again() {
    let mut solver = build_gallery(&["/broken.png", "/late.jpg"]);
    let (mut net, sent) = build_net();
    let mut images = PathImages::default();
    let mut log = RequestLog::default();
    let now = Instant::now();
    bind_and_fetch(&mut images, &mut solver, &mut net, 0, now);
    let tickets: Vec<u64> = (sent.collect().pictures.iter()).map(|&(ticket, _)| ticket).collect();
    let ids: Vec<EncodedId> = (solver.encoded_pictures().iter()).map(|picture| picture.id).collect();
    images.break_entry(ids[0], &BrokenImage::UnknownFormat, &mut log, Some(&net));
    assert_eq!(sent.collect().cancels, [tickets[0]]);
    assert!(!images.finish(tickets[0], CallResult::fail(TRANSPORT_ERR_BUSY), &mut log, now));
    assert!(!images.accept_header(
        ids[0],
        read_current_header(&images, ids[0], parse_header(PNG)),
        &mut log,
        Some(&net)
    ));
    assert_eq!(images.find_next_retry(), None);
    images.finish(tickets[1], build_file(build_dnl_jpeg()), &mut log, now);
    bind_and_fetch(&mut images, &mut solver, &mut net, 0, now);
    assert!(sent.collect().pictures.is_empty());
    images.bind(&mut solver, Some(&net), &mut log, now);
    assert_eq!(count_broken_slots(&solver), 1);
}

// Catches a picture sized by its leading bytes whose fetch stopped or failed before the file came, which the solve does
// not want and a decode does not fetch again.
#[test]
fn a_picture_sized_by_its_prefix_fetches_again_for_a_decode_after_its_fetch_stopped_or_failed() {
    let mut solver = build_gallery(&["/stopped.png", "/busy.png"]);
    let (mut net, sent) = build_net();
    let mut images = PathImages::default();
    let mut log = RequestLog::default();
    let now = Instant::now();
    bind_and_fetch(&mut images, &mut solver, &mut net, 0, now);
    let tickets: Vec<u64> = (sent.collect().pictures.iter()).map(|&(ticket, _)| ticket).collect();
    let ids: Vec<EncodedId> = (solver.encoded_pictures().iter()).map(|picture| picture.id).collect();
    for &ticket in &tickets {
        assert!(images.take_prefix(ticket, PNG, &net, &mut log));
    }
    images.finish(tickets[1], CallResult::fail(TRANSPORT_ERR_BUSY), &mut log, now);
    let mut busy_only = build_gallery(&["/busy.png"]);
    bind_and_fetch(&mut images, &mut busy_only, &mut net, 0, now);
    assert_eq!(sent.collect().cancels, [tickets[0]]);
    let later = now + Duration::from_secs(1);
    images.start_fetches(&busy_only, ids.into_iter(), &mut net, later);
    let mut again: Vec<_> = (sent.collect().pictures.iter())
        .map(|(_, call)| String::from_utf8_lossy(&call.path).into_owned())
        .collect();
    again.sort_unstable();
    assert_eq!(again, ["/busy.png", "/stopped.png"]);
}

// Catches a file fetched again whose header changes while that fetch is in flight, whose ticket keeps naming the
// generation the entry left, so its answer panics or leaves the fetch in flight for good.
#[test]
fn a_header_that_renews_the_generation_keeps_the_fetch_in_flight_on_the_new_one() {
    let mut solver = build_gallery(&["/old.png", "/new.png"]);
    let (mut net, sent) = build_net();
    let mut images = PathImages::default();
    let mut log = RequestLog::default();
    let now = Instant::now();
    bind_and_fetch(&mut images, &mut solver, &mut net, 0, now);
    let tickets: Vec<u64> = (sent.collect().pictures.iter()).map(|&(ticket, _)| ticket).collect();
    let old_id = solver.encoded_pictures()[0].id;
    let mut large = PNG.to_vec();
    large.resize(LARGE_COPY, 0);
    images.finish(tickets[0], build_file(large.clone()), &mut log, now);
    images.accept_header(
        old_id,
        read_current_header(&images, old_id, parse_header(PNG)),
        &mut log,
        Some(&net),
    );
    let mut solver = build_gallery(&["/new.png"]);
    images.bind(&mut solver, Some(&net), &mut log, now);
    images.finish(tickets[1], build_file(large), &mut log, now);
    images.drop_copies(&solver, iter::empty(), LARGE_COPY, CopyTier::Drawn);
    images.start_fetches(&solver, iter::once(old_id), &mut net, now);
    let again = sent.collect().pictures[0].0;
    let other = encode_png([2, 2], &[9; 16]);
    assert!(images.accept_header(
        old_id,
        read_current_header(&images, old_id, parse_header(&other)),
        &mut log,
        Some(&net)
    ));
    images.finish(again, build_file(other.clone()), &mut log, now);
    assert!(!images.has_fetches());
    let renewed = build_id(images.generations["/old.png"]);
    assert_ne!(renewed, old_id);
    let jobs = images.take_header_jobs(usize::MAX);
    assert!(jobs.iter().any(|job| job.id == renewed && *job.bytes == other));
}

// Catches a copy that leaves for the limit while its header job holds its bytes, which then stay in memory outside the
// count, and whose picture has no file once its header lands.
#[test]
fn a_copy_whose_header_job_is_out_stays_past_the_limit_until_its_header_lands() {
    let mut solver = build_gallery(&["/old.png", "/new.png"]);
    let (mut net, sent) = build_net();
    let mut images = PathImages::default();
    let mut log = RequestLog::default();
    let now = Instant::now();
    bind_and_fetch(&mut images, &mut solver, &mut net, 0, now);
    let tickets: Vec<u64> = (sent.collect().pictures.iter()).map(|&(ticket, _)| ticket).collect();
    let old_id = solver.encoded_pictures()[0].id;
    let mut large = PNG.to_vec();
    large.resize(LARGE_COPY, 0);
    images.finish(tickets[0], build_file(large.clone()), &mut log, now);
    let first = images.take_header_jobs(usize::MAX);
    let mut solver = build_gallery(&["/new.png"]);
    images.bind(&mut solver, Some(&net), &mut log, now);
    images.finish(tickets[1], build_file(large), &mut log, now);
    assert_eq!(images.count_pinned_bytes(iter::empty()), 2 * LARGE_COPY);
    assert_eq!(
        images.drop_copies(&solver, iter::empty(), LARGE_COPY, CopyTier::Drawn),
        0
    );
    assert!(images.accept_header(
        old_id,
        read_job_header(&first[0], parse_header(PNG)),
        &mut log,
        Some(&net)
    ));
    assert!(images.find_source(old_id).is_some());
    assert_eq!(
        images.drop_copies(&solver, iter::empty(), LARGE_COPY, CopyTier::Drawn),
        LARGE_COPY
    );
    assert!(images.find_source(old_id).is_none());
}

// Catches a refetched file with the header of the copy before it and other bytes, which keeps the generation, so the
// levels of the old bytes show beside levels of the new ones
#[test]
fn a_refetched_file_with_the_same_header_and_other_bytes_retires_the_old_generation() {
    let mut solver = build_gallery(&["/old.png", "/new.png"]);
    let (mut net, sent) = build_net();
    let mut images = PathImages::default();
    let mut log = RequestLog::default();
    let now = Instant::now();
    bind_and_fetch(&mut images, &mut solver, &mut net, 0, now);
    let tickets: Vec<u64> = (sent.collect().pictures.iter()).map(|&(ticket, _)| ticket).collect();
    let old_id = solver.encoded_pictures()[0].id;
    let mut large = PNG.to_vec();
    large.resize(LARGE_COPY, 0);
    images.finish(tickets[0], build_file(large.clone()), &mut log, now);
    let first = images.take_header_jobs(usize::MAX);
    images.accept_header(
        old_id,
        read_job_header(&first[0], parse_header(PNG)),
        &mut log,
        Some(&net),
    );
    let mut solver = build_gallery(&["/new.png"]);
    images.bind(&mut solver, Some(&net), &mut log, now);
    images.finish(tickets[1], build_file(large), &mut log, now);
    images.drop_copies(&solver, iter::empty(), LARGE_COPY, CopyTier::Drawn);
    images.start_fetches(&solver, iter::once(old_id), &mut net, now);
    let again = sent.collect().pictures[0].0;
    let mut other = PNG.to_vec();
    other.resize(LARGE_COPY, 1);
    images.finish(again, build_file(other), &mut log, now);
    let second = images.take_header_jobs(usize::MAX);
    let current = (second.iter()).find(|job| job.id == old_id).unwrap();
    assert!(images.accept_header(
        old_id,
        read_job_header(current, parse_header(PNG)),
        &mut log,
        Some(&net)
    ));
    assert_ne!(build_id(images.generations["/old.png"]), old_id);
    assert!(images.take_dead_generations().contains(&old_id));
}

// Catches an entry the frames leave out that stays past `IMAGE_CLOCK` and keeps its decoded levels and its GPU image.
#[test]
fn a_picture_the_frames_leave_out_for_a_minute_leaves_with_its_generation() {
    let (net, _sent) = build_net();
    let mut images = PathImages::default();
    let mut log = RequestLog::default();
    let now = Instant::now();
    let mut shown = build_gallery(&["/gone.png"]);
    images.bind(&mut shown, Some(&net), &mut log, now);
    let gone = shown.encoded_pictures()[0].id;
    let mut other = build_gallery(&["/stays.png"]);
    images.bind(&mut other, Some(&net), &mut log, now);
    images.bind(&mut other, Some(&net), &mut log, now + IMAGE_CLOCK / 2);
    assert!(images.take_dead_generations().is_empty());
    images.bind(&mut other, Some(&net), &mut log, now + IMAGE_CLOCK);
    assert_eq!(images.take_dead_generations(), [gone]);
}

// Catches an instance that fetched pictures without a request of the guest, whose fetches outlive it on the network thread.
#[test]
fn an_instance_that_fetched_only_pictures_drops_its_requests_with_it() {
    let (mut net, sent) = build_net();
    assert!(net.send_picture_fetch("/a.png#top", None, Instant::now()).is_some());
    drop(net);
    let sent = sent.collect();
    assert_eq!(&sent.pictures[0].1.path[..], b"/a.png");
    assert_eq!(sent.drops.len(), 1);
}

// Catches a body whose memory was not free that fetches again.
#[test]
fn a_picture_whose_body_found_no_memory_breaks() {
    let mut solver = build_gallery(&["/huge.png"]);
    let (mut net, sent) = build_net();
    let mut images = PathImages::default();
    let mut log = RequestLog::default();
    let now = Instant::now();
    bind_and_fetch(&mut images, &mut solver, &mut net, 0, now);
    let ticket = sent.collect().pictures[0].0;
    let no_memory = CallResult::fail(TRANSPORT_ERR_OUT_OF_MEMORY);
    assert!(images.finish(ticket, no_memory, &mut log, now));
    assert_eq!(images.find_next_retry(), None);
}

// Catches an off-screen picture keeping its old generation, bytes, or zero size after refresh, or failing to refetch
// for decode, and a broken picture failing to refetch.
#[test]
fn offscreen_refresh_renews_generation_at_same_size_and_broken_picture_refetches() {
    let mut solver = build_gallery(&["/a.png", "/gone.png"]);
    let (mut net, sent) = build_net();
    let mut images = PathImages::default();
    let mut log = RequestLog::default();
    let now = Instant::now();
    bind_and_fetch(&mut images, &mut solver, &mut net, 0, now);
    let tickets: Vec<u64> = sent.collect().pictures.iter().map(|&(ticket, _)| ticket).collect();
    images.finish(tickets[0], build_file(PNG.to_vec()), &mut log, now);
    images.finish(tickets[1], CallResult::fail(TRANSPORT_ERR_NOT_FOUND), &mut log, now);
    let old = images.generations["/a.png"];
    let size_word = images.entries[&old].size_word;
    for path in ["/a.png", "/gone.png"] {
        images.refresh(path, &solver, &net);
    }
    let renewed = images.generations["/a.png"];
    assert_ne!(renewed, old);
    assert!(images.take_dead_generations().contains(&build_id(old)));
    assert_eq!(images.entries[&renewed].size_word, size_word);
    assert_eq!(images.copied_bytes(), 0);
    bind_and_fetch(&mut images, &mut solver, &mut net, 0, now);
    images.start_fetches(&solver, iter::once(build_id(renewed)), &mut net, now);
    let mut fetched: Vec<bytes::Bytes> = sent
        .collect()
        .pictures
        .into_iter()
        .map(|(_, request)| request.path)
        .collect();
    fetched.sort_unstable();
    assert_eq!(fetched, [&b"/a.png"[..], b"/gone.png"]);
}

// Catches a refreshed drawn picture that takes the header of the copy from before the save, one that keeps the old
// picture after its fetch failed with a reset, and a generation renewed for the same bytes or kept for new ones.
#[test]
fn drawn_refresh_drops_old_header_retries_reset_and_renews_only_for_new_bytes() {
    let mut solver = build_gallery(&["/a.png"]);
    let (mut net, sent) = build_net();
    let mut images = PathImages::default();
    let mut log = RequestLog::default();
    let now = Instant::now();
    let fetch = |images: &mut PathImages, solver: &mut LayoutSolver, net: &mut GuestNet, at: Instant| {
        bind_and_fetch(images, solver, net, 0, at);
        sent.collect().pictures.first().map(|&(ticket, _)| ticket)
    };
    let ticket = fetch(&mut images, &mut solver, &mut net, now).unwrap();
    images.finish(ticket, build_file(PNG.to_vec()), &mut log, now);
    let old_job = images.take_header_jobs(usize::MAX).remove(0);
    assert!(fetch(&mut images, &mut solver, &mut net, now).is_none());
    let generation = images.generations["/a.png"];
    images.refresh("/a.png", &solver, &net);
    images.accept_header(
        old_job.id,
        read_job_header(&old_job, parse_header(PNG)),
        &mut log,
        Some(&net),
    );
    let ticket = fetch(&mut images, &mut solver, &mut net, now).unwrap();
    let reset = CallResult::fail(TRANSPORT_ERR_RESET_OR_TRUNCATED);
    images.finish(ticket, reset, &mut log, now);
    let later = now + Duration::from_secs(1);
    let ticket = fetch(&mut images, &mut solver, &mut net, later).unwrap();
    let mut accept = |images: &mut PathImages, net: &GuestNet, ticket: u64, bytes: Vec<u8>| {
        images.finish(ticket, build_file(bytes), &mut log, later);
        let job = images.take_header_jobs(usize::MAX).remove(0);
        images.accept_header(job.id, read_job_header(&job, parse_header(PNG)), &mut log, Some(net));
    };
    accept(&mut images, &net, ticket, PNG.to_vec());
    assert_eq!(images.generations["/a.png"], generation);
    images.refresh("/a.png", &solver, &net);
    let ticket = fetch(&mut images, &mut solver, &mut net, later).unwrap();
    let mut other = PNG.to_vec();
    other.push(0);
    accept(&mut images, &net, ticket, other);
    assert_ne!(images.generations["/a.png"], generation);
}

/// A page that scrolls on y in a View of 40 by `VIEW_HEIGHT` px, with a row of 40 by `ROW_HEIGHT` px for each of `rows`,
/// the picture of that path or a plain box for an empty one.
fn build_gallery(rows: &[&str]) -> LayoutSolver {
    let mut arena = TestArena::new();
    let mut offset = arena.layout.rodata_offset;
    let mut elements = vec![UiElement {
        id: 1,
        layout_flags: CONTAINER_COL | LAYOUT_SCROLL_Y,
        ..build_column_root()
    }];
    for row in rows {
        let element = if row.is_empty() {
            UiElement {
                parent_index: 0,
                layout_flags: CONTAINER_COL,
                ..UiElement::default()
            }
        } else {
            arena.write_bytes(offset, row.as_bytes());
            let picture = build_path_picture(offset, row.as_bytes());
            offset += row.len() as u32;
            picture
        };
        elements.push(UiElement {
            width: 40,
            height: ROW_HEIGHT,
            ..element
        });
    }
    let table_bytes = arena.write_ext_table(&PATH_RECORD);
    let mut solver = LayoutSolver::new();
    arena.capture(&mut solver, &elements, table_bytes).unwrap();
    solver
}

fn bind_and_fetch(images: &mut PathImages, solver: &mut LayoutSolver, net: &mut GuestNet, scroll_y: i32, now: Instant) {
    let mut log = RequestLog::default();
    images.bind(solver, Some(net), &mut log, now);
    solver.solve(
        ClipRect::from_viewport(0, 0, 40, VIEW_HEIGHT),
        &scroll_root(solver, scroll_y),
        -1,
        -1,
        0,
        None,
        None,
        &mut DeterministicFonts::default(),
        &mut vec![GpuPrimitive::default(); 256],
    );
    images.start_fetches(solver, iter::empty(), net, now);
}

fn build_net() -> (GuestNet, SentCommands) {
    let (client, sent) = build_recording_client();
    let remote = RemoteAddress::parse("nak://127.0.0.1:9/").unwrap();
    let origin = CallOrigin::remote(client, remote, None, String::new());
    (GuestNet::new(Some(origin)), sent)
}

fn build_file(body: Vec<u8>) -> CallResult {
    CallResult {
        outcome: CQE_OUTCOME_OK,
        body,
        ..CallResult::default()
    }
}

fn count_broken_slots(solver: &LayoutSolver) -> usize {
    (solver.encoded_pictures().iter())
        .filter(|picture| picture.id.generation == 0)
        .count()
}

fn read_job_header(job: &HeaderJob, header: Result<ImageHeader, BrokenImage>) -> CopyHeader {
    CopyHeader {
        copy_serial: job.copy_serial,
        bytes_hash: hash_copy(&job.bytes),
        header,
    }
}

fn read_current_header(images: &PathImages, id: EncodedId, header: Result<ImageHeader, BrokenImage>) -> CopyHeader {
    let entry = &images.entries[&id.generation];
    CopyHeader {
        copy_serial: entry.copy_serial,
        bytes_hash: entry.bytes.as_deref().map_or(0, |bytes| hash_copy(bytes)),
        header,
    }
}
