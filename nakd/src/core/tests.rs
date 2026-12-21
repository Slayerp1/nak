use std::io::{PipeReader, Read, pipe};
use std::mem::offset_of;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::Instant;

use bytes::{Bytes, BytesMut};
use mio::{Poll, Token};
use quinn_proto::{
    ApplicationClose, ClientConfig, Connection, ConnectionError, ConnectionHandle, DatagramEvent, Endpoint,
    EndpointConfig, Event, StreamId,
};
use rustls::ClientConnection;
use rustls_pki_types::ServerName;
use sha2::{Digest, Sha256};

use nak_abi::wire::{
    CONTENT_BYTES, CONTENT_UTF8, FLIGHT1_NAK_FOLLOWS, Flight1ResponseHeader, MAX_REQUEST_HEADERS_BYTES,
    MAX_ROUTE_BYTES, MAX_SQE_META_BYTES, MUX_FILE_INITIAL_CREDIT, MUX_MAX_RESP_STREAM_CREDIT, MUX_MAX_STREAMS,
    OUTCOME_GATEWAY_ERROR, REQ_FLAG_0RTT, RequestHeader, TRANSPORT_ERR_BUSY, TRANSPORT_ERR_INVALID_ARG,
    TRANSPORT_ERR_NOT_FOUND, WIRE_OP_ACTION, WIRE_OP_FETCH_SYM, WIRE_OP_LIST_APPS, WIRE_OP_QUERY, WIRE_OP_STREAM,
};
use nak_pack::asset_index::{AssetEntry, encode_asset_index};
use nak_transport::{
    IDLE_TIMEOUT, MAX_TRANSMIT_SEGMENTS, MuxEvent, SystemClock, build_client_quic_config, build_client_tls_config,
};

use super::exchange::{FLIGHT1_REQUEST_BYTES, REQUEST_BYTES};
use super::*;
use crate::limits::{CounterSnapshot, UpstreamSlot};
use crate::log::Log;
use crate::router::install_panic_hook;
use crate::startup::{KeyFiles, ServeOptions, ServerLimits};
use crate::static_files::{STATIC_CHUNK_BYTES, StaticFiles};
use crate::test_support::{
    PUBLISHER_KEY, SYMBOL_TABLE, TEST_IO_WORKERS, TempDir, build_image, build_image_with_assets,
    build_image_with_symbols, build_large_image, build_one_file, build_open, build_request, build_test_sizing,
    build_test_sizing_for, mark_early,
};

const SERVER: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 9000);
const MUX_READ: LinkRead = LinkRead {
    room: usize::MAX,
    needs_read: false,
};
const MUX_OPEN: LinkState = LinkState::Open(MUX_READ);
const MUX_BLOCKED: LinkState = LinkState::Blocked(MUX_READ);
const CLIENT: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 50_000);
const SERVER_NAME: &str = "127.0.0.1";
const LARGE_IMAGE_CODE_BYTES: usize = 1100 * 1024;
const FLIGHT1_RESPONSE_BYTES: usize = size_of::<Flight1ResponseHeader>();
const INITIAL_MTU: u16 = 1200;

static NEXT_ASK_SEQ: AtomicU64 = AtomicU64::new(0);

#[test]
fn a_folder_answers_its_apps_its_catalog_and_its_symbol_tables_on_both_transports() {
    for transport in [Transport::Quic, Transport::Tcp] {
        let mut harness = Harness::new();
        let index = harness.index.clone();
        let opened = harness.ask(transport, &build_open(b"/", 0));
        assert_eq!(
            opened,
            Reply::Bytes(build_flight1(FLIGHT1_NAK_FOLLOWS, "", &index)),
            "{transport:?}"
        );
        let Reply::Bytes(hello) = harness.ask(transport, &build_open(b"/hello?x=1", 0)) else {
            panic!("{transport:?} answers /hello");
        };
        let header = Flight1ResponseHeader::from_le_bytes(hello[..FLIGHT1_RESPONSE_BYTES].try_into().unwrap());
        assert_eq!((header.status, header.slug_len), (FLIGHT1_NAK_FOLLOWS, 5));
        assert_eq!(&hello[FLIGHT1_RESPONSE_BYTES..FLIGHT1_RESPONSE_BYTES + 5], b"hello");

        let Reply::Bytes(listed) = harness.ask(transport, &build_request(WIRE_OP_LIST_APPS, b"", b"", b"", 0)) else {
            panic!("{transport:?} lists the apps");
        };
        assert_eq!(&listed[RESPONSE_BYTES..], &harness.catalog.body()[..]);

        let symbols = harness.ask(transport, &build_request(WIRE_OP_FETCH_SYM, b"", b"", b"", 0));
        let mut expected = ResponseHeader {
            outcome: OUTCOME_OK,
            reserved: 0,
            content_type: CONTENT_UTF8,
            code: 0,
            body_len_hint: SYMBOL_TABLE.len() as u32,
        }
        .to_le_bytes()
        .to_vec();
        expected.extend_from_slice(SYMBOL_TABLE.as_bytes());
        assert_eq!(symbols, Reply::Bytes(expected), "{transport:?}");

        let not_found = Reply::Bytes(build_gateway_error(TRANSPORT_ERR_NOT_FOUND));
        let gateway_rows: [(&str, Vec<u8>, &Reply); 2] = [
            (
                "a table the app lacks",
                build_request(WIRE_OP_FETCH_SYM, b"hello", b"", b"", 0),
                &not_found,
            ),
            (
                "a slug the folder lacks",
                build_request(WIRE_OP_FETCH_SYM, b"absent", b"", b"", 0),
                &not_found,
            ),
        ];
        for (name, request, reply) in gateway_rows {
            assert_eq!(&harness.ask(transport, &request), reply, "{transport:?} {name}");
        }
        let reserved_meta = build_meta(b"nak-client-ip", b"1.2.3.4");
        assert_eq!(
            harness.ask(
                transport,
                &build_request(WIRE_OP_QUERY, b"", b"/feed", &reserved_meta, 0)
            ),
            Reply::Bytes(build_gateway_error(TRANSPORT_ERR_INVALID_ARG)),
            "{transport:?}"
        );
    }
}

// Catches an asset index that a route or a static file of the app answers in its place, the bytes of another index,
// a query of the index cut at its `?query` that misses it, and an app without an index that answers anything but
// `NotFound`
#[test]
fn a_query_of_the_asset_index_answers_the_index_of_the_app_ahead_of_its_routes() {
    let index = encode_asset_index(&[AssetEntry {
        path: "/photos/a.png",
        len: 3,
        sha256: Sha256::digest(b"png").into(),
        size: [4, 2],
    }])
    .unwrap();
    let dir = TempDir::create("asset-index");
    dir.write("index.nak", &build_image_with_assets(&PUBLISHER_KEY, None, &index));
    dir.write("index.nakidx", &index);
    dir.write("hello.nak", &build_image(&PUBLISHER_KEY, Some("hello")));
    let keys = TempDir::create("asset-index-keys");
    let options = ServeOptions {
        target: dir.path().to_owned(),
        binds: vec![SERVER.ip()],
        port: Some(SERVER.port()),
        keys: KeyFiles::Publisher(keys.write("publisher.key", &PUBLISHER_KEY)),
        limits: ServerLimits::default(),
        upstreams: Vec::new(),
        statics: Vec::new(),
        log_requests: false,
    };
    let router = Router::new().query("/*rest", |_| Ok(crate::router::Reply::text("a route")));
    let mut harness = Harness::from_options(dir, keys, &options, Vec::new(), router);
    let not_found = Reply::Bytes(build_gateway_error(TRANSPORT_ERR_NOT_FOUND));
    for transport in [Transport::Quic, Transport::Tcp] {
        for path in [&b"/.nakidx"[..], b"/.nakidx?v=2"] {
            assert_eq!(
                harness.ask(transport, &build_request(WIRE_OP_QUERY, b"", path, b"", 0)),
                Reply::Bytes(build_unary_ok(&index)),
                "{transport:?}"
            );
        }
        assert_eq!(
            harness.ask(transport, &build_request(WIRE_OP_QUERY, b"hello", b"/.nakidx", b"", 0)),
            not_found,
            "{transport:?}"
        );
    }
}

// Catches a file that a case-insensitive volume opens under another case, whose path then misses the asset index that
// lists the file under its own names
#[test]
fn a_static_file_answers_only_under_the_case_of_its_names() {
    let mut harness = Harness::new();
    std::fs::create_dir_all(harness.dir.path().join("data")).unwrap();
    harness.dir.write("data/note.txt", b"note");
    for transport in [Transport::Quic, Transport::Tcp] {
        assert_eq!(
            harness.ask(transport, &build_request(WIRE_OP_QUERY, b"", b"/data/note.txt", b"", 0)),
            Reply::Bytes(build_unary_ok(b"note")),
            "{transport:?}"
        );
        for path in [&b"/DATA/NOTE.TXT"[..], b"/data/Note.txt", b"/Data/note.txt"] {
            assert_eq!(
                harness.ask(transport, &build_request(WIRE_OP_QUERY, b"", path, b"", 0)),
                Reply::Bytes(build_gateway_error(TRANSPORT_ERR_NOT_FOUND)),
                "{transport:?}"
            );
        }
    }
}

