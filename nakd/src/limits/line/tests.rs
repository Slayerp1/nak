use std::collections::VecDeque;

use super::*;

const KIB: usize = 1 << 10;
const MIB: usize = 1 << 20;
const SMALL: usize = 64 * KIB;
const LARGE: usize = 16 * MIB;
const MODEL_TRACKED_IPS: usize = 16_384;
const MODEL_FIRST_HONEST_WAVE: u64 = 6;
const MODEL_ROW: ModelRow = ModelRow {
    cap_mib: 256,
    large_stallers: 0,
    small_stallers: 0,
    burner_rate: 0,
    busy_rate: 0,
    waves: 66,
    has_fresh_canary: false,
};

#[test]
fn asks_of_0_b_of_three_addresses_pass_one_each_in_turn() {
    let mut line = GateLine::new(MODEL_TRACKED_IPS);
    for address in 1..=3 {
        for _ in 0..3 {
            line.enter(IpKey::V4(address), 0, |_| false, address);
        }
    }
    assert_eq!(collect_passes(&mut line), [1, 2, 3, 1, 2, 3, 1, 2, 3]);
}

#[test]
fn an_address_granted_16_mib_waits_behind_a_first_ask_of_64_kib_of_another_address() {
    let mut line = GateLine::new(MODEL_TRACKED_IPS);
    line.enter(IpKey::V4(1), LARGE, |_| false, "granted");
    line.enter(IpKey::V4(1), LARGE, |_| false, "second");
    assert_eq!(line.pass_head(|_| false), Some("granted"));
    line.enter(IpKey::V4(2), SMALL, |_| false, "small");
    assert_eq!(collect_passes(&mut line), ["small", "second"]);
}

#[test]
fn a_tie_on_finish_goes_to_the_smaller_seq() {
    let mut line = GateLine::new(MODEL_TRACKED_IPS);
    line.enter(IpKey::V4(1), 10, |_| false, "first");
    let earlier = line.enter(IpKey::V4(1), 10, |_| false, "earlier seq");
    line.enter(IpKey::V4(2), 20, |_| false, "later seq");
    assert_eq!(line.pass_head(|_| false), Some("first"));
    let head = line.head().unwrap();
    assert_eq!((head.key, head.seq), (IpKey::V4(1), earlier));
    let tie = line.entries[&IpKey::V4(2)].finish;
    assert_eq!(line.entries[&IpKey::V4(1)].finish, tie);
}

#[test]
fn a_tie_on_finish_goes_to_an_address_without_running_work_and_a_cancelled_front_keeps_the_flag_of_its_address() {
    let (busy, idle, late) = (IpKey::V4(1), IpKey::V4(2), IpKey::V4(3));
    let mut line = GateLine::new(MODEL_TRACKED_IPS);
    let front = line.enter(busy, SMALL, |_| true, "busy front");
    line.enter(busy, SMALL, |_| false, "busy next");
    line.enter(idle, SMALL, |_| false, "idle");
    assert_eq!(line.entries[&busy].finish, line.entries[&idle].finish);
    assert_eq!(line.head().unwrap().payload, "idle");

    let cancelled = line.remove(busy, front).unwrap();
    assert_eq!(cancelled.payload, "busy front");
    line.enter(late, SMALL, |_| false, "late");
    assert_eq!(collect_passes(&mut line), ["idle", "late", "busy next"]);
}

#[test]
fn the_next_front_of_an_address_that_passes_with_running_work_goes_behind_a_new_address_at_its_finish() {
    let (busy, late) = (IpKey::V4(1), IpKey::V4(2));
    let mut line = GateLine::new(MODEL_TRACKED_IPS);
    line.enter(busy, SMALL, |_| false, "first");
    line.enter(busy, SMALL, |_| false, "next");
    assert_eq!(line.pass_head(|_| true), Some("first"));
    line.enter(late, SMALL, |_| false, "late");
    assert_eq!(line.entries[&busy].finish, line.entries[&late].finish);
    assert_eq!(collect_passes(&mut line), ["late", "next"]);
}

