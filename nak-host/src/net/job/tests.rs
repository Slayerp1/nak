use quinn_proto::{Dir, Side, StreamId};
use sha2::{Digest, Sha256};

use nak_abi::ABI_VERSION;
use nak_abi::nak_file::NakHeader;
use nak_abi::wire::{OUTCOME_APP_ERROR, WIRE_OP_QUERY};

use super::*;
use crate::net::RemoteAddress;

#[test]
fn a_retry_answers_a_0rtt_request_once_and_fails_a_1rtt_request() {
    let stream = StreamKey::Quic(StreamId::new(Side::Client, Dir::Bi, 0));
    let retry = build_head(FLIGHT1_RETRY_1RTT, 0, b"", 0);
    let take = |is_early: bool, has_retried: bool| {
        let mut job = Job::new(1, JobKind::Load, "/", Instant::now());
        job.mark_sent(Sent { stream, is_early }, retry.len(), Instant::now());
        job.has_retried = has_retried;
        job.feed_bytes(&retry, Instant::now())
    };
    let mut early = Job::new(1, JobKind::Load, "/", Instant::now());
    early.mark_sent(Sent { stream, is_early: true }, retry.len(), Instant::now());
    assert!(matches!(early.feed_bytes(&retry, Instant::now()), JobProgress::Resend));
    assert_eq!(early.rx_bytes, retry.len());
    early.mark_sent(
        Sent {
            stream,
            is_early: false,
        },
        retry.len(),
        Instant::now(),
    );
    assert_eq!(early.rx_bytes, 0);
    assert!(
        matches!(take(true, true), JobProgress::Failed(LoadError::Protocol(_))),
        "0-RTT after a retry"
    );
    assert!(
        matches!(take(false, false), JobProgress::Failed(LoadError::Protocol(_))),
        "1-RTT"
    );

    let retry = ResponseHeader {
        outcome: OUTCOME_RETRY_1RTT,
        ..ResponseHeader::default()
    }
    .to_le_bytes();
    assert!(matches!(parse_symbols_head(&retry, true), HeadProgress::Resend));
    assert!(matches!(parse_symbols_head(&retry, false), HeadProgress::Failed(_)));
}

#[test]
fn an_image_reply_fails_on_a_status_a_slug_or_a_length_off_its_header() {
    let image = vec![7; 200];
    let len = image.len() as u32;
    let full = [build_head(FLIGHT1_NAK_FOLLOWS, 0, b"hello", len), image.clone()].concat();
    let mut job = start_job();
    let thirds: Vec<JobProgress> = full
        .chunks(full.len() / 3 + 1)
        .map(|chunk| job.feed_bytes(chunk, Instant::now()))
        .collect();
    assert!(matches!(thirds[..2], [JobProgress::Waiting, JobProgress::Waiting]));
    assert!(matches!(
        thirds[2],
        JobProgress::Done(Reply::Image { ref body, ref slug, .. }) if *body == image && slug == "hello"
    ));
    let mut partial_image = start_job();
    assert!(matches!(
        partial_image.feed_bytes(&full[..full.len() - 1], Instant::now()),
        JobProgress::Waiting
    ));
    assert!(matches!(
        partial_image.handle_fin(),
        JobProgress::Failed(LoadError::Truncated)
    ));

    let mut partial_sym = Job::new(2, JobKind::Symbols { slug: String::new() }, "/", Instant::now());
    assert!(matches!(
        partial_sym.handle_fin(),
        JobProgress::Done(Reply::Symbols(None))
    ));
    let rows: [(&str, Vec<u8>); 3] = [
        (
            "an image the request did not cache",
            build_head(FLIGHT1_NAK_UP_TO_DATE, 0, b"", 0),
        ),
        (
            "a slug off the slug rules, before the body",
            build_head(FLIGHT1_NAK_FOLLOWS, 0, b"Hello", len),
        ),
        ("bytes past the image", [full.clone(), vec![0]].concat()),
    ];
    for (name, reply) in rows {
        assert!(
            matches!(
                start_job().feed_bytes(&reply, Instant::now()),
                JobProgress::Failed(LoadError::Protocol(_))
            ),
            "{name}"
        );
    }
}