// Catches a one file app whose asset index answers from a `.nakidx` that is absent beside it, and an asset of a one file
// found under another case than the file of a folder under the same path
#[test]
fn a_one_file_answers_its_index_and_its_assets_under_the_case_of_their_names_as_a_folder_does() {
    let index = encode_asset_index(&[AssetEntry {
        path: "/data/note.txt",
        len: 4,
        sha256: Sha256::digest(b"note").into(),
        size: [0; 2],
    }])
    .unwrap();
    let dir = TempDir::create("one-file-case");
    dir.write("index.nak", &build_image(&PUBLISHER_KEY, None));
    std::fs::create_dir_all(dir.path().join("data")).unwrap();
    dir.write("data/note.txt", b"note");
    dir.write(
        "gallery.nak",
        &build_one_file(&PUBLISHER_KEY, "gallery", &[("/data/note.txt", b"note")]),
    );
    let keys = TempDir::create("one-file-case-keys");
    let options = ServeOptions {
        target: dir.path().to_owned(),
        binds: vec![SERVER.ip()],
        port: Some(SERVER.port()),
        keys: KeyFiles::Publisher(keys.write("publisher.key", &PUBLISHER_KEY)),
        limits: ServerLimits::default(),
        upstreams: Vec::new(),
        statics: Vec::new(),
        log_requests: false,
    };
    let mut harness = Harness::from_options(dir, keys, &options, Vec::new(), Router::new());
    let not_found = Reply::Bytes(build_gateway_error(TRANSPORT_ERR_NOT_FOUND));
    for transport in [Transport::Quic, Transport::Tcp] {
        assert_eq!(
            harness.ask(
                transport,
                &build_request(WIRE_OP_QUERY, b"gallery", b"/.nakidx", b"", 0)
            ),
            Reply::Bytes(build_unary_ok(&index)),
            "{transport:?}"
        );
        for slug in [&b""[..], b"gallery"] {
            assert_eq!(
                harness.ask(
                    transport,
                    &build_request(WIRE_OP_QUERY, slug, b"/data/note.txt", b"", 0)
                ),
                Reply::Bytes(build_unary_ok(b"note")),
                "{transport:?} {slug:?}"
            );
            for path in [&b"/DATA/NOTE.TXT"[..], b"/data/Note.txt", b"/Data/note.txt"] {
                assert_eq!(
                    harness.ask(transport, &build_request(WIRE_OP_QUERY, slug, path, b"", 0)),
                    not_found,
                    "{transport:?} {slug:?} {path:?}"
                );
            }
        }
    }
}

#[test]
fn a_violation_of_the_framing_or_the_header_rules_closes_the_connection() {
    let list = build_request(WIRE_OP_LIST_APPS, b"", b"", b"", 0);
    let mut unknown_op = list.clone();
    unknown_op[offset_of!(RequestHeader, wire_op)] = 9;
    let mut early_action = build_request(WIRE_OP_ACTION, b"", b"/pay", b"", 0);
    let flags = offset_of!(RequestHeader, flags);
    early_action[flags..flags + 2].copy_from_slice(&REQ_FLAG_0RTT.to_le_bytes());
    let rows: [(&str, Vec<u8>, &[Transport]); 8] = [
        ("an unknown op", unknown_op, &[Transport::Quic, Transport::Tcp]),
        (
            "a slug with an upper case byte",
            build_request(WIRE_OP_FETCH_SYM, b"Hello", b"", b"", 0),
            &[Transport::Quic, Transport::Tcp],
        ),
        (
            "a route without its leading slash",
            build_open(b"hello", 0),
            &[Transport::Quic, Transport::Tcp],
        ),
        (
            "a route that is not UTF-8",
            build_open(b"/\xFF", 0),
            &[Transport::Quic, Transport::Tcp],
        ),
        (
            "a byte past the end of the request",
            [list.clone(), vec![0]].concat(),
            &[Transport::Quic, Transport::Tcp],
        ),
        (
            "a request cut before its route",
            build_open(b"/hello", 0)[..FLIGHT1_REQUEST_BYTES + 4].to_vec(),
            &[Transport::Quic, Transport::Tcp],
        ),
        (
            "the early data flag over TCP",
            build_open(b"/", REQ_FLAG_0RTT),
            &[Transport::Tcp],
        ),
        (
            "an action on 1-RTT that claims early data",
            early_action,
            &[Transport::Quic],
        ),
    ];
    for (name, request, transports) in rows {
        for &transport in transports {
            let mut harness = Harness::new();
            assert_eq!(harness.ask(transport, &request), Reply::Closed, "{transport:?} {name}");
        }
    }
}

#[test]
fn a_tcp_client_without_alpn_is_refused_after_the_handshake() {
    let mut harness = Harness::new();
    let mut config = (*build_client_tls_config(None, Arc::new(SystemClock), Arc::default()).unwrap()).clone();
    config.alpn_protocols.clear();
    let name = ServerName::try_from(SERVER_NAME).unwrap();
    let mut tls = ClientConnection::new(Arc::new(config), name).unwrap();
    let id = harness.core.accept_link(Some(CLIENT), harness.now).unwrap().id;
    let mut is_closed = false;
    while !is_closed {
        let mut to_server = Vec::new();
        while tls.wants_write() {
            tls.write_tls(&mut to_server).unwrap();
        }
        harness.core.handle_link_bytes(id, &to_server, harness.now);
        let mut to_client = Vec::new();
        let state = harness.core.poll_link_bytes(id, &mut to_client, harness.now);
        tls.read_tls(&mut &to_client[..]).unwrap();
        tls.process_new_packets().unwrap();
        is_closed = state == LinkState::Closed;
        assert!(
            !to_server.is_empty() || !to_client.is_empty() || is_closed,
            "the handshake stalls"
        );
    }
    assert!(!tls.is_handshaking());
    assert_eq!(tls.alpn_protocol(), None);
    assert_eq!(tls.reader().read(&mut [0; 8]).unwrap(), 0);
}

#[test]
fn the_most_streams_of_a_connection_with_the_largest_heads_get_their_answers() {
    let mut harness = Harness::new();
    let mut client = harness.connect_tcp();
    let path = [b"/".as_slice(), &[b'p'; MAX_ROUTE_BYTES - 1]].concat();
    let meta = build_meta(b"k", &vec![b'v'; MAX_SQE_META_BYTES - 5]);
    let request = build_request(WIRE_OP_QUERY, b"", &path, &meta, 0);
    let count = MUX_MAX_STREAMS;
    let streams: Vec<u32> = (0..count)
        .map(|_| {
            client
                .link
                .mux_mut()
                .open_stream(request.clone(), MUX_FILE_INITIAL_CREDIT, false)
                .unwrap()
        })
        .collect();
    let mut answered = Vec::new();
    while answered.len() < streams.len() {
        let events = harness.pump_tcp(&mut client);
        assert!(
            !events.is_empty(),
            "{} of {count} requests got their answers",
            answered.len()
        );
        for event in events {
            if let MuxEvent::Fin { stream_id } = event {
                answered.push(stream_id);
            }
        }
    }
    answered.sort();
    assert_eq!(answered, streams);
}

#[test]
fn early_data_takes_a_read_and_an_early_action_closes_the_connection() {
    let mut harness = Harness::new();
    let config = build_client_quic_config(None, Arc::new(SystemClock), Arc::default()).unwrap();
    let mut first = harness.connect_quic(config.clone());
    let list = build_request(WIRE_OP_LIST_APPS, b"", b"", b"", 0);
    assert!(matches!(harness.ask_quic(&mut first, &list), Reply::Bytes(_)));

    let mut resumed = harness.start_quic(config.clone());
    assert!(resumed.connection.has_0rtt());
    let stream = resumed.write(&mark_early(list), true);
    harness.pump_quic(&mut resumed);
    assert!(resumed.connection.accepted_0rtt());
    assert!(matches!(resumed.read(stream), Reply::Bytes(_)));

    let mut replayed = harness.start_quic(config);
    assert!(replayed.connection.has_0rtt());
    let action = mark_early(build_request(WIRE_OP_ACTION, b"", b"/pay", b"", 0));
    let stream = replayed.write(&action, true);
    harness.pump_quic(&mut replayed);
    assert_eq!(replayed.read(stream), Reply::Closed);
    assert_eq!(
        harness.core.shared().take_pending_summary(harness.now),
        ["rejected 1 connection (protocol_error=1)"],
        "a ticket does not prove the address of its connection"
    );
}

#[test]
fn app_open_counts_one_request_and_image_bytes_on_both_transports() {
    for transport in [Transport::Quic, Transport::Tcp] {
        let mut harness = Harness::new();
        assert!(matches!(
            harness.ask(transport, &build_open(b"/hello", 0)),
            Reply::Bytes(_)
        ));
        let image = &harness.catalog.find_app(b"hello").unwrap().image;
        let totals = harness.core.shared().read_served_totals();
        assert_eq!(totals, (1, image.len() as u64), "{transport:?}");
    }
}

#[test]
fn an_idle_tcp_peer_with_unread_response_bytes_goes_at_its_idle_expiry() {
    let mut harness = Harness::new();
    let mut client = harness.connect_tcp();
    client
        .link
        .mux_mut()
        .open_stream(build_open(b"/large", 0), MUX_FILE_INITIAL_CREDIT, true)
        .unwrap();
    harness.push_tcp(&mut client);
    assert_eq!(harness.core.mux_peer(client.id).exchanges.len(), 1);
    harness.core.handle_timeout(harness.now + IDLE_TIMEOUT);
    assert!(harness.core.links.is_empty());
    assert_eq!(harness.core.poll_timeout(), None);
    assert_eq!(
        harness
            .core
            .poll_link_bytes(client.id, &mut Vec::new(), harness.now + IDLE_TIMEOUT),
        LinkState::Closed
    );
}

