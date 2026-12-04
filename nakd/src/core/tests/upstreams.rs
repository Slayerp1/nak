use std::io::{self, ErrorKind, Write};
use std::time::Duration;

use quinn_proto::{ClientConfig, ReadError};

use nak_abi::wire::{
    ERR_VIEW_CLOSED, MAX_RESPONSE_LEN, MAX_SQE_SEND_BYTES_PER_FRAME, OUTCOME_APP_ERROR,
    OUTCOME_GATEWAY_ERROR, TRANSPORT_ERR_BUSY, TRANSPORT_ERR_PROTOCOL_ERROR,
    TRANSPORT_ERR_REQUEST_TOO_LARGE, TRANSPORT_ERR_TIMEOUT, TRANSPORT_ERR_UPSTREAM_UNAVAILABLE,
    WIRE_OP_STREAM, validate_upstream_request_header,
};

use super::memory::{count_parked_bodies, fill_memory_of_another_ip, fill_share_of_address};
use super::*;
use crate::limits::{BODY_TIMEOUT, IpCounters, REJECTION_SUMMARY_INTERVAL};
use crate::router::Reply as RouteReply;
use crate::test_support::NOW;
use crate::upstream::{ForwardedHead, encode_request};

pub(super) const UPSTREAM: &str = "127.0.0.1:9001";
pub(super) const PREFIXED: &str = "hello:/up=127.0.0.1:9001";
const BODY_16_MIB: usize = MAX_SQE_SEND_BYTES_PER_FRAME as usize;
const GATE_BODY: usize = 1 << 20;
const TEST_RESPONSE_CAP: u32 = 256 * 1024;

#[test]
fn a_prefix_sends_its_requests_upstream_and_the_rest_of_its_app_reads_files_or_answers_not_found() {
    for transport in [Transport::Quic, Transport::Tcp] {
        let mut harness = Harness::with_upstreams(
            ServerLimits::default(),
            &["hello:/api=127.0.0.1:9001", "[::1]:9002"],
        );
        std::fs::create_dir_all(harness.dir.path().join("hello/api")).unwrap();
        harness.dir.write("hello/api/hidden.txt", b"hidden");
        harness.dir.write("hello/apix", b"apix file");
        harness.dir.write("root.txt", b"root file");
        let up = build_reply(OUTCOME_OK, CONTENT_UTF8, 0, b"up");
        let routed: [(u8, &[u8], &[u8], &str); 6] = [
            (WIRE_OP_QUERY, b"hello", b"/api", "127.0.0.1:9001"),
            (WIRE_OP_QUERY, b"hello", b"/api/feed?x=1", "127.0.0.1:9001"),
            (
                WIRE_OP_QUERY,
                b"hello",
                b"/api/hidden.txt",
                "127.0.0.1:9001",
            ),
            (WIRE_OP_QUERY, b"", b"/root.txt", "[::1]:9002"),
            (WIRE_OP_ACTION, b"", b"/pay", "[::1]:9002"),
            (WIRE_OP_STREAM, b"", b"/chat", "[::1]:9002"),
        ];
        for (op, slug, path, address) in routed {
            let row = format!(
                "{transport:?} {op} {slug:?} {}",
                String::from_utf8_lossy(path)
            );
            let mut client = Client::connect(&mut harness, transport);
            let key = client.send(&mut harness, &build_request(op, slug, path, b"", 0));
            let id = harness.dial_upstream();
            assert_eq!(harness.find_upstream_address(id).unwrap(), address, "{row}");
            let forwarded = harness.write_upstream(id);
            let header = read_forwarded_header(&forwarded);
            assert_eq!((header.wire_op, header.slug_len), (op, 0), "{row}");
            let path_end = REQUEST_SIZE + usize::from(header.path_len);
            assert_eq!(&forwarded[REQUEST_SIZE..path_end], path, "{row}");
            assert_eq!(
                client.relay(&mut harness, key, id, &up),
                Seen::Done(up.clone()),
                "{row}"
            );
        }
        let files: [(u8, &[u8], Vec<u8>); 4] = [
            (WIRE_OP_QUERY, b"/apix", build_unary_ok(b"apix file")),
            (
                WIRE_OP_QUERY,
                b"/absent",
                build_gateway_error(TRANSPORT_ERR_NOT_FOUND),
            ),
            (
                WIRE_OP_ACTION,
                b"/pay",
                build_gateway_error(TRANSPORT_ERR_NOT_FOUND),
            ),
            (
                WIRE_OP_STREAM,
                b"/chat",
                build_gateway_error(TRANSPORT_ERR_NOT_FOUND),
            ),
        ];
        for (op, path, expected) in files {
            let request = build_request(op, b"hello", path, b"", 0);
            assert_eq!(
                harness.ask(transport, &request),
                Reply::Bytes(expected),
                "{transport:?} {op}"
            );
        }
        let mut client = Client::connect(&mut harness, transport);
        let head = build_request(WIRE_OP_ACTION, b"hello", b"/pay", b"", 1 << 20);
        let key = client.send_open(&mut harness, &head);
        assert_eq!(harness.core.shared().waiting_request_bytes(), 0);
        assert_eq!(
            client.read(&mut harness, key),
            Seen::Done(build_gateway_error(TRANSPORT_ERR_NOT_FOUND))
        );
        assert!(harness.core.jobs.upstreams.conns.is_empty());
        assert_eq!(harness.core.jobs.upstreams.next_id, routed.len());
    }
}

#[test]
fn the_folders_that_the_upstreams_take_over_answer_not_found_on_every_static_path_that_reaches_them()
 {
    let mut harness = Harness::with_upstreams(
        ServerLimits::default(),
        &["hello:/api=127.0.0.1:9001", "large=127.0.0.1:9003"],
    );
    std::fs::create_dir_all(harness.dir.path().join("hello/api")).unwrap();
    harness.dir.write("hello/api/hidden.txt", b"hidden");
    harness.dir.write("hello/apix.txt", b"beside");
    std::fs::create_dir_all(harness.dir.path().join("large")).unwrap();
    harness.dir.write("large/file.txt", b"large file");
    let not_found = build_gateway_error(TRANSPORT_ERR_NOT_FOUND);
    let beside = build_unary_ok(b"beside");
    let mut rows: Vec<(&[u8], &[u8], &[u8])> = vec![
        (b"", b"/hello/api/hidden.txt", &not_found),
        (b"", b"/large/file.txt", &not_found),
        (b"", b"/hello/apix.txt", &beside),
        (b"hello", b"/apix.txt", &beside),
    ];
    #[cfg(windows)]
    rows.push((b"hello", b"/API/hidden.txt", &not_found));
    #[cfg(unix)]
    {
        let dir = harness.dir.path();
        std::os::unix::fs::symlink(dir.join("hello/api"), dir.join("hello/link")).unwrap();
        rows.push((b"hello", b"/link/hidden.txt", &not_found));
    }
    for (slug, path, expected) in rows {
        let request = build_request(WIRE_OP_QUERY, slug, path, b"", 0);
        assert_eq!(
            harness.ask(Transport::Quic, &request),
            Reply::Bytes(expected.to_vec()),
            "{slug:?} {}",
            String::from_utf8_lossy(path)
        );
    }
}

#[test]
fn an_app_folder_that_is_a_link_reaches_the_hidden_folder_of_another_app_and_finds_it_hidden() {
    for (real, link) in [("hello", "large"), ("large", "hello")] {
        let mut harness =
            Harness::with_upstreams(ServerLimits::default(), &["hello:/api=127.0.0.1:9001"]);
        let dir = harness.dir.path().to_owned();
        std::fs::create_dir_all(dir.join(real).join("api")).unwrap();
        harness
            .dir
            .write(&format!("{real}/api/hidden.txt"), b"hidden");
        harness.dir.write(&format!("{real}/beside.txt"), b"beside");
        link_folder(&dir.join(link), &dir.join(real));
        let not_found = build_gateway_error(TRANSPORT_ERR_NOT_FOUND);
        let beside = build_unary_ok(b"beside");
        let rows: [(&[u8], &[u8], &[u8]); 3] = [
            (b"large", b"/api/hidden.txt", &not_found),
            (b"", b"/large/api/hidden.txt", &not_found),
            (b"large", b"/beside.txt", &beside),
        ];
        for (slug, path, expected) in rows {
            let request = build_request(WIRE_OP_QUERY, slug, path, b"", 0);
            assert_eq!(
                harness.ask(Transport::Quic, &request),
                Reply::Bytes(expected.to_vec()),
                "{link} -> {real} {slug:?} {}",
                String::from_utf8_lossy(path)
            );
        }
    }
}

#[test]
fn the_forwarded_request_carries_the_path_verbatim_the_client_ip_and_the_early_mark_of_a_query() {
    let mut harness = Harness::with_upstreams(ServerLimits::default(), &[UPSTREAM]);
    let meta = build_meta(b"lang", b"el");
    let body: Vec<u8> = (0..BODY_16_MIB).map(|index| (index % 251) as u8).collect();
    let rows: [(Transport, Vec<u8>, &[u8]); 4] = [
        (
            Transport::Quic,
            build_request(WIRE_OP_QUERY, b"", b"/feed?q=%20a", &meta, 0),
            b"",
        ),
        (
            Transport::Tcp,
            build_request(WIRE_OP_ACTION, b"", b"/upload", b"", body.len() as u32),
            &body,
        ),
        (
            Transport::Quic,
            build_request(WIRE_OP_ACTION, b"", b"/upload", b"", body.len() as u32),
            &body,
        ),
        (
            Transport::Tcp,
            build_request(WIRE_OP_STREAM, b"", b"/chat/room-1", b"", 3),
            b"abc",
        ),
    ];
    for (transport, head, body) in rows {
        let mut client = Client::connect(&mut harness, transport);
        let key = client.send(&mut harness, &[head.as_slice(), body].concat());
        let id = harness.dial_upstream();
        let forwarded = harness.write_upstream(id);
        let header = read_forwarded_header(&forwarded);
        assert_eq!(validate_upstream_request_header(&header), Ok(()));
        let client_header = RequestHeader::from_le_bytes(head[..REQUEST_SIZE].try_into().unwrap());
        let path_end = REQUEST_SIZE + usize::from(header.path_len);
        let meta_end = path_end + usize::from(header.meta_len);
        assert_eq!(
            &forwarded[REQUEST_SIZE..path_end],
            &head[REQUEST_SIZE..REQUEST_SIZE + usize::from(client_header.path_len)]
        );
        let client_meta = &head[REQUEST_SIZE + usize::from(client_header.path_len)..];
        let gateway = [
            &13u16.to_le_bytes()[..],
            &9u16.to_le_bytes(),
            b"nak-client-ip",
            b"127.0.0.1",
        ]
        .concat();
        assert_eq!(
            &forwarded[path_end..meta_end],
            &[client_meta, &gateway].concat()[..]
        );
        assert_eq!(&forwarded[meta_end..], body);
        assert_eq!(header.body_len as usize, body.len());
        let up = build_reply(OUTCOME_OK, CONTENT_BYTES, 7, b"ok");
        assert_eq!(client.relay(&mut harness, key, id, &up), Seen::Done(up));
    }

    let config = build_client_quic_config(None, Arc::new(SystemClock)).unwrap();
    let mut warm = harness.connect_quic(config.clone());
    assert!(matches!(
        harness.ask_quic(
            &mut warm,
            &build_request(WIRE_OP_LIST_APPS, b"", b"", b"", 0)
        ),
        Reply::Bytes(_)
    ));
    let mut early = harness.start_quic(config);
    let stream = early.write(
        &mark_early(build_request(WIRE_OP_QUERY, b"", b"/feed", b"", 0)),
        true,
    );
    harness.pump_quic(&mut early);
    assert!(early.connection.accepted_0rtt());
    let id = harness.dial_upstream();
    let forwarded = harness.write_upstream(id);
    let header = read_forwarded_header(&forwarded);
    assert_eq!(header.flags, 0);
    assert!(forwarded.ends_with(b"nak-early-data1"));
    let mut early = Client::from_link(Link::Quic(early));
    let retry = build_reply(OUTCOME_RETRY_1RTT, 0, 0, b"");
    assert_eq!(
        early.relay(&mut harness, Key::Quic(stream), id, &retry),
        Seen::Done(retry.clone()),
        "an early request gets the retry of its upstream"
    );

    for transport in [Transport::Quic, Transport::Tcp] {
        let (_, seen) = ask_upstream(
            &mut harness,
            transport,
            &build_request(WIRE_OP_QUERY, b"", b"/feed", b"", 0),
            &retry,
        );
        assert_eq!(
            seen,
            Seen::Done(build_gateway_error(TRANSPORT_ERR_PROTOCOL_ERROR)),
            "{transport:?} a retry to a 1-RTT request"
        );
    }
}

