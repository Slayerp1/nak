use std::mem;
use std::sync::Mutex;
use std::sync::atomic::AtomicUsize;
use std::time::Duration;

use mio::Poll;
use quinn_proto::TransportConfig;

use nak_abi::wire::{
    ERR_BUSY, MAX_ROUTE_LEN, MAX_SQE_META_LEN, MAX_SQE_SEND_BYTES_PER_FRAME, TRANSPORT_ERR_BUSY,
    WIRE_OP_STREAM,
};

use super::memory::{
    build_shared_with_polls, fill_memory_of_another_ip, fill_share_of_address, find_ip, read_wakes,
};
use super::upstreams::{Client, Key, Link, Seen, find_head_len};
use super::*;
use crate::limits::BODY_TIMEOUT;
use crate::limits::REJECTION_SUMMARY_INTERVAL;
use crate::limits::clock::{WINDOW_LEN, calculate_boundary};
use crate::limits::pace::MAX_LEVEL;
use crate::router::{Reply as RouteReply, RouteBound};
use crate::stream::StreamWriter;

const STALLED_REPLY: usize = 16 << 20;
const STALLED_UPLOAD: usize = 8 << 20;
const SENT_PART: usize = 1024;
const WAVE_UPLOAD: usize = (8 << 20) - 1024;
const SMALL_UPLOAD: usize = (1 << 20) - 1024;
const SCOPE_HOLDER: usize = 5 << 20;
const ADDRESS_REPLY: usize = 512 << 10;
const FLOOR_REPLY: usize = 20 << 10;
const UNDER_FLOOR_REPLY: usize = 63 << 10;
const STREAM_TAIL: usize = 100;
const HEAD_UPLOADS: usize = 120;
const HONEST_UPLOAD: usize = 16 << 20;
const HONEST_BODY: usize = 64 << 10;
const UPLOAD_PACE: usize = 2 << 20;
const UPLOAD_BYTE: u8 = 2;
const READ_REPLY: usize = 4 << 20;
const BOUND_8_MIB: usize = 8 << 20;
const STALLED_STREAMS: usize = 120;

#[test]
fn a_stalled_reply_of_16_mib_is_kept_at_2_g_and_reset_with_err_busy_at_3_g_where_the_request_parked_beside_it_at_0_passes_on_both_transports()
 {
    for transport in [Transport::Quic, Transport::Tcp] {
        let mut harness = build_stall_harness(16 << 20, build_stall_router());
        let shared = harness.core.shared().clone();
        let mut waiter = Client::connect_at(&mut harness, transport, ipv4_client(30, 50_000));
        let mut holder = Holder::stall(&mut harness, transport, ipv4_client(20, 50_000), b"/big");
        let ask = waiter.send(&mut harness, &build_query(b"/small"));
        assert_eq!(shared.line_count(Gate::Start), 1, "{transport:?}");

        tick(&mut harness, 1);
        assert!(shared.has_running_clock(), "{transport:?}");
        assert!(
            holder
                .find_exchange(&harness)
                .is_some_and(|exchange| exchange.pace_mark.is_some()),
            "{transport:?} the look at 1 G marks the reply"
        );
        tick(&mut harness, 2);
        assert_eq!(shared.calculate_pace_level(None, false), 1, "{transport:?}");
        assert!(holder.find_exchange(&harness).is_some(), "{transport:?}");
        assert_eq!(shared.line_count(Gate::Start), 1, "{transport:?}");

        tick(&mut harness, 3);
        assert!(holder.find_exchange(&harness).is_none(), "{transport:?}");
        assert_eq!(
            shared.line_count(Gate::Start),
            0,
            "{transport:?} the request passes in the turn of the reset"
        );
        pump_clients(&mut harness, &mut [&mut holder.client, &mut waiter]);
        assert!(
            matches!(holder.read(&mut harness), Seen::Reset(_, ERR_BUSY)),
            "{transport:?}"
        );
        assert_eq!(
            waiter.read(&mut harness, ask),
            Seen::Done(build_unary_ok(b"small")),
            "{transport:?}"
        );
    }
}

#[test]
fn a_router_reply_of_16_mib_whose_client_took_all_but_its_last_byte_is_reset_with_err_busy_at_3_g_where_the_request_parked_at_0_passes_on_both_transports()
 {
    for transport in [Transport::Quic, Transport::Tcp] {
        let mut harness = build_stall_harness(16 << 20, build_stall_router());
        let shared = harness.core.shared().clone();
        let mut waiter = Client::connect_at(&mut harness, transport, ipv4_client(30, 50_000));
        let mut holder = Holder::stall_at_last_byte(
            &mut harness,
            transport,
            ipv4_client(20, 50_000),
            b"/big",
            STALLED_REPLY,
        );
        assert!(
            holder
                .find_exchange(&harness)
                .is_some_and(|exchange| exchange.calculate_pending(0) <= 1),
            "{transport:?} the client took every byte but the last"
        );
        let ask = waiter.send(&mut harness, &build_query(b"/small"));
        assert_eq!(shared.line_count(Gate::Start), 1, "{transport:?}");

        for at in 1..=2 {
            tick(&mut harness, at);
            assert!(
                holder.find_exchange(&harness).is_some(),
                "{transport:?} at {at} G"
            );
        }
        tick(&mut harness, 3);
        assert!(holder.find_exchange(&harness).is_none(), "{transport:?}");
        pump_clients(&mut harness, &mut [&mut holder.client, &mut waiter]);
        assert!(
            matches!(holder.read(&mut harness), Seen::Reset(_, ERR_BUSY)),
            "{transport:?}"
        );
        assert_eq!(
            waiter.read(&mut harness, ask),
            Seen::Done(build_unary_ok(b"small")),
            "{transport:?}"
        );
    }
}

#[test]
fn an_upload_that_stops_one_byte_before_its_end_is_answered_busy_at_3_g_where_a_body_parked_at_0_passes_on_both_transports()
 {
    for transport in [Transport::Quic, Transport::Tcp] {
        let mut harness = build_stall_harness(32 << 20, build_stall_router());
        let shared = harness.core.shared().clone();
        let mut waiter = Client::connect_at(&mut harness, transport, ipv4_client(30, 50_000));
        let mut uploader = Client::connect_at(&mut harness, transport, ipv4_client(20, 50_000));
        let request = build_upload(WIRE_OP_ACTION, b"/up", &vec![1u8; STALLED_UPLOAD]);
        let key = uploader.send_unfinished(&mut harness, &request[..request.len() - 1]);
        assert!(
            find_exchange(&harness, &uploader, key)
                .is_some_and(|exchange| exchange.calculate_pending(0) == 1),
            "{transport:?} the upload stops one byte before its end"
        );
        let waiter_key = start_upload(&mut harness, &mut waiter, HONEST_UPLOAD);
        assert_eq!(shared.line_count(Gate::Body), 1, "{transport:?}");

        for at in 1..=2 {
            tick(&mut harness, at);
            assert!(
                find_exchange(&harness, &uploader, key).is_some_and(Exchange::is_uploading),
                "{transport:?} at {at} G"
            );
        }
        tick(&mut harness, 3);
        assert!(
            find_exchange(&harness, &waiter, waiter_key).is_some_and(Exchange::is_uploading),
            "{transport:?} the body passes at 3 G"
        );
        assert_eq!(
            uploader.read(&mut harness, key),
            Seen::Done(build_gateway_error(TRANSPORT_ERR_BUSY)),
            "{transport:?}"
        );
    }
}

#[test]
fn a_pass_resets_a_stalled_action_reply_with_err_busy_after_one_run_of_its_handler_and_answers_a_stalled_upload_busy_with_a_stop_on_both_transports()
 {
    for transport in [Transport::Quic, Transport::Tcp] {
        let mut scene = ResetScene::run(transport);
        let harness = &mut scene.harness;
        pump_clients(
            harness,
            &mut [&mut scene.reply.client, &mut scene.upload.client],
        );
        assert!(
            scene.upload.has_stop(ERR_BODY_IGNORED),
            "{transport:?} the upload gets STOP(ERR_BODY_IGNORED)"
        );
        assert!(
            matches!(scene.reply.read(harness), Seen::Reset(_, ERR_BUSY)),
            "{transport:?}"
        );
        assert_eq!(scene.calls.load(Ordering::SeqCst), 1, "{transport:?}");
        assert_eq!(
            scene.upload.read(harness),
            Seen::Done(build_gateway_error(TRANSPORT_ERR_BUSY)),
            "{transport:?}"
        );
        assert_eq!(
            harness.core.shared().waiting_request_bytes(),
            scene.waiter_need,
            "{transport:?} the waiting bytes of the upload fall to 0 and the waiter reserves its own"
        );
    }
}

#[test]
fn a_reset_reply_and_a_reset_body_count_once_each_in_the_next_summary_on_both_transports() {
    for transport in [Transport::Quic, Transport::Tcp] {
        let scene = ResetScene::run(transport);
        let lines = scene
            .harness
            .core
            .shared()
            .run_housekeeping(scene.harness.now + REJECTION_SUMMARY_INTERVAL, 0);
        let resets: Vec<&String> = lines
            .iter()
            .filter(|line| line.starts_with("reset "))
            .collect();
        assert_eq!(
            resets,
            ["reset 2 slow transfers (reply=1, request_body=1)"],
            "{transport:?}"
        );
        assert!(
            !lines.iter().any(|line| line.starts_with("returned Busy")),
            "{transport:?} a reset body stays out of the line of Busy"
        );
    }
}

#[test]
fn a_stalled_holder_of_64_kib_is_kept_through_the_look_of_level_6_and_reset_at_the_look_of_level_7_on_both_transports()
 {
    for transport in [Transport::Quic, Transport::Tcp] {
        let mut scene = StarvedScene::new(transport);
        let mut holder = Holder::stall(
            &mut scene.harness,
            transport,
            ipv4_client(20, 50_000),
            b"/k64",
        );
        scene.park_waiter();
        let shared = scene.harness.core.shared().clone();
        for at in 1..=7 {
            tick(&mut scene.harness, at);
            assert!(
                holder.find_exchange(&scene.harness).is_some(),
                "{transport:?} at {at} G"
            );
        }
        assert_eq!(shared.server_clock().level(), 6, "{transport:?}");
        tick(&mut scene.harness, 8);
        assert_eq!(shared.server_clock().level(), 7, "{transport:?}");
        assert!(
            holder.find_exchange(&scene.harness).is_none(),
            "{transport:?}"
        );
        assert!(
            matches!(holder.read(&mut scene.harness), Seen::Reset(_, ERR_BUSY)),
            "{transport:?}"
        );
    }
}

