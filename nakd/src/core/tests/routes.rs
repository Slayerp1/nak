use std::borrow::Cow;
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::AtomicUsize;
use std::time::Duration;

use nak_abi::wire::{
    MAX_SQE_RECV_LEN, MAX_SQE_SEND_BYTES_PER_FRAME, OUTCOME_APP_ERROR, TRANSPORT_ERR_OVERSIZED,
    TRANSPORT_ERR_PROTOCOL_ERROR, TRANSPORT_ERR_UPSTREAM_UNAVAILABLE, WIRE_OP_STREAM,
};

use super::memory::{
    count_parked_bodies, fill_memory_of_another_ip, send_tcp_upload, take_busy_lines,
};
use super::*;
use crate::limits::{BODY_TIMEOUT, REJECTION_SUMMARY_INTERVAL};
use crate::router::{AppError, Reply as RouteReply};
use crate::startup::{
    DEFAULT_MAX_CONNECTIONS, DEFAULT_MAX_CONNECTIONS_PER_IP, DEFAULT_MAX_MEMORY_MIB, ServerSizing,
};
use crate::stream::StreamWriter;
use crate::test_support::NOW;

#[test]
fn an_early_stream_without_its_flag_closes_and_a_flagged_stream_after_the_handshake_is_served() {
    let mut harness = Harness::new();
    let config = build_client_quic_config(None, Arc::new(SystemClock)).unwrap();
    let list = build_request(WIRE_OP_LIST_APPS, b"", b"", b"", 0);
    let mut warm = harness.connect_quic(config.clone());
    assert!(matches!(
        harness.ask_quic(&mut warm, &list),
        Reply::Bytes(_)
    ));

    let mut early = harness.start_quic(config.clone());
    assert!(early.connection.has_0rtt());
    let stream = early.write(&list, true);
    harness.pump_quic(&mut early);
    assert_eq!(early.read(stream), Reply::Closed);

    let mut late = harness.connect_quic(config);
    assert!(matches!(
        harness.ask_quic(&mut late, &mark_early(list)),
        Reply::Bytes(_)
    ));
}

#[test]
fn a_router_query_in_0rtt_answers_at_once_and_a_retry_repeats_once_on_1rtt() {
    let router = Router::new()
        .query("/feed", |_| Ok(RouteReply::text("feed")))
        .query("/me", |req| {
            Ok(if req.is_0rtt() {
                RouteReply::retry_1rtt()
            } else {
                RouteReply::text("me")
            })
        })
        .query("/stray", |_| Ok(RouteReply::retry_1rtt()));
    let mut harness = Harness::with_router(ServerLimits::default(), router);
    let config = build_client_quic_config(None, Arc::new(SystemClock)).unwrap();
    let feed = build_request(WIRE_OP_QUERY, b"", b"/feed", b"", 0);
    let me = build_request(WIRE_OP_QUERY, b"", b"/me", b"", 0);

    let mut warm = harness.connect_quic(config.clone());
    assert_eq!(
        harness.ask_quic(
            &mut warm,
            &build_request(WIRE_OP_QUERY, b"", b"/stray", b"", 0)
        ),
        Reply::Bytes(build_gateway_error(TRANSPORT_ERR_PROTOCOL_ERROR))
    );

    let mut early = harness.start_quic(config);
    assert!(early.connection.has_0rtt());
    let feed_stream = early.write(&mark_early(feed), true);
    let me_stream = early.write(&mark_early(me.clone()), true);
    harness.pump_quic(&mut early);
    assert!(early.connection.accepted_0rtt());
    assert_eq!(
        early.read(feed_stream),
        Reply::Bytes(build_reply(OUTCOME_OK, CONTENT_UTF8, 0, b"feed"))
    );
    assert_eq!(
        early.read(me_stream),
        Reply::Bytes(build_reply(OUTCOME_RETRY_1RTT, 0, 0, b""))
    );
    assert!(!early.connection.is_handshaking());
    assert_eq!(
        harness.ask_quic(&mut early, &me),
        Reply::Bytes(build_reply(OUTCOME_OK, CONTENT_UTF8, 0, b"me"))
    );
}

#[test]
fn a_16_mib_action_reaches_its_handler_whole_before_the_fin_over_quic_and_tcp() {
    let body: Bytes = (0..MAX_SQE_SEND_BYTES_PER_FRAME)
        .map(|index| (index % 251) as u8)
        .collect::<Vec<u8>>()
        .into();
    let expected = body.clone();
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = calls.clone();
    let router = Router::new().action("/upload", move |req| {
        counted.fetch_add(1, Ordering::SeqCst);
        if *req.body() == expected {
            Ok(RouteReply::text("whole"))
        } else {
            Err(AppError::new(1))
        }
    });
    let mut harness = Harness::with_router(ServerLimits::default(), router);
    let request = build_upload(WIRE_OP_ACTION, b"/upload", &body);
    let whole = Reply::Bytes(build_reply(OUTCOME_OK, CONTENT_UTF8, 0, b"whole"));

    let mut quic =
        harness.connect_quic(build_client_quic_config(None, Arc::new(SystemClock)).unwrap());
    let stream = harness.send_quic(&mut quic, &request, false);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(quic.read(stream), whole);
    quic.connection.send_stream(stream).finish().unwrap();
    harness.pump_quic(&mut quic);
    assert!(harness.core.quic[&quic.handle].exchanges.is_empty());

    let mut tcp = harness.connect_tcp();
    let head_len = request.len() - body.len();
    let stream = tcp
        .link
        .mux_mut()
        .open_stream(request[..head_len].to_vec(), MUX_FILE_INITIAL_CREDIT, false)
        .unwrap();
    tcp.link.mux_mut().send_data(stream, body, false);
    assert_eq!(harness.read_tcp_reply(&mut tcp, stream), whole);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    tcp.link.mux_mut().send_data(stream, Bytes::new(), true);
    harness.push_tcp(&mut tcp);
    assert!(harness.core.tcp[&tcp.id].exchanges.is_empty());
}

#[test]
fn a_short_fin_closes_before_the_handler_runs_and_a_byte_past_the_body_closes_after_it() {
    let calls = Arc::new(AtomicUsize::new(0));
    let mut harness = Harness::with_router(ServerLimits::default(), build_counted_post(&calls));
    let short = [
        build_request(WIRE_OP_ACTION, b"", b"/post", b"", 10),
        b"abc".to_vec(),
    ]
    .concat();
    for transport in [Transport::Quic, Transport::Tcp] {
        assert_eq!(
            harness.ask(transport, &short),
            Reply::Closed,
            "{transport:?}"
        );
    }
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    let mut client =
        harness.connect_quic(build_client_quic_config(None, Arc::new(SystemClock)).unwrap());
    let stream = client.write(&build_upload(WIRE_OP_ACTION, b"/post", b"abc"), false);
    harness.pump_quic(&mut client);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    harness.write_quic(&mut client, stream, b"d", true);
    assert_eq!(client.read(stream), Reply::Closed);
}

