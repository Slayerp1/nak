use quinn_proto::{Dir, Side, StreamId};

use nak_abi::nak_file::MAX_IMAGE_SIZE;

use super::*;

#[test]
fn a_retry_answers_a_0rtt_request_once_and_fails_a_1rtt_request() {
    let stream = StreamKey::Quic(StreamId::new(Side::Client, Dir::Bi, 0));
    let retry = build_head(FLIGHT1_RETRY_1RTT, 0, b"", 0);
    let take = |is_early: bool, has_retried: bool| {
        let mut job = Job::new(1, JobKind::Image, "/", Instant::now());
        job.mark_sent(Sent { stream, is_early }, retry.len());
        job.has_retried = has_retried;
        job.take(&retry, Instant::now())
    };
    let mut early = Job::new(1, JobKind::Image, "/", Instant::now());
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
fn an_image_body_grows_with_the_bytes_that_arrive_up_to_the_length_its_head_announces() {
    let len = MAX_IMAGE_SIZE as usize;
    let mut job = start_job();
    let head = build_head(FLIGHT1_NAK_FOLLOWS, 0, b"", len as u32);
    assert!(matches!(
        job.take(&head, Instant::now()),
        JobProgress::Waiting
    ));
    assert_eq!(job.body.as_ref().unwrap().bytes.capacity(), 0);
    let chunk = vec![7u8; 64 * 1024];
    let mut arrived = 0;
    while arrived < len / 2 {
        assert!(matches!(
            job.take(&chunk, Instant::now()),
            JobProgress::Waiting
        ));
        arrived += chunk.len();
    }
    let capacity = job.body.as_ref().unwrap().bytes.capacity();
    assert!(
        arrived <= capacity && capacity <= 2 * arrived,
        "{capacity} B held for {arrived} B"
    );
}

fn start_job() -> Job {
    let mut job = Job::new(1, JobKind::Image, "/", Instant::now());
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
