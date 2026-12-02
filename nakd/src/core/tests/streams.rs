use std::sync::Mutex;

use mio::{Poll, Token, Waker};

use nak_abi::wire::{MAX_SQE_SEND_BYTES_PER_FRAME, OUTCOME_APP_ERROR, WIRE_OP_STREAM};

use super::memory::{assert_counted_whole, find_ip, has_woken};
use super::upstreams::{Client, Link};
use super::*;
use crate::router::{AppError, Reply as RouteReply};
use crate::stream::{SendError, StreamWriter};

const QUEUE_SIZE: usize = 512 * 1024;
const ROOMS: usize = 130;

type Hub = Arc<Mutex<Vec<StreamWriter>>>;

#[test]
fn a_stream_opens_with_the_chunks_its_handler_pushed_and_an_error_answers_without_them_and_closes_the_writer()
 {
    let hub = Hub::default();
    let (feed_hub, fail_hub) = (hub.clone(), hub.clone());
    let router = Router::new()
        .stream("/feed", CONTENT_UTF8, move |_, writer| {
            let _ = writer.try_send_chunk(&b"one"[..]);
            let _ = writer.try_send_msg(&b"two"[..]);
            feed_hub.lock().unwrap().push(writer);
            Ok(())
        })
        .stream("/fail", CONTENT_UTF8, move |_, writer| {
            let _ = writer.try_send_chunk(&b"lost"[..]);
            fail_hub.lock().unwrap().push(writer);
            Err(AppError::new(7).with_body(CONTENT_UTF8, "no room"))
        });
    let mut harness = Harness::with_router(ServerLimits::default(), router);
    let mut client =
        harness.connect_quic(build_client_quic_config(None, Arc::new(SystemClock)).unwrap());

    harness.hold_jobs = true;
    let stream = client.write(&build_stream(b"/feed"), true);
    harness.pump_quic(&mut client);
    let Some(Job::Router(job)) = harness.core.poll_job() else {
        panic!("the stream request is a router job");
    };
    let completion = job.start().unwrap().run(harness.now, &harness.ready);
    assert!(
        harness.ready_rx.try_recv().is_err(),
        "the pushes of the handler do not send a StreamReady ahead of its result"
    );
    harness.core.handle_completion(completion, harness.now);
    harness.pump_quic(&mut client);
    let mut received = Vec::new();
    assert!(!client.drain_available(stream, &mut received));
    let expected = [
        build_stream_head(CONTENT_UTF8),
        b"one".to_vec(),
        build_msg(b"two"),
    ]
    .concat();
    assert_eq!(received, expected);

    harness.hold_jobs = false;
    assert_eq!(
        harness.ask_quic(&mut client, &build_stream(b"/fail")),
        Reply::Bytes(build_reply(OUTCOME_APP_ERROR, CONTENT_UTF8, 7, b"no room"))
    );
    let failed = hub.lock().unwrap().pop().unwrap();
    assert!(failed.is_closed());
    assert_eq!(failed.try_send_chunk(&b"late"[..]), Err(SendError::Closed));
    assert!(harness.core.shared().memory_used() < STATIC_CHUNK_SIZE);
}

#[test]
fn a_writer_refuses_an_oversized_message_and_a_full_queue_and_takes_a_chunk_of_zero_bytes_without_a_wake()
 {
    let hub = Hub::default();
    let mut harness = Harness::with_router(ServerLimits::default(), build_hub_router(&hub));
    let mut client =
        harness.connect_quic(build_client_quic_config(None, Arc::new(SystemClock)).unwrap());
    let stream = open_quic_room(&mut harness, &mut client);
    let writer = hub.lock().unwrap().pop().unwrap();
    harness.hold_jobs = true;

    let message = Bytes::from(vec![1u8; QUEUE_SIZE]);
    assert_eq!(
        writer.try_send_msg(message.clone()),
        Err(SendError::Oversized(message))
    );
    assert_eq!(writer.try_send_chunk(Bytes::new()), Ok(()));
    assert!(harness.ready_rx.try_recv().is_err());
    assert_eq!(writer.try_send_chunk(vec![2u8; QUEUE_SIZE]), Ok(()));
    assert!(harness.core.shared().memory_used() >= QUEUE_SIZE);
    assert_eq!(
        writer.try_send_chunk(&b"x"[..]),
        Err(SendError::Full(Bytes::from_static(b"x")))
    );

    harness.hold_jobs = false;
    assert_eq!(
        read_quic_bytes(&mut harness, &mut client, stream, QUEUE_SIZE),
        vec![2u8; QUEUE_SIZE]
    );
}

