use std::time::Duration;

use super::*;

const KIB: usize = 1 << 10;
const MIB: usize = 1 << 20;
const CAP: usize = 512 * MIB;
const LIMIT: usize = CAP + 1;
const SMALL_ASK: usize = 64 * KIB;
const LARGE_ASK: usize = 16 * MIB;
const FIRST_WINDOW: u64 = 10;

#[test]
fn a_request_parked_at_0_starts_the_clock_at_1_g_and_reads_level_1_at_2_g_and_level_2_at_3_g() {
    let start = Instant::now();
    let clock = Clock::new();
    let at = |seconds| calculate_window(start, start + Duration::from_secs(seconds));
    assert_eq!(at(0), 1);
    assert!(clock.assert_starved(at(1), LIMIT, SMALL_ASK, 0));
    assert_eq!(read_state(&clock), (true, 0));
    clock.step(at(2));
    assert!(!clock.assert_starved(at(2), LIMIT, SMALL_ASK, 0));
    assert_eq!(read_state(&clock), (true, 1));
    clock.step(at(3));
    assert_eq!(read_state(&clock), (true, 2));
}

#[test]
fn the_level_rises_while_asserted_stops_at_8_and_falls_to_a_stopped_clock() {
    let clock = Clock::new();
    let mut window = FIRST_WINDOW;
    clock.assert_starved(window, LIMIT, SMALL_ASK, 0);
    for level in (1..=MAX_LEVEL).chain([MAX_LEVEL]) {
        window += 1;
        clock.step(window);
        clock.assert_starved(window, LIMIT, SMALL_ASK, 0);
        assert_eq!(read_state(&clock), (true, level));
    }
    window += 1;
    clock.step(window);
    assert_eq!(read_state(&clock), (true, MAX_LEVEL));
    for level in (1..MAX_LEVEL).rev() {
        window += 1;
        clock.step(window);
        assert_eq!(read_state(&clock), (true, level));
        assert_eq!(clock.pass_below(), usize::MAX);
    }
    window += 1;
    clock.step(window);
    assert_eq!(read_state(&clock), (false, 0));
}

#[test]
fn a_step_across_windows_moves_up_once_for_an_asserted_first_window_and_down_for_each_after_it() {
    let clock = build_clock_at_level(5);
    let window = FIRST_WINDOW + 5;
    clock.assert_starved(window, LIMIT, SMALL_ASK, 0);
    clock.step(window + 3);
    assert_eq!(read_state(&clock), (true, 4));
    assert_eq!(clock.active_level(usize::MAX), 0);
    assert_eq!(read_asks(&clock), (usize::MAX, 0));
    clock.assert_starved(window + 3, LIMIT, LARGE_ASK, 0);
    clock.step(window + 4);
    assert_eq!(read_state(&clock), (true, 5));
    assert_eq!(clock.pass_below(), LIMIT - LARGE_ASK);
    assert_eq!(clock.active_level(LIMIT - LARGE_ASK), 5);
    clock.assert_starved(window + 4, LIMIT, SMALL_ASK, 0);
    clock.step(window + 12);
    assert_eq!(read_state(&clock), (false, 0));
    assert_eq!(clock.pass_below(), usize::MAX);
    let state = clock.state.lock().unwrap();
    assert_eq!(
        (
            state.window,
            state.asserted_window,
            state.limit,
            state.demand
        ),
        (window + 12, 0, usize::MAX, 0),
        "a stopped clock keeps its window and clears the asks"
    );
}

#[test]
fn an_assertion_for_the_window_before_a_stop_starts_the_clock_in_the_window_it_stopped_in() {
    let clock = build_clock_at_level(1);
    let stopped_in = FIRST_WINDOW + 2;
    clock.step(stopped_in);
    assert_eq!(read_state(&clock), (false, 0));
    assert!(clock.assert_starved(stopped_in - 1, LIMIT, 0, 0));
    clock.step(stopped_in);
    assert_eq!(read_state(&clock), (true, 0));
    clock.step(stopped_in + 1);
    assert_eq!(read_state(&clock), (true, 1));
    assert_eq!(clock.active_level(0), 1);
    assert_eq!(clock.pass_below(), LIMIT, "a demand of 0 keeps the limit");
}

