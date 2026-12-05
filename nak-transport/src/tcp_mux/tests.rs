use std::time::{Duration, Instant};

use nak_abi::wire::{ERR_BODY_IGNORED, ERR_CANCELLED, ERR_OVERSIZED, MUX_FILE_INITIAL_CREDIT};

use super::*;

const REQUEST: [u8; 64] = [b'q'; 64];
const RESPONSE: [u8; 12] = [b'r'; 12];
const LARGE_HEADERS_LEN: usize = 5000;
const CREDIT_FLOOD_FRAMES: usize = 4096;
const REPLY_BURST: u32 = 100 << 10;
const TEST_CONN_WINDOW: u32 = 512 * 1024;

#[test]
fn the_headers_of_a_stream_lead_its_frames_and_a_cancel_before_them_does_not_reach_the_wire() {
    let now = Instant::now();
    let mut client = build_mux(MuxRole::Client, now);
    let mut server = build_mux(MuxRole::Server, now);
    let busy = client.open_stream(REQUEST.to_vec(), 0, false).unwrap();
    client.send_data(busy, vec![7; 200_000].into(), true);
    let opened = client
        .open_stream(REQUEST.to_vec(), MUX_FILE_INITIAL_CREDIT, true)
        .unwrap();
    client.stop_recv(opened, ERR_CANCELLED);
    let cancelled = client.open_stream(REQUEST.to_vec(), 4096, false).unwrap();
    client.grant_credit(cancelled, 100);
    client.stop_recv(cancelled, ERR_CANCELLED);
    client.reset_send(cancelled, ERR_CANCELLED);
    let next = client.open_stream(REQUEST.to_vec(), 1001, true).unwrap();
    let mut wire = Vec::new();
    let mut buffer = [0; 20_000];
    loop {
        let len = client.poll_write(&mut buffer);
        if len == 0 {
            break;
        }
        wire.extend_from_slice(&buffer[..len]);
        server.feed_bytes(&buffer[..len], now).unwrap();
        for stream_id in [busy, opened, next] {
            server.on_bytes_consumed(
                stream_id,
                u32::MAX,
                MUX_INITIAL_REQ_STREAM_CREDIT,
                false,
                now,
            );
        }
        send_all(&mut server, &mut client, now);
    }
    let frames = decode_frames(&wire);
    let kinds_of = |stream_id| -> Vec<u8> {
        frames
            .iter()
            .filter(|frame| frame.stream_id == stream_id)
            .map(|frame| frame.kind)
            .collect()
    };
    for (stream_id, after_headers) in [
        (opened, [MUX_KIND_FIN, MUX_KIND_STOP]),
        (next, [MUX_KIND_FIN, MUX_KIND_CREDIT]),
    ] {
        let mut kinds = kinds_of(stream_id);
        assert_eq!(kinds.remove(0), MUX_KIND_HEADERS);
        kinds.sort_unstable();
        assert_eq!(kinds, after_headers);
    }
    assert!(kinds_of(cancelled).is_empty());
    assert_eq!(kinds_of(busy)[0], MUX_KIND_HEADERS);
    assert_eq!(server.max_seen_id, next);
}

#[test]
fn the_initial_credit_catches_an_oversized_body_at_once() {
    let now = Instant::now();
    let (mut client, mut server) = open_pair(now);
    let query = client
        .open_stream(REQUEST.to_vec(), 1000 + 1, true)
        .unwrap();
    let silent = client.open_stream(REQUEST.to_vec(), 0, true).unwrap();
    send_all(&mut client, &mut server, now);
    for stream_id in [query, silent] {
        server.send_headers(stream_id, RESPONSE.to_vec());
        server.send_data(stream_id, vec![1; 5000].into(), true);
    }
    let events = send_all(&mut server, &mut client, now);
    assert_eq!(count_body(&events, query), 1001);
    assert_eq!(count_body(&events, silent), 0);
    assert!(events.contains(&MuxEvent::Headers {
        stream_id: silent,
        payload: RESPONSE.to_vec()
    }));
    client.stop_recv(query, ERR_OVERSIZED);
    client.stop_recv(silent, ERR_BODY_IGNORED);
    let stops = send_all(&mut client, &mut server, now);
    reset_stopped_streams(&mut server, &stops);
    send_all(&mut server, &mut client, now);
    assert_eq!((client.streams.len(), server.streams.len()), (0, 0));
}

#[test]
fn a_route_payload_flows_after_a_small_image() {
    let now = Instant::now();
    let (mut client, mut server) = open_pair(now);
    let image = 200 * 1024;
    let route_body = 400 * 1024;
    let open = client
        .open_stream(REQUEST.to_vec(), MUX_FILE_INITIAL_CREDIT, true)
        .unwrap();
    send_all(&mut client, &mut server, now);
    let image_headers = vec![0; 8 + 5];
    server.send_headers(open, image_headers.clone());
    server.send_data(open, vec![2; image].into(), false);
    server.send_headers(open, RESPONSE.to_vec());
    server.send_data(open, vec![3; route_body].into(), true);
    let mut image_left = image;
    let mut events = Vec::new();
    let mut step = [0; MUX_WRITE_SLICE_BYTES];
    loop {
        let len = server.poll_write(&mut step);
        if len == 0 {
            break;
        }
        for event in client.feed_bytes(&step[..len], now).unwrap() {
            if let MuxEvent::Data { payload, .. } = &event {
                let of_image = payload.len().min(image_left);
                image_left -= of_image;
                if of_image > 0 {
                    let is_last = image_left == 0;
                    client.on_bytes_consumed(
                        open,
                        of_image as u32,
                        MUX_FILE_INITIAL_CREDIT,
                        is_last,
                        now,
                    );
                }
            }
            events.push(event);
        }
        send_all(&mut client, &mut server, now);
    }
    assert_eq!(
        merge_bodies(events),
        [
            MuxEvent::Headers {
                stream_id: open,
                payload: image_headers
            },
            MuxEvent::Data {
                stream_id: open,
                payload: vec![2; image]
            },
            MuxEvent::Headers {
                stream_id: open,
                payload: RESPONSE.to_vec()
            },
            MuxEvent::Data {
                stream_id: open,
                payload: vec![3; route_body]
            },
            MuxEvent::Fin { stream_id: open },
        ]
    );
}