#[test]
fn an_upstream_that_fails_before_or_after_its_head_answers_a_gateway_error_or_resets_the_stream() {
    let query = build_request(WIRE_OP_QUERY, b"", b"/feed", b"", 0);
    let stream = build_request(WIRE_OP_STREAM, b"", b"/feed", b"", 0);
    let unary_cap = TEST_RESPONSE_CAP as usize;
    let mut bad_head = build_reply(OUTCOME_OK, 0, 0, b"");
    bad_head[1] = 1;
    let unknown_length = |outcome: u8| {
        let mut head = build_reply(outcome, 0, 0, b"");
        head[8..12].copy_from_slice(&u32::MAX.to_le_bytes());
        head
    };
    let past_cap = [unknown_length(OUTCOME_OK), vec![7; unary_cap + 1]].concat();
    let app_error_past_cap = [unknown_length(OUTCOME_APP_ERROR), vec![7; unary_cap + 1]].concat();
    let exact = [unknown_length(OUTCOME_OK), vec![7; unary_cap]].concat();
    let finite = build_reply(OUTCOME_OK, 0, 0, b"hello");
    let row = |name, request, reply, ends_with_eof, expected| FailureRow {
        name,
        request,
        reply,
        ends_with_eof,
        expected,
    };
    let rows = [
        row(
            "a head that fails its check",
            &query,
            bad_head,
            false,
            Seen::Done(build_gateway_error(TRANSPORT_ERR_PROTOCOL_ERROR)),
        ),
        row(
            "a byte past a finite body",
            &query,
            [finite.clone(), b"!".to_vec()].concat(),
            false,
            Seen::Done(finite.clone()),
        ),
        row(
            "a short finite body",
            &query,
            finite[..finite.len() - 2].to_vec(),
            true,
            Seen::Reset(finite[..finite.len() - 2].to_vec(), ERR_CANCELLED),
        ),
        row(
            "an EOF before the head",
            &query,
            finite[..5].to_vec(),
            true,
            Seen::Done(build_gateway_error(TRANSPORT_ERR_UPSTREAM_UNAVAILABLE)),
        ),
        row(
            "a unary body of u32::MAX past the cap",
            &query,
            past_cap,
            false,
            Seen::Reset(Vec::new(), ERR_CANCELLED),
        ),
        row(
            "the error body of a refused stream past the cap",
            &stream,
            app_error_past_cap,
            false,
            Seen::Reset(Vec::new(), ERR_CANCELLED),
        ),
        row(
            "a unary body of u32::MAX of exactly the cap",
            &query,
            exact.clone(),
            true,
            Seen::Done(exact),
        ),
    ];
    for transport in [Transport::Quic, Transport::Tcp] {
        for FailureRow {
            name,
            request,
            reply,
            ends_with_eof,
            expected,
        } in &rows
        {
            let mut harness = Harness::with_upstreams(ServerLimits::default(), &[UPSTREAM]);
            assert_eq!(
                harness.core.jobs.upstreams.max_response_len,
                MAX_RESPONSE_LEN
            );
            harness.core.jobs.upstreams.max_response_len = TEST_RESPONSE_CAP;
            let mut client = Client::connect(&mut harness, transport);
            let key = client.send(&mut harness, request);
            let id = harness.dial_upstream();
            harness.write_upstream(id);
            let mut seen = client.relay(&mut harness, key, id, reply);
            if *ends_with_eof {
                seen = client.end_with_eof(&mut harness, key, id);
            }
            let row = format!("{transport:?} {name}");
            match expected {
                Seen::Reset(_, code) => {
                    let Seen::Reset(_, seen_code) = seen else {
                        panic!("{row} {seen:?}");
                    };
                    assert_eq!(seen_code, *code, "{row}");
                }
                expected => assert_eq!(&seen, expected, "{row}"),
            }
            let summary = harness.take_summary();
            let is_failure = !name.contains("exactly");
            assert_eq!(
                summary
                    .iter()
                    .any(|line| line.starts_with("upstream 127.0.0.1:9001 failed 1 time")),
                is_failure,
                "{row} {summary:?}"
            );
            assert!(
                !harness.core.jobs.upstreams.conns.contains_key(&id),
                "{row}"
            );
        }

        let mut harness = Harness::with_upstreams(ServerLimits::default(), &[UPSTREAM]);
        let mut client = Client::connect(&mut harness, transport);
        let key = client.send(&mut harness, &query);
        let id = harness.find_dial();
        let refused = io::Error::from(ErrorKind::ConnectionRefused);
        harness
            .core
            .handle_upstream_failed(id, &refused, harness.now);
        assert_eq!(
            client.read(&mut harness, key),
            Seen::Done(build_gateway_error(TRANSPORT_ERR_UPSTREAM_UNAVAILABLE)),
            "{transport:?} a refused dial"
        );
        let summary = harness.take_summary();
        assert!(
            summary.iter().any(
                |line| line.starts_with("upstream 127.0.0.1:9001 failed 1 time")
                    && line.contains(&refused.to_string())
            ),
            "{summary:?}"
        );
    }
}

#[test]
fn an_eof_ends_a_live_stream_and_a_unary_body_of_unknown_length_with_a_fin_and_without_a_failure() {
    let mut unknown = build_reply(OUTCOME_OK, CONTENT_UTF8, 0, b"");
    unknown[8..12].copy_from_slice(&u32::MAX.to_le_bytes());
    let past_cap = vec![3u8; TEST_RESPONSE_CAP as usize + 1];
    let rows: [(u8, &[u8]); 2] = [
        (WIRE_OP_QUERY, b"partial body"),
        (WIRE_OP_STREAM, &past_cap),
    ];
    for transport in [Transport::Quic, Transport::Tcp] {
        for (op, body) in rows {
            let mut harness = Harness::with_upstreams(ServerLimits::default(), &[UPSTREAM]);
            harness.core.jobs.upstreams.max_response_len = TEST_RESPONSE_CAP;
            let mut client = Client::connect(&mut harness, transport);
            let key = client.send(&mut harness, &build_request(op, b"", b"/feed", b"", 0));
            let id = harness.dial_upstream();
            harness.write_upstream(id);
            let reply = [unknown.as_slice(), body].concat();
            assert!(matches!(
                client.relay(&mut harness, key, id, &reply),
                Seen::Open(_)
            ));
            assert_eq!(
                client.end_with_eof(&mut harness, key, id),
                Seen::Done(reply),
                "{transport:?} {op}"
            );
            assert!(harness.take_summary().is_empty());
        }
    }
}

#[test]
fn a_response_that_completes_while_the_body_still_writes_stops_the_write_and_an_early_head_keeps_the_body_counted()
 {
    for transport in [Transport::Quic, Transport::Tcp] {
        let mut harness = Harness::with_upstreams(ServerLimits::default(), &[UPSTREAM]);
        let body = vec![5u8; BODY_16_MIB];
        let request = build_upload(WIRE_OP_ACTION, b"/upload", &body);
        let mut client = Client::connect(&mut harness, transport);
        let key = client.send(&mut harness, &request);
        let id = harness.dial_upstream();
        let mut taken = Vec::new();
        let state = harness.core.poll_upstream_bytes(
            id,
            &mut CappedWriter::new(&mut taken, 1 << 20),
            harness.now,
        );
        assert_eq!(state, UpstreamState::Blocked);
        let unwritten = request.len() - taken.len();
        let head = build_reply(OUTCOME_OK, 0, 0, b"done");
        assert_eq!(
            harness.feed_upstream(id, &head[..RESPONSE_SIZE]),
            RESPONSE_SIZE
        );
        assert!(
            harness.core.shared().memory_used() >= unwritten,
            "{transport:?} the unwritten part of the body stays counted"
        );
        assert!(matches!(
            client.read(&mut harness, key),
            Seen::Open(bytes) if bytes == head[..RESPONSE_SIZE]
        ));
        let rest = &head[RESPONSE_SIZE..];
        assert_eq!(harness.feed_upstream(id, rest), rest.len());
        assert!(
            !harness.core.jobs.upstreams.conns.contains_key(&id),
            "{transport:?} the last byte closes the socket before the client reads it"
        );
        assert!(
            harness.core.shared().memory_used() < 1 << 20,
            "{transport:?}"
        );
        assert_eq!(
            harness
                .core
                .poll_upstream_bytes(id, &mut Vec::new(), harness.now),
            UpstreamState::Closed
        );
        assert_eq!(client.read(&mut harness, key), Seen::Done(head.clone()));
    }
}

#[test]
fn a_write_error_drops_the_request_and_a_response_already_sent_still_reaches_the_client() {
    let failing = io::Error::from(ErrorKind::ConnectionReset);
    for transport in [Transport::Quic, Transport::Tcp] {
        for has_response in [true, false] {
            let mut harness = Harness::with_upstreams(ServerLimits::default(), &[UPSTREAM]);
            let body = vec![9u8; 1 << 20];
            let mut client = Client::connect(&mut harness, transport);
            let key = client.send(
                &mut harness,
                &build_upload(WIRE_OP_ACTION, b"/upload", &body),
            );
            let id = harness.dial_upstream();
            let before = harness.core.shared().memory_used();
            assert!(before >= body.len());
            let state = harness.core.poll_upstream_bytes(
                id,
                &mut FailingWriter(Some(failing.kind())),
                harness.now,
            );
            assert_eq!(state, UpstreamState::ReadOnce);
            assert!(harness.core.shared().memory_used() < before - body.len() / 2);
            let row = format!("{transport:?} a response {has_response}");
            if has_response {
                let reply = build_reply(OUTCOME_APP_ERROR, 0, 413, b"too large");
                assert_eq!(
                    client.relay(&mut harness, key, id, &reply),
                    Seen::Done(reply),
                    "{row}"
                );
                assert!(harness.take_summary().is_empty(), "{row}");
            } else {
                let would_block = io::Error::from(ErrorKind::WouldBlock);
                harness
                    .core
                    .handle_upstream_failed(id, &would_block, harness.now);
                assert_eq!(
                    client.read(&mut harness, key),
                    Seen::Done(build_gateway_error(TRANSPORT_ERR_UPSTREAM_UNAVAILABLE)),
                    "{row}"
                );
                let summary = harness.take_summary();
                assert!(
                    summary[0].contains(&failing.to_string()),
                    "{row} {summary:?}"
                );
            }
        }
    }
}

#[test]
fn a_parked_upstream_read_counts_as_a_reply_read_and_resumes_on_its_client_and_at_the_gate_of_reads()
 {
    let body = vec![4u8; 3 * 64 * 1024];
    let reply = build_reply(OUTCOME_OK, CONTENT_BYTES, 0, &body);
    for transport in [Transport::Quic, Transport::Tcp] {
        let mut harness = Harness::with_upstreams(ServerLimits::default(), &[UPSTREAM]);
        let mut client = Client::connect(&mut harness, transport);
        let key = client.send(
            &mut harness,
            &build_request(WIRE_OP_QUERY, b"", b"/feed", b"", 0),
        );
        let id = harness.dial_upstream();
        harness.write_upstream(id);
        assert_eq!(
            harness.feed_upstream(id, &reply[..RESPONSE_SIZE]),
            RESPONSE_SIZE
        );

        let mut filler = harness
            .core
            .shared()
            .admit_tcp(IpKey::from_ip(CLIENT.ip()), harness.now)
            .unwrap();
        client.read(&mut harness, key);
        filler.sync_memory(harness.core.shared().rules().ip_cap, 0);
        assert_eq!(
            harness.core.poll_upstream_read(id, harness.now),
            0,
            "{transport:?}"
        );
        assert!(harness.core.jobs.upstreams.conns[&id].is_parked_at_gate());
        assert_eq!(
            harness.core.poll_upstream_read(id, harness.now),
            0,
            "{transport:?}"
        );
        let queued: Vec<String> = harness
            .core
            .shared()
            .run_housekeeping(harness.now, 0)
            .into_iter()
            .filter(|line| line.starts_with("queued "))
            .collect();
        assert_eq!(
            queued,
            ["queued 1 operation (reply_read=1)"],
            "{transport:?}"
        );
        let deadline = harness.core.jobs.upstreams.conns[&id].deadline;
        assert_eq!(
            deadline, None,
            "{transport:?} the clock stands while the read waits"
        );
        while harness.poll_ready_id().is_some() {}
        filler.sync_memory(0, 0);
        harness.core.resume_memory_paused(harness.now);
        assert_eq!(harness.next_ready_upstream(), id, "{transport:?} the gate");
        drop(filler);

        let mut fed = RESPONSE_SIZE;
        fed += harness.feed_upstream(id, &reply[fed..]);
        let parked = fed;
        if transport == Transport::Tcp {
            assert!(parked < reply.len(), "{transport:?} {parked}");
            assert_eq!(harness.core.poll_upstream_read(id, harness.now), 0);
            while harness.poll_ready_id().is_some() {}
            client.read(&mut harness, key);
            assert_eq!(
                harness.next_ready_upstream(),
                id,
                "{transport:?} the client"
            );
        }
        assert_eq!(
            client.relay(&mut harness, key, id, &reply[fed..]),
            Seen::Done(reply.clone()),
            "{transport:?}"
        );
    }
}

#[test]
fn a_chunk_counts_before_the_next_socket_of_the_turn_reads_so_the_second_socket_parks_at_the_cap() {
    for transport in [Transport::Quic, Transport::Tcp] {
        let mut harness = Harness::with_upstreams(ServerLimits::default(), &[UPSTREAM]);
        let mut first = Client::connect_at(
            &mut harness,
            transport,
            SocketAddr::new(CLIENT.ip(), 50_101),
        );
        let mut second = Client::connect_at(
            &mut harness,
            transport,
            SocketAddr::new(CLIENT.ip(), 50_102),
        );
        let request = build_request(WIRE_OP_QUERY, b"", b"/feed", b"", 0);
        let first_key = first.send(&mut harness, &request);
        let first_id = harness.dial_upstream();
        let second_key = second.send(&mut harness, &request);
        let second_id = harness.dial_upstream();
        let reply = build_reply(OUTCOME_OK, 0, 0, &vec![1u8; 4 * 64 * 1024]);
        for id in [first_id, second_id] {
            harness.write_upstream(id);
            assert_eq!(
                harness.feed_upstream(id, &reply[..RESPONSE_SIZE]),
                RESPONSE_SIZE
            );
        }
        first.read(&mut harness, first_key);
        second.read(&mut harness, second_key);
        let shared = harness.core.shared().clone();
        let ip_cap = shared.rules().ip_cap;
        let mut filler = shared
            .admit_tcp(IpKey::from_ip(CLIENT.ip()), harness.now)
            .unwrap();
        let before = filler.ip_counters().unwrap().memory();
        filler.sync_memory(ip_cap - before - 1024, 0);
        assert!(harness.core.poll_upstream_read(first_id, harness.now) > 0);
        let chunk = harness.core.poll_upstream_read(first_id, harness.now);
        harness.core.handle_upstream_bytes(
            first_id,
            &reply[RESPONSE_SIZE..RESPONSE_SIZE + chunk],
            harness.now,
        );
        assert_eq!(
            harness.core.poll_upstream_read(second_id, harness.now),
            0,
            "{transport:?} the second socket reads a counter that holds the chunk"
        );
        assert!(harness.core.jobs.upstreams.conns[&second_id].is_parked_at_gate());
        drop(filler);
    }
}

#[test]
fn an_upstream_socket_that_passed_read_reads_its_chunk_beside_an_ask_of_another_thread_in_that_line_and_asks_again_for_the_next()
 {
    let reply = build_reply(OUTCOME_OK, CONTENT_BYTES, 0, &vec![4u8; 3 * 64 * 1024]);
    for transport in [Transport::Quic, Transport::Tcp] {
        let mut harness = Harness::with_upstreams(ServerLimits::default(), &[UPSTREAM]);
        let shared = harness.core.shared().clone();
        let mut client = Client::connect(&mut harness, transport);
        let key = client.send(
            &mut harness,
            &build_request(WIRE_OP_QUERY, b"", b"/feed", b"", 0),
        );
        let id = harness.dial_upstream();
        harness.write_upstream(id);
        assert_eq!(
            harness.feed_upstream(id, &reply[..RESPONSE_SIZE]),
            RESPONSE_SIZE
        );
        client.read(&mut harness, key);
        let mut filler = fill_memory_of_another_ip(&harness, 0);
        assert_eq!(
            harness.core.poll_upstream_read(id, harness.now),
            0,
            "{transport:?}"
        );
        let other = park_in_server_line(&shared, 1, IpKey::V4(10), AskTest::Read);
        filler.sync_memory(0, 0);
        harness.core.resume_memory_paused(harness.now);
        assert_eq!(
            shared.line_count(Gate::Read),
            1,
            "{transport:?} the ask of the other thread waits"
        );
        let chunk = harness.core.poll_upstream_read(id, harness.now);
        assert!(chunk > 0, "{transport:?} the pass covers one chunk");
        harness.core.handle_upstream_bytes(
            id,
            &reply[RESPONSE_SIZE..RESPONSE_SIZE + chunk],
            harness.now,
        );
        client.read(&mut harness, key);
        assert_eq!(
            harness.core.poll_upstream_read(id, harness.now),
            0,
            "{transport:?} the next chunk asks again"
        );
        assert!(harness.core.jobs.upstreams.conns[&id].is_parked_at_gate());
        assert_eq!(shared.line_count(Gate::Read), 2, "{transport:?}");
        drop((other, filler));
    }
}

