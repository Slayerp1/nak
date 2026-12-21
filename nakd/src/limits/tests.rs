use std::sync::atomic::Ordering;
use std::time::Duration;

use super::*;
use crate::test_support::{NOW, build_test_sizing};

const BOOK_WINDOW: u64 = 6;
const REJECTED_IP: IpKey = IpKey::V4(u32::from_be_bytes([203, 0, 113, 7]));

#[test]
fn a_record_that_lands_inside_a_summary_drain_does_not_delay_the_next_quiet_event() {
    let limits = ServerLimits::default();
    let shared = SharedLimits::new(limits, &build_test_sizing(&limits), NOW + 3600, NOW);
    let t0 = Instant::now();
    shared.record_busy(BusyReason::Body, t0);

    // A second worker runs the counter half of `record_busy` before the drain of the primary worker
    // and its `arm_summary` half after it, the order the two threads take around `summary_armed`
    shared.busy[BusyReason::StreamShare as usize].fetch_add(1, Ordering::SeqCst);
    assert_eq!(
        shared.run_housekeeping(t0, NOW),
        ["warning: returned Busy for 2 requests (body=1, stream_share=1)"]
    );
    shared.arm_summary(t0);

    let rollup_at = t0 + REJECTION_SUMMARY_INTERVAL;
    assert!(shared.run_housekeeping(rollup_at, NOW + 60).is_empty());

    let late = rollup_at + Duration::from_secs(1);
    shared.record_busy(BusyReason::Body, late);
    assert_eq!(shared.find_next_housekeeping_at(late, NOW + 61), Some(late));
    assert_eq!(
        shared.run_housekeeping(late, NOW + 61),
        ["warning: returned Busy for 1 request (body=1)"]
    );
}

// Catches counting on one worker, unmasked IPv6 hosts, a fourth or an unordered address, or naming sparse floods
#[test]
fn rejected_summary_lists_proven_addresses_reaching_one_eighth_of_total() {
    let v6 = IpKey::from_ip("2001:db8:0:1ff::9".parse().unwrap());
    let flood = (0..20).map(|host| (0, RejectionReason::TlsOrAlpn, Some(IpKey::V4(host))));
    let rows: [(Vec<_>, &str); 3] = [
        (
            [(0, REJECTED_IP), (0, v6), (1, REJECTED_IP), (1, REJECTED_IP)]
                .map(|(worker, ip)| (worker, RejectionReason::PerIpConnections, Some(ip)))
                .into(),
            "rejected 4 connections (per_ip_connections=4), top: 203.0.113.7 (3), 2001:db8:0:100::/56 (1)",
        ),
        (
            [4, 3, 2, 1, 1, 2, 3, 4]
                .map(|host| (0, RejectionReason::ProtocolError, Some(IpKey::V4(host))))
                .into(),
            "rejected 8 connections (protocol_error=8), top: 0.0.0.1 (2), 0.0.0.2 (2), 0.0.0.3 (2)",
        ),
        (flood.collect(), "rejected 20 connections (tls_or_alpn=20)"),
    ];
    for (events, line) in rows {
        let shared = build_shared();
        let now = Instant::now();
        for (worker, reason, ip) in events {
            shared.record_rejection(worker, reason, ip, now);
        }
        assert_eq!(shared.run_housekeeping(now, NOW), [line]);
    }
}

// Catches shutdown losing pending counts or reporting the wrong elapsed window
#[test]
fn pending_summary_reports_elapsed_seconds_since_previous_summary() {
    let shared = build_shared();
    let start = Instant::now();
    shared.record_busy(BusyReason::Body, start);
    assert_eq!(shared.run_housekeeping(start, NOW).len(), 1);
    let stop = start + Duration::from_secs(10);
    shared.record_busy(BusyReason::Body, stop);
    assert!(shared.run_housekeeping(stop, NOW).is_empty());
    assert_eq!(
        shared.take_pending_summary(stop),
        ["warning: returned Busy for 1 request in last 10s (body=1)"]
    );
    assert!(shared.take_pending_summary(stop).is_empty());
}

