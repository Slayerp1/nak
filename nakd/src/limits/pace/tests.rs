use super::*;

const KIB: usize = 1 << 10;
const MIB: usize = 1 << 20;
const SECOND: Duration = Duration::from_secs(1);
const NANOS_PER_SECOND: u64 = 1_000_000_000;
const PACED_STEPS: usize = 51;

#[test]
fn a_stalled_reply_of_16_mib_is_marked_then_kept_after_one_window_and_reset_after_two() {
    let start = Instant::now();
    let mark = build_mark(16 * MIB, 16 * MIB, 0, start);
    assert_eq!(
        judge_pace(None, 16 * MIB, 16 * MIB, 0, start, 0),
        PaceVerdict::Keep(Some(mark))
    );
    assert_eq!(
        judge_pace(Some(mark), 16 * MIB, 16 * MIB, 0, start + SECOND, 1),
        PaceVerdict::Keep(Some(mark))
    );
    assert_eq!(
        judge_pace(Some(mark), 16 * MIB, 16 * MIB, 0, start + 2 * SECOND, 2),
        PaceVerdict::Reset
    );
}

#[test]
fn a_reader_at_a_constant_pace_is_judged_on_its_true_pace() {
    let start = Instant::now();
    for steps in [1, 8, 64, 512] {
        let pending = steps * PACE_STEP;
        let mark = build_mark(pending, pending, 0, start);
        for (need_secs, is_reset) in [(299, false), (301, true)] {
            let step_period = Duration::from_secs(need_secs) / steps as u32;
            let look = start + step_period - Duration::from_nanos(1);
            let expected = if is_reset {
                PaceVerdict::Reset
            } else {
                PaceVerdict::Keep(Some(mark))
            };
            assert_eq!(
                judge_pace(Some(mark), pending, pending, 0, look, 1),
                expected,
                "{steps} steps that need {need_secs} s"
            );
        }
    }
    for (need_secs, reset_at) in [(299, None), (307, Some(6))] {
        assert_eq!(
            find_first_reset_of_paced_reader(start, need_secs),
            reset_at,
            "a backlog that needs {need_secs} s"
        );
    }
}

#[test]
fn the_allowance_halves_at_each_level_from_300_s_to_2_34_s() {
    let start = Instant::now();
    let mark = build_mark(3 * PACE_STEP, 3 * PACE_STEP, 0, start);
    for level in 1..=MAX_LEVEL {
        let allowance = FINISH_ALLOWANCE / (1 << (level - 1));
        let inside = start + allowance;
        assert_eq!(
            judge_pace(
                Some(mark),
                2 * PACE_STEP,
                3 * PACE_STEP,
                PACE_STEP,
                inside,
                level
            ),
            PaceVerdict::Keep(Some(PaceMark {
                had_step: true,
                ..build_mark(2 * PACE_STEP, 3 * PACE_STEP, PACE_STEP, inside)
            })),
            "level {level}"
        );
        assert_eq!(
            judge_pace(
                Some(mark),
                2 * PACE_STEP,
                3 * PACE_STEP,
                PACE_STEP,
                inside + Duration::from_nanos(1),
                level
            ),
            PaceVerdict::Reset,
            "level {level}"
        );
    }
    assert_eq!(
        FINISH_ALLOWANCE / (1 << (MAX_LEVEL - 1)),
        Duration::from_micros(2_343_750)
    );
    assert_eq!(
        judge_pace(
            Some(mark),
            3 * PACE_STEP,
            3 * PACE_STEP,
            0,
            start + 1000 * SECOND,
            0
        ),
        PaceVerdict::Keep(Some(mark))
    );
}

#[test]
fn a_stalled_holder_of_64_kib_is_kept_through_level_6_and_reset_at_level_7() {
    let start = Instant::now();
    let mark = build_mark(64 * KIB, 64 * KIB, 0, start);
    for level in 1..=6 {
        assert_eq!(
            judge_pace(
                Some(mark),
                64 * KIB,
                64 * KIB,
                0,
                start + level * SECOND,
                level
            ),
            PaceVerdict::Keep(Some(mark)),
            "level {level}"
        );
    }
    assert_eq!(
        judge_pace(Some(mark), 64 * KIB, 64 * KIB, 0, start + 7 * SECOND, 7),
        PaceVerdict::Reset
    );
}

