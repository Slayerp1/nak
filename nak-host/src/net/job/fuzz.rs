#![expect(
    clippy::expect_used,
    clippy::panic,
    reason = "a fuzz harness reports a finding by panicking"
)]

use bytes::Bytes;

use nak_abi::nak_file::MAX_IMAGE_BYTES;
use nak_abi::queue::SQE_DROP_ERROR_BODY;
use nak_abi::wire::{MAX_CATALOG_BYTES, WIRE_OP_QUERY};

use crate::net::{MAX_UTF8_BYTES, RemoteAddress, find_whole_len};

use super::*;

const MAX_PIECE_BYTES: u8 = 97;
const MAX_FUZZ_RECV_BYTES: u32 = 4096;

pub(crate) fn play_job(data: &[u8]) {
    let [mode, chunk_seed, reply @ ..] = data else {
        return;
    };
    let is_early = mode & 2 != 0;
    let recv_len = u32::from(*chunk_seed) * MAX_FUZZ_RECV_BYTES / u32::from(u8::MAX);
    let recv_len = if mode & 0b10_0000 == 0 {
        recv_len
    } else {
        recv_len.max(1)
    };
    let kind = match mode & 0b110_1001 {
        0b100_0000.. => JobKind::Picture(Box::new(PictureFetch::new(build_fuzz_request(
            WIRE_OP_QUERY,
            SQE_DROP_ERROR_BODY,
            recv_len,
        )))),
        0b10_0000.. => JobKind::Stream(Box::new(build_fuzz_request(WIRE_OP_STREAM, 0, recv_len))),
        0 => JobKind::Load,
        1 => JobKind::Symbols {
            slug: "hello".to_owned(),
        },
        _ => {
            let wire_op = if mode & 1 == 0 { WIRE_OP_QUERY } else { WIRE_OP_ACTION };
            let flags = if mode & 16 == 0 { 0 } else { SQE_DROP_ERROR_BODY };
            JobKind::from_request(Box::new(build_fuzz_request(wire_op, flags, recv_len)))
        }
    };
    let is_load = matches!(kind, JobKind::Load);
    let is_call = !matches!(kind, JobKind::Load | JobKind::Symbols { .. });
    let route = if mode & 4 == 0 { "/hello" } else { ROOT_PATH };
    let now = Instant::now();
    let mut job = Job::new(1, kind, route, now);
    let has_cached_image = is_load && mode & 16 != 0;
    if has_cached_image {
        job.cached_image = Some(build_fuzz_cached_image());
    }
    let stream = StreamKey::Tcp(1);
    job.mark_sent(Sent { stream, is_early }, 10, Instant::now());
    let step = usize::from(chunk_seed % MAX_PIECE_BYTES) + 1;
    let is_valid_text = (reply.get(RESPONSE_BYTES..)).is_some_and(|body| str::from_utf8(body).is_ok());
    let mut fed = 0;
    for chunk in reply.chunks(step) {
        fed += chunk.len();
        match job.feed_bytes(chunk, now) {
            JobProgress::Waiting if job.is_streaming() => {
                if take_stream_results(&mut job, recv_len, is_valid_text) {
                    return;
                }
            }
            JobProgress::Waiting => {
                if job.is_held_picture() && mode & 0b1000_0000 != 0 {
                    assert!(job.admit_picture(now));
                }
                assert!(job.take_picture_prefix().is_none());
            }
            JobProgress::Resend => {
                assert!(is_early);
                return;
            }
            JobProgress::Busy => {
                assert!(is_call);
                return;
            }
            JobProgress::Done(Reply::Image { body, slug, route }) => {
                assert!(is_valid_slug(slug.as_bytes()));
                assert!(body.len() as u64 <= MAX_IMAGE_BYTES);
                assert!(has_cached_image || !body.is_empty());
                let route_len = route.map_or(0, |route| route.len());
                assert_eq!(FLIGHT1_RESPONSE_BYTES + slug.len() + body.len() + route_len, fed);
                return;
            }
            JobProgress::Done(Reply::Catalog { body }) => {
                assert_eq!(route, ROOT_PATH);
                assert!(body.len() <= MAX_CATALOG_BYTES);
                assert_eq!(FLIGHT1_RESPONSE_BYTES + body.len(), fed);
                return;
            }
            JobProgress::Done(Reply::Symbols(table)) => {
                if let Some(table) = table {
                    assert!(table.len() as u64 <= MAX_SYM_BYTES);
                    assert_eq!(RESPONSE_BYTES + table.len(), fed);
                }
                return;
            }
            JobProgress::Done(Reply::Call { result, .. }) => {
                check_call_result(&result, recv_len, fed);
                return;
            }
            JobProgress::Failed(_) => return,
        }
    }
    match job.handle_fin() {
        JobProgress::Waiting if job.is_streaming() => {
            assert!(take_stream_results(&mut job, recv_len, false));
        }
        JobProgress::Failed(LoadError::Truncated) => assert!(is_load || is_call),
        JobProgress::Done(Reply::Symbols(None)) => assert!(!is_load),
        JobProgress::Done(Reply::Call { result, .. }) => check_call_result(&result, recv_len, fed),
        _ => panic!("a reply cut short ends as truncated"),
    }
}

fn build_fuzz_cached_image() -> Arc<CachedImage> {
    let remote = RemoteAddress::parse("nak://127.0.0.1/").expect("an IP literal parses");
    Arc::new(CachedImage {
        host: remote.host().clone(),
        port: remote.port(),
        slug: "hello".to_owned(),
        genesis: [0; 32],
        sha256: [0; 32],
        image: Arc::from(&[][..]),
    })
}

fn build_fuzz_request(wire_op: u8, flags: u16, recv_len: u32) -> CallRequest {
    CallRequest {
        wire_op,
        flags,
        instance: 1,
        slug: "hello".to_owned(),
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

// Drains due results from a stream past its head and requests the next chunk after each one, asserting that chunks stay
// within `recv_len` and that unfinished valid UTF-8 streams split on whole code points. Returns `true` once ended
fn take_stream_results(job: &mut Job, recv_len: u32, checks_code_points: bool) -> bool {
    while let Some(result) = job.take_stream_result() {
        assert!(result.body.len() <= recv_len as usize);
        let is_text = result.content_type == CONTENT_UTF8 && recv_len >= MAX_UTF8_BYTES;
        if is_text && checks_code_points {
            assert_eq!(find_whole_len(&result.body), result.body.len());
        }
        if result.flags & CQE_MORE == 0 {
            return true;
        }
        job.set_stream_demand(recv_len);
    }
    false
}

// Response bodies stay within `recv_len`, and transport errors do not carry body bytes
fn check_call_result(result: &CallResult, recv_len: u32, fed: usize) {
    assert!(result.body.len() <= recv_len as usize);
    assert!(RESPONSE_BYTES + result.body.len() <= fed);
    if result.outcome == CQE_OUTCOME_TRANSPORT_ERROR {
        assert!(result.body.is_empty());
    }
}