#[test]
fn an_address_that_returns_from_idle_without_running_work_wins_a_tie_against_an_earlier_address_with_running_work() {
    let (returning, flagged, keeper) = (IpKey::V4(1), IpKey::V4(2), IpKey::V4(3));
    let mut line = GateLine::new(MODEL_TRACKED_IPS);
    line.enter(returning, SMALL, |_| true, "first");
    line.enter(keeper, 4 * SMALL, |_| false, "keeper");
    let pass = line.pass_head(|_| unreachable!("the flag of an address without a next ask"));
    assert_eq!(pass, Some("first"));
    line.enter(flagged, 2 * SMALL, |_| true, "flagged");
    line.enter(returning, SMALL, |_| false, "returning");
    assert_eq!(line.entries[&returning].finish, line.entries[&flagged].finish);
    assert_eq!(collect_passes(&mut line), ["returning", "flagged", "keeper"]);
}

#[test]
fn a_cleared_flag_moves_the_front_of_its_address_ahead_of_an_address_at_its_finish_with_its_tags_kept() {
    let (busy, idle) = (IpKey::V4(1), IpKey::V4(2));
    let mut line = GateLine::new(MODEL_TRACKED_IPS);
    line.enter(busy, SMALL, |_| true, "busy");
    line.enter(idle, SMALL, |_| false, "idle");
    assert_eq!(line.head().unwrap().payload, "idle");
    let (start, finish) = (line.entries[&busy].start, line.entries[&busy].finish);
    assert!(
        !line.clear_in_flight(idle),
        "an address without the flag keeps its place"
    );
    assert!(line.clear_in_flight(busy));
    assert_eq!((line.entries[&busy].start, line.entries[&busy].finish), (start, finish));
    assert_eq!(collect_passes(&mut line), ["busy", "idle"]);
}

#[test]
fn an_address_that_enters_after_255_small_asks_passed_beside_a_waiting_16_mib_starts_at_its_start() {
    let mut line = GateLine::new(MODEL_TRACKED_IPS);
    line.enter(IpKey::V4(1), SMALL, |_| false, "granted");
    line.enter(IpKey::V4(1), LARGE, |_| false, "large");
    assert_eq!(line.pass_head(|_| false), Some("granted"));
    let waiting_start = line.entries[&IpKey::V4(1)].start;
    assert_eq!(waiting_start, SMALL as u64);
    for _ in 0..LARGE / SMALL - 1 {
        line.enter(IpKey::V4(2), SMALL, |_| false, "small");
        assert_eq!(line.pass_head(|_| false), Some("small"));
    }
    line.enter(IpKey::V4(3), SMALL, |_| false, "third");
    assert_eq!(line.entries[&IpKey::V4(3)].start, waiting_start);
    assert_eq!(collect_passes(&mut line), ["third", "large"]);
}

#[test]
fn a_removal_keeps_last_finish_and_sets_the_flag_when_the_head_changes() {
    let (a, b, c, d) = (IpKey::V4(1), IpKey::V4(2), IpKey::V4(3), IpKey::V4(4));
    let mut line = GateLine::new(MODEL_TRACKED_IPS);
    line.enter(a, SMALL, |_| false, "a1");
    let a2 = line.enter(a, SMALL, |_| false, "a2");
    let a3 = line.enter(a, SMALL, |_| false, "a3");
    let b1 = line.enter(b, LARGE, |_| false, "b1");
    let b2 = line.enter(b, SMALL, |_| false, "b2");
    let c1 = line.enter(c, MIB, |_| false, "c1");
    assert_eq!(line.pass_head(|_| false), Some("a1"));
    let last_finish = |line: &GateLine<&str>, key: IpKey| line.entries[&key].last_finish;
    let granted = last_finish(&line, a);
    assert_eq!(granted, SMALL as u64);

    let behind = line.remove(a, a3).unwrap();
    assert_eq!((behind.payload, behind.changes_head), ("a3", false));
    assert_eq!(line.head().unwrap().seq, a2);
    assert_eq!(last_finish(&line, a), granted);

    let front = line.remove(c, c1).unwrap();
    assert_eq!((front.payload, front.changes_head), ("c1", false));
    assert_eq!(line.head().unwrap().seq, a2);

    let head = line.remove(a, a2).unwrap();
    assert_eq!((head.payload, head.changes_head), ("a2", true));
    assert_eq!(line.head().unwrap().seq, b1);
    assert_eq!(last_finish(&line, a), granted);

    let d1 = line.enter(d, 4 * MIB, |_| false, "d1");
    assert_eq!(line.head().unwrap().seq, d1);
    let large = line.remove(b, b1).unwrap();
    assert_eq!((large.payload, large.changes_head), ("b1", true));
    assert_eq!(line.head().unwrap().seq, b2);
    assert_eq!(last_finish(&line, b), 0);

    assert!(line.remove(a, a3).is_none());
    assert!(line.remove(IpKey::V4(9), b2).is_none());
    let small = line.remove(b, b2).unwrap();
    assert_eq!((small.payload, small.changes_head), ("b2", true));
    let last = line.remove(d, d1).unwrap();
    assert_eq!((last.payload, last.changes_head), ("d1", true));
    assert!(line.is_empty());
}

