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

#[test]
fn the_refusal_of_a_router_job_stores_the_flag_of_each_scope_it_meets_until_one_scope_refuses_twice()
 {
    let address = AtomicBool::new(false);
    let server = AtomicBool::new(false);
    let mut reads = [Some(&server), Some(&server)].into_iter();
    assert!(confirm_job_refusal(&address, || reads.next().unwrap()));
    assert!(reads.next().is_none());
    assert!(address.load(Ordering::SeqCst) && server.load(Ordering::SeqCst));

    address.store(false, Ordering::SeqCst);
    server.store(false, Ordering::SeqCst);
    let mut reads = [Some(&server), None].into_iter();
    assert!(!confirm_job_refusal(&address, || reads.next().unwrap()));
    assert!(reads.next().is_none());
    assert!(address.load(Ordering::SeqCst) && server.load(Ordering::SeqCst));

    address.store(false, Ordering::SeqCst);
    server.store(false, Ordering::SeqCst);
    let mut reads = [Some(&server)].into_iter();
    assert!(confirm_job_refusal(&server, || reads.next().unwrap()));
    assert!(reads.next().is_none());
    assert!(!address.load(Ordering::SeqCst) && server.load(Ordering::SeqCst));
}

#[test]
fn a_body_that_can_park_stores_its_flag_before_each_read_after_a_refusal_and_tries_again_until_a_read_refuses()
 {
    let run = |rooms: &[bool], adds: &[bool]| {
        let waiters = AtomicBool::new(false);
        let mut reads = Vec::new();
        let mut rooms = rooms.iter().copied();
        let mut adds = adds.iter().copied();
        let is_reserved = try_until_refused(
            &waiters,
            |order| {
                reads.push((order, waiters.load(Ordering::SeqCst)));
                rooms.next().unwrap()
            },
            || adds.next().unwrap(),
        );
        assert!(rooms.next().is_none() && adds.next().is_none());
        (is_reserved, reads)
    };
    let first = (Ordering::Relaxed, false);
    let stored = (Ordering::SeqCst, true);
    assert_eq!(run(&[true], &[true]), (true, vec![first]));
    assert_eq!(run(&[false, false], &[]), (false, vec![first, stored]));
    assert_eq!(run(&[false, true], &[true]), (true, vec![first, stored]));
    assert_eq!(
        run(&[true, true, false], &[false, false]),
        (false, vec![first, stored, stored])
    );
}