#[test]
fn the_queued_bytes_of_a_stream_fall_as_its_frames_leave() {
    let now = Instant::now();
    let (mut client, mut server) = open_pair(now);
    let open = client
        .open_stream(REQUEST.to_vec(), MUX_FILE_INITIAL_CREDIT, true)
        .unwrap();
    assert_eq!(client.queued_send_len(open), REQUEST.len());
    send_all(&mut client, &mut server, now);
    assert_eq!(client.queued_send_len(open), 0);
    server.send_headers(open, RESPONSE.to_vec());
    server.send_data(open, vec![7; 100_000].into(), false);
    server.send_data(open, vec![8; 50_000].into(), true);
    let mut queued = server.queued_send_len(open);
    assert_eq!(queued, RESPONSE.len() + 150_000);
    let mut out = vec![0; MIN_WRITE_ROOM];
    let mut body = 0;
    while queued > 0 {
        let len = server.poll_write(&mut out);
        body += count_body(&client.feed_bytes(&out[..len], now).unwrap(), open);
        let left = server.queued_send_len(open);
        assert!(left < queued, "{left} bytes after {queued}");
        queued = left;
    }
    assert_eq!(body, 150_000);
    assert_eq!(server.queued_send_len(open + 1), 0);
}

#[test]
fn a_grant_counts_the_bytes_a_client_holds_against_the_cap_of_a_stream() {
    let now = Instant::now();
    let (mut client, mut server) = open_pair(now);
    let stream_id = client.open_stream(REQUEST.to_vec(), 1000, true).unwrap();
    send_all(&mut client, &mut server, now);
    server.send_headers(stream_id, RESPONSE.to_vec());
    server.send_data(stream_id, vec![6; 1000].into(), false);
    send_all(&mut server, &mut client, now);
    client.grant_credit(stream_id, MUX_MAX_RESP_STREAM_CREDIT);
    client.grant_credit(stream_id, 1);
    let mut buffer = [0; MIN_WRITE_ROOM];
    let len = client.poll_write(&mut buffer);
    assert_eq!(
        decode_frames(&buffer[..len]),
        [Frame {
            stream_id,
            kind: MUX_KIND_CREDIT,
            field: MUX_MAX_RESP_STREAM_CREDIT - 1000
        }]
    );
}

#[test]
fn a_server_reads_an_exchange_fed_five_bytes_at_a_time() {
    let now = Instant::now();
    let (mut client, mut server) = open_pair(now);
    let stream_id = client.open_stream(REQUEST.to_vec(), 1000, false).unwrap();
    client.send_data(stream_id, vec![8; 3000].into(), true);
    let mut buffer = [0; MIN_WRITE_ROOM];
    let len = client.poll_write(&mut buffer);
    let mut events = Vec::new();
    for chunk in buffer[..len].chunks(5) {
        events.extend(server.feed_bytes(chunk, now).unwrap());
    }
    assert_eq!(
        events,
        [
            MuxEvent::Headers {
                stream_id,
                payload: REQUEST.to_vec()
            },
            MuxEvent::Data {
                stream_id,
                payload: vec![8; 3000]
            },
            MuxEvent::Fin { stream_id },
        ]
    );
}

#[test]
fn an_opening_that_does_not_fit_leaves_whole_before_other_streams_on_the_next_write() {
    let now = Instant::now();
    let mut client = build_mux(MuxRole::Client, now);
    let mut buffer = [0; MIN_WRITE_ROOM];
    let upload = client.open_stream(REQUEST.to_vec(), 0, false).unwrap();
    client.poll_write(&mut buffer);
    client.grant_credit(upload, 100);
    let large = client
        .open_stream(vec![b'h'; MAX_REQUEST_HEADERS_BYTES as usize], 0, true)
        .unwrap();
    client.send_data(upload, vec![4; 60_000].into(), true);
    let writes: Vec<Vec<Frame>> = (0..2)
        .map(|_| {
            let len = client.poll_write(&mut buffer);
            decode_frames(&buffer[..len])
        })
        .collect();
    assert_eq!(
        writes,
        [
            vec![Frame {
                stream_id: upload,
                kind: MUX_KIND_CREDIT,
                field: 100
            }],
            vec![
                Frame {
                    stream_id: large,
                    kind: MUX_KIND_HEADERS,
                    field: MAX_REQUEST_HEADERS_BYTES
                },
                Frame {
                    stream_id: large,
                    kind: MUX_KIND_FIN,
                    field: 0
                },
            ],
        ]
    );
}

#[test]
fn a_client_returns_credit_at_once_when_its_stream_window_reaches_zero() {
    let now = Instant::now();
    let (mut client, mut server) = open_pair(now);
    let stream_id = client.open_stream(REQUEST.to_vec(), 1000, true).unwrap();
    send_all(&mut client, &mut server, now);
    server.send_headers(stream_id, RESPONSE.to_vec());
    server.send_data(stream_id, vec![6; 1000].into(), false);
    send_all(&mut server, &mut client, now);
    client.on_bytes_consumed(stream_id, 100, 1000, false, now);
    let mut buffer = [0; MIN_WRITE_ROOM];
    let len = client.poll_write(&mut buffer);
    assert_eq!(
        decode_frames(&buffer[..len]),
        [Frame {
            stream_id,
            kind: MUX_KIND_CREDIT,
            field: 100
        }]
    );
}

#[test]
fn a_reader_with_10_ms_or_more_between_its_steps_of_64_kib_grants_at_each_step() {
    let now = Instant::now();
    let (mut client, stream_id) = deliver_file_reply(now, now, 3 * MUX_MAX_DATA_PAYLOAD);
    for step in 1..=3 {
        let at = now + CREDIT_STEP_INTERVAL * step;
        client.on_bytes_consumed(
            stream_id,
            MUX_MAX_DATA_PAYLOAD,
            MUX_FILE_INITIAL_CREDIT,
            false,
            at,
        );
        assert_eq!(
            read_credits(&mut client, stream_id),
            [MUX_MAX_DATA_PAYLOAD],
            "step {step}"
        );
    }
}

#[test]
fn a_reader_that_consumes_steps_of_64_kib_inside_10_ms_grants_once_at_half_the_window() {
    let now = Instant::now();
    let (mut client, stream_id) = deliver_file_reply(now, now, 5 * MUX_MAX_DATA_PAYLOAD);
    for millis in [1, 2, 3, 4, 12] {
        let at = now + Duration::from_millis(millis);
        client.on_bytes_consumed(
            stream_id,
            MUX_MAX_DATA_PAYLOAD,
            MUX_FILE_INITIAL_CREDIT,
            false,
            at,
        );
        let expected: &[u32] = if millis == 4 {
            &[MUX_FILE_INITIAL_CREDIT / 2]
        } else {
            &[]
        };
        assert_eq!(
            read_credits(&mut client, stream_id),
            expected,
            "at {millis} ms"
        );
    }
}

