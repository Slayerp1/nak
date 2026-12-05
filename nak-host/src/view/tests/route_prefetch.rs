use super::*;
use crate::console::ConsoleLog;
use crate::input_region::HostEnvironment;
use crate::layout::SqeEntry;
use crate::sandbox::test_support::{
    add_prefetch_record, build_flagged_requesting_frame_image, build_panic_image,
};
use crate::view::guest_net::RequestLog;

const ROUTE: &[u8] = b"/app";
const NEXT_ROUTE: &[u8] = b"/next";
const NEXT_ADDRESS: &str = "nak://example.org/next";
const FRAME_AT_US: u64 = 1_000_000;

// Catches a first frame whose query of its route goes out with a fresh ticket while the reply waits on the network
// thread, and a reply that the first frame claims and that still gets a stop
#[test]
fn the_first_frame_that_asks_for_its_route_claims_the_reply_with_the_ticket_of_the_load() {
    let (mut view, sent, ticket) = load_with_reply(build_route_image(ROUTE, 0), true);
    view.render(FrameContext::default(), &mut FrameTimings::default());
    let requests = sent.collect();
    assert!(requests.calls.is_empty() && requests.cancels.is_empty());
    assert_eq!(requests.claims[0].0, ticket);
    assert!(view.holds_load_ticket(ticket));
}

// Catches a navigation that shows app2 before its data, an address, a history or a Console that moves before the commit,
// and a commit that does not show the latest frame of app2
#[test]
fn a_navigation_with_a_route_reply_keeps_app1_until_app2_commits_with_its_latest_frame() {
    let (mut view, net, sent) = load_app1();
    let app1 = view.to_entry();
    let ticket = stage_next(
        &mut view,
        &net,
        build_route_image(NEXT_ROUTE, FRAME_OUTPUT_HOLD),
    );
    assert!(view.to_entry() == app1 && view.history().peek(-1).is_none());
    assert!(view.needs_staged_frame());
    assert!(!run_staged_frame(&mut view, FRAME_AT_US));
    assert_eq!(sent.collect().claims[0].0, ticket);
    assert_eq!(view.find_commit_at_us(), Some(FRAME_AT_US + 100_000));
    let page = CallResult {
        body: b"page".to_vec(),
        ..CallResult::default()
    };
    assert!(view.finish_call(ticket, page));
    assert!(view.needs_staged_frame());
    assert!(!run_staged_frame(&mut view, FRAME_AT_US + 1000));
    assert!(view.to_entry() == app1);
    assert_eq!(view.commit_staged(), Some(0));
    assert!(
        view.history()
            .peek(-1)
            .is_some_and(|entry| entry.address == app1.address)
    );
    assert_eq!(
        view.get_guest().map(|guest| guest.route.as_str()),
        Some("/next")
    );
    assert!(view.has_unsolved_frame() && view.is_running());
}

// Catches an app2 whose frame 0 left its reply and still waits for its deadline, a fault of app2 that keeps app1 on screen,
// and a commit that drops the Console lines of app2
#[test]
fn an_app2_that_asks_another_route_or_faults_commits_at_once() {
    let (mut view, net, sent) = load_app1();
    let ticket = stage_next(
        &mut view,
        &net,
        build_route_image(b"/other", FRAME_OUTPUT_HOLD),
    );
    assert!(run_staged_frame(&mut view, FRAME_AT_US));
    assert_eq!(sent.collect().cancels, [ticket]);
    assert_eq!(view.commit_staged(), Some(0));
    let lines = view.console().lines();
    assert!(
        lines
            .back()
            .is_some_and(|line| line.text.contains("Query::fetch"))
    );

    let (mut view, net, _) = load_app1();
    stage_next(&mut view, &net, add_prefetch_record(&build_panic_image()));
    assert!(run_staged_frame(&mut view, FRAME_AT_US));
    assert_eq!(view.commit_staged(), Some(0));
    assert!(!view.is_running());
}

