use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use bytes::Bytes;

use nak_abi::queue::{
    CQE_0RTT_USED, CQE_DEGRADED, CQE_OUTCOME_APP_ERROR, CQE_OUTCOME_OK,
    CQE_OUTCOME_TRANSPORT_ERROR, CQE_UTF8, SQE_DROP_ERROR_BODY, SQE_QUIC_ONLY,
};
use nak_abi::wire::{
    CONTENT_BYTES, CONTENT_UTF8, TRANSPORT_ERR_CONNECT_FAILED, TRANSPORT_ERR_OVERSIZED,
    WIRE_OP_ACTION, WIRE_OP_QUERY,
};
use nakd::{AppError, Reply, Router, ServerLimits};

use super::*;

const TEXT: &str = "h\u{e9}llo";
const CALL_TIMEOUT: Duration = Duration::from_secs(10);

// Catches a body, a code or a content type of the server lost on a transport, an answer past the buffer that lands, an answer
// the guest asked to drop that lands, a `CQE_UTF8` that does not follow the bytes, and a TCP call without `CQE_DEGRADED`
#[test]
fn a_query_and_an_action_return_their_body_content_type_and_code_on_each_transport() {
    let image = counted_loop_image(1);
    let folder = create_folder("calls", &[("index.nak", &image)]);
    let router = Router::new()
        .query("/items", |_| Ok(Reply::text(TEXT).with_code(201)))
        .query("/fail", |_| {
            Err(AppError::new(404).with_body(CONTENT_UTF8, "missing"))
        })
        .action("/save", |request| Ok(Reply::bytes(request.body().clone())));
    let server =
        LocalServer::start_with_router(&folder.path, &TEST_KEY, ServerLimits::default(), router);
    let remote = server.parse_link("/");
    for transports in [Transports::QUIC_ONLY, Transports::TCP_ONLY] {
        let degraded = if transports.tcp { CQE_DEGRADED } else { 0 };
        let (net, loads) = connect_client(transports);
        let call = |request: CallRequest| {
            net.call(&remote, None, request, 1);
            let (_, payload) = wait_for_result(&loads);
            let LoadPayload::Call(result) = payload else {
                panic!("a call ends with the result of a call");
            };
            result
        };
        let text = call(build_call(WIRE_OP_QUERY, "/items", 64));
        assert_eq!(
            (
                text.outcome,
                text.code,
                text.content_type,
                text.flags,
                text.body.as_slice()
            ),
            (
                CQE_OUTCOME_OK,
                201,
                CONTENT_UTF8,
                CQE_UTF8 | degraded,
                TEXT.as_bytes()
            )
        );
        let exact = call(build_call(WIRE_OP_QUERY, "/items", TEXT.len() as u32));
        assert_eq!(exact.body, TEXT.as_bytes());
        let short = call(build_call(WIRE_OP_QUERY, "/items", TEXT.len() as u32 - 1));
        assert_eq!(
            (
                short.outcome,
                short.code,
                short.body_len_hint,
                short.body.len()
            ),
            (
                CQE_OUTCOME_TRANSPORT_ERROR,
                TRANSPORT_ERR_OVERSIZED,
                TEXT.len() as u32,
                0
            )
        );
        let echoed = call(CallRequest {
            body: Bytes::from_static(&[0xFF, 0]),
            ..build_call(WIRE_OP_ACTION, "/save", 2)
        });
        assert_eq!(
            (echoed.content_type, echoed.flags, echoed.body.as_slice()),
            (CONTENT_BYTES, degraded, &[0xFF, 0][..])
        );
        let unread = call(CallRequest {
            body: Bytes::from_static(b"kept"),
            ..build_call(WIRE_OP_ACTION, "/save", 0)
        });
        assert_eq!((unread.outcome, unread.body.len()), (CQE_OUTCOME_OK, 0));
        let failed = call(build_call(WIRE_OP_QUERY, "/fail", 64));
        assert_eq!(
            (failed.outcome, failed.code, failed.body.as_slice()),
            (CQE_OUTCOME_APP_ERROR, 404, &b"missing"[..])
        );
        let dropped = call(CallRequest {
            flags: SQE_DROP_ERROR_BODY,
            ..build_call(WIRE_OP_QUERY, "/fail", 64)
        });
        assert_eq!(
            (dropped.outcome, dropped.code, dropped.body.len()),
            (CQE_OUTCOME_APP_ERROR, 404, 0)
        );
    }
}