#[test]
fn an_assertion_ahead_of_a_running_clock_steps_it_there_and_counts_for_the_next_step() {
    let clock = build_clock_at_level(3);
    let window = FIRST_WINDOW + 3;
    clock.assert_starved(window, LIMIT, SMALL_ASK, 0);
    assert!(!clock.assert_starved(window + 2, LIMIT, LARGE_ASK, 0));
    assert_eq!(read_state(&clock), (true, 3));
    clock.step(window + 3);
    assert_eq!(read_state(&clock), (true, 4));
    assert_eq!(clock.pass_below(), LIMIT - LARGE_ASK);
}

#[test]
fn an_assertion_for_the_window_of_the_clock_changes_no_level() {
    let clock = build_clock_at_level(3);
    clock.assert_starved(FIRST_WINDOW + 3, LIMIT, SMALL_ASK, 0);
    assert_eq!(read_state(&clock), (true, 3));
    assert_eq!(clock.state.lock().unwrap().window, FIRST_WINDOW + 3);
}

#[test]
fn an_assertion_starts_a_stopped_clock_at_level_0_once_and_the_next_step_reads_level_1() {
    let clock = Clock::new();
    assert_eq!(read_state(&clock), (false, 0));
    assert!(clock.assert_starved(FIRST_WINDOW, LIMIT, SMALL_ASK, 0));
    assert!(!clock.assert_starved(FIRST_WINDOW, LIMIT, LARGE_ASK, 0));
    assert_eq!(read_state(&clock), (true, 0));
    clock.step(FIRST_WINDOW + 1);
    assert_eq!(read_state(&clock), (true, 1));
}

#[test]
fn two_steps_at_one_boundary_move_the_level_once_and_swap_pass_below_once() {
    let clock = Clock::new();
    clock.assert_starved(FIRST_WINDOW, LIMIT, LARGE_ASK, 0);
    clock.step(FIRST_WINDOW + 1);
    clock.assert_starved(FIRST_WINDOW + 1, LIMIT, SMALL_ASK, 0);
    clock.step(FIRST_WINDOW + 1);
    assert_eq!(read_state(&clock), (true, 1));
    assert_eq!(clock.pass_below(), LIMIT - LARGE_ASK);
    clock.step(FIRST_WINDOW + 2);
    assert_eq!(read_state(&clock), (true, 2));
    assert_eq!(clock.pass_below(), LIMIT - SMALL_ASK);
}

#[test]
fn pass_below_is_the_limit_less_the_sum_of_the_demands_of_the_last_window() {
    let clock = Clock::new();
    clock.assert_starved(FIRST_WINDOW, LIMIT, SMALL_ASK, 0);
    clock.assert_starved(FIRST_WINDOW, LIMIT, LARGE_ASK, 0);
    clock.assert_starved(FIRST_WINDOW, LIMIT, SMALL_ASK, 0);
    clock.step(FIRST_WINDOW + 1);
    let all_three = LIMIT - 2 * SMALL_ASK - LARGE_ASK;
    assert_eq!(clock.pass_below(), all_three);
    clock.assert_starved(FIRST_WINDOW + 1, LIMIT, SMALL_ASK, 0);
    clock.step(FIRST_WINDOW + 2);
    assert_eq!(clock.pass_below(), LIMIT - SMALL_ASK);
    assert_eq!(
        clock.active_level(all_three),
        0,
        "the asks that passed hold no later pass"
    );
    assert_eq!(clock.active_level(LIMIT - SMALL_ASK), 2);
}

#[test]
fn a_window_keeps_the_smallest_limit_of_its_assertions() {
    let clock = Clock::new();
    let waiting_limit = CAP / 2 + 1;
    clock.assert_starved(FIRST_WINDOW, LIMIT, SMALL_ASK, 0);
    clock.assert_starved(FIRST_WINDOW, waiting_limit, LARGE_ASK, 0);
    clock.assert_starved(FIRST_WINDOW, LIMIT, 0, 0);
    clock.step(FIRST_WINDOW + 1);
    assert_eq!(clock.pass_below(), waiting_limit - SMALL_ASK - LARGE_ASK);
}