#[test]
fn a_holder_marked_at_1_g_that_fails_level_3_is_kept_at_4_g_after_the_waiter_passed_at_3_g_where_the_level_decays_with_pass_below_at_usize_max_with_the_waiter_on_either_core_on_both_transports()
 {
    for transport in [Transport::Quic, Transport::Tcp] {
        for is_waiter_second in [false, true] {
            let case = format!("{transport:?} waiter on the second core {is_waiter_second}");
            let mut cores = TwoCores::new(64 << 20);
            let shared = cores.harness.core.shared().clone();
            let addr = ipv4_client(30, 50_000);
            let mut waiter = if is_waiter_second {
                cores.on_second(|harness| Client::connect_at(harness, transport, addr))
            } else {
                Client::connect_at(&mut cores.harness, transport, addr)
            };
            let stalled = Holder::stall(
                &mut cores.harness,
                transport,
                ipv4_client(20, 50_000),
                b"/big",
            );
            let kept = Holder::stall(
                &mut cores.harness,
                transport,
                ipv4_client(21, 50_000),
                b"/read",
            );
            let mut filler = shared.admit_tcp(IpKey::V4(9), cores.harness.now).unwrap();
            filler.sync_memory(36 << 20, 0);
            let key = if is_waiter_second {
                cores.on_second(|harness| start_upload(harness, &mut waiter, HONEST_UPLOAD))
            } else {
                start_upload(&mut cores.harness, &mut waiter, HONEST_UPLOAD)
            };
            let need = if is_waiter_second {
                cores.on_second(|harness| find_need(harness, &waiter, key))
            } else {
                find_need(&cores.harness, &waiter, key)
            };
            assert_eq!(shared.line_count(Gate::Body), 1, "{case}");
            let tick_cores = |cores: &mut TwoCores, at: u32| {
                if is_waiter_second {
                    cores.on_second(|harness| tick(harness, at));
                    tick(&mut cores.harness, at);
                    let now = cores.harness.now;
                    cores.on_second(|harness| harness.core.handle_timeout(now));
                } else {
                    tick(&mut cores.harness, at);
                }
            };
            for at in 1..=3 {
                tick_cores(&mut cores, at);
            }
            let is_uploading = |cores: &mut TwoCores| {
                let is_uploading = |harness: &mut Harness| {
                    find_exchange(harness, &waiter, key).is_some_and(Exchange::is_uploading)
                };
                if is_waiter_second {
                    cores.on_second(is_uploading)
                } else {
                    is_uploading(&mut cores.harness)
                }
            };
            assert!(is_uploading(&mut cores), "{case} the waiter passes at 3 G");
            assert!(stalled.find_exchange(&cores.harness).is_none(), "{case}");
            let waiter_value = shared.rules().cap + 1 - need;
            for (at, level, pass_below) in
                [(4, 3, waiter_value), (5, 2, usize::MAX), (6, 1, usize::MAX)]
            {
                tick_cores(&mut cores, at);
                let clock = shared.server_clock();
                assert_eq!(
                    (clock.level(), clock.pass_below()),
                    (level, pass_below),
                    "{case} at {at} G"
                );
                assert!(
                    kept.find_exchange(&cores.harness).is_some(),
                    "{case} at {at} G"
                );
            }
            drop(filler);
        }
    }
}

#[test]
fn a_clock_at_level_1_after_a_quiet_window_applies_no_level_while_a_line_holds_only_an_ask_younger_than_one_window_and_keeps_a_stalled_reply_on_both_transports()
 {
    for transport in [Transport::Quic, Transport::Tcp] {
        let mut harness = build_stall_harness(32 << 20, build_stall_router());
        let shared = harness.core.shared().clone();
        let started = shared.started();
        let holder = Holder::stall(&mut harness, transport, ipv4_client(20, 50_000), b"/big");
        let mut waiter = Client::connect_at(&mut harness, transport, ipv4_client(30, 50_000));
        let filler = fill_memory_of_another_ip(&harness, 0);
        let first = waiter.send(&mut harness, &build_query(b"/small"));
        assert_eq!(shared.line_count(Gate::Start), 1, "{transport:?}");
        for at in 1..=2 {
            tick(&mut harness, at);
        }
        harness.now = started + WINDOW_LEN * 5 / 2;
        drop(filler);
        harness.core.resume_memory_paused(harness.now);
        assert_eq!(
            waiter.read(&mut harness, first),
            Seen::Done(build_unary_ok(b"small")),
            "{transport:?}"
        );
        tick(&mut harness, 3);
        harness.now = started + WINDOW_LEN * 7 / 2;
        let filler = fill_memory_of_another_ip(&harness, 0);
        waiter.send(&mut harness, &build_query(b"/small"));
        assert_eq!(shared.line_count(Gate::Start), 1, "{transport:?}");

        tick(&mut harness, 4);
        let clock = shared.server_clock();
        assert_eq!(
            (clock.level(), clock.pass_below()),
            (1, usize::MAX),
            "{transport:?}"
        );
        assert!(holder.find_exchange(&harness).is_some(), "{transport:?}");
        drop(filler);
    }
}

#[test]
fn an_upload_marked_at_1_g_that_fails_level_3_is_kept_at_4_g_after_the_body_that_waited_on_the_waiting_bytes_passed_at_3_g_on_both_transports()
 {
    for transport in [Transport::Quic, Transport::Tcp] {
        let mut harness = build_stall_harness(64 << 20, build_stall_router());
        let shared = harness.core.shared().clone();
        let mut waiter = Client::connect_at(&mut harness, transport, ipv4_client(30, 50_000));
        let stalled = stall_uploads(&mut harness, transport, 40..41, HONEST_UPLOAD - SENT_PART);
        let kept = stall_uploads(&mut harness, transport, 41..42, READ_REPLY);
        let key = start_upload(&mut harness, &mut waiter, HONEST_UPLOAD);
        assert_eq!(shared.line_count(Gate::Body), 1, "{transport:?}");
        for at in 1..=3 {
            tick(&mut harness, at);
        }
        assert!(
            find_exchange(&harness, &waiter, key).is_some_and(Exchange::is_uploading),
            "{transport:?} the body passes at 3 G"
        );
        assert!(
            stalled[0]
                .find_exchange(&harness)
                .is_none_or(|exchange| !exchange.is_uploading()),
            "{transport:?}"
        );
        assert!(!shared.server_clock().is_running(), "{transport:?}");
        tick(&mut harness, 4);
        assert!(
            kept[0]
                .find_exchange(&harness)
                .is_some_and(Exchange::is_uploading),
            "{transport:?} no body waits at 4 G"
        );
    }
}

#[test]
fn a_stalled_reply_of_16_mib_survives_3_g_while_only_the_waiting_clock_runs_on_both_transports() {
    for transport in [Transport::Quic, Transport::Tcp] {
        let mut harness = build_stall_harness(64 << 20, build_stall_router());
        let shared = harness.core.shared().clone();
        let reply = Holder::stall(&mut harness, transport, ipv4_client(20, 50_000), b"/big");
        let mut waiter = Client::connect_at(&mut harness, transport, ipv4_client(30, 50_000));
        let _uploads = stall_uploads(&mut harness, transport, 40..45, READ_REPLY);
        start_upload(&mut harness, &mut waiter, HONEST_UPLOAD);
        assert_eq!(shared.line_count(Gate::Body), 1, "{transport:?}");
        for at in 1..=3 {
            tick(&mut harness, at);
            assert!(
                !shared.server_clock().is_running(),
                "{transport:?} at {at} G"
            );
            assert!(
                reply
                    .find_exchange(&harness)
                    .is_some_and(|exchange| exchange.pace_mark.is_none()),
                "{transport:?} at {at} G"
            );
        }
        assert_eq!(shared.line_count(Gate::Body), 1, "{transport:?}");
    }
}

#[test]
fn a_reply_takes_the_level_of_the_server_clock_where_an_upload_takes_the_higher_level_of_the_waiting_clock()
 {
    let (_polls, shared) = build_shared_with_polls(ServerLimits {
        max_memory_bytes: 64 << 20,
        ..ServerLimits::default()
    });
    let rules = shared.rules();
    let need = 1 << 20;
    let _head = park_in_server_line(&shared, 1, IpKey::V4(10), AskTest::Body { need });
    let mut uploads = shared.admit_tcp(IpKey::V4(11), Instant::now()).unwrap();
    uploads.sync_memory(rules.waiting_bound, rules.waiting_bound);
    assert_eq!(shared.check_head(Gate::Body, 1, Some(need)), None);
    shared.step_clocks(2);
    let mut filler = shared.admit_tcp(IpKey::V4(12), Instant::now()).unwrap();
    filler.sync_memory(rules.cap - rules.waiting_bound, 0);
    assert_eq!(shared.check_head(Gate::Body, 2, Some(need)), None);
    shared.step_clocks(3);
    assert_eq!(shared.server_clock().level(), 1);
    assert_eq!(shared.calculate_pace_level(None, false), 1);
    assert_eq!(shared.calculate_pace_level(None, true), 2);
}

#[test]
fn a_connection_whose_stalled_replies_hold_under_64_kib_keeps_them_at_every_level_and_one_that_holds_one_chunk_more_loses_them_on_both_transports()
 {
    for transport in [Transport::Quic, Transport::Tcp] {
        let mut scene = StarvedScene::new(transport);
        let harness = &mut scene.harness;
        let under = Holder::stall(harness, transport, ipv4_client(20, 50_000), b"/k63");
        let mut over = Holder::stall(harness, transport, ipv4_client(21, 50_000), b"/k63");
        let chunk = over.stall_another(harness, b"/k64");
        scene.park_waiter();
        let harness = &mut scene.harness;
        for at in 1..=7 {
            tick(harness, at);
        }
        assert!(
            find_exchange(harness, &over.client, chunk).is_some(),
            "{transport:?}"
        );
        tick(harness, 8);
        for key in [over.key, chunk] {
            assert!(
                matches!(over.client.read(harness, key), Seen::Reset(_, ERR_BUSY)),
                "{transport:?} the connection over the floor loses both replies at level 7"
            );
        }
        for at in 9..=10 {
            tick(harness, at);
        }
        assert_eq!(
            harness.core.shared().server_clock().level(),
            8,
            "{transport:?}"
        );
        assert!(under.find_exchange(harness).is_some(), "{transport:?}");
    }
}

