#[cfg(target_os = "linux")]
use std::os::unix::fs::PermissionsExt;
#[cfg(target_os = "linux")]
use std::process::Command;

use nak_abi::wire::{FLIGHT1_HAS_ROUTE_PAYLOAD, WIRE_OP_STREAM};

use super::prefetch::{build_head, send_flight1};
use super::upstreams::{Client, Seen, link_folder, read_forwarded_header};
use super::*;
#[cfg(target_os = "linux")]
use crate::limits::REJECTION_SUMMARY_INTERVAL;
use crate::router::Reply as RouteReply;
use crate::test_support::build_prefetch_image_with_assets;

const PHOTO: &[u8] = b"photo bytes";
const NOTE: &[u8] = b"note bytes";
const ROOT_FILE: &[u8] = b"root file";
const HELLO_UPSTREAM: &str = "hello=127.0.0.1:9001";
const GALLERY_UPSTREAM: &str = "127.0.0.1:9001";
const NOTES_UPSTREAM: &str = "127.0.0.1:9002";

// Catches an indexed path whose `QUERY` or `STREAM` reaches the upstream or a route of its app, a `?query` that misses
// the index, an indexed file of a folder app that the folder its upstream takes over refuses, a folder taken over by the
// upstream of another app that the index of the root app opens, an `ACTION` or an unindexed path kept from the upstream,
// and a load of an indexed route that promises the reply of a backend
#[test]
fn the_paths_of_an_asset_index_answer_from_the_files_ahead_of_the_upstream_and_the_routes_of_their_app() {
    let gallery_index = build_index(&[("/photos/cat.bin", PHOTO)]);
    let gallery = build_prefetch_image_with_assets(&PUBLISHER_KEY, "gallery", &gallery_index);
    let not_found = build_gateway_error(TRANSPORT_ERR_NOT_FOUND);
    let files: [(u8, &str, &str, &[u8]); 8] = [
        (WIRE_OP_QUERY, "gallery", "/photos/cat.bin", PHOTO),
        (WIRE_OP_QUERY, "gallery", "/photos/cat.bin?v=2", PHOTO),
        (WIRE_OP_STREAM, "gallery", "/photos/cat.bin", PHOTO),
        (WIRE_OP_QUERY, "notes", "/note.txt", NOTE),
        (WIRE_OP_STREAM, "notes", "/note.txt?v=2", NOTE),
        (WIRE_OP_QUERY, "", "/root.txt", ROOT_FILE),
        (WIRE_OP_STREAM, "", "/root.txt?v=2", ROOT_FILE),
        (WIRE_OP_QUERY, "", "/gallery/photos/cat.bin", b""),
    ];
    let upstream_rows: [(u8, &[u8], &[u8], &str); 4] = [
        (WIRE_OP_QUERY, b"gallery", b"/feed.txt", GALLERY_UPSTREAM),
        (WIRE_OP_ACTION, b"gallery", b"/photos/cat.bin", GALLERY_UPSTREAM),
        (WIRE_OP_QUERY, b"notes", b"/feed", NOTES_UPSTREAM),
        (WIRE_OP_ACTION, b"notes", b"/note.txt", NOTES_UPSTREAM),
    ];
    let up = build_reply(OUTCOME_OK, CONTENT_UTF8, 0, b"up");
    for transport in [Transport::Quic, Transport::Tcp] {
        let mut harness = build_indexed_harness(&gallery, &gallery_index);
        for (op, slug, path, bytes) in files {
            let row = format!("{transport:?} {op} {slug:?} {path}");
            let expected = match bytes.is_empty() {
                true => not_found.clone(),
                false => build_unary_ok(bytes),
            };
            let request = build_request(op, slug.as_bytes(), path.as_bytes(), b"", 0);
            assert_eq!(harness.ask(transport, &request), Reply::Bytes(expected), "{row}");
        }
        let request = build_request(WIRE_OP_QUERY, b"", b"/other", b"", 0);
        assert_eq!(
            harness.ask(transport, &request),
            Reply::Bytes(build_reply(OUTCOME_OK, CONTENT_UTF8, 0, b"a route")),
            "{transport:?}"
        );
        let lead = [build_head(FLIGHT1_NAK_FOLLOWS, 0, "gallery", &gallery), gallery.clone()].concat();
        assert_eq!(
            harness.ask(transport, &build_open(b"/gallery/photos/cat.bin", 0)),
            Reply::Bytes(lead),
            "{transport:?}"
        );
        for (op, slug, path, address) in upstream_rows {
            let row = format!("{transport:?} {op} {slug:?} {}", String::from_utf8_lossy(path));
            let mut client = Client::connect(&mut harness, transport);
            let key = client.send(&mut harness, &build_request(op, slug, path, b"", 0));
            let id = harness.dial_upstream();
            assert_eq!(harness.find_upstream_address(id).unwrap(), address, "{row}");
            let forwarded = harness.write_upstream(id);
            let path_end = REQUEST_BYTES + usize::from(read_forwarded_header(&forwarded).path_len);
            assert_eq!(&forwarded[REQUEST_BYTES..path_end], path, "{row}");
            assert_eq!(
                client.relay(&mut harness, key, id, &up),
                Seen::Done(up.clone()),
                "{row}"
            );
        }
        let mut client = Client::connect(&mut harness, transport);
        let key = send_flight1(&mut harness, &mut client, build_open(b"/gallery/feed.txt", 0));
        let id = harness.dial_upstream();
        let forwarded = harness.write_upstream(id);
        let path_end = REQUEST_BYTES + usize::from(read_forwarded_header(&forwarded).path_len);
        assert_eq!(&forwarded[REQUEST_BYTES..path_end], b"/feed.txt", "{transport:?}");
        let flag = FLIGHT1_HAS_ROUTE_PAYLOAD;
        let lead = [
            build_head(FLIGHT1_NAK_FOLLOWS, flag, "gallery", &gallery),
            gallery.clone(),
        ]
        .concat();
        assert_eq!(
            client.relay(&mut harness, key, id, &up),
            Seen::Done([lead, up.clone()].concat()),
            "{transport:?}"
        );
        assert_eq!(harness.core.jobs.upstreams.next_id, upstream_rows.len() + 1);
    }
}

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