// Catches a load that refuses the bytes past an image with the reply of its route, a split that gives the image a byte
// of the reply or the reply a byte of the image at any cut of the reads, and a query of the route on another path
#[test]
fn an_image_with_the_reply_of_its_route_hands_the_bytes_past_it_to_the_query_of_that_route() {
    let image = vec![7; 200];
    let head = ResponseHeader {
        outcome: OUTCOME_OK,
        body_len_hint: 4,
        ..ResponseHeader::default()
    };
    let reply = [&head.to_le_bytes()[..], b"page"].concat();
    let flags = FLIGHT1_HAS_ROUTE_PAYLOAD;
    let full = [
        build_head(FLIGHT1_NAK_FOLLOWS, flags, b"hello", image.len() as u32),
        image.clone(),
        reply.clone(),
    ]
    .concat();
    for step in [1, 7, 230, full.len()] {
        let mut job = start_job_at("/hello/items/7?x=1#top");
        let mut answer = None;
        for chunk in full.chunks(step) {
            let progress = match job.feed_bytes(chunk, Instant::now()) {
                JobProgress::Done(Reply::Image { body, slug, route }) => {
                    assert_eq!(body, image, "{step}");
                    job.start_route_query(slug, None, Instant::now());
                    job.feed_bytes(&route.expect("the image carries its route"), Instant::now())
                }
                progress => progress,
            };
            if let JobProgress::Done(Reply::Call { result, .. }) = progress {
                answer = Some(result.body);
            }
        }
        assert_eq!(answer.as_deref(), Some(&b"page"[..]), "{step}");
        let JobKind::Query(call) = &job.kind else {
            panic!("{step} the load goes on as a query");
        };
        assert_eq!(
            (&call.slug[..], &call.path[..], call.recv_len),
            ("hello", &b"/items/7?x=1"[..], MAX_SQE_RECV_BYTES),
            "{step}"
        );
    }
}

// Catches a load that sends a zero hash beside its cached image or refuses `NakUpToDate`, bytes past the empty image
// without the flag of the route, and a reply of the route that misses its query at a cut of the reads
#[test]
fn a_load_with_a_cached_image_sends_its_hash_and_reads_nak_up_to_date_as_an_image_of_0_bytes() {
    let cached = Arc::new(CachedImage {
        host: RemoteAddress::parse("nak://127.0.0.1:9/").unwrap().host().clone(),
        port: 9,
        slug: "hello".to_owned(),
        genesis: [0; 32],
        sha256: [5; 32],
        image: Arc::from(&b"image"[..]),
    });
    let start = || {
        let mut job = start_job_at("/hello/items");
        job.cached_image = Some(Arc::clone(&cached));
        job
    };
    let request = start().build_request_head(false);
    let header = Flight1RequestHeader::from_le_bytes(request.first_chunk().unwrap());
    assert_eq!(header.cached_nak_sha256, [5; 32]);
    assert_eq!(header.client_abi_version, ABI_VERSION);
    let up_to_date = build_head(FLIGHT1_NAK_UP_TO_DATE, 0, b"hello", 0);
    assert!(matches!(
        start().feed_bytes(&up_to_date, Instant::now()),
        JobProgress::Done(Reply::Image { ref body, ref slug, route: None }) if body.is_empty() && slug == "hello"
    ));
    assert!(matches!(
        start().feed_bytes(&[up_to_date, vec![0]].concat(), Instant::now()),
        JobProgress::Failed(LoadError::Protocol(_))
    ));
    let head = ResponseHeader {
        outcome: OUTCOME_OK,
        body_len_hint: 4,
        ..ResponseHeader::default()
    };
    let flags = FLIGHT1_HAS_ROUTE_PAYLOAD;
    let full = [
        build_head(FLIGHT1_NAK_UP_TO_DATE, flags, b"hello", 0),
        head.to_le_bytes().to_vec(),
        b"page".to_vec(),
    ]
    .concat();
    for step in [1, 7, 13, full.len()] {
        let mut job = start();
        let mut answer = None;
        for chunk in full.chunks(step) {
            let progress = match job.feed_bytes(chunk, Instant::now()) {
                JobProgress::Done(Reply::Image { body, slug, route }) => {
                    assert!(body.is_empty(), "{step}");
                    job.start_route_query(slug, None, Instant::now());
                    job.feed_bytes(&route.expect("the image carries its route"), Instant::now())
                }
                progress => progress,
            };
            if let JobProgress::Done(Reply::Call { result, .. }) = progress {
                answer = Some(result.body);
            }
        }
        assert_eq!(answer.as_deref(), Some(&b"page"[..]), "{step}");
    }
}