#[test]
fn a_connection_whose_one_reply_under_one_chunk_waits_at_its_last_byte_is_skipped_at_level_8_where_four_replies_of_20_kib_at_their_last_byte_on_one_connection_are_reset_on_both_transports()
 {
    for transport in [Transport::Quic, Transport::Tcp] {
        let mut scene = StarvedScene::new(transport);
        let harness = &mut scene.harness;
        let under = Holder::stall_at_last_byte(
            harness,
            transport,
            ipv4_client(20, 50_000),
            b"/k63",
            UNDER_FLOOR_REPLY,
        );
        let mut over = Holder::stall_at_last_byte(
            harness,
            transport,
            ipv4_client(21, 50_000),
            b"/k20",
            FLOOR_REPLY,
        );
        let mut keys = vec![over.key];
        for _ in 1..4 {
            keys.push(over.stall_another_at_last_byte(harness, b"/k20", FLOOR_REPLY));
        }
        scene.park_waiter();
        let harness = &mut scene.harness;
        for at in 1..=10 {
            tick(harness, at);
        }
        assert_eq!(
            harness.core.shared().server_clock().level(),
            MAX_LEVEL,
            "{transport:?}"
        );
        assert!(
            under.find_exchange(harness).is_some(),
            "{transport:?} the reply under one chunk is skipped"
        );
        assert!(
            keys.iter()
                .all(|&key| find_exchange(harness, &over.client, key).is_none()),
            "{transport:?} the four replies are past the floor"
        );
    }
}

#[test]
fn a_static_file_held_at_byte_65_535_of_its_chunk_is_past_the_floor_and_reset_at_the_look_of_level_7_on_both_transports()
 {
    for transport in [Transport::Quic, Transport::Tcp] {
        let mut scene = StarvedScene::new(transport);
        let file = vec![4u8; STATIC_CHUNK_SIZE];
        std::fs::write(scene.harness.dir.path().join("chunk.bin"), file).unwrap();
        let mut holder = Holder::stall_at_last_byte(
            &mut scene.harness,
            transport,
            ipv4_client(20, 50_000),
            b"/chunk.bin",
            STATIC_CHUNK_SIZE,
        );
        assert!(
            holder
                .find_exchange(&scene.harness)
                .is_some_and(|exchange| exchange.calculate_pending(0) <= 1),
            "{transport:?}"
        );
        scene.park_waiter();
        let harness = &mut scene.harness;
        for at in 1..=7 {
            tick(harness, at);
            assert!(
                holder.find_exchange(harness).is_some(),
                "{transport:?} at {at} G"
            );
        }
        tick(harness, 8);
        assert!(
            matches!(holder.read(harness), Seen::Reset(_, ERR_BUSY)),
            "{transport:?}"
        );
    }
}

#[test]
fn a_stream_held_at_byte_65_535_of_its_chunk_of_64_kib_keeps_that_chunk_counted_once_its_tail_of_100_b_is_installed_and_is_reset_at_the_look_of_level_7_on_both_transports()
 {
    for transport in [Transport::Quic, Transport::Tcp] {
        let router = build_stall_router().stream("/feed", CONTENT_BYTES, |_, writer| {
            writer
                .try_send_chunk(vec![4u8; RESPONSE_CHUNK_SIZE])
                .unwrap();
            writer.try_send_chunk(vec![4u8; STREAM_TAIL]).unwrap();
            Ok(())
        });
        let mut scene = StarvedScene::with_router(transport, router);
        let open = build_request(WIRE_OP_STREAM, b"", b"/feed", b"", 0);
        let mut holder = Holder::stall_request_at_last_byte(
            &mut scene.harness,
            transport,
            ipv4_client(20, 50_000),
            &open,
            RESPONSE_CHUNK_SIZE,
        );
        assert!(
            holder
                .find_exchange(&scene.harness)
                .is_some_and(|exchange| exchange.calculate_pending(0) <= 1 + STREAM_TAIL),
            "{transport:?}"
        );
        scene.park_waiter();
        let harness = &mut scene.harness;
        for at in 1..=7 {
            tick(harness, at);
            assert!(
                holder.find_exchange(harness).is_some(),
                "{transport:?} at {at} G"
            );
        }
        tick(harness, 8);
        assert!(
            matches!(holder.read(harness), Seen::Reset(_, ERR_BUSY)),
            "{transport:?}"
        );
    }
}

#[test]
fn one_hundred_twenty_uploads_with_a_head_of_8_kib_and_a_body_of_one_byte_on_one_connection_are_past_the_floor_and_answered_busy_on_both_transports()
 {
    for transport in [Transport::Quic, Transport::Tcp] {
        let mut harness = build_stall_harness(16 << 20, build_stall_router());
        let shared = harness.core.shared().clone();
        let mut waiter = Client::connect_at(&mut harness, transport, ipv4_client(30, 50_000));
        let mut heads = Client::connect_at(&mut harness, transport, ipv4_client(20, 50_000));
        let path = [b"/up?".as_slice(), &vec![b'h'; MAX_ROUTE_LEN - 4]].concat();
        let meta = build_meta(b"warm", &vec![b'm'; MAX_SQE_META_LEN - 8]);
        let head = build_request(WIRE_OP_ACTION, b"", &path, &meta, 1);
        assert!(head.len() > 8 << 10, "{transport:?}");
        let keys: Vec<Key> = (0..HEAD_UPLOADS)
            .map(|_| heads.send_open(&mut harness, &head))
            .collect();
        assert!(
            keys.iter().all(
                |&key| find_exchange(&harness, &heads, key).is_some_and(Exchange::is_uploading)
            ),
            "{transport:?}"
        );
        let filler = fill_memory_of_another_ip(&harness, 0);
        waiter.send(&mut harness, &build_query(b"/small"));
        assert_eq!(shared.line_count(Gate::Start), 1, "{transport:?}");

        let last = u32::try_from(BODY_TIMEOUT.as_secs()).unwrap();
        let answered_at = (1..last).find(|&at| {
            tick(&mut harness, at);
            keys.iter().all(|&key| {
                find_exchange(&harness, &heads, key).is_none_or(|exchange| !exchange.is_uploading())
            })
        });
        assert!(
            answered_at.is_some(),
            "{transport:?} the uploads are answered before the deadline of their bodies"
        );
        drop(filler);
    }
}

#[test]
fn two_waves_of_stalled_uploads_from_four_addresses_each_let_an_honest_upload_of_16_mib_parked_at_0_pass_at_5_g_on_both_transports()
 {
    for transport in [Transport::Quic, Transport::Tcp] {
        let mut harness = build_stall_harness(64 << 20, build_stall_router());
        let shared = harness.core.shared().clone();
        let mut honest = Client::connect_at(&mut harness, transport, ipv4_client(50, 50_000));
        let first = stall_uploads(&mut harness, transport, 40..44, WAVE_UPLOAD);
        let key = start_upload(&mut harness, &mut honest, HONEST_UPLOAD);
        let _second = stall_uploads(&mut harness, transport, 44..48, WAVE_UPLOAD);
        assert_eq!(shared.line_count(Gate::Body), 5, "{transport:?}");

        let passed_at = (1..=10).find(|&at| {
            tick(&mut harness, at);
            find_exchange(&harness, &honest, key).is_some_and(Exchange::is_uploading)
        });
        assert_eq!(passed_at, Some(5), "{transport:?}");
        assert!(
            first.iter().all(|holder| holder
                .find_exchange(&harness)
                .is_none_or(|exchange| !exchange.is_uploading())),
            "{transport:?} the pass frees the bytes of the first wave"
        );
    }
}

#[test]
fn an_honest_upload_of_16_mib_parked_at_0_behind_32_stalled_uploads_of_1_mib_in_transit_and_96_parked_passes_at_11_g_on_both_transports()
 {
    for transport in [Transport::Quic, Transport::Tcp] {
        let mut harness = build_stall_harness(64 << 20, build_stall_router());
        let shared = harness.core.shared().clone();
        let mut honest = Client::connect_at(&mut harness, transport, ipv4_client(50, 50_000));
        let _in_transit = stall_uploads(&mut harness, transport, 100..132, SMALL_UPLOAD);
        let key = start_upload(&mut harness, &mut honest, HONEST_UPLOAD);
        let _parked = stall_uploads(&mut harness, transport, 132..228, SMALL_UPLOAD);
        assert_eq!(shared.line_count(Gate::Body), 97, "{transport:?}");

        let passed_at = (1..=20).find(|&at| {
            tick(&mut harness, at);
            find_exchange(&harness, &honest, key).is_some_and(Exchange::is_uploading)
        });
        assert_eq!(passed_at, Some(11), "{transport:?}");
    }
}

#[test]
fn a_chat_stream_that_gets_a_message_15_ms_before_a_look_of_level_2_keeps_its_stream_at_that_look_and_the_next_where_the_download_beside_it_is_reset_on_both_transports()
 {
    for transport in [Transport::Quic, Transport::Tcp] {
        let writers: Arc<Mutex<Vec<StreamWriter>>> = Arc::default();
        let room = writers.clone();
        let router = build_stall_router().stream("/chat", CONTENT_BYTES, move |_, writer| {
            room.lock().unwrap().push(writer);
            Ok(())
        });
        let mut harness = build_stall_harness(32 << 20, router);
        let mut waiter = Client::connect_at(&mut harness, transport, ipv4_client(30, 50_000));
        let open = build_request(WIRE_OP_STREAM, b"", b"/chat", b"", 0);
        let mut holder = Holder::stall_request(
            &mut harness,
            transport,
            ipv4_client(20, 50_000),
            &open,
            true,
            MUX_FILE_INITIAL_CREDIT,
        );
        if let Link::Tcp(tcp, events) = &mut holder.client.link {
            events.extend(harness.pump_tcp(tcp));
        }
        let download = holder.stall_another(&mut harness, b"/big");
        start_upload(
            &mut harness,
            &mut waiter,
            MAX_SQE_SEND_BYTES_PER_FRAME as usize,
        );
        assert_eq!(
            harness.core.shared().line_count(Gate::Body),
            1,
            "{transport:?}"
        );
        assert_eq!(writers.lock().unwrap().len(), 1, "{transport:?}");
        for at in 1..=2 {
            tick(&mut harness, at);
        }
        assert!(
            holder
                .find_exchange(&harness)
                .is_some_and(|chat| chat.pace_mark.is_none()),
            "{transport:?} a stream with an empty queue holds no mark"
        );
        let boundary = harness.core.shared().started() + WINDOW_LEN * 3;
        harness.now = boundary - Duration::from_millis(15);
        writers.lock().unwrap()[0]
            .try_send_msg(vec![9u8; 20])
            .unwrap();
        harness.drain_jobs();

        tick(&mut harness, 3);
        assert!(
            find_exchange(&harness, &holder.client, download).is_none(),
            "{transport:?} the download is reset at the look of level 2"
        );
        assert!(
            holder
                .find_exchange(&harness)
                .and_then(|chat| chat.pace_mark)
                .is_some_and(|mark| mark.at == boundary),
            "{transport:?} the look marks the bytes of the message and keeps the stream"
        );
        tick(&mut harness, 4);
        assert!(holder.find_exchange(&harness).is_some(), "{transport:?}");
    }
}

