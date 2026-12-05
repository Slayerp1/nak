use quinn_proto::{Dir, Side, StreamId};

use nak_abi::wire::{OUTCOME_APP_ERROR, WIRE_OP_QUERY};

use super::*;

#[test]
fn a_retry_answers_a_0rtt_request_once_and_fails_a_1rtt_request() {
    let stream = StreamKey::Quic(StreamId::new(Side::Client, Dir::Bi, 0));
    let retry = build_head(FLIGHT1_RETRY_1RTT, 0, b"", 0);
    let take = |is_early: bool, has_retried: bool| {
        let mut job = Job::new(1, JobKind::Load, "/", Instant::now());
        job.mark_sent(Sent { stream, is_early }, retry.len());
        job.has_retried = has_retried;
        job.take(&retry, Instant::now())
    };
    let mut early = Job::new(1, JobKind::Load, "/", Instant::now());
    early.mark_sent(
        Sent {
            stream,
            is_early: true,
        },
        retry.len(),
    );
    assert!(matches!(
        early.take(&retry, Instant::now()),
        JobProgress::Resend
    ));
    assert_eq!(early.rx_bytes, retry.len());
    early.mark_sent(
        Sent {
            stream,
            is_early: false,
        },
        retry.len(),
    );
    assert_eq!(early.rx_bytes, 0);
    assert!(
        matches!(
            take(true, true),
            JobProgress::Failed(LoadError::Protocol(_))
        ),
        "0-RTT after a retry"
    );
    assert!(
        matches!(
            take(false, false),
            JobProgress::Failed(LoadError::Protocol(_))
        ),
        "1-RTT"
    );

    let retry = ResponseHeader {
        outcome: OUTCOME_RETRY_1RTT,
        ..ResponseHeader::default()
    }
    .to_le_bytes();
    assert!(matches!(read_symbols_head(&retry, true), HeadStep::Resend));
    assert!(matches!(
        read_symbols_head(&retry, false),
        HeadStep::Failed(_)
    ));
}

#[test]
fn an_image_reply_fails_on_a_status_a_slug_or_a_length_off_its_header() {
    let image = vec![7; 200];
    let len = image.len() as u32;
    let full = [
        build_head(FLIGHT1_NAK_FOLLOWS, 0, b"hello", len),
        image.clone(),
    ]
    .concat();
    let mut job = start_job();
    let thirds: Vec<JobProgress> = full
        .chunks(full.len() / 3 + 1)
        .map(|chunk| job.take(chunk, Instant::now()))
        .collect();
    assert!(matches!(
        thirds[..2],
        [JobProgress::Waiting, JobProgress::Waiting]
    ));
    assert!(matches!(
        thirds[2],
        JobProgress::Done(Reply::Image { ref body, ref slug }) if *body == image && slug == "hello"
    ));
    let mut partial_image = start_job();
    assert!(matches!(
        partial_image.take(&full[..full.len() - 1], Instant::now()),
        JobProgress::Waiting
    ));
    assert!(matches!(
        partial_image.end(),
        JobProgress::Failed(LoadError::Truncated)
    ));

    let mut partial_sym = Job::new(
        2,
        JobKind::Symbols {
            slug: String::new(),
        },
        "/",
        Instant::now(),
    );
    assert!(matches!(
        partial_sym.end(),
        JobProgress::Done(Reply::Symbols(None))
    ));
    let rows: [(&str, Vec<u8>); 4] = [
        (
            "an image the request did not cache",
            build_head(FLIGHT1_NAK_UP_TO_DATE, 0, b"", 0),
        ),
        (
            "a route payload",
            [
                build_head(FLIGHT1_NAK_FOLLOWS, FLIGHT1_HAS_ROUTE_PAYLOAD, b"", len),
                image.clone(),
            ]
            .concat(),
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
                start_job().take(&reply, Instant::now()),
                JobProgress::Failed(LoadError::Protocol(_))
            ),
            "{name}"
        );
    }
}

#[test]
fn a_catalog_reply_reads_its_body_for_the_root_and_fails_before_it_elsewhere() {
    let body = vec![0; 8];
    let head = build_head(FLIGHT1_CATALOG_FOLLOWS, 0, b"", body.len() as u32);
    let reply = [head.clone(), body.clone()].concat();
    for route in ["/", "/?lang=el"] {
        assert!(
            matches!(
                start_job_at(route).take(&reply, Instant::now()),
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
                start_job_at(route).take(&head, Instant::now()),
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
        let input = [
            &[0b10_1000, chunk_seed][..],
            &header.to_le_bytes(),
            text.as_bytes(),
        ]
        .concat();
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
    let input = [
        &[0b10_1000, 64][..],
        &header.to_le_bytes(),
        &[0xE2, 0x82, 0xE2],
    ]
    .concat();
    fuzz::play_job(&input);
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
    };
    let mut job = Job::new(1, JobKind::Stream(Box::new(request)), "/", Instant::now());
    let stream = StreamKey::Quic(StreamId::new(Side::Client, Dir::Bi, 0));
    job.mark_sent(
        Sent {
            stream,
            is_early: false,
        },
        10,
    );
    let header = ResponseHeader {
        outcome: OUTCOME_APP_ERROR,
        body_len_hint: MAX_STREAM_CHUNK_LEN + 1,
        ..ResponseHeader::default()
    };
    let JobProgress::Done(Reply::Call { result, .. }) =
        job.take(&header.to_le_bytes(), Instant::now())
    else {
        panic!("a hint past one chunk ends the open");
    };
    assert_eq!(result.code, TRANSPORT_ERR_OVERSIZED);
}

// Catches a QUIC window of a call without the response header or the byte past `recv_len`, so an answer that ends at
// FIN waits one more round trip before its last bytes or its byte past `recv_len` arrive
#[test]
fn the_quic_window_of_a_call_holds_its_header_its_whole_answer_and_the_byte_past_recv_len() {
    for (wire_op, recv_len) in [(WIRE_OP_QUERY, 0), (WIRE_OP_ACTION, 1 << 20)] {
        let request = CallRequest {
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
        };
        let mut job = Job::new(
            1,
            JobKind::from_request(Box::new(request)),
            "/",
            Instant::now(),
        );
        let stream = StreamKey::Quic(StreamId::new(Side::Client, Dir::Bi, 0));
        job.mark_sent(
            Sent {
                stream,
                is_early: false,
            },
            10,
        );
        let header = ResponseHeader {
            body_len_hint: u32::MAX,
            ..ResponseHeader::default()
        };
        let mut window = vec![0; job.calculate_quic_window() as usize];
        window[..RESPONSE_SIZE].copy_from_slice(&header.to_le_bytes());
        let (answer, past) = window.split_at(window.len() - 1);
        assert!(matches!(
            job.take(answer, Instant::now()),
            JobProgress::Waiting
        ));
        let JobProgress::Done(Reply::Call { result, .. }) = job.take(past, Instant::now()) else {
            panic!("the byte past recv_len ends the call");
        };
        assert_eq!(result.code, TRANSPORT_ERR_OVERSIZED, "{recv_len}");
    }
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
    );
    job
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