#[test]
fn a_client_that_does_not_read_holds_its_upstream_to_the_window_of_its_stream() {
    let body = vec![2u8; 8 << 20];
    let reply = build_reply(OUTCOME_OK, 0, 0, &body);
    for transport in [Transport::Quic, Transport::Tcp] {
        let mut harness = Harness::with_upstreams(ServerLimits::default(), &[UPSTREAM]);
        let mut client = Client::connect(&mut harness, transport);
        let key = client.send(
            &mut harness,
            &build_request(WIRE_OP_QUERY, b"", b"/feed", b"", 0),
        );
        let id = harness.dial_upstream();
        harness.write_upstream(id);
        let mut fed = 0;
        for _ in 0..64 {
            fed += harness.feed_upstream(id, &reply[fed..]);
            match &mut client.link {
                Link::Quic(quic) => harness.pump_quic(quic),
                Link::Tcp(tcp, events) => events.extend(harness.pump_tcp(tcp)),
            }
        }
        assert!(fed < 2 << 20, "{transport:?} {fed} bytes left the upstream");
        assert!(
            harness.core.shared().memory_used() < 2 << 20,
            "{transport:?} {}",
            harness.core.shared().memory_used()
        );
        while harness.poll_ready_id().is_some() {}
        assert_eq!(
            harness.core.poll_upstream_read(id, harness.now),
            0,
            "{transport:?}"
        );
        for _ in 0..3 {
            client.read(&mut harness, key);
        }
        let ready: Vec<UpstreamId> = std::iter::from_fn(|| harness.poll_ready_id()).collect();
        assert!(
            ready.contains(&id),
            "{transport:?} the read resumes where the stream pulls"
        );
        assert_eq!(
            client.relay(&mut harness, key, id, &reply[fed..]),
            Seen::Done(reply.clone()),
            "{transport:?}"
        );
    }
}

#[test]
fn an_upstream_of_single_bytes_to_a_tcp_stream_without_credit_leaves_the_mux_queue_short() {
    let mut harness = Harness::with_upstreams(ServerLimits::default(), &[UPSTREAM]);
    let mut client = harness.connect_tcp();
    let stream = client
        .link
        .mux_mut()
        .open_stream(build_request(WIRE_OP_QUERY, b"", b"/feed", b"", 0), 0, true)
        .unwrap();
    harness.pump_tcp(&mut client);
    let id = harness.dial_upstream();
    harness.write_upstream(id);
    let body: Vec<u8> = (0..64u8).collect();
    let reply = build_reply(OUTCOME_OK, 0, 0, &body);
    let mut fed = 0;
    let mut events = Vec::new();
    for _ in 0..reply.len() {
        if fed < reply.len() {
            fed += harness.feed_upstream(id, &reply[fed..(fed + 1)]);
        }
        events.extend(harness.pump_tcp(&mut client));
        let queued = harness.core.tcp[&client.id]
            .link
            .mux()
            .queued_send_len(stream);
        assert!(queued <= RESPONSE_SIZE + 1, "{queued}");
    }
    assert!(
        fed < reply.len(),
        "the upstream stops at the queue of the stream, {fed}"
    );
    client
        .link
        .mux_mut()
        .on_bytes_consumed(stream, 0, MUX_FILE_INITIAL_CREDIT, true, harness.now);
    let mut client = Client::from_link(Link::Tcp(client, events));
    assert_eq!(
        client.relay(&mut harness, Key::Tcp(stream), id, &reply[fed..]),
        Seen::Done(reply)
    );
}

#[test]
fn the_unary_ops_keep_an_eighth_of_the_sockets_and_a_stream_at_its_share_answers_busy_before_its_body()
 {
    for transport in [Transport::Quic, Transport::Tcp] {
        let mut harness = Harness::with_upstreams(ServerLimits::default(), &[UPSTREAM]);
        let shared = harness.core.shared().clone();
        let cap = shared.max_upstream_sockets();
        let held = hold_sockets(&shared, cap - cap / 8);
        let mut client = Client::connect(&mut harness, transport);
        let head = build_request(WIRE_OP_STREAM, b"", b"/chat", b"", 1 << 20);
        let key = client.send_open(&mut harness, &head);
        assert_eq!(
            client.read(&mut harness, key),
            Seen::Done(build_gateway_error(TRANSPORT_ERR_BUSY)),
            "{transport:?} a stream at its share"
        );
        assert_eq!(shared.waiting_request_bytes(), 0, "{transport:?}");
        let up = build_reply(OUTCOME_OK, 0, 0, b"query");
        let (_, seen) = ask_upstream(
            &mut harness,
            transport,
            &build_request(WIRE_OP_QUERY, b"", b"/feed", b"", 0),
            &up,
        );
        assert_eq!(seen, Seen::Done(up), "{transport:?} a query past the share");
        let summary = harness.take_summary();
        assert_eq!(
            summary,
            ["returned Busy for 1 request (stream_share=1)"],
            "{transport:?}"
        );
        drop(held);
    }

    let mut harness = Harness::with_upstreams(ServerLimits::default(), &[UPSTREAM]);
    let shared = harness.core.shared().clone();
    let ip_cap = shared.ip_upstream_cap();
    let ip_share = (ip_cap - ip_cap / 8).max(MUX_MAX_STREAMS.min(ip_cap));
    let mut tcp = Client::connect(&mut harness, Transport::Tcp);
    let peer_ip = harness
        .core
        .tcp
        .values()
        .next()
        .unwrap()
        .guard
        .ip_counters()
        .cloned();
    let held = hold_ip_sockets(&shared, peer_ip.as_ref(), ip_share);
    let key = tcp.send(
        &mut harness,
        &build_request(WIRE_OP_STREAM, b"", b"/chat", b"", 0),
    );
    assert_eq!(
        tcp.read(&mut harness, key),
        Seen::Done(build_gateway_error(TRANSPORT_ERR_BUSY)),
        "a stream at the share of its IP"
    );
    drop(held);
}

#[test]
fn a_stream_whose_share_fills_while_its_body_uploads_answers_busy_at_its_start() {
    for transport in [Transport::Quic, Transport::Tcp] {
        let mut harness = Harness::with_upstreams(ServerLimits::default(), &[UPSTREAM]);
        let shared = harness.core.shared().clone();
        let cap = shared.max_upstream_sockets();
        let mut client = Client::connect(&mut harness, transport);
        let request = build_upload(WIRE_OP_STREAM, b"/chat", &[6u8; 1024]);
        let (sent, last) = request.split_at(request.len() - 1);
        let key = client.send_unfinished(&mut harness, sent);
        let held = hold_sockets(&shared, cap - cap / 8);
        client.send_rest(&mut harness, key, last, true);
        assert_eq!(
            client.read(&mut harness, key),
            Seen::Done(build_gateway_error(TRANSPORT_ERR_BUSY)),
            "{transport:?}"
        );
        assert_eq!(
            harness.take_summary(),
            ["returned Busy for 1 request (stream_share=1)"],
            "{transport:?}"
        );
        drop(held);
    }
}

#[test]
fn a_stream_held_at_its_address_answers_busy_when_its_address_lets_it_go_beside_a_full_share() {
    for transport in [Transport::Quic, Transport::Tcp] {
        let mut harness = Harness::with_upstreams(ServerLimits::default(), &[UPSTREAM]);
        let shared = harness.core.shared().clone();
        let mut client = Client::connect(&mut harness, transport);
        let request = build_upload(WIRE_OP_STREAM, b"/chat", &vec![1u8; GATE_BODY]);
        let (key, filler) = send_behind_closed_gate(&mut harness, &mut client, &request, true);
        assert!(
            harness.core.jobs.upstreams.conns.is_empty(),
            "{transport:?}"
        );
        assert!(matches!(client.read(&mut harness, key), Seen::Open(bytes) if bytes.is_empty()));
        let cap = shared.max_upstream_sockets();
        let held = hold_sockets(&shared, cap - cap / 8);
        harness.core.resume_memory_paused(harness.now);
        assert!(
            matches!(client.read(&mut harness, key), Seen::Open(bytes) if bytes.is_empty()),
            "{transport:?} an event steps no ask that its address holds"
        );
        drop(filler);
        harness.core.resume_memory_paused(harness.now);
        assert_eq!(
            client.read(&mut harness, key),
            Seen::Done(build_gateway_error(TRANSPORT_ERR_BUSY)),
            "{transport:?} a full share answers the stream that its address let go"
        );
        assert_eq!(shared.waiting_request_bytes(), 0, "{transport:?}");
        assert_eq!(
            harness.take_summary(),
            ["returned Busy for 1 request (stream_share=1)"],
            "{transport:?}"
        );
        drop(held);
    }
}

#[test]
fn a_stream_whose_address_is_at_its_share_of_memory_answers_busy_at_once_when_the_stream_share_is_full()
 {
    for transport in [Transport::Quic, Transport::Tcp] {
        let mut harness = Harness::with_upstreams(ServerLimits::default(), &[UPSTREAM]);
        let shared = harness.core.shared().clone();
        let cap = shared.max_upstream_sockets();
        let waiting = park_in_server_line(
            &shared,
            1,
            IpKey::V4(10),
            AskTest::Upstream { is_stream: false },
        );
        let mut client = Client::connect(&mut harness, transport);
        let request = build_upload(WIRE_OP_STREAM, b"/chat", &[6u8; 1024]);
        let (sent, last) = request.split_at(request.len() - 1);
        let key = client.send_unfinished(&mut harness, sent);
        let held = hold_sockets(&shared, cap - cap / 8);
        let filler = fill_share_of_address(&shared, IpKey::from_ip(CLIENT.ip()), harness.now);
        client.send_rest(&mut harness, key, last, true);
        assert_eq!(
            client.read(&mut harness, key),
            Seen::Done(build_gateway_error(TRANSPORT_ERR_BUSY)),
            "{transport:?}"
        );
        assert_eq!(
            count_address_asks(&harness),
            0,
            "{transport:?} the address holds no ask"
        );
        drop((waiting, held, filler));
    }
}

#[test]
fn a_request_at_the_socket_gate_answers_timeout_at_sixty_seconds_and_a_reset_cancels_it_there() {
    for transport in [Transport::Quic, Transport::Tcp] {
        let mut harness = Harness::with_upstreams(ServerLimits::default(), &[UPSTREAM]);
        let shared = harness.core.shared().clone();
        let mut client = Client::connect(&mut harness, transport);
        let request = build_upload(WIRE_OP_ACTION, b"/pay", &vec![2u8; GATE_BODY]);
        let (key, filler) = send_behind_closed_gate(&mut harness, &mut client, &request, true);
        assert!(shared.waiting_request_bytes() >= GATE_BODY, "{transport:?}");
        assert!(
            harness.core.jobs.upstreams.conns.is_empty(),
            "{transport:?}"
        );
        assert!(
            harness
                .core
                .poll_timeout()
                .is_some_and(|at| at <= harness.now + UPSTREAM_TIMEOUT)
        );
        client.wait(&mut harness, UPSTREAM_TIMEOUT);
        assert_eq!(
            client.read(&mut harness, key),
            Seen::Done(build_gateway_error(TRANSPORT_ERR_TIMEOUT)),
            "{transport:?} the deadline answers without a socket event"
        );
        assert_eq!(shared.waiting_request_bytes(), 0, "{transport:?}");
        assert_eq!(
            harness.take_summary(),
            ["returned Timeout for 1 request (upstream_socket_gate)"],
            "{transport:?}"
        );
        drop(filler);

        let (key, filler) = send_behind_closed_gate(&mut harness, &mut client, &request, false);
        assert!(shared.waiting_request_bytes() >= GATE_BODY, "{transport:?}");
        client.reset_request(&mut harness, key);
        // QUIC reads the reset once its reads resume, and the reads resume before the socket gate steps
        drop(filler);
        harness.core.resume_memory_paused(harness.now);
        assert!(
            matches!(
                client.read(&mut harness, key),
                Seen::Reset(_, ERR_CANCELLED)
            ),
            "{transport:?} a reset of the request half"
        );
        assert_eq!(shared.waiting_request_bytes(), 0, "{transport:?}");
        assert!(
            harness.core.jobs.upstreams.conns.is_empty(),
            "{transport:?}"
        );
        let up = build_reply(OUTCOME_OK, 0, 0, b"open");
        let key = client.send(
            &mut harness,
            &build_request(WIRE_OP_QUERY, b"", b"/feed", b"", 0),
        );
        let id = harness.dial_upstream();
        harness.write_upstream(id);
        assert_eq!(
            client.relay(&mut harness, key, id, &up),
            Seen::Done(up),
            "{transport:?} the connection stays open"
        );
    }
}

#[test]
fn a_parked_body_answers_timeout_at_its_deadline_with_its_body_stopped_and_a_request_at_the_socket_gate_keeps_its_recv_half()
 {
    let timeout = Seen::Done(build_gateway_error(TRANSPORT_ERR_TIMEOUT));
    let gated_request = [
        build_request(WIRE_OP_ACTION, b"hello", b"/up/a", b"", 1024),
        vec![2u8; 1024],
    ]
    .concat();
    let parked_head = build_request(WIRE_OP_ACTION, b"", b"/r", b"", 1 << 20);
    let path = [b"/".as_slice(), &[b'p'; MAX_ROUTE_LEN - 1]].concat();
    let meta = build_meta(b"k", &vec![b'v'; MAX_SQE_META_LEN - 5]);
    let probe = build_request(WIRE_OP_QUERY, b"absent", &path, &meta, 0);
    for transport in [Transport::Quic, Transport::Tcp] {
        let router = Router::new().action("/r", |_| Ok(RouteReply::text("r")));
        let mut harness = Harness::with_backends(ServerLimits::default(), router, &[PREFIXED]);
        let shared = harness.core.shared().clone();
        let mut client = Client::connect(&mut harness, transport);
        let held = hold_sockets(&shared, shared.max_upstream_sockets());
        let gated = client.send_unfinished(&mut harness, &gated_request);
        let filler = fill_memory_of_another_ip(&harness, 0);
        let before = shared.collect_counters();
        let parked = client.send_open(&mut harness, &parked_head);
        client.send_rest(&mut harness, parked, &[3u8; 16 * 1024], false);
        assert_eq!(count_parked_bodies(&harness), 1, "{transport:?}");
        assert_eq!(
            shared.collect_counters(),
            before,
            "{transport:?} a parked body does not move a counter"
        );
        let held_head = match &mut client.link {
            Link::Tcp(tcp, events) => Some(send_until_credit_runs_out(
                &mut harness,
                tcp,
                events,
                &probe,
            )),
            Link::Quic(_) => None,
        };

        client.wait(&mut harness, BODY_TIMEOUT - Duration::from_millis(1));
        assert_eq!(count_parked_bodies(&harness), 1, "{transport:?}");
        assert_eq!(
            client.read(&mut harness, parked),
            Seen::Open(Vec::new()),
            "{transport:?} the parked body before its deadline"
        );
        if let (Link::Tcp(tcp, _), Some(stream)) = (&client.link, held_head) {
            assert!(tcp.link.mux().queued_send_len(stream) > 0);
        }
        client.wait(&mut harness, Duration::from_millis(1));
        assert_eq!(
            client.read(&mut harness, parked),
            timeout,
            "{transport:?} the parked body"
        );
        assert_eq!(
            client.read(&mut harness, gated),
            timeout,
            "{transport:?} the request at the socket gate"
        );
        assert_eq!(shared.waiting_request_bytes(), 0, "{transport:?}");
        assert_ne!(
            harness.find_recv_done(parked),
            Some(false),
            "{transport:?} the body of the parked request is stopped"
        );
        assert_eq!(
            harness.find_recv_done(gated),
            Some(false),
            "{transport:?} the request at the socket gate keeps its recv half"
        );
        if let (Link::Tcp(tcp, _), Some(stream)) = (&client.link, held_head) {
            assert_eq!(
                tcp.link.mux().queued_send_len(stream),
                0,
                "the stop of the parked body returns its buffered bytes to the credit of the connection"
            );
        }
        drop((held, filler));
    }
}