#[test]
fn a_removal_of_the_asks_of_one_worker_at_an_address_keeps_the_ask_of_another_worker_there_and_tags_it_as_the_front() {
    let mut line = GateLine::new(MODEL_TRACKED_IPS);
    let shared = IpKey::V4(1);
    line.enter(shared, SMALL, |_| false, (0, "older"));
    let kept = line.enter(shared, SMALL, |_| false, (1, "other worker"));
    line.enter(shared, LARGE, |_| false, (0, "younger"));
    line.enter(IpKey::V4(2), 2 * SMALL, |_| false, (0, "third address"));
    assert_eq!(line.head().unwrap().payload, (0, "older"));

    let removed = line.remove_asks(shared, |&(worker, _)| worker == 0);
    assert_eq!(removed, [(0, "older"), (0, "younger")]);
    assert_eq!(line.len(), 2);
    let entry = &line.entries[&shared];
    assert_eq!((entry.last_finish, entry.start, entry.finish), (0, 0, SMALL as u64));
    let head = line.head().unwrap();
    assert_eq!((head.key, head.seq), (shared, kept));
    assert!(line.remove_asks(shared, |&(worker, _)| worker == 0).is_empty());
    assert_eq!(collect_passes(&mut line), [(1, "other worker"), (0, "third address")]);
}

#[test]
fn a_full_map_loses_its_idle_entry_with_the_smallest_last_finish_to_a_new_address_which_starts_at_it() {
    let mut line = GateLine::new(3);
    line.enter(IpKey::V4(1), 1000, |_| false, 1);
    line.enter(IpKey::V4(2), 10, |_| false, 2);
    line.enter(IpKey::V4(3), 20, |_| false, 3);
    assert_eq!(collect_some_passes(&mut line, 2), [2, 3]);
    assert_eq!(line.entry_count(), 3);

    line.enter(IpKey::V4(4), 30, |_| false, 4);
    assert_eq!(collect_keys(&line), [IpKey::V4(1), IpKey::V4(3), IpKey::V4(4)]);
    assert_eq!(line.forgotten_finish, 10);
    assert_eq!(line.entries[&IpKey::V4(4)].start, 10);

    line.enter(IpKey::V4(3), 40, |_| false, 3);
    line.enter(IpKey::V4(5), 50, |_| false, 5);
    assert_eq!(
        collect_keys(&line),
        [IpKey::V4(1), IpKey::V4(3), IpKey::V4(4), IpKey::V4(5)]
    );
    assert_eq!(line.len(), 4);
}