#[test]
fn an_empty_queue_holds_no_mark_and_bytes_marked_at_one_look_are_judged_at_the_next() {
    let start = Instant::now();
    let mark = build_mark(64 * KIB, 64 * KIB, 0, start);
    assert_eq!(
        judge_pace(Some(mark), 0, 0, 64 * KIB, start + SECOND, MAX_LEVEL),
        PaceVerdict::Keep(None)
    );
    let look = start + 2 * SECOND;
    let pushed = build_mark(2 * MIB, 2 * MIB, 64 * KIB, look);
    assert_eq!(
        judge_pace(None, 2 * MIB, 2 * MIB, 64 * KIB, look, MAX_LEVEL),
        PaceVerdict::Keep(Some(pushed))
    );
    assert_eq!(
        judge_pace(
            Some(pushed),
            2 * MIB,
            2 * MIB,
            64 * KIB,
            look + SECOND,
            MAX_LEVEL
        ),
        PaceVerdict::Reset
    );
}

#[test]
fn bytes_that_arrive_on_a_stalled_mark_count_from_the_next_look_with_the_time_of_the_mark() {
    let start = Instant::now();
    let mark = build_mark(100 * PACE_STEP, 100 * PACE_STEP, 0, start);
    let grown = PaceMark {
        pending: 200 * PACE_STEP,
        held: 200 * PACE_STEP,
        ..mark
    };
    assert_eq!(
        judge_pace(
            Some(mark),
            200 * PACE_STEP,
            200 * PACE_STEP,
            0,
            start + 2 * SECOND,
            1
        ),
        PaceVerdict::Keep(Some(grown))
    );
    assert_eq!(
        judge_pace(
            Some(grown),
            200 * PACE_STEP,
            200 * PACE_STEP,
            0,
            start + 3 * SECOND,
            1
        ),
        PaceVerdict::Reset
    );
}

#[test]
fn moved_past_the_pending_of_the_mark_keeps_the_exchange_and_the_largest_values_fit_u128() {
    let start = Instant::now();
    let mark = build_mark(64 * KIB, 64 * KIB, 0, start);
    let look = start + 1000 * SECOND;
    assert_eq!(
        judge_pace(Some(mark), 64 * KIB, 64 * KIB, MIB, look, MAX_LEVEL),
        PaceVerdict::Keep(Some(PaceMark {
            had_step: true,
            ..build_mark(64 * KIB, 64 * KIB, MIB, look)
        }))
    );
    let largest = build_mark(16 * MIB, 16 * MIB, 0, start);
    assert_eq!(
        judge_pace(
            Some(largest),
            16 * MIB,
            16 * MIB,
            0,
            start + 60 * SECOND,
            MAX_LEVEL
        ),
        PaceVerdict::Reset
    );
}

#[test]
fn a_mark_reads_held_until_a_look_finds_a_step_and_the_bytes_left_at_the_one_look_after_that_step()
{
    let start = Instant::now();
    let look = start + SECOND;
    let unstepped = build_mark(KIB, 16 * MIB, 15 * MIB, start);
    let stepped = PaceMark {
        had_step: true,
        ..unstepped
    };
    let before_step = PaceMark {
        pending: KIB + PACE_STEP,
        delivered: 15 * MIB - PACE_STEP,
        ..unstepped
    };
    let trickle = 512;
    let cases = [
        (
            "a first mark",
            None,
            0,
            MAX_LEVEL,
            PaceVerdict::Keep(Some(PaceMark {
                at: look,
                ..unstepped
            })),
        ),
        (
            "a step",
            Some(before_step),
            0,
            1,
            PaceVerdict::Keep(Some(PaceMark {
                at: look,
                ..stepped
            })),
        ),
        (
            "a look under a step after a step",
            Some(stepped),
            trickle,
            2,
            PaceVerdict::Keep(Some(unstepped)),
        ),
        (
            "two looks under a step",
            Some(unstepped),
            trickle,
            2,
            PaceVerdict::Reset,
        ),
    ];
    for (case, mark, moved, level, verdict) in cases {
        assert_eq!(
            judge_pace(mark, KIB - moved, 16 * MIB, 15 * MIB + moved, look, level),
            verdict,
            "{case}"
        );
    }
}