#[test]
fn a_body_past_the_bounds_by_the_charged_length_of_its_head_gets_request_too_large_and_one_that_fits_an_idle_server_by_it_is_served()
 {
    let limits = ServerLimits {
        max_memory_bytes: 1 << 20,
        ..ServerLimits::default()
    };
    let too_large = Seen::Done(build_gateway_error(TRANSPORT_ERR_REQUEST_TOO_LARGE));
    for transport in [Transport::Quic, Transport::Tcp] {
        let router = Router::new().action("/r", |request| {
            Ok(RouteReply::text(request.body().len().to_string()))
        });
        let mut harness = Harness::with_backends(limits, router, &[PREFIXED]);
        let cap = harness.core.shared().rules().cap;
        assert!(cap < MAX_SQE_SEND_BYTES_PER_FRAME as usize + STATIC_CHUNK_SIZE);
        let mut client = Client::connect(&mut harness, transport);

        let router_charged = build_request(WIRE_OP_ACTION, b"", b"/r", b"", 0).len() - REQUEST_SIZE;
        let past = build_request(
            WIRE_OP_ACTION,
            b"",
            b"/r",
            b"",
            (cap - router_charged + 1) as u32,
        );
        let key = client.send_open(&mut harness, &past);
        assert_eq!(
            client.read(&mut harness, key),
            too_large,
            "{transport:?} router"
        );
        let body = vec![1u8; cap - router_charged];
        let fits = [
            build_request(WIRE_OP_ACTION, b"", b"/r", b"", body.len() as u32),
            body.clone(),
        ]
        .concat();
        let key = client.send(&mut harness, &fits);
        assert_eq!(
            client.read(&mut harness, key),
            Seen::Done(build_reply(
                OUTCOME_OK,
                CONTENT_UTF8,
                0,
                body.len().to_string().as_bytes()
            )),
            "{transport:?} router"
        );

        let upstream_charged = encode_request(&ForwardedHead {
            wire_op: WIRE_OP_ACTION,
            content_type: 0,
            path: "/up/a",
            meta: b"",
            body_len: 0,
            peer_ip: CLIENT.ip(),
            is_early: false,
        })
        .len();
        assert!(upstream_charged > build_request(WIRE_OP_ACTION, b"hello", b"/up/a", b"", 0).len());
        let past = build_request(
            WIRE_OP_ACTION,
            b"hello",
            b"/up/a",
            b"",
            (cap - upstream_charged + 1) as u32,
        );
        let key = client.send_open(&mut harness, &past);
        assert_eq!(
            client.read(&mut harness, key),
            too_large,
            "{transport:?} upstream"
        );
        let body = vec![1u8; cap - upstream_charged];
        let fits_body_len = body.len();
        let fits = [
            build_request(WIRE_OP_ACTION, b"hello", b"/up/a", b"", body.len() as u32),
            body,
        ]
        .concat();
        let key = client.send(&mut harness, &fits);
        let id = harness.dial_upstream();
        let mut forwarded = Vec::new();
        while forwarded.len() < upstream_charged + fits_body_len {
            let written = harness.write_upstream(id);
            assert!(
                !written.is_empty(),
                "{transport:?} the upstream call stalls"
            );
            forwarded.extend(written);
            client.read(&mut harness, key);
        }
        assert_eq!(forwarded.len(), upstream_charged + fits_body_len);
        let up = build_unary_ok(b"up");
        assert_eq!(
            client.relay(&mut harness, key, id, &up),
            Seen::Done(up),
            "{transport:?} upstream"
        );
    }
}

#[test]
fn a_freed_socket_slot_wakes_the_thread_of_the_head_of_upstream() {
    let limits = ServerLimits::default();
    let shared = SharedLimits::new(limits, &build_test_sizing(&limits), NOW + 3600, NOW);
    let mut polls = register_polls(&shared, TEST_IO_WORKERS);
    let cap = shared.max_upstream_sockets();
    let mut held = hold_sockets(&shared, cap);
    assert!(matches!(
        shared.try_acquire_upstream_socket(None, false),
        SocketAcquire::Blocked(Refusal::Server)
    ));
    let head = park_in_server_line(
        &shared,
        1,
        IpKey::V4(9),
        AskTest::Upstream { is_stream: false },
    );
    held.pop();
    assert_eq!(super::memory::read_wakes(&mut polls), [false, true]);
    assert_eq!(shared.upstream_sockets(), cap - 1);
    drop((head, held));
    assert_eq!(shared.upstream_sockets(), 0);
}

#[test]
fn four_uploads_of_16_mib_from_one_ip_read_their_heads_while_the_gates_are_closed_and_free_their_bodies()
 {
    let limits = ServerLimits {
        max_memory_bytes: 8 * (4 * BODY_16_MIB + (1 << 20)),
        ..ServerLimits::default()
    };
    let mut harness = Harness::with_upstreams(limits, &[UPSTREAM]);
    let body = vec![6u8; BODY_16_MIB];
    let request = build_upload(WIRE_OP_ACTION, b"/upload", &body);
    let mut client = Client::connect(&mut harness, Transport::Tcp);
    let head_len = request.len() - body.len();
    let ip_cap = harness.core.shared().rules().ip_cap;
    assert!(
        (4 * (BODY_16_MIB + head_len)..=4 * BODY_16_MIB + BODY_16_MIB / 2).contains(&ip_cap),
        "the share of the IP holds four bodies with their heads and less than half a body more"
    );
    let keys: Vec<Key> = (0..4)
        .map(|_| client.send_open(&mut harness, &request[..head_len]))
        .collect();
    let mut filler = harness
        .core
        .shared()
        .admit_tcp(IpKey::from_ip(CLIENT.ip()), harness.now)
        .unwrap();
    filler.sync_memory(BODY_16_MIB / 2, 0);
    for &key in &keys {
        client.send_rest(&mut harness, key, &body, true);
    }
    let mut dialed = Vec::new();
    while let Some(id) = harness.poll_ready_id() {
        harness
            .core
            .handle_upstream_connected(id, false, harness.now);
        dialed.push(id);
    }
    assert_eq!(
        dialed.len(),
        2,
        "two pass the gate, and two wait for the memory of the first two"
    );
    let peer = harness.core.tcp.values().next().unwrap();
    let paused = peer
        .exchanges
        .values()
        .filter(|exchange| matches!(exchange.body_flow, BodyFlow::PausedUpstream { .. }))
        .count();
    assert_eq!(paused, 2);
    assert_eq!(
        harness
            .core
            .shared()
            .passes_memory_gates(peer.guard.ip_counters()),
        Err(Refusal::Address),
        "the gate of the IP is closed"
    );
    let reply = build_reply(OUTCOME_OK, 0, 0, b"stored");
    let mut answered = Vec::new();
    while let Some(id) = dialed.pop() {
        harness.write_upstream(id);
        assert_eq!(
            harness.feed_upstream(id, &reply[..RESPONSE_SIZE]),
            RESPONSE_SIZE,
            "the head reads past the closed gate"
        );
        answered.push(id);
        harness.core.resume_memory_paused(harness.now);
        while let Some(next) = harness.poll_ready_id() {
            if harness
                .core
                .jobs
                .upstreams
                .conns
                .get(&next)
                .is_some_and(|conn| !conn.is_connected())
            {
                harness
                    .core
                    .handle_upstream_connected(next, false, harness.now);
                dialed.push(next);
            }
        }
    }
    assert_eq!(answered.len(), keys.len());
    for id in answered {
        let ExchangeTarget::Tcp { stream_id, .. } = harness.core.jobs.upstreams.conns[&id].target
        else {
            unreachable!("a TCP client");
        };
        assert_eq!(
            client.relay(
                &mut harness,
                Key::Tcp(stream_id),
                id,
                &reply[RESPONSE_SIZE..]
            ),
            Seen::Done(reply.clone())
        );
    }
}

#[test]
fn a_stop_frees_an_unsent_or_answered_socket_at_once_and_a_sent_one_at_the_head_of_its_upstream() {
    let query = build_request(WIRE_OP_QUERY, b"", b"/feed", b"", 0);
    let head = build_reply(OUTCOME_OK, 0, 0, b"late answer");
    for transport in [Transport::Quic, Transport::Tcp] {
        let mut harness = Harness::with_upstreams(ServerLimits::default(), &[UPSTREAM]);
        let shared = harness.core.shared().clone();
        let mut client = Client::connect(&mut harness, transport);

        let key = client.send(&mut harness, &query);
        let dialing = harness.find_dial();
        assert_eq!(shared.upstream_sockets(), 1);
        client.stop(&mut harness, key, ERR_VIEW_CLOSED);
        assert_eq!(
            client.read(&mut harness, key),
            Seen::Reset(Vec::new(), ERR_VIEW_CLOSED)
        );
        assert_eq!(
            shared.upstream_sockets(),
            0,
            "{transport:?} the unsent phase"
        );
        assert!(harness.find_upstream_address(dialing).is_none());

        let key = client.send(&mut harness, &query);
        let id = harness.dial_upstream();
        harness.write_upstream(id);
        client.stop(&mut harness, key, ERR_VIEW_CLOSED);
        assert_eq!(
            client.read(&mut harness, key),
            Seen::Open(Vec::new()),
            "{transport:?}"
        );
        assert_eq!(
            harness.core.jobs.upstreams.conns[&id].phase,
            ConnPhase::Stopped(VarInt::from_u32(ERR_VIEW_CLOSED)),
            "{transport:?} the reset of the head carries this code"
        );
        assert_eq!(
            shared.upstream_sockets(),
            1,
            "{transport:?} the sent phase holds its slot"
        );
        assert_eq!(harness.feed_upstream(id, &head), RESPONSE_SIZE);
        assert_eq!(
            client.read(&mut harness, key),
            Seen::Reset(Vec::new(), ERR_VIEW_CLOSED),
            "{transport:?} the head ends the sent phase with the code of the stop"
        );
        assert_eq!(shared.upstream_sockets(), 0, "{transport:?}");
        assert!(harness.take_summary().is_empty(), "{transport:?}");

        let key = client.send(&mut harness, &query);
        let id = harness.dial_upstream();
        harness.write_upstream(id);
        assert_eq!(
            harness.feed_upstream(id, &head[..RESPONSE_SIZE]),
            RESPONSE_SIZE
        );
        client.read(&mut harness, key);
        client.stop(&mut harness, key, ERR_VIEW_CLOSED);
        assert!(matches!(
            client.read(&mut harness, key),
            Seen::Reset(_, ERR_VIEW_CLOSED)
        ));
        assert_eq!(
            shared.upstream_sockets(),
            0,
            "{transport:?} the answered phase"
        );
        assert!(harness.core.jobs.upstreams.conns.is_empty());
    }
}

#[test]
fn a_connection_opens_130_upstream_rooms_one_after_another_and_each_room_it_leaves_frees_its_socket()
 {
    let mut head = build_reply(OUTCOME_OK, CONTENT_BYTES, 0, b"");
    head[8..12].copy_from_slice(&u32::MAX.to_le_bytes());
    for transport in [Transport::Quic, Transport::Tcp] {
        let mut harness = Harness::with_upstreams(ServerLimits::default(), &[UPSTREAM]);
        let mut client = Client::connect(&mut harness, transport);
        for room in 0..130 {
            let key = client.send(
                &mut harness,
                &build_request(WIRE_OP_STREAM, b"", b"/room", b"", 0),
            );
            let id = harness.dial_upstream();
            harness.write_upstream(id);
            assert_eq!(
                client.relay(&mut harness, key, id, &head),
                Seen::Open(head.clone()),
                "{transport:?} room {room}"
            );
            client.stop(&mut harness, key, ERR_CANCELLED);
            assert_eq!(
                harness.core.shared().upstream_sockets(),
                0,
                "{transport:?} room {room}"
            );
        }
        assert_eq!(harness.core.jobs.upstreams.next_id, 130);
    }
}

#[test]
fn a_client_that_leaves_in_the_sent_phase_keeps_its_socket_slot_until_the_head_or_sixty_seconds() {
    let head = build_reply(OUTCOME_OK, 0, 0, b"");
    for transport in [Transport::Quic, Transport::Tcp] {
        for has_head in [true, false] {
            let mut harness = Harness::with_upstreams(ServerLimits::default(), &[UPSTREAM]);
            let shared = harness.core.shared().clone();
            let mut client = Client::connect(&mut harness, transport);
            client.send(
                &mut harness,
                &build_request(WIRE_OP_QUERY, b"", b"/feed", b"", 0),
            );
            let id = harness.dial_upstream();
            harness.write_upstream(id);
            let left_at = harness.now;
            match client.link {
                Link::Quic(mut quic) => {
                    quic.connection
                        .close(harness.now, VarInt::from_u32(0), Bytes::new());
                    harness.pump_quic(&mut quic);
                }
                Link::Tcp(tcp, _) => harness.core.handle_tcp_eof(tcp.id, harness.now),
            }
            harness.core.resume_memory_paused(harness.now);
            let row = format!("{transport:?} a head {has_head}");
            assert_eq!(
                shared.upstream_sockets(),
                1,
                "{row} the slot stays without its client"
            );
            if has_head {
                assert_eq!(harness.feed_upstream(id, &head), RESPONSE_SIZE, "{row}");
                assert!(harness.take_summary().is_empty(), "{row}");
            } else {
                assert_eq!(
                    harness.core.jobs.upstreams.conns[&id].deadline,
                    Some(left_at + UPSTREAM_TIMEOUT),
                    "{row}"
                );
                harness.core.handle_timeout(left_at + UPSTREAM_TIMEOUT);
                let summary = harness.take_summary();
                assert!(
                    summary[0].contains("after its client cancelled"),
                    "{row} {summary:?}"
                );
            }
            assert_eq!(shared.upstream_sockets(), 0, "{row}");
            assert!(harness.find_upstream_address(id).is_none(), "{row}");
        }
    }
}

