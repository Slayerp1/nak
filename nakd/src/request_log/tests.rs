use std::io;

use nak_abi::wire::{CONTENT_BYTES, ERR_CANCELLED, OUTCOME_GATEWAY_ERROR};

use super::*;
use crate::limits::REJECTION_SUMMARY_INTERVAL;
use crate::startup::ServerLimits;
use crate::test_support::{NOW, build_test_sizing};

// Catches unbounded request floods, `ok` traffic starving failure lines, uncounted skips, or stalled second rollovers
#[test]
fn per_second_cap_reserves_fifty_slots_for_failures_and_counts_skipped_lines() {
    let log = build_request_log();
    let start = log.shared.started();
    let admit = |is_ok, times, now| (0..times).filter(|_| log.try_admit(is_ok, now)).count();
    assert_eq!(admit(true, 153, start), 150);
    assert_eq!(admit(false, 54, start + Duration::from_millis(999)), 50);
    assert_eq!(admit(true, 151, start + Duration::from_secs(1)), 150);
    assert_eq!(
        log.shared.run_housekeeping(start + REJECTION_SUMMARY_INTERVAL, NOW),
        ["left out 8 request lines"]
    );
}

// Catches misclassified header outcomes, missing unknown upstream error codes, or `ERR_PREFETCH_UNUSED` counted as failed
#[test]
fn request_result_reflects_final_response_header_or_terminal_send_end() {
    let head = |outcome, code| {
        ResponseHeader {
            outcome,
            reserved: 0,
            content_type: CONTENT_BYTES,
            code,
            body_len_hint: 0,
        }
        .to_le_bytes()
        .to_vec()
    };
    let image = |status| {
        Flight1ResponseHeader {
            status,
            flags: 0,
            slug_len: 0,
            nak_len: 0,
        }
        .to_le_bytes()
        .to_vec()
    };
    let unused = SendEnd::Cancelled(VarInt::from_u32(ERR_PREFETCH_UNUSED));
    let busy = head(OUTCOME_GATEWAY_ERROR, TRANSPORT_ERR_BUSY);
    let rows = [
        (
            false,
            vec![head(OUTCOME_APP_ERROR, 7)],
            SendEnd::Finished,
            "app_error:7",
        ),
        (
            false,
            vec![head(OUTCOME_RETRY_1RTT, 0)],
            SendEnd::Finished,
            "retry_1rtt",
        ),
        (
            false,
            vec![head(OUTCOME_GATEWAY_ERROR, 99)],
            SendEnd::Finished,
            "error:99",
        ),
        (true, vec![image(FLIGHT1_NOT_FOUND)], SendEnd::Finished, "not_found"),
        (true, vec![image(0), busy], SendEnd::Finished, "busy"),
        (true, vec![image(0)], unused, "ok"),
        (true, vec![image(FLIGHT1_NOT_FOUND)], unused, "not_found"),
        (true, vec![], unused, "cancelled"),
        (false, vec![head(OUTCOME_OK, 0)], unused, "cancelled"),
        (
            true,
            vec![image(0)],
            SendEnd::Cancelled(VarInt::from_u32(ERR_CANCELLED)),
            "cancelled",
        ),
    ];
    let log = Arc::new(build_request_log());
    let now = Instant::now();
    for (is_open_app, heads, end, result) in rows {
        let mut record = RequestRecord::new(log.clone(), String::new(), "", is_open_app, now, None);
        for head in &heads {
            record.record_head(head, now);
        }
        record.end = end;
        assert_eq!(record.result_label(), result, "{is_open_app} {heads:?} {end:?}");
    }
}

#[test]
fn a_path_past_256_bytes_is_cut_at_a_character() {
    let whole = "a".repeat(MAX_PATH_BYTES);
    assert_eq!(cut_path(&whole), whole);
    let kept = "a".repeat(MAX_PATH_BYTES - 1);
    assert_eq!(cut_path(&format!("{kept}\u{3c6}")), format!("{kept}..."));
}

fn build_request_log() -> RequestLog {
    let limits = ServerLimits::default();
    let shared = SharedLimits::new(limits, &build_test_sizing(&limits), NOW + 3600, NOW);
    RequestLog::new(Arc::new(Log::start(io::sink(), false).unwrap()), shared)
}
