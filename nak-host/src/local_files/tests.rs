use std::fs;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use bytes::Bytes;

use super::*;
use crate::data_dir::tests::TempDir;
use crate::net::test_support::LOAD_WAIT;
use nak_abi::wire::WIRE_OP_ACTION;

const STREAM_BYTES: usize = 2500;
const CHUNK_BYTES: u32 = 1000;

// Catches a request path that leaves the folder through `..`, a backslash or a drive, which the folder refuses by itself
// whatever the guest side checked before it, and a file outside the folder that reaches the guest
#[test]
fn a_path_out_of_the_folder_does_not_find_a_file_and_the_file_inside_stays_served() {
    let dir = TempDir::create("folder-escape");
    let site = dir.path.join("site");
    fs::create_dir_all(site.join("notes")).unwrap();
    fs::write(dir.path.join("outside.txt"), b"outside").unwrap();
    fs::write(site.join("inside.txt"), b"inside").unwrap();
    let (client, events) = build_client();
    let folder = LocalSource::Folder(Arc::from(site.as_path()));
    let paths = [
        "/notes/../../outside.txt",
        "/../outside.txt",
        "/notes\\..\\..\\outside.txt",
        "/notes/%2e%2e/%2e%2e/outside.txt",
        "/C:/outside.txt",
    ];
    for (ticket, path) in (1..).zip(paths) {
        client.call(&folder, build_request(WIRE_OP_QUERY, path, 1024), ticket);
        let (answered, result) = wait_for_call(&events);
        assert_eq!(answered, ticket);
        assert_eq!(result, build_gateway_error(TRANSPORT_ERR_NOT_FOUND), "{path}");
    }
    client.call(&folder, build_request(WIRE_OP_QUERY, "/inside.txt", 1024), 9);
    let (_, result) = wait_for_call(&events);
    assert_eq!((result.outcome, result.body), (CQE_OUTCOME_OK, b"inside".to_vec()));
}

// Catches a file that a case-insensitive volume opens under another case, whose path then misses the asset index that
// lists the file under its own names
#[test]
fn a_file_of_the_folder_answers_only_under_the_case_of_its_names() {
    let dir = TempDir::create("folder-case");
    fs::create_dir_all(dir.path.join("data")).unwrap();
    fs::write(dir.path.join("data/note.txt"), b"note").unwrap();
    let (client, events) = build_client();
    let folder = LocalSource::Folder(Arc::from(dir.path.as_path()));
    client.call(&folder, build_request(WIRE_OP_QUERY, "/data/note.txt", 1024), 1);
    let (_, result) = wait_for_call(&events);
    assert_eq!((result.outcome, result.body), (CQE_OUTCOME_OK, b"note".to_vec()));
    for (ticket, path) in (2..).zip(["/DATA/NOTE.TXT", "/data/Note.txt", "/Data/note.txt"]) {
        client.call(&folder, build_request(WIRE_OP_QUERY, path, 1024), ticket);
        let (_, result) = wait_for_call(&events);
        assert_eq!(result, build_gateway_error(TRANSPORT_ERR_NOT_FOUND), "{path}");
    }
}

// Catches a stream that sends a chunk the guest did not ask for, one past the end of its file, an end that does not
// follow the last chunk, and a cancelled stream that goes on
#[test]
fn a_stream_of_a_file_sends_one_chunk_per_read_then_its_end_and_stops_on_cancel() {
    let dir = TempDir::create("folder-stream");
    let bytes: Vec<u8> = (0..STREAM_BYTES).map(|at| at as u8).collect();
    fs::write(dir.path.join("feed.bin"), &bytes).unwrap();
    let (client, events) = build_client();
    let folder = LocalSource::Folder(Arc::from(dir.path.as_path()));
    client.call(&folder, build_request(WIRE_OP_STREAM, "/feed.bin", CHUNK_BYTES), 1);
    client.read_stream(1, 0);
    client.read_stream(1, CHUNK_BYTES);
    client.read_stream(1, CHUNK_BYTES);
    let mut received = Vec::new();
    let mut flags = Vec::new();
    while flags.last().is_none_or(|flag| flag & CQE_MORE != 0) {
        let (ticket, result) = wait_for_call(&events);
        assert_eq!(
            (ticket, result.outcome, result.body_len_hint),
            (1, CQE_OUTCOME_OK, STREAM_BYTES as u32)
        );
        received.extend_from_slice(&result.body);
        flags.push(result.flags & CQE_MORE);
    }
    assert_eq!(received, bytes);
    assert_eq!(flags, [CQE_MORE, CQE_MORE, CQE_MORE, 0]);
    client.call(&folder, build_request(WIRE_OP_STREAM, "/feed.bin", CHUNK_BYTES), 2);
    assert_eq!(wait_for_call(&events).0, 2);
    client.cancel(2);
    client.read_stream(2, CHUNK_BYTES);
    client.call(&folder, build_request(WIRE_OP_ACTION, "/save", CHUNK_BYTES), 3);
    let (ticket, result) = wait_for_call(&events);
    assert_eq!(ticket, 3, "the cancelled stream does not send another chunk");
    assert_eq!(result, build_gateway_error(TRANSPORT_ERR_NOT_FOUND));
}