#[test]
fn a_writer_answers_busy_while_the_gates_are_closed_and_sends_while_its_ip_holds_a_reserved_16_mib_body()
 {
    let hub = Hub::default();
    let router = build_hub_router(&hub).action("/upload", |_| Ok(RouteReply::text("ok")));
    let mut harness = Harness::with_router(
        ServerLimits {
            max_memory_bytes: 64 << 20,
            ..ServerLimits::default()
        },
        router,
    );
    let cap = harness.core.shared().rules().cap;
    assert_eq!(
        harness.core.shared().rules().ip_cap,
        MAX_SQE_SEND_BYTES_PER_FRAME as usize + STATIC_CHUNK_SIZE
    );
    let mut client =
        harness.connect_quic(build_client_quic_config(None, Arc::new(SystemClock)).unwrap());
    open_quic_room(&mut harness, &mut client);
    let writer = hub.lock().unwrap().pop().unwrap();
    harness.hold_jobs = true;

    let mut full = harness
        .core
        .shared()
        .admit_tcp(IpKey::V4(9), harness.now)
        .unwrap();
    full.sync_memory(cap, 0);
    assert_eq!(
        writer.try_send_chunk(&b"x"[..]),
        Err(SendError::Busy(Bytes::from_static(b"x")))
    );
    full.sync_memory(0, 0);

    let upload = build_request(
        WIRE_OP_ACTION,
        b"",
        b"/upload",
        b"",
        MAX_SQE_SEND_BYTES_PER_FRAME,
    );
    client.write(&upload, false);
    harness.pump_quic(&mut client);
    assert!(harness.core.shared().waiting_request_bytes() >= MAX_SQE_SEND_BYTES_PER_FRAME as usize);
    assert_eq!(writer.try_send_chunk(vec![3u8; QUEUE_SIZE / 2]), Ok(()));
    let ip = harness.core.quic[&client.handle]
        .guard
        .ip_counters()
        .cloned();
    assert!(harness.core.shared().should_pause_for_memory(ip.as_ref()));
    assert_eq!(writer.try_send_chunk(vec![4u8; 1024]), Ok(()));
}

#[test]
fn a_stream_chunk_passes_to_its_peer_without_a_second_count_on_the_share_of_its_ip_on_both_transports()
 {
    for transport in [Transport::Quic, Transport::Tcp] {
        let hub = Hub::default();
        let mut poll = Poll::new().unwrap();
        let mut harness = Harness::with_router(ServerLimits::default(), build_hub_router(&hub));
        let waker = Waker::new(poll.registry(), Token(1)).unwrap();
        harness.core.shared().register_wakers(vec![Arc::new(waker)]);
        let mut client = Client::connect(&mut harness, transport);
        let room = build_stream(b"/room");
        if let Link::Tcp(tcp, _) = &mut client.link {
            tcp.link.mux_mut().open_stream(room, 0, true).unwrap();
            harness.pump_tcp(tcp);
        } else {
            client.send(&mut harness, &room);
        }
        let writer = hub.lock().unwrap().pop().unwrap();
        let ip = find_ip(&harness, &client);
        assert_eq!(
            writer.try_send_chunk(vec![6u8; RESPONSE_CHUNK_SIZE]),
            Ok(())
        );
        harness.core.shared().arm_address_wait(&ip, 0);
        has_woken(&mut poll);
        let ready: Vec<Completion> = harness.ready_rx.try_iter().collect();
        assert_eq!(ready.len(), 1, "{transport:?}");
        for completion in ready {
            harness.core.handle_completion(completion, harness.now);
        }
        // A TCP stream takes its chunk where its connection writes, and a stream without credit keeps the chunk
        // in the mux
        if let Link::Tcp(tcp, _) = &mut client.link {
            harness.pump_tcp(tcp);
        }
        assert!(ip.memory() >= RESPONSE_CHUNK_SIZE, "{transport:?}");
        assert!(
            !has_woken(&mut poll),
            "{transport:?} a chunk counted twice releases bytes of its address"
        );
    }
}

