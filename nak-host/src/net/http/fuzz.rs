#![expect(clippy::expect_used, reason = "a fuzz harness reports a finding by panicking")]

use super::*;

const PROGRAM_LIMIT: u8 = u8::MAX;
const LIMIT_UNIT: usize = 4;
const PROGRAM_BODY_BYTES: usize = 64 * 1024;

type Outcome = Result<(ResponseHead, Vec<u8>), HttpError>;

/// Five bytes pick the limits, a value of 255 the limit of the program, and the sixth the size of the pieces.
pub(crate) fn read_response(data: &[u8]) {
    let [body, head, chunk_line, extension, trailer, step, response @ ..] = data else {
        return;
    };
    let pick = |byte: u8, program: usize| match byte {
        PROGRAM_LIMIT => program,
        byte => usize::from(byte) * LIMIT_UNIT,
    };
    let limits = ResponseLimits {
        body_bytes: pick(*body, PROGRAM_BODY_BYTES) as u64,
        head_bytes: pick(*head, MAX_HEAD_BYTES),
        chunk_line_bytes: pick(*chunk_line, MAX_CHUNK_LINE_BYTES),
        extension_bytes: pick(*extension, MAX_EXTENSION_BYTES),
        trailer_bytes: pick(*trailer, MAX_TRAILER_BYTES),
    };
    let step = usize::from(*step).max(1);
    let whole = read_in_pieces(response, limits, response.len().max(1));
    let split = read_in_pieces(response, limits, step);
    assert_eq!(whole, split, "the split of the bytes changes the response");
    let Ok((head, body)) = whole else {
        return;
    };
    assert!(body.len() as u64 <= limits.body_bytes);
    if head.status != 200 {
        assert!(body.is_empty());
        return;
    }
    let body_limits = ResponseLimits::for_body(body.len() as u64);
    let length_form = [
        format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len()).as_bytes(),
        &body,
    ]
    .concat();
    let read_back = read_in_pieces(&length_form, body_limits, step).expect("a length body reads back");
    assert_eq!(read_back.1, body);
    let mut chunked_form = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n".to_vec();
    for chunk in body.chunks(step) {
        chunked_form.extend_from_slice(format!("{:x}\r\n", chunk.len()).as_bytes());
        chunked_form.extend_from_slice(chunk);
        chunked_form.extend_from_slice(CHUNK_END);
    }
    chunked_form.extend_from_slice(b"0\r\n\r\n");
    let read_back = read_in_pieces(&chunked_form, body_limits, step).expect("a chunked body reads back");
    assert_eq!(read_back.1, body);
}

pub(crate) fn build_http_seeds() -> Vec<(String, Vec<u8>)> {
    let responses: [(&str, &[u8]); 7] = [
        ("length", b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhello"),
        (
            "chunked",
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3;name=value\r\nabc\r\n2\r\nde\r\n0\r\nDigest: x\r\n\r\n",
        ),
        (
            "redirect",
            b"HTTP/1.1 302 Found\r\nLocation: https://example.com/a?b=c\r\nContent-Length: 0\r\n\r\n",
        ),
        (
            "interim",
            b"HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok",
        ),
        ("until_close", b"HTTP/1.0 200 OK\r\nServer: x\r\n\r\nuntil the end"),
        (
            "length_and_chunked",
            b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n0\r\n\r\n",
        ),
        (
            "equal_lengths",
            b"HTTP/1.1 200 OK\r\nContent-Length: 1, 1\r\nContent-Length: 1\r\n\r\nx",
        ),
    ];
    let small_limits = [16, 12, 4, 2, 3, 3];
    let program_limits = [
        PROGRAM_LIMIT,
        PROGRAM_LIMIT,
        PROGRAM_LIMIT,
        PROGRAM_LIMIT,
        PROGRAM_LIMIT,
        3,
    ];
    let mut seeds = Vec::new();
    for (name, response) in responses {
        seeds.push((name.to_owned(), [&program_limits[..], response].concat()));
        seeds.push((format!("{name}_small"), [&small_limits[..], response].concat()));
    }
    seeds
}

fn read_in_pieces(bytes: &[u8], limits: ResponseLimits, step: usize) -> Outcome {
    let mut reader = ResponseReader::new(limits);
    for piece in bytes.chunks(step) {
        reader.push(piece)?;
    }
    reader.finish()?;
    Ok(reader.take_response().expect("a finished response has a head"))
}