#[test]
fn a_burst_under_half_the_window_inside_10_ms_and_one_byte_after_10_ms_grant_the_whole_amount_due()
{
    let now = Instant::now();
    let (mut client, stream_id) = deliver_file_reply(now, now, REPLY_BURST + 1);
    let burst_at = now + Duration::from_millis(1);
    client.on_bytes_consumed(
        stream_id,
        REPLY_BURST,
        MUX_FILE_INITIAL_CREDIT,
        false,
        burst_at,
    );
    assert!(read_credits(&mut client, stream_id).is_empty());
    let byte_at = now + CREDIT_STEP_INTERVAL;
    client.on_bytes_consumed(stream_id, 1, MUX_FILE_INITIAL_CREDIT, false, byte_at);
    assert_eq!(read_credits(&mut client, stream_id), [REPLY_BURST + 1]);
}

#[test]
fn a_reply_under_half_the_window_consumed_inside_10_ms_of_its_headers_queues_no_credit_also_after_an_idle_connection()
 {
    let now = Instant::now();
    for idle in [Duration::ZERO, Duration::from_secs(1)] {
        let replied_at = now + idle;
        let (mut client, stream_id) = deliver_file_reply(now, replied_at, REPLY_BURST);
        let at = replied_at + Duration::from_millis(5);
        client.on_bytes_consumed(stream_id, REPLY_BURST, MUX_FILE_INITIAL_CREDIT, false, at);
        assert!(
            read_credits(&mut client, stream_id).is_empty(),
            "idle for {idle:?}"
        );
    }
}

#[test]
fn a_server_grants_request_credit_at_half_of_its_stream_window() {
    let now = Instant::now();
    let (mut client, mut server) = open_pair(now);
    let half = MUX_INITIAL_REQ_STREAM_CREDIT / 2;
    let stream_id = client.open_stream(REQUEST.to_vec(), 0, false).unwrap();
    client.send_data(
        stream_id,
        vec![5; (half as usize) - REQUEST.len()].into(),
        false,
    );
    send_all(&mut client, &mut server, now);
    let mut buffer = [0; MIN_WRITE_ROOM];
    server.on_bytes_consumed(
        stream_id,
        half - 1,
        MUX_INITIAL_REQ_STREAM_CREDIT,
        false,
        now,
    );
    let len = server.poll_write(&mut buffer);
    assert!(
        decode_frames(&buffer[..len])
            .iter()
            .all(|frame| frame.stream_id != stream_id)
    );
    server.on_bytes_consumed(stream_id, 1, MUX_INITIAL_REQ_STREAM_CREDIT, false, now);
    let len = server.poll_write(&mut buffer);
    assert!(decode_frames(&buffer[..len]).contains(&Frame {
        stream_id,
        kind: MUX_KIND_CREDIT,
        field: half
    }));
}

// Catches a client that refuses the raised request credit of an honest server, which closes its connection on the
// first upload past 64 KiB, and a server that raises the credit of a stream it did not admit
#[test]
fn an_admitted_upload_takes_request_credit_up_to_its_cap_and_an_unmarked_stream_keeps_64_kib() {
    let now = Instant::now();
    let (mut client, mut server) = open_pair(now);
    let window = MUX_INITIAL_REQ_STREAM_CREDIT as usize;
    let admitted = client.open_stream(REQUEST.to_vec(), 0, false).unwrap();
    let body = vec![5; 1 << 20];
    client.send_data(admitted, body.into(), false);
    let parked = client.open_stream(REQUEST.to_vec(), 0, false).unwrap();
    client.send_data(parked, vec![6; 2 * window].into(), false);
    let events = send_all(&mut client, &mut server, now);
    let bodies = [admitted, parked].map(|stream_id| count_body(&events, stream_id));
    assert_eq!(bodies, [window - REQUEST.len(); 2]);

    server.skip_credit_pause(admitted);
    for stream_id in [admitted, parked] {
        let desired = MUX_MAX_REQ_STREAM_CREDIT + 1;
        server.on_bytes_consumed(stream_id, u32::MAX, desired, false, now);
    }
    let mut buffer = [0; MIN_WRITE_ROOM];
    let len = server.poll_write(&mut buffer);
    let mut credits: Vec<(u32, u32)> = (decode_frames(&buffer[..len]).iter())
        .filter(|frame| frame.kind == MUX_KIND_CREDIT && frame.stream_id != 0)
        .map(|frame| (frame.stream_id, frame.field))
        .collect();
    credits.sort_unstable();
    let mut expected = [
        (admitted, MUX_MAX_REQ_STREAM_CREDIT),
        (parked, MUX_INITIAL_REQ_STREAM_CREDIT),
    ];
    expected.sort_unstable();
    assert_eq!(credits, expected);
    client.feed_bytes(&buffer[..len], now).unwrap();
    let events = send_all(&mut client, &mut server, now);
    assert!(count_body(&events, admitted) > window);
    assert_eq!(count_body(&events, parked), window);
}

#[test]
fn twenty_thousand_streams_closed_every_way_return_all_the_credit_of_the_connection() {
    let now = Instant::now();
    let (mut client, mut server) = open_pair(now);
    let mut partial = [0; MIN_WRITE_ROOM];
    for i in 0..20_000 {
        match i % 3 {
            0 => {
                let stream_id = client.open_stream(REQUEST.to_vec(), 1001, true).unwrap();
                for event in send_all(&mut client, &mut server, now) {
                    if let MuxEvent::Headers { payload, .. } = event {
                        server.on_bytes_consumed(
                            stream_id,
                            payload.len() as u32,
                            MUX_INITIAL_REQ_STREAM_CREDIT,
                            false,
                            now,
                        );
                        server.send_headers(stream_id, RESPONSE.to_vec());
                        server.send_data(stream_id, vec![1; 100].into(), true);
                    }
                }
                for event in send_all(&mut server, &mut client, now) {
                    if let MuxEvent::Data { payload, .. } = event {
                        client.on_bytes_consumed(stream_id, payload.len() as u32, 1001, false, now);
                    }
                }
            }
            1 => {
                let stream_id = client.open_stream(REQUEST.to_vec(), 0, false).unwrap();
                client.send_data(stream_id, vec![2; 20_000].into(), false);
                let len = client.poll_write(&mut partial);
                server.feed_bytes(&partial[..len], now).unwrap();
                client.reset_send(stream_id, ERR_CANCELLED);
                client.stop_recv(stream_id, ERR_CANCELLED);
                let stops = send_all(&mut client, &mut server, now);
                reset_stopped_streams(&mut server, &stops);
                send_all(&mut server, &mut client, now);
            }
            _ => {
                let stream_id = client.open_stream(REQUEST.to_vec(), 1001, false).unwrap();
                client.send_data(stream_id, vec![3; 20_000].into(), true);
                let len = client.poll_write(&mut partial);
                server.feed_bytes(&partial[..len], now).unwrap();
                server.on_bytes_consumed(
                    stream_id,
                    REQUEST.len() as u32,
                    MUX_INITIAL_REQ_STREAM_CREDIT,
                    false,
                    now,
                );
                server.stop_recv(stream_id, ERR_BODY_IGNORED);
                server.send_headers(stream_id, RESPONSE.to_vec());
                server.send_data(stream_id, Bytes::new(), true);
                send_all(&mut client, &mut server, now);
                let stops = send_all(&mut server, &mut client, now);
                reset_stopped_streams(&mut client, &stops);
                send_all(&mut client, &mut server, now);
            }
        }
        assert_eq!(
            (client.streams.len(), server.streams.len()),
            (0, 0),
            "stream {i}"
        );
    }
    assert_eq!(client.conn_credit.send, server.conn_credit.recv);
    assert_eq!(
        server.conn_credit.recv + server.conn_credit.unreturned,
        TEST_CONN_WINDOW
    );
}

