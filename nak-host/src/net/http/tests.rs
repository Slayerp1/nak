use super::*;

const LIMIT: u64 = 64 * 1024;

fn read(bytes: &[u8], max_body: u64) -> Result<(ResponseHead, Vec<u8>), HttpError> {
    let mut reader = ResponseReader::new(ResponseLimits::for_body(max_body));
    reader.push(bytes)?;
    reader.finish()?;
    Ok(reader.take_response().unwrap())
}

fn build_head(fields: &str) -> Vec<u8> {
    format!("HTTP/1.1 200 OK\r\n{fields}\r\n").into_bytes()
}

#[test]
fn a_chunked_response_with_extensions_and_trailers_reads_the_same_in_every_split() {
    let response = b"HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 200 OK\r\nTransfer-Encoding: Chunked\r\n\r\n\
                     4;name=\"a;b\"\r\nwiki\r\n5\r\npedia\r\nE\r\n in\r\n\r\nchunks.\r\n0\r\nDigest: x\r\n\r\n";
    let expected = b"wikipedia in\r\n\r\nchunks.".to_vec();
    assert_eq!(read(response, LIMIT).unwrap().1, expected);
    for split in 0..=response.len() {
        let (first, second) = response.split_at(split);
        let mut reader = ResponseReader::new(ResponseLimits::for_body(LIMIT));
        reader.push(first).unwrap();
        reader.push(second).unwrap();
        let (_, body) = reader
            .take_response()
            .unwrap_or_else(|| panic!("split at {split} ends the response"));
        assert_eq!(body, expected, "split at {split}");
    }
}

#[test]
fn every_framing_reject_of_a_response_fails_it() {
    let many_fields = "X: y\r\n".repeat(MAX_HEADERS + 1);
    let long_field = format!("X: {}\r\n", "y".repeat(MAX_HEAD_BYTES));
    let long_chunk_line = format!("1;{}\r\nx\r\n0\r\n\r\n", "e".repeat(MAX_CHUNK_LINE_BYTES));
    let long_extensions = format!("1;{}\r\nx\r\n", "e".repeat(MAX_CHUNK_LINE_BYTES - 8)).repeat(17) + "0\r\n\r\n";
    let long_trailers = format!("1\r\nx\r\n0\r\nX: {}\r\n\r\n", "y".repeat(MAX_TRAILER_BYTES));
    let chunked = |body: &str| [build_head("Transfer-Encoding: chunked\r\n"), body.as_bytes().to_vec()].concat();
    let rows: Vec<(&str, Vec<u8>, HttpError)> = vec![
        (
            "gzip",
            build_head("Transfer-Encoding: gzip\r\n"),
            HttpError::BadTransferEncoding,
        ),
        (
            "a list",
            build_head("Transfer-Encoding: gzip, chunked\r\n"),
            HttpError::BadTransferEncoding,
        ),
        (
            "chunked twice",
            build_head("Transfer-Encoding: chunked\r\nTransfer-Encoding: chunked\r\n"),
            HttpError::BadTransferEncoding,
        ),
        (
            "HTTP/1.0 chunked",
            b"HTTP/1.0 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n".to_vec(),
            HttpError::BadTransferEncoding,
        ),
        (
            "both framings",
            build_head("Content-Length: 1\r\nTransfer-Encoding: chunked\r\n"),
            HttpError::TransferEncodingWithLength,
        ),
        (
            "two lengths",
            build_head("Content-Length: 1\r\nContent-Length: 2\r\n"),
            HttpError::ConflictingContentLength,
        ),
        (
            "a list of lengths",
            build_head("Content-Length: 1, 2\r\n"),
            HttpError::ConflictingContentLength,
        ),
        (
            "a signed length",
            build_head("Content-Length: +1\r\n"),
            HttpError::BadContentLength,
        ),
        (
            "a length past u64",
            build_head("Content-Length: 18446744073709551616\r\n"),
            HttpError::BadContentLength,
        ),
        ("too many fields", build_head(&many_fields), HttpError::TooManyHeaders),
        (
            "a head past its limit",
            build_head(&long_field),
            HttpError::HeadTooLarge,
        ),
        (
            "an upgrade",
            b"HTTP/1.1 101 Switching\r\n\r\n".to_vec(),
            HttpError::UnexpectedUpgrade,
        ),
        (
            "two locations",
            b"HTTP/1.1 302 Found\r\nLocation: /a\r\nLocation: /b\r\n\r\n".to_vec(),
            HttpError::TwoLocations,
        ),
        ("not HTTP", b"SSH-2.0-x\r\n\r\n".to_vec(), HttpError::BadHead),
        (
            "a long chunk line",
            chunked(&long_chunk_line),
            HttpError::ChunkLineTooLong,
        ),
        ("a bad chunk size", chunked("x\r\n"), HttpError::BadChunkSize),
        (
            "an empty chunk line",
            chunked("1\r\nx\r\n\r\n0\r\n\r\n"),
            HttpError::BadChunkSize,
        ),
        ("a blank chunk line", chunked(" \r\n0\r\n\r\n"), HttpError::BadChunkSize),
        (
            "an extension alone",
            chunked(";e\r\n0\r\n\r\n"),
            HttpError::BadChunkSize,
        ),
        (
            "extensions past their total",
            chunked(&long_extensions),
            HttpError::ExtensionsTooLarge,
        ),
        (
            "a chunk line with LF",
            chunked("1\nx\r\n0\r\n\r\n"),
            HttpError::BadChunkSize,
        ),
        (
            "a chunk without CRLF",
            chunked("1\r\nxy\r\n0\r\n\r\n"),
            HttpError::BadChunkEnd,
        ),
        ("long trailers", chunked(&long_trailers), HttpError::TrailersTooLarge),
        ("bad trailers", chunked("0\r\nno colon\r\n\r\n"), HttpError::BadTrailers),
        (
            "a length past the limit",
            build_head("Content-Length: 65537\r\n"),
            HttpError::BodyTooLarge,
        ),
        ("chunks past the limit", chunked("10001\r\n"), HttpError::BodyTooLarge),
        (
            "a short body",
            [build_head("Content-Length: 2\r\n"), b"x".to_vec()].concat(),
            HttpError::Truncated,
        ),
        (
            "a cut head",
            b"HTTP/1.1 200 OK\r\nContent-".to_vec(),
            HttpError::Truncated,
        ),
        ("a missing last chunk", chunked("1\r\nx\r\n"), HttpError::Truncated),
    ];
    for (name, response, expected) in rows {
        assert_eq!(read(&response, LIMIT).err(), Some(expected), "{name}");
    }
    let past_limit = [build_head(""), vec![b'x'; LIMIT as usize + 1]].concat();
    assert_eq!(read(&past_limit, LIMIT).err(), Some(HttpError::BodyTooLarge));
}

