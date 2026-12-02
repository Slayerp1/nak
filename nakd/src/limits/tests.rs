use std::sync::atomic::Ordering;
use std::time::Duration;

use super::*;
use crate::test_support::{NOW, build_test_sizing};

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
