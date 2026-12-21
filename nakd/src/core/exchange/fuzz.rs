#![expect(clippy::indexing_slicing, reason = "a fuzz harness reports a finding by panicking")]

use std::mem::{self, Discriminant};
use std::net::{IpAddr, Ipv4Addr};

use nak_abi::wire::{MAX_REQUEST_HEADERS_BYTES, is_valid_slug};

use super::{FeedError, Op, Origin, ParsedRequest, parse_request};

/// A head parses the same from its exact bytes, and a shorter prefix waits, since a head arrives in pieces.
pub fn check_request_head(data: &[u8]) {
    let Some((&mode, bytes)) = data.split_first() else {
        return;
    };
    let is_early = mode & 1 != 0;
    let peer_ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let origin = if mode & 2 != 0 {
        Origin::Tcp(peer_ip)
    } else {
        Origin::Quic(peer_ip)
    };
    let parsed = read_head(parse_request(bytes, is_early, origin));
    let Ok(Some(head)) = &parsed else {
        return;
    };
    assert!(head.len <= bytes.len());
    assert!(head.len <= MAX_REQUEST_HEADERS_BYTES as usize);
    assert_eq!(read_head(parse_request(&bytes[..head.len], is_early, origin)), parsed);
    for cut in [0, 1, 2, head.len / 2, head.len - 1] {
        assert!(
            matches!(parse_request(&bytes[..cut], is_early, origin), Ok(None)),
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

fn read_head<'a>(parsed: Result<Option<ParsedRequest<'a>>, FeedError>) -> Result<Option<Head<'a>>, ()> {
    let Some(request) = parsed.map_err(|_| ())? else {
        return Ok(None);
    };
    match &request.op {
        Op::OpenApp { path, .. } => assert!(path.starts_with('/')),
        Op::FetchSym { slug } => assert!(is_valid_slug(slug)),
        Op::Call(call) => assert!(call.path.starts_with('/')),
        Op::ListApps | Op::InvalidMeta(_) => {}
    }
    Ok(Some(Head {
        len: request.head_len,
        body_len: request.body_len,
        op: mem::discriminant(&request.op),
    }))
}