#[test]
fn a_heavy_idle_address_stays_remembered_while_lighter_ones_leave_and_returns_at_its_own_last_finish() {
    let (waiting, heavy) = (IpKey::V4(1), IpKey::V4(2));
    let mut line = GateLine::new(3);
    line.enter(waiting, 4 * LARGE, |_| false, 1);
    line.enter(heavy, LARGE, |_| false, 2);
    line.enter(IpKey::V4(10), SMALL, |_| false, 10);
    assert_eq!(collect_some_passes(&mut line, 2), [10, 2]);
    let granted = line.entries[&heavy].last_finish;
    for light in 11..14 {
        line.enter(IpKey::V4(light), SMALL, |_| false, light);
        assert_eq!(line.pass_head(|_| false), Some(light));
        assert_eq!(collect_keys(&line), [waiting, heavy, IpKey::V4(light)]);
    }
    assert!(line.forgotten_finish < granted);
    let light_finish = line.forgotten_finish;
    line.enter(heavy, SMALL, |_| false, 2);
    assert_eq!(line.entries[&heavy].start, granted);
    assert_eq!(line.forgotten_finish, light_finish);

    line.enter(IpKey::V4(20), 4 * LARGE, |_| false, 20);
    line.enter(IpKey::V4(21), 4 * LARGE, |_| false, 21);
    assert_eq!(line.entry_count(), 4);
    assert_eq!(line.pass_head(|_| false), Some(2));
    let past_bound = line.forgotten_finish;
    assert!(!line.entries.contains_key(&heavy));
    assert_eq!(past_bound, granted + SMALL as u64);
    line.enter(heavy, SMALL, |_| false, 2);
    assert_eq!(line.entries[&heavy].start, past_bound);
}

#[test]
fn addresses_with_waiting_asks_pass_the_bound_and_the_map_returns_within_it_as_they_are_served() {
    let mut line = GateLine::new(3);
    line.enter(IpKey::V4(1), 1000, |_| false, 1);
    for address in 2..7 {
        line.enter(IpKey::V4(address), 10, |_| false, address);
    }
    assert_eq!(line.entry_count(), 6);
    let survivors: [&[u32]; 5] = [&[1, 3, 4, 5, 6], &[1, 4, 5, 6], &[1, 5, 6], &[1, 5, 6], &[1, 5, 6]];
    for (address, expected) in (2..7).zip(survivors) {
        assert_eq!(line.pass_head(|_| false), Some(address));
        let expected: Vec<IpKey> = expected.iter().map(|&key| IpKey::V4(key)).collect();
        assert_eq!(collect_keys(&line), expected);
        assert_eq!(line.entry_count(), expected.len());
    }
}

#[test]
fn behind_a_waiting_ask_of_16_mib_with_the_map_full_two_addresses_that_ask_64_kib_in_turn_let_it_pass() {
    let max_entries = 16;
    let mut line = GateLine::new(max_entries);
    line.enter(IpKey::V4(1), LARGE, |_| false, "large");
    for address in 2..=max_entries as u32 {
        line.enter(IpKey::V4(address), SMALL, |_| false, "filler");
        assert_eq!(line.pass_head(|_| false), Some("filler"));
    }
    assert_eq!(line.entry_count(), max_entries);
    let askers = [IpKey::V4(100), IpKey::V4(101)];
    let mut passes = 0;
    for round in 0..4 * (LARGE / SMALL) {
        line.enter(askers[round % 2], SMALL, |_| false, "small");
        assert_bound_holds(&line, max_entries);
        passes += 1;
        if line.pass_head(|_| false) == Some("large") {
            break;
        }
        assert_bound_holds(&line, max_entries);
    }
    assert_eq!(passes, 509);
}

#[test]
fn an_empty_line_clears_its_map_its_sets_its_clock_and_its_forgotten_finish_and_keeps_counting_seq() {
    let mut line = GateLine::new(2);
    line.enter(IpKey::V4(1), SMALL, |_| false, 1);
    line.enter(IpKey::V4(1), SMALL, |_| false, 1);
    assert_eq!(line.pass_head(|_| false), Some(1));
    line.enter(IpKey::V4(2), SMALL, |_| false, 2);
    assert_eq!(line.pass_head(|_| false), Some(1));
    let last_seq = line.enter(IpKey::V4(3), SMALL, |_| false, 3);
    assert!(line.vtime > 0 && line.forgotten_finish > 0);
    collect_passes(&mut line);
    assert_empty(&line);

    let first = line.enter(IpKey::V4(1), SMALL, |_| false, 1);
    assert!(first > last_seq);
    let second = line.enter(IpKey::V4(2), LARGE, |_| false, 2);
    line.remove(IpKey::V4(1), first);
    line.remove(IpKey::V4(2), second);
    assert_empty(&line);
    assert!(line.enter(IpKey::V4(3), SMALL, |_| false, 3) > second);
}