#[test]
fn a_head_that_needs_more_than_the_sum_of_the_demands_sets_pass_below_with_its_need() {
    let clock = Clock::new();
    clock.assert_starved(FIRST_WINDOW, LIMIT, SMALL_ASK, LARGE_ASK);
    clock.assert_starved(FIRST_WINDOW, LIMIT, SMALL_ASK, 0);
    clock.step(FIRST_WINDOW + 1);
    assert_eq!(clock.pass_below(), LIMIT - LARGE_ASK);
    clock.assert_starved(FIRST_WINDOW + 1, LIMIT, LARGE_ASK + SMALL_ASK, LARGE_ASK);
    clock.step(FIRST_WINDOW + 2);
    assert_eq!(
        clock.pass_below(),
        LIMIT - LARGE_ASK - SMALL_ASK,
        "the sum of the demands past the need of the head"
    );
    clock.step(FIRST_WINDOW + 3);
    clock.assert_starved(FIRST_WINDOW + 3, LIMIT, SMALL_ASK, 0);
    clock.step(FIRST_WINDOW + 4);
    assert_eq!(
        clock.pass_below(),
        LIMIT - SMALL_ASK,
        "a step clears the need of the head"
    );
}

#[test]
fn demands_past_the_limit_give_a_value_of_0_that_every_counter_reaches() {
    let clock = build_clock_at_level(1);
    clock.assert_starved(FIRST_WINDOW + 1, LIMIT, usize::MAX, 0);
    clock.assert_starved(FIRST_WINDOW + 1, LIMIT, SMALL_ASK, 0);
    clock.step(FIRST_WINDOW + 2);
    assert_eq!(read_state(&clock), (true, 2));
    assert_eq!(clock.pass_below(), 0);
    assert_eq!(clock.active_level(0), 2);
}

#[test]
fn a_level_that_decays_to_1_allows_no_pass_and_a_level_1_asserted_in_the_last_window_allows_one() {
    let decayed = build_clock_at_level(2);
    decayed.step(FIRST_WINDOW + 3);
    assert_eq!(read_state(&decayed), (true, 1));
    assert_eq!(decayed.active_level(CAP), 0);
    let asserted = build_clock_at_level(1);
    assert_eq!(asserted.active_level(0), 1);
}

#[test]
fn at_level_2_a_pass_stops_once_the_counter_is_under_pass_below() {
    let clock = build_clock_at_level(2);
    let pass_below = clock.pass_below();
    assert_eq!(pass_below, LIMIT - SMALL_ASK);
    assert_eq!(clock.active_level(CAP), 2);
    assert_eq!(clock.active_level(pass_below), 2);
    assert_eq!(clock.active_level(pass_below - 1), 0);
}

#[test]
fn an_assertion_for_the_window_before_made_after_another_thread_stepped_counts_for_the_next_step() {
    let clock = build_clock_at_level(1);
    clock.assert_starved(FIRST_WINDOW + 1, LIMIT, SMALL_ASK, 0);
    clock.step(FIRST_WINDOW + 2);
    assert_eq!(read_state(&clock), (true, 2));
    clock.assert_starved(FIRST_WINDOW + 1, LIMIT, LARGE_ASK, 0);
    clock.step(FIRST_WINDOW + 3);
    assert_eq!(read_state(&clock), (true, 3));
    assert_eq!(clock.pass_below(), LIMIT - LARGE_ASK);
}

#[test]
fn a_level_4_scope_under_pass_below_lends_no_level_beside_a_scope_at_level_1() {
    let server = build_clock_at_level(4);
    let address = build_clock_at_level(1);
    let server_used = server.pass_below() - 1;
    assert_eq!(server.active_level(server_used), 0);
    assert_eq!(address.active_level(0), 1);
    assert_eq!(
        server
            .active_level(server_used)
            .max(address.active_level(0)),
        1
    );
}

/// A clock started in `FIRST_WINDOW` and asserted with `SMALL_ASK` in every window up to `level`, so it reads
/// `level` in window `FIRST_WINDOW + level` with `pass_below` at `LIMIT - SMALL_ASK`.
fn build_clock_at_level(level: u32) -> Clock {
    let clock = Clock::new();
    clock.assert_starved(FIRST_WINDOW, LIMIT, SMALL_ASK, 0);
    for window in FIRST_WINDOW + 1..=FIRST_WINDOW + u64::from(level) {
        clock.step(window);
        if window < FIRST_WINDOW + u64::from(level) {
            clock.assert_starved(window, LIMIT, SMALL_ASK, 0);
        }
    }
    assert_eq!(read_state(&clock), (true, level));
    clock
}

fn read_state(clock: &Clock) -> (bool, u32) {
    (clock.is_running(), clock.level())
}

fn read_asks(clock: &Clock) -> (usize, usize) {
    let state = clock.state.lock().unwrap();
    (state.limit, state.demand)
}