#[test]
fn a_tcp_peer_closed_on_a_violation_waits_on_its_last_records_without_a_timer() {
    let mut harness = Harness::new();
    let mut client = harness.connect_tcp();
    let mut unknown_op = build_request(WIRE_OP_LIST_APPS, b"", b"", b"", 0);
    unknown_op[offset_of!(RequestHeader, wire_op)] = 9;
    client
        .link
        .mux_mut()
        .open_stream(unknown_op, MUX_FILE_INITIAL_CREDIT, true)
        .unwrap();
    harness.push_tcp(&mut client);
    assert!(harness.core.mux_peer(client.id).link.is_closing());
    assert_eq!(harness.core.poll_timeout(), None);
}

#[test]
fn a_tcp_client_that_breaks_the_mux_or_the_tls_records_reads_its_alert_in_the_flush_that_closes_the_link() {
    let broken_record = [&[23u8, 3, 3, 0, 32][..], &[0u8; 32]].concat();
    let rows: [(&str, bool, &str); 2] = [
        ("a mux frame of an unknown kind", false, "close_notify"),
        ("a TLS record that does not decrypt", true, "a fatal alert"),
    ];
    for (name, breaks_record, expected) in rows {
        let mut harness = Harness::new();
        let config = build_client_tls_config(None, Arc::new(SystemClock), Arc::default()).unwrap();
        let mut tls = ClientConnection::new(config, ServerName::try_from(SERVER_NAME).unwrap()).unwrap();
        let id = harness.core.accept_link(Some(CLIENT), harness.now).unwrap().id;
        while tls.is_handshaking() {
            let (to_client, state) = exchange_tls(&mut harness, id, &mut tls, &[]);
            assert_eq!(state, MUX_OPEN, "{name}");
            tls.read_tls(&mut &to_client[..]).unwrap();
            tls.process_new_packets().unwrap();
        }
        let broken = if breaks_record {
            broken_record.clone()
        } else {
            tls.writer().write_all(&[0xFF; 8]).unwrap();
            Vec::new()
        };
        let (to_client, state) = exchange_tls(&mut harness, id, &mut tls, &broken);
        assert_eq!(state, LinkState::Closed, "{name}");
        tls.read_tls(&mut &to_client[..]).unwrap();
        let alert = match tls.process_new_packets() {
            Ok(state) => state.peer_has_closed().then_some("close_notify"),
            Err(rustls::Error::AlertReceived(_)) => Some("a fatal alert"),
            Err(_) => None,
        };
        assert_eq!(alert, Some(expected), "{name}");
    }
}

#[test]
fn a_stop_before_the_request_is_complete_leaves_the_exchange_without_a_response() {
    let list = build_request(WIRE_OP_LIST_APPS, b"", b"", b"", 0);
    let query = [build_request(WIRE_OP_QUERY, b"", b"/feed", b"", 3), b"abc".to_vec()].concat();
    for (name, request) in [("a request without a body", list), ("a query", query)] {
        let mut harness = Harness::new();
        let mut client = harness.connect_tcp();
        let mux = client.link.mux_mut();
        let stream = mux
            .open_stream(request[..1].to_vec(), MUX_FILE_INITIAL_CREDIT, false)
            .unwrap();
        mux.stop_recv(stream, ERR_CANCELLED);
        harness.pump_tcp(&mut client);
        client
            .link
            .mux_mut()
            .send_data(stream, Bytes::copy_from_slice(&request[1..]), false);
        harness.push_tcp(&mut client);
        let exchanges = &harness.core.mux_peer(client.id).exchanges;
        assert!(
            exchanges
                .get(&stream)
                .is_none_or(|exchange| exchange.response.is_none()),
            "{name}"
        );
        client.link.mux_mut().send_data(stream, Bytes::new(), true);
        harness.push_tcp(&mut client);
        assert!(harness.core.mux_peer(client.id).exchanges.is_empty(), "{name}");
    }
}

#[test]
fn a_tcp_client_that_does_not_read_holds_the_server_to_two_chunks_of_its_response() {
    let mut harness = Harness::new();
    let mut client = harness.connect_tcp();
    let stream = client
        .link
        .mux_mut()
        .open_stream(build_open(b"/large", 0), MUX_FILE_INITIAL_CREDIT, true)
        .unwrap();
    harness.pump_tcp(&mut client);
    let queued = harness.core.mux_peer(client.id).link.mux().queued_send_len(stream);
    assert!(
        queued > 0 && queued <= 2 * RESPONSE_CHUNK_BYTES,
        "{queued} bytes queued"
    );
}

#[test]
fn the_server_stops_an_unread_body_and_resets_a_response_its_client_stopped() {
    let query = build_request(WIRE_OP_QUERY, b"", b"/feed", b"", 1000);
    let body_start = [query.clone(), b"abc".to_vec()].concat();
    let open_large = build_open(b"/large", 0);

    let mut harness = Harness::new();
    let mut client =
        harness.connect_quic(build_client_quic_config(None, Arc::new(SystemClock), Arc::default()).unwrap());
    client.write(&body_start, false);
    harness.pump_quic(&mut client);
    let mut stopped = None;
    while let Some(event) = client.connection.poll() {
        if let Event::Stream(StreamEvent::Stopped { error_code, .. }) = event {
            stopped = Some(error_code);
        }
    }
    assert_eq!(stopped, Some(VarInt::from_u32(ERR_BODY_IGNORED)), "QUIC");

    let stream = client.write(&open_large, true);
    harness.pump_quic(&mut client);
    let mut recv = client.connection.recv_stream(stream);
    let mut chunks = recv.read(true).unwrap();
    assert!(chunks.next(RESPONSE_CHUNK_BYTES).unwrap().is_some());
    let _ = chunks.finalize();
    let frames = client.connection.stats().frame_rx;
    client
        .connection
        .recv_stream(stream)
        .stop(VarInt::from_u32(ERR_CANCELLED))
        .unwrap();
    harness.pump_quic(&mut client);
    let after = client.connection.stats().frame_rx;
    assert_eq!(after.reset_stream, frames.reset_stream + 1, "QUIC");
    assert_eq!(after.stream, frames.stream, "QUIC");

    let mut harness = Harness::new();
    let mut client = harness.connect_tcp();
    let mux = client.link.mux_mut();
    let unread = mux.open_stream(query, MUX_FILE_INITIAL_CREDIT, false).unwrap();
    mux.send_data(unread, Bytes::from_static(b"abc"), false);
    let events = harness.pump_tcp(&mut client);
    assert!(
        events.contains(&MuxEvent::Stopped {
            stream_id: unread,
            code: ERR_BODY_IGNORED
        }),
        "TCP {events:?}"
    );
    client.link.mux_mut().reset_send(unread, ERR_BODY_IGNORED);
    harness.pump_tcp(&mut client);

    for _ in 0..=nak_abi::wire::MUX_MAX_STREAMS {
        let stream = client
            .link
            .mux_mut()
            .open_stream(open_large.clone(), MUX_FILE_INITIAL_CREDIT, true)
            .unwrap();
        let first = harness.pump_tcp(&mut client);
        assert!(
            first
                .iter()
                .any(|event| matches!(event, MuxEvent::Data { stream_id, .. } if *stream_id == stream)),
            "TCP"
        );
        client.link.mux_mut().stop_recv(stream, ERR_CANCELLED);
        let after = harness.pump_tcp(&mut client);
        assert!(
            !after
                .iter()
                .any(|event| matches!(event, MuxEvent::Data { stream_id, .. } if *stream_id == stream)),
            "TCP {after:?}"
        );
        let peer = &harness.core.mux_peer(client.id);
        assert!(!peer.exchanges.contains_key(&stream), "TCP");
        assert_eq!(peer.link.mux().queued_send_len(stream), 0, "TCP");
    }
    assert_eq!(client.link.mux().active_streams(), 0, "TCP client");
    assert_eq!(
        harness.core.mux_peer(client.id).link.mux().active_streams(),
        0,
        "TCP server"
    );
}

#[test]
fn concurrent_large_quic_responses_drain_past_the_connection_send_window() {
    let mut harness = Harness::new();
    let config = build_client_quic_config(None, Arc::new(SystemClock), Arc::default()).unwrap();
    let mut client = harness.connect_quic(config);
    let request = build_open(b"/large", 0);
    let count = harness.core.shared().max_send_window() as usize / LARGE_IMAGE_CODE_BYTES + 2;
    let streams: Vec<StreamId> = (0..count).map(|_| client.write(&request, true)).collect();
    harness.pump_quic(&mut client);

    let expected_len = FLIGHT1_RESPONSE_BYTES + "large".len() + harness.catalog.find_app(b"large").unwrap().image.len();
    let mut replies = vec![Vec::new(); streams.len()];
    let mut done = vec![false; streams.len()];
    for _ in 0..1024 {
        for (index, &stream) in streams.iter().enumerate() {
            if !done[index] {
                done[index] = client.drain_available(stream, &mut replies[index]);
            }
        }
        if done.iter().all(|&is_done| is_done) {
            break;
        }
        harness.pump_quic(&mut client);
    }
    assert!(done.iter().all(|&is_done| is_done), "{done:?}");
    for reply in &replies {
        assert_eq!(reply.len(), expected_len);
    }
}

#[test]
fn a_request_ended_before_its_declared_body_length_closes_the_connection() {
    let truncated = [build_request(WIRE_OP_ACTION, b"", b"/feed", b"", 10), b"abc".to_vec()].concat();
    for transport in [Transport::Quic, Transport::Tcp] {
        let router = Router::new().action("/feed", |_| Ok(crate::router::Reply::text("fed")));
        let mut harness = Harness::with_router(ServerLimits::default(), router);
        assert_eq!(harness.ask(transport, &truncated), Reply::Closed, "{transport:?}");
    }
}

