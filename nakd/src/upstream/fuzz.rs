#![expect(clippy::expect_used, reason = "a fuzz harness reports a finding by panicking")]

use nak_abi::wire::{MAX_RESPONSE_BYTES, OUTCOME_OK, is_valid_slug};

use super::{BodyProgress, MAX_READ_BYTES, RESPONSE_BYTES, ResponseReader, parse_upstream};

const MAX_READS: usize = 100_000;

/// A response that arrives in pieces of any size asks for 1 to `MAX_READ_BYTES` bytes at each read, ends its body at
/// the length of its hint, and a capped stream stops past `MAX_RESPONSE_BYTES`.
pub fn play_upstream_response(data: &[u8]) {
    let Some((&mode, rest)) = data.split_first() else {
        return;
    };
    let is_stream = mode & 1 != 0;
    let mut input = rest.iter().copied();
    let mut reader = ResponseReader::new(MAX_RESPONSE_BYTES);
    let mut head_len = 0;
    let mut hint = 0;
    let mut is_capped = true;
    let mut received: u64 = 0;
    for _ in 0..MAX_READS {
        let want = reader.read_len();
        assert!(want > 0 && want <= MAX_READ_BYTES);
        if !reader.has_head() {
            let Some(byte) = input.next() else {
                return;
            };
            let len = (usize::from(byte % 12) + 1).min(want);
            let bytes: Vec<u8> = (0..len).map(|_| input.next().unwrap_or(0)).collect();
            head_len += len;
            match reader.feed_head(&bytes) {
                None => assert!(head_len < RESPONSE_BYTES),
                Some(Err(_)) => return,
                Some(Ok(header)) => {
                    hint = header.body_len_hint;
                    if is_stream && header.outcome == OUTCOME_OK {
                        reader.lift_cap();
                        is_capped = false;
                    }
                    if reader.is_body_done() {
                        assert_eq!(hint, 0);
                        return;
                    }
                }
            }
            continue;
        }
        let Some(byte) = input.next() else {
            return;
        };
        let len = match byte >> 6 {
            0 => usize::from(byte & 0x3F) + 1,
            1 => (usize::from(byte & 0x3F) + 1) * 1024,
            _ => want,
        }
        .min(want);
        match reader.feed_body(len) {
            BodyProgress::Chunk { len: taken, is_end } => {
                assert_eq!(taken, len);
                received += taken as u64;
                if hint == u32::MAX {
                    assert!(!is_end);
                    assert!(!is_capped || received <= u64::from(MAX_RESPONSE_BYTES));
                } else {
                    assert!(received <= u64::from(hint));
                    assert_eq!(is_end, received == u64::from(hint));
                }
                if is_end {
                    return;
                }
            }
            BodyProgress::PastEnd { len: taken } => {
                assert!(taken < len && hint != u32::MAX);
                assert_eq!(received + taken as u64, u64::from(hint));
                return;
            }
            BodyProgress::PastCap => {
                assert!(is_capped && hint == u32::MAX);
                return;
            }
        }
    }
}

pub(crate) fn check_upstream_flag(text: &str) {
    let (flag, route) = text.split_once('\n').unwrap_or((text, "/a/b?c"));
    let Ok(upstream) = parse_upstream(flag) else {
        return;
    };
    assert!(is_valid_slug(upstream.slug.as_bytes()));
    if let Some(prefix) = &upstream.prefix {
        let segments = prefix.strip_prefix('/').expect("a prefix starts with /");
        for segment in segments.split('/') {
            assert!(!matches!(segment, "" | "." | ".."));
        }
        assert!(upstream.matches(prefix));
    }
    let _ = upstream.matches(route);
}