// Catches a hidden View or a screenshot that waits for app2 behind the View, and a new tab that drops the loading screen
// of the shell before app2 commits
#[test]
fn a_hidden_view_and_a_screenshot_replace_at_once_and_a_new_tab_keeps_its_loading_screen() {
    for (is_hidden, stages) in [(true, true), (false, false)] {
        let (mut view, _, _) = load_with_reply(build_route_image(ROUTE, 0), false);
        view.set_hidden(is_hidden);
        let (net, _) = build_recording_client();
        let mut pins = build_memory_pins();
        assert!(!view.start_load(build_next_request(), &net, &mut pins));
        let body = build_app_body(build_route_image(NEXT_ROUTE, FRAME_OUTPUT_HOLD), true);
        assert!(view.finish_load(Ok(Fetched::App(body)), &mut pins, stages));
        assert!(view.find_commit_at_us().is_none() && !view.needs_staged_frame());
    }
    let mut pins = build_memory_pins();
    let (net, _) = build_recording_client();
    let mut view = View::open_remote(parse_public_remote(), &net, &mut pins);
    let body = build_app_body(build_route_image(ROUTE, FRAME_OUTPUT_HOLD), true);
    assert!(!view.finish_load(Ok(Fetched::App(body)), &mut pins, true));
    assert!(view.is_loading() && view.get_guest().is_none());
    assert!(!run_staged_frame(&mut view, FRAME_AT_US));
    assert_eq!(view.commit_staged(), Some(0));
    assert!(view.is_running() && view.history().peek(-1).is_none());
}

// Catches a new load during the wait that leaves the reply running, and an app2 dropped after its claim whose calls stay
// open on the network thread
#[test]
fn a_new_load_during_the_wait_cancels_the_reply_before_the_claim_and_drops_app2_after_it() {
    for has_claimed in [false, true] {
        let (mut view, net, sent) = load_app1();
        let ticket = stage_next(
            &mut view,
            &net,
            build_route_image(NEXT_ROUTE, FRAME_OUTPUT_HOLD),
        );
        if has_claimed {
            run_staged_frame(&mut view, FRAME_AT_US);
        }
        sent.collect();
        view.start_load(build_next_request(), &net, &mut build_memory_pins());
        let requests = sent.collect();
        let cancels: &[u64] = if has_claimed { &[] } else { &[ticket] };
        assert_eq!(requests.cancels, cancels, "{has_claimed}");
        assert_eq!(
            requests.drops.len(),
            usize::from(has_claimed),
            "{has_claimed}"
        );
    }
}

// Catches a reply left running on the network thread after the instance of its load failed to start, and after its View
// was replaced before the first frame
#[test]
fn a_load_whose_instance_fails_or_whose_view_is_replaced_before_its_first_frame_stops_the_reply() {
    let (_, sent, ticket) = load_with_reply(vec![0; 64], true);
    assert_eq!(sent.collect().cancels, [ticket]);

    let (mut view, sent, ticket) = load_with_reply(build_route_image(ROUTE, 0), true);
    assert!(sent.collect().cancels.is_empty());
    let (net, _) = build_recording_client();
    let next = View::open_remote(parse_public_remote(), &net, &mut build_memory_pins());
    view.replace(next, HistoryWrite::Push);
    assert_eq!(sent.collect().cancels, [ticket]);
}

