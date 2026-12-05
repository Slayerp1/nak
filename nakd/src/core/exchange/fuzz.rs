use std::mem::{self, Discriminant};

use nak_abi::wire::{MAX_REQUEST_HEADERS_BYTES, is_valid_slug};

use super::{Op, Request, Violation, parse_request};

/// A head parses the same from its exact bytes, and a shorter prefix waits, since a head arrives in pieces.
pub fn check_request_head(data: &[u8]) {
    let Some((&mode, bytes)) = data.split_first() else {
        return;
    };
    let is_early = mode & 1 != 0;
    let is_tcp = mode & 2 != 0;
    let parsed = read_head(parse_request(bytes, is_early, is_tcp));
    let Ok(Some(head)) = &parsed else {
        return;
    };
    assert!(head.len <= bytes.len());
    assert!(head.len <= MAX_REQUEST_HEADERS_BYTES as usize);
    assert_eq!(
        read_head(parse_request(&bytes[..head.len], is_early, is_tcp)),
        parsed
    );
    for cut in [0, 1, 2, head.len / 2, head.len - 1] {
        assert!(
            matches!(parse_request(&bytes[..cut], is_early, is_tcp), Ok(None)),
            "a prefix of {cut} of a head of {} parses",
            head.len
        );
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Head<'a> {
    len: usize,
    body_len: usize,
    op: Discriminant<Op<'a>>,
}

fn read_head<'a>(parsed: Result<Option<Request<'a>>, Violation>) -> Result<Option<Head<'a>>, ()> {
    let Some(request) = parsed.map_err(|_| ())? else {
        return Ok(None);
    };
    match &request.op {
        Op::OpenApp { path, .. } => assert!(path.starts_with('/')),
        Op::FetchSym { slug } => assert!(is_valid_slug(slug)),
        Op::Call(call) => assert!(call.path.starts_with('/')),
        Op::ListApps | Op::InvalidMeta => {}
    }
    Ok(Some(Head {
        len: request.head_len,
        body_len: request.body_len,
        op: mem::discriminant(&request.op),
    }))
}