// Catches a query with meta that goes out in 0-RTT, which `nakd` refuses as replayable, and a plain query that does not use
// the ticket of the origin
#[test]
fn a_resumed_query_goes_out_in_0rtt_and_a_query_with_meta_in_1rtt() {
    let image = counted_loop_image(1);
    let folder = create_folder("early-calls", &[("index.nak", &image)]);
    let router = Router::new().query("/items", |_| Ok(Reply::text(TEXT)));
    let server =
        LocalServer::start_with_router(&folder.path, &TEST_KEY, ServerLimits::default(), router);
    let remote = server.parse_link("/");
    let (net, loads) = connect_client(Transports::QUIC_ONLY);
    let call = |request: CallRequest| {
        net.call(&remote, None, request, 1);
        let LoadPayload::Call(result) = wait_for_result(&loads).1 else {
            panic!("a call ends with the result of a call");
        };
        assert_eq!(result.body, TEXT.as_bytes());
        result.flags & CQE_0RTT_USED != 0
    };
    assert!(!call(build_call(WIRE_OP_QUERY, "/items", 64)));
    net.close_connections();
    assert!(call(build_call(WIRE_OP_QUERY, "/items", 64)));
    net.close_connections();
    let meta = [&1u16.to_le_bytes()[..], &1u16.to_le_bytes(), b"ab"].concat();
    let with_meta = CallRequest {
        meta,
        ..build_call(WIRE_OP_QUERY, "/items", 64)
    };
    assert!(!call(with_meta));
}

// Catches a completion emitted for an `ACTION` whose instance dropped after the server received the full request
#[test]
fn a_dropped_instance_reports_no_result_for_an_action_the_server_took() {
    let image = counted_loop_image(1);
    let folder = create_folder("dropped-actions", &[("index.nak", &image)]);
    let ran = Arc::new(AtomicUsize::new(0));
    let (started, has_started) = mpsc::channel();
    let (release, is_released) = mpsc::channel::<()>();
    let is_released = Mutex::new(is_released);
    let counted = Arc::clone(&ran);
    let router = Router::new()
        .action("/save", move |_| {
            counted.fetch_add(1, Ordering::SeqCst);
            let _ = started.send(());
            let _ = is_released.lock().unwrap().recv();
            Ok(Reply::bytes(Bytes::new()))
        })
        .query("/ping", |_| Ok(Reply::text(TEXT)));
    let server =
        LocalServer::start_with_router(&folder.path, &TEST_KEY, ServerLimits::default(), router);
    let remote = server.parse_link("/");
    let (net, loads) = connect_client(Transports::TCP_ONLY);
    let save = |instance: u64| CallRequest {
        instance,
        body: Bytes::from_static(b"abc"),
        ..build_call(WIRE_OP_ACTION, "/save", 0)
    };
    let barrier = |ticket: u64| {
        let only_quic = CallRequest {
            flags: SQE_QUIC_ONLY,
            instance: 9,
            ..build_call(WIRE_OP_QUERY, "/ping", 64)
        };
        net.call(&remote, None, only_quic, ticket);
        assert_eq!(wait_for_result(&loads).0, ticket);
    };

    net.call(&remote, None, save(7), 1);
    has_started.recv().unwrap();
    net.drop_instance(7);
    barrier(2);
    release.send(()).unwrap();
    net.call(&remote, None, build_call(WIRE_OP_QUERY, "/ping", 64), 3);
    assert_eq!(wait_for_result(&loads).0, 3);
    assert_eq!(ran.load(Ordering::SeqCst), 1);
}

// Catches a call refused when the network thread is unavailable reporting `ResetOrTruncated`
#[test]
fn a_call_a_client_without_its_network_thread_refuses_ends_with_connect_failed() {
    let (results, loads) = mpsc::channel();
    let net = NetClient::idle(results, WakeProxy::default());
    let remote = RemoteAddress::parse("nak://127.0.0.1:9/").unwrap();
    net.call(&remote, None, build_call(WIRE_OP_QUERY, "/items", 64), 1);
    let LoadPayload::Call(result) = loads.try_recv().unwrap().payload else {
        panic!("a call ends with the result of a call");
    };
    assert_eq!(result.code, TRANSPORT_ERR_CONNECT_FAILED);
}

fn build_call(wire_op: u8, path: &str, recv_len: u32) -> CallRequest {
    CallRequest {
        wire_op,
        flags: 0,
        instance: 1,
        slug: String::new(),
        path: Bytes::copy_from_slice(path.as_bytes()),
        meta: Vec::new(),
        body: Bytes::new(),
        content_type: 0,
        recv_len,
        timeout: CALL_TIMEOUT,
        deadline: Instant::now() + CALL_TIMEOUT,
    }
}