// Catches an instance that a load keeps whose reply goes to the frame of the old route, or that the first frame told
// of the new route does not claim
#[test]
fn a_load_that_keeps_the_instance_claims_in_its_first_frame_told_of_the_route() {
    let image = build_route_image(ROUTE, 0);
    let start = RemoteAddress::parse("nak://example.org/start").unwrap();
    let mut pins = build_memory_pins();
    let (net, sent) = build_recording_client();
    let mut view = View::open_remote(start, &net, &mut pins);
    assert!(view.finish_load(
        Ok(Fetched::App(build_app_body(image.clone(), false))),
        &mut pins,
        false
    ));
    for _ in 0..2 {
        view.render(FrameContext::default(), &mut FrameTimings::default());
        let calls = sent.collect().calls;
        let (ticket, _) = calls.last().expect("each frame sends its query");
        assert!(view.finish_call(*ticket, CallResult::default()));
    }
    let request = LoadRequest {
        remote: parse_public_remote(),
        write: HistoryWrite::Push,
        keeps_same_app: true,
        typed_host: None,
    };
    assert!(!view.start_load(request, &net, &mut pins));
    let ViewState::Running { .. } = view.state else {
        panic!("the guest runs while its load is out");
    };
    let ticket = view.pending_load.as_ref().unwrap().link.ticket;
    let kept = view.finish_load(
        Ok(Fetched::App(build_app_body(image, true))),
        &mut pins,
        false,
    );
    assert!(!kept, "the answer keeps the instance");
    view.render(FrameContext::default(), &mut FrameTimings::default());
    let requests = sent.collect();
    assert_eq!(requests.claims[0].0, ticket);
    assert!(requests.cancels.is_empty());
}

// Catches an app without the record whose first frame asks for its route without a word to its developer
#[test]
fn an_app_without_the_record_gets_one_console_line_when_its_first_frame_asks_for_its_route() {
    let image = build_requesting_frame_image(ROUTE, |path, heap| {
        vec![Sqe {
            path_ptr: path,
            path_len: ROUTE.len() as u32,
            recv_ptr: heap,
            ..build_request(OP_QUERY, 1)
        }]
    });
    let (mut view, _, _) = load_with_reply(image, false);
    view.render(FrameContext::default(), &mut FrameTimings::default());
    let lines = view.console().lines();
    assert_eq!(lines.len(), 1);
    assert!(lines[0].text.contains("prefetch_route = true"));
}

// Catches a deadline that commits app2 while its opening frame is out, which leaves an empty pane, and an opening frame
// that comes back past the deadline and waits for another frame
#[test]
fn the_deadline_waits_for_the_opening_frame_of_app2_and_commits_at_its_adoption() {
    let (mut view, net, _) = load_app1();
    stage_next(
        &mut view,
        &net,
        build_route_image(NEXT_ROUTE, FRAME_OUTPUT_HOLD),
    );
    let job = dispatch_staged_frame(&mut view, FRAME_AT_US);
    assert!(view.find_commit_at_us().is_none());
    assert!(adopt_staged_frame(&mut view, job, FRAME_AT_US + 200_000));
}

// Catches a Back to a staged app that leaves the offsets of its entry unarmed, since every frame of app2 was adopted
// before the commit
#[test]
fn a_back_to_a_staged_app_arms_the_offsets_of_its_entry_at_the_commit() {
    let (mut view, net, _) = load_app1();
    stage_next(
        &mut view,
        &net,
        build_route_image(NEXT_ROUTE, FRAME_OUTPUT_HOLD),
    );
    run_staged_frame(&mut view, FRAME_AT_US);
    assert!(view.commit_staged().is_some());
    let mut pins = build_memory_pins();
    let back = LoadRequest {
        remote: parse_public_remote(),
        write: HistoryWrite::Step(-1),
        keeps_same_app: false,
        typed_host: None,
    };
    assert!(!view.start_load(back, &net, &mut pins));
    let fetched = build_app_body(build_route_image(ROUTE, FRAME_OUTPUT_HOLD), true);
    assert!(!view.finish_load(Ok(Fetched::App(fetched)), &mut pins, true));
    run_staged_frame(&mut view, FRAME_AT_US);
    assert!(view.commit_staged().is_some());
    assert!(matches!(
        view.input.scrolls.target(),
        Some(ScrollTarget::Offsets(_))
    ));
}