// Catches a reply of a route that reads past one chunk before its claim or opens a QUIC stream past it, an unclaimed
// reply that reserves its announced length, a claim that keeps that window, and a claim that reads a body its head
// announced past the `recv_len` of the guest
#[test]
fn the_query_of_a_route_reads_one_chunk_until_its_claim_and_then_the_window_of_the_guest() {
    let start = || {
        let mut job = start_job_at("/items");
        let image = [
            build_head(FLIGHT1_NAK_FOLLOWS, FLIGHT1_HAS_ROUTE_PAYLOAD, b"items", 200),
            vec![7; 200],
        ]
        .concat();
        let JobProgress::Done(Reply::Image { slug, .. }) = job.feed_bytes(&image, Instant::now()) else {
            panic!("the image ends at its last byte");
        };
        job.start_route_query(slug, None, Instant::now());
        job
    };
    let unclaimed = RESPONSE_BYTES + MAX_STREAM_CHUNK_BYTES as usize + 1;
    let mut job = start();
    assert_eq!(job.read_window(0, Instant::now()) as usize, unclaimed);
    assert_eq!(job.calculate_quic_window(), MAX_STREAM_CHUNK_BYTES);
    let head = ResponseHeader {
        outcome: OUTCOME_OK,
        body_len_hint: 3 << 20,
        ..ResponseHeader::default()
    }
    .to_le_bytes();
    assert!(matches!(job.feed_bytes(&head, Instant::now()), JobProgress::Waiting));
    assert_eq!(job.read_window(0, Instant::now()) as usize, unclaimed - RESPONSE_BYTES);
    let reserved = |job: &Job| job.body.as_ref().map_or(0, |body| body.bytes.capacity());
    assert!(reserved(&job) <= MAX_STREAM_CHUNK_BYTES as usize);
    let claim = |recv_len: u32| RouteClaim {
        instance: 9,
        flags: 0,
        recv_len,
        timeout: Duration::from_secs(1),
        deadline: Instant::now() + Duration::from_secs(1),
    };
    let mut claimed = start();
    assert!(matches!(
        claimed.feed_bytes(&head, Instant::now()),
        JobProgress::Waiting
    ));
    assert!(matches!(claimed.claim_route(claim(4 << 20)), JobProgress::Waiting));
    assert!(!claimed.is_prefetch);
    assert!(reserved(&claimed) >= 3 << 20);
    assert_eq!(claimed.instance(), Some(9));
    assert_eq!(claimed.read_window(0, Instant::now()), (4 << 20) + 1);
    assert!(matches!(
        job.claim_route(claim(2 << 20)),
        JobProgress::Done(Reply::Call { ref result, stop_code: ERR_OVERSIZED })
            if result.body_len_hint == 3 << 20
    ));
}