#[test]
fn a_hundred_and_twenty_eight_stalled_streams_stay_within_the_window_and_wake_in_order() {
    let now = Instant::now();
    let (mut client, mut server) = open_pair(now);
    let body = 60 * 1024;
    let streams: Vec<u32> = (0..MUX_MAX_STREAMS)
        .map(|_| {
            let stream_id = client.open_stream(REQUEST.to_vec(), 0, false).unwrap();
            client.send_data(stream_id, vec![4; body].into(), true);
            stream_id
        })
        .collect();
    assert_eq!(client.open_stream(REQUEST.to_vec(), 0, true), None);
    let events = send_all(&mut client, &mut server, now);
    let held: usize = events.iter().map(count_payload).sum();
    let window = TEST_CONN_WINDOW as usize;
    assert!(
        held <= window && held > window - MAX_REQUEST_HEADERS_BYTES as usize,
        "{held}"
    );

    let longest_waiting = events
        .iter()
        .rev()
        .find_map(|event| match event {
            MuxEvent::Data { stream_id, .. } => Some(*stream_id),
            _ => None,
        })
        .unwrap();
    let first = streams[0];
    server.on_bytes_consumed(first, u32::MAX, MUX_INITIAL_REQ_STREAM_CREDIT, false, now);
    send_all(&mut server, &mut client, now);
    let mut buffer = [0; MIN_WRITE_ROOM];
    let len = client.poll_write(&mut buffer);
    assert_eq!(decode_frames(&buffer[..len])[0].stream_id, longest_waiting);
    let woken = server.feed_bytes(&buffer[..len], now).unwrap();

    let mut received = vec![0usize; MUX_MAX_STREAMS + 1];
    let mut finished = 0;
    for event in events.iter().chain(&woken) {
        tally(event, &mut received, &mut finished);
    }
    loop {
        for &stream_id in &streams {
            server.on_bytes_consumed(
                stream_id,
                u32::MAX,
                MUX_INITIAL_REQ_STREAM_CREDIT,
                false,
                now,
            );
        }
        send_all(&mut server, &mut client, now);
        let events = send_all(&mut client, &mut server, now);
        if events.is_empty() {
            break;
        }
        for event in events {
            tally(&event, &mut received, &mut finished);
        }
    }
    assert_eq!(finished, MUX_MAX_STREAMS);
    assert!(
        received[1..]
            .iter()
            .all(|&bytes| bytes == REQUEST.len() + body)
    );
}

#[test]
fn the_owed_credit_leaves_once_arrivals_leave_the_window_under_one_headers() {
    let now = Instant::now();
    let (mut client, mut server) = open_pair(now);
    let consumed = client.open_stream(REQUEST.to_vec(), 0, false).unwrap();
    client.send_data(consumed, vec![1; 61_440].into(), true);
    send_all(&mut client, &mut server, now);
    server.on_bytes_consumed(
        consumed,
        u32::MAX,
        MUX_INITIAL_REQ_STREAM_CREDIT,
        false,
        now,
    );
    for _ in 0..7 {
        let unread = client.open_stream(REQUEST.to_vec(), 0, false).unwrap();
        client.send_data(unread, vec![2; 65_472].into(), false);
    }
    send_all(&mut client, &mut server, now);
    let large = client
        .open_stream(vec![b'h'; LARGE_HEADERS_LEN], 0, true)
        .unwrap();
    assert!(client.conn_credit.send < LARGE_HEADERS_LEN as u32);
    send_all(&mut server, &mut client, now);
    let events = send_all(&mut client, &mut server, now);
    assert!(
        events.iter().any(
            |event| matches!(event, MuxEvent::Headers { stream_id, .. } if *stream_id == large)
        )
    );
}

#[test]
fn a_waiting_opening_takes_the_returned_credit_before_the_data_of_an_upload() {
    let now = Instant::now();
    let mut waiting = WaitingOpening::new(now);
    let mut steps = 0;
    let mut upload_bytes = 0;
    while steps < 10 {
        steps += 1;
        let events = waiting.return_upload_credit(1000, now);
        upload_bytes += count_body(&events, waiting.upload);
        let is_opened = events.iter().any(
            |event| matches!(event, MuxEvent::Headers { stream_id, .. } if *stream_id == waiting.request),
        );
        if is_opened {
            break;
        }
    }
    assert_eq!((steps, upload_bytes), (5, 0));
}

#[test]
fn an_upload_held_back_for_a_cancelled_opening_resumes_with_its_credit() {
    let now = Instant::now();
    let mut waiting = WaitingOpening::new(now);
    for _ in 0..2 {
        waiting.return_upload_credit(1000, now);
    }
    waiting.client.reset_send(waiting.request, ERR_CANCELLED);
    let events = send_all(&mut waiting.client, &mut waiting.server, now);
    assert_eq!(count_body(&events, waiting.upload), 2000);
}

