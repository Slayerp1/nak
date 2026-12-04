use bytes::Bytes;

use nak_abi::nak_file::MAX_IMAGE_SIZE;
use nak_abi::queue::SQE_DROP_ERROR_BODY;
use nak_abi::wire::MAX_CATALOG_SIZE;

use super::*;

const MAX_PIECE_LEN: u8 = 97;
const MAX_FUZZ_RECV_LEN: u32 = 4096;

pub(crate) fn play_job(data: &[u8]) {
    let [mode, chunk_seed, reply @ ..] = data else {
        return;
    };
    let is_early = mode & 2 != 0;
    let recv_len = u32::from(*chunk_seed) * MAX_FUZZ_RECV_LEN / u32::from(u8::MAX);
    let kind = match mode & 0b1001 {
        0 => JobKind::Load,
        1 => JobKind::Symbols {
            slug: "hello".to_owned(),
        },
        _ => JobKind::Call(Box::new(CallRequest {
            wire_op: if mode & 1 == 0 {
                WIRE_OP_QUERY
            } else {
                WIRE_OP_ACTION
            },
            flags: if mode & 16 == 0 {
                0
            } else {
                SQE_DROP_ERROR_BODY
            },
            instance: 1,
            slug: "hello".to_owned(),
            path: Bytes::from_static(b"/items"),
            meta: Vec::new(),
            body: Bytes::new(),
            content_type: 0,
            recv_len,
            timeout: LOAD_TIMEOUT,
            deadline: Instant::now() + LOAD_TIMEOUT,
        })),
    };
    let is_load = matches!(kind, JobKind::Load);
    let is_call = matches!(kind, JobKind::Call(_));
    let route = if mode & 4 == 0 { "/hello" } else { ROOT_PATH };
    let now = Instant::now();
    let mut job = Job::new(1, kind, route, now);
    let stream = StreamKey::Tcp(1);
    job.mark_sent(Sent { stream, is_early }, 10);
    let step = usize::from(chunk_seed % MAX_PIECE_LEN) + 1;
    let mut fed = 0;
    for chunk in reply.chunks(step) {
        fed += chunk.len();
        match job.take(chunk, now) {
            JobProgress::Waiting => {}
            JobProgress::Resend => {
                assert!(is_early);
                return;
            }
            JobProgress::Busy => {
                assert!(is_call);
                return;
            }
            JobProgress::Done(Reply::Image { body, slug }) => {
                assert!(is_valid_slug(slug.as_bytes()));
                assert!(body.len() as u64 <= MAX_IMAGE_SIZE);
                assert_eq!(FLIGHT1_RESPONSE_SIZE + slug.len() + body.len(), fed);
                return;
            }
            JobProgress::Done(Reply::Catalog { body }) => {
                assert_eq!(route, ROOT_PATH);
                assert!(body.len() <= MAX_CATALOG_SIZE);
                assert_eq!(FLIGHT1_RESPONSE_SIZE + body.len(), fed);
                return;
            }
            JobProgress::Done(Reply::Symbols(table)) => {
                if let Some(table) = table {
                    assert!(table.len() as u64 <= MAX_SYM_SIZE);
                    assert_eq!(RESPONSE_SIZE + table.len(), fed);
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
    match job.end() {
        JobProgress::Failed(LoadError::Truncated) => assert!(is_load || is_call),
        JobProgress::Done(Reply::Symbols(None)) => assert!(!is_load),
        JobProgress::Done(Reply::Call { result, .. }) => check_call_result(&result, recv_len, fed),
        _ => panic!("a reply cut short ends as truncated"),
    }
}

// Response bodies stay within `recv_len`, and transport errors do not carry body bytes
fn check_call_result(result: &CallResult, recv_len: u32, fed: usize) {
    assert!(result.body.len() <= recv_len as usize);
    assert!(RESPONSE_SIZE + result.body.len() <= fed);
    if result.outcome == CQE_OUTCOME_TRANSPORT_ERROR {
        assert!(result.body.is_empty());
    }
}
