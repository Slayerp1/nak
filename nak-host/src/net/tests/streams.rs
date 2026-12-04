use std::sync::{Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use bytes::Bytes;

use nak_abi::queue::{CQE_MORE, CQE_OUTCOME_OK, CQE_UTF8};
use nak_abi::wire::{CONTENT_BYTES, CONTENT_UTF8, WIRE_OP_STREAM};
use nakd::{Router, SendError, ServerLimits};

use super::*;
use crate::net::test_support::LOAD_WAIT;

const OPEN_TIMEOUT: Duration = Duration::from_secs(10);
const SENT_LEN: usize = 300 * 1024;
const PIECE_LEN: usize = 64 * 1024;
const FLOOD_LEN: usize = 4 * 1024 * 1024;

// Catches a stream that reads past a read of the guest on either transport, a paused stream that a read does not wake,
// a chunk of text that splits a code point, and bytes lost or reordered between the server and the guest
#[test]
fn a_stream_hands_on_only_what_each_read_asks_on_each_transport() {
    let image = counted_loop_image(1);
    let folder = create_folder("streams", &[("index.nak", &image)]);
    let bytes: Bytes = (0..SENT_LEN).map(|at| at as u8).collect();
    let text = Bytes::from("\u{e9}".repeat(2000));
    let sent_bytes = bytes.clone();
    let sent_text = text.clone();
    let router = Router::new()
        .stream("/bytes", CONTENT_BYTES, move |_, writer| {
            writer.try_send_chunk(sent_bytes.clone()).unwrap();
            Ok(())
        })
        .stream("/text", CONTENT_UTF8, move |_, writer| {
            writer.try_send_chunk(sent_text.clone()).unwrap();
            Ok(())
        });
    let server =
        LocalServer::start_with_router(&folder.path, &TEST_KEY, ServerLimits::default(), router);
    let remote = server.parse_link("/");
    for transports in [Transports::QUIC_ONLY, Transports::TCP_ONLY] {
        let (net, loads) = connect_client(transports);
        let read_all = |path: &str, open_len: u32, read_len: u32| {
            net.call(&remote, None, build_open(path, open_len), 1);
            let mut chunks = Vec::new();
            loop {
                let LoadPayload::Call(result) = wait_for_result(&loads).1 else {
                    panic!("a stream ends with results of a call");
                };
                assert_eq!(result.outcome, CQE_OUTCOME_OK);
                let max_len = if chunks.is_empty() {
                    open_len
                } else {
                    read_len
                };
                assert!(
                    result.body.len() <= max_len as usize,
                    "{} past {max_len}",
                    result.body.len()
                );
                let has_more = result.flags & CQE_MORE != 0;
                chunks.push((result.body, result.flags & CQE_UTF8));
                if !has_more {
                    return chunks;
                }
                net.read_stream(1, read_len);
            }
        };
        let chunks = read_all("/bytes", 1000, 64 * 1024);
        assert_eq!(
            chunks
                .iter()
                .flat_map(|chunk| chunk.0.iter().copied())
                .collect::<Vec<_>>(),
            bytes
        );
        assert!(chunks.len() > SENT_LEN / (64 * 1024));
        let chunks = read_all("/text", 5, 5);
        assert!(
            chunks
                .iter()
                .all(|chunk| str::from_utf8(&chunk.0).is_ok() && chunk.1 == CQE_UTF8)
        );
        assert_eq!(
            chunks
                .iter()
                .flat_map(|chunk| chunk.0.iter().copied())
                .collect::<Vec<_>>(),
            text
        );
    }
}

// Catches a stream of 4 MiB that stalls or loses bytes once its window of 512 KiB is spent, on either transport, and a
// server that the guest does not read whose queue does not fill
#[test]
fn a_stream_of_4_mib_arrives_whole_through_its_window_on_each_transport() {
    let image = counted_loop_image(1);
    let folder = create_folder("stream-pressure", &[("index.nak", &image)]);
    let (told, pushes) = mpsc::channel();
    let told = Mutex::new(told);
    let router = Router::new().stream("/flood", CONTENT_BYTES, move |_, writer| {
        let told = told.lock().unwrap().clone();
        thread::spawn(move || {
            let piece = Bytes::from(vec![7u8; PIECE_LEN]);
            let mut pushed = 0;
            let mut has_told = false;
            while pushed < FLOOD_LEN {
                match writer.try_send_chunk(piece.clone()) {
                    Ok(()) => pushed += PIECE_LEN,
                    Err(SendError::Full(_)) if !has_told => {
                        has_told = true;
                        let _ = told.send(true);
                    }
                    Err(SendError::Full(_) | SendError::Busy(_)) => thread::yield_now(),
                    Err(_) => {
                        let _ = told.send(false);
                        return;
                    }
                }
            }
        });
        Ok(())
    });
    let server =
        LocalServer::start_with_router(&folder.path, &TEST_KEY, ServerLimits::default(), router);
    let remote = server.parse_link("/");
    for transports in [Transports::QUIC_ONLY, Transports::TCP_ONLY] {
        let (net, loads) = connect_client(transports);
        net.call(&remote, None, build_open("/flood", 1000), 1);
        let mut read = 0;
        let mut has_more = true;
        let mut is_first = true;
        while has_more {
            let LoadPayload::Call(result) = wait_for_result(&loads).1 else {
                panic!("a stream ends with results of a call");
            };
            assert_eq!(
                result.outcome, CQE_OUTCOME_OK,
                "{transports:?} after {read} bytes"
            );
            if is_first {
                is_first = false;
                assert!(pushes.recv_timeout(LOAD_WAIT).unwrap(), "{transports:?}");
            }
            read += result.body.len();
            has_more = result.flags & CQE_MORE != 0;
            if has_more {
                net.read_stream(1, 64 * 1024);
            }
        }
        assert_eq!(read, FLOOD_LEN);
    }
}

fn build_open(path: &str, recv_len: u32) -> CallRequest {
    CallRequest {
        wire_op: WIRE_OP_STREAM,
        flags: 0,
        instance: 1,
        slug: String::new(),
        path: Bytes::copy_from_slice(path.as_bytes()),
        meta: Vec::new(),
        body: Bytes::new(),
        content_type: 0,
        recv_len,
        timeout: OPEN_TIMEOUT,
        deadline: Instant::now() + OPEN_TIMEOUT,
    }
}