// Catches a picture whose body the folder scans for UTF-8 and flags, which the network thread leaves unflagged
#[test]
fn a_picture_of_a_folder_comes_without_the_utf8_flag_that_a_query_of_the_same_file_gets() {
    let dir = TempDir::create("folder-picture-flags");
    fs::write(dir.path.join("plain.txt"), b"plain text").unwrap();
    let (client, events) = build_client();
    let folder = LocalSource::Folder(Arc::from(dir.path.as_path()));
    client.fetch_picture(&folder, build_request(WIRE_OP_QUERY, "/plain.txt", 1024), 1);
    let (_, picture) = wait_for_call(&events);
    client.call(&folder, build_request(WIRE_OP_QUERY, "/plain.txt", 1024), 2);
    let (_, query) = wait_for_call(&events);
    assert_eq!(picture.body, query.body);
    assert_eq!([picture.flags & CQE_UTF8, query.flags & CQE_UTF8], [0, CQE_UTF8]);
}

// Catches a stop that waits behind the reads queued ahead of it, which holds the exit of nak for every file of a page
#[test]
fn a_stop_returns_before_the_reads_that_wait_behind_the_next_command() {
    let dir = TempDir::create("folder-stop");
    fs::write(dir.path.join("hello.txt"), b"hello").unwrap();
    let folder = LocalSource::Folder(Arc::from(dir.path.as_path()));
    let (commands, received) = mpsc::channel();
    for ticket in [1, 2] {
        commands.send(build_call(&folder, WIRE_OP_QUERY, ticket, 1)).unwrap();
    }
    commands.send(LocalCommand::Stop).unwrap();
    commands.send(build_call(&folder, WIRE_OP_QUERY, 3, 1)).unwrap();
    let (results, events) = mpsc::channel();
    run_local_loop(&received, &results, &WakeProxy::default());
    assert!(events.try_recv().is_err(), "the stop returns ahead of the queued reads");
}

// Catches a cancel that arrives behind a queued query, picture or stream open of its ticket or instance and leaves it to
// read its file and answer, so a closed View pays for the reads of the pictures it asked for
#[test]
fn a_cancel_drops_the_queued_calls_of_its_ticket_and_instance_before_their_reads() {
    let dir = TempDir::create("folder-cancel");
    fs::write(dir.path.join("hello.txt"), b"hello").unwrap();
    let folder = LocalSource::Folder(Arc::from(dir.path.as_path()));
    let (commands, received) = mpsc::channel();
    let picture = LocalCommand::Call {
        ticket: 4,
        source: folder.clone(),
        request: Box::new(build_request_of(WIRE_OP_QUERY, "/hello.txt", 1024, 2)),
        is_picture: true,
    };
    let queued = [
        build_call(&folder, WIRE_OP_QUERY, 1, 1),
        build_call(&folder, WIRE_OP_QUERY, 2, 1),
        LocalCommand::Cancel { ticket: 2 },
        build_call(&folder, WIRE_OP_QUERY, 3, 2),
        picture,
        build_call(&folder, WIRE_OP_STREAM, 5, 2),
        LocalCommand::CancelInstance { instance: 2 },
        build_call(&folder, WIRE_OP_QUERY, 6, 3),
    ];
    for command in queued {
        commands.send(command).unwrap();
    }
    drop(commands);
    let (results, events) = mpsc::channel();
    run_local_loop(&received, &results, &WakeProxy::default());
    let answered: Vec<u64> = events.try_iter().map(|event| event.ticket).collect();
    assert_eq!(answered, [1, 6]);
}

fn build_client() -> (LocalFiles, Receiver<NetEvent>) {
    let (results, events) = mpsc::channel();
    (LocalFiles::new(results, WakeProxy::default()), events)
}

fn build_request(wire_op: u8, path: &str, recv_len: u32) -> CallRequest {
    build_request_of(wire_op, path, recv_len, 1)
}

pub(super) fn build_request_of(wire_op: u8, path: &str, recv_len: u32, instance: u64) -> CallRequest {
    CallRequest {
        wire_op,
        flags: 0,
        instance,
        slug: String::new(),
        path: Bytes::copy_from_slice(path.as_bytes()),
        meta: Vec::new(),
        body: Bytes::new(),
        content_type: 0,
        recv_len,
        timeout: Duration::from_secs(1),
        deadline: Instant::now(),
        takes_digest: false,
        renews_deadline: false,
    }
}

fn build_call(folder: &LocalSource, wire_op: u8, ticket: u64, instance: u64) -> LocalCommand {
    LocalCommand::Call {
        ticket,
        source: folder.clone(),
        request: Box::new(build_request_of(wire_op, "/hello.txt", 1024, instance)),
        is_picture: false,
    }
}

fn wait_for_call(events: &Receiver<NetEvent>) -> (u64, CallResult) {
    let event = events.recv_timeout(LOAD_WAIT).expect("the folder thread answers");
    let NetEventKind::Call(result) = event.kind else {
        panic!("the folder thread answers with the result of a call");
    };
    (event.ticket, result)
}
