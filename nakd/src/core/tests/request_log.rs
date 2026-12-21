use std::time::Duration;

use nak_abi::wire::ERR_CANCELLED;

use super::hostile::{drain_server_flight, feed_client_packets, receive_client_flight, send_client_flight};
use super::*;
use crate::router::Reply as RouteReply;

/// Past the delay a client puts on the acknowledgement of its last packet.
const ACK_DELAY: Duration = Duration::from_millis(100);

// Catches a reply that ends without a line or with another end, a stop that waits for its handler, and an
// acknowledgement or a stop that the close of the same batch turns into `lost`
#[test]
fn quic_request_log_records_the_end_of_each_request_and_the_one_in_the_batch_of_a_close() {
    let router = Router::new().query("/q", |_| Ok(RouteReply::text("q")));
    let mut harness = Harness::with_router(ServerLimits::default(), router);
    let log = harness.start_request_log();
    let config = build_client_quic_config(None, Arc::new(SystemClock), Arc::default()).unwrap();
    let query = build_request(WIRE_OP_QUERY, b"", b"/q", b"", 0);
    let stop = |client: &mut QuicClient, stream| {
        let code = VarInt::from_u32(ERR_CANCELLED);
        client.connection.recv_stream(stream).stop(code).unwrap();
    };
    let mut client = harness.connect_quic(config.clone());
    let Reply::Bytes(image) = harness.ask_quic(&mut client, &build_open(b"/", 0)) else {
        panic!("the app opens");
    };
    harness.now += ACK_DELAY;
    client.connection.handle_timeout(harness.now);
    harness.pump_quic(&mut client);

    harness.hold_jobs = true;
    let stream = client.write(&query, true);
    harness.pump_quic(&mut client);
    let Some(Job::Router(job)) = harness.core.poll_job() else {
        panic!("a router job");
    };
    let started = job.start().unwrap();
    stop(&mut client, stream);
    harness.pump_quic(&mut client);
    client.write(&query, true);
    harness.pump_quic(&mut client);
    client.connection.close(harness.now, VarInt::from_u32(0), Bytes::new());
    harness.pump_quic(&mut client);
    drop(started);

    let mut client = harness.connect_quic(config.clone());
    client.write(&build_request(WIRE_OP_QUERY, b"gone", b"/q", b"", 0), true);
    send_client_flight(&mut harness.core, &mut client, harness.now);
    let reply = drain_server_flight(&mut harness.core, harness.now);
    feed_client_packets(&mut client, &reply, harness.now);
    client.connection.close(harness.now, VarInt::from_u32(0), Bytes::new());
    assert_eq!(send_client_flight(&mut harness.core, &mut client, harness.now), 1);

    let mut client = harness.connect_quic(config);
    let stream = client.write(&query, true);
    harness.pump_quic(&mut client);
    stop(&mut client, stream);
    receive_client_flight(&mut harness.core, &mut client, harness.now);
    client.connection.close(harness.now, VarInt::from_u32(0), Bytes::new());
    receive_client_flight(&mut harness.core, &mut client, harness.now);
    harness.core.drive_received(harness.now);

    let len = image.len() - FLIGHT1_RESPONSE_BYTES;
    let ends = [
        format!("OPEN_APP app=/ result=ok bytes={len}"),
        "QUERY app=/ result=cancelled bytes=0".to_owned(),
        "QUERY app=/ result=lost bytes=0".to_owned(),
        "QUERY app=gone result=not_found bytes=0".to_owned(),
        "QUERY app=/ result=cancelled bytes=0".to_owned(),
    ];
    let lines = ends.map(|end| format!("<6>[nakd] request ip=127.0.0.1 via=quic early=no op={end}"));
    assert_eq!(harness.read_request_lines(log), lines);
}