#[test]
fn a_frame_past_the_rules_of_the_mux_fails_the_connection() {
    let now = Instant::now();
    let open = build_frame_bytes(1, MUX_KIND_HEADERS, REQUEST.len() as u32, &REQUEST);
    let rows: [(&str, Vec<u8>); 14] = [
        (
            "a stream credit past 16 MiB and one byte",
            [
                open.clone(),
                build_frame_bytes(1, MUX_KIND_CREDIT, MUX_MAX_RESP_STREAM_CREDIT, &[]),
                build_frame_bytes(1, MUX_KIND_CREDIT, 1, &[]),
            ]
            .concat(),
        ),
        (
            "a credit of 0",
            [open.clone(), build_frame_bytes(1, MUX_KIND_CREDIT, 0, &[])].concat(),
        ),
        (
            "a client credit on stream 0",
            build_frame_bytes(0, MUX_KIND_CREDIT, 100, &[]),
        ),
        (
            "a FIN with a value",
            [open.clone(), build_frame_bytes(1, MUX_KIND_FIN, 1, &[])].concat(),
        ),
        (
            "a PING with a value",
            build_frame_bytes(0, MUX_KIND_PING, 1, &[]),
        ),
        (
            "a PONG with a value",
            build_frame_bytes(0, MUX_KIND_PONG, 1, &[]),
        ),
        (
            "a PING on a stream",
            [open.clone(), build_frame_bytes(1, MUX_KIND_PING, 0, &[])].concat(),
        ),
        ("an unknown kind", build_frame_bytes(1, 8, 0, &[])),
        (
            "a RESET on stream 0",
            build_frame_bytes(0, MUX_KIND_RESET, ERR_CANCELLED, &[]),
        ),
        (
            "HEADERS past 8272 bytes",
            build_frame_bytes(1, MUX_KIND_HEADERS, MAX_REQUEST_HEADERS_BYTES + 1, &[]),
        ),
        (
            "a DATA length past 65536 bytes",
            build_frame_bytes(1, MUX_KIND_DATA, MUX_MAX_DATA_PAYLOAD + 1, &[]),
        ),
        (
            "DATA past the connection credit",
            [
                build_requests(8, 1, 65_534),
                build_frame_bytes(9, MUX_KIND_HEADERS, 1, &[0]),
                build_frame_bytes(9, MUX_KIND_DATA, 8, &[0; 8]),
            ]
            .concat(),
        ),
        (
            "HEADERS past the connection credit",
            build_requests(64, MAX_REQUEST_HEADERS_BYTES as usize, 0),
        ),
        (
            "a stream that skips back",
            [
                build_frame_bytes(2, MUX_KIND_HEADERS, 1, &[0]),
                build_frame_bytes(1, MUX_KIND_HEADERS, 1, &[0]),
            ]
            .concat(),
        ),
    ];
    for (name, bytes) in rows {
        let mut server = build_mux(MuxRole::Server, now);
        assert!(
            matches!(server.feed_bytes(&bytes, now), Err(MuxError::Protocol(_))),
            "{name}"
        );
    }

    for (name, late) in [
        (
            "DATA after close",
            build_frame_bytes(1, MUX_KIND_DATA, 1, &[0]),
        ),
        ("HEADERS after close", open.clone()),
        (
            "FIN after close",
            build_frame_bytes(1, MUX_KIND_FIN, 0, &[]),
        ),
    ] {
        let mut server = build_server_with_closed_stream(now);
        assert!(
            matches!(server.feed_bytes(&late, now), Err(MuxError::Protocol(_))),
            "{name}"
        );
    }

    let stream_id = 1;
    let response = build_frame_bytes(stream_id, MUX_KIND_HEADERS, 12, &RESPONSE);
    for (name, is_stopped, bytes) in [
        (
            "DATA before HEADERS",
            false,
            build_frame_bytes(stream_id, MUX_KIND_DATA, 1, &[0]),
        ),
        (
            "DATA past the stream credit",
            false,
            [
                response.clone(),
                build_frame_bytes(stream_id, MUX_KIND_DATA, 11, &[0; 11]),
            ]
            .concat(),
        ),
        (
            "DATA on a stream stopped before its opening",
            true,
            [
                response.clone(),
                build_frame_bytes(stream_id, MUX_KIND_DATA, 1, &[0]),
            ]
            .concat(),
        ),
        (
            "a FIN before HEADERS on a stream stopped before its opening",
            true,
            build_frame_bytes(stream_id, MUX_KIND_FIN, 0, &[]),
        ),
        ("a third response HEADERS", false, response.repeat(3)),
        (
            "a response HEADERS past 72 bytes",
            false,
            build_frame_bytes(stream_id, MUX_KIND_HEADERS, 73, &[0; 73]),
        ),
        (
            "a frame on a stream the client did not open",
            false,
            build_frame_bytes(stream_id + 1, MUX_KIND_RESET, 1, &[]),
        ),
        (
            "a request CREDIT past the window of an admitted body",
            false,
            build_frame_bytes(
                stream_id,
                MUX_KIND_CREDIT,
                MUX_MAX_REQ_STREAM_CREDIT - (MUX_INITIAL_REQ_STREAM_CREDIT - REQUEST.len() as u32)
                    + 1,
                &[],
            ),
        ),
    ] {
        let mut client = build_mux(MuxRole::Client, now);
        assert_eq!(
            client.open_stream(REQUEST.to_vec(), 10, false),
            Some(stream_id)
        );
        if is_stopped {
            client.stop_recv(stream_id, ERR_CANCELLED);
        }
        client.poll_write(&mut [0; MIN_WRITE_ROOM]);
        assert!(
            matches!(client.feed_bytes(&bytes, now), Err(MuxError::Protocol(_))),
            "{name}"
        );
    }
}

#[test]
fn a_stop_keeps_the_slot_of_a_stream_while_the_server_app_holds_it() {
    let now = Instant::now();
    let mut server = build_mux(MuxRole::Server, now);
    let held: Vec<u8> = (1..=MUX_MAX_STREAMS as u32)
        .flat_map(build_stopped_request)
        .collect();
    let events = server.feed_bytes(&held, now).unwrap();
    let stops = events
        .iter()
        .filter(|event| matches!(event, MuxEvent::Stopped { .. }))
        .count();
    assert_eq!(stops, MUX_MAX_STREAMS);
    let past_the_cap = build_stopped_request(MUX_MAX_STREAMS as u32 + 1);
    assert!(matches!(
        server.feed_bytes(&past_the_cap, now),
        Err(MuxError::Protocol(_))
    ));
}

#[test]
fn a_peer_that_does_not_read_fails_once_the_control_frames_pass_their_cap() {
    let now = Instant::now();
    let mut server = build_mux(MuxRole::Server, now);
    let mut result = Ok(Vec::new());
    for stream_id in 1..=4 * MAX_CONTROL_FRAMES as u32 {
        result = server.feed_bytes(&build_stopped_request(stream_id), now);
        let Ok(events) = &result else {
            break;
        };
        reset_stopped_streams(&mut server, events);
    }
    assert!(matches!(result, Err(MuxError::Protocol(_))));
    assert!(server.control.len() <= MAX_CONTROL_FRAMES + 1);
}