#[test]
fn a_dropped_writer_ends_its_stream_with_a_fin_after_its_queued_chunks_and_on_an_empty_queue() {
    let hub = Hub::default();
    let mut harness = Harness::with_router(ServerLimits::default(), build_hub_router(&hub));
    let mut quic =
        harness.connect_quic(build_client_quic_config(None, Arc::new(SystemClock)).unwrap());

    let queued = open_quic_room(&mut harness, &mut quic);
    let writer = hub.lock().unwrap().pop().unwrap();
    harness.hold_jobs = true;
    assert_eq!(writer.try_send_chunk(&b"x"[..]), Ok(()));
    assert_eq!(writer.try_send_chunk(&b"y"[..]), Ok(()));
    drop(writer);
    harness.hold_jobs = false;
    harness.pump_quic(&mut quic);
    let mut received = Vec::new();
    assert!(quic.drain_available(queued, &mut received));
    assert_eq!(received, b"xy");

    let empty = open_quic_room(&mut harness, &mut quic);
    drop(hub.lock().unwrap().pop());
    harness.pump_quic(&mut quic);
    let mut received = Vec::new();
    assert!(quic.drain_available(empty, &mut received));
    assert!(received.is_empty());

    let mut tcp = harness.connect_tcp();
    let stream = open_tcp_room(&mut harness, &mut tcp);
    let writer = hub.lock().unwrap().pop().unwrap();
    assert_eq!(writer.try_send_chunk(&b"z"[..]), Ok(()));
    drop(writer);
    assert_eq!(
        read_tcp_stream(&mut harness, &mut tcp, stream),
        (b"z".to_vec(), true)
    );
}

#[test]
fn a_stop_after_the_stream_opened_frees_its_queue_and_its_writer_reads_closed() {
    let hub = Hub::default();
    let mut harness = Harness::with_router(ServerLimits::default(), build_hub_router(&hub));
    let mut quic =
        harness.connect_quic(build_client_quic_config(None, Arc::new(SystemClock)).unwrap());
    let stream = open_quic_room(&mut harness, &mut quic);
    let writer = hub.lock().unwrap().pop().unwrap();
    harness.hold_jobs = true;
    assert_eq!(writer.try_send_chunk(vec![5u8; 100_000]), Ok(()));
    assert!(harness.core.shared().memory_used() >= 100_000);
    quic.connection
        .recv_stream(stream)
        .stop(VarInt::from_u32(ERR_CANCELLED))
        .unwrap();
    harness.pump_quic(&mut quic);
    assert!(
        !harness.core.quic[&quic.handle]
            .exchanges
            .contains_key(&stream)
    );
    assert!(writer.is_closed());
    assert_eq!(writer.try_send_chunk(&b"x"[..]), Err(SendError::Closed));
    assert!(harness.core.shared().memory_used() < 100_000);

    harness.hold_jobs = false;
    let mut tcp = harness.connect_tcp();
    let stream = open_tcp_room(&mut harness, &mut tcp);
    let writer = hub.lock().unwrap().pop().unwrap();
    tcp.link.mux_mut().stop_recv(stream, ERR_CANCELLED);
    harness.pump_tcp(&mut tcp);
    assert!(harness.core.tcp[&tcp.id].exchanges.is_empty());
    assert_eq!(writer.try_send_chunk(&b"x"[..]), Err(SendError::Closed));
}

#[test]
fn a_connection_opens_130_quiet_rooms_one_after_another_and_each_room_it_leaves_frees_its_slot() {
    let hub = Hub::default();
    let mut harness = Harness::with_router(ServerLimits::default(), build_hub_router(&hub));
    let mut quic =
        harness.connect_quic(build_client_quic_config(None, Arc::new(SystemClock)).unwrap());
    let mut tcp = harness.connect_tcp();
    for _ in 0..ROOMS {
        let stream = open_quic_room(&mut harness, &mut quic);
        quic.connection
            .recv_stream(stream)
            .stop(VarInt::from_u32(ERR_CANCELLED))
            .unwrap();
        harness.pump_quic(&mut quic);

        let stream = open_tcp_room(&mut harness, &mut tcp);
        tcp.link.mux_mut().stop_recv(stream, ERR_CANCELLED);
        harness.pump_tcp(&mut tcp);
    }
    let hub = hub.lock().unwrap();
    assert_eq!(hub.len(), 2 * ROOMS);
    assert!(hub.iter().all(StreamWriter::is_closed));
}

