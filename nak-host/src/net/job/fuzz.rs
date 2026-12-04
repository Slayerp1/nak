use nak_abi::nak_file::MAX_IMAGE_SIZE;
use nak_abi::wire::MAX_CATALOG_SIZE;

use super::*;

const MAX_PIECE_LEN: u8 = 97;

pub(crate) fn play_job(data: &[u8]) {
    let [mode, chunk_seed, reply @ ..] = data else {
        return;
    };
    let is_early = mode & 2 != 0;
    let kind = if mode & 1 == 0 {
        JobKind::Load
    } else {
        JobKind::Symbols {
            slug: "hello".to_owned(),
        }
    };
    let is_load = matches!(kind, JobKind::Load);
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
            JobProgress::Failed(_) => return,
        }
    }
    match job.end() {
        JobProgress::Failed(LoadError::Truncated) => assert!(is_load),
        JobProgress::Done(Reply::Symbols(None)) => assert!(!is_load),
        _ => panic!("a reply cut short ends as truncated"),
    }
}