#[test]
fn a_dial_past_five_seconds_answers_unavailable_and_a_silent_upstream_times_out_before_its_head_and_resets_after_it()
 {
    let finite = build_reply(OUTCOME_OK, 0, 0, b"0123456789");
    for transport in [Transport::Quic, Transport::Tcp] {
        let mut harness = Harness::with_upstreams(ServerLimits::default(), &[UPSTREAM]);
        let mut client = Client::connect(&mut harness, transport);
        let request = build_request(WIRE_OP_QUERY, b"", b"/feed", b"", 0);

        let key = client.send(&mut harness, &request);
        harness.find_dial();
        harness.now += HANDSHAKE_TIMEOUT;
        harness.core.handle_timeout(harness.now);
        assert_eq!(
            client.read(&mut harness, key),
            Seen::Done(build_gateway_error(TRANSPORT_ERR_UPSTREAM_UNAVAILABLE)),
            "{transport:?} a dial past 5 s"
        );
        let summary = harness.take_summary();
        assert!(
            summary[0].contains("a dial without a connection in 5s"),
            "{summary:?}"
        );

        let key = client.send(&mut harness, &request);
        let id = harness.dial_upstream();
        harness.write_upstream(id);
        client.wait(&mut harness, UPSTREAM_TIMEOUT);
        assert_eq!(
            client.read(&mut harness, key),
            Seen::Done(build_gateway_error(TRANSPORT_ERR_TIMEOUT)),
            "{transport:?} a silent upstream before its head"
        );

        let key = client.send(&mut harness, &request);
        let id = harness.dial_upstream();
        harness.write_upstream(id);
        assert!(matches!(
            client.relay(&mut harness, key, id, &finite[..15]),
            Seen::Open(_)
        ));
        client.wait(&mut harness, UPSTREAM_TIMEOUT - Duration::from_secs(1));
        assert!(
            harness.core.jobs.upstreams.conns.contains_key(&id),
            "{transport:?}"
        );
        client.wait(&mut harness, Duration::from_secs(1));
        assert_eq!(
            client.read(&mut harness, key),
            Seen::Reset(finite[..15].to_vec(), ERR_CANCELLED),
            "{transport:?} a silent upstream after its head"
        );
        let summary = harness.take_summary();
        assert!(
            summary[0].starts_with("upstream 127.0.0.1:9001 failed 2 times")
                && summary[0].ends_with("60s without progress"),
            "{transport:?} {summary:?}"
        );
    }
}

#[test]
fn a_dial_that_meets_a_full_backlog_dials_again_until_it_connects_or_its_five_seconds_run_out() {
    let reply = build_reply(OUTCOME_OK, CONTENT_UTF8, 0, b"up");
    let request = build_request(WIRE_OP_QUERY, b"", b"/feed", b"", 0);
    let full_backlog = io::Error::from(ErrorKind::WouldBlock);
    let mut harness = Harness::with_upstreams(ServerLimits::default(), &[UPSTREAM]);
    let mut client = Client::connect(&mut harness, Transport::Quic);

    let key = client.send(&mut harness, &request);
    let id = harness.find_dial();
    for delay in [10, 20, 40] {
        harness
            .core
            .handle_upstream_failed(id, &full_backlog, harness.now);
        harness.now += Duration::from_millis(delay - 1);
        harness.core.handle_timeout(harness.now);
        assert_eq!(harness.poll_ready_id(), None, "{delay}");
        harness.now += Duration::from_millis(1);
        harness.core.handle_timeout(harness.now);
        assert_eq!(harness.poll_ready_id(), Some(id), "{delay}");
    }
    harness
        .core
        .handle_upstream_connected(id, false, harness.now);
    harness.write_upstream(id);
    assert_eq!(
        client.relay(&mut harness, key, id, &reply),
        Seen::Done(reply.clone())
    );

    let key = client.send(&mut harness, &request);
    let id = harness.find_dial();
    let end = harness.now + HANDSHAKE_TIMEOUT;
    let mut dials = 1;
    while harness.core.jobs.upstreams.conns.contains_key(&id) {
        harness
            .core
            .handle_upstream_failed(id, &full_backlog, harness.now);
        harness.now += MAX_DIAL_RETRY_DELAY;
        harness.core.handle_timeout(harness.now);
        if harness.poll_ready_id() == Some(id) && harness.find_upstream_address(id).is_some() {
            dials += 1;
        }
    }
    assert_eq!((harness.now, dials), (end, 20));
    assert_eq!(
        client.read(&mut harness, key),
        Seen::Done(build_gateway_error(TRANSPORT_ERR_UPSTREAM_UNAVAILABLE))
    );
    assert_eq!(
        harness.take_summary(),
        ["upstream 127.0.0.1:9001 failed 1 time, last: a dial without a connection in 5s"]
    );
}

#[test]
fn a_handle_dropped_after_the_last_drain_of_a_turn_asks_the_loop_for_another_turn() {
    let mut harness = Harness::with_upstreams(ServerLimits::default(), &[UPSTREAM]);
    let mut client = Client::connect(&mut harness, Transport::Quic);
    client.send(
        &mut harness,
        &build_request(WIRE_OP_QUERY, b"", b"/feed", b"", 0),
    );
    let id = harness.dial_upstream();
    assert!(!harness.core.has_ready_upstreams());
    let target = harness.core.jobs.upstreams.conns[&id].target;
    harness.core.find_exchange(target).unwrap().body_flow = BodyFlow::None;
    assert!(harness.core.has_ready_upstreams());
    assert_eq!(harness.poll_ready_id(), Some(id));
    assert!(harness.find_upstream_address(id).is_none());
}

#[test]
fn a_unary_socket_idles_after_an_exact_body_without_its_slot_and_a_reused_socket_serves_the_next_request()
 {
    let reply = build_reply(OUTCOME_OK, CONTENT_UTF8, 0, b"up");
    let address = UpstreamAddress::Ip(UPSTREAM.parse().unwrap());
    let query = build_request(WIRE_OP_QUERY, b"", b"/feed", b"", 0);
    let action = [
        build_request(WIRE_OP_ACTION, b"", b"/pay", b"", 3),
        b"abc".to_vec(),
    ]
    .concat();
    for transport in [Transport::Quic, Transport::Tcp] {
        let mut harness = Harness::with_upstreams(ServerLimits::default(), &[UPSTREAM]);
        let shared = harness.core.shared().clone();
        let mut client = Client::connect(&mut harness, transport);
        let key = client.send(&mut harness, &query);
        let id = harness.dial_upstream();
        harness.write_upstream(id);
        assert_eq!(
            client.relay(&mut harness, key, id, &reply),
            Seen::Done(reply.clone())
        );
        assert!(harness.core.has_ready_upstreams(), "{transport:?}");
        let idle = UpstreamReady::Idle {
            id,
            address: address.clone(),
        };
        assert_eq!(harness.find_end(id), idle, "{transport:?}");
        assert_eq!(
            shared.upstream_sockets(),
            0,
            "{transport:?} an idle socket holds no slot"
        );

        let key = client.send(&mut harness, &action);
        let id = harness.find_newest_id();
        let open = UpstreamReady::Open {
            id,
            address: address.clone(),
            may_reuse: false,
        };
        assert_eq!(
            harness.collect_ready(),
            [open],
            "{transport:?} an action dials"
        );
        harness
            .core
            .handle_upstream_connected(id, false, harness.now);
        assert!(harness.write_upstream(id).ends_with(b"abc"));
        assert_eq!(
            client.relay(&mut harness, key, id, &reply),
            Seen::Done(reply.clone())
        );
        let idle = UpstreamReady::Idle {
            id,
            address: address.clone(),
        };
        assert_eq!(
            harness.find_end(id),
            idle,
            "{transport:?} the socket of an action idles"
        );

        let key = client.send(&mut harness, &query);
        let id = harness.reuse_upstream();
        harness.write_upstream(id);
        assert_eq!(
            client.relay(&mut harness, key, id, &reply),
            Seen::Done(reply.clone())
        );
        let idle = UpstreamReady::Idle {
            id,
            address: address.clone(),
        };
        assert_eq!(harness.find_end(id), idle, "{transport:?} a reused socket");

        let key = client.send(&mut harness, &query);
        let id = harness.find_newest_id();
        harness.collect_ready();
        harness
            .core
            .handle_upstream_connected(id, true, harness.now);
        client.stop(&mut harness, key, ERR_VIEW_CLOSED);
        assert_eq!(
            client.read(&mut harness, key),
            Seen::Reset(Vec::new(), ERR_VIEW_CLOSED)
        );
        let idle = UpstreamReady::Idle {
            id,
            address: address.clone(),
        };
        assert_eq!(
            harness.find_end(id),
            idle,
            "{transport:?} a stop before a request byte"
        );

        client.send(
            &mut harness,
            &build_request(WIRE_OP_STREAM, b"", b"/chat", b"", 0),
        );
        let id = harness.find_newest_id();
        let open = UpstreamReady::Open {
            id,
            address: address.clone(),
            may_reuse: false,
        };
        assert_eq!(
            harness.collect_ready(),
            [open],
            "{transport:?} a stream dials"
        );
        assert_eq!(shared.upstream_sockets(), 1, "{transport:?}");
    }
}

#[test]
fn a_request_that_takes_the_slot_of_an_exact_end_finds_its_socket_idle_before_it_opens() {
    let reply = build_reply(OUTCOME_OK, CONTENT_UTF8, 0, b"up");
    let query = build_request(WIRE_OP_QUERY, b"", b"/feed", b"", 0);
    let address = UpstreamAddress::Ip(UPSTREAM.parse().unwrap());
    let mut harness = Harness::with_upstreams(ServerLimits::default(), &[UPSTREAM]);
    let shared = harness.core.shared().clone();
    let held = hold_sockets(&shared, shared.max_upstream_sockets() - 1);
    let mut client = Client::connect(&mut harness, Transport::Quic);
    let first = client.send(&mut harness, &query);
    let id = harness.dial_upstream();
    harness.write_upstream(id);
    let second = client.send(&mut harness, &query);
    assert!(
        harness.collect_ready().is_empty(),
        "the second request waits for a slot"
    );
    assert_eq!(
        client.relay(&mut harness, first, id, &reply),
        Seen::Done(reply.clone())
    );
    let ready = harness.collect_ready();
    let next = harness.find_newest_id();
    let idle = UpstreamReady::Idle {
        id,
        address: address.clone(),
    };
    let open = UpstreamReady::Open {
        id: next,
        address,
        may_reuse: true,
    };
    assert_eq!(ready.first(), Some(&idle), "{ready:?}");
    assert!(ready.contains(&open), "{ready:?}");
    harness
        .core
        .handle_upstream_connected(next, true, harness.now);
    harness.write_upstream(next);
    assert_eq!(
        client.relay(&mut harness, second, next, &reply),
        Seen::Done(reply.clone())
    );
    drop(held);
}

#[test]
fn a_socket_out_of_step_closes_at_the_end_of_its_exchange() {
    let mut unknown = build_reply(OUTCOME_OK, CONTENT_BYTES, 0, b"ab");
    unknown[8..12].copy_from_slice(&u32::MAX.to_le_bytes());
    let finite = build_reply(OUTCOME_OK, CONTENT_BYTES, 0, b"ab");
    let query = build_request(WIRE_OP_QUERY, b"", b"/feed", b"", 0);
    let stream = build_request(WIRE_OP_STREAM, b"", b"/chat", b"", 0);
    let upload = [
        build_request(WIRE_OP_ACTION, b"", b"/upload", b"", 1 << 20),
        vec![7; 1 << 20],
    ]
    .concat();
    for transport in [Transport::Quic, Transport::Tcp] {
        let mut harness = Harness::with_upstreams(ServerLimits::default(), &[UPSTREAM]);
        let mut client = Client::connect(&mut harness, transport);

        let key = client.send(&mut harness, &query);
        let id = harness.dial_upstream();
        harness.write_upstream(id);
        client.relay(&mut harness, key, id, &unknown);
        client.end_with_eof(&mut harness, key, id);
        assert_eq!(
            harness.find_end(id),
            UpstreamReady::Close(id),
            "{transport:?} a body of unknown length"
        );

        let key = client.send(&mut harness, &stream);
        let id = harness.dial_upstream();
        harness.write_upstream(id);
        client.relay(&mut harness, key, id, &finite);
        assert_eq!(
            harness.find_end(id),
            UpstreamReady::Close(id),
            "{transport:?} a stream"
        );

        let key = client.send(&mut harness, &query);
        let id = harness.dial_upstream();
        harness.write_upstream(id);
        client.stop(&mut harness, key, ERR_VIEW_CLOSED);
        client.relay(&mut harness, key, id, &finite);
        assert_eq!(
            harness.find_end(id),
            UpstreamReady::Close(id),
            "{transport:?} a stop after a request byte"
        );

        let key = client.send(&mut harness, &query);
        let id = harness.dial_upstream();
        harness.write_upstream(id);
        client.relay(&mut harness, key, id, &[finite.as_slice(), b"!"].concat());
        assert_eq!(
            harness.find_end(id),
            UpstreamReady::Close(id),
            "{transport:?} a byte past the body"
        );

        let key = client.send(&mut harness, &query);
        let id = harness.dial_upstream();
        harness.write_upstream(id);
        client.relay(&mut harness, key, id, &[9; RESPONSE_SIZE]);
        assert_eq!(
            harness.find_end(id),
            UpstreamReady::Close(id),
            "{transport:?} a head that fails its check"
        );

        let key = client.send(&mut harness, &query);
        let id = harness.dial_upstream();
        let mut broken = FailingWriter(Some(ErrorKind::BrokenPipe));
        harness
            .core
            .poll_upstream_bytes(id, &mut broken, harness.now);
        client.relay(&mut harness, key, id, &finite);
        assert_eq!(
            harness.find_end(id),
            UpstreamReady::Close(id),
            "{transport:?} a response after a write error"
        );

        let key = client.send(&mut harness, &upload);
        let id = harness.dial_upstream();
        let mut forwarded = Vec::new();
        let mut writer = CappedWriter::new(&mut forwarded, 1024);
        harness
            .core
            .poll_upstream_bytes(id, &mut writer, harness.now);
        client.relay(&mut harness, key, id, &finite);
        assert_eq!(
            harness.find_end(id),
            UpstreamReady::Close(id),
            "{transport:?} a response before the whole request was written"
        );

        let key = client.send(&mut harness, &upload);
        let id = harness.dial_upstream();
        let mut forwarded = Vec::new();
        let mut writer = CappedWriter::new(&mut forwarded, 1024);
        harness
            .core
            .poll_upstream_bytes(id, &mut writer, harness.now);
        assert_eq!(
            harness.feed_upstream(id, &finite[..RESPONSE_SIZE]),
            RESPONSE_SIZE
        );
        let mut rest = Vec::new();
        assert_eq!(
            harness.core.poll_upstream_bytes(id, &mut rest, harness.now),
            UpstreamState::Open
        );
        assert!(
            harness.core.jobs.upstreams.conns[&id].request.is_none(),
            "{transport:?} the rest of the request is written"
        );
        client.relay(&mut harness, key, id, &finite[RESPONSE_SIZE..]);
        assert_eq!(
            harness.find_end(id),
            UpstreamReady::Close(id),
            "{transport:?} a response that started before the rest of the request was written"
        );

        let key = client.send(&mut harness, &query);
        let id = harness.dial_upstream();
        let mut blocked = FailingWriter(None);
        harness
            .core
            .poll_upstream_bytes(id, &mut blocked, harness.now);
        assert_eq!(harness.feed_upstream(id, &finite[..3]), 3);
        client.stop(&mut harness, key, ERR_VIEW_CLOSED);
        assert_eq!(
            harness.find_end(id),
            UpstreamReady::Close(id),
            "{transport:?} a stop before a request byte after response bytes"
        );

        let key = client.send(&mut harness, &query);
        let id = harness.reuse_upstream();
        let mut broken = FailingWriter(Some(ErrorKind::BrokenPipe));
        harness
            .core
            .poll_upstream_bytes(id, &mut broken, harness.now);
        client.stop(&mut harness, key, ERR_VIEW_CLOSED);
        assert_eq!(
            harness.find_end(id),
            UpstreamReady::Close(id),
            "{transport:?} a stop before a request byte after a failed write"
        );
    }
}