#[test]
fn a_stop_while_the_stream_handler_runs_holds_the_stream_slot_until_the_handler_returns() {
    let hub = Hub::default();
    let mut harness = Harness::with_router(ServerLimits::default(), build_hub_router(&hub));
    let mut client =
        harness.connect_quic(build_client_quic_config(None, Arc::new(SystemClock)).unwrap());
    harness.hold_jobs = true;
    let stream = client.write(&build_stream(b"/room"), true);
    harness.pump_quic(&mut client);
    let Some(Job::Router(job)) = harness.core.poll_job() else {
        panic!("the stream request is a router job");
    };
    let started = job.start().unwrap();
    client
        .connection
        .recv_stream(stream)
        .stop(VarInt::from_u32(ERR_CANCELLED))
        .unwrap();
    harness.pump_quic(&mut client);
    assert!(
        harness.core.quic[&client.handle]
            .exchanges
            .contains_key(&stream)
    );
    let completion = started.run(harness.now, &harness.ready);
    harness.core.handle_completion(completion, harness.now);
    harness.pump_quic(&mut client);
    assert!(
        !harness.core.quic[&client.handle]
            .exchanges
            .contains_key(&stream)
    );
    assert!(hub.lock().unwrap()[0].is_closed());
}

#[test]
fn a_burst_of_pushes_sends_one_stream_ready_and_a_push_after_the_drain_sends_a_second() {
    let hub = Hub::default();
    let mut harness = Harness::with_router(ServerLimits::default(), build_hub_router(&hub));
    let mut client =
        harness.connect_quic(build_client_quic_config(None, Arc::new(SystemClock)).unwrap());
    let stream = open_quic_room(&mut harness, &mut client);
    let writer = hub.lock().unwrap().pop().unwrap();
    harness.hold_jobs = true;

    for chunk in [&b"a"[..], b"b", b"c"] {
        assert_eq!(writer.try_send_chunk(chunk), Ok(()));
    }
    assert_eq!(deliver_ready(&mut harness, &mut client), 1);
    let mut received = Vec::new();
    client.drain_available(stream, &mut received);
    assert_eq!(received, b"abc");

    assert_eq!(writer.try_send_chunk(&b"d"[..]), Ok(()));
    assert_eq!(deliver_ready(&mut harness, &mut client), 1);
    let mut received = Vec::new();
    client.drain_available(stream, &mut received);
    assert_eq!(received, b"d");
}

#[test]
fn a_writer_reads_busy_while_its_client_holds_back_its_acks_long_before_two_mib_of_one_byte_chunks()
{
    let cap = 1 << 20;
    let hub = Hub::default();
    let mut harness = Harness::with_router(
        ServerLimits {
            max_memory_bytes: cap,
            ..ServerLimits::default()
        },
        build_hub_router(&hub),
    );
    let mut client =
        harness.connect_quic(build_client_quic_config(None, Arc::new(SystemClock)).unwrap());
    open_quic_room(&mut harness, &mut client);
    let writer = hub.lock().unwrap().pop().unwrap();
    harness.hold_jobs = true;
    let most_pushes = cap / TRACKED_CHUNK_OVERHEAD + 1;
    let mut pushes = 0;
    while writer.try_send_chunk(&b"x"[..]).is_ok() {
        pushes += 1;
        assert!(
            pushes <= most_pushes,
            "{pushes} chunks of 1 B and the writer still sends"
        );
        let ready: Vec<Completion> = harness.ready_rx.try_iter().collect();
        assert_eq!(ready.len(), 1);
        for completion in ready {
            harness.core.handle_completion(completion, harness.now);
        }
    }
    assert_eq!(
        writer.try_send_chunk(&b"x"[..]),
        Err(SendError::Busy(Bytes::from_static(b"x")))
    );
}