#[test]
fn the_model_of_one_thread_serves_the_canary_at_once_and_the_ask_of_16_mib_within_the_waits_of_its_table() {
    assert_waits(
        ModelRow {
            large_stallers: 16,
            ..MODEL_ROW
        },
        1,
    );
    assert_waits(
        ModelRow {
            large_stallers: 120,
            ..MODEL_ROW
        },
        6,
    );
    assert_waits(
        ModelRow {
            large_stallers: 500,
            waves: 120,
            ..MODEL_ROW
        },
        29,
    );
    assert_waits(
        ModelRow {
            cap_mib: 512,
            large_stallers: 120,
            ..MODEL_ROW
        },
        2,
    );
    assert_waits(
        ModelRow {
            large_stallers: 60,
            small_stallers: 60,
            ..MODEL_ROW
        },
        6,
    );
    assert_waits(
        ModelRow {
            small_stallers: 120,
            ..MODEL_ROW
        },
        7,
    );
    assert_waits(
        ModelRow {
            large_stallers: 120,
            burner_rate: 300,
            has_fresh_canary: true,
            ..MODEL_ROW
        },
        6,
    );
    assert_waits(
        ModelRow {
            large_stallers: 120,
            burner_rate: 300,
            ..MODEL_ROW
        },
        6,
    );

    let busy = run_model(ModelRow {
        large_stallers: 120,
        busy_rate: 40,
        ..MODEL_ROW
    });
    assert_eq!((busy.busy_served, busy.busy_left), (2127, 313));
    let calm = run_model(ModelRow {
        large_stallers: 120,
        busy_rate: 10,
        ..MODEL_ROW
    });
    assert_eq!((calm.busy_served, calm.busy_left, calm.busy_longest_wait), (610, 0, 0));
}

fn collect_passes<T>(line: &mut GateLine<T>) -> Vec<T> {
    std::iter::from_fn(|| line.pass_head(|_| false)).collect()
}

fn collect_some_passes<T>(line: &mut GateLine<T>, count: usize) -> Vec<T> {
    (0..count).filter_map(|_| line.pass_head(|_| false)).collect()
}

fn collect_keys<T>(line: &GateLine<T>) -> Vec<IpKey> {
    let mut keys: Vec<IpKey> = line.entries.keys().copied().collect();
    keys.sort();
    keys
}

fn assert_empty<T>(line: &GateLine<T>) {
    assert!(line.is_empty());
    assert_eq!(line.len(), 0);
    assert_eq!(line.entry_count(), 0);
    assert!(line.by_finish.is_empty() && line.by_start.is_empty() && line.by_idle.is_empty());
    assert_eq!((line.vtime, line.forgotten_finish), (0, 0));
}

fn assert_bound_holds<T>(line: &GateLine<T>, max_entries: usize) {
    assert!(line.by_idle.is_empty() || line.entry_count() <= max_entries);
}

fn assert_waits(row: ModelRow, large_longest_wait: u64) {
    let outcome = run_model(row);
    assert_eq!(outcome.canary_unserved, 0, "{row:?}");
    assert_eq!(outcome.canary_longest_wait, Some(0), "{row:?}");
    assert_eq!(outcome.large_longest_wait, Some(large_longest_wait), "{row:?}");
}