#[test]
fn a_body_past_the_cap_gets_oversized_with_a_stop_and_its_handler_does_not_run() {
    let calls = Arc::new(AtomicUsize::new(0));
    let mut harness = Harness::with_router(
        ServerLimits {
            max_memory_bytes: 8 << 20,
            ..ServerLimits::default()
        },
        build_counted_post(&calls),
    );
    let head = build_request(
        WIRE_OP_ACTION,
        b"",
        b"/post",
        b"",
        MAX_SQE_SEND_BYTES_PER_FRAME,
    );
    let oversized = Reply::Bytes(build_gateway_error(TRANSPORT_ERR_OVERSIZED));

    let mut quic =
        harness.connect_quic(build_client_quic_config(None, Arc::new(SystemClock)).unwrap());
    let stream = quic.write(&[head.clone(), b"abc".to_vec()].concat(), false);
    harness.pump_quic(&mut quic);
    let mut stopped = None;
    while let Some(event) = quic.connection.poll() {
        if let Event::Stream(StreamEvent::Stopped { error_code, .. }) = event {
            stopped = Some(error_code);
        }
    }
    assert_eq!(stopped, Some(VarInt::from_u32(ERR_BODY_IGNORED)));
    assert_eq!(quic.read(stream), oversized);

    let mut tcp = harness.connect_tcp();
    let stream = tcp
        .link
        .mux_mut()
        .open_stream(head, MUX_FILE_INITIAL_CREDIT, false)
        .unwrap();
    tcp.link
        .mux_mut()
        .send_data(stream, Bytes::from_static(b"abc"), false);
    let events = harness.pump_tcp(&mut tcp);
    assert!(events.contains(&MuxEvent::Stopped {
        stream_id: stream,
        code: ERR_BODY_IGNORED
    }));
    assert!(events.contains(&MuxEvent::Headers {
        stream_id: stream,
        payload: build_gateway_error(TRANSPORT_ERR_OVERSIZED)
    }));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[test]
fn partial_bodies_at_the_global_cap_leave_an_honest_upload_able_to_finish() {
    let calls = Arc::new(AtomicUsize::new(0));
    let mut harness = Harness::with_router(
        ServerLimits {
            max_memory_bytes: 2 << 20,
            ..ServerLimits::default()
        },
        build_counted_post(&calls),
    );
    harness
        .dir
        .write("big.bin", &vec![0x42u8; 4 * STATIC_CHUNK_SIZE]);
    let config = build_client_quic_config(None, Arc::new(SystemClock)).unwrap();
    let mut partial = harness.connect_quic_at(config.clone(), ipv4_client(1, 51_100));
    let partial_head = build_request(WIRE_OP_ACTION, b"", b"/post", b"", 1 << 20);
    partial.write(&[partial_head, vec![0; 10_000]].concat(), false);
    harness.pump_quic(&mut partial);

    let mut honest = harness.connect_quic_at(config, ipv4_client(2, 51_101));
    let body = vec![9u8; 900 * 1024];
    let honest_head = build_request(WIRE_OP_ACTION, b"", b"/post", b"", body.len() as u32);
    let stream = honest.write(&honest_head, false);
    harness.pump_quic(&mut honest);

    let mut filler = harness.connect_tcp_at(ipv4_client(3, 51_102)).unwrap();
    for _ in 0..2 {
        filler
            .link
            .mux_mut()
            .open_stream(
                build_request(WIRE_OP_QUERY, b"", b"/big.bin", b"", 0),
                0,
                true,
            )
            .unwrap();
    }
    harness.pump_tcp(&mut filler);
    assert!(harness.core.shared().is_over_memory_cap());

    harness.write_quic(&mut honest, stream, &body, true);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        honest.read(stream),
        Reply::Bytes(build_reply(OUTCOME_OK, CONTENT_UTF8, 0, b"ok"))
    );
}