#[test]
fn a_tcp_stream_without_credit_keeps_its_pushes_in_its_queue_and_sends_them_in_order_once_credit_comes()
 {
    let hub = Hub::default();
    let mut harness = Harness::with_router(ServerLimits::default(), build_hub_router(&hub));
    let mut tcp = harness.connect_tcp();
    let stream = tcp
        .link
        .mux_mut()
        .open_stream(build_stream(b"/room"), 0, true)
        .unwrap();
    assert_eq!(
        read_tcp_stream(&mut harness, &mut tcp, stream),
        (build_stream_head(CONTENT_BYTES), false)
    );
    let writer = hub.lock().unwrap().pop().unwrap();
    harness.hold_jobs = true;
    let pushed: Vec<u8> = (0..64).collect();
    for byte in &pushed {
        assert_eq!(writer.try_send_chunk(vec![*byte]), Ok(()));
        let ready: Vec<Completion> = harness.ready_rx.try_iter().collect();
        for completion in ready {
            harness.core.handle_completion(completion, harness.now);
        }
        harness.pump_tcp(&mut tcp);
    }
    let queued = harness.core.tcp[&tcp.id].link.mux().queued_send_len(stream);
    assert!(
        queued <= RESPONSE_SIZE + 1,
        "{queued} bytes wait in the mux"
    );

    tcp.link.mux_mut().grant_credit(stream, pushed.len() as u32);
    let mut received = Vec::new();
    while received.len() < pushed.len() {
        let (bytes, _) = read_tcp_stream(&mut harness, &mut tcp, stream);
        assert!(
            !bytes.is_empty(),
            "the stream stalls at {} bytes",
            received.len()
        );
        received.extend(bytes);
    }
    assert_eq!(received, pushed);
}

#[test]
fn a_stream_chunk_past_one_chunk_stays_counted_whole_while_its_client_reads_it_on_both_transports()
{
    for chunk_len in [RESPONSE_CHUNK_SIZE, 300 * 1024] {
        let hub = Hub::default();
        let mut harness = Harness::with_router(ServerLimits::default(), build_hub_router(&hub));
        let chunk = vec![6u8; chunk_len];
        let expected = [chunk.as_slice(), &chunk].concat();

        // Two chunks pass the window of 512 KiB, so the server keeps the rest of the second until the client reads
        let mut quic =
            harness.connect_quic(build_client_quic_config(None, Arc::new(SystemClock)).unwrap());
        let stream = open_quic_room(&mut harness, &mut quic);
        let writer = hub.lock().unwrap().pop().unwrap();
        for _ in 0..2 {
            assert_eq!(writer.try_send_chunk(chunk.clone()), Ok(()));
            assert_eq!(deliver_ready(&mut harness, &mut quic), 1);
        }
        let mut received = Vec::new();
        loop {
            let before = received.len();
            quic.drain_available(stream, &mut received);
            if received.len() == expected.len() {
                break;
            }
            assert!(
                received.len() > before,
                "the stream stalls at {before} bytes"
            );
            assert_counted_whole(&harness, chunk_len);
            harness.pump_quic(&mut quic);
        }
        assert_eq!(received, expected);
        harness.now += Duration::from_millis(30);
        quic.connection.handle_timeout(harness.now);
        harness.pump_quic(&mut quic);
        assert_eq!(harness.core.shared().memory_used(), 0);
        assert_eq!(harness.core.shared().collect_counters().ip_memory(), 0);

        let mut tcp = harness.connect_tcp();
        let stream = open_tcp_room(&mut harness, &mut tcp);
        let writer = hub.lock().unwrap().pop().unwrap();
        let mut received = Vec::new();
        for _ in 0..2 {
            assert_eq!(writer.try_send_chunk(chunk.clone()), Ok(()));
            let ready: Vec<Completion> = harness.ready_rx.try_iter().collect();
            for completion in ready {
                harness.core.handle_completion(completion, harness.now);
            }
            received.extend(take_tcp_stream(&mut harness, &mut tcp, stream));
        }
        tcp.link.mux_mut().on_bytes_consumed(
            stream,
            received.len() as u32,
            MUX_FILE_INITIAL_CREDIT,
            true,
            harness.now,
        );
        while received.len() < expected.len() {
            assert_counted_whole(&harness, chunk_len);
            let (bytes, _) = read_tcp_stream(&mut harness, &mut tcp, stream);
            assert!(
                !bytes.is_empty(),
                "the stream stalls at {} bytes",
                received.len()
            );
            received.extend(bytes);
        }
        assert_eq!(received, expected);
        assert_eq!(harness.core.shared().memory_used(), 0);
        assert_eq!(harness.core.shared().collect_counters().ip_memory(), 0);
    }
}