// Catches a new tab behind app2 whose close stops the reply twice before the claim, and with `ERR_CANCELLED` after it
// where the drop of app2 stops it with `ERR_VIEW_CLOSED`
#[test]
fn a_new_tab_behind_app2_leaves_its_load_ticket_to_app2_when_it_closes() {
    for has_claimed in [false, true] {
        let mut pins = build_memory_pins();
        let (net, sent) = build_recording_client();
        let mut view = View::open_remote(parse_public_remote(), &net, &mut pins);
        let ViewState::Loading { ticket, .. } = view.state else {
            panic!("the View loads");
        };
        let body = build_app_body(build_route_image(ROUTE, FRAME_OUTPUT_HOLD), true);
        assert!(!view.finish_load(Ok(Fetched::App(body)), &mut pins, true));
        if has_claimed {
            run_staged_frame(&mut view, FRAME_AT_US);
        }
        sent.collect();
        view.cancel_loads(&net);
        drop(view);
        let requests = sent.collect();
        let cancels: &[u64] = if has_claimed { &[] } else { &[ticket] };
        assert_eq!(requests.cancels, cancels, "{has_claimed}");
        assert_eq!(
            requests.drops.len(),
            usize::from(has_claimed),
            "{has_claimed}"
        );
    }
}

// Catches a zoom or a change of the display scale between staged frames that leaves app2 at the old scale
#[test]
fn every_staged_frame_takes_the_scale_of_the_pane() {
    let (mut view, net, _) = load_app1();
    let ticket = stage_next(
        &mut view,
        &net,
        build_route_image(NEXT_ROUTE, FRAME_OUTPUT_HOLD),
    );
    run_staged_frame(&mut view, FRAME_AT_US);
    assert!(view.finish_call(ticket, CallResult::default()));
    let context = FrameContext {
        timestamp_us: FRAME_AT_US + 1000,
        scale_permille: 1500,
        ..FrameContext::default()
    };
    view.dispatch_staged_render(
        context,
        &HostEnvironment::default(),
        &SettingsState::default(),
        &mut DeterministicAtlas::default(),
    )
    .expect("app2 hands out a job");
    assert_eq!(view.get_staged().unwrap().scale_permille(), 1500);
}

// Catches a call that app2 queued behind the byte budget and that expires late, since the View on screen leaves out its
// deadline and its expiry
#[test]
fn a_waiting_call_of_app2_gives_its_deadline_to_the_view_and_expires_into_a_staged_frame() {
    let (mut view, net, _) = load_app1();
    stage_next(
        &mut view,
        &net,
        build_route_image(NEXT_ROUTE, FRAME_OUTPUT_HOLD),
    );
    run_staged_frame(&mut view, FRAME_AT_US);
    assert!(!view.needs_staged_frame());
    let staged = view.get_staged_mut().unwrap();
    let ViewSource::Guest(Guest {
        net: Some(guest_net),
        ..
    }) = &mut staged.source
    else {
        panic!("app2 runs a guest with a network origin");
    };
    let entry = SqeEntry {
        sqe: Sqe {
            recv_ptr: 1 << 20,
            ..build_request(OP_QUERY, 7)
        },
        path: b"/a",
        meta: b"",
        body: &mut Vec::new(),
    };
    let log = &mut RequestLog::default();
    let console = &mut ConsoleLog::default();
    guest_net
        .submit(entry, log, console, false, Instant::now())
        .unwrap();
    let deadline = view
        .find_waiting_call_deadline()
        .expect("the call of app2 waits");
    view.expire_waiting_calls(deadline + Duration::from_secs(1));
    assert!(view.needs_staged_frame());
}

// Catches a change of the theme or of the UTC offset during the wait that app2 does not receive
#[test]
fn a_change_of_the_environment_during_the_wait_reaches_app2() {
    let (mut view, net, _) = load_app1();
    stage_next(
        &mut view,
        &net,
        build_route_image(NEXT_ROUTE, FRAME_OUTPUT_HOLD),
    );
    run_staged_frame(&mut view, FRAME_AT_US);
    let environment = HostEnvironment {
        utc_offset_minutes: 120,
        ..HostEnvironment::default()
    };
    view.push_environment(&environment);
    let staged = view.get_staged().unwrap();
    assert!(staged.input.queue.has_waking_events());
}