#[test]
fn a_catalog_reply_reads_its_body_for_the_root_and_fails_before_it_elsewhere() {
    let body = vec![0; 8];
    let head = build_head(FLIGHT1_CATALOG_FOLLOWS, 0, b"", body.len() as u32);
    let reply = [head.clone(), body.clone()].concat();
    for route in ["/", "/?lang=el"] {
        assert!(
            matches!(
                start_job_at(route).feed_bytes(&reply, Instant::now()),
                JobProgress::Done(Reply::Catalog { body: ref found }) if *found == body
            ),
            "{route}"
        );
    }
    let slugged = build_head(FLIGHT1_CATALOG_FOLLOWS, 0, b"hello", body.len() as u32);
    let heads = [("/", slugged), ("/doom", head.clone()), ("/doom/", head)];
    for (route, head) in heads {
        assert!(
            matches!(
                start_job_at(route).feed_bytes(&head, Instant::now()),
                JobProgress::Failed(LoadError::Protocol(_))
            ),
            "{route}"
        );
    }
}

// Catches a cut of text that reads the first error only, which splits a code point at the end when an invalid byte comes
// ahead of it, and a cut that leaves out a whole code point or a byte that is not UTF-8
#[test]
fn a_cut_of_text_leaves_out_only_an_incomplete_code_point_at_the_end() {
    let rows: [(&[u8], usize); 7] = [
        (b"ab", 2),
        (b"a\xC3", 1),
        (b"\xFFa\xC3", 2),
        (b"\xFF\xE2\x82", 1),
        (b"a\xF0\x9F\x98", 1),
        (b"a\xF0\x9F\x98\x80", 5),
        (b"a\x80\x80\x80", 4),
    ];
    for (bytes, len) in rows {
        assert_eq!(find_whole_len(bytes), len, "{bytes:?}");
    }
}

// Catches the stream mode of the fuzz target that panics on a stream of text cut into small pieces
#[test]
fn the_fuzz_target_plays_a_stream_of_text_cut_into_pieces() {
    let header = ResponseHeader {
        outcome: OUTCOME_OK,
        content_type: CONTENT_UTF8,
        body_len_hint: u32::MAX,
        ..ResponseHeader::default()
    };
    let text = "\u{e9}\u{20ac}\u{1f600}a".repeat(40);
    for chunk_seed in [3, 7, 64, 200] {
        let input = [&[0b10_1000, chunk_seed][..], &header.to_le_bytes(), text.as_bytes()].concat();
        fuzz::play_job(&input);
    }
}

// Catches the stream mode of the fuzz target that checks the code points of a cut of text that is not valid UTF-8
#[test]
fn the_fuzz_target_plays_a_stream_of_invalid_text() {
    let header = ResponseHeader {
        outcome: OUTCOME_OK,
        content_type: CONTENT_UTF8,
        body_len_hint: u32::MAX,
        ..ResponseHeader::default()
    };
    let input = [&[0b10_1000, 64][..], &header.to_le_bytes(), &[0xE2, 0x82, 0xE2]].concat();
    fuzz::play_job(&input);
}

// Catches a fuzz target that ignores trailing route-reply bytes arriving in the same chunk as the end of a full or
// `NakUpToDate` image
#[test]
fn the_fuzz_target_plays_an_image_with_the_reply_of_its_route_behind_it() {
    let head = ResponseHeader {
        outcome: OUTCOME_OK,
        body_len_hint: 4,
        ..ResponseHeader::default()
    };
    let route_reply = [&head.to_le_bytes()[..], b"page"].concat();
    let image = vec![7; size_of::<NakHeader>()];
    let flags = FLIGHT1_HAS_ROUTE_PAYLOAD;
    let whole = build_head(FLIGHT1_NAK_FOLLOWS, flags, b"hello", image.len() as u32);
    let cached = build_head(FLIGHT1_NAK_UP_TO_DATE, flags, b"hello", 0);
    let rows = [(0, [whole, image].concat()), (16, cached)];
    for (mode, image_reply) in rows {
        fuzz::play_job(&[&[mode, 255][..], &image_reply, &route_reply].concat());
    }
}