#[test]
fn a_window_under_one_headers_returns_the_dropped_bytes_in_one_credit() {
    let now = Instant::now();
    let mut server = build_mux(MuxRole::Server, now);
    let opened = [
        build_requests(8, 1, 65_534),
        build_frame_bytes(9, MUX_KIND_HEADERS, 1, &[0]),
    ]
    .concat();
    server.feed_bytes(&opened, now).unwrap();
    server.stop_recv(9, ERR_BODY_IGNORED);
    let dropped = build_frame_bytes(9, MUX_KIND_DATA, 1, &[0]).repeat(65_000);
    assert_eq!(server.feed_bytes(&dropped, now), Ok(Vec::new()));
    let mut buffer = [0; MIN_WRITE_ROOM];
    let len = server.poll_write(&mut buffer);
    assert_eq!(
        decode_frames(&buffer[..len]),
        [
            Frame {
                stream_id: 0,
                kind: MUX_KIND_CREDIT,
                field: 65_001
            },
            Frame {
                stream_id: 9,
                kind: MUX_KIND_STOP,
                field: ERR_BODY_IGNORED
            }
        ]
    );
}

#[test]
fn a_paused_server_returns_the_credit_of_reserved_and_dropped_bytes_and_keeps_the_heads_parked() {
    let now = Instant::now();
    let mut server = build_mux(MuxRole::Server, now);
    let (reserved, head, dropped) = (1, 2, 3);
    server
        .feed_bytes(&build_requests(3, REQUEST.len(), 0), now)
        .unwrap();
    server.set_credit_paused(true);
    for stream_id in [reserved, head] {
        server.on_bytes_consumed(
            stream_id,
            u32::MAX,
            MUX_INITIAL_REQ_STREAM_CREDIT,
            false,
            now,
        );
    }
    server.skip_credit_pause(reserved);
    server.stop_recv(dropped, ERR_BODY_IGNORED);
    let body = [
        build_frame_bytes(reserved, MUX_KIND_DATA, 40_000, &[1; 40_000]),
        build_frame_bytes(dropped, MUX_KIND_DATA, 500, &[3; 500]),
    ]
    .concat();
    let events = server.feed_bytes(&body, now).unwrap();
    assert_eq!(count_body(&events, reserved), 40_000);
    server.on_bytes_consumed(reserved, 40_000, MUX_INITIAL_REQ_STREAM_CREDIT, false, now);
    assert_eq!(count_conn_credit(&server), TEST_CONN_WINDOW);
    assert_eq!(server.conn_credit.unreturned, 2 * REQUEST.len() as u32);

    let mut buffer = [0; MIN_WRITE_ROOM];
    let len = server.poll_write(&mut buffer);
    let frames = decode_frames(&buffer[..len]);
    let credits: Vec<(u32, u32)> = frames
        .iter()
        .filter(|frame| frame.kind == MUX_KIND_CREDIT)
        .map(|frame| (frame.stream_id, frame.field))
        .collect();
    assert_eq!(
        credits,
        [
            (0, 40_000 + REQUEST.len() as u32 + 500),
            (reserved, 40_000 + REQUEST.len() as u32)
        ]
    );
}

#[test]
fn crossing_frames_on_a_closed_stream_pass() {
    let now = Instant::now();
    let mut server = build_server_with_closed_stream(now);
    let crossing = [
        build_frame_bytes(1, MUX_KIND_CREDIT, 5, &[]),
        build_frame_bytes(1, MUX_KIND_STOP, ERR_CANCELLED, &[]),
        build_frame_bytes(1, MUX_KIND_RESET, ERR_CANCELLED, &[]),
    ]
    .concat();
    assert_eq!(server.feed_bytes(&crossing, now), Ok(Vec::new()));
}

#[test]
fn a_credit_flood_on_a_finished_send_half_leaves_the_stream_and_the_wire_unchanged() {
    let now = Instant::now();
    let mut client = build_mux(MuxRole::Client, now);
    let stream_id = client.open_stream(REQUEST.to_vec(), 10, true).unwrap();
    client.poll_write(&mut [0; MIN_WRITE_ROOM]);
    let credit = client.streams[&stream_id].send_credit;
    let flood = build_frame_bytes(stream_id, MUX_KIND_CREDIT, 1, &[]).repeat(CREDIT_FLOOD_FRAMES);
    assert_eq!(client.feed_bytes(&flood, now), Ok(Vec::new()));
    assert_eq!(client.streams[&stream_id].send_credit, credit);
    assert_eq!(client.poll_write(&mut [0; MIN_WRITE_ROOM]), 0);
}

#[test]
fn a_stop_drops_the_unsent_bytes_and_the_reset_leaves_when_the_app_sends_it() {
    let now = Instant::now();
    let (mut client, mut server) = open_pair(now);
    let stream_id = client
        .open_stream(REQUEST.to_vec(), 1_000_000, true)
        .unwrap();
    send_all(&mut client, &mut server, now);
    server.send_headers(stream_id, RESPONSE.to_vec());
    server.send_data(stream_id, vec![5; 500_000].into(), true);
    let stop = build_frame_bytes(stream_id, MUX_KIND_STOP, ERR_CANCELLED, &[]);
    assert_eq!(
        server.feed_bytes(&stop, now),
        Ok(vec![MuxEvent::Stopped {
            stream_id,
            code: ERR_CANCELLED
        }])
    );
    let mut buffer = vec![0; 1 << 20];
    assert_eq!(server.poll_write(&mut buffer), 0);
    server.reset_send(stream_id, ERR_CANCELLED);
    let len = server.poll_write(&mut buffer);
    assert_eq!(
        decode_frames(&buffer[..len]),
        [Frame {
            stream_id,
            kind: MUX_KIND_RESET,
            field: ERR_CANCELLED
        }]
    );
}

#[test]
fn a_stream_stopped_before_its_response_drops_the_data_the_app_sends() {
    let now = Instant::now();
    let mut server = build_mux(MuxRole::Server, now);
    server.feed_bytes(&build_stopped_request(1), now).unwrap();
    server.send_headers(1, RESPONSE.to_vec());
    server.send_data(1, vec![5; 100].into(), true);
    assert_eq!(server.poll_write(&mut [0; MIN_WRITE_ROOM]), 0);
}

#[test]
fn a_thousand_pings_get_one_pong() {
    let now = Instant::now();
    let mut server = build_mux(MuxRole::Server, now);
    let pings = build_frame_bytes(0, MUX_KIND_PING, 0, &[]).repeat(1000);
    server.feed_bytes(&pings, now).unwrap();
    let mut buffer = [0; MIN_WRITE_ROOM];
    let len = server.poll_write(&mut buffer);
    assert_eq!(
        decode_frames(&buffer[..len]),
        [Frame {
            stream_id: 0,
            kind: MUX_KIND_PONG,
            field: 0
        }]
    );
}

