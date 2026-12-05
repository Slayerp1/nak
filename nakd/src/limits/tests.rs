use std::sync::atomic::Ordering;
use std::time::Duration;

use super::*;
use crate::test_support::{NOW, build_test_sizing};

const BOOK_WINDOW: u64 = 6;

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
        ["returned Busy for 2 requests (body=1, stream_share=1)"]
    );
    shared.arm_summary(t0);

    let rollup_at = t0 + REJECTION_SUMMARY_INTERVAL;
    assert!(shared.run_housekeeping(rollup_at, NOW + 60).is_empty());

    let late = rollup_at + Duration::from_secs(1);
    shared.record_busy(BusyReason::Body, late);
    assert_eq!(shared.find_next_housekeeping_at(late, NOW + 61), Some(late));
    assert_eq!(
        shared.run_housekeeping(late, NOW + 61),
        ["returned Busy for 1 request (body=1)"]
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
    assert_eq!(
        (clock.level(), clock.pass_below()),
        (1, shared.rules.ip_cap)
    );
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
    shared.assert_address(
        Gate::Read,
        0,
        first.ip_counters().unwrap(),
        BOOK_WINDOW,
        true,
    );
    let epoch = shared.clock_epoch();
    let ip = second.ip_counters().unwrap();
    shared.assert_address(Gate::Read, 0, ip, BOOK_WINDOW, true);
    assert!(ip.clock().is_running());
    assert_eq!(shared.clock_epoch(), epoch);
}

// Catches a send window off half the share of an address, also on a server smaller than the floor of the share, and
// past `MAX_SERVER_SEND_WINDOW`
#[test]
fn the_send_window_of_a_connection_is_half_the_share_of_its_address_within_64_mib() {
    let mib = 1 << 20;
    for (memory, window) in [
        (512 * mib, 32 * mib),
        (4096 * mib, 64 * mib),
        (4 * mib, 2 * mib),
    ] {
        let limits = ServerLimits {
            max_memory_bytes: memory,
            ..ServerLimits::default()
        };
        let shared = SharedLimits::new(limits, &build_test_sizing(&limits), NOW + 3600, NOW);
        assert_eq!(shared.max_send_window(), window as u64, "{memory}");
    }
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