// Catches an answer of an open that is not `OK` and reads past one chunk, up to the 16 MiB of its `recv_len`
#[test]
fn an_answer_of_an_open_past_one_chunk_ends_oversized() {
    let request = CallRequest {
        wire_op: WIRE_OP_STREAM,
        flags: 0,
        instance: 1,
        slug: String::new(),
        path: Bytes::from_static(b"/feed"),
        meta: Vec::new(),
        body: Bytes::new(),
        content_type: 0,
        recv_len: 16 * 1024 * 1024,
        timeout: LOAD_TIMEOUT,
        deadline: Instant::now() + LOAD_TIMEOUT,
        takes_digest: false,
        renews_deadline: false,
    };
    let mut job = Job::new(1, JobKind::Stream(Box::new(request)), "/", Instant::now());
    let stream = StreamKey::Quic(StreamId::new(Side::Client, Dir::Bi, 0));
    job.mark_sent(
        Sent {
            stream,
            is_early: false,
        },
        10,
        Instant::now(),
    );
    let header = ResponseHeader {
        outcome: OUTCOME_APP_ERROR,
        body_len_hint: MAX_STREAM_CHUNK_BYTES + 1,
        ..ResponseHeader::default()
    };
    let JobProgress::Done(Reply::Call { result, .. }) = job.feed_bytes(&header.to_le_bytes(), Instant::now()) else {
        panic!("a hint past one chunk ends the open");
    };
    assert_eq!(result.code, TRANSPORT_ERR_OVERSIZED);
}

// Catches a query that takes a digest whose answer comes without the SHA-256 of its body or with the hash of other bytes,
// and a query that renews its deadline and still ends at the deadline of its send while its bytes keep coming
#[test]
fn a_query_that_takes_a_digest_hashes_its_body_and_renews_its_deadline_on_each_read() {
    let body = [3u8; 40];
    let start = Instant::now();
    let mut job = start_call_job(WIRE_OP_QUERY, body.len() as u32);
    let JobKind::Query(call) = &mut job.kind else {
        panic!("a query job holds its call");
    };
    call.takes_digest = true;
    call.renews_deadline = true;
    let timeout = call.timeout;
    job.mark_sent(
        Sent {
            stream: StreamKey::Quic(StreamId::new(Side::Client, Dir::Bi, 4)),
            is_early: false,
        },
        10,
        start,
    );
    let header = ResponseHeader {
        body_len_hint: body.len() as u32,
        ..ResponseHeader::default()
    };
    let first_at = start + timeout / 2;
    let head = [&header.to_le_bytes()[..], &body[..10]].concat();
    assert!(matches!(job.feed_bytes(&head, first_at), JobProgress::Waiting));
    assert_eq!(job.deadline, Some(first_at + timeout));
    let second_at = first_at + timeout / 2;
    assert!(matches!(job.feed_bytes(&body[10..30], second_at), JobProgress::Waiting));
    assert_eq!(job.deadline, Some(second_at + timeout));
    let JobProgress::Done(Reply::Call { result, .. }) = job.feed_bytes(&body[30..], second_at) else {
        panic!("the whole body ends the query");
    };
    assert_eq!(result.sha256, Some(Sha256::digest(body).into()));
}

// Catches a picture of the asset index that hands its leading bytes up as prefixes, whose sizes would replace the size
// that the index gives it, while a picture outside the index still sends them
#[test]
fn a_picture_that_takes_a_digest_sends_no_prefix() {
    let body = vec![0u8; PICTURE_PREFIX_BYTES + 1];
    for takes_digest in [false, true] {
        let request = CallRequest {
            takes_digest,
            ..build_call_request(WIRE_OP_QUERY, MAX_SQE_RECV_BYTES)
        };
        let mut job = Job::new(
            1,
            JobKind::Picture(Box::new(PictureFetch::new(request))),
            "/",
            Instant::now(),
        );
        job.mark_sent(
            Sent {
                stream: StreamKey::Quic(StreamId::new(Side::Client, Dir::Bi, 0)),
                is_early: false,
            },
            10,
            Instant::now(),
        );
        let header = ResponseHeader {
            body_len_hint: u32::MAX,
            ..ResponseHeader::default()
        };
        let bytes = [&header.to_le_bytes()[..], &body].concat();
        assert!(matches!(job.feed_bytes(&bytes, Instant::now()), JobProgress::Waiting));
        assert_eq!(job.take_picture_prefix().is_some(), !takes_digest);
    }
}