#[test]
fn control_frames_go_first_and_streams_take_turns() {
    let now = Instant::now();
    let (mut client, mut server) = open_pair(now);
    let first = client
        .open_stream(REQUEST.to_vec(), 64 * 1024, false)
        .unwrap();
    let second = client
        .open_stream(REQUEST.to_vec(), 64 * 1024, false)
        .unwrap();
    send_all(&mut client, &mut server, now);
    for stream_id in [first, second] {
        server.send_headers(stream_id, RESPONSE.to_vec());
        server.send_data(stream_id, vec![6; 64 * 1024].into(), false);
    }
    server
        .feed_bytes(&build_frame_bytes(0, MUX_KIND_PING, 0, &[]), now)
        .unwrap();
    server.on_bytes_consumed(
        first,
        REQUEST.len() as u32,
        MUX_INITIAL_REQ_STREAM_CREDIT,
        true,
        now,
    );
    let mut buffer = vec![0; 256 * 1024];
    let len = server.poll_write(&mut buffer);
    let frames = decode_frames(&buffer[..len]);
    assert_eq!(
        frames[0],
        Frame {
            stream_id: 0,
            kind: MUX_KIND_PONG,
            field: 0
        }
    );
    assert_eq!(
        frames[1],
        Frame {
            stream_id: first,
            kind: MUX_KIND_CREDIT,
            field: REQUEST.len() as u32
        }
    );
    let turns: Vec<u32> = frames[2..]
        .iter()
        .filter(|frame| frame.kind == MUX_KIND_DATA)
        .map(|frame| frame.stream_id)
        .collect();
    assert_eq!(turns[..4], [first, second, first, second]);
    let mut turn = (0, 0);
    for frame in &frames[2..] {
        let size = FRAME_HEADER_SIZE + frame.field as usize;
        turn = if frame.stream_id == turn.0 {
            (turn.0, turn.1 + size)
        } else {
            (frame.stream_id, size)
        };
        assert!(
            turn.1 <= MUX_WRITE_SLICE_BYTES,
            "a turn of stream {} wrote {} bytes",
            turn.0,
            turn.1
        );
    }
}

#[test]
fn the_keep_alive_and_the_idle_timers_follow_activity() {
    let now = Instant::now();
    let mut mux = build_mux(MuxRole::Client, now);
    let mut buffer = [0; MIN_WRITE_ROOM];
    mux.set_keep_alive(true, now);
    mux.handle_timeout(now + KEEP_ALIVE_INTERVAL - Duration::from_millis(1))
        .unwrap();
    assert_eq!(mux.poll_write(&mut buffer), 0);
    mux.feed_bytes(
        &build_frame_bytes(0, MUX_KIND_PONG, 0, &[]),
        now + Duration::from_secs(20),
    )
    .unwrap();
    mux.handle_timeout(now + KEEP_ALIVE_INTERVAL).unwrap();
    let len = mux.poll_write(&mut buffer);
    assert_eq!(
        decode_frames(&buffer[..len]),
        [Frame {
            stream_id: 0,
            kind: MUX_KIND_PING,
            field: 0
        }]
    );
    mux.set_keep_alive(false, now + KEEP_ALIVE_INTERVAL);
    mux.handle_timeout(now + 2 * KEEP_ALIVE_INTERVAL).unwrap();
    assert_eq!(mux.poll_write(&mut buffer), 0);
    let last_heard = now + Duration::from_secs(20);
    assert_eq!(mux.poll_timeout(), Some(last_heard + IDLE_TIMEOUT));
    assert_eq!(
        mux.handle_timeout(last_heard + IDLE_TIMEOUT),
        Err(MuxError::IdleTimeout)
    );
}

// Catches a stream stalled on its credit for `IDLE_TIMEOUT` that fails the whole connection, or that stays open past it
#[test]
fn a_stream_stalled_for_the_idle_timeout_is_reset_busy_and_the_other_streams_go_on() {
    let start = Instant::now();
    let (mut client, mut server) = open_pair(start);
    let stalled = client.open_stream(REQUEST.to_vec(), 0, true).unwrap();
    send_all(&mut client, &mut server, start);
    server.send_headers(stalled, RESPONSE.to_vec());
    server.send_data(stalled, vec![6; 1000].into(), true);
    send_all(&mut server, &mut client, start);
    assert_eq!(server.poll_timeout(), Some(start + IDLE_TIMEOUT));

    let later = start + IDLE_TIMEOUT / 2;
    let next = client
        .open_stream(REQUEST.to_vec(), MUX_FILE_INITIAL_CREDIT, true)
        .unwrap();
    send_all(&mut client, &mut server, later);
    let before = start + IDLE_TIMEOUT - Duration::from_millis(1);
    assert_eq!(server.handle_timeout(before), Ok(false));
    assert!(server.streams.contains_key(&stalled));

    assert_eq!(server.handle_timeout(start + IDLE_TIMEOUT), Ok(true));
    assert_eq!(server.reset_sends(), [stalled]);
    assert!(!server.streams.contains_key(&stalled));
    server.send_headers(next, RESPONSE.to_vec());
    server.send_data(next, vec![7; 1000].into(), true);
    let events = send_all(&mut server, &mut client, start + IDLE_TIMEOUT);
    assert!(events.contains(&MuxEvent::Reset {
        stream_id: stalled,
        code: ERR_BUSY
    }));
    assert_eq!(count_body(&events, next), 1000);
    assert!(events.contains(&MuxEvent::Fin { stream_id: next }));
    assert_eq!(server.active_streams(), 0);
}

struct WaitingOpening {
    client: TcpMux,
    server: TcpMux,
    upload: u32,
    request: u32,
}

impl WaitingOpening {
    fn new(now: Instant) -> Self {
        let (mut client, mut server) = open_pair(now);
        for _ in 0..7 {
            let filler = client.open_stream(REQUEST.to_vec(), 0, false).unwrap();
            client.send_data(filler, vec![4; 65_472].into(), false);
        }
        let upload = client.open_stream(REQUEST.to_vec(), 0, false).unwrap();
        client.send_data(upload, vec![5; 1_000_000].into(), true);
        send_all(&mut client, &mut server, now);
        let request = client
            .open_stream(vec![b'h'; LARGE_HEADERS_LEN], 0, true)
            .unwrap();
        assert_eq!(client.poll_write(&mut [0; MIN_WRITE_ROOM]), 0);
        Self {
            client,
            server,
            upload,
            request,
        }
    }

    fn return_upload_credit(&mut self, count: u32, now: Instant) -> Vec<MuxEvent> {
        self.server
            .on_bytes_consumed(self.upload, count, MUX_INITIAL_REQ_STREAM_CREDIT, true, now);
        send_all(&mut self.server, &mut self.client, now);
        send_all(&mut self.client, &mut self.server, now)
    }
}