#[test]
fn after_an_ask_of_16_mib_passes_the_asks_of_64_kib_of_the_next_window_set_pass_below_and_the_pass_at_level_2_resets_holders_until_the_counter_is_under_it_on_both_transports()
 {
    for transport in [Transport::Quic, Transport::Tcp] {
        let calls = Arc::new(AtomicUsize::new(0));
        let counted = calls.clone();
        let router = build_stall_router().query("/learn", move |_| {
            let len = if counted.fetch_add(1, Ordering::SeqCst) == 0 {
                STALLED_REPLY
            } else {
                SENT_PART
            };
            Ok(RouteReply::bytes(vec![5u8; len]))
        });
        let limits = ServerLimits {
            max_memory_bytes: 64 << 20,
            max_connections: 64,
            max_connections_per_ip: 64,
            ..ServerLimits::default()
        };
        let mut harness = Harness::with_router(limits, router);
        let shared = harness.core.shared().clone();
        let cap = shared.rules().cap;
        let mut teacher = Client::connect_at(&mut harness, Transport::Tcp, ipv4_client(40, 50_000));
        let lesson = teacher.send(&mut harness, &build_query(b"/learn"));
        while matches!(teacher.read(&mut harness, lesson), Seen::Open(_)) {}
        assert!(
            find_exchange(&harness, &teacher, lesson).is_none(),
            "{transport:?} the ack of the last byte of the lesson reaches the server"
        );
        let mut asks: Vec<Client> = (0..3)
            .map(|port| Client::connect_at(&mut harness, transport, ipv4_client(30, 50_000 + port)))
            .collect();
        let holders: Vec<Holder> = (0..4)
            .map(|host| {
                Holder::stall(
                    &mut harness,
                    transport,
                    ipv4_client(20 + host, 50_000),
                    b"/m5",
                )
            })
            .collect();
        let mut filler = shared.admit_tcp(IpKey::V4(9), harness.now).unwrap();
        let held = cap + (1 << 20) - shared.memory_used();
        filler.sync_memory(held, 0);
        let large = asks[0].send(&mut harness, &build_query(b"/learn"));
        let large_need = find_need(&harness, &asks[0], large);
        assert_eq!(large_need, STALLED_REPLY, "{transport:?}");
        let small = asks[1].send(&mut harness, &build_query(b"/small"));
        asks[2].send(&mut harness, &build_query(b"/small"));
        let small_need = find_need(&harness, &asks[1], small);
        assert_eq!(shared.line_count(Gate::Start), 3, "{transport:?}");

        tick(&mut harness, 1);
        harness.now += WINDOW_LEN / 2;
        harness.hold_jobs = true;
        filler.sync_memory(held - (1 << 20) - large_need - small_need / 2, 0);
        harness.core.resume_memory_paused(harness.now);
        assert_eq!(
            shared.line_count(Gate::Start),
            2,
            "{transport:?} the ask of 16 MiB passes"
        );
        filler.sync_memory(held, 0);
        harness.hold_jobs = false;
        harness.drain_jobs();

        tick(&mut harness, 2);
        tick(&mut harness, 3);
        assert_eq!(
            shared.server_clock().pass_below(),
            cap - 2 * small_need,
            "{transport:?} the two asks of 64 KiB set pass_below"
        );
        let kept = holders
            .iter()
            .filter(|holder| holder.find_exchange(&harness).is_some())
            .count();
        assert_eq!(
            kept, 3,
            "{transport:?} one reset brings the counter under pass_below"
        );
        drop(filler);
    }
}

#[test]
fn one_waiter_of_start_with_a_bound_of_16_mib_at_a_cap_of_24_mib_asserts_a_value_of_24_mib_on_both_transports()
 {
    for transport in [Transport::Quic, Transport::Tcp] {
        let mut harness = Harness::with_router(build_job_limits(), build_stall_router());
        let shared = harness.core.shared().clone();
        let cap = shared.rules().cap;
        let _holder = Holder::stall(&mut harness, transport, ipv4_client(20, 50_000), b"/big");
        let mut waiter = Client::connect_at(&mut harness, transport, ipv4_client(30, 50_000));
        let filler = fill_memory_of_another_ip(&harness, 0);
        let key = waiter.send(&mut harness, &build_query(b"/big"));
        assert_eq!(
            find_need(&harness, &waiter, key),
            STALLED_REPLY,
            "{transport:?}"
        );
        assert_eq!(shared.line_count(Gate::Start), 1, "{transport:?}");

        tick(&mut harness, 1);
        tick(&mut harness, 2);
        assert_eq!(shared.server_clock().pass_below(), cap, "{transport:?}");
        drop(filler);
    }
}

#[test]
fn two_aged_asks_of_start_with_a_bound_of_8_mib_at_a_cap_of_24_mib_assert_a_value_of_12_mib_and_16_mib_of_waiting_bytes_lift_it_on_both_transports()
 {
    for transport in [Transport::Quic, Transport::Tcp] {
        let router =
            build_stall_router().query("/k8m", |_| Ok(RouteReply::bytes(vec![7u8; BOUND_8_MIB])));
        let mut harness = Harness::with_router(build_job_limits(), router);
        let shared = harness.core.shared().clone();
        let cap = shared.rules().cap;
        let _holder = Holder::stall(&mut harness, transport, ipv4_client(20, 50_000), b"/k8m");
        let mut waiters: Vec<Client> = (31..33)
            .map(|host| Client::connect_at(&mut harness, transport, ipv4_client(host, 50_000)))
            .collect();
        let mut filler = fill_memory_of_another_ip(&harness, 0);
        for waiter in &mut waiters {
            let key = waiter.send(&mut harness, &build_query(b"/k8m"));
            assert_eq!(
                find_need(&harness, waiter, key),
                BOUND_8_MIB,
                "{transport:?}"
            );
        }
        assert_eq!(shared.line_count(Gate::Start), 2, "{transport:?}");

        tick(&mut harness, 1);
        tick(&mut harness, 2);
        assert_eq!(shared.server_clock().pass_below(), cap / 2, "{transport:?}");
        filler.sync_memory(cap, HONEST_UPLOAD);
        let waiting = shared.waiting_request_bytes();
        assert!(waiting > cap / 2, "{transport:?}");
        tick(&mut harness, 3);
        tick(&mut harness, 4);
        assert_eq!(
            shared.server_clock().pass_below(),
            cap + (waiting - cap / 2) - cap / 2,
            "{transport:?}"
        );
        drop(filler);
    }
}

#[test]
fn a_small_head_that_passes_beside_an_aged_ask_of_another_core_that_does_not_fit_leaves_the_window_asserted_and_wakes_the_core_of_the_head_on_both_transports()
 {
    for transport in [Transport::Quic, Transport::Tcp] {
        let mut cores = TwoCores::new(64 << 20);
        let shared = cores.harness.core.shared().clone();
        let cap = shared.rules().cap;
        let mut small = Client::connect_at(&mut cores.harness, transport, ipv4_client(30, 50_000));
        let mut large = cores
            .on_second(|harness| Client::connect_at(harness, transport, ipv4_client(31, 50_000)));
        let mut filler = fill_memory_of_another_ip(&cores.harness, 0);
        start_upload(&mut cores.harness, &mut small, SENT_PART);
        let large_key = cores.on_second(|harness| start_upload(harness, &mut large, HONEST_UPLOAD));
        let large_need = cores.on_second(|harness| find_need(harness, &large, large_key));
        assert_eq!(shared.line_count(Gate::Body), 2, "{transport:?}");
        assert_eq!(shared.head_worker(Gate::Body), 0, "{transport:?}");

        cores.on_second(|harness| tick(harness, 1));
        assert!(shared.has_running_clock(), "{transport:?}");
        filler.sync_memory(cap - large_need + 1, 0);
        read_wakes(&mut cores.polls);
        cores.on_second(|harness| tick(harness, 2));
        assert!(
            read_wakes(&mut cores.polls)[0],
            "{transport:?} the core of the head takes its wake"
        );
        shared.step_clocks(4);
        assert_eq!(
            shared.server_clock().level(),
            2,
            "{transport:?} the window of 2 G stays asserted"
        );
        drop(filler);
    }
}

#[test]
fn sixty_four_stalled_replies_of_512_kib_of_one_address_lose_to_one_pass_as_many_as_an_upload_of_16_mib_of_that_address_needs_on_both_transports()
 {
    for transport in [Transport::Quic, Transport::Tcp] {
        let mut harness = build_stall_harness(320 << 20, build_stall_router());
        let shared = harness.core.shared().clone();
        let ip_cap = shared.rules().ip_cap;
        assert_eq!(ip_cap, 40 << 20, "{transport:?}");
        let holders: Vec<(Holder, Vec<Key>)> = (0..8)
            .map(|port| {
                let mut holder = Holder::stall(
                    &mut harness,
                    transport,
                    ipv4_client(20, 50_000 + port),
                    b"/k512",
                );
                let mut keys = vec![holder.key];
                keys.extend((1..8).map(|_| holder.stall_another(&mut harness, b"/k512")));
                (holder, keys)
            })
            .collect();
        let count_kept = |harness: &Harness, holders: &[(Holder, Vec<Key>)]| {
            holders
                .iter()
                .flat_map(|(holder, keys)| keys.iter().map(move |&key| (holder, key)))
                .filter(|&(holder, key)| find_exchange(harness, &holder.client, key).is_some())
                .count()
        };
        assert_eq!(count_kept(&harness, &holders), 64, "{transport:?}");
        let mut upload = Client::connect_at(&mut harness, transport, ipv4_client(20, 51_000));
        let key = start_upload(&mut harness, &mut upload, HONEST_UPLOAD);
        let need = find_need(&harness, &upload, key);
        let ip = find_ip(&harness, &upload);
        assert_eq!(count_address_asks(&harness), 1, "{transport:?}");
        assert_eq!(shared.line_count(Gate::Body), 0, "{transport:?}");

        let mut before = ip.memory();
        let pass_at = (1..=10).find(|&at| {
            before = ip.memory();
            tick(&mut harness, at);
            count_kept(&harness, &holders) < 64
        });
        assert!(pass_at.is_some(), "{transport:?}");
        assert!(
            find_exchange(&harness, &upload, key).is_some_and(Exchange::is_uploading),
            "{transport:?} the upload passes in the turn of the pass"
        );
        let pass_below = ip.clock().pass_below();
        assert_eq!(pass_below, ip_cap + 1 - need, "{transport:?}");
        let kept = count_kept(&harness, &holders);
        assert_eq!(
            64 - kept,
            (before - pass_below) / (before / 64) + 1,
            "{transport:?} the pass stops at the first reply under pass_below"
        );
        tick(&mut harness, pass_at.unwrap_or_default() + 1);
        assert_eq!(
            count_kept(&harness, &holders),
            kept,
            "{transport:?} the upload that passed drives no pass after it"
        );
        drop(holders);
    }
}

