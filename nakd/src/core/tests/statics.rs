use nak_abi::wire::WIRE_OP_STREAM;

use super::upstreams::{Client, Seen, link_folder, read_forwarded_header};
use super::*;

const PHOTO: &[u8] = b"photo bytes";
const HELLO_UPSTREAM: &str = "hello=127.0.0.1:9001";

// Catches a prefix whose requests still go to the upstream, a file under it that the folder hidden by the upstream
// refuses, and a path of the app outside the prefix that is read from disk
#[test]
fn a_static_prefix_beside_an_upstream_serves_its_files_and_the_rest_of_the_app_goes_to_the_upstream() {
    for transport in [Transport::Quic, Transport::Tcp] {
        let mut harness = Harness::with_statics(&[HELLO_UPSTREAM], &["hello:/photos"]);
        std::fs::create_dir_all(harness.dir.path().join("hello/photos")).unwrap();
        harness.dir.write("hello/photos/cat.bin", PHOTO);
        harness.dir.write("hello/secret.txt", b"secret");
        let served: [(u8, &[u8]); 3] = [
            (WIRE_OP_QUERY, b"/photos/cat.bin"),
            (WIRE_OP_QUERY, b"/photos/cat.bin?size=2"),
            (WIRE_OP_STREAM, b"/photos/cat.bin"),
        ];
        for (op, path) in served {
            let request = build_request(op, b"hello", path, b"", 0);
            assert_eq!(
                harness.ask(transport, &request),
                Reply::Bytes(build_unary_ok(PHOTO)),
                "{transport:?} {op} {}",
                String::from_utf8_lossy(path)
            );
        }
        let refused: [(u8, &[u8]); 3] = [
            (WIRE_OP_QUERY, b"/photos/absent.bin"),
            (WIRE_OP_ACTION, b"/photos/cat.bin"),
            (WIRE_OP_STREAM, b"/photos"),
        ];
        for (op, path) in refused {
            let request = build_request(op, b"hello", path, b"", 0);
            assert_eq!(
                harness.ask(transport, &request),
                Reply::Bytes(build_gateway_error(TRANSPORT_ERR_NOT_FOUND)),
                "{transport:?} {op} {}",
                String::from_utf8_lossy(path)
            );
        }
        let up = build_reply(OUTCOME_OK, CONTENT_UTF8, 0, b"up");
        for path in [&b"/secret.txt"[..], b"/", b"/photosx"] {
            let row = format!("{transport:?} {}", String::from_utf8_lossy(path));
            let mut client = Client::connect(&mut harness, transport);
            let request = build_request(WIRE_OP_QUERY, b"hello", path, b"", 0);
            let key = client.send(&mut harness, &request);
            let id = harness.dial_upstream();
            let forwarded = harness.write_upstream(id);
            let header = read_forwarded_header(&forwarded);
            let path_end = REQUEST_BYTES + usize::from(header.path_len);
            assert_eq!(&forwarded[REQUEST_BYTES..path_end], path, "{row}");
            assert_eq!(
                client.relay(&mut harness, key, id, &up),
                Seen::Done(up.clone()),
                "{row}"
            );
        }
    }
}

// Catches a file that a `..` segment or a link inside the folder of the prefix reaches in the rest of the folder of the
// app, which the upstream hides. A `..` fails the route check of the client and closes its connection first
#[test]
fn a_path_under_the_prefix_that_leaves_its_folder_through_a_link_answers_not_found_and_through_dot_dot_closes() {
    let mut harness = Harness::with_statics(&[HELLO_UPSTREAM], &["hello:/photos"]);
    let dir = harness.dir.path().to_owned();
    std::fs::create_dir_all(dir.join("hello/photos")).unwrap();
    std::fs::create_dir_all(dir.join("hello/private")).unwrap();
    harness.dir.write("hello/secret.txt", b"secret");
    harness.dir.write("hello/private/notes.txt", b"notes");
    link_folder(&dir.join("hello").join("photos").join("up"), &dir.join("hello"));
    link_folder(
        &dir.join("hello").join("photos").join("side"),
        &dir.join("hello").join("private"),
    );
    for transport in [Transport::Quic, Transport::Tcp] {
        let dot_dot = build_request(WIRE_OP_QUERY, b"hello", b"/photos/../secret.txt", b"", 0);
        assert_eq!(harness.ask(transport, &dot_dot), Reply::Closed, "{transport:?}");
        for path in [
            "/photos/up/secret.txt",
            "/photos/side/notes.txt",
            "/photos/up/private/notes.txt",
        ] {
            let request = build_request(WIRE_OP_QUERY, b"hello", path.as_bytes(), b"", 0);
            assert_eq!(
                harness.ask(transport, &request),
                Reply::Bytes(build_gateway_error(TRANSPORT_ERR_NOT_FOUND)),
                "{transport:?} {path}"
            );
        }
    }
    assert!(harness.core.jobs.upstreams.conns.is_empty());
}

// Catches a prefix that opens the folder of the app to the root app or to an app whose folder is a link into it
#[test]
fn the_folder_of_a_prefix_stays_hidden_from_the_requests_of_another_app() {
    let mut harness = Harness::with_statics(&[HELLO_UPSTREAM], &["hello:/photos"]);
    let dir = harness.dir.path().to_owned();
    std::fs::create_dir_all(dir.join("hello/photos")).unwrap();
    harness.dir.write("hello/photos/cat.bin", PHOTO);
    link_folder(&dir.join("large"), &dir.join("hello").join("photos"));
    let rows: [(&[u8], &[u8]); 2] = [(b"", b"/hello/photos/cat.bin"), (b"large", b"/cat.bin")];
    for transport in [Transport::Quic, Transport::Tcp] {
        for (slug, path) in rows {
            let request = build_request(WIRE_OP_QUERY, slug, path, b"", 0);
            assert_eq!(
                harness.ask(transport, &request),
                Reply::Bytes(build_gateway_error(TRANSPORT_ERR_NOT_FOUND)),
                "{transport:?} {slug:?} {}",
                String::from_utf8_lossy(path)
            );
        }
    }
    let request = build_request(WIRE_OP_QUERY, b"hello", b"/photos/cat.bin", b"", 0);
    assert_eq!(
        harness.ask(Transport::Quic, &request),
        Reply::Bytes(build_unary_ok(PHOTO))
    );
}