#[test]
fn a_query_on_a_stale_reused_socket_goes_once_more_over_a_fresh_dial_and_the_failure_line_stays_quiet()
 {
    let reply = build_reply(OUTCOME_OK, CONTENT_UTF8, 0, b"up");
    let query = build_request(WIRE_OP_QUERY, b"", b"/feed", b"", 0);
    let address = UpstreamAddress::Ip(UPSTREAM.parse().unwrap());
    for transport in [Transport::Quic, Transport::Tcp] {
        let mut harness = Harness::with_upstreams(ServerLimits::default(), &[UPSTREAM]);
        let mut client = Client::connect(&mut harness, transport);
        let key = client.send(&mut harness, &query);
        let id = harness.reuse_upstream();
        let mut broken = FailingWriter(Some(ErrorKind::BrokenPipe));
        harness
            .core
            .poll_upstream_bytes(id, &mut broken, harness.now);
        assert_eq!(
            harness.feed_upstream(id, &reply[..RESPONSE_SIZE]),
            RESPONSE_SIZE
        );
        assert!(
            harness.core.jobs.upstreams.conns[&id].request.is_none(),
            "{transport:?} a response after a failed write frees the request"
        );
        assert_eq!(
            client.relay(&mut harness, key, id, &reply[RESPONSE_SIZE..]),
            Seen::Done(reply.clone())
        );
        harness.collect_ready();
        for fault in ["an EOF", "a write error"] {
            let row = format!("{transport:?} {fault}");
            let key = client.send(&mut harness, &query);
            let id = harness.reuse_upstream();
            let forwarded = match fault {
                "an EOF" => {
                    let forwarded = harness.write_upstream(id);
                    harness.core.handle_upstream_eof(id, harness.now);
                    forwarded
                }
                _ => {
                    let mut broken = FailingWriter(Some(ErrorKind::BrokenPipe));
                    assert_eq!(
                        harness
                            .core
                            .poll_upstream_bytes(id, &mut broken, harness.now),
                        UpstreamState::ReadOnce,
                        "{row}"
                    );
                    let read_once = io::Error::from(ErrorKind::WouldBlock);
                    harness
                        .core
                        .handle_upstream_failed(id, &read_once, harness.now);
                    Vec::new()
                }
            };
            let retry = harness.find_newest_id();
            let open = UpstreamReady::Open {
                id: retry,
                address: address.clone(),
                may_reuse: false,
            };
            assert_eq!(
                harness.collect_ready(),
                [UpstreamReady::Close(id), open],
                "{row}"
            );
            assert_eq!(
                client.read(&mut harness, key),
                Seen::Open(Vec::new()),
                "{row}"
            );
            harness
                .core
                .handle_upstream_connected(retry, false, harness.now);
            let resent = harness.write_upstream(retry);
            assert_eq!(
                read_forwarded_header(&resent).wire_op,
                WIRE_OP_QUERY,
                "{row}"
            );
            if !forwarded.is_empty() {
                assert_eq!(resent, forwarded, "{row}");
            }
            assert_eq!(
                client.relay(&mut harness, key, retry, &reply),
                Seen::Done(reply.clone()),
                "{row}"
            );
            harness.collect_ready();
        }
        assert!(harness.take_summary().is_empty(), "{transport:?}");

        let key = client.send(&mut harness, &query);
        let id = harness.reuse_upstream();
        harness.write_upstream(id);
        harness.core.handle_upstream_eof(id, harness.now);
        let retry = harness.find_newest_id();
        harness.collect_ready();
        harness
            .core
            .handle_upstream_connected(retry, false, harness.now);
        harness.write_upstream(retry);
        harness.core.handle_upstream_eof(retry, harness.now);
        assert_eq!(
            client.read(&mut harness, key),
            Seen::Done(build_gateway_error(TRANSPORT_ERR_UPSTREAM_UNAVAILABLE)),
            "{transport:?} a second failure"
        );
        assert_eq!(
            harness.collect_ready(),
            [UpstreamReady::Close(retry)],
            "{transport:?}"
        );
        assert_eq!(
            harness.take_summary(),
            ["upstream 127.0.0.1:9001 failed 1 time, last: an EOF before the response head"],
            "{transport:?}"
        );
    }
}

#[test]
fn an_action_dials_and_a_request_whose_client_stopped_or_left_ends_without_a_retry() {
    let action = [
        build_request(WIRE_OP_ACTION, b"", b"/pay", b"", 3),
        b"abc".to_vec(),
    ]
    .concat();
    let query = build_request(WIRE_OP_QUERY, b"", b"/feed", b"", 0);
    let unavailable = build_gateway_error(TRANSPORT_ERR_UPSTREAM_UNAVAILABLE);
    let address = UpstreamAddress::Ip(UPSTREAM.parse().unwrap());
    for transport in [Transport::Quic, Transport::Tcp] {
        let mut harness = Harness::with_upstreams(ServerLimits::default(), &[UPSTREAM]);
        let mut client = Client::connect(&mut harness, transport);

        let key = client.send(&mut harness, &action);
        let id = harness.find_newest_id();
        let open = UpstreamReady::Open {
            id,
            address: address.clone(),
            may_reuse: false,
        };
        assert_eq!(harness.collect_ready(), [open], "{transport:?}");
        harness
            .core
            .handle_upstream_connected(id, false, harness.now);
        harness.write_upstream(id);
        harness.core.handle_upstream_eof(id, harness.now);
        assert_eq!(
            client.read(&mut harness, key),
            Seen::Done(unavailable.clone()),
            "{transport:?} an action reaches its upstream once"
        );
        assert_eq!(harness.collect_ready(), [UpstreamReady::Close(id)]);

        let key = client.send(&mut harness, &query);
        let id = harness.reuse_upstream();
        harness.write_upstream(id);
        client.stop(&mut harness, key, ERR_VIEW_CLOSED);
        harness.core.handle_upstream_eof(id, harness.now);
        assert_eq!(
            client.read(&mut harness, key),
            Seen::Reset(Vec::new(), ERR_VIEW_CLOSED),
            "{transport:?} a stopped request"
        );
        assert_eq!(harness.collect_ready(), [UpstreamReady::Close(id)]);

        let mut leaving = Client::connect(&mut harness, transport);
        leaving.send(&mut harness, &query);
        let id = harness.reuse_upstream();
        harness.write_upstream(id);
        match leaving.link {
            Link::Quic(mut quic) => {
                quic.connection
                    .close(harness.now, VarInt::from_u32(0), Bytes::new());
                harness.pump_quic(&mut quic);
            }
            Link::Tcp(tcp, _) => harness.core.handle_tcp_eof(tcp.id, harness.now),
        }
        harness.core.handle_upstream_eof(id, harness.now);
        assert_eq!(
            harness.collect_ready(),
            [UpstreamReady::Close(id)],
            "{transport:?} a client that left"
        );
        assert!(harness.core.jobs.upstreams.conns.is_empty());
    }
}

#[test]
fn the_clock_of_a_socket_stands_while_its_client_does_not_read_and_runs_again_when_it_does() {
    let reply = build_reply(OUTCOME_OK, 0, 0, &vec![8u8; 256 * 1024]);
    let mut harness = Harness::with_upstreams(ServerLimits::default(), &[UPSTREAM]);
    let mut tcp = harness.connect_tcp();
    let stream = tcp
        .link
        .mux_mut()
        .open_stream(build_request(WIRE_OP_QUERY, b"", b"/feed", b"", 0), 0, true)
        .unwrap();
    let mut events = harness.pump_tcp(&mut tcp);
    let id = harness.dial_upstream();
    harness.write_upstream(id);
    let mut fed = 0;
    for _ in 0..4 {
        fed += harness.feed_upstream(id, &reply[fed..]);
        events.extend(harness.pump_tcp(&mut tcp));
    }
    assert!(fed < reply.len());
    assert_eq!(harness.core.poll_upstream_read(id, harness.now), 0);
    assert_eq!(
        harness.core.jobs.upstreams.conns[&id].deadline, None,
        "the clock stands while the read waits on the client"
    );
    tcp.link
        .mux_mut()
        .on_bytes_consumed(stream, 0, MUX_FILE_INITIAL_CREDIT, true, harness.now);
    let mut client = Client::from_link(Link::Tcp(tcp, events));
    client.read(&mut harness, Key::Tcp(stream));
    assert_eq!(harness.next_ready_upstream(), id);
    assert_eq!(
        harness.core.jobs.upstreams.conns[&id].deadline,
        Some(harness.now + UPSTREAM_TIMEOUT)
    );
    assert_eq!(
        client.relay(&mut harness, Key::Tcp(stream), id, &reply[fed..]),
        Seen::Done(reply)
    );
}

#[test]
fn a_stop_and_the_headers_of_a_new_stream_in_one_flight_at_the_stream_share_find_the_socket_slot_free()
 {
    let mut head = build_reply(OUTCOME_OK, CONTENT_BYTES, 0, b"");
    head[8..12].copy_from_slice(&u32::MAX.to_le_bytes());
    let mut harness = Harness::with_upstreams(ServerLimits::default(), &[UPSTREAM]);
    let shared = harness.core.shared().clone();
    let cap = shared.max_upstream_sockets();
    let rooms = MUX_MAX_STREAMS - 1;
    let held = hold_sockets(&shared, cap - cap / 8 - rooms);
    let mut client = Client::connect(&mut harness, Transport::Tcp);
    let room = build_request(WIRE_OP_STREAM, b"", b"/room", b"", 0);
    let mut keys = Vec::new();
    for _ in 0..rooms {
        let key = client.send(&mut harness, &room);
        let id = harness.dial_upstream();
        harness.write_upstream(id);
        assert_eq!(
            client.relay(&mut harness, key, id, &head),
            Seen::Open(head.clone())
        );
        keys.push(key);
    }
    assert!(shared.is_stream_share_full(None));
    let Link::Tcp(tcp, events) = &mut client.link else {
        unreachable!("a TCP client");
    };
    let Key::Tcp(first) = keys[0] else {
        unreachable!("a TCP key");
    };
    let mux = tcp.link.mux_mut();
    mux.stop_recv(first, ERR_CANCELLED);
    let next = mux
        .open_stream(room.clone(), MUX_FILE_INITIAL_CREDIT, true)
        .unwrap();
    events.extend(harness.pump_tcp(tcp));
    let id = harness.dial_upstream();
    harness.write_upstream(id);
    assert_eq!(
        client.relay(&mut harness, Key::Tcp(next), id, &head),
        Seen::Open(head.clone()),
        "the new stream takes the socket of the stopped one"
    );
    assert!(harness.take_summary().is_empty());
    drop(held);
}

#[test]
fn a_deferred_stop_ends_with_a_reset_of_its_code_at_an_eof_a_bad_head_or_its_frozen_deadline() {
    let mut bad_head = build_reply(OUTCOME_OK, 0, 0, b"");
    bad_head[1] = 1;
    for transport in [Transport::Quic, Transport::Tcp] {
        for event in ["an EOF", "a bad head", "the deadline"] {
            let mut harness = Harness::with_upstreams(ServerLimits::default(), &[UPSTREAM]);
            let mut client = Client::connect(&mut harness, transport);
            let key = client.send(
                &mut harness,
                &build_request(WIRE_OP_QUERY, b"", b"/feed", b"", 0),
            );
            let id = harness.dial_upstream();
            harness.write_upstream(id);
            client.stop(&mut harness, key, ERR_VIEW_CLOSED);
            let stopped_at = harness.now;
            assert_eq!(
                harness.core.jobs.upstreams.conns[&id].phase,
                ConnPhase::Stopped(VarInt::from_u32(ERR_VIEW_CLOSED))
            );
            match event {
                "an EOF" => harness.core.handle_upstream_eof(id, harness.now),
                "a bad head" => {
                    harness.feed_upstream(id, &bad_head);
                }
                _ => client.wait(&mut harness, UPSTREAM_TIMEOUT),
            }
            let row = format!("{transport:?} {event}");
            assert_eq!(
                client.read(&mut harness, key),
                Seen::Reset(Vec::new(), ERR_VIEW_CLOSED),
                "{row}"
            );
            assert_eq!(harness.core.shared().upstream_sockets(), 0, "{row}");
            assert!(harness.now <= stopped_at + UPSTREAM_TIMEOUT, "{row}");
            assert_eq!(harness.take_summary().len(), 1, "{row}");
        }
    }
}

#[test]
fn a_cancelled_upload_whose_upstream_reads_a_byte_a_second_ends_sixty_seconds_after_the_stop() {
    for transport in [Transport::Quic, Transport::Tcp] {
        let mut harness = Harness::with_upstreams(ServerLimits::default(), &[UPSTREAM]);
        let body = vec![3u8; 64 * 1024];
        let mut client = Client::connect(&mut harness, transport);
        let key = client.send(
            &mut harness,
            &build_upload(WIRE_OP_ACTION, b"/upload", &body),
        );
        let id = harness.dial_upstream();
        let mut taken = Vec::new();
        harness
            .core
            .poll_upstream_bytes(id, &mut CappedWriter::new(&mut taken, 1), harness.now);
        client.stop(&mut harness, key, ERR_VIEW_CLOSED);
        let stopped_at = harness.now;
        if let Link::Tcp(tcp, _) = &mut client.link {
            tcp.link.mux_mut().set_keep_alive(true, harness.now);
        }
        for second in 1..=60 {
            harness.now = stopped_at + Duration::from_secs(second);
            let state = harness.core.poll_upstream_bytes(
                id,
                &mut CappedWriter::new(&mut taken, 1),
                harness.now,
            );
            if second % 20 == 0 {
                match &mut client.link {
                    Link::Quic(quic) => {
                        quic.connection.ping();
                        quic.connection.handle_timeout(harness.now);
                        harness.pump_quic(quic);
                    }
                    Link::Tcp(tcp, events) => {
                        let _ = tcp.link.mux_mut().handle_timeout(harness.now);
                        events.extend(harness.pump_tcp(tcp));
                    }
                }
            }
            harness.core.handle_timeout(harness.now);
            if second < 60 {
                assert_eq!(state, UpstreamState::Blocked, "{transport:?} {second} s");
                assert_eq!(
                    harness.core.shared().upstream_sockets(),
                    1,
                    "{transport:?} {second} s"
                );
            }
        }
        assert_eq!(harness.core.shared().upstream_sockets(), 0, "{transport:?}");
        assert!(
            taken.len() > 50 && taken.len() < 64,
            "{transport:?} {}",
            taken.len()
        );
        assert_eq!(
            client.read(&mut harness, key),
            Seen::Reset(Vec::new(), ERR_VIEW_CLOSED),
            "{transport:?}"
        );
    }
}