#[test]
fn a_head_that_waits_for_a_router_thread_on_free_memory_or_for_router_reserved_bytes_at_a_full_counter_starts_no_clock()
 {
    let (_polls, shared) = build_shared_with_polls(ServerLimits {
        max_memory_bytes: 64 << 20,
        ..ServerLimits::default()
    });
    let cap = shared.rules().cap;
    let jobs: Vec<_> =
        std::iter::from_fn(|| shared.try_acquire_router_job(None, STATIC_CHUNK_SIZE).ok())
            .collect();
    let head = park_in_server_line(
        &shared,
        0,
        IpKey::V4(9),
        AskTest::Start(RouteBound::new(STATIC_CHUNK_SIZE)),
    );
    assert_eq!(shared.check_head(Gate::Start, 2, Some(0)), None);
    assert!(
        !shared.has_running_clock(),
        "a head that waits for a router thread"
    );
    drop((head, jobs));

    let job = shared
        .try_acquire_router_job(None, STATIC_CHUNK_SIZE)
        .unwrap();
    let mut full = shared.admit_tcp(IpKey::V4(1), Instant::now()).unwrap();
    full.sync_memory(cap, 0);
    let head = park_in_server_line(
        &shared,
        0,
        IpKey::V4(9),
        AskTest::Start(RouteBound::new(cap / 2)),
    );
    assert_eq!(shared.check_head(Gate::Start, 3, Some(0)), None);
    assert!(
        !shared.has_running_clock(),
        "a head that router_reserved_bytes holds"
    );
    drop(job);
    assert_eq!(shared.check_head(Gate::Start, 4, Some(0)), None);
    assert!(
        shared.has_running_clock(),
        "the same head asserts once the reservation goes"
    );
    drop((head, full));
}

#[test]
fn a_tcp_client_that_stalls_120_streams_without_credit_and_reads_a_121st_loses_the_120_to_a_pass_and_the_121st_finishes_on_the_open_connection()
 {
    let mut scene = StarvedScene::new(Transport::Tcp);
    let harness = &mut scene.harness;
    let mut holder = Holder::stall(harness, Transport::Tcp, ipv4_client(20, 50_000), b"/k64");
    let mut stalled = vec![holder.key];
    for _ in 1..STALLED_STREAMS {
        stalled.push(holder.stall_another(harness, b"/k64"));
    }
    let read = holder.client.send(harness, &build_query(b"/read"));
    scene.park_waiter();
    let harness = &mut scene.harness;
    for at in 1..=8 {
        tick(harness, at);
        holder.client.read(harness, read);
    }
    assert!(
        stalled
            .iter()
            .all(|&key| find_exchange(harness, &holder.client, key).is_none()),
        "the pass resets the 120 stalled streams"
    );
    let seen = loop {
        match holder.client.read(harness, read) {
            Seen::Open(_) => {}
            seen => break seen,
        }
    };
    assert_eq!(seen, Seen::Done(build_unary_ok(&vec![7u8; READ_REPLY])));
}

#[test]
fn a_tcp_reply_whose_last_chunk_waits_in_the_mux_keeps_its_exchange_until_its_stream_drains_and_goes_at_the_refill_that_reads_an_empty_queue()
 {
    let mut harness = build_stall_harness(16 << 20, build_stall_router());
    let mut holder = Holder::stall(
        &mut harness,
        Transport::Tcp,
        ipv4_client(20, 50_000),
        b"/k63",
    );
    if let Link::Tcp(tcp, events) = &mut holder.client.link {
        events.extend(harness.pump_tcp(tcp));
    }
    assert!(
        holder
            .find_exchange(&harness)
            .is_some_and(|exchange| exchange.is_fin_queued && exchange.response.is_none()),
        "the last chunk waits in the mux"
    );
    let (Link::Tcp(tcp, events), Key::Tcp(stream)) = (&mut holder.client.link, holder.key) else {
        unreachable!("a TCP holder");
    };
    tcp.link
        .mux_mut()
        .on_bytes_consumed(stream, 0, MUX_FILE_INITIAL_CREDIT, true);
    events.extend(harness.pump_tcp(tcp));
    assert!(
        holder.find_exchange(&harness).is_none(),
        "the drain ends the exchange"
    );
    assert_eq!(
        holder.read(&mut harness),
        Seen::Done(build_unary_ok(&vec![7u8; 63 << 10]))
    );
}

#[test]
fn a_core_without_a_parked_ask_that_ticks_second_at_3_g_reads_level_2_and_resets_its_stalled_reply_on_both_transports()
 {
    for transport in [Transport::Quic, Transport::Tcp] {
        let mut cores = TwoCores::new(16 << 20);
        let shared = cores.harness.core.shared().clone();
        let mut waiter = Client::connect_at(&mut cores.harness, transport, ipv4_client(30, 50_000));
        let mut holder = cores.on_second(|harness| {
            Holder::stall(harness, transport, ipv4_client(20, 50_000), b"/big")
        });
        waiter.send(&mut cores.harness, &build_query(b"/small"));
        for at in 1..=2 {
            cores.tick_both(at);
        }
        tick(&mut cores.harness, 3);
        assert_eq!(shared.calculate_pace_level(None, false), 2, "{transport:?}");
        let now = cores.harness.now;
        let seen = cores.on_second(|harness| {
            harness.core.handle_timeout(now);
            holder.read(harness)
        });
        assert!(
            matches!(seen, Seen::Reset(_, ERR_BUSY)),
            "{transport:?} the second core resets its reply at level 2"
        );
    }
}

#[test]
fn a_job_at_an_address_that_runs_one_asserts_its_address_with_the_room_past_its_bound_and_a_bound_of_its_share_beside_a_running_job_starts_no_clock_on_both_transports()
 {
    for transport in [Transport::Quic, Transport::Tcp] {
        let mut harness = Harness::with_router(build_job_limits(), build_stall_router());
        let shared = harness.core.shared().clone();
        let ip_cap = shared.rules().ip_cap;
        assert_eq!(ip_cap, 24 << 20);
        let mut holder = Holder::stall(&mut harness, transport, ipv4_client(20, 50_000), b"/big");
        let mut running = Client::connect_at(&mut harness, transport, ipv4_client(20, 50_001));
        let mut parked = Client::connect_at(&mut harness, transport, ipv4_client(20, 50_002));
        harness.hold_jobs = true;
        running.send(&mut harness, &build_query(b"/small"));
        let key = parked.send(&mut harness, &build_query(b"/big"));
        assert_eq!(count_address_asks(&harness), 1, "{transport:?}");
        assert_eq!(
            find_need(&harness, &parked, key),
            STALLED_REPLY,
            "{transport:?}"
        );
        let ip = find_ip(&harness, &parked);

        tick(&mut harness, 1);
        tick(&mut harness, 2);
        assert_eq!(
            ip.clock().pass_below(),
            ip_cap - STALLED_REPLY,
            "{transport:?} the address asserts with 8 MiB"
        );
        assert!(holder.find_exchange(&harness).is_some(), "{transport:?}");
        tick(&mut harness, 3);
        assert!(
            matches!(holder.read(&mut harness), Seen::Reset(_, ERR_BUSY)),
            "{transport:?}"
        );
    }
    let (_polls, shared) = build_shared_with_polls(build_job_limits());
    let guard = shared.admit_tcp(IpKey::V4(77), Instant::now()).unwrap();
    let ip = guard.ip_counters().unwrap().clone();
    let job = shared
        .try_acquire_router_job(Some(&ip), STATIC_CHUNK_SIZE)
        .unwrap();
    shared.assert_address(Gate::Start, shared.rules().ip_cap, &ip, 1, true);
    assert!(
        !ip.clock().is_running(),
        "a bound of the share beside a running job"
    );
    drop((job, guard));
}

#[test]
fn an_ask_held_at_its_address_asserts_the_share_lifted_by_the_waiting_bytes_of_the_address_past_half_the_share()
 {
    let (_polls, shared) = build_shared_with_polls(build_job_limits());
    let ip_cap = shared.rules().ip_cap;
    let mut guard = shared.admit_tcp(IpKey::V4(77), Instant::now()).unwrap();
    let waiting = ip_cap / 2 + SENT_PART;
    guard.sync_memory(ip_cap, waiting);
    let ip = guard.ip_counters().unwrap().clone();
    assert!(!shared.assert_address(Gate::Start, STATIC_CHUNK_SIZE, &ip, 1, true));
    shared.step_clocks(2);
    assert_eq!(
        ip.clock().pass_below(),
        ip_cap + (waiting - ip_cap / 2) - STATIC_CHUNK_SIZE
    );
}

#[test]
fn a_core_whose_peers_are_silent_takes_its_look_at_the_wake_of_a_starting_clock_and_resets_its_stalled_reply_at_3_g_on_both_transports()
 {
    for transport in [Transport::Quic, Transport::Tcp] {
        let mut cores = TwoCores::new(16 << 20);
        let shared = cores.harness.core.shared().clone();
        let mut waiter = Client::connect_at(&mut cores.harness, transport, ipv4_client(30, 50_000));
        let mut holder = cores.on_second(|harness| {
            Holder::stall(harness, transport, ipv4_client(20, 50_000), b"/big")
        });
        waiter.send(&mut cores.harness, &build_query(b"/small"));
        read_wakes(&mut cores.polls);

        tick(&mut cores.harness, 1);
        assert_eq!(read_wakes(&mut cores.polls), [true, true], "{transport:?}");
        let now = cores.harness.now;
        let next = calculate_boundary(shared.started(), 2);
        let (is_marked, next_tick, timeout) = cores.on_second(|harness| {
            harness.core.handle_timeout(now);
            let is_marked = holder
                .find_exchange(harness)
                .is_some_and(|exchange| exchange.pace_mark.is_some());
            (
                is_marked,
                harness.core.jobs.next_tick,
                harness.core.poll_timeout(),
            )
        });
        assert!(
            is_marked,
            "{transport:?} the woken core takes its look at once"
        );
        assert_eq!(next_tick, Some(next), "{transport:?}");
        assert!(timeout.is_some_and(|at| at <= next), "{transport:?}");
        for at in 2..=3 {
            cores.tick_both(at);
        }
        assert!(
            matches!(
                cores.on_second(|harness| holder.read(harness)),
                Seen::Reset(_, ERR_BUSY)
            ),
            "{transport:?}"
        );
    }
}