#[test]
fn equal_lengths_a_close_delimited_body_and_the_head_of_a_redirect_read() {
    let equal = [
        build_head("Content-Length: 3, 3\r\nContent-Length: 3\r\n"),
        b"abc".to_vec(),
    ]
    .concat();
    assert_eq!(read(&equal, LIMIT).unwrap().1, b"abc");
    assert_eq!(
        read(b"HTTP/1.0 200 OK\r\n\r\nto the end", LIMIT).unwrap().1,
        b"to the end"
    );
    let redirect = b"HTTP/1.1 302 Found\r\nLocation:  /next \r\nContent-Length: 100000\r\n\r\nbody";
    let (head, body) = read(redirect, 1).unwrap();
    assert_eq!((head.status, head.location.as_deref()), (302, Some(&b"/next"[..])));
    assert!(body.is_empty());
}

#[test]
fn a_location_resolves_to_https_only() {
    let base = HttpsUrl::parse("https://github.com/nak-labs/nak/releases/latest/download/update-v1").unwrap();
    let relative = base
        .join(b"/nak-labs/nak/releases/download/v0.1.0/update-v1#top")
        .unwrap();
    assert_eq!((relative.host(), relative.port()), (base.host(), base.port()));
    assert_eq!(
        relative.to_string(),
        "https://github.com/nak-labs/nak/releases/download/v0.1.0/update-v1"
    );
    let absolute = base.join(b"HTTPS://Assets.Example:8443?sig=a%2Fb").unwrap();
    assert_eq!(absolute.to_string(), "https://assets.example:8443/?sig=a%2Fb");
    assert!(
        String::from_utf8(absolute.build_get_request())
            .unwrap()
            .starts_with("GET /?sig=a%2Fb HTTP/1.1\r\nHost: assets.example:8443\r\n")
    );
    let rows: [(&[u8], HttpError); 7] = [
        (b"http://github.com/a", HttpError::InsecureLocation),
        (b"//evil.example/a", HttpError::BadLocation),
        (b"ftp://github.com/a", HttpError::BadLocation),
        (b"next/page", HttpError::BadLocation),
        (b"/a b", HttpError::BadLocation),
        (b"/a\r\nX-Injected: 1", HttpError::BadLocation),
        (b"https://user@github.com/a", HttpError::BadLocation),
    ];
    for (location, expected) in rows {
        assert_eq!(base.join(location).err(), Some(expected), "{}", location.escape_ascii());
    }
}

#[test]
fn a_chunked_or_close_delimited_body_reserves_its_limit_at_the_head() {
    let unreachable = 1 << 62;
    for fields in ["Transfer-Encoding: chunked\r\n", ""] {
        let response = [build_head(fields), b"0\r\n\r\n".to_vec()].concat();
        assert_eq!(
            read(&response, unreachable).err(),
            Some(HttpError::OutOfMemory),
            "{fields:?}"
        );
    }
}