/// A client with a stream at the window of a file on a connection opened at `connected_at`, which reads the `HEADERS`
/// and the `len` bytes of its reply at `replied_at`.
fn deliver_file_reply(connected_at: Instant, replied_at: Instant, len: u32) -> (TcpMux, u32) {
    let (mut client, mut server) = open_pair(connected_at);
    let stream_id = client
        .open_stream(REQUEST.to_vec(), MUX_FILE_INITIAL_CREDIT, true)
        .unwrap();
    send_all(&mut client, &mut server, replied_at);
    server.send_headers(stream_id, RESPONSE.to_vec());
    server.send_data(stream_id, vec![6; len as usize].into(), false);
    send_all(&mut server, &mut client, replied_at);
    (client, stream_id)
}

/// The stream credit the client writes for `stream_id`.
fn read_credits(client: &mut TcpMux, stream_id: u32) -> Vec<u32> {
    let mut buffer = [0; MIN_WRITE_ROOM];
    let len = client.poll_write(&mut buffer);
    decode_frames(&buffer[..len])
        .into_iter()
        .filter(|frame| frame.stream_id == stream_id && frame.kind == MUX_KIND_CREDIT)
        .map(|frame| frame.field)
        .collect()
}

fn open_pair(now: Instant) -> (TcpMux, TcpMux) {
    (
        build_mux(MuxRole::Client, now),
        build_mux(MuxRole::Server, now),
    )
}

fn build_mux(role: MuxRole, now: Instant) -> TcpMux {
    TcpMux::with_small_conn_window(role, now, TEST_CONN_WINDOW)
}

fn send_all(from: &mut TcpMux, to: &mut TcpMux, now: Instant) -> Vec<MuxEvent> {
    let mut buffer = vec![0; 64 * 1024];
    let mut events = Vec::new();
    loop {
        let len = from.poll_write(&mut buffer);
        if len == 0 {
            return events;
        }
        events.extend(to.feed_bytes(&buffer[..len], now).unwrap());
        for mux in [&*from, &*to] {
            if mux.role == MuxRole::Server {
                assert_eq!(count_conn_credit(mux), TEST_CONN_WINDOW);
            }
        }
    }
}

/// Adds up the request credit a server holds, which stays at the window of the connection after every event.
fn count_conn_credit(server: &TcpMux) -> u32 {
    let unconsumed: u32 = server
        .streams
        .values()
        .map(|stream| stream.recv_unconsumed)
        .sum();
    server.conn_credit.recv + server.conn_credit.unreturned + unconsumed
}

fn reset_stopped_streams(mux: &mut TcpMux, events: &[MuxEvent]) {
    for event in events {
        if let MuxEvent::Stopped { stream_id, code } = event {
            mux.reset_send(*stream_id, *code);
        }
    }
}

fn build_server_with_closed_stream(now: Instant) -> TcpMux {
    let mut server = build_mux(MuxRole::Server, now);
    let request = [
        build_frame_bytes(1, MUX_KIND_HEADERS, REQUEST.len() as u32, &REQUEST),
        build_frame_bytes(1, MUX_KIND_FIN, 0, &[]),
    ]
    .concat();
    server.feed_bytes(&request, now).unwrap();
    server.send_headers(1, RESPONSE.to_vec());
    server.send_data(1, Bytes::new(), true);
    server.poll_write(&mut [0; MIN_WRITE_ROOM]);
    assert!(server.streams.is_empty());
    server
}

fn build_stopped_request(stream_id: u32) -> Vec<u8> {
    [
        build_frame_bytes(stream_id, MUX_KIND_HEADERS, REQUEST.len() as u32, &REQUEST),
        build_frame_bytes(stream_id, MUX_KIND_STOP, ERR_CANCELLED, &[]),
        build_frame_bytes(stream_id, MUX_KIND_FIN, 0, &[]),
    ]
    .concat()
}

fn build_requests(count: u32, headers_len: usize, data_len: usize) -> Vec<u8> {
    let mut bytes = Vec::new();
    for stream_id in 1..=count {
        let headers = vec![0; headers_len];
        bytes.extend(build_frame_bytes(
            stream_id,
            MUX_KIND_HEADERS,
            headers_len as u32,
            &headers,
        ));
        if data_len > 0 {
            let data = vec![0; data_len];
            bytes.extend(build_frame_bytes(
                stream_id,
                MUX_KIND_DATA,
                data_len as u32,
                &data,
            ));
        }
    }
    bytes
}

fn build_frame_bytes(stream_id: u32, kind: u8, field: u32, payload: &[u8]) -> Vec<u8> {
    let header = MuxFrameHeader::new(stream_id, kind, field).unwrap();
    [&header.to_le_bytes()[..], payload].concat()
}

fn decode_frames(mut bytes: &[u8]) -> Vec<Frame> {
    let mut frames = Vec::new();
    while let Some((header, rest)) = bytes.split_first_chunk::<FRAME_HEADER_SIZE>() {
        let header = MuxFrameHeader::from_le_bytes(header);
        let payload = if matches!(header.kind(), MUX_KIND_DATA | MUX_KIND_HEADERS) {
            header.field() as usize
        } else {
            0
        };
        frames.push(Frame {
            stream_id: header.stream_id,
            kind: header.kind(),
            field: header.field(),
        });
        bytes = &rest[payload..];
    }
    frames
}

fn count_body(events: &[MuxEvent], stream_id: u32) -> usize {
    events
        .iter()
        .map(|event| match event {
            MuxEvent::Data {
                stream_id: id,
                payload,
            } if *id == stream_id => payload.len(),
            _ => 0,
        })
        .sum()
}

fn merge_bodies(events: Vec<MuxEvent>) -> Vec<MuxEvent> {
    let mut merged: Vec<MuxEvent> = Vec::new();
    for event in events {
        if let MuxEvent::Data { payload, .. } = &event
            && let Some(MuxEvent::Data { payload: body, .. }) = merged.last_mut()
        {
            body.extend_from_slice(payload);
            continue;
        }
        merged.push(event);
    }
    merged
}

fn count_payload(event: &MuxEvent) -> usize {
    match event {
        MuxEvent::Headers { payload, .. } | MuxEvent::Data { payload, .. } => payload.len(),
        _ => 0,
    }
}

fn tally(event: &MuxEvent, received: &mut [usize], finished: &mut usize) {
    match event {
        MuxEvent::Headers { stream_id, payload } | MuxEvent::Data { stream_id, payload } => {
            received[*stream_id as usize] += payload.len();
        }
        MuxEvent::Fin { .. } => *finished += 1,
        _ => {}
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Frame {
    stream_id: u32,
    kind: u8,
    field: u32,
}