#[test]
fn ready_quic_rotates_active_transmitters_one_batch_each_and_omits_idle_connections() {
    let mut harness = Harness::new();
    let addr = |port| SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
    let config = || build_client_quic_config(None, Arc::new(SystemClock), Arc::default()).unwrap();
    let idle = harness.connect_quic_at(config(), addr(50_001));
    let mut first = harness.connect_quic_at(config(), addr(50_002));
    let mut second = harness.connect_quic_at(config(), addr(50_003));
    assert!(harness.core.ready_quic.is_empty());

    let first_stream = first.write(&build_open(b"/large", 0), true);
    let second_stream = second.write(&build_open(b"/large", 0), true);
    for client in [&mut first, &mut second] {
        let mut out = Vec::new();
        while let Some(transmit) = client.connection.poll_transmit(harness.now, 1, &mut out) {
            harness.core.handle_datagram(
                harness.now,
                client.addr,
                Some(SERVER.ip()),
                None,
                BytesMut::from(&out[..transmit.size]),
            );
            out.clear();
        }
    }
    assert_eq!(harness.core.ready_quic.len(), 2);
    assert!(!harness.core.quic[&idle.handle].queued_tx);

    let mut destinations = Vec::new();
    let mut buffer = Vec::new();
    for _ in 0..4 {
        let transmit = harness
            .core
            .poll_transmit(harness.now, 1, &mut buffer)
            .expect("active QUIC response produces a datagram");
        destinations.push(transmit.destination);
        let target = if transmit.destination == first.addr {
            &mut first
        } else {
            &mut second
        };
        let event = target.endpoint.handle(
            harness.now,
            SERVER,
            None,
            None,
            BytesMut::from(&buffer[..transmit.size]),
            &mut Vec::new(),
        );
        if let Some(DatagramEvent::ConnectionEvent(_, event)) = event {
            target.connection.handle_event(event);
        }
    }
    assert_eq!(destinations, vec![first.addr, second.addr, first.addr, second.addr]);

    let mut first_reply = Vec::new();
    let mut second_reply = Vec::new();
    let mut first_done = false;
    let mut second_done = false;
    for _ in 0..64 {
        if !first_done {
            first_done = first.drain_available(first_stream, &mut first_reply);
        }
        if !second_done {
            second_done = second.drain_available(second_stream, &mut second_reply);
        }
        harness.pump_quic_clients(&mut [&mut first, &mut second]);
        if first_done && second_done {
            break;
        }
    }
    assert!(first_done && second_done);
    assert!(harness.core.ready_quic.is_empty());
    assert!(first_reply.len() > LARGE_IMAGE_CODE_BYTES);
    assert!(second_reply.len() > LARGE_IMAGE_CODE_BYTES);
}

#[test]
fn one_receive_batch_drives_each_connection_once_and_both_get_their_replies() {
    let router = Router::new().action("/upload", |_| Ok(crate::router::Reply::text("stored")));
    let mut harness = Harness::with_router(ServerLimits::default(), router);
    let addr = |port| SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
    let config = || build_client_quic_config(None, Arc::new(SystemClock), Arc::default()).unwrap();
    let mut first = harness.connect_quic_at(config(), addr(50_001));
    let mut second = harness.connect_quic_at(config(), addr(50_002));
    let body = vec![7u8; 6_000];
    let request = [
        build_request(WIRE_OP_ACTION, b"", b"/upload", b"", body.len() as u32),
        body,
    ]
    .concat();
    let first_stream = first.write(&request, true);
    let second_stream = second.write(&request, true);
    let mut batches = [Vec::new(), Vec::new()];
    for (client, batch) in [&mut first, &mut second].into_iter().zip(&mut batches) {
        let mut out = Vec::new();
        while let Some(transmit) = client.connection.poll_transmit(harness.now, 1, &mut out) {
            batch.push((client.addr, BytesMut::from(&out[..transmit.size])));
            out.clear();
        }
    }
    let [first_batch, second_batch] = batches;
    assert!(first_batch.len() > 1 && second_batch.len() > 1);
    let drives = harness.core.quic_drives;
    for (addr, datagram) in first_batch.into_iter().zip(second_batch).flat_map(|(a, b)| [a, b]) {
        harness
            .core
            .receive_datagram(harness.now, addr, Some(SERVER.ip()), None, datagram);
    }
    assert_eq!(harness.core.quic_drives, drives);
    harness.core.drive_received(harness.now);
    assert_eq!(harness.core.quic_drives, drives + 2);

    harness.pump_quic_clients(&mut [&mut first, &mut second]);
    let stored = Reply::Bytes(build_reply(OUTCOME_OK, CONTENT_UTF8, 0, b"stored"));
    assert_eq!(first.read(first_stream), stored);
    assert_eq!(second.read(second_stream), stored);
}

#[test]
fn ordered_timers_report_the_earliest_deadline_and_wake_only_expired_connections() {
    let mut harness = Harness::new();
    let t0 = harness.now;

    harness.now = t0 + std::time::Duration::from_secs(2);
    let early_tcp = harness.connect_tcp();
    while harness.core.poll_ready_link().is_some() {}

    harness.now = t0 + std::time::Duration::from_secs(5);
    let config = build_client_quic_config(None, Arc::new(SystemClock), Arc::default()).unwrap();
    let mut quic = harness.connect_quic(config);
    // Advance past `quinn-proto` post-handshake `max_ack_delay` and 3-PTO key-discard timers so only `IDLE_TIMEOUT` remains
    harness.now = t0 + std::time::Duration::from_secs(8);
    harness.core.handle_timeout(harness.now);
    harness.pump_quic(&mut quic);
    let quic_idle_at = harness.core.quic[&quic.handle].armed_deadline.unwrap();
    assert!(quic_idle_at > t0 + std::time::Duration::from_secs(2) + IDLE_TIMEOUT);

    harness.now = t0 + std::time::Duration::from_secs(20);
    let mut late_tcp = harness.connect_tcp();
    while harness.core.poll_ready_link().is_some() {}
    assert_eq!(
        harness.core.poll_timeout(),
        Some(t0 + std::time::Duration::from_secs(2) + IDLE_TIMEOUT)
    );

    harness.now = t0 + std::time::Duration::from_secs(35);
    let stream = late_tcp
        .link
        .mux_mut()
        .open_stream(
            build_request(WIRE_OP_LIST_APPS, b"", b"", b"", 0),
            MUX_FILE_INITIAL_CREDIT,
            true,
        )
        .unwrap();
    let Reply::Bytes(_) = harness.read_tcp_reply(&mut late_tcp, stream) else {
        panic!("late TCP client stays open");
    };
    while harness.core.poll_ready_link().is_some() {}

    harness
        .core
        .handle_timeout(t0 + std::time::Duration::from_secs(2) + IDLE_TIMEOUT);
    assert!(!harness.core.links.contains_key(&early_tcp.id));
    assert!(!harness.core.quic.is_empty());
    assert!(harness.core.links.contains_key(&late_tcp.id));
    assert_eq!(harness.core.poll_ready_link(), Some(early_tcp.id));
    assert_eq!(harness.core.poll_ready_link(), None);
    assert_eq!(harness.core.poll_timeout(), Some(quic_idle_at));

    harness
        .core
        .handle_timeout(quic_idle_at + std::time::Duration::from_secs(5));
    assert!(harness.core.quic.is_empty());
    assert_eq!(
        harness.core.poll_timeout(),
        Some(t0 + std::time::Duration::from_secs(35) + IDLE_TIMEOUT)
    );

    harness.core.handle_link_eof(late_tcp.id, harness.now);
    assert_eq!(harness.core.poll_timeout(), None);
}

#[test]
fn handle_timeout_floors_untransmitted_pto_deadlines_and_skips_reused_quic_handles() {
    let mut harness = Harness::new();
    let addr = |port| SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
    let config = || build_client_quic_config(None, Arc::new(SystemClock), Arc::default()).unwrap();
    let mut first = harness.connect_quic_at(config(), addr(50_010));
    let _stream = first.write(&build_open(b"/large", 0), true);
    let mut out = Vec::new();
    while let Some(transmit) = first.connection.poll_transmit(harness.now, 1, &mut out) {
        harness.core.handle_datagram(
            harness.now,
            first.addr,
            Some(SERVER.ip()),
            None,
            BytesMut::from(&out[..transmit.size]),
        );
        out.clear();
    }
    // Emit one response datagram without client ACKs, then jump forward 30s without `poll_transmit`
    let _ = harness.core.poll_transmit(harness.now, 1, &mut out);
    out.clear();
    let jumped = harness.now + std::time::Duration::from_secs(30);
    harness.core.handle_timeout(jumped);
    assert_eq!(
        harness.core.poll_timeout(),
        Some(jumped + std::time::Duration::from_millis(1))
    );

    // Close and drain `first` (handle 0, gen 0), reuse handle 0 on `second` (gen 1), and verify a stale gen 0 timer is ignored
    harness.now = jumped;
    first.connection.close(harness.now, VarInt::from_u32(0), Bytes::new());
    harness.pump_quic(&mut first);
    harness.now += IDLE_TIMEOUT + std::time::Duration::from_secs(20);
    harness.core.handle_timeout(harness.now);
    harness.now += std::time::Duration::from_secs(10);
    harness.core.handle_timeout(harness.now);
    assert!(harness.core.quic.is_empty());

    let mut second = harness.connect_quic_at(config(), addr(50_011));
    assert!(harness.core.quic.contains_key(&ConnectionHandle(0)));
    assert_eq!(harness.core.quic[&ConnectionHandle(0)].generation, 1);
    harness
        .core
        .timers
        .insert((harness.now, PeerId::Quic(ConnectionHandle(0), 0)));
    harness.core.handle_timeout(harness.now);
    assert!(!harness.core.quic[&ConnectionHandle(0)].connection.is_closed());
    assert!(matches!(
        harness.ask_quic(&mut second, &build_open(b"/", 0)),
        Reply::Bytes(_)
    ));
}