// Catches a QUIC window of a call without the response header or the byte past `recv_len`, so an answer that ends at
// FIN waits one more round trip before its last bytes or its byte past `recv_len` arrive
#[test]
fn the_quic_window_of_a_call_holds_its_header_its_whole_answer_and_the_byte_past_recv_len() {
    for (wire_op, recv_len) in [(WIRE_OP_QUERY, 0), (WIRE_OP_ACTION, 1 << 20)] {
        let mut job = start_call_job(wire_op, recv_len);
        let header = ResponseHeader {
            body_len_hint: u32::MAX,
            ..ResponseHeader::default()
        };
        let mut window = vec![0; job.calculate_quic_window() as usize];
        window[..RESPONSE_BYTES].copy_from_slice(&header.to_le_bytes());
        let (answer, past) = window.split_at(window.len() - 1);
        assert!(matches!(job.feed_bytes(answer, Instant::now()), JobProgress::Waiting));
        let JobProgress::Done(Reply::Call { result, .. }) = job.feed_bytes(past, Instant::now()) else {
            panic!("the byte past recv_len ends the call");
        };
        assert_eq!(result.code, TRANSPORT_ERR_OVERSIZED, "{recv_len}");
    }
}

// Catches a window that doubles on a window read slower than two round trips, a slow read that keeps its measure so the
// next fast window does not double, and a window past `CLIENT_MAX_STREAM_WINDOW`
#[test]
fn a_response_window_doubles_on_each_window_read_within_two_round_trips_up_to_64_mib() {
    let start = Instant::now();
    let at = |ms| start + Duration::from_millis(ms);
    let due = Duration::from_millis(20);
    let chunk = MAX_STREAM_CHUNK_BYTES as usize;
    let mut growth = ReadGrowth::new();
    assert_eq!(growth.drain(chunk - 1, start, at(5), due), MAX_STREAM_CHUNK_BYTES);
    assert_eq!(growth.drain(1, start, at(19), due), 2 * MAX_STREAM_CHUNK_BYTES);
    // A window of 1 MiB read over 25 ms keeps its size and starts its next measure at 44 ms
    assert_eq!(growth.drain(2 * chunk, start, at(44), due), 2 * MAX_STREAM_CHUNK_BYTES);
    assert_eq!(growth.drain(2 * chunk, start, at(64), due), 4 * MAX_STREAM_CHUNK_BYTES);
    let mut ms = 64;
    let mut window = 4 * MAX_STREAM_CHUNK_BYTES;
    while window < CLIENT_MAX_STREAM_WINDOW {
        ms += 1;
        window = growth.drain(window as usize, start, at(ms), due);
    }
    assert_eq!(window, CLIENT_MAX_STREAM_WINDOW);
    assert_eq!(
        growth.drain(window as usize, start, at(ms + 1), due),
        CLIENT_MAX_STREAM_WINDOW
    );
}