#[test]
fn the_list_of_address_clocks_empties_max_level_plus_one_boundaries_after_the_last_assertion_of_its_address_with_no_clock_running_after_it()
 {
    let (_polls, shared) = build_shared_with_polls(ServerLimits {
        max_memory_bytes: 64 << 20,
        ..ServerLimits::default()
    });
    let guard = fill_share_of_address(&shared, IpKey::V4(5), Instant::now());
    let ip = guard.ip_counters().unwrap().clone();
    let levels = u64::from(MAX_LEVEL);
    let last = levels + 1;
    for window in 1..=last {
        shared.step_clocks(window);
        shared.assert_address(Gate::Read, 0, &ip, window, true);
    }
    shared.step_clocks(last + 1);
    assert_eq!(ip.clock().level(), MAX_LEVEL);
    for window in last + 2..=last + levels {
        shared.step_clocks(window);
        assert_eq!(shared.count_ip_clocks(), 1, "at window {window}");
    }
    shared.step_clocks(last + levels + 1);
    assert_eq!(shared.count_ip_clocks(), 0);
    assert!(!shared.has_running_clock());
    drop(guard);
}

#[test]
fn a_holder_marked_in_an_earlier_run_of_the_clocks_is_marked_anew_at_the_first_look_of_the_next_run_inside_the_window_where_the_earlier_one_ended_on_both_transports()
 {
    for transport in [Transport::Quic, Transport::Tcp] {
        let mut harness = build_stall_harness(16 << 20, build_stall_router());
        let shared = harness.core.shared().clone();
        let mut first = Client::connect_at(&mut harness, transport, ipv4_client(30, 50_000));
        let mut second = Client::connect_at(&mut harness, transport, ipv4_client(31, 50_000));
        let holder = Holder::stall(&mut harness, transport, ipv4_client(20, 50_000), b"/big");
        let key = first.send(&mut harness, &build_query(b"/small"));
        tick(&mut harness, 1);
        assert_eq!(shared.clock_epoch(), 1, "{transport:?}");
        harness.now += WINDOW_LEN / 2;
        first.stop(&mut harness, key, ERR_CANCELLED);
        assert_eq!(shared.line_count(Gate::Start), 0, "{transport:?}");
        second.send(&mut harness, &build_query(b"/small"));
        tick(&mut harness, 2);
        tick(&mut harness, 3);
        assert_eq!(
            shared.clock_epoch(),
            2,
            "{transport:?} the next run starts in the window where the first ended"
        );
        assert!(
            holder
                .find_exchange(&harness)
                .and_then(|exchange| exchange.pace_mark)
                .is_some_and(|mark| mark.at == harness.now),
            "{transport:?} the first look of the next run marks anew"
        );
        tick(&mut harness, 4);
        assert!(holder.find_exchange(&harness).is_some(), "{transport:?}");
    }
}

#[test]
fn a_core_that_ticked_in_the_window_where_the_clocks_stopped_takes_the_first_look_of_the_run_that_another_core_opens_later_in_that_window_on_both_transports()
 {
    for transport in [Transport::Quic, Transport::Tcp] {
        let mut cores = TwoCores::new(16 << 20);
        let shared = cores.harness.core.shared().clone();
        let mut first = Client::connect_at(&mut cores.harness, transport, ipv4_client(30, 50_000));
        let mut second = Client::connect_at(&mut cores.harness, transport, ipv4_client(31, 50_000));
        let holder = cores.on_second(|harness| {
            Holder::stall(harness, transport, ipv4_client(20, 50_000), b"/big")
        });
        let key = first.send(&mut cores.harness, &build_query(b"/small"));
        cores.tick_both(1);
        first.stop(&mut cores.harness, key, ERR_CANCELLED);
        assert_eq!(shared.line_count(Gate::Start), 0, "{transport:?}");
        cores.tick_both(2);
        second.send(&mut cores.harness, &build_query(b"/small"));

        cores.on_second(|harness| tick(harness, 3));
        assert!(!shared.has_running_clock(), "{transport:?}");
        tick(&mut cores.harness, 3);
        assert_eq!(shared.clock_epoch(), 2, "{transport:?}");
        let now = cores.harness.now;
        let mark = cores.on_second(|harness| {
            harness.core.handle_timeout(now);
            holder
                .find_exchange(harness)
                .and_then(|exchange| exchange.pace_mark)
        });
        assert!(
            mark.is_some_and(|mark| mark.at == now),
            "{transport:?} the core takes the first look of the run in the window of its tick"
        );
    }
}

#[test]
fn a_core_that_ticked_a_window_without_a_peer_arms_its_tick_for_a_reply_that_stalls_later_in_that_window_and_resets_it_by_the_look_of_4_g()
 {
    let mut cores = TwoCores::new(16 << 20);
    let shared = cores.harness.core.shared().clone();
    let started = shared.started();
    let mut teacher =
        Client::connect_at(&mut cores.harness, Transport::Tcp, ipv4_client(40, 50_000));
    let lesson = teacher.send(&mut cores.harness, &build_query(b"/big"));
    while matches!(teacher.read(&mut cores.harness, lesson), Seen::Open(_)) {}
    let mut waiter =
        Client::connect_at(&mut cores.harness, Transport::Tcp, ipv4_client(30, 50_000));
    let filler = fill_memory_of_another_ip(&cores.harness, 32 << 10);
    start_upload(&mut cores.harness, &mut waiter, HONEST_BODY);
    assert_eq!(shared.line_count(Gate::Body), 1);
    let _peer = cores
        .on_second(|harness| Client::connect_at(harness, Transport::Tcp, ipv4_client(50, 50_000)));
    cores.tick_both(1);
    cores.harness.now = started + WINDOW_LEN * 3 / 2;
    cores.on_second(|harness| harness.core.tcp.clear());
    cores.tick_both(2);

    let arrival = started + WINDOW_LEN * 21 / 10;
    cores.harness.now = arrival;
    let mut late = cores.on_second(|harness| {
        let holder = Holder::stall(harness, Transport::Tcp, ipv4_client(20, 50_000), b"/big");
        harness.core.handle_timeout(arrival);
        holder
    });
    assert!(late.find_exchange_on_second(&mut cores).is_some());
    for second in 3..=4 {
        let now = started + WINDOW_LEN * second;
        cores.harness.now = now;
        cores.harness.core.handle_timeout(now);
        cores.on_second(|harness| {
            if harness.core.poll_timeout().is_some_and(|due| due <= now) {
                harness.core.handle_timeout(now);
            }
        });
    }
    assert!(
        late.find_exchange_on_second(&mut cores).is_none(),
        "the core takes its look after the stall"
    );
    let seen = cores.on_second(|harness| late.read(harness));
    assert!(matches!(seen, Seen::Reset(_, ERR_BUSY)));
    drop(filler);
}

#[test]
fn an_honest_body_of_64_kib_behind_two_addresses_that_park_16_mib_again_every_800_ms_400_ms_apart_is_served_on_both_transports()
 {
    for transport in [Transport::Quic, Transport::Tcp] {
        let mut harness = build_stall_harness(512 << 20, build_stall_router());
        let shared = harness.core.shared().clone();
        let started = shared.started();
        let mut stalled = stall_uploads(&mut harness, transport, 100..131, WAVE_UPLOAD);
        let mut honest = Client::connect_at(&mut harness, transport, ipv4_client(50, 50_000));
        let prior = start_upload(&mut harness, &mut honest, HONEST_UPLOAD);
        let mut rotators: Vec<(Client, Key)> = (60..62)
            .map(|host| {
                let mut client =
                    Client::connect_at(&mut harness, transport, ipv4_client(host, 50_000));
                let key = start_upload(&mut harness, &mut client, HONEST_UPLOAD);
                (client, key)
            })
            .collect();
        assert_eq!(shared.line_count(Gate::Body), 3, "{transport:?}");
        for holder in stalled.drain(..2) {
            let Holder { mut client, key } = holder;
            client.reset_request(&mut harness, key);
            harness.core.resume_memory_paused(harness.now);
        }
        assert!(
            find_exchange(&harness, &honest, prior).is_some_and(Exchange::is_uploading),
            "{transport:?} the honest address is served 16 MiB"
        );
        assert_eq!(shared.line_count(Gate::Body), 2, "{transport:?}");
        let key = start_upload(&mut harness, &mut honest, HONEST_BODY);
        assert_eq!(shared.line_count(Gate::Body), 3, "{transport:?}");

        let served_at = (1..=50).find(|&step| {
            let tenths = step * 2;
            harness.now = started + Duration::from_millis(tenths * 100);
            if tenths % 4 == 0 {
                let (client, key) = &mut rotators[usize::from(tenths % 8 == 0)];
                client.reset_request(&mut harness, *key);
                *key = start_upload(&mut harness, client, HONEST_UPLOAD);
            }
            if tenths % 10 == 0 {
                harness.core.handle_timeout(harness.now);
            } else {
                harness.core.resume_memory_paused(harness.now);
            }
            find_exchange(&harness, &honest, key).is_some_and(Exchange::is_uploading)
        });
        assert!(
            served_at.is_some(),
            "{transport:?} the honest body passes within 10 G"
        );
    }
}

#[test]
fn a_reply_of_another_address_that_pauses_20_s_under_the_clock_of_one_address_is_reset_3_g_after_the_server_clock_starts_on_both_transports()
 {
    for transport in [Transport::Quic, Transport::Tcp] {
        let mut harness = build_stall_harness(64 << 20, build_stall_router());
        let shared = harness.core.shared().clone();
        let address = ipv4_client(20, 50_000);
        let mut starved = Client::connect_at(&mut harness, transport, address);
        let share = fill_share_of_address(&shared, IpKey::from_ip(address.ip()), harness.now);
        starved.send(&mut harness, &build_query(b"/small"));
        assert_eq!(count_address_asks(&harness), 1, "{transport:?}");
        let reply = Holder::stall(&mut harness, transport, ipv4_client(21, 50_000), b"/big");
        let mut waiter = Client::connect_at(&mut harness, transport, ipv4_client(30, 50_000));
        for at in 1..=21 {
            tick(&mut harness, at);
        }
        assert!(
            shared.has_running_clock() && !shared.server_clock().is_running(),
            "{transport:?} only the clock of the address runs"
        );
        assert!(reply.find_exchange(&harness).is_some(), "{transport:?}");
        let filler = fill_memory_of_another_ip(&harness, 0);
        waiter.send(&mut harness, &build_query(b"/small"));
        assert_eq!(shared.line_count(Gate::Start), 1, "{transport:?}");
        for at in 22..=23 {
            tick(&mut harness, at);
            assert!(
                reply.find_exchange(&harness).is_some(),
                "{transport:?} at {at} G"
            );
        }
        tick(&mut harness, 24);
        assert!(reply.find_exchange(&harness).is_none(), "{transport:?}");
        let lines = shared.run_housekeeping(harness.now + REJECTION_SUMMARY_INTERVAL, 0);
        assert!(
            lines.contains(&"reset 1 slow transfer (reply=1)".to_owned()),
            "{transport:?} {lines:?}"
        );
        drop((share, filler));
    }
}