// Catches made-up names below a closed folder that fill the list of failures, a closed file or folder that reads as a
// missing one in the log or as something else for the client, and a warning for a directory or for a closed folder of an
// upstream
#[cfg(target_os = "linux")]
#[test]
fn closed_folder_warns_once_for_all_names_and_a_closed_folder_of_an_upstream_stays_silent() {
    let mut harness = Harness::with_upstreams(ServerLimits::default(), &["hello:/api=127.0.0.1:9001"]);
    let dir = harness.dir.path().join("hello");
    for folder in ["api", "locked", "open"] {
        std::fs::create_dir_all(dir.join(folder)).unwrap();
    }
    harness.dir.write("hello/locked.bin", b"locked");
    let set_mode = |mode| {
        for name in ["api", "locked", "locked.bin"] {
            std::fs::set_permissions(dir.join(name), std::fs::Permissions::from_mode(mode)).unwrap();
        }
    };
    set_mode(0);
    if std::fs::read_dir(dir.join("api")).is_ok() {
        // The capabilities of root bypass the mode, so the test runs again without them
        let test = "core::tests::statics::closed_folder_warns_once_for_all_names_and_a_closed_folder_of_an_upstream_stays_silent";
        let mut command = Command::new("setpriv");
        command.args(["--bounding-set=-all", "--inh-caps=-all"]);
        let run = command
            .arg(std::env::current_exe().unwrap())
            .args(["--exact", test])
            .output()
            .unwrap();
        let printed = String::from_utf8_lossy(&run.stdout);
        assert!(printed.contains("1 passed"), "{printed}");
        return;
    }
    let log = harness.start_request_log();
    let rows: [(&[u8], &[u8], &str); 5] = [
        (b"hello", b"/open", "app=hello result=not_found"),
        (b"", b"/hello/api/made-up", "app=/ result=not_found"),
        (b"hello", b"/locked/one", "app=hello result=file_error"),
        (b"hello", b"/locked/two/three", "app=hello result=file_error"),
        (b"hello", b"/locked.bin", "app=hello result=file_error"),
    ];
    for (slug, path, _) in rows {
        assert_eq!(
            harness.ask(Transport::Tcp, &build_request(WIRE_OP_QUERY, slug, path, b"", 0)),
            Reply::Bytes(build_gateway_error(TRANSPORT_ERR_NOT_FOUND)),
            "{}",
            String::from_utf8_lossy(path)
        );
    }
    set_mode(0o700);
    assert_eq!(
        harness
            .core
            .shared()
            .run_housekeeping(harness.now + REJECTION_SUMMARY_INTERVAL, 0),
        [
            "warning: static folder /locked of the app 'hello' failed 2 times, last: Permission denied (os error 13)",
            "warning: static file /locked.bin of the app 'hello' failed 1 time, last: Permission denied (os error 13)",
        ]
    );
    let lines =
        rows.map(|(_, _, result)| format!("<6>[nakd] request ip=127.0.0.1 via=tcp early=no op=QUERY {result} bytes=0"));
    assert_eq!(harness.read_request_lines(log), lines);
}