// Catches a window measured on a round trip under 10 ms, which a loopback path then does not double, a window of a known
// length past the byte after its end, and a call whose window rolls past the window of its open
#[test]
fn a_load_doubles_its_window_on_a_round_trip_of_10_ms_at_least_and_stops_at_the_byte_past_its_end() {
    let start = Instant::now();
    let mut job = start_job();
    job.rtt_us = 1000;
    let chunk = vec![0; MAX_STREAM_CHUNK_BYTES as usize];
    let head = build_head(FLIGHT1_NAK_FOLLOWS, 0, b"hello", 3 * chunk.len() as u32);
    let mut read = |bytes: &[u8], ms| {
        let now = start + Duration::from_millis(ms);
        assert!(matches!(job.feed_bytes(bytes, now), JobProgress::Waiting));
        job.read_window(bytes.len(), now)
    };
    assert_eq!(read(&head, 0), MAX_STREAM_CHUNK_BYTES);
    // 512 KiB read in 15 ms, past two round trips of 1 ms
    assert_eq!(read(&chunk, 15), 2 * MAX_STREAM_CHUNK_BYTES);
    assert_eq!(read(&chunk, 16), MAX_STREAM_CHUNK_BYTES + 1);
    let mut call = start_call_job(WIRE_OP_QUERY, 1 << 20);
    let header = ResponseHeader {
        body_len_hint: u32::MAX,
        ..ResponseHeader::default()
    };
    assert!(matches!(
        call.feed_bytes(&header.to_le_bytes(), start),
        JobProgress::Waiting
    ));
    let open_window = call.calculate_quic_window() - RESPONSE_BYTES as u32;
    assert_eq!(call.read_window(RESPONSE_BYTES, start), open_window);
}

// Catches a TCP job that measures its window only on the RTT of its connect, which a proxy that answers the connect
// keeps at a few ms, so the window of a path of 200 ms does not grow
#[test]
fn a_tcp_load_whose_first_byte_comes_200_ms_after_its_send_doubles_a_window_read_within_400_ms() {
    let start = Instant::now();
    let at = |ms| start + Duration::from_millis(ms);
    let mut job = Job::new(1, JobKind::Load, "/", start);
    let sent = Sent {
        stream: StreamKey::Tcp(1),
        is_early: false,
    };
    job.mark_sent(sent, 0, start);
    job.rtt_us = 1000;
    let chunk = vec![0; MAX_STREAM_CHUNK_BYTES as usize];
    let head = build_head(FLIGHT1_NAK_FOLLOWS, 0, b"hello", 4 * chunk.len() as u32);
    assert!(matches!(job.feed_bytes(&head, at(200)), JobProgress::Waiting));
    assert_eq!(job.read_window(head.len(), at(200)), MAX_STREAM_CHUNK_BYTES);
    assert!(matches!(job.feed_bytes(&chunk, at(500)), JobProgress::Waiting));
    assert_eq!(job.read_window(chunk.len(), at(500)), 2 * MAX_STREAM_CHUNK_BYTES);
}

fn start_job() -> Job {
    start_job_at("/")
}

fn start_job_at(route: &str) -> Job {
    let mut job = Job::new(1, JobKind::Load, route, Instant::now());
    let stream = StreamKey::Quic(StreamId::new(Side::Client, Dir::Bi, 0));
    job.mark_sent(
        Sent {
            stream,
            is_early: false,
        },
        0,
        Instant::now(),
    );
    job
}

fn start_call_job(wire_op: u8, recv_len: u32) -> Job {
    let request = build_call_request(wire_op, recv_len);
    let mut job = Job::new(1, JobKind::from_request(Box::new(request)), "/", Instant::now());
    let stream = StreamKey::Quic(StreamId::new(Side::Client, Dir::Bi, 0));
    job.mark_sent(
        Sent {
            stream,
            is_early: false,
        },
        10,
        Instant::now(),
    );
    job
}

fn build_call_request(wire_op: u8, recv_len: u32) -> CallRequest {
    CallRequest {
        wire_op,
        flags: 0,
        instance: 1,
        slug: String::new(),
        path: Bytes::from_static(b"/items"),
        meta: Vec::new(),
        body: Bytes::new(),
        content_type: 0,
        recv_len,
        timeout: LOAD_TIMEOUT,
        deadline: Instant::now() + LOAD_TIMEOUT,
        takes_digest: false,
        renews_deadline: false,
    }
}

fn build_head(status: u8, flags: u8, slug: &[u8], nak_len: u32) -> Vec<u8> {
    let header = Flight1ResponseHeader {
        status,
        flags,
        slug_len: slug.len() as u16,
        nak_len,
    };
    [&header.to_le_bytes()[..], slug].concat()
}