#[test]
fn a_core_that_skips_a_boundary_inside_one_run_keeps_its_marks_and_resets_its_stalled_reply_at_3_g_on_both_transports()
 {
    for transport in [Transport::Quic, Transport::Tcp] {
        let mut cores = TwoCores::new(16 << 20);
        let mut waiter = Client::connect_at(&mut cores.harness, transport, ipv4_client(30, 50_000));
        let mut holder = cores.on_second(|harness| {
            Holder::stall(harness, transport, ipv4_client(20, 50_000), b"/big")
        });
        waiter.send(&mut cores.harness, &build_query(b"/small"));
        cores.tick_both(1);
        tick(&mut cores.harness, 2);
        cores.tick_both(3);
        assert!(
            matches!(
                cores.on_second(|harness| holder.read(harness)),
                Seen::Reset(_, ERR_BUSY)
            ),
            "{transport:?}"
        );
    }
}

#[test]
fn an_upload_whose_handler_answers_inside_the_window_and_whose_client_reads_the_reply_at_a_steady_pace_is_kept_at_every_look_on_both_transports()
 {
    for transport in [Transport::Quic, Transport::Tcp] {
        let router = build_stall_router()
            .action("/grow", |_| Ok(RouteReply::bytes(vec![7u8; STALLED_REPLY])));
        let mut harness = build_stall_harness(32 << 20, router);
        let shared = harness.core.shared().clone();
        let mut waiter = Client::connect_at(&mut harness, transport, ipv4_client(30, 50_000));
        let mut honest = Client::connect_at(&mut harness, transport, ipv4_client(20, 50_000));
        let _filler = fill_memory_of_another_ip(&harness, 16 << 20);
        let request = build_upload(WIRE_OP_ACTION, b"/grow", &vec![UPLOAD_BYTE; STALLED_UPLOAD]);
        let head_len = request.len() - STALLED_UPLOAD;
        let last_part = request.len() - UPLOAD_PACE;
        let key = honest.send_unfinished(&mut harness, &request[..last_part]);
        start_upload(
            &mut harness,
            &mut waiter,
            MAX_SQE_SEND_BYTES_PER_FRAME as usize,
        );
        assert_eq!(shared.line_count(Gate::Body), 1, "{transport:?}");
        assert!(last_part > head_len, "{transport:?}");

        tick(&mut harness, 1);
        honest.send_rest(&mut harness, key, &request[last_part..], true);
        let reply_len = build_unary_ok(&[]).len() + STALLED_REPLY;
        for at in 2..=9 {
            let read = UPLOAD_PACE * (at - 1);
            let seen = read_until(&mut harness, &mut honest, key, read.min(reply_len));
            assert!(
                !matches!(seen, Seen::Reset(..)),
                "{transport:?} before {at} G"
            );
            tick(&mut harness, at as u32);
        }
        assert!(shared.server_clock().level() >= 2, "{transport:?}");
        assert_eq!(
            read_until(&mut harness, &mut honest, key, usize::MAX),
            Seen::Done(build_unary_ok(&vec![7u8; STALLED_REPLY])),
            "{transport:?}"
        );
    }
}

#[test]
fn a_static_reply_that_a_pass_resets_while_its_next_chunk_is_read_stays_counted_until_the_read_lands_and_ends_there_on_quic()
 {
    let mut scene = StarvedScene::new(Transport::Quic);
    scene
        .harness
        .dir
        .write("big.bin", &vec![0x42u8; 4 * STATIC_CHUNK_SIZE]);
    scene.harness.hold_jobs = true;
    let mut holder = Holder::stall(
        &mut scene.harness,
        Transport::Quic,
        ipv4_client(20, 50_000),
        b"/big.bin",
    );
    let harness = &mut scene.harness;
    while !holder
        .find_exchange(harness)
        .is_some_and(|exchange| exchange.unacked_len() > 0)
    {
        run_next_disk_job(harness);
    }
    assert!(
        holder
            .find_exchange(harness)
            .is_some_and(|exchange| matches!(exchange.body_flow, BodyFlow::InFlight(None))),
        "the next chunk is read"
    );
    scene.park_waiter();
    let harness = &mut scene.harness;
    for at in 1..=8 {
        tick(harness, at);
    }
    let ip = find_ip(harness, &holder.client);
    assert!(
        holder
            .find_exchange(harness)
            .is_some_and(|exchange| matches!(exchange.body_flow, BodyFlow::InFlight(Some(_)))),
        "the reset keeps the exchange while its read is in flight"
    );
    assert!(
        ip.memory() >= STATIC_CHUNK_SIZE,
        "the chunk in flight stays counted"
    );
    run_next_disk_job(harness);
    assert!(
        holder.find_exchange(harness).is_none(),
        "the read that lands ends it"
    );
    assert!(ip.memory() < STATIC_CHUNK_SIZE);
    assert!(matches!(holder.read(harness), Seen::Reset(_, ERR_BUSY)));
}

#[test]
fn a_clock_that_starts_inside_a_run_wakes_no_thread_and_the_start_that_opens_a_run_wakes_every_thread()
 {
    let (mut polls, shared) = build_shared_with_polls(ServerLimits {
        max_memory_bytes: 64 << 20,
        ..ServerLimits::default()
    });
    let guards: Vec<PeerGuard> = (5..7)
        .map(|host| fill_share_of_address(&shared, IpKey::V4(host), Instant::now()))
        .collect();
    let ips: Vec<Arc<IpCounters>> = guards
        .iter()
        .map(|guard| guard.ip_counters().unwrap().clone())
        .collect();
    shared.assert_address(Gate::Read, 0, &ips[0], 1, true);
    assert_eq!(
        read_wakes(&mut polls),
        [true, true],
        "the start that opens a run"
    );
    shared.assert_address(Gate::Read, 0, &ips[1], 1, true);
    assert!(ips[1].clock().is_running());
    assert_eq!(
        read_wakes(&mut polls),
        [false, false],
        "a start inside the run"
    );
    drop(guards);
}

struct Holder {
    client: Client,
    key: Key,
}

impl Holder {
    fn stall(harness: &mut Harness, transport: Transport, addr: SocketAddr, path: &[u8]) -> Self {
        Self::stall_request(harness, transport, addr, &build_query(path), true, 0)
    }

    fn stall_upload(
        harness: &mut Harness,
        transport: Transport,
        addr: SocketAddr,
        upload: &[u8],
        body_len: usize,
    ) -> Self {
        let head_len = upload.len() - body_len;
        let part = &upload[..head_len + SENT_PART];
        Self::stall_request(
            harness,
            transport,
            addr,
            part,
            false,
            MUX_FILE_INITIAL_CREDIT,
        )
    }

    fn stall_request(
        harness: &mut Harness,
        transport: Transport,
        addr: SocketAddr,
        request: &[u8],
        fin: bool,
        credit: u32,
    ) -> Self {
        let mut client = Client::connect_at(harness, transport, addr);
        let key = send_unread(harness, &mut client, request, fin, credit);
        Self { client, key }
    }

    fn stall_another(&mut self, harness: &mut Harness, path: &[u8]) -> Key {
        send_unread(harness, &mut self.client, &build_query(path), true, 0)
    }

    /// A holder whose client takes every byte of its reply of `reply_len` bytes but the last, through the credit of its
    /// TCP stream or the window of each QUIC stream, and gives back no credit.
    fn stall_at_last_byte(
        harness: &mut Harness,
        transport: Transport,
        addr: SocketAddr,
        path: &[u8],
        reply_len: usize,
    ) -> Self {
        Self::stall_request_at_last_byte(harness, transport, addr, &build_query(path), reply_len)
    }

    fn stall_request_at_last_byte(
        harness: &mut Harness,
        transport: Transport,
        addr: SocketAddr,
        request: &[u8],
        reply_len: usize,
    ) -> Self {
        let mut client = match transport {
            Transport::Quic => {
                let config = build_window_config(RESPONSE_SIZE + reply_len - 1);
                Client::from_link(Link::Quic(harness.connect_quic_at(config, addr)))
            }
            Transport::Tcp => Client::connect_at(harness, transport, addr),
        };
        let key = send_up_to_last_byte(harness, &mut client, request, reply_len);
        Self { client, key }
    }

    fn stall_another_at_last_byte(
        &mut self,
        harness: &mut Harness,
        path: &[u8],
        reply_len: usize,
    ) -> Key {
        send_up_to_last_byte(harness, &mut self.client, &build_query(path), reply_len)
    }

    fn read(&mut self, harness: &mut Harness) -> Seen {
        self.client.read(harness, self.key)
    }

    fn find_exchange<'a>(&self, harness: &'a Harness) -> Option<&'a Exchange> {
        find_exchange(harness, &self.client, self.key)
    }

    fn find_exchange_on_second(&self, cores: &mut TwoCores) -> Option<()> {
        cores.on_second(|harness| self.find_exchange(harness).map(|_| ()))
    }

    /// Whether the server stopped the request of this holder with `code`, read before the events of the stream.
    fn has_stop(&mut self, code: u32) -> bool {
        match (&mut self.client.link, self.key) {
            (Link::Quic(quic), Key::Quic(stream)) => {
                quic.connection.send_stream(stream).stopped() == Ok(Some(VarInt::from_u32(code)))
            }
            (Link::Tcp(_, events), Key::Tcp(stream)) => events.iter().any(|event| {
                matches!(
                    event,
                    MuxEvent::Stopped { stream_id, code: stopped }
                        if *stream_id == stream && *stopped == code
                )
            }),
            _ => false,
        }
    }
}

/// A server of `16 MiB` whose counter another address holds at the cap, with a waiter connected before the counter
/// fills, so its request parks at `Start` and asserts the clock of the server at every boundary.
struct StarvedScene {
    filler: Option<PeerGuard>,
    waiter: Client,
    harness: Harness,
}

impl StarvedScene {
    fn new(transport: Transport) -> Self {
        Self::with_router(transport, build_stall_router())
    }

    fn with_router(transport: Transport, router: Router) -> Self {
        let mut harness = build_stall_harness(16 << 20, router);
        let waiter = Client::connect_at(&mut harness, transport, ipv4_client(30, 50_000));
        Self {
            filler: None,
            waiter,
            harness,
        }
    }