#[test]
fn a_stop_at_the_socket_gate_frees_the_request_and_its_deadline_does_not_fire_later() {
    for transport in [Transport::Quic, Transport::Tcp] {
        let mut harness = Harness::with_upstreams(ServerLimits::default(), &[UPSTREAM]);
        let shared = harness.core.shared().clone();
        let mut client = Client::connect(&mut harness, transport);
        let request = build_upload(WIRE_OP_ACTION, b"/pay", &vec![2u8; GATE_BODY]);
        let (key, filler) = send_behind_closed_gate(&mut harness, &mut client, &request, false);
        assert!(shared.waiting_request_bytes() >= GATE_BODY, "{transport:?}");
        client.stop(&mut harness, key, ERR_VIEW_CLOSED);
        assert_eq!(shared.waiting_request_bytes(), 0, "{transport:?}");
        let find_exchange =
            |harness: &Harness, client: &Client| -> Option<(bool, bool, Option<Instant>)> {
                let exchanges = match (&client.link, key) {
                    (Link::Quic(quic), Key::Quic(stream)) => {
                        harness.core.quic[&quic.handle].exchanges.get(&stream)
                    }
                    (Link::Tcp(tcp, _), Key::Tcp(stream)) => {
                        harness.core.tcp[&tcp.id].exchanges.get(&stream)
                    }
                    _ => unreachable!("a key of the other transport"),
                };
                exchanges.map(|exchange| {
                    (
                        exchange.is_send_done,
                        exchange.response.is_some(),
                        exchange.gate_deadline(),
                    )
                })
            };
        assert_eq!(
            find_exchange(&harness, &client),
            Some((true, false, None)),
            "{transport:?} the exchange waits for its FIN without a deadline"
        );
        drop(filler);
        client.wait(&mut harness, UPSTREAM_TIMEOUT);
        assert_eq!(
            find_exchange(&harness, &client),
            Some((true, false, None)),
            "{transport:?} the gate does not answer a stopped stream"
        );
        assert!(
            harness.core.jobs.upstreams.conns.is_empty(),
            "{transport:?}"
        );
    }
}

#[test]
fn a_quiet_live_stream_closes_its_socket_on_every_path_that_drops_its_exchange() {
    let mut head = build_reply(OUTCOME_OK, CONTENT_BYTES, 0, b"");
    head[8..12].copy_from_slice(&u32::MAX.to_le_bytes());
    let room = build_request(WIRE_OP_STREAM, b"", b"/room", b"", 0);
    for path in [
        "a TCP peer that times out",
        "a TLS error",
        "a write that meets the stop",
    ] {
        let mut harness = Harness::with_upstreams(ServerLimits::default(), &[UPSTREAM]);
        let transport = if path.contains("stop") {
            Transport::Quic
        } else {
            Transport::Tcp
        };
        let mut client = Client::connect(&mut harness, transport);
        let key = client.send(&mut harness, &room);
        let id = harness.dial_upstream();
        harness.write_upstream(id);
        assert_eq!(
            client.relay(&mut harness, key, id, &head),
            Seen::Open(head.clone())
        );
        assert_eq!(
            harness.core.jobs.upstreams.conns[&id].deadline, None,
            "{path}"
        );
        match (&mut client.link, path) {
            (Link::Tcp(_, _), "a TCP peer that times out") => {
                harness.now += IDLE_TIMEOUT;
                harness.core.handle_timeout(harness.now);
            }
            (Link::Tcp(tcp, _), _) => {
                let record = [&[0x17, 0x03, 0x03, 0x00, 0x20][..], &[0; 32]].concat();
                harness.core.handle_tcp_bytes(tcp.id, &record, harness.now);
            }
            (Link::Quic(quic), _) => {
                let Key::Quic(stream) = key else {
                    unreachable!("a QUIC key");
                };
                quic.connection
                    .recv_stream(stream)
                    .stop(VarInt::from_u32(ERR_CANCELLED))
                    .unwrap();
                let mut buffer = Vec::new();
                while let Some(transmit) =
                    quic.connection.poll_transmit(harness.now, 1, &mut buffer)
                {
                    let datagram = BytesMut::from(&buffer[..transmit.size]);
                    buffer.clear();
                    let core = &mut harness.core;
                    let event = core.endpoint.handle(
                        harness.now,
                        quic.addr,
                        Some(SERVER.ip()),
                        None,
                        datagram,
                        &mut Vec::new(),
                    );
                    if let Some(DatagramEvent::ConnectionEvent(handle, event)) = event {
                        core.quic
                            .get_mut(&handle)
                            .unwrap()
                            .connection
                            .handle_event(event);
                    }
                }
                harness.feed_upstream(id, b"chunk");
                assert!(
                    harness.core.quic[&quic.handle]
                        .exchanges
                        .get(&stream)
                        .is_none_or(|exchange| exchange.is_send_done),
                    "the write met the stop before its event"
                );
            }
        }
        harness.core.resume_memory_paused(harness.now);
        assert_eq!(harness.core.shared().upstream_sockets(), 0, "{path}");
        assert!(harness.find_upstream_address(id).is_none(), "{path}");
        let ready: Vec<UpstreamId> = std::iter::from_fn(|| harness.poll_ready_id()).collect();
        assert!(ready.contains(&id), "{path} the loop closes the socket");
    }
}

#[test]
fn a_live_stream_whose_upstream_stops_reading_its_body_after_ok_closes_after_sixty_seconds_without_progress()
 {
    let mut head = build_reply(OUTCOME_OK, CONTENT_BYTES, 0, b"");
    head[8..12].copy_from_slice(&u32::MAX.to_le_bytes());
    for transport in [Transport::Quic, Transport::Tcp] {
        let mut harness = Harness::with_upstreams(ServerLimits::default(), &[UPSTREAM]);
        let body = vec![1u8; 1 << 20];
        let mut client = Client::connect(&mut harness, transport);
        let key = client.send(&mut harness, &build_upload(WIRE_OP_STREAM, b"/room", &body));
        let id = harness.dial_upstream();
        let mut taken = Vec::new();
        harness.core.poll_upstream_bytes(
            id,
            &mut CappedWriter::new(&mut taken, 64 * 1024),
            harness.now,
        );
        assert_eq!(
            client.relay(&mut harness, key, id, &head),
            Seen::Open(head.clone())
        );
        assert!(
            harness.core.jobs.upstreams.conns[&id].deadline.is_some(),
            "{transport:?} the unwritten body keeps the clock"
        );
        client.wait(&mut harness, UPSTREAM_TIMEOUT);
        assert_eq!(
            client.read(&mut harness, key),
            Seen::Reset(head.clone(), ERR_CANCELLED),
            "{transport:?}"
        );
        assert!(
            harness.core.shared().memory_used() < body.len(),
            "{transport:?}"
        );
    }
}

#[test]
fn the_summary_has_one_line_for_each_failing_address_and_one_for_the_busy_answers() {
    let mut harness = Harness::with_upstreams(
        ServerLimits::default(),
        &["127.0.0.1:9001", "hello=127.0.0.1:9002"],
    );
    let refused = io::Error::from(ErrorKind::ConnectionRefused);
    let timed_out = io::Error::from(ErrorKind::TimedOut);
    for (slug, error) in [
        (b"".as_slice(), &refused),
        (b"", &timed_out),
        (b"hello", &refused),
    ] {
        let mut client = Client::connect(&mut harness, Transport::Tcp);
        let key = client.send(
            &mut harness,
            &build_request(WIRE_OP_QUERY, slug, b"/feed", b"", 0),
        );
        let id = harness.find_dial();
        harness.core.handle_upstream_failed(id, error, harness.now);
        assert!(matches!(client.read(&mut harness, key), Seen::Done(_)));
    }
    for reply in [
        build_reply(OUTCOME_APP_ERROR, 0, 7, b"denied"),
        build_reply(OUTCOME_GATEWAY_ERROR, 0, TRANSPORT_ERR_BUSY, b""),
    ] {
        let (_, seen) = ask_upstream(
            &mut harness,
            Transport::Tcp,
            &build_request(WIRE_OP_QUERY, b"", b"/feed", b"", 0),
            &reply,
        );
        assert_eq!(
            seen,
            Seen::Done(reply),
            "an answer of the upstream is relayed as it is"
        );
    }
    let shared = harness.core.shared().clone();
    let held = hold_sockets(&shared, shared.max_upstream_sockets());
    harness.ask(
        Transport::Tcp,
        &build_request(WIRE_OP_STREAM, b"", b"/room", b"", 0),
    );
    drop(held);
    assert_eq!(
        harness.take_summary(),
        [
            format!("upstream 127.0.0.1:9001 failed 2 times, last: {timed_out}"),
            format!("upstream 127.0.0.1:9002 failed 1 time, last: {refused}"),
            "returned Busy for 1 request (stream_share=1)".to_owned(),
        ]
    );
}

#[test]
fn a_static_read_a_file_open_a_router_job_and_an_upstream_socket_that_wait_count_in_the_queued_line()
 {
    let router = Router::new().query("/q", |_| Ok(crate::router::Reply::text("q")));
    let mut harness = Harness::with_backends(
        ServerLimits {
            max_memory_bytes: 1 << 20,
            ..ServerLimits::default()
        },
        router,
        &["hello=127.0.0.1:9001"],
    );
    harness
        .dir
        .write("big.bin", &vec![0x5Au8; 4 * STATIC_CHUNK_SIZE]);
    harness.dir.write("small.txt", b"small");
    let shared = harness.core.shared().clone();
    let mut client = harness.connect_tcp();
    let open = |harness: &mut Harness, client: &mut TcpClient, slug: &[u8], route: &[u8]| {
        let request = build_request(WIRE_OP_QUERY, slug, route, b"", 0);
        let stream = client.link.mux_mut().open_stream(request, 0, true).unwrap();
        harness.pump_tcp(client);
        stream
    };
    let held = hold_sockets(&shared, shared.max_upstream_sockets());
    open(&mut harness, &mut client, b"hello", b"/feed");
    let download = open(&mut harness, &mut client, b"", b"/big.bin");
    let mut other = shared.admit_tcp(IpKey::V4(77), harness.now).unwrap();
    other.sync_memory(shared.rules().cap, 0);
    open(&mut harness, &mut client, b"", b"/q");
    open(&mut harness, &mut client, b"", b"/small.txt");
    client
        .link
        .mux_mut()
        .grant_credit(download, MUX_FILE_INITIAL_CREDIT);
    harness.pump_tcp(&mut client);

    let queued: Vec<String> = shared
        .run_housekeeping(harness.now, 0)
        .into_iter()
        .filter(|line| line.starts_with("queued "))
        .collect();
    assert_eq!(
        queued,
        ["queued 4 operations (reply_read=1, file_open=1, router_job=1, upstream_socket=1)"]
    );
    drop((held, other));
}