#[test]
fn a_holder_of_60_kib_that_moves_one_byte_a_window_is_kept_through_level_6_and_reset_at_level_7() {
    let start = Instant::now();
    let held = 60 * KIB;
    let mut mark = judge_mark(judge_pace(None, held, held, 0, start, 0));
    for level in 1..=6 {
        let moved = level as usize;
        let look = start + level * SECOND;
        mark = judge_mark(judge_pace(
            Some(mark),
            held - moved,
            held,
            moved,
            look,
            level,
        ));
    }
    assert_eq!(
        judge_pace(Some(mark), held - 7, held, 7, start + 7 * SECOND, 7),
        PaceVerdict::Reset
    );
}

#[test]
fn a_reader_whose_mark_was_taken_again_with_under_64_kib_left_is_kept_at_level_8_while_its_last_ack_is_in_flight()
 {
    let start = Instant::now();
    let before = build_mark(PACE_STEP + 1, 16 * MIB, 16 * MIB - PACE_STEP - 1, start);
    let look = start + SECOND;
    let last = judge_mark(judge_pace(
        Some(before),
        1,
        16 * MIB,
        16 * MIB - 1,
        look,
        MAX_LEVEL,
    ));
    assert_eq!(
        judge_pace(
            Some(last),
            1,
            16 * MIB,
            16 * MIB - 1,
            look + SECOND,
            MAX_LEVEL
        ),
        PaceVerdict::Keep(Some(PaceMark {
            had_step: false,
            ..last
        }))
    );
}

#[test]
fn a_reader_of_16_mib_at_60_to_90_kib_a_second_at_94_percent_is_kept_at_level_3_across_one_look_without_a_moved_byte()
 {
    let start = Instant::now();
    let total = 16 * MIB;
    let mut delivered = total * 94 / 100;
    let mut mark = build_mark(total - delivered, total, delivered, start);
    let mut second = 0;
    for pace in [90 * KIB, 60 * KIB, 90 * KIB, 0, 90 * KIB, 60 * KIB] {
        second += 1;
        delivered += pace;
        let look = start + Duration::from_secs(second);
        match judge_pace(Some(mark), total - delivered, total, delivered, look, 3) {
            PaceVerdict::Keep(Some(kept)) => mark = kept,
            verdict => panic!("the look of second {second} reads {verdict:?}"),
        }
    }
}

fn build_mark(pending: usize, held: usize, delivered: usize, at: Instant) -> PaceMark {
    PaceMark {
        pending,
        held,
        delivered,
        at,
        had_step: false,
    }
}

fn judge_mark(verdict: PaceVerdict) -> PaceMark {
    match verdict {
        PaceVerdict::Keep(Some(mark)) => mark,
        verdict => panic!("a kept mark, read {verdict:?}"),
    }
}

/// Looks once a second at a reader whose backlog of `PACED_STEPS` steps would finish in `need_secs` at its pace, and
/// returns the second of the first reset, or `None` once its backlog is delivered.
fn find_first_reset_of_paced_reader(start: Instant, need_secs: u64) -> Option<u64> {
    let total = PACED_STEPS * PACE_STEP;
    let need = u128::from(need_secs * NANOS_PER_SECOND);
    let mut kept = Some(build_mark(total, total, 0, start));
    let mut second = 0;
    loop {
        second += 1;
        let elapsed = u128::from(second * NANOS_PER_SECOND);
        let steps = (elapsed * PACED_STEPS as u128 / need).min(PACED_STEPS as u128) as usize;
        let delivered = steps * PACE_STEP;
        let look = start + Duration::from_secs(second);
        match judge_pace(kept, total - delivered, total, delivered, look, 1) {
            PaceVerdict::Reset => return Some(second),
            PaceVerdict::Keep(None) => return None,
            PaceVerdict::Keep(mark) => kept = mark,
        }
    }
}