    fn park_waiter(&mut self) {
        self.filler = Some(fill_memory_of_another_ip(&self.harness, 0));
        self.waiter.send(&mut self.harness, &build_query(b"/small"));
        assert_eq!(self.harness.core.shared().line_count(Gate::Start), 1);
    }
}

struct TwoCores {
    harness: Harness,
    other: ServerCore,
    polls: Vec<Poll>,
}

impl TwoCores {
    fn new(max_memory_bytes: usize) -> Self {
        let harness = build_stall_harness(max_memory_bytes, build_stall_router());
        let polls = register_polls(harness.core.shared(), TEST_IO_WORKERS);
        let other = ServerCore::new(harness.catalog.clone(), &harness.configs, 1);
        Self {
            harness,
            other,
            polls,
        }
    }

    fn on_second<T>(&mut self, step: impl FnOnce(&mut Harness) -> T) -> T {
        mem::swap(&mut self.harness.core, &mut self.other);
        let result = step(&mut self.harness);
        mem::swap(&mut self.harness.core, &mut self.other);
        result
    }

    fn tick_both(&mut self, at: u32) {
        tick(&mut self.harness, at);
        let now = self.harness.now;
        self.on_second(|harness| harness.core.handle_timeout(now));
    }
}

impl Drop for TwoCores {
    fn drop(&mut self) {
        self.other.quic.clear();
        self.other.tcp.clear();
    }
}

/// A stalled reply of an `ACTION` and a stalled upload, both reset at `3 × G` by a body of another address that parks
/// at `t = 0` on the server and on the bound of waiting bytes. The values of the two clocks keep the scope of each
/// holder over its value after the reset of the other, so both resets run whatever the order of the peers.
#[rustfmt::skip]
struct ResetScene {
    harness     : Harness,
    reply       : Holder,
    upload      : Holder,
    calls       : Arc<AtomicUsize>,
    waiter_need : usize,
}

impl ResetScene {
    fn run(transport: Transport) -> Self {
        let calls = Arc::new(AtomicUsize::new(0));
        let counted = calls.clone();
        let router = Router::new()
            .action("/act", move |_| {
                counted.fetch_add(1, Ordering::SeqCst);
                Ok(RouteReply::bytes(vec![7u8; STALLED_REPLY]))
            })
            .action("/up", |_| Ok(RouteReply::text("up")));
        let mut harness = build_stall_harness(32 << 20, router);
        let shared = harness.core.shared().clone();
        let mut waiter = Client::connect_at(&mut harness, transport, ipv4_client(30, 50_000));
        let reply = Holder::stall_request(
            &mut harness,
            transport,
            ipv4_client(20, 50_000),
            &build_request(WIRE_OP_ACTION, b"", b"/act", b"", 0),
            true,
            0,
        );
        let upload_request = build_upload(WIRE_OP_ACTION, b"/up", &vec![1u8; STALLED_UPLOAD]);
        let upload = Holder::stall_upload(
            &mut harness,
            transport,
            ipv4_client(21, 50_000),
            &upload_request,
            STALLED_UPLOAD,
        );
        let waiter_key = start_upload(
            &mut harness,
            &mut waiter,
            MAX_SQE_SEND_BYTES_PER_FRAME as usize,
        );
        assert_eq!(shared.line_count(Gate::Body), 1, "{transport:?}");
        let waiter_need = find_need(&harness, &waiter, waiter_key);
        for at in 1..=3 {
            tick(&mut harness, at);
        }
        assert_eq!(shared.line_count(Gate::Body), 0, "{transport:?}");
        Self {
            harness,
            reply,
            upload,
            calls,
            waiter_need,
        }
    }
}

fn build_stall_harness(max_memory_bytes: usize, router: Router) -> Harness {
    Harness::with_router(
        ServerLimits {
            max_memory_bytes,
            ..ServerLimits::default()
        },
        router,
    )
}

fn build_stall_router() -> Router {
    Router::new()
        .query("/big", |_| Ok(RouteReply::bytes(vec![7u8; STALLED_REPLY])))
        .query("/m5", |_| Ok(RouteReply::bytes(vec![7u8; SCOPE_HOLDER])))
        .query("/read", |_| Ok(RouteReply::bytes(vec![7u8; READ_REPLY])))
        .query("/k512", |_| Ok(RouteReply::bytes(vec![7u8; ADDRESS_REPLY])))
        .query("/k64", |_| Ok(RouteReply::bytes(vec![7u8; 64 << 10])))
        .query("/k20", |_| Ok(RouteReply::bytes(vec![7u8; FLOOR_REPLY])))
        .query("/k63", |_| {
            Ok(RouteReply::bytes(vec![7u8; UNDER_FLOOR_REPLY]))
        })
        .query("/small", |_| Ok(RouteReply::bytes(b"small".to_vec())))
        .action("/up", |_| Ok(RouteReply::text("up")))
}

/// The need of the ask of `key` that waits at a gate, as the server charged it.
fn find_need(harness: &Harness, client: &Client, key: Key) -> usize {
    find_exchange(harness, client, key)
        .and_then(Exchange::find_ask_test)
        .map(|test| test.read_need())
        .unwrap()
}

fn send_unread(
    harness: &mut Harness,
    client: &mut Client,
    request: &[u8],
    fin: bool,
    credit: u32,
) -> Key {
    match &mut client.link {
        Link::Quic(quic) => {
            let stream = quic.write(request, fin);
            push_quic(harness, quic);
            Key::Quic(stream)
        }
        Link::Tcp(tcp, _) => {
            let head_len = find_head_len(request);
            let mux = tcp.link.mux_mut();
            let is_head_only = fin && head_len == request.len();
            let stream = mux
                .open_stream(request[..head_len].to_vec(), credit, is_head_only)
                .unwrap();
            if !is_head_only {
                mux.send_data(stream, Bytes::copy_from_slice(&request[head_len..]), fin);
            }
            harness.push_tcp(tcp);
            Key::Tcp(stream)
        }
    }
}

/// Sends a query whose reply of `reply_len` bytes the client takes to every byte but the last, and gives back no
/// credit.
fn send_up_to_last_byte(
    harness: &mut Harness,
    client: &mut Client,
    request: &[u8],
    reply_len: usize,
) -> Key {
    let credit = u32::try_from(reply_len - 1).unwrap();
    let key = send_unread(harness, client, request, true, credit);
    match &mut client.link {
        Link::Quic(quic) => harness.pump_quic(quic),
        Link::Tcp(tcp, _) => {
            harness.pump_tcp(tcp);
        }
    }
    key
}

/// The QUIC config of a client that does not read, so the window of each stream stays at `window` bytes.
fn build_window_config(window: usize) -> ClientConfig {
    let mut config = build_client_quic_config(None, Arc::new(SystemClock)).unwrap();
    let mut transport = TransportConfig::default();
    transport
        .receive_window(VarInt::MAX)
        .stream_receive_window(VarInt::from_u32(u32::try_from(window).unwrap()))
        .max_concurrent_bidi_streams(VarInt::from_u32(0))
        .max_concurrent_uni_streams(VarInt::from_u32(0));
    config.transport_config(Arc::new(transport));
    config
}

fn build_query(path: &[u8]) -> Vec<u8> {
    build_request(WIRE_OP_QUERY, b"", path, b"", 0)
}

fn build_job_limits() -> ServerLimits {
    ServerLimits {
        max_memory_bytes: 24 << 20,
        max_connections: 64,
        max_connections_per_ip: 64,
        ..ServerLimits::default()
    }
}

fn start_upload(harness: &mut Harness, client: &mut Client, body_len: usize) -> Key {
    let request = build_upload(WIRE_OP_ACTION, b"/up", &vec![UPLOAD_BYTE; body_len]);
    let head_len = request.len() - body_len;
    client.send_unfinished(harness, &request[..head_len + SENT_PART])
}

fn stall_uploads(
    harness: &mut Harness,
    transport: Transport,
    hosts: std::ops::Range<u8>,
    body_len: usize,
) -> Vec<Holder> {
    let request = build_upload(WIRE_OP_ACTION, b"/up", &vec![1u8; body_len]);
    hosts
        .map(|host| {
            Holder::stall_upload(
                harness,
                transport,
                ipv4_client(host, 50_000),
                &request,
                body_len,
            )
        })
        .collect()
}

fn read_until(harness: &mut Harness, client: &mut Client, key: Key, len: usize) -> Seen {
    loop {
        match client.read(harness, key) {
            Seen::Open(bytes) if bytes.len() < len => {}
            seen => return seen,
        }
    }
}

/// Hands the datagrams of `client` to the server and runs the jobs, and leaves the datagrams of the server for the
/// client in the server, where the pump of another client drops them.
fn push_quic(harness: &mut Harness, client: &mut QuicClient) {
    let mut buffer = Vec::new();
    while let Some(transmit) = client.connection.poll_transmit(harness.now, 1, &mut buffer) {
        let datagram = BytesMut::from(&buffer[..transmit.size]);
        harness
            .core
            .handle_datagram(harness.now, client.addr, Some(SERVER.ip()), None, datagram);
        buffer.clear();
    }
    harness.drain_jobs();
}

/// Hands the datagrams of the server to every QUIC client of `clients` in one pump, since the pump of one client drops
/// the datagrams of the others, and pumps every TCP client.
fn pump_clients(harness: &mut Harness, clients: &mut [&mut Client]) {
    let mut quic = Vec::new();
    for client in clients.iter_mut() {
        match &mut client.link {
            Link::Quic(link) => quic.push(link),
            Link::Tcp(link, events) => events.extend(harness.pump_tcp(link)),
        }
    }
    harness.pump_quic_clients(&mut quic);
}

fn run_next_disk_job(harness: &mut Harness) {
    let Some(Job::Disk(request)) = harness.core.poll_job() else {
        panic!("a disk job waits");
    };
    let completion = request.execute(&harness.configs.static_dir);
    harness.core.handle_completion(completion, harness.now);
}

fn tick(harness: &mut Harness, at: u32) {
    harness.now = harness.core.shared().started() + WINDOW_LEN * at;
    harness.core.handle_timeout(harness.now);
}

/// The exchange of `key` on the connection of `client`, since stream ids repeat across connections.
fn find_exchange<'a>(harness: &'a Harness, client: &Client, key: Key) -> Option<&'a Exchange> {
    match (&client.link, key) {
        (Link::Quic(quic), Key::Quic(stream)) => harness
            .core
            .quic
            .values()
            .find(|peer| peer.connection.remote_address() == quic.addr)?
            .exchanges
            .get(&stream),
        (Link::Tcp(tcp, _), Key::Tcp(stream)) => {
            harness.core.tcp.get(&tcp.id)?.exchanges.get(&stream)
        }
        _ => None,
    }
}