pub(super) fn read_tcp_stream(
    harness: &mut Harness,
    client: &mut TcpClient,
    stream: u32,
) -> (Vec<u8>, bool) {
    let mut bytes = Vec::new();
    let mut is_fin = false;
    for event in harness.pump_tcp(client) {
        match event {
            MuxEvent::Headers { stream_id, payload } if stream_id == stream => {
                bytes.extend(payload)
            }
            MuxEvent::Data { stream_id, payload } if stream_id == stream => {
                client.link.mux_mut().on_bytes_consumed(
                    stream,
                    payload.len() as u32,
                    MUX_FILE_INITIAL_CREDIT,
                    false,
                    harness.now,
                );
                bytes.extend_from_slice(&payload);
            }
            MuxEvent::Fin { stream_id } if stream_id == stream => is_fin = true,
            _ => {}
        }
    }
    (bytes, is_fin)
}

fn build_hub_router(hub: &Hub) -> Router {
    let hub = hub.clone();
    Router::new().stream("/room", CONTENT_BYTES, move |_, writer| {
        hub.lock().unwrap().push(writer);
        Ok(())
    })
}

fn build_stream(path: &[u8]) -> Vec<u8> {
    build_request(WIRE_OP_STREAM, b"", path, b"", 0)
}

fn build_stream_head(content_type: u16) -> Vec<u8> {
    ResponseHeader {
        outcome: OUTCOME_OK,
        reserved: 0,
        content_type,
        code: 0,
        body_len_hint: u32::MAX,
    }
    .to_le_bytes()
    .to_vec()
}

fn build_msg(payload: &[u8]) -> Vec<u8> {
    [&(payload.len() as u32).to_le_bytes()[..], payload].concat()
}

fn open_quic_room(harness: &mut Harness, client: &mut QuicClient) -> StreamId {
    let stream = client.write(&build_stream(b"/room"), true);
    harness.pump_quic(client);
    let mut head = Vec::new();
    assert!(!client.drain_available(stream, &mut head));
    assert_eq!(head, build_stream_head(CONTENT_BYTES));
    stream
}

fn open_tcp_room(harness: &mut Harness, client: &mut TcpClient) -> u32 {
    let stream = client
        .link
        .mux_mut()
        .open_stream(build_stream(b"/room"), MUX_FILE_INITIAL_CREDIT, true)
        .unwrap();
    let mut head = Vec::new();
    while head.len() < RESPONSE_SIZE {
        let (bytes, is_fin) = read_tcp_stream(harness, client, stream);
        assert!(!is_fin && !bytes.is_empty(), "the room opens");
        head.extend(bytes);
    }
    assert_eq!(head, build_stream_head(CONTENT_BYTES));
    stream
}

/// Keeps the bytes of `stream` that arrive and leaves them unconsumed, so the server gets no credit back for them.
fn take_tcp_stream(harness: &mut Harness, client: &mut TcpClient, stream: u32) -> Vec<u8> {
    let mut bytes = Vec::new();
    for event in harness.pump_tcp(client) {
        if let MuxEvent::Data { stream_id, payload } = event
            && stream_id == stream
        {
            bytes.extend_from_slice(&payload);
        }
    }
    bytes
}

fn deliver_ready(harness: &mut Harness, client: &mut QuicClient) -> usize {
    let ready: Vec<Completion> = harness.ready_rx.try_iter().collect();
    let count = ready.len();
    for completion in ready {
        assert!(matches!(completion, Completion::StreamReady(_)));
        harness.core.handle_completion(completion, harness.now);
    }
    harness.pump_quic(client);
    count
}

fn read_quic_bytes(
    harness: &mut Harness,
    client: &mut QuicClient,
    stream: StreamId,
    len: usize,
) -> Vec<u8> {
    let mut received = Vec::new();
    while received.len() < len {
        let before = received.len();
        harness.pump_quic(client);
        client.drain_available(stream, &mut received);
        assert!(
            received.len() > before,
            "the stream stalls at {before} bytes"
        );
    }
    received
}