fn build_index(files: &[(&str, &[u8])]) -> Vec<u8> {
    let entries: Vec<AssetEntry<'_>> = (files.iter())
        .map(|(path, bytes)| AssetEntry {
            path,
            len: bytes.len() as u64,
            sha256: Sha256::digest(bytes).into(),
            size: [0; 2],
        })
        .collect();
    encode_asset_index(&entries).unwrap()
}

// The root app with an index over the whole folder and routes for every path, the folder app `gallery` with its index
// and the one file app `notes`, each of the two behind an upstream without a prefix and without `--static`
fn build_indexed_harness(gallery: &[u8], gallery_index: &[u8]) -> Harness {
    let root_index = build_index(&[("/gallery/photos/cat.bin", PHOTO), ("/root.txt", ROOT_FILE)]);
    let dir = TempDir::create("indexed");
    dir.write("index.nak", &build_image_with_assets(&PUBLISHER_KEY, None, &root_index));
    dir.write("index.nakidx", &root_index);
    dir.write("gallery.nak", gallery);
    dir.write("gallery.nakidx", gallery_index);
    dir.write(
        "notes.nak",
        &build_one_file(&PUBLISHER_KEY, "notes", &[("/note.txt", NOTE)]),
    );
    std::fs::create_dir_all(dir.path().join("gallery/photos")).unwrap();
    dir.write("gallery/photos/cat.bin", PHOTO);
    dir.write("gallery/feed.txt", b"a file of the backend");
    dir.write("root.txt", ROOT_FILE);
    let keys = TempDir::create("indexed-keys");
    let options = ServeOptions {
        target: dir.path().to_owned(),
        binds: vec![SERVER.ip()],
        port: Some(SERVER.port()),
        keys: KeyFiles::Publisher(keys.write("publisher.key", &PUBLISHER_KEY)),
        limits: ServerLimits::default(),
        upstreams: vec![format!("gallery={GALLERY_UPSTREAM}"), format!("notes={NOTES_UPSTREAM}")],
        statics: Vec::new(),
        log_requests: false,
    };
    let router = Router::new()
        .query("/*rest", |_| Ok(RouteReply::text("a route")))
        .stream("/*rest", CONTENT_BYTES, |_, _| Ok(()));
    Harness::from_options(dir, keys, &options, Vec::new(), router)
}