#[test]
fn large_tcp_writes_yield_at_write_budget_and_requeue_until_drained() {
    let mut harness = Harness::new();
    let mut client = harness.connect_tcp();
    let stream = client
        .link
        .mux_mut()
        .open_stream(build_open(b"/large", 0), MUX_MAX_RESP_STREAM_CREDIT, true)
        .unwrap();
    harness.push_tcp(&mut client);
    assert!(harness.core.has_ready_links());

    let id = harness.core.poll_ready_link().unwrap();
    let mut first_slice = Vec::new();
    assert_eq!(
        harness.core.poll_link_bytes(id, &mut first_slice, harness.now),
        MUX_OPEN
    );
    assert!(first_slice.len() >= LINK_WRITE_BUDGET);
    assert!(first_slice.len() < LINK_WRITE_BUDGET + 32 * 1024);
    assert!(harness.core.has_ready_links());

    let mut all_wire = first_slice;
    while let Some(next_id) = harness.core.poll_ready_link() {
        assert_eq!(
            harness.core.poll_link_bytes(next_id, &mut all_wire, harness.now),
            MUX_OPEN
        );
    }
    let mut events = Vec::new();
    client.link.feed_tls(&all_wire, harness.now, &mut events).unwrap();
    let mut received = Vec::new();
    let mut saw_fin = false;
    for event in events {
        match event {
            MuxEvent::Headers { stream_id, payload } | MuxEvent::Data { stream_id, payload } if stream_id == stream => {
                received.extend_from_slice(&payload);
            }
            MuxEvent::Fin { stream_id } if stream_id == stream => saw_fin = true,
            _ => {}
        }
    }
    assert!(saw_fin);
    assert!(received.len() > LARGE_IMAGE_CODE_BYTES);
}

#[test]
fn stale_disk_completion_after_quic_handle_reuse_does_not_corrupt_new_connection() {
    let addr = |port| SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
    let config = || build_client_quic_config(None, Arc::new(SystemClock), Arc::default()).unwrap();

    let mut harness = Harness::new();
    harness.dir.write("old.txt", b"stale-from-first");
    harness.dir.write("new.txt", b"fresh-for-second");

    let mut first = harness.connect_quic_at(config(), addr(50_110));
    harness.hold_jobs = true;
    let _old_stream = first.write(&build_request(WIRE_OP_QUERY, b"", b"/old.txt", b"", 0), true);
    harness.pump_quic(&mut first);
    assert_eq!(harness.core.shared().open_files(), 1);

    // Close and drain `first` while its disk open sits held in `pending`, freeing `ConnectionHandle(0)`
    first.connection.close(harness.now, VarInt::from_u32(0), Bytes::new());
    harness.pump_quic(&mut first);
    harness.now += IDLE_TIMEOUT + std::time::Duration::from_secs(30);
    harness.core.handle_timeout(harness.now);
    harness.now += std::time::Duration::from_secs(10);
    harness.core.handle_timeout(harness.now);
    assert!(harness.core.quic.is_empty());

    // `second` reuses `ConnectionHandle(0)` on stream 0 before the held `Completion::Disk` of `first` arrives
    let mut second = harness.connect_quic_at(config(), addr(50_111));
    assert!(harness.core.quic.contains_key(&ConnectionHandle(0)));
    let new_stream = second.write(&build_request(WIRE_OP_QUERY, b"", b"/new.txt", b"", 0), true);
    harness.pump_quic(&mut second);

    harness.hold_jobs = false;
    harness.drain_jobs();
    harness.pump_quic(&mut second);
    assert_eq!(
        second.read(new_stream),
        Reply::Bytes(build_unary_ok(b"fresh-for-second"))
    );
    assert_eq!(harness.core.shared().open_files(), 0);
}

#[test]
fn static_files_serve_multi_chunk_empty_early_data_and_single_file_assets_while_isolating_roots() {
    let banner: Vec<u8> = (0..(200 * 1024)).map(|i| (i * 7 + 3) as u8).collect();
    let clip: Vec<u8> = (0..(150 * 1024)).map(|i| (i * 11 + 5) as u8).collect();

    for transport in [Transport::Quic, Transport::Tcp] {
        let mut harness = Harness::new();
        std::fs::create_dir_all(harness.dir.path().join("media")).unwrap();
        std::fs::write(harness.dir.path().join("media/banner.bin"), &banner).unwrap();
        std::fs::write(harness.dir.path().join("empty.bin"), b"").unwrap();
        std::fs::create_dir_all(harness.dir.path().join("hello/data")).unwrap();
        std::fs::write(harness.dir.path().join("hello/data/clip.bin"), &clip).unwrap();

        // Multi-chunk root asset and query string containing colon and slash
        assert_eq!(
            harness.ask(
                transport,
                &build_request(WIRE_OP_QUERY, b"", b"/media/banner.bin?u=nak://host:443/a/b", b"", 0),
            ),
            Reply::Bytes(build_unary_ok(&banner)),
            "{transport:?} root multi-chunk"
        );
        assert_eq!(
            harness.ask(
                transport,
                &build_request(WIRE_OP_STREAM, b"", b"/media/banner.bin", b"", 0)
            ),
            Reply::Bytes(build_unary_ok(&banner)),
            "{transport:?} root multi-chunk stream"
        );

        // App-scoped asset under <dir>/hello/ isolated from root-only <dir>/media/
        assert_eq!(
            harness.ask(
                transport,
                &build_request(WIRE_OP_QUERY, b"hello", b"/data/clip.bin", b"", 0),
            ),
            Reply::Bytes(build_unary_ok(&clip)),
            "{transport:?} slug multi-chunk"
        );
        assert_eq!(
            harness.ask(
                transport,
                &build_request(WIRE_OP_QUERY, b"hello", b"/media/banner.bin", b"", 0),
            ),
            Reply::Bytes(build_gateway_error(TRANSPORT_ERR_NOT_FOUND)),
            "{transport:?} slug cannot read parent root asset"
        );

        // Empty 0 B file and percent-encoded segments stay literal without decoding `%65` into `empty.bin`
        assert_eq!(
            harness.ask(transport, &build_request(WIRE_OP_QUERY, b"", b"/empty.bin", b"", 0),),
            Reply::Bytes(build_unary_ok(b"")),
            "{transport:?} empty file"
        );
        assert_eq!(
            harness.ask(transport, &build_request(WIRE_OP_QUERY, b"", b"/%65mpty.bin", b"", 0),),
            Reply::Bytes(build_gateway_error(TRANSPORT_ERR_NOT_FOUND)),
            "{transport:?} percent-encoded byte stays literal"
        );
        assert_eq!(harness.core.shared().open_files(), 0);
    }

    // 0-RTT early-data QUERY and unread request body stopped with ERR_BODY_IGNORED
    let mut harness = Harness::new();
    harness.dir.write("asset.txt", b"early-static-payload");
    let config = build_client_quic_config(None, Arc::new(SystemClock), Arc::default()).unwrap();
    let mut warm = harness.connect_quic(config.clone());
    let query_with_body = build_request(WIRE_OP_QUERY, b"", b"/asset.txt", b"", 500);
    let body_stream = warm.write(&[query_with_body, b"ignored".to_vec()].concat(), false);
    harness.pump_quic(&mut warm);
    let mut saw_stop = false;
    while let Some(event) = warm.connection.poll() {
        if let Event::Stream(StreamEvent::Stopped { error_code, .. }) = event {
            saw_stop = error_code == VarInt::from_u32(ERR_BODY_IGNORED);
        }
    }
    assert!(saw_stop);
    assert_eq!(
        warm.read(body_stream),
        Reply::Bytes(build_unary_ok(b"early-static-payload"))
    );

    let mut resumed = harness.start_quic(config);
    assert!(resumed.connection.has_0rtt());
    let early_stream = resumed.write(
        &mark_early(build_request(WIRE_OP_QUERY, b"", b"/asset.txt", b"", 0)),
        true,
    );
    harness.pump_quic(&mut resumed);
    assert!(resumed.connection.accepted_0rtt());
    assert_eq!(
        resumed.read(early_stream),
        Reply::Bytes(build_unary_ok(b"early-static-payload"))
    );

    // Folder without index.nak keeps <dir>/ unmounted while serving <dir>/hello/
    let bare_dir = TempDir::create("bare-static");
    bare_dir.write("hello.nak", &build_image(&PUBLISHER_KEY, None));
    bare_dir.write("unmounted.txt", b"should stay hidden");
    std::fs::create_dir_all(bare_dir.path().join("hello")).unwrap();
    std::fs::write(bare_dir.path().join("hello/ok.txt"), b"mounted").unwrap();
    let bare_keys = TempDir::create("bare-keys");
    let bare_opts = ServeOptions {
        target: bare_dir.path().to_owned(),
        binds: vec![SERVER.ip()],
        port: Some(SERVER.port()),
        keys: KeyFiles::Publisher(bare_keys.write("publisher.key", &PUBLISHER_KEY)),
        limits: ServerLimits::default(),
        upstreams: Vec::new(),
        statics: Vec::new(),
        log_requests: false,
    };
    let mut bare = Harness::from_options(bare_dir, bare_keys, &bare_opts, vec![], Router::new());
    assert_eq!(
        bare.ask(
            Transport::Quic,
            &build_request(WIRE_OP_QUERY, b"", b"/unmounted.txt", b"", 0),
        ),
        Reply::Bytes(build_gateway_error(TRANSPORT_ERR_NOT_FOUND))
    );
    assert_eq!(
        bare.ask(
            Transport::Quic,
            &build_request(WIRE_OP_QUERY, b"hello", b"/ok.txt", b"", 0),
        ),
        Reply::Bytes(build_unary_ok(b"mounted"))
    );

    // Single-file mode nakd ./site.nak keeps sibling parent files private before and after ./site/ creation
    let single_parent = TempDir::create("single-file-parent");
    let site_nak = single_parent.write("site.nak", &build_image(&PUBLISHER_KEY, None));
    single_parent.write("sibling_secret.txt", b"parent folder stays private");
    let single_keys = TempDir::create("single-keys");
    let key_file = single_keys.write("pub.key", &PUBLISHER_KEY);
    let single_opts = ServeOptions {
        target: site_nak,
        binds: vec![SERVER.ip()],
        port: Some(SERVER.port()),
        keys: KeyFiles::Publisher(key_file),
        limits: ServerLimits::default(),
        upstreams: Vec::new(),
        statics: Vec::new(),
        log_requests: false,
    };
    let mut single = Harness::from_options(single_parent, single_keys, &single_opts, vec![], Router::new());
    assert_eq!(
        single.ask(
            Transport::Tcp,
            &build_request(WIRE_OP_QUERY, b"", b"/sibling_secret.txt", b"", 0),
        ),
        Reply::Bytes(build_gateway_error(TRANSPORT_ERR_NOT_FOUND))
    );
    std::fs::create_dir_all(single.dir.path().join("site")).unwrap();
    std::fs::write(single.dir.path().join("site/photo.bin"), b"from-stem-dir").unwrap();
    assert_eq!(
        single.ask(
            Transport::Tcp,
            &build_request(WIRE_OP_QUERY, b"", b"/sibling_secret.txt", b"", 0),
        ),
        Reply::Bytes(build_gateway_error(TRANSPORT_ERR_NOT_FOUND))
    );
    assert_eq!(
        single.ask(
            Transport::Tcp,
            &build_request(WIRE_OP_QUERY, b"", b"/photo.bin", b"", 0),
        ),
        Reply::Bytes(build_unary_ok(b"from-stem-dir"))
    );
}