/// The app at `PUBLIC_ADDRESS` with the slug of the root, whose route is `/app`.
fn load_with_reply(image: Vec<u8>, has_route_payload: bool) -> (View, SentCommands, u64) {
    let mut pins = build_memory_pins();
    let (net, sent) = build_recording_client();
    let mut view = View::open_remote(parse_public_remote(), &net, &mut pins);
    let ViewState::Loading { ticket, .. } = view.state else {
        panic!("the View loads");
    };
    let fetched = build_app_body(image, has_route_payload);
    assert!(view.finish_load(Ok(Fetched::App(fetched)), &mut pins, false));
    (view, sent, ticket)
}

fn build_app_body(image: Vec<u8>, has_route_payload: bool) -> FetchedBody {
    let publisher = PublisherIdentity::unrotated(nak_pack::derive_pubkey(&TEST_KEY));
    FetchedBody {
        has_route_payload,
        was_tcp: false,
        ..build_fetched_image(image, publisher, "")
    }
}

/// A guest with the record whose every frame asks for `path` and writes `output_flags`.
fn build_route_image(path: &[u8], output_flags: u32) -> Vec<u8> {
    let image = build_flagged_requesting_frame_image(path, output_flags, |at, heap| {
        vec![Sqe {
            path_ptr: at,
            path_len: path.len() as u32,
            recv_ptr: heap,
            ..build_request(OP_QUERY, 1)
        }]
    });
    add_prefetch_record(&image)
}

/// App1 at `PUBLIC_ADDRESS`, a guest of the record whose frames ask for its route, and the client of its loads.
fn load_app1() -> (View, NetClient, SentCommands) {
    let mut pins = build_memory_pins();
    let (net, sent) = build_recording_client();
    let mut view = View::open_remote(parse_public_remote(), &net, &mut pins);
    let fetched = build_app_body(build_route_image(ROUTE, 0), false);
    assert!(view.finish_load(Ok(Fetched::App(fetched)), &mut pins, false));
    (view, net, sent)
}

/// Starts the load of `NEXT_ADDRESS` and stages its answer of `image` with a route reply, and returns the ticket.
fn stage_next(view: &mut View, net: &NetClient, image: Vec<u8>) -> u64 {
    let mut pins = build_memory_pins();
    assert!(!view.start_load(build_next_request(), net, &mut pins));
    let ticket = view.pending_load.as_ref().unwrap().link.ticket;
    let fetched = build_app_body(image, true);
    assert!(!view.finish_load(Ok(Fetched::App(fetched)), &mut pins, true));
    ticket
}

fn build_next_request() -> LoadRequest {
    LoadRequest {
        remote: RemoteAddress::parse(NEXT_ADDRESS).unwrap(),
        write: HistoryWrite::Push,
        keeps_same_app: false,
        typed_host: None,
    }
}

/// Runs a frame of app2 as a worker runs it, and returns whether app2 commits.
fn run_staged_frame(view: &mut View, timestamp_us: u64) -> bool {
    let job = dispatch_staged_frame(view, timestamp_us);
    adopt_staged_frame(view, job, timestamp_us)
}

fn dispatch_staged_frame(view: &mut View, timestamp_us: u64) -> RenderJob {
    let context = FrameContext {
        timestamp_us,
        scale_permille: 1000,
        ..FrameContext::default()
    };
    view.dispatch_staged_render(
        context,
        &HostEnvironment::default(),
        &SettingsState::default(),
        &mut DeterministicAtlas::default(),
    )
    .expect("app2 hands out a job")
}

fn adopt_staged_frame(view: &mut View, job: RenderJob, now_us: u64) -> bool {
    let job = view.get_staged_mut().unwrap().run_inline_job(job);
    view.adopt_staged_render(job, None, now_us)
}
