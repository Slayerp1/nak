use std::time::{Duration, Instant};

pub(crate) const PACE_STEP: usize = 64 * 1024;
pub(crate) const FINISH_ALLOWANCE: Duration = Duration::from_secs(300);
pub(crate) const MAX_LEVEL: u32 = 8;

/// The bytes an exchange had left for its client, the bytes it kept counted and the bytes it had delivered at the look
/// that set the mark, and whether that look found a step moved.
#[rustfmt::skip]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) struct PaceMark {
    pub(crate) pending   : usize,
    pub(crate) held      : usize,
    pub(crate) delivered : usize,
    pub(crate) at        : Instant,
    pub(crate) had_step  : bool,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum PaceVerdict {
    Keep(Option<PaceMark>),
    Reset,
}

/// Judges an exchange that has `pending` bytes left for its client and keeps `held` bytes counted at a look. The time
/// to finish the backlog of the mark at the pace since the mark, read with one `PACE_STEP` in its favour, resets it past
/// `FINISH_ALLOWANCE` halved at each level above 1. The backlog is the bytes of the mark left, and `held` of the mark
/// while under one step moved since a mark that found no step, so a holder near its end is read on the bytes it keeps.
/// A look that sets a mark does not judge, and level 0 does not judge.
pub(crate) fn judge_pace(
    mark: Option<PaceMark>,
    pending: usize,
    held: usize,
    delivered: usize,
    now: Instant,
    level: u32,
) -> PaceVerdict {
    if pending == 0 {
        return PaceVerdict::Keep(None);
    }
    let Some(mark) = mark else {
        return PaceVerdict::Keep(Some(PaceMark {
            pending,
            held,
            delivered,
            at: now,
            had_step: false,
        }));
    };
    let moved = delivered.saturating_sub(mark.delivered);
    if level > 0 && is_past_allowance(mark, moved, now, level) {
        return PaceVerdict::Reset;
    }
    if moved >= PACE_STEP {
        PaceVerdict::Keep(Some(PaceMark {
            pending,
            held,
            delivered,
            at: now,
            had_step: true,
        }))
    } else {
        PaceVerdict::Keep(Some(PaceMark {
            pending: pending.saturating_add(moved),
            held,
            had_step: false,
            ..mark
        }))
    }
}

/// `bytes × dt / (moved + PACE_STEP) > FINISH_ALLOWANCE / 2^(level - 1)` over nanoseconds in `u128`, with both sides
/// multiplied out so the test does not divide.
fn is_past_allowance(mark: PaceMark, moved: usize, now: Instant, level: u32) -> bool {
    let bytes = if moved < PACE_STEP && !mark.had_step {
        mark.held
    } else {
        mark.pending.saturating_sub(moved)
    };
    let dt = now.saturating_duration_since(mark.at).as_nanos();
    let spent = bytes as u128 * dt * (1 << (level.min(MAX_LEVEL) - 1));
    spent > FINISH_ALLOWANCE.as_nanos() * (moved + PACE_STEP) as u128
}

#[cfg(test)]
mod tests;