#[test]
fn status_line_sums_worker_totals_and_lists_active_waiting_gates() {
    let shared = build_shared();
    let _links = [1, 2].map(|host| shared.admit_tcp(IpKey::V4(host), Instant::now()).unwrap());
    let QuicDecision::Accept(mut quic) =
        shared.admit_quic(IpKey::V4(3), AddressValidation::Unvalidated, Instant::now())
    else {
        panic!("a first connection is accepted");
    };
    quic.sync_memory(5 << 20, 0);
    for worker in 0..2 {
        shared.count_request(worker);
        shared.count_sent_bytes(worker, 3 << 19);
    }
    let at = |secs| shared.started + Duration::from_secs(secs);
    let (jobs, files, sockets) = (
        shared.max_router_jobs,
        shared.max_open_files,
        shared.max_upstream_sockets,
    );
    let rest = format!(
        "6 apps, 1 QUIC and 2 TCP connections of 4096, memory 5 of 448 MiB, 0 of {jobs} router jobs, \
         0 of {files} open files, 0 of {sockets} upstream sockets, 2 requests, 3 MiB sent"
    );
    for (secs, up) in [(0, "0s"), (62, "1m 2s"), (3 * SECS_PER_DAY + 4 * 3600 + 59, "3d 4h")] {
        assert_eq!(shared.format_status(6, at(secs)), format!("up {up}, {rest}"));
    }
    shared.waits(1).parked[Gate::Read].store(2, Ordering::SeqCst);
    assert_eq!(
        shared.format_status(6, at(0)),
        format!("up 0s, {rest}, waiting: reply_read=2")
    );
}

#[test]
fn an_address_that_asserts_for_the_window_before_the_book_reads_level_1_at_the_next_step_with_the_value_of_its_assertion()
 {
    let shared = build_shared();
    let guard = fill_share(&shared, IpKey::V4(1));
    let ip = guard.ip_counters().unwrap();
    shared.step_clocks(BOOK_WINDOW);
    assert!(!shared.assert_address(Gate::Read, 0, ip, BOOK_WINDOW - 1, true));
    shared.step_clocks(BOOK_WINDOW + 1);
    let clock = ip.clock();
    assert!(clock.is_running());
    assert_eq!((clock.level(), clock.pass_below()), (1, shared.rules.ip_cap));
}

#[test]
fn a_start_after_a_step_with_every_clock_stopped_opens_a_run_in_the_window_of_the_book() {
    let shared = build_shared();
    let guard = fill_share(&shared, IpKey::V4(1));
    let ip = guard.ip_counters().unwrap();
    shared.step_clocks(BOOK_WINDOW);
    assert!(!shared.has_running_clock());
    let epoch = shared.clock_epoch();
    shared.assert_address(Gate::Read, 0, ip, BOOK_WINDOW - 1, true);
    assert!(shared.has_running_clock());
    assert_eq!(shared.clock_epoch(), epoch + 1);
    assert_eq!(ip.clock().window(), BOOK_WINDOW);
}

#[test]
fn a_start_while_another_clock_runs_leaves_the_epoch() {
    let shared = build_shared();
    let first = fill_share(&shared, IpKey::V4(1));
    let second = fill_share(&shared, IpKey::V4(2));
    shared.step_clocks(BOOK_WINDOW);
    shared.assert_address(Gate::Read, 0, first.ip_counters().unwrap(), BOOK_WINDOW, true);
    let epoch = shared.clock_epoch();
    let ip = second.ip_counters().unwrap();
    shared.assert_address(Gate::Read, 0, ip, BOOK_WINDOW, true);
    assert!(ip.clock().is_running());
    assert_eq!(shared.clock_epoch(), epoch);
}

fn build_shared() -> Arc<SharedLimits> {
    let limits = ServerLimits::default();
    SharedLimits::new(limits, &build_test_sizing(&limits), NOW + 3600, NOW)
}

fn fill_share(shared: &Arc<SharedLimits>, key: IpKey) -> PeerGuard {
    let mut guard = shared.admit_tcp(key, Instant::now()).unwrap();
    guard.sync_memory(shared.rules.ip_cap, 0);
    guard
}