fn run_model(row: ModelRow) -> ModelOutcome {
    let cap = row.cap_mib * MIB;
    let mut server = ModelServer {
        line: GateLine::new(MODEL_TRACKED_IPS),
        addresses: Vec::new(),
        cap,
        share: (cap / 8).max(LARGE + SMALL),
        used: 0,
        wave: 0,
    };
    let mut stallers: Vec<usize> = (0..row.large_stallers).map(|_| server.add(LARGE, true)).collect();
    stallers.extend((0..row.small_stallers).map(|_| server.add(SMALL, true)));
    let burner = server.add(SMALL, false);
    let busy = server.add(SMALL, false);
    let honest = server.add(LARGE, true);
    let mut canary = server.add(SMALL, false);
    let mut canaries = vec![canary];

    server.refill(&stallers);
    server.step();
    server.refill(&stallers);
    for wave in 1..=row.waves {
        server.wave = wave;
        if wave >= MODEL_FIRST_HONEST_WAVE {
            for _ in 0..row.burner_rate {
                server.ask(burner);
            }
            for _ in 0..row.busy_rate {
                server.ask(busy);
            }
            if row.has_fresh_canary {
                canary = server.add(SMALL, false);
                canaries.push(canary);
            }
            if server.addresses[canary].asked.is_empty() {
                server.ask(canary);
            }
            let large = &server.addresses[honest];
            if large.asked.is_empty() && large.held == 0 {
                server.ask(honest);
            }
            server.step();
        }
        server.free_stalled();
        server.step();
        server.refill(&stallers);
        server.step();
    }
    let canary_waits = canaries
        .iter()
        .flat_map(|&index| server.addresses[index].waits.iter().copied());
    ModelOutcome {
        canary_longest_wait: canary_waits.max(),
        canary_unserved: canaries.iter().map(|&index| server.addresses[index].asked.len()).sum(),
        large_longest_wait: server.addresses[honest].waits.iter().copied().max(),
        busy_served: server.addresses[busy].waits.len(),
        busy_longest_wait: server.addresses[busy].waits.iter().copied().max().unwrap_or(0),
        busy_left: server.addresses[busy].asked.len(),
    }
}

#[rustfmt::skip]
#[derive(Copy, Clone, Debug)]
struct ModelRow {
    cap_mib          : usize,
    large_stallers   : usize,
    small_stallers   : usize,
    burner_rate      : usize,
    busy_rate        : usize,
    waves            : u64,
    has_fresh_canary : bool,
}

#[rustfmt::skip]
struct ModelOutcome {
    canary_longest_wait : Option<u64>,
    canary_unserved     : usize,
    large_longest_wait  : Option<u64>,
    busy_served         : usize,
    busy_longest_wait   : u64,
    busy_left           : usize,
}

#[rustfmt::skip]
struct ModelServer {
    line      : GateLine<usize>,
    addresses : Vec<ModelAddress>,
    cap       : usize,
    share     : usize,
    used      : usize,
    wave      : u64,
}

impl ModelServer {
    fn add(&mut self, need: usize, stalls: bool) -> usize {
        self.addresses.push(ModelAddress {
            need,
            stalls,
            held: 0,
            asked: VecDeque::new(),
            waits: Vec::new(),
        });
        self.addresses.len() - 1
    }

    fn ask(&mut self, index: usize) -> bool {
        let address = &mut self.addresses[index];
        if address.stalls && address.held + address.need * (address.asked.len() + 1) > self.share {
            return false;
        }
        address.asked.push_back(self.wave);
        self.line.enter(IpKey::V4(index as u32), address.need, |_| false, index);
        true
    }

    fn refill(&mut self, stallers: &[usize]) {
        for &index in stallers {
            while self.ask(index) {}
        }
    }

    fn step(&mut self) {
        while let Some(head) = self.line.head() {
            if self.used + head.need > self.cap {
                return;
            }
            let index = self.line.pass_head(|_| false).unwrap();
            let address = &mut self.addresses[index];
            let asked = address.asked.pop_front().unwrap();
            address.waits.push(self.wave - asked);
            if address.stalls {
                self.used += address.need;
                address.held += address.need;
            }
        }
    }

    fn free_stalled(&mut self) {
        for address in &mut self.addresses {
            self.used -= address.held;
            address.held = 0;
        }
    }
}

#[rustfmt::skip]
struct ModelAddress {
    need   : usize,
    stalls : bool,
    held   : usize,
    asked  : VecDeque<u64>,
    waits  : Vec<u64>,
}