#[test]
fn a_stalled_body_closes_its_connection_sixty_seconds_after_its_last_byte() {
    let calls = Arc::new(AtomicUsize::new(0));
    let mut harness = Harness::with_router(ServerLimits::default(), build_counted_post(&calls));
    let mut client =
        harness.connect_quic(build_client_quic_config(None, Arc::new(SystemClock)).unwrap());
    let head = build_request(WIRE_OP_ACTION, b"", b"/post", b"", 1000);
    let stream = client.write(&[head, vec![0; 10]].concat(), false);
    harness.pump_quic(&mut client);
    let start = harness.now;

    // Pings keep the connection busy, and the body deadline moves with each body byte that arrives
    for (at, has_byte) in [
        (20, false),
        (40, true),
        (60, false),
        (80, false),
        (99, false),
    ] {
        harness.now = start + Duration::from_secs(at);
        if has_byte {
            harness.write_quic(&mut client, stream, &[0], false);
        }
        client.connection.ping();
        client.connection.handle_timeout(harness.now);
        harness.core.handle_timeout(harness.now);
        harness.pump_quic(&mut client);
        assert!(
            !harness.core.quic[&client.handle].connection.is_closed(),
            "{at} s"
        );
    }
    harness.now = start + Duration::from_secs(40) + BODY_TIMEOUT;
    harness.core.handle_timeout(harness.now);
    assert!(harness.core.quic[&client.handle].connection.is_closed());
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[test]
fn a_reset_in_the_middle_of_a_body_frees_its_reservation_and_its_stream_slot_with_the_connection_open()
 {
    let calls = Arc::new(AtomicUsize::new(0));
    let mut harness = Harness::with_router(ServerLimits::default(), build_counted_post(&calls));
    let head = build_request(WIRE_OP_ACTION, b"", b"/post", b"", 1 << 20);
    let ok = Reply::Bytes(build_reply(OUTCOME_OK, CONTENT_UTF8, 0, b"ok"));

    let mut quic =
        harness.connect_quic(build_client_quic_config(None, Arc::new(SystemClock)).unwrap());
    let stream = quic.write(&[head.clone(), vec![0; 10]].concat(), false);
    harness.pump_quic(&mut quic);
    assert!(harness.core.shared().waiting_request_bytes() >= 1 << 20);
    quic.connection
        .send_stream(stream)
        .reset(VarInt::from_u32(ERR_CANCELLED))
        .unwrap();
    harness.pump_quic(&mut quic);
    assert!(
        !harness.core.quic[&quic.handle]
            .exchanges
            .contains_key(&stream)
    );
    assert_eq!(harness.core.shared().waiting_request_bytes(), 0);
    assert!(harness.core.shared().memory_used() < STATIC_CHUNK_SIZE);
    assert_eq!(
        harness.ask_quic(&mut quic, &build_upload(WIRE_OP_ACTION, b"/post", b"abc")),
        ok
    );

    let mut tcp = harness.connect_tcp();
    let stream = tcp
        .link
        .mux_mut()
        .open_stream(head, MUX_FILE_INITIAL_CREDIT, false)
        .unwrap();
    tcp.link
        .mux_mut()
        .send_data(stream, Bytes::from(vec![0; 10]), false);
    harness.pump_tcp(&mut tcp);
    assert!(harness.core.shared().waiting_request_bytes() >= 1 << 20);
    tcp.link.mux_mut().reset_send(stream, ERR_CANCELLED);
    harness.pump_tcp(&mut tcp);
    let peer = &harness.core.tcp[&tcp.id];
    assert!(peer.exchanges.is_empty());
    assert_eq!(peer.link.mux().active_streams(), 0);
    assert_eq!(harness.core.shared().waiting_request_bytes(), 0);
    let next = tcp
        .link
        .mux_mut()
        .open_stream(
            build_upload(WIRE_OP_ACTION, b"/post", b"abc"),
            MUX_FILE_INITIAL_CREDIT,
            true,
        )
        .unwrap();
    assert_eq!(harness.read_tcp_reply(&mut tcp, next), ok);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[test]
fn a_stop_in_the_middle_of_a_body_stops_its_receive_half_and_frees_its_reservation_and_its_exchange()
 {
    let calls = Arc::new(AtomicUsize::new(0));
    let mut harness = Harness::with_router(ServerLimits::default(), build_counted_post(&calls));
    let head = build_request(WIRE_OP_ACTION, b"", b"/post", b"", 1 << 20);

    let mut quic =
        harness.connect_quic(build_client_quic_config(None, Arc::new(SystemClock)).unwrap());
    let stream = quic.write(&[head.clone(), vec![0; 10]].concat(), false);
    harness.pump_quic(&mut quic);
    assert!(harness.core.shared().waiting_request_bytes() >= 1 << 20);
    quic.connection
        .recv_stream(stream)
        .stop(VarInt::from_u32(ERR_CANCELLED))
        .unwrap();
    harness.pump_quic(&mut quic);
    assert!(
        !harness.core.quic[&quic.handle]
            .exchanges
            .contains_key(&stream)
    );
    assert_eq!(
        quic.connection.send_stream(stream).stopped(),
        Ok(Some(VarInt::from_u32(ERR_BODY_IGNORED)))
    );
    assert_eq!(harness.core.shared().waiting_request_bytes(), 0);
    assert!(harness.core.shared().memory_used() < STATIC_CHUNK_SIZE);

    let mut tcp = harness.connect_tcp();
    let stream = tcp
        .link
        .mux_mut()
        .open_stream(head, MUX_FILE_INITIAL_CREDIT, false)
        .unwrap();
    tcp.link
        .mux_mut()
        .send_data(stream, Bytes::from(vec![0; 10]), false);
    harness.pump_tcp(&mut tcp);
    assert!(harness.core.shared().waiting_request_bytes() >= 1 << 20);
    tcp.link.mux_mut().stop_recv(stream, ERR_CANCELLED);
    let events = harness.pump_tcp(&mut tcp);
    assert!(events.contains(&MuxEvent::Stopped {
        stream_id: stream,
        code: ERR_BODY_IGNORED
    }));
    assert!(harness.core.tcp[&tcp.id].exchanges.is_empty());
    assert_eq!(harness.core.shared().waiting_request_bytes(), 0);
    tcp.link.mux_mut().reset_send(stream, ERR_BODY_IGNORED);
    harness.pump_tcp(&mut tcp);
    assert_eq!(harness.core.tcp[&tcp.id].link.mux().active_streams(), 0);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[test]
fn the_matcher_ranks_static_then_named_then_rest_segments_and_a_query_without_a_route_reads_a_file()
{
    let router = Router::new()
        .query("/posts/:id", |req| {
            Ok(RouteReply::text(format!(
                "post {}",
                req.param("id").unwrap()
            )))
        })
        .query("/posts/new", |_| Ok(RouteReply::text("new")))
        .query("/posts/*rest", |req| {
            Ok(RouteReply::text(format!(
                "rest {}",
                req.param("rest").unwrap()
            )))
        })
        .query("/:page", |req| {
            Ok(RouteReply::text(format!(
                "page {}",
                req.param("page").unwrap()
            )))
        })
        .query("/search", |req| {
            let kinds = [req.query_param("q"), req.query_param("plain")].map(|value| match value {
                Some(Cow::Owned(text)) => format!("decoded {text}"),
                Some(Cow::Borrowed(text)) => format!("borrowed {text}"),
                None => "absent".to_owned(),
            });
            Ok(RouteReply::text(kinds.join(", ")))
        })
        .action("/posts/:id", |_| Ok(RouteReply::text("updated")));
    let mut harness = Harness::with_router(ServerLimits::default(), router);
    std::fs::create_dir_all(harness.dir.path().join("media")).unwrap();
    std::fs::write(harness.dir.path().join("media/a.txt"), b"file").unwrap();
    let text = |body: &str| Reply::Bytes(build_reply(OUTCOME_OK, CONTENT_UTF8, 0, body.as_bytes()));
    let not_found = Reply::Bytes(build_gateway_error(TRANSPORT_ERR_NOT_FOUND));
    let rows: [(u8, &[u8], Reply); 11] = [
        (WIRE_OP_QUERY, b"/posts/new", text("new")),
        (WIRE_OP_QUERY, b"/posts/7", text("post 7")),
        (WIRE_OP_QUERY, b"/posts/a%20b", text("post a b")),
        (WIRE_OP_QUERY, b"/posts/7/comments", text("rest 7/comments")),
        (WIRE_OP_QUERY, b"/about", text("page about")),
        (
            WIRE_OP_QUERY,
            b"/search?q=a%20b&plain=yes",
            text("decoded a b, borrowed yes"),
        ),
        (WIRE_OP_QUERY, b"/", not_found.clone()),
        (
            WIRE_OP_QUERY,
            b"/media/a.txt",
            Reply::Bytes(build_unary_ok(b"file")),
        ),
        (WIRE_OP_ACTION, b"/posts/7", text("updated")),
        (WIRE_OP_ACTION, b"/search", not_found.clone()),
        (WIRE_OP_ACTION, b"/missing/route", not_found),
    ];
    for (op, path, reply) in rows {
        let request = build_request(op, b"", path, b"", 0);
        assert_eq!(
            harness.ask(Transport::Quic, &request),
            reply,
            "{op} {}",
            String::from_utf8_lossy(path)
        );
    }
}

#[test]
fn the_startup_refuses_a_router_that_the_folder_or_its_shape_cannot_serve() {
    let keys = TempDir::create("router-keys");
    let key = keys.write("publisher.key", &PUBLISHER_KEY);
    let bare = TempDir::create("router-bare");
    bare.write("hello.nak", &build_image(&PUBLISHER_KEY, None));
    let full = TempDir::create("router-full");
    full.write("index.nak", &build_image(&PUBLISHER_KEY, None));
    full.write("hello.nak", &build_image(&PUBLISHER_KEY, None));
    let single = TempDir::create("router-single");
    let file = single.write("site.nak", &build_image(&PUBLISHER_KEY, None));
    let prepare = |target: &Path| {
        let options = ServeOptions {
            target: target.to_owned(),
            binds: vec![SERVER.ip()],
            port: Some(0),
            keys: KeyFiles::Publisher(key.clone()),
            limits: ServerLimits::default(),
            upstreams: Vec::new(),
        };
        Site::prepare(&options, SystemClock.unix_secs().unwrap()).unwrap()
    };
    let (bare, full, single) = (prepare(bare.path()), prepare(full.path()), prepare(&file));
    let route = |router: Router| router.query("/x", |_| Ok(RouteReply::text("x")));
    let rows = [
        (&bare, route(Router::new()), "need index.nak"),
        (
            &full,
            Router::new().app("", route(Router::new())),
            ".app(\"\", ..)",
        ),
        (
            &full,
            Router::new().query("/a//b", |_| Ok(RouteReply::text("x"))),
            "an empty segment",
        ),
        (
            &full,
            Router::new().query("/*rest/x", |_| Ok(RouteReply::text("x"))),
            "before its last segment",
        ),
        (
            &full,
            Router::new().query("x", |_| Ok(RouteReply::text("x"))),
            "start with '/'",
        ),
        (
            &full,
            Router::new().app("chat", route(Router::new())),
            "need chat.nak",
        ),
        (
            &single,
            Router::new().app("site", route(Router::new())),
            "site.nak is served as the root app",
        ),
        (
            &full,
            Router::new().app("hello", route(Router::new()).router_workers(2)),
            "belongs on the top Router",
        ),
        (
            &full,
            Router::new()
                .app("hello", route(Router::new()))
                .app("hello", route(Router::new())),
            "mounted twice",
        ),
        (&full, route(Router::new()).router_workers(0), "at least 1"),
    ];
    for (site, router, fragment) in rows {
        let error = router
            .check(&site.catalog, site.single_file.as_deref())
            .unwrap_err();
        assert!(error.contains(fragment), "{error}");
    }
    let served = route(Router::new()).app("hello", route(Router::new()));
    assert_eq!(served.check(&full.catalog, None), Ok(()));
    let refused = crate::io_loop::Server::start(&bare, route(Router::new()));
    assert!(
        refused
            .err()
            .is_some_and(|error| error.contains("index.nak"))
    );
}

#[test]
fn a_reply_or_an_app_error_past_the_largest_body_answers_oversized_and_an_app_error_keeps_its_code()
{
    let too_large = MAX_SQE_RECV_LEN as usize + 1;
    let router = Router::new()
        .query("/big", move |_| Ok(RouteReply::bytes(vec![0u8; too_large])))
        .query("/big-error", move |_| {
            Err(AppError::new(4).with_body(CONTENT_BYTES, vec![0u8; too_large]))
        })
        .query("/missing", |_| {
            Err(AppError::new(404).with_body(CONTENT_UTF8, "no such post"))
        })
        .query("/made", |_| Ok(RouteReply::text("made").with_code(201)));
    let mut harness = Harness::with_router(ServerLimits::default(), router);
    let oversized = Reply::Bytes(build_gateway_error(TRANSPORT_ERR_OVERSIZED));
    let rows: [(&[u8], Reply); 4] = [
        (b"/big", oversized.clone()),
        (b"/big-error", oversized),
        (
            b"/missing",
            Reply::Bytes(build_reply(
                OUTCOME_APP_ERROR,
                CONTENT_UTF8,
                404,
                b"no such post",
            )),
        ),
        (
            b"/made",
            Reply::Bytes(build_reply(OUTCOME_OK, CONTENT_UTF8, 201, b"made")),
        ),
    ];
    for (path, reply) in rows {
        let request = build_request(WIRE_OP_QUERY, b"", path, b"", 0);
        assert_eq!(harness.ask(Transport::Quic, &request), reply);
    }
}

#[test]
fn an_ip_at_its_share_of_router_jobs_waits_while_another_ip_passes() {
    let router = Router::new().query("/slow", |_| Ok(RouteReply::text("slow")));
    let mut harness = Harness::with_router(ServerLimits::default(), router);
    let config = build_client_quic_config(None, Arc::new(SystemClock)).unwrap();
    let query = build_request(WIRE_OP_QUERY, b"", b"/slow", b"", 0);
    harness.hold_jobs = true;
    let mut busy = harness.connect_quic_at(config.clone(), ipv4_client(10, 51_200));
    let busy_streams: Vec<StreamId> = (0..17).map(|_| busy.write(&query, true)).collect();
    harness.pump_quic(&mut busy);
    let cap = harness.core.jobs.pending.len();
    assert!(cap < busy_streams.len(), "{cap} jobs of one IP");
    assert!(holds_parked_ask(
        &harness.core.quic[&busy.handle].exchanges,
        Gate::Start
    ));

    let mut other = harness.connect_quic_at(config, ipv4_client(11, 51_201));
    let other_stream = other.write(&query, true);
    harness.pump_quic(&mut other);
    assert_eq!(harness.core.jobs.pending.len(), cap + 1);
    assert_eq!(harness.core.shared().router_jobs(), cap + 1);

    harness.hold_jobs = false;
    harness.pump_quic_clients(&mut [&mut busy, &mut other]);
    let slow = Reply::Bytes(build_reply(OUTCOME_OK, CONTENT_UTF8, 0, b"slow"));
    for stream in busy_streams {
        assert_eq!(busy.read(stream), slow);
    }
    assert_eq!(other.read(other_stream), slow);
}

#[test]
fn the_router_jobs_of_an_ip_follow_its_share_of_the_router_threads() {
    let rows = [
        IpJobCap {
            cores: 16,
            memory_mib: 512,
            connections_per_ip: DEFAULT_MAX_CONNECTIONS_PER_IP,
            jobs: 2,
        },
        IpJobCap {
            cores: 64,
            memory_mib: 128,
            connections_per_ip: DEFAULT_MAX_CONNECTIONS_PER_IP,
            jobs: 2,
        },
        IpJobCap {
            cores: 16,
            memory_mib: 4096,
            connections_per_ip: DEFAULT_MAX_CONNECTIONS_PER_IP,
            jobs: 2,
        },
        IpJobCap {
            cores: 16,
            memory_mib: 512,
            connections_per_ip: DEFAULT_MAX_CONNECTIONS,
            jobs: 16,
        },
        IpJobCap {
            cores: 16,
            memory_mib: 128,
            connections_per_ip: DEFAULT_MAX_CONNECTIONS,
            jobs: 16,
        },
        IpJobCap {
            cores: 2,
            memory_mib: 512,
            connections_per_ip: DEFAULT_MAX_CONNECTIONS_PER_IP,
            jobs: 1,
        },
    ];
    let router = Router::new().query("/q", |_| Ok(RouteReply::text("q")));
    for row in rows {
        let limits = ServerLimits {
            max_memory_bytes: row.memory_mib << 20,
            max_connections_per_ip: row.connections_per_ip,
            ..ServerLimits::default()
        };
        let workers = router.calculate_workers(row.cores);
        let sizing = ServerSizing::calculate(&limits, 1, 2, row.cores, None, workers, 0).unwrap();
        let shared = SharedLimits::new(limits, &sizing, NOW + 3600, NOW);
        assert_eq!(count_ip_router_jobs(&shared), row.jobs, "{row:?}");
    }
}

#[test]
fn a_second_job_of_16_mib_waits_on_the_memory_of_its_ip_while_its_count_leaves_a_slot() {
    let limits = ServerLimits {
        max_memory_bytes: 128 << 20,
        ..ServerLimits::default()
    };
    let router = Router::new().query("/q", |_| Ok(RouteReply::text("q")));
    let sizing =
        ServerSizing::calculate(&limits, 1, 2, 64, None, router.calculate_workers(64), 0).unwrap();
    let shared = SharedLimits::new(limits, &sizing, NOW + 3600, NOW);
    assert_eq!(count_ip_router_jobs(&shared), 2);
    let peer = shared.admit_tcp(IpKey::V4(7), Instant::now()).unwrap();
    let bound = MAX_SQE_RECV_LEN as usize;
    let first = shared.try_acquire_router_job(peer.ip_counters(), bound);
    assert!(
        first.is_ok(),
        "the first job of an idle IP passes on its share"
    );
    assert!(
        shared
            .try_acquire_router_job(peer.ip_counters(), bound)
            .is_err(),
        "the second job waits on the memory of its IP while its count leaves a slot"
    );
    drop(first);
    assert!(
        shared
            .try_acquire_router_job(peer.ip_counters(), bound)
            .is_ok()
    );
}

#[test]
fn an_ip_that_does_not_read_runs_its_cap_of_router_jobs_and_the_next_ones_wait_at_the_gate_until_it_reads()
 {
    let reply_len = MAX_SQE_RECV_LEN as usize;
    let router = Router::new().query("/big", move |_| Ok(RouteReply::bytes(vec![7u8; reply_len])));
    let limits = ServerLimits {
        max_memory_bytes: 128 << 20,
        ..ServerLimits::default()
    };
    let mut harness = Harness::with_router(limits, router);
    let ip_cap = harness.core.shared().rules().ip_cap;
    let cap = count_ip_router_jobs(harness.core.shared());
    let query = build_request(WIRE_OP_QUERY, b"", b"/big", b"", 0);
    let mut clients: Vec<TcpClient> = (0..2)
        .map(|port| {
            harness
                .connect_tcp_at(SocketAddr::new(CLIENT.ip(), 50_100 + port))
                .unwrap()
        })
        .collect();
    let streams: Vec<Vec<u32>> = clients
        .iter_mut()
        .map(|client| {
            (0..2)
                .map(|_| {
                    client
                        .link
                        .mux_mut()
                        .open_stream(query.clone(), 0, true)
                        .unwrap()
                })
                .collect()
        })
        .collect();
    harness.hold_jobs = true;
    for client in &mut clients {
        harness.pump_tcp(client);
    }
    let mut charged = 0;
    loop {
        // @INVARIANT The router threads take every job past the gate before the first reply is charged
        let jobs: Vec<_> = std::iter::from_fn(|| match harness.core.poll_job() {
            Some(Job::Router(job)) => job.start(),
            _ => None,
        })
        .collect();
        assert!(jobs.len() <= cap, "{} jobs past the gate", jobs.len());
        if jobs.is_empty() {
            break;
        }
        charged += jobs.len();
        let completions: Vec<_> = jobs
            .into_iter()
            .map(|job| job.run(harness.now, &harness.ready))
            .collect();
        for completion in completions {
            harness.core.handle_completion(completion, harness.now);
        }
        let used = harness.core.shared().memory_used();
        assert!(used < ip_cap + cap * reply_len, "{used} B");
    }
    assert!(charged < 4, "{charged} replies charged before a read");
    assert!(
        clients
            .iter()
            .any(|client| holds_parked_ask(&harness.core.tcp[&client.id].exchanges, Gate::Start))
    );

    harness.hold_jobs = false;
    for (client, streams) in clients.iter_mut().zip(&streams) {
        for &stream in streams {
            client
                .link
                .mux_mut()
                .grant_credit(stream, MUX_FILE_INITIAL_CREDIT);
        }
        let replies = harness.read_tcp_replies(client, streams);
        for stream in streams {
            assert_eq!(replies[stream].len(), RESPONSE_SIZE + reply_len);
        }
    }
}

#[test]
fn a_query_with_a_bound_of_half_the_cap_passes_alone_beside_an_upload_in_transit_and_a_16_mib_upload_passes_when_idle()
 {
    let bound = MAX_SQE_RECV_LEN as usize;
    let now = Instant::now();
    let limits = ServerLimits {
        max_memory_bytes: 30 << 20,
        ..ServerLimits::default()
    };
    let shared = SharedLimits::new(limits, &build_test_sizing(&limits), NOW + 3600, NOW);
    let uploader = shared.admit_tcp(IpKey::V4(1), now).unwrap();
    let querier = shared.admit_tcp(IpKey::V4(2), now).unwrap();
    let upload = uploader.try_reserve_body(24 + (15 << 20));
    assert!(upload.is_ok());
    let query = shared.try_acquire_router_job(querier.ip_counters(), bound);
    assert!(query.is_ok(), "a query of 0 B beside 15 MiB in transit");
    assert!(
        shared
            .try_acquire_router_job(uploader.ip_counters(), STATIC_CHUNK_SIZE)
            .is_err()
    );
    drop(query);
    assert!(
        shared
            .try_acquire_router_job(uploader.ip_counters(), STATIC_CHUNK_SIZE)
            .is_ok()
    );

    for memory_mib in [24, 128, 200] {
        let limits = ServerLimits {
            max_memory_bytes: memory_mib << 20,
            ..ServerLimits::default()
        };
        let shared = SharedLimits::new(limits, &build_test_sizing(&limits), NOW + 3600, NOW);
        let peer = shared.admit_tcp(IpKey::V4(3), now).unwrap();
        let upload = peer.try_reserve_body(24 + bound);
        assert!(upload.is_ok());
        assert!(
            shared
                .try_acquire_router_job(peer.ip_counters(), bound)
                .is_ok(),
            "an upload of 16 MiB at --max-memory {memory_mib}"
        );
    }
}

#[test]
fn the_first_large_reply_of_a_route_passes_the_cap_by_its_excess_once_and_the_next_job_reserves_its_bucket()
 {
    let reply_len = MAX_SQE_RECV_LEN as usize;
    let router = Router::new().query("/big", move |_| Ok(RouteReply::bytes(vec![7u8; reply_len])));
    let limits = ServerLimits {
        max_memory_bytes: 64 << 20,
        ..ServerLimits::default()
    };
    let mut harness = Harness::with_router(limits, router);
    let shared = harness.core.shared().clone();
    let cap = shared.rules().cap;
    let query = build_request(WIRE_OP_QUERY, b"", b"/big", b"", 0);
    let mut client = harness.connect_tcp();
    let mut filler = shared.admit_tcp(IpKey::V4(30), harness.now).unwrap();
    filler.sync_memory(cap - (1 << 20), 0);

    harness.hold_jobs = true;
    let first = open_held_stream(&mut harness, &mut client, &query);
    let Some(Job::Router(job)) = harness.core.poll_job() else {
        panic!("the first query passes at the smallest bound");
    };
    assert_eq!(shared.router_reserved_bytes(), STATIC_CHUNK_SIZE);
    let completion = job.start().unwrap().run(harness.now, &harness.ready);
    let used = shared.memory_used();
    assert!(
        used > cap && used < cap + reply_len - STATIC_CHUNK_SIZE,
        "{used} B beside a cap of {cap} B"
    );
    harness.core.handle_completion(completion, harness.now);
    harness.hold_jobs = false;
    let Reply::Bytes(reply) = harness.read_tcp_reply(&mut client, first) else {
        panic!("the first reply is sent");
    };
    assert_eq!(reply.len(), RESPONSE_SIZE + reply_len);

    harness.hold_jobs = true;
    let second = open_held_stream(&mut harness, &mut client, &query);
    assert!(harness.core.jobs.pending.is_empty());
    assert!(holds_parked_ask(
        &harness.core.tcp[&client.id].exchanges,
        Gate::Start
    ));
    filler.sync_memory(0, 0);
    harness.core.resume_memory_paused(harness.now);
    let Some(Job::Router(job)) = harness.core.poll_job() else {
        panic!("the second query passes once its bucket fits");
    };
    assert_eq!(shared.router_reserved_bytes(), reply_len);
    let before = shared.memory_used();
    let completion = job.start().unwrap().run(harness.now, &harness.ready);
    assert!(shared.memory_used() < before);
    harness.core.handle_completion(completion, harness.now);
    harness.hold_jobs = false;
    let Reply::Bytes(reply) = harness.read_tcp_reply(&mut client, second) else {
        panic!("the second reply is sent");
    };
    assert_eq!(reply.len(), RESPONSE_SIZE + reply_len);
}

#[test]
fn an_action_whose_reply_passes_its_reservation_runs_once() {
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = calls.clone();
    let reply_len = 1 << 20;
    let router = Router::new().action("/grow", move |_| {
        counted.fetch_add(1, Ordering::SeqCst);
        Ok(RouteReply::bytes(vec![9u8; reply_len]))
    });
    let mut harness = Harness::with_router(ServerLimits::default(), router);
    let upload = build_upload(WIRE_OP_ACTION, b"/grow", &[1u8; 64]);
    let Reply::Bytes(reply) = harness.ask(Transport::Tcp, &upload) else {
        panic!("the action is answered");
    };
    assert_eq!(reply.len(), RESPONSE_SIZE + reply_len);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[test]
fn a_stream_route_frees_its_reservation_when_its_closure_returns_and_an_app_error_counts_against_its_bound()
 {
    let large_error = 100 << 10;
    let writers: Arc<Mutex<Vec<StreamWriter>>> = Arc::default();
    let room = writers.clone();
    let router = Router::new()
        .stream("/room", CONTENT_BYTES, move |_, writer| {
            room.lock().unwrap().push(writer);
            Ok(())
        })
        .stream("/denied", CONTENT_BYTES, |_, _| {
            Err(AppError::new(7).with_body(CONTENT_UTF8, vec![b'd'; 1000]))
        })
        .stream("/refused", CONTENT_BYTES, move |_, _| {
            Err(AppError::new(8).with_body(CONTENT_UTF8, vec![b'r'; large_error]))
        });
    let mut harness = Harness::with_router(ServerLimits::default(), router);
    let shared = harness.core.shared().clone();
    let mut client = harness.connect_tcp();
    harness.hold_jobs = true;
    let open = build_request(WIRE_OP_STREAM, b"", b"/room", b"", 0);
    open_held_stream(&mut harness, &mut client, &open);
    let Some(Job::Router(job)) = harness.core.poll_job() else {
        panic!("the stream route passes its gate");
    };
    assert_eq!(shared.router_reserved_bytes(), STATIC_CHUNK_SIZE);
    let completion = job.start().unwrap().run(harness.now, &harness.ready);
    assert_eq!(writers.lock().unwrap().len(), 1);
    assert_eq!(
        (shared.router_reserved_bytes(), shared.router_jobs()),
        (0, 0)
    );
    harness.core.handle_completion(completion, harness.now);

    harness.hold_jobs = false;
    let denied = build_request(WIRE_OP_STREAM, b"", b"/denied", b"", 0);
    let stream = client
        .link
        .mux_mut()
        .open_stream(denied.clone(), MUX_FILE_INITIAL_CREDIT, true)
        .unwrap();
    assert_eq!(
        harness.read_tcp_reply(&mut client, stream),
        Reply::Bytes(build_reply(
            OUTCOME_APP_ERROR,
            CONTENT_UTF8,
            7,
            &[b'd'; 1000]
        ))
    );
    let refused = build_request(WIRE_OP_STREAM, b"", b"/refused", b"", 0);
    let stream = client
        .link
        .mux_mut()
        .open_stream(refused.clone(), MUX_FILE_INITIAL_CREDIT, true)
        .unwrap();
    assert_eq!(
        harness.read_tcp_reply(&mut client, stream),
        Reply::Bytes(build_reply(
            OUTCOME_APP_ERROR,
            CONTENT_UTF8,
            8,
            &vec![b'r'; large_error]
        ))
    );

    harness.hold_jobs = true;
    let small = open_held_stream(&mut harness, &mut client, &denied);
    assert_eq!(shared.router_reserved_bytes(), STATIC_CHUNK_SIZE);
    harness.hold_jobs = false;
    assert!(matches!(
        harness.read_tcp_reply(&mut client, small),
        Reply::Bytes(_)
    ));
    harness.hold_jobs = true;
    let large = open_held_stream(&mut harness, &mut client, &refused);
    assert_eq!(shared.router_reserved_bytes(), 128 << 10);
    harness.hold_jobs = false;
    assert!(matches!(
        harness.read_tcp_reply(&mut client, large),
        Reply::Bytes(_)
    ));
    assert_eq!(
        shared.run_housekeeping(harness.now, 0),
        ["reply bound of route STREAM /refused rose to 128 KiB"]
    );
    writers.lock().unwrap().clear();
}

#[test]
fn large_routes_reserve_half_of_the_cap_at_most_and_leave_the_other_half_to_transfers() {
    let bound = MAX_SQE_RECV_LEN as usize;
    let limits = ServerLimits {
        max_memory_bytes: 256 << 20,
        ..ServerLimits::default()
    };
    let sizing = ServerSizing::calculate(&limits, 1, 2, 16, None, 16, 0).unwrap();
    assert!(sizing.router_workers * bound >= limits.max_memory_bytes);
    let shared = SharedLimits::new(limits, &sizing, NOW + 3600, NOW);
    let now = Instant::now();
    let peers: Vec<_> = (0..sizing.router_workers as u32)
        .map(|host| shared.admit_tcp(IpKey::V4(host), now).unwrap())
        .collect();
    let jobs: Vec<_> = peers
        .iter()
        .filter_map(|peer| {
            shared
                .try_acquire_router_job(peer.ip_counters(), bound)
                .ok()
        })
        .collect();
    let cap = shared.rules().cap;
    assert_eq!(jobs.len(), cap / 2 / bound);
    assert_eq!(shared.router_reserved_bytes(), cap / 2);

    let reader = shared.admit_tcp(IpKey::V4(99), now).unwrap();
    assert!(shared.try_acquire_file(reader.ip_counters()).is_ok());
    let upload = shared.try_reserve_body(reader.ip_counters(), 64 + bound);
    assert!(upload.is_ok());
    assert!(shared.passes_memory_gates(reader.ip_counters()).is_ok());
}

#[test]
fn the_jobs_at_the_first_large_reply_of_a_route_follow_the_depth_of_the_pool_queue() {
    let reply_len = 1 << 20;
    let router = Router::new().query("/grow", move |_| {
        Ok(RouteReply::bytes(vec![5u8; reply_len]))
    });
    let limits = ServerLimits {
        max_memory_bytes: 32 << 20,
        ..ServerLimits::default()
    };
    let depth = build_test_sizing(&limits).max_router_jobs;
    let mut harness = Harness::with_router(limits, router);
    let shared = harness.core.shared().clone();
    let cap = shared.rules().cap;
    let query = build_request(WIRE_OP_QUERY, b"", b"/grow", b"", 0);
    let mut filler = shared.admit_tcp(IpKey::V4(30), harness.now).unwrap();
    filler.sync_memory(cap - (1 << 19), 0);

    harness.hold_jobs = true;
    let mut clients: Vec<(TcpClient, u32)> = (0..depth as u8 + 2)
        .map(|host| {
            let mut client = harness
                .connect_tcp_at(ipv4_client(40 + host, 50_300))
                .unwrap();
            let stream = open_held_stream(&mut harness, &mut client, &query);
            (client, stream)
        })
        .collect();
    let jobs: Vec<_> = std::iter::from_fn(|| match harness.core.poll_job() {
        Some(Job::Router(job)) => job.start(),
        _ => None,
    })
    .collect();
    assert_eq!(jobs.len(), depth);
    let completions: Vec<_> = jobs
        .into_iter()
        .map(|job| job.run(harness.now, &harness.ready))
        .collect();
    let used = shared.memory_used();
    assert!(
        used > cap && used <= cap + depth * (reply_len - STATIC_CHUNK_SIZE),
        "{used} B beside a cap of {cap} B"
    );
    for completion in completions {
        harness.core.handle_completion(completion, harness.now);
    }

    filler.sync_memory(0, 0);
    for (client, stream) in &mut clients[..depth] {
        let stream = *stream;
        let replies = harness.read_tcp_replies(client, &[stream]);
        assert_eq!(replies[&stream].len(), RESPONSE_SIZE + reply_len);
    }
    harness.core.resume_memory_paused(harness.now);
    let waiting = harness.core.jobs.pending.len();
    assert_eq!(waiting, clients.len() - depth);
    assert_eq!(shared.router_reserved_bytes(), waiting * reply_len);
    harness.hold_jobs = false;
    for (client, stream) in &mut clients[depth..] {
        let stream = *stream;
        let replies = harness.read_tcp_replies(client, &[stream]);
        assert_eq!(replies[&stream].len(), RESPONSE_SIZE + reply_len);
    }
}

#[test]
fn a_reply_past_the_bound_of_its_route_puts_one_line_in_the_next_summary_and_a_second_one_does_not()
{
    let reply_len = 600 << 10;
    let route = move |router: Router| {
        router.query("/items", move |_| {
            Ok(RouteReply::bytes(vec![3u8; reply_len]))
        })
    };
    let router = route(Router::new()).app("hello", route(Router::new()));
    let mut harness = Harness::with_router(ServerLimits::default(), router);
    let shared = harness.core.shared().clone();
    for slug in [b"".as_slice(), b"hello"] {
        let query = build_request(WIRE_OP_QUERY, slug, b"/items", b"", 0);
        let Reply::Bytes(reply) = harness.ask(Transport::Tcp, &query) else {
            panic!("the query is answered");
        };
        assert_eq!(reply.len(), RESPONSE_SIZE + reply_len);
    }
    assert_eq!(
        shared.run_housekeeping(harness.now, 0),
        [
            "reply bound of route QUERY /items rose to 1 MiB",
            "reply bound of route QUERY /items of app hello rose to 1 MiB",
        ]
    );
    let query = build_request(WIRE_OP_QUERY, b"", b"/items", b"", 0);
    let mut client = harness.connect_tcp();
    harness.hold_jobs = true;
    let stream = open_held_stream(&mut harness, &mut client, &query);
    assert_eq!(shared.router_reserved_bytes(), 1 << 20);
    harness.hold_jobs = false;
    let Reply::Bytes(reply) = harness.read_tcp_reply(&mut client, stream) else {
        panic!("the third query is answered");
    };
    assert_eq!(reply.len(), RESPONSE_SIZE + reply_len);
    assert!(
        shared
            .run_housekeeping(harness.now + REJECTION_SUMMARY_INTERVAL, 0)
            .is_empty()
    );
}

#[test]
fn small_handlers_run_on_every_router_thread_at_once_beside_a_file_and_an_upload_at_the_default_sizing()
 {
    let router = Router::new().query("/q", |_| Ok(RouteReply::text("q")));
    let workers = router.calculate_workers(16);
    for memory_mib in [256, DEFAULT_MAX_MEMORY_MIB] {
        let limits = ServerLimits {
            max_memory_bytes: memory_mib << 20,
            ..ServerLimits::default()
        };
        let sizing = ServerSizing::calculate(&limits, 1, 2, 16, None, workers, 0).unwrap();
        let shared = SharedLimits::new(limits, &sizing, NOW + 3600, NOW);
        let now = Instant::now();
        let peers: Vec<_> = (0..workers as u32)
            .map(|host| shared.admit_tcp(IpKey::V4(host), now).unwrap())
            .collect();
        let jobs: Vec<_> = peers
            .iter()
            .filter_map(|peer| {
                shared
                    .try_acquire_router_job(peer.ip_counters(), STATIC_CHUNK_SIZE)
                    .ok()
            })
            .collect();
        assert_eq!(jobs.len(), workers, "{memory_mib} MiB");

        let reader = shared.admit_tcp(IpKey::V4(99), now).unwrap();
        assert!(shared.try_acquire_file(reader.ip_counters()).is_ok());
        let upload = shared.try_reserve_body(reader.ip_counters(), 64 + MAX_SQE_RECV_LEN as usize);
        assert!(upload.is_ok());
    }
}

#[test]
fn a_stop_cancels_a_queued_job_and_frees_its_slot_at_once_and_waits_for_a_running_one() {
    let calls = Arc::new(AtomicUsize::new(0));
    let mut harness = Harness::with_router(ServerLimits::default(), build_counted_post(&calls));
    let mut client =
        harness.connect_quic(build_client_quic_config(None, Arc::new(SystemClock)).unwrap());
    let upload = build_upload(WIRE_OP_ACTION, b"/post", &vec![3u8; 100_000]);
    harness.hold_jobs = true;

    let queued = harness.send_quic(&mut client, &upload, true);
    client
        .connection
        .recv_stream(queued)
        .stop(VarInt::from_u32(ERR_CANCELLED))
        .unwrap();
    harness.pump_quic(&mut client);
    assert!(
        !harness.core.quic[&client.handle]
            .exchanges
            .contains_key(&queued)
    );
    assert!(harness.core.shared().memory_used() >= 100_000);
    let Some(Job::Router(job)) = harness.core.poll_job() else {
        panic!("the cancelled job stays queued");
    };
    assert!(job.start().is_none());
    assert!(harness.core.shared().memory_used() < 100_000);
    assert_eq!(harness.core.shared().router_jobs(), 0);

    let running = harness.send_quic(&mut client, &upload, true);
    let Some(Job::Router(job)) = harness.core.poll_job() else {
        panic!("the upload is a router job");
    };
    let started = job.start().unwrap();
    client
        .connection
        .recv_stream(running)
        .stop(VarInt::from_u32(ERR_CANCELLED))
        .unwrap();
    harness.pump_quic(&mut client);
    assert!(
        harness.core.quic[&client.handle]
            .exchanges
            .contains_key(&running)
    );
    let completion = started.run(harness.now, &harness.ready);
    harness.core.handle_completion(completion, harness.now);
    harness.pump_quic(&mut client);
    assert!(
        !harness.core.quic[&client.handle]
            .exchanges
            .contains_key(&running)
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[test]
fn a_panicking_handler_answers_upstream_unavailable_and_counts_once_in_the_summary_with_its_location()
 {
    let router = Router::new()
        .query("/boom", |_| -> Result<RouteReply, AppError> {
            panic!("boom on purpose")
        })
        .query("/ok", |_| Ok(RouteReply::text("ok")));
    let mut harness = Harness::with_router(ServerLimits::default(), router);
    let ask = |harness: &mut Harness, path: &[u8]| {
        harness.ask(
            Transport::Quic,
            &build_request(WIRE_OP_QUERY, b"", path, b"", 0),
        )
    };
    assert_eq!(
        ask(&mut harness, b"/boom"),
        Reply::Bytes(build_gateway_error(TRANSPORT_ERR_UPSTREAM_UNAVAILABLE))
    );
    assert_eq!(
        ask(&mut harness, b"/ok"),
        Reply::Bytes(build_reply(OUTCOME_OK, CONTENT_UTF8, 0, b"ok"))
    );
    let now_secs = SystemClock.unix_secs().unwrap();
    let lines = harness
        .core
        .shared()
        .run_housekeeping(harness.now + REJECTION_SUMMARY_INTERVAL, now_secs);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(
        lines[0].starts_with("handler panicked 1 time, last: boom on purpose at "),
        "{lines:?}"
    );
    assert!(lines[0].contains("routes.rs:"), "{lines:?}");
}

#[test]
fn a_third_body_without_room_on_one_connection_gets_busy_beside_two_parked_ones_and_counts_in_the_busy_line_on_both_transports()
 {
    let post = build_upload(WIRE_OP_ACTION, b"/post", &[4u8; 1024]);
    let head_len = post.len() - 1024;
    for transport in [Transport::Quic, Transport::Tcp] {
        let router = Router::new().action("/post", |_| Ok(RouteReply::text("post")));
        let mut harness = Harness::with_router(
            ServerLimits {
                max_memory_bytes: 256 * 1024,
                ..ServerLimits::default()
            },
            router,
        );
        let (third, filler) = match transport {
            Transport::Quic => {
                let config = build_client_quic_config(None, Arc::new(SystemClock)).unwrap();
                let mut client = harness.connect_quic(config);
                let filler = fill_memory_of_another_ip(&harness, 0);
                let posts: Vec<StreamId> = (0..3).map(|_| client.write(&post, true)).collect();
                harness.pump_quic(&mut client);
                (client.read(posts[2]), filler)
            }
            Transport::Tcp => {
                let mut client = harness.connect_tcp();
                let filler = fill_memory_of_another_ip(&harness, 0);
                let posts: Vec<u32> = (0..3)
                    .map(|_| send_tcp_upload(&mut client, &post, head_len, true))
                    .collect();
                (harness.read_tcp_reply(&mut client, posts[2]), filler)
            }
        };
        assert_eq!(
            third,
            Reply::Bytes(build_gateway_error(TRANSPORT_ERR_BUSY)),
            "{transport:?}"
        );
        assert_eq!(count_parked_bodies(&harness), 2, "{transport:?}");
        assert_eq!(
            take_busy_lines(&harness),
            ["returned Busy for 1 request (body=1)"],
            "{transport:?}"
        );
        drop(filler);
    }
}

fn build_counted_post(calls: &Arc<AtomicUsize>) -> Router {
    let counted = calls.clone();
    Router::new().action("/post", move |_| {
        counted.fetch_add(1, Ordering::SeqCst);
        Ok(RouteReply::text("ok"))
    })
}

fn open_held_stream(harness: &mut Harness, client: &mut TcpClient, request: &[u8]) -> u32 {
    let stream = client
        .link
        .mux_mut()
        .open_stream(request.to_vec(), MUX_FILE_INITIAL_CREDIT, true)
        .unwrap();
    harness.pump_tcp(client);
    stream
}

/// Counts the router job slots that one IP takes before its cap refuses the next, with the memory counter at zero.
fn count_ip_router_jobs(shared: &Arc<SharedLimits>) -> usize {
    let peer = shared.admit_tcp(IpKey::V4(7), Instant::now()).unwrap();
    std::iter::from_fn(|| {
        shared
            .try_acquire_router_job(peer.ip_counters(), STATIC_CHUNK_SIZE)
            .ok()
    })
    .collect::<Vec<_>>()
    .len()
}

#[derive(Debug)]
struct IpJobCap {
    cores: usize,
    memory_mib: usize,
    connections_per_ip: usize,
    jobs: usize,
}