// Catches an upstream `Busy` forwarded unchanged on an `ACTION` (causing the client to retry after the upstream may have
// started it) or rewritten on a `QUERY`
#[test]
fn an_upstream_busy_reaches_an_action_as_upstream_unavailable_and_a_query_as_busy() {
    let busy = build_reply(OUTCOME_GATEWAY_ERROR, 0, TRANSPORT_ERR_BUSY, b"");
    let unavailable = build_reply(
        OUTCOME_GATEWAY_ERROR,
        0,
        TRANSPORT_ERR_UPSTREAM_UNAVAILABLE,
        b"",
    );
    let query = build_request(WIRE_OP_QUERY, b"", b"/feed", b"", 0);
    let action = [
        build_request(WIRE_OP_ACTION, b"", b"/pay", b"", 3),
        b"abc".to_vec(),
    ]
    .concat();
    for transport in [Transport::Quic, Transport::Tcp] {
        for (request, relayed) in [(&query, &busy), (&action, &unavailable)] {
            let mut harness = Harness::with_upstreams(ServerLimits::default(), &[UPSTREAM]);
            let mut client = Client::connect(&mut harness, transport);
            let key = client.send(&mut harness, request);
            let id = harness.dial_upstream();
            harness.write_upstream(id);
            assert_eq!(
                client.relay(&mut harness, key, id, &busy),
                Seen::Done(relayed.clone()),
                "{transport:?}"
            );
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Seen {
    Done(Vec<u8>),
    Reset(Vec<u8>, u32),
    Open(Vec<u8>),
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub(super) enum Key {
    Quic(StreamId),
    Tcp(u32),
}

/// A client reads a stream it stopped as closed, so it keeps a count at each stop, the `RESET_STREAM` frames of QUIC or
/// the open streams of TCP, and a reset that arrives later shows with the code of the stop.
pub(super) struct Client {
    pub(super) link: Link,
    pub(super) seen: HashMap<Key, Seen>,
    pub(super) stops: HashMap<Key, (u64, u32)>,
}

pub(super) enum Link {
    Quic(QuicClient),
    Tcp(TcpClient, Vec<MuxEvent>),
}

impl Client {
    pub(super) fn connect(harness: &mut Harness, transport: Transport) -> Self {
        Self::connect_at(harness, transport, CLIENT)
    }

    pub(super) fn connect_at(
        harness: &mut Harness,
        transport: Transport,
        addr: SocketAddr,
    ) -> Self {
        match transport {
            Transport::Quic => Self::from_link(Link::Quic(
                harness.connect_quic_at(build_quic_config(), addr),
            )),
            Transport::Tcp => Self::from_link(Link::Tcp(
                harness.connect_tcp_at(addr).expect("TCP client admitted"),
                Vec::new(),
            )),
        }
    }

    pub(super) fn from_link(link: Link) -> Self {
        Self {
            link,
            seen: HashMap::new(),
            stops: HashMap::new(),
        }
    }

    pub(super) fn send(&mut self, harness: &mut Harness, request: &[u8]) -> Key {
        match &mut self.link {
            Link::Quic(client) => Key::Quic(harness.send_quic(client, request, true)),
            Link::Tcp(client, events) => {
                let head_len = find_head_len(request);
                let mux = client.link.mux_mut();
                let is_head_only = head_len == request.len();
                let stream = mux
                    .open_stream(
                        request[..head_len].to_vec(),
                        MUX_FILE_INITIAL_CREDIT,
                        is_head_only,
                    )
                    .unwrap();
                if !is_head_only {
                    mux.send_data(stream, Bytes::copy_from_slice(&request[head_len..]), true);
                }
                events.extend(harness.pump_tcp(client));
                Key::Tcp(stream)
            }
        }
    }

    pub(super) fn send_unfinished(&mut self, harness: &mut Harness, request: &[u8]) -> Key {
        match &mut self.link {
            Link::Quic(client) => Key::Quic(harness.send_quic(client, request, false)),
            Link::Tcp(client, events) => {
                let head_len = find_head_len(request);
                let mux = client.link.mux_mut();
                let stream = mux
                    .open_stream(request[..head_len].to_vec(), MUX_FILE_INITIAL_CREDIT, false)
                    .unwrap();
                mux.send_data(stream, Bytes::copy_from_slice(&request[head_len..]), false);
                events.extend(harness.pump_tcp(client));
                Key::Tcp(stream)
            }
        }
    }

    pub(super) fn send_rest(&mut self, harness: &mut Harness, key: Key, rest: &[u8], fin: bool) {
        match (&mut self.link, key) {
            (Link::Quic(client), Key::Quic(stream)) => {
                harness.write_quic(client, stream, rest, fin);
            }
            (Link::Tcp(client, events), Key::Tcp(stream)) => {
                client
                    .link
                    .mux_mut()
                    .send_data(stream, Bytes::copy_from_slice(rest), fin);
                events.extend(harness.pump_tcp(client));
            }
            _ => unreachable!("a key of the other transport"),
        }
    }

    pub(super) fn send_open(&mut self, harness: &mut Harness, head: &[u8]) -> Key {
        match &mut self.link {
            Link::Quic(client) => Key::Quic(harness.send_quic(client, head, false)),
            Link::Tcp(client, events) => {
                let stream = client
                    .link
                    .mux_mut()
                    .open_stream(head.to_vec(), MUX_FILE_INITIAL_CREDIT, false)
                    .unwrap();
                events.extend(harness.pump_tcp(client));
                Key::Tcp(stream)
            }
        }
    }

    pub(super) fn stop(&mut self, harness: &mut Harness, key: Key, code: u32) {
        match (&mut self.link, key) {
            (Link::Quic(client), Key::Quic(stream)) => {
                let resets = client.connection.stats().frame_rx.reset_stream;
                self.stops.insert(key, (resets, code));
                client
                    .connection
                    .recv_stream(stream)
                    .stop(VarInt::from_u32(code))
                    .unwrap();
                harness.pump_quic(client);
            }
            (Link::Tcp(client, events), Key::Tcp(stream)) => {
                let open = client.link.mux().active_streams() as u64;
                self.stops.insert(key, (open, code));
                client.link.mux_mut().stop_recv(stream, code);
                events.extend(harness.pump_tcp(client));
            }
            _ => unreachable!("a key of the other transport"),
        }
    }

    pub(super) fn reset_request(&mut self, harness: &mut Harness, key: Key) {
        match (&mut self.link, key) {
            (Link::Quic(client), Key::Quic(stream)) => {
                client
                    .connection
                    .send_stream(stream)
                    .reset(VarInt::from_u32(ERR_CANCELLED))
                    .unwrap();
                harness.pump_quic(client);
            }
            (Link::Tcp(client, events), Key::Tcp(stream)) => {
                client.link.mux_mut().reset_send(stream, ERR_CANCELLED);
                events.extend(harness.pump_tcp(client));
            }
            _ => unreachable!("a key of the other transport"),
        }
    }

    pub(super) fn read(&mut self, harness: &mut Harness, key: Key) -> Seen {
        let count = match &mut self.link {
            Link::Quic(client) => {
                harness.pump_quic(client);
                let Key::Quic(stream) = key else {
                    unreachable!("a key of the other transport");
                };
                let entry = self.seen.entry(key).or_insert(Seen::Open(Vec::new()));
                read_quic_stream(client, stream, entry);
                client.connection.stats().frame_rx.reset_stream
            }
            Link::Tcp(client, events) => {
                events.extend(harness.pump_tcp(client));
                for event in mem::take(events) {
                    let (stream_id, step) = match event {
                        MuxEvent::Headers { stream_id, payload } => (stream_id, Ok(payload)),
                        MuxEvent::Data { stream_id, payload } => {
                            client.link.mux_mut().on_bytes_consumed(
                                stream_id,
                                payload.len() as u32,
                                MUX_FILE_INITIAL_CREDIT,
                                false,
                                harness.now,
                            );
                            (stream_id, Ok(payload))
                        }
                        MuxEvent::Fin { stream_id } => (stream_id, Err(None)),
                        MuxEvent::Reset { stream_id, code } => (stream_id, Err(Some(code))),
                        MuxEvent::Stopped { .. } => continue,
                    };
                    let entry = self
                        .seen
                        .entry(Key::Tcp(stream_id))
                        .or_insert(Seen::Open(Vec::new()));
                    let Seen::Open(bytes) = entry else {
                        continue;
                    };
                    *entry = match step {
                        Ok(payload) => Seen::Open([mem::take(bytes), payload].concat()),
                        Err(None) => Seen::Done(mem::take(bytes)),
                        Err(Some(code)) => Seen::Reset(mem::take(bytes), code),
                    };
                }
                client.link.mux().active_streams() as u64
            }
        };
        let entry = self.seen.entry(key).or_insert(Seen::Open(Vec::new()));
        if let (Some(&(at_stop, code)), Seen::Open(bytes)) = (self.stops.get(&key), &mut *entry) {
            let has_reset = match self.link {
                Link::Quic(_) => count > at_stop,
                Link::Tcp(..) => count < at_stop,
            };
            if has_reset {
                *entry = Seen::Reset(mem::take(bytes), code);
            }
        }
        entry.clone()
    }

    pub(super) fn relay(
        &mut self,
        harness: &mut Harness,
        key: Key,
        id: UpstreamId,
        reply: &[u8],
    ) -> Seen {
        let mut fed = 0;
        let mut received = 0;
        let mut idle_rounds = 0;
        loop {
            let step = harness.feed_upstream(id, &reply[fed..]);
            fed += step;
            let seen = self.read(harness, key);
            let Seen::Open(bytes) = &seen else {
                return seen;
            };
            if step == 0 && bytes.len() == received {
                idle_rounds += 1;
                if idle_rounds == 3 {
                    return seen;
                }
            } else {
                idle_rounds = 0;
            }
            received = bytes.len();
        }
    }

    pub(super) fn wait(&mut self, harness: &mut Harness, total: Duration) {
        let end = harness.now + total;
        if let Link::Tcp(client, _) = &mut self.link {
            client.link.mux_mut().set_keep_alive(true, harness.now);
        }
        while harness.now < end {
            harness.now = (harness.now + Duration::from_secs(20)).min(end);
            match &mut self.link {
                Link::Quic(client) => {
                    client.connection.ping();
                    client.connection.handle_timeout(harness.now);
                    harness.core.handle_timeout(harness.now);
                    harness.pump_quic(client);
                }
                Link::Tcp(client, events) => {
                    client.link.mux_mut().handle_timeout(harness.now).unwrap();
                    harness.core.handle_timeout(harness.now);
                    events.extend(harness.pump_tcp(client));
                }
            }
        }
    }

    pub(super) fn end_with_eof(&mut self, harness: &mut Harness, key: Key, id: UpstreamId) -> Seen {
        for _ in 0..8 {
            if harness.core.poll_upstream_read(id, harness.now) > 0 {
                harness.core.handle_upstream_eof(id, harness.now);
                return self.read(harness, key);
            }
            self.read(harness, key);
        }
        panic!("the read of the upstream stays parked");
    }
}

pub(super) fn find_head_len(request: &[u8]) -> usize {
    let header = RequestHeader::from_le_bytes(request[..REQUEST_SIZE].try_into().unwrap());
    REQUEST_SIZE
        + usize::from(header.slug_len)
        + usize::from(header.path_len)
        + usize::from(header.meta_len)
}

impl Harness {
    pub(super) fn dial_upstream(&mut self) -> UpstreamId {
        let id = self.find_dial();
        self.core.handle_upstream_connected(id, false, self.now);
        id
    }

    pub(super) fn feed_upstream(&mut self, id: UpstreamId, bytes: &[u8]) -> usize {
        let mut fed = 0;
        while fed < bytes.len() {
            let room = self.core.poll_upstream_read(id, self.now);
            if room == 0 {
                break;
            }
            let len = room.min(bytes.len() - fed);
            self.core
                .handle_upstream_bytes(id, &bytes[fed..fed + len], self.now);
            fed += len;
        }
        fed
    }

    /// Whether the recv half of the exchange of `key` is done, `None` once the server forgot the exchange.
    pub(super) fn find_recv_done(&self, key: Key) -> Option<bool> {
        match key {
            Key::Quic(stream) => self
                .core
                .quic
                .values()
                .find_map(|peer| peer.exchanges.get(&stream))
                .map(|exchange| exchange.is_recv_done),
            Key::Tcp(stream) => self
                .core
                .tcp
                .values()
                .find_map(|peer| peer.exchanges.get(&stream))
                .map(|exchange| exchange.is_recv_done),
        }
    }

    pub(super) fn find_dial(&mut self) -> UpstreamId {
        loop {
            let id = self.next_ready_upstream();
            if self
                .core
                .jobs
                .upstreams
                .conns
                .get(&id)
                .is_some_and(|conn| !conn.is_connected())
            {
                return id;
            }
        }
    }

    fn next_ready_upstream(&mut self) -> UpstreamId {
        self.poll_ready_id()
            .expect("an upstream socket waits for the loop")
    }

    fn poll_ready_id(&mut self) -> Option<UpstreamId> {
        self.core
            .poll_ready_upstream(self.now)
            .map(|ready| match ready {
                UpstreamReady::Open { id, .. }
                | UpstreamReady::Idle { id, .. }
                | UpstreamReady::Close(id) => id,
            })
    }

    fn collect_ready(&mut self) -> Vec<UpstreamReady> {
        std::iter::from_fn(|| self.core.poll_ready_upstream(self.now)).collect()
    }

    /// The answer for a conn that ended, past the entries of earlier reads of the same id.
    fn find_end(&mut self, id: UpstreamId) -> UpstreamReady {
        let ready = self.collect_ready();
        assert!(
            !self.core.jobs.upstreams.conns.contains_key(&id),
            "{ready:?}"
        );
        ready
            .into_iter()
            .find(|ready| match ready {
                UpstreamReady::Idle { id: end, .. } | UpstreamReady::Close(end) => *end == id,
                UpstreamReady::Open { .. } => false,
            })
            .expect("an answer for the conn that ended")
    }

    fn find_newest_id(&self) -> UpstreamId {
        UpstreamId(self.core.jobs.upstreams.next_id - 1)
    }

    /// Plays the loop that hands an idle socket to the request opened last.
    fn reuse_upstream(&mut self) -> UpstreamId {
        let id = self.find_newest_id();
        let ready = self.collect_ready();
        assert!(
            ready.iter().any(|ready| matches!(ready, UpstreamReady::Open { id: open, may_reuse: true, .. } if *open == id)),
            "{ready:?}"
        );
        self.core.handle_upstream_connected(id, true, self.now);
        id
    }

    fn find_upstream_address(&self, id: UpstreamId) -> Option<String> {
        let conn = self.core.jobs.upstreams.conns.get(&id)?;
        Some(
            self.core
                .backends
                .upstreams
                .address(conn.upstream)
                .to_string(),
        )
    }

    fn write_upstream(&mut self, id: UpstreamId) -> Vec<u8> {
        let mut forwarded = Vec::new();
        let state = self.core.poll_upstream_bytes(id, &mut forwarded, self.now);
        assert_eq!(state, UpstreamState::Open);
        forwarded
    }

    fn take_summary(&mut self) -> Vec<String> {
        let at = self.now + 2 * REJECTION_SUMMARY_INTERVAL + Duration::from_secs(3600);
        self.core
            .shared()
            .run_housekeeping(at, 0)
            .into_iter()
            .filter(|line| line.starts_with("upstream ") || line.starts_with("returned "))
            .collect()
    }
}

#[rustfmt::skip]
struct FailureRow<'a> {
    name          : &'a str,
    request       : &'a [u8],
    reply         : Vec<u8>,
    ends_with_eof : bool,
    expected      : Seen,
}

struct FailingWriter(Option<ErrorKind>);

impl Write for FailingWriter {
    fn write(&mut self, _: &[u8]) -> io::Result<usize> {
        Err(self.0.unwrap_or(ErrorKind::WouldBlock).into())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn ask_upstream(
    harness: &mut Harness,
    transport: Transport,
    request: &[u8],
    reply: &[u8],
) -> (Vec<u8>, Seen) {
    let mut client = Client::connect(harness, transport);
    let key = client.send(harness, request);
    let id = harness.dial_upstream();
    let forwarded = harness.write_upstream(id);
    (forwarded, client.relay(harness, key, id, reply))
}

fn read_quic_stream(client: &mut QuicClient, stream: StreamId, seen: &mut Seen) {
    let Seen::Open(bytes) = seen else {
        return;
    };
    let mut recv = client.connection.recv_stream(stream);
    let Ok(mut chunks) = recv.read(true) else {
        return;
    };
    let mut next = None;
    loop {
        match chunks.next(usize::MAX) {
            Ok(Some(chunk)) => bytes.extend_from_slice(&chunk.bytes),
            Ok(None) => {
                next = Some(Seen::Done(mem::take(bytes)));
                break;
            }
            Err(ReadError::Blocked) => break,
            Err(ReadError::Reset(code)) => {
                next = Some(Seen::Reset(mem::take(bytes), code.into_inner() as u32));
                break;
            }
        }
    }
    let _ = chunks.finalize();
    if let Some(next) = next {
        *seen = next;
    }
}

/// Sends `request` short of its last byte, so its head reserves its body, then holds the whole share of the IP of
/// `CLIENT` and sends that byte, so the body meets the closed gate of its IP. A `fin` of `false` leaves the request
/// half open.
fn send_behind_closed_gate(
    harness: &mut Harness,
    client: &mut Client,
    request: &[u8],
    fin: bool,
) -> (Key, PeerGuard) {
    let (sent, last) = request.split_at(request.len() - 1);
    let key = client.send_unfinished(harness, sent);
    let filler = fill_share_of_address(
        harness.core.shared(),
        IpKey::from_ip(CLIENT.ip()),
        harness.now,
    );
    client.send_rest(harness, key, last, fin);
    (key, filler)
}

/// A symlink under Unix and a junction under Windows, which needs no privilege.
fn link_folder(link: &std::path::Path, target: &std::path::Path) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).unwrap();
    #[cfg(windows)]
    {
        let output = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    }
}

/// Opens streams with `head` until the credit of the connection holds the last one in the queue of the client, and
/// returns that stream.
fn send_until_credit_runs_out(
    harness: &mut Harness,
    client: &mut TcpClient,
    events: &mut Vec<MuxEvent>,
    head: &[u8],
) -> u32 {
    for _ in 0..MUX_MAX_STREAMS {
        let stream = client
            .link
            .mux_mut()
            .open_stream(head.to_vec(), MUX_FILE_INITIAL_CREDIT, true)
            .unwrap();
        events.extend(harness.pump_tcp(client));
        if client.link.mux().queued_send_len(stream) > 0 {
            return stream;
        }
    }
    panic!("the credit of the connection holds {MUX_MAX_STREAMS} heads");
}

fn hold_sockets(shared: &Arc<SharedLimits>, count: usize) -> Vec<UpstreamSlot> {
    hold_ip_sockets(shared, None, count)
}

fn hold_ip_sockets(
    shared: &Arc<SharedLimits>,
    ip_counters: Option<&Arc<IpCounters>>,
    count: usize,
) -> Vec<UpstreamSlot> {
    (0..count)
        .map(
            |_| match shared.try_acquire_upstream_socket(ip_counters, false) {
                SocketAcquire::Acquired(slot) => slot,
                _ => panic!("a free socket slot"),
            },
        )
        .collect()
}

fn read_forwarded_header(forwarded: &[u8]) -> RequestHeader {
    RequestHeader::from_le_bytes(forwarded[..REQUEST_SIZE].try_into().unwrap())
}

fn build_quic_config() -> ClientConfig {
    build_client_quic_config(None, Arc::new(SystemClock)).unwrap()
}