#[test]
fn a_server_on_ports_that_may_fragment_keeps_its_packets_at_the_initial_mtu() {
    let list = build_request(WIRE_OP_LIST_APPS, b"", b"", b"", 0);
    for allow_mtud in [true, false] {
        let mut harness = Harness::new();
        harness.core = ServerCore::new(harness.catalog.clone(), &harness.configs, 0, allow_mtud);
        let config = build_client_quic_config(None, Arc::new(SystemClock), Arc::default()).unwrap();
        let mut client = harness.connect_quic(config);
        assert!(matches!(harness.ask_quic(&mut client, &list), Reply::Bytes(_)));
        let peer = harness.core.quic.values().next().expect("one connection");
        let mtu = peer.connection.current_mtu();
        assert_eq!(mtu > INITIAL_MTU, allow_mtud, "allow_mtud {allow_mtud}, mtu {mtu}");
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Transport {
    Quic,
    Tcp,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Reply {
    Bytes(Vec<u8>),
    Closed,
}

#[rustfmt::skip]
struct Harness {
    dir          : TempDir,
    _keys        : TempDir,
    configs      : ServerConfigs,
    static_files : Arc<StaticFiles>,
    core         : ServerCore,
    catalog      : Arc<Catalog>,
    index        : Vec<u8>,
    now          : Instant,
    hold_jobs    : bool,
    bridge       : Option<Box<parity::GatewayBridge>>,
    ready        : CompletionSender,
    ready_rx     : Receiver<Completion>,
    _poll        : Poll,
}

impl Harness {
    fn new() -> Self {
        Self::with_limits(ServerLimits::default())
    }

    fn with_limits(limits: ServerLimits) -> Self {
        Self::with_router(limits, Router::new())
    }

    fn with_router(limits: ServerLimits, router: Router) -> Self {
        Self::with_backends(limits, router, &[])
    }

    fn with_upstreams(limits: ServerLimits, upstreams: &[&str]) -> Self {
        Self::with_backends(limits, Router::new(), upstreams)
    }

    fn with_backends(limits: ServerLimits, router: Router, upstreams: &[&str]) -> Self {
        Self::with_workers(limits, router, upstreams, TEST_IO_WORKERS)
    }

    /// A harness whose server sizes its limits for `io_workers` threads, so a row can step a second core of any index.
    fn with_workers(limits: ServerLimits, router: Router, upstreams: &[&str], io_workers: usize) -> Self {
        Self::with_specs(limits, router, upstreams, &[], io_workers)
    }

    fn with_statics(upstreams: &[&str], statics: &[&str]) -> Self {
        Self::with_specs(
            ServerLimits::default(),
            Router::new(),
            upstreams,
            statics,
            TEST_IO_WORKERS,
        )
    }

    fn with_specs(
        limits: ServerLimits,
        router: Router,
        upstreams: &[&str],
        statics: &[&str],
        io_workers: usize,
    ) -> Self {
        let dir = TempDir::create("core");
        let index = build_image_with_symbols(&PUBLISHER_KEY, None, SYMBOL_TABLE);
        dir.write("index.nak", &index);
        dir.write("index.sym", SYMBOL_TABLE.as_bytes());
        dir.write("hello.nak", &build_image(&PUBLISHER_KEY, Some("hello")));
        dir.write("large.nak", &build_large_image(&PUBLISHER_KEY, LARGE_IMAGE_CODE_BYTES));
        let keys = TempDir::create("core-keys");
        let options = ServeOptions {
            target: dir.path().to_owned(),
            binds: vec![SERVER.ip()],
            port: Some(SERVER.port()),
            keys: KeyFiles::Publisher(keys.write("publisher.key", &PUBLISHER_KEY)),
            limits,
            upstreams: upstreams.iter().map(|text| (*text).to_owned()).collect(),
            statics: statics.iter().map(|text| (*text).to_owned()).collect(),
            log_requests: false,
        };
        Self::from_sized_options(dir, keys, &options, index, router, io_workers)
    }

    fn from_options(dir: TempDir, keys: TempDir, options: &ServeOptions, index: Vec<u8>, router: Router) -> Self {
        Self::from_sized_options(dir, keys, options, index, router, TEST_IO_WORKERS)
    }

    fn from_sized_options(
        dir: TempDir,
        keys: TempDir,
        options: &ServeOptions,
        index: Vec<u8>,
        router: Router,
        io_workers: usize,
    ) -> Self {
        let unix_secs = SystemClock.unix_secs().unwrap();
        let site = Site::prepare(options, unix_secs).unwrap();
        let sizing = build_test_sizing_for(&site.limits, io_workers);
        if router.has_routes() {
            install_panic_hook();
        }
        let configs = ServerConfigs::build(&site, &sizing, Arc::new(SystemClock), Arc::new(router)).unwrap();
        let core = ServerCore::new(site.catalog.clone(), &configs, 0, true);
        let poll = Poll::new().unwrap();
        let waker = Arc::new(Waker::new(poll.registry(), Token(0)).unwrap());
        let (ready_tx, ready_rx) = mpsc::channel();
        let now = configs.shared.started();
        Self {
            dir,
            _keys: keys,
            configs,
            static_files: site.static_files.clone(),
            catalog: site.catalog.clone(),
            core,
            index,
            now,
            hold_jobs: false,
            bridge: None,
            ready: CompletionSender::new(ready_tx, waker),
            ready_rx,
            _poll: poll,
        }
    }

    fn start_request_log(&mut self) -> PipeReader {
        let (reader, writer) = pipe().unwrap();
        let log = Arc::new(Log::start(writer, true).unwrap());
        self.configs.request_log = Some(Arc::new(RequestLog::new(log, self.configs.shared.clone())));
        self.core = ServerCore::new(self.catalog.clone(), &self.configs, 0, true);
        reader
    }

    fn read_request_lines(self, mut log: PipeReader) -> Vec<String> {
        drop(self);
        let mut text = String::new();
        log.read_to_string(&mut text).unwrap();
        (text.lines())
            .map(|line| line.split_once(" recv_ms=").unwrap().0.to_owned())
            .collect()
    }

    fn drain_jobs(&mut self) -> bool {
        if let Some(bridge) = &mut self.bridge {
            return bridge.step(&mut self.core, self.now, self.hold_jobs);
        }
        if self.hold_jobs {
            return false;
        }
        let mut ran = false;
        loop {
            let completion = match self.core.poll_job() {
                Some(Job::Disk(request)) => Some(request.execute(&self.static_files)),
                Some(Job::Router(job)) => job.start().map(|job| job.run(self.now, &self.ready)),
                None => match self.ready_rx.try_recv() {
                    Ok(completion) => Some(completion),
                    Err(_) => return ran,
                },
            };
            if let Some(completion) = completion {
                self.core.handle_completion(completion, self.now);
            }
            ran = true;
        }
    }

    fn ask(&mut self, transport: Transport, request: &[u8]) -> Reply {
        match transport {
            Transport::Quic => {
                let config = build_client_quic_config(None, Arc::new(SystemClock), Arc::default()).unwrap();
                let mut client = self.connect_quic(config);
                self.ask_quic(&mut client, request)
            }
            Transport::Tcp => {
                let mut client = self.connect_tcp();
                let Some(stream) = client
                    .link
                    .mux_mut()
                    .open_stream(request.to_vec(), MUX_FILE_INITIAL_CREDIT, true)
                else {
                    return Reply::Closed;
                };
                self.read_tcp_reply(&mut client, stream)
            }
        }
    }

    fn connect_quic(&mut self, config: ClientConfig) -> QuicClient {
        self.connect_quic_at(config, CLIENT)
    }

    fn connect_quic_at(&mut self, config: ClientConfig, addr: SocketAddr) -> QuicClient {
        let mut client = self.start_quic_at(config, addr);
        self.pump_quic(&mut client);
        client
    }

    /// Starts a connection without a flight, so a request written next leaves in 0-RTT when the config holds a ticket.
    fn start_quic(&mut self, config: ClientConfig) -> QuicClient {
        self.start_quic_at(config, CLIENT)
    }

    fn start_quic_at(&mut self, config: ClientConfig, addr: SocketAddr) -> QuicClient {
        let mut endpoint = Endpoint::new(Arc::new(EndpointConfig::default()), None, true, None);
        let (handle, connection) = endpoint.connect(self.now, config, SERVER, SERVER_NAME).unwrap();
        QuicClient {
            endpoint,
            handle,
            connection,
            addr,
        }
    }

    fn ask_quic(&mut self, client: &mut QuicClient, request: &[u8]) -> Reply {
        let Some(stream) = client.try_write(request, true) else {
            return Reply::Closed;
        };
        self.pump_quic(client);
        client.read(stream)
    }

    fn pump_quic(&mut self, client: &mut QuicClient) {
        self.pump_quic_clients(&mut [client]);
    }

    fn pump_quic_clients(&mut self, clients: &mut [&mut QuicClient]) {
        let now = self.now;
        let mut buffer = Vec::new();
        loop {
            let mut has_moved = false;
            for client in clients.iter_mut() {
                while let Some(transmit) = client.connection.poll_transmit(now, MAX_TRANSMIT_SEGMENTS, &mut buffer) {
                    let segment = transmit.segment_size.unwrap_or(transmit.size);
                    for datagram in buffer[..transmit.size].chunks(segment) {
                        let datagram = BytesMut::from(datagram);
                        self.core
                            .receive_datagram(now, client.addr, Some(SERVER.ip()), None, datagram);
                    }
                    while self.core.has_queued_incoming() {
                        self.core.accept_queued(now);
                    }
                    self.core.drive_received(now);
                    buffer.clear();
                    has_moved = true;
                }
                while let Some(event) = client.connection.poll_endpoint_events() {
                    if let Some(reply) = client.endpoint.handle_event(client.handle, event) {
                        client.connection.handle_event(reply);
                    }
                }
            }
            if self.drain_jobs() {
                has_moved = true;
            }
            while let Some(transmit) = self.core.poll_transmit(now, MAX_TRANSMIT_SEGMENTS, &mut buffer) {
                if let Some(client) = clients.iter_mut().find(|client| client.addr == transmit.destination) {
                    let segment = transmit.segment_size.unwrap_or(transmit.size);
                    for datagram in buffer[..transmit.size].chunks(segment) {
                        let datagram = BytesMut::from(datagram);
                        let event = client
                            .endpoint
                            .handle(now, SERVER, None, None, datagram, &mut Vec::new());
                        if let Some(DatagramEvent::ConnectionEvent(_, event)) = event {
                            client.connection.handle_event(event);
                        }
                    }
                    while let Some(event) = client.connection.poll_endpoint_events() {
                        if let Some(reply) = client.endpoint.handle_event(client.handle, event) {
                            client.connection.handle_event(reply);
                        }
                    }
                }
                buffer.clear();
                has_moved = true;
            }
            if !has_moved {
                return;
            }
        }
    }

    fn connect_tcp(&mut self) -> TcpClient {
        self.connect_tcp_at(CLIENT).expect("TCP client admitted")
    }

    fn connect_tcp_at(&mut self, addr: SocketAddr) -> Option<TcpClient> {
        let id = self.core.accept_link(Some(addr), self.now)?.id;
        let config = build_client_tls_config(None, Arc::new(SystemClock), Arc::default()).unwrap();
        let name = ServerName::try_from(SERVER_NAME).unwrap();
        let mut client = TcpClient {
            id,
            link: TlsMux::new(ClientConnection::new(config, name).unwrap(), self.now),
            is_closed: false,
            scratch: vec![0; TLS_MUX_SCRATCH_BYTES],
            to_server: Vec::new(),
        };
        self.pump_tcp(&mut client);
        assert!(client.link.is_ready());
        Some(client)
    }

    fn read_tcp_reply(&mut self, client: &mut TcpClient, stream: u32) -> Reply {
        let mut reply = Vec::new();
        loop {
            let events = self.pump_tcp(client);
            if events.is_empty() && !client.is_closed {
                panic!("the exchange on stream {stream} stalls");
            }
            let mut is_done = false;
            for event in events {
                match event {
                    MuxEvent::Headers { stream_id, payload } if stream_id == stream => {
                        reply.extend_from_slice(&payload)
                    }
                    MuxEvent::Data { stream_id, payload } if stream_id == stream => {
                        client.link.mux_mut().handle_bytes_consumed(
                            stream,
                            payload.len() as u32,
                            MUX_FILE_INITIAL_CREDIT,
                            false,
                            self.now,
                        );
                        reply.extend_from_slice(&payload);
                    }
                    MuxEvent::Fin { stream_id } if stream_id == stream => is_done = true,
                    _ => {}
                }
            }
            if is_done {
                return Reply::Bytes(reply);
            }
            if client.is_closed {
                return Reply::Closed;
            }
        }
    }

    fn send_quic(&mut self, client: &mut QuicClient, request: &[u8], fin: bool) -> StreamId {
        let stream = client.connection.streams().open(Dir::Bi).unwrap();
        self.write_quic(client, stream, request, fin);
        stream
    }

    fn write_quic(&mut self, client: &mut QuicClient, stream: StreamId, bytes: &[u8], fin: bool) {
        let mut sent = 0;
        let mut blocked_rounds = 0;
        while sent < bytes.len() {
            match client.connection.send_stream(stream).write(&bytes[sent..]) {
                Ok(written) => {
                    sent += written;
                    blocked_rounds = 0;
                }
                Err(error) => {
                    blocked_rounds += 1;
                    assert!(blocked_rounds < 8, "the request stalls at {sent} bytes with {error:?}");
                }
            }
            self.pump_quic(client);
        }
        if fin {
            client.connection.send_stream(stream).finish().unwrap();
            self.pump_quic(client);
        }
    }

    /// Reads the replies of `streams` together, so the bytes of one stream that arrive while another is read stay.
    fn read_tcp_replies(&mut self, client: &mut TcpClient, streams: &[u32]) -> HashMap<u32, Vec<u8>> {
        let mut replies: HashMap<u32, Vec<u8>> = HashMap::new();
        let mut finished = 0;
        while finished < streams.len() {
            let events = self.pump_tcp(client);
            assert!(
                !events.is_empty() && !client.is_closed,
                "{finished} of {} replies arrived",
                streams.len()
            );
            for event in events {
                match event {
                    MuxEvent::Headers { stream_id, payload } => {
                        replies.entry(stream_id).or_default().extend(payload);
                    }
                    MuxEvent::Data { stream_id, payload } => {
                        client.link.mux_mut().handle_bytes_consumed(
                            stream_id,
                            payload.len() as u32,
                            MUX_FILE_INITIAL_CREDIT,
                            false,
                            self.now,
                        );
                        replies.entry(stream_id).or_default().extend(payload);
                    }
                    MuxEvent::Fin { stream_id } if streams.contains(&stream_id) => finished += 1,
                    _ => {}
                }
            }
        }
        replies
    }

    fn push_tcp(&mut self, client: &mut TcpClient) -> bool {
        client.to_server.clear();
        client
            .link
            .write_tls(&mut client.scratch, &mut client.to_server)
            .unwrap();
        self.core.handle_link_bytes(client.id, &client.to_server, self.now);
        let ran_jobs = self.drain_jobs();
        !client.to_server.is_empty() || ran_jobs
    }

    fn pump_tcp(&mut self, client: &mut TcpClient) -> Vec<MuxEvent> {
        let mut events = Vec::new();
        loop {
            let has_sent = self.push_tcp(client);
            let mut to_client = Vec::new();
            let state = self.core.poll_link_bytes(client.id, &mut to_client, self.now);
            let ran_jobs = self.drain_jobs();
            if !to_client.is_empty() && client.link.feed_tls(&to_client, self.now, &mut events).is_err() {
                client.is_closed = true;
            }
            if state == LinkState::Closed {
                client.is_closed = true;
            }
            if (!has_sent && to_client.is_empty() && !ran_jobs) || client.is_closed {
                return events;
            }
        }
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        if thread::panicking() {
            return;
        }
        for queued in self.core.accept_queue.drain(..) {
            self.core.endpoint.ignore(queued.incoming);
        }
        self.core.quic.clear();
        self.core.links.clear();
        self.core.jobs.upstreams.conns.clear();
        self.hold_jobs = false;
        self.drain_jobs();
        assert_eq!(self.configs.shared.collect_counters(), CounterSnapshot::default());
    }
}

impl ServerCore {
    fn mux_peer(&self, id: LinkId) -> &MuxPeer {
        self.find_mux_peer(id).expect("a TLS mux under the id")
    }

    fn mux_peer_mut(&mut self, id: LinkId) -> &mut MuxPeer {
        (self.links.get_mut(&id))
            .and_then(LinkPeer::mux_mut)
            .expect("a TLS mux under the id")
    }

    fn find_mux_peer(&self, id: LinkId) -> Option<&MuxPeer> {
        match &self.links.get(&id)?.kind {
            LinkKind::Mux(peer) => Some(peer),
            LinkKind::Gateway(_) => None,
        }
    }

    fn mux_peers(&self) -> impl Iterator<Item = &MuxPeer> {
        self.links.values().filter_map(|link| match &link.kind {
            LinkKind::Mux(peer) => Some(peer),
            LinkKind::Gateway(_) => None,
        })
    }
}

struct QuicClient {
    endpoint: Endpoint,
    handle: ConnectionHandle,
    connection: Connection,
    addr: SocketAddr,
}

impl QuicClient {
    fn write(&mut self, request: &[u8], fin: bool) -> StreamId {
        self.try_write(request, fin).unwrap()
    }

    fn try_write(&mut self, request: &[u8], fin: bool) -> Option<StreamId> {
        let stream = self.connection.streams().open(Dir::Bi)?;
        let mut send = self.connection.send_stream(stream);
        assert_eq!(send.write(request).unwrap(), request.len());
        if fin {
            send.finish().unwrap();
        }
        Some(stream)
    }

    fn read(&mut self, stream: StreamId) -> Reply {
        while let Some(event) = self.connection.poll() {
            if let Event::ConnectionLost { reason } = event {
                if let ConnectionError::ApplicationClosed(ApplicationClose { error_code, .. }) = reason {
                    assert_eq!(error_code, VarInt::from_u32(ERR_PROTOCOL));
                }
                return Reply::Closed;
            }
        }
        let mut bytes = Vec::new();
        let mut recv = self.connection.recv_stream(stream);
        let Ok(mut chunks) = recv.read(true) else {
            return Reply::Closed;
        };
        loop {
            match chunks.next(usize::MAX) {
                Ok(Some(chunk)) => bytes.extend_from_slice(&chunk.bytes),
                Ok(None) => break,
                Err(error) => panic!("the reply stalls with {error:?}"),
            }
        }
        let _ = chunks.finalize();
        Reply::Bytes(bytes)
    }

    /// Reads what arrived on `stream` without keeping it, the way the TCP relay of a measure row counts its `Data` events.
    /// Returns the count of bytes read and whether the stream ended.
    fn count_available(&mut self, stream: StreamId) -> (usize, bool) {
        let mut len = 0;
        let mut is_eof = false;
        let mut recv = self.connection.recv_stream(stream);
        if let Ok(mut chunks) = recv.read(true) {
            loop {
                match chunks.next(usize::MAX) {
                    Ok(Some(chunk)) => len += chunk.bytes.len(),
                    Ok(None) => {
                        is_eof = true;
                        break;
                    }
                    Err(_) => break,
                }
            }
            let _ = chunks.finalize();
        }
        (len, is_eof)
    }

    fn drain_available(&mut self, stream: StreamId, out: &mut Vec<u8>) -> bool {
        let mut is_eof = false;
        let mut recv = self.connection.recv_stream(stream);
        if let Ok(mut chunks) = recv.read(true) {
            loop {
                match chunks.next(usize::MAX) {
                    Ok(Some(chunk)) => out.extend_from_slice(&chunk.bytes),
                    Ok(None) => {
                        is_eof = true;
                        break;
                    }
                    Err(_) => break,
                }
            }
            let _ = chunks.finalize();
        }
        is_eof
    }
}

#[rustfmt::skip]
struct TcpClient {
    id        : LinkId,
    link      : TlsMux,
    is_closed : bool,
    scratch   : Vec<u8>,
    /// The TLS bytes of one push toward the server, kept so a large body does not grow a new buffer on every push.
    to_server : Vec<u8>,
}

struct CappedWriter<'a> {
    out: &'a mut Vec<u8>,
    remaining: usize,
}

impl<'a> CappedWriter<'a> {
    fn new(out: &'a mut Vec<u8>, remaining: usize) -> Self {
        Self { out, remaining }
    }
}

impl Write for CappedWriter<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.remaining == 0 {
            return Err(ErrorKind::WouldBlock.into());
        }
        let len = bytes.len().min(self.remaining);
        self.out.extend_from_slice(&bytes[..len]);
        self.remaining -= len;
        Ok(len)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn ipv4_client(host: u8, port: u16) -> SocketAddr {
    SocketAddr::new(IpAddr::V4(Ipv4Addr::new(198, 51, 100, host)), port)
}

fn build_quic_config() -> ClientConfig {
    build_client_quic_config(None, Arc::new(SystemClock), Arc::default()).unwrap()
}

/// Writes the records that `tls` holds and the `raw` bytes after them to the link, and returns the bytes and the state
/// of one flush of the link.
fn exchange_tls(harness: &mut Harness, id: LinkId, tls: &mut ClientConnection, raw: &[u8]) -> (Vec<u8>, LinkState) {
    let mut to_server = Vec::new();
    while tls.wants_write() {
        tls.write_tls(&mut to_server).unwrap();
    }
    to_server.extend_from_slice(raw);
    harness.core.handle_link_bytes(id, &to_server, harness.now);
    let mut to_client = Vec::new();
    let state = harness.core.poll_link_bytes(id, &mut to_client, harness.now);
    (to_client, state)
}

fn build_meta(key: &[u8], value: &[u8]) -> Vec<u8> {
    [
        &(key.len() as u16).to_le_bytes()[..],
        &(value.len() as u16).to_le_bytes(),
        key,
        value,
    ]
    .concat()
}

fn build_flight1(status: u8, slug: &str, body: &[u8]) -> Vec<u8> {
    let header = Flight1ResponseHeader {
        status,
        flags: 0,
        slug_len: slug.len() as u16,
        nak_len: body.len() as u32,
    };
    [&header.to_le_bytes()[..], slug.as_bytes(), body].concat()
}

fn build_gateway_error(code: u32) -> Vec<u8> {
    ResponseHeader {
        outcome: OUTCOME_GATEWAY_ERROR,
        reserved: 0,
        content_type: CONTENT_BYTES,
        code,
        body_len_hint: 0,
    }
    .to_le_bytes()
    .to_vec()
}

fn build_upload(op: u8, path: &[u8], body: &[u8]) -> Vec<u8> {
    [build_request(op, b"", path, b"", body.len() as u32), body.to_vec()].concat()
}

fn build_reply(outcome: u8, content_type: u16, code: u32, body: &[u8]) -> Vec<u8> {
    let header = ResponseHeader {
        outcome,
        reserved: 0,
        content_type,
        code,
        body_len_hint: body.len() as u32,
    };
    [&header.to_le_bytes()[..], body].concat()
}

/// Whether an exchange of a peer waits at `gate` with the ticket of its ask.
fn holds_parked_ask<K>(exchanges: &ExchangeMap<K>, gate: Gate) -> bool {
    exchanges.values().any(|exchange| {
        !matches!(exchange.body_flow, BodyFlow::Upstream(_))
            && exchange.find_ask_test().is_some_and(|test| test.gate() == gate)
    })
}

/// The asks that the thread of the core of `harness` holds at their addresses, over every gate.
fn count_address_asks(harness: &Harness) -> usize {
    (harness.core.jobs.addresses.values())
        .flat_map(|entry| entry.asks.iter())
        .map(|asks| asks.len())
        .sum()
}

/// One `Poll` for each of `count` threads, with its `Waker` registered in `shared` by the index of its thread.
fn register_polls(shared: &SharedLimits, count: usize) -> Vec<Poll> {
    let polls: Vec<Poll> = (0..count).map(|_| Poll::new().unwrap()).collect();
    shared.register_wakers(
        polls
            .iter()
            .enumerate()
            .map(|(index, poll)| Arc::new(Waker::new(poll.registry(), Token(index + 1)).unwrap()))
            .collect(),
    );
    polls
}

/// Parks an ask of `worker` at the address `key` in the line of the server, as an arrival that the server refused
/// does, and returns its ticket.
fn park_in_server_line(shared: &Arc<SharedLimits>, worker: usize, key: IpKey, test: AskTest) -> LineTicket {
    park_ask_in_server_line(shared, build_ask(worker, key, test, None))
}

fn park_ask_in_server_line(shared: &Arc<SharedLimits>, ask: Ask) -> LineTicket {
    let (worker, id, ip_counters) = (ask.worker, ask.id, ask.ip_counters.clone());
    let seq = shared.enter_line(ask);
    shared.create_ticket(
        worker,
        id,
        TicketPlace::Server(seq),
        ip_counters.as_ref(),
        shared.started(),
    )
}

fn build_ask(worker: usize, key: IpKey, test: AskTest, ip_counters: Option<&Arc<IpCounters>>) -> Ask {
    let id = AskId {
        gate: test.gate(),
        key,
        seq: NEXT_ASK_SEQ.fetch_add(1, Ordering::Relaxed),
    };
    Ask {
        worker,
        id,
        exchange_id: ExchangeId::Link {
            id: LinkId(worker),
            stream_id: 0,
        },
        test,
        ip_counters: ip_counters.cloned(),
    }
}

fn build_unary_ok(body: &[u8]) -> Vec<u8> {
    let header = ResponseHeader {
        outcome: OUTCOME_OK,
        reserved: 0,
        content_type: CONTENT_BYTES,
        code: 0,
        body_len_hint: body.len() as u32,
    };
    [&header.to_le_bytes()[..], body].concat()
}

mod accept_queue;
mod cached;
mod gateway;
mod heap;
mod hostile;
mod lines;
mod measure;
mod memory;
mod parity;
mod prefetch;
mod request_log;
mod routes;
mod starvation;
mod statics;
mod streams;
mod upstreams;
