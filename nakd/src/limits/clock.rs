use std::mem;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use super::pace::MAX_LEVEL;

pub(crate) const WINDOW_LEN: Duration = Duration::from_secs(1);

/// The starvation clock of one scope. An assertion and a step take the lock, and the state a pass reads is published
/// in atomics written inside it, so two threads at one boundary move the level once and swap `pass_below` once.
pub(crate) struct Clock {
    state: Mutex<ClockState>,
    is_running: AtomicBool,
    level: AtomicU32,
    pass_below: AtomicUsize,
}

impl Clock {
    pub(super) fn new() -> Self {
        Self {
            state: Mutex::new(ClockState::STOPPED),
            is_running: AtomicBool::new(false),
            level: AtomicU32::new(0),
            pass_below: AtomicUsize::new(usize::MAX),
        }
    }

    /// Records starved asks of `window` that need `demand` bytes under `limit`, behind a head that needs `min_demand`,
    /// and returns whether it started the clock. A window keeps the smallest limit, the sum of the demands and the
    /// largest `min_demand`, so a head younger than one window still sets the room a pass frees. A running clock behind
    /// `window` first steps into it by the rule of `step`, and an assertion for a window the clock already left counts
    /// for the window of the clock.
    pub(super) fn assert_starved(&self, window: u64, limit: usize, demand: usize, min_demand: usize) -> bool {
        let mut state = self.lock_state();
        self.move_to_window(&mut state, window);
        let is_started = !self.is_running.load(Ordering::SeqCst);
        if is_started {
            state.window = window.max(state.window);
            self.level.store(0, Ordering::SeqCst);
            self.is_running.store(true, Ordering::SeqCst);
        }
        state.asserted_window = state.window;
        state.limit = state.limit.min(limit);
        state.demand = state.demand.saturating_add(demand);
        state.min_demand = state.min_demand.max(min_demand);
        is_started
    }

    /// Moves the clock into `window` once, up by one level when the window it leaves was asserted and down by one for
    /// each window after that. It takes `pass_below` from the asks of the window it leaves when that window is the last
    /// one, the limit less the larger of the demand and `min_demand`, and `usize::MAX` after a quiet window. A clock at
    /// level 0 stops in `window`, so a later assertion for an earlier window starts it there. A running clock stores
    /// `pass_below` before its level, so a reader that sees the new level also sees the new `pass_below`.
    pub(super) fn step(&self, window: u64) {
        let mut state = self.lock_state();
        self.move_to_window(&mut state, window);
    }

    pub(crate) fn is_running(&self) -> bool {
        self.is_running.load(Ordering::SeqCst)
    }

    /// The level a pass applies on this scope with the counter `used`. A level applies while the last window was
    /// asserted, and a level of 2 or more only while `used` is at `pass_below` or over it, so a scope that a pass
    /// brought under its value does not lend its level to an exchange that another scope judges.
    pub(super) fn active_level(&self, used: usize) -> u32 {
        let level = self.level.load(Ordering::SeqCst);
        let pass_below = self.pass_below.load(Ordering::SeqCst);
        let is_active = pass_below < usize::MAX && (level == 1 || used >= pass_below);
        if is_active { level } else { 0 }
    }

    fn move_to_window(&self, state: &mut ClockState, window: u64) {
        if !self.is_running.load(Ordering::SeqCst) || window <= state.window {
            return;
        }
        let level = self.level.load(Ordering::SeqCst);
        let level = if state.asserted_window == state.window {
            (level + 1).min(MAX_LEVEL)
        } else {
            level.saturating_sub(1)
        };
        let quiet_windows = (window - state.window - 1).min(u64::from(MAX_LEVEL)) as u32;
        let level = level.saturating_sub(quiet_windows);
        if level == 0 {
            state.window = window;
            state.asserted_window = 0;
            state.limit = usize::MAX;
            state.demand = 0;
            state.min_demand = 0;
            self.is_running.store(false, Ordering::SeqCst);
            self.level.store(0, Ordering::SeqCst);
            self.pass_below.store(usize::MAX, Ordering::SeqCst);
            return;
        }
        state.window = window;
        let limit = mem::replace(&mut state.limit, usize::MAX);
        let demand = mem::take(&mut state.demand).max(mem::take(&mut state.min_demand));
        let pass_below = if quiet_windows > 0 {
            usize::MAX
        } else {
            limit.saturating_sub(demand)
        };
        self.pass_below.store(pass_below, Ordering::SeqCst);
        self.level.store(level, Ordering::SeqCst);
    }

    #[expect(
        clippy::expect_used,
        reason = "a holder that panicked between its writes leaves the window of the clock off its level and its limits"
    )]
    fn lock_state(&self) -> MutexGuard<'_, ClockState> {
        self.state.lock().expect("clock poisoned")
    }
}

/// The window of `now`, the whole seconds since `start` plus 1, so 0 reads as none.
pub(crate) fn calculate_window(start: Instant, now: Instant) -> u64 {
    let elapsed = now.saturating_duration_since(start).as_nanos() / WINDOW_LEN.as_nanos();
    u64::try_from(elapsed).map_or(u64::MAX, |windows| windows.saturating_add(1))
}

pub(crate) fn calculate_boundary(start: Instant, window: u64) -> Instant {
    start + WINDOW_LEN * u32::try_from(window).unwrap_or(u32::MAX)
}

#[rustfmt::skip]
struct ClockState {
    window          : u64,
    asserted_window : u64,
    limit           : usize,
    demand          : usize,
    min_demand      : usize,
}

impl ClockState {
    const STOPPED: Self = Self {
        window: 0,
        asserted_window: 0,
        limit: usize::MAX,
        demand: 0,
        min_demand: 0,
    };
}

#[cfg(test)]
impl Clock {
    pub(crate) fn level(&self) -> u32 {
        self.level.load(Ordering::SeqCst)
    }

    pub(crate) fn pass_below(&self) -> usize {
        self.pass_below.load(Ordering::SeqCst)
    }

    pub(crate) fn window(&self) -> u64 {
        self.lock_state().window
    }
}

#[cfg(test)]
mod tests;
