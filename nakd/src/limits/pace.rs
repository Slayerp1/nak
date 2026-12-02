use std::time::{Duration, Instant};

pub(crate) const PACE_STEP: usize = 64 * 1024;
pub(crate) const FINISH_ALLOWANCE: Duration = Duration::from_secs(300);
pub(crate) const MAX_LEVEL: u32 = 8;

/// The bytes an exchange held for its client and the bytes it had delivered at the look that set the mark.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) struct PaceMark {
    pub(crate) pending: usize,
    pub(crate) delivered: usize,
    pub(crate) at: Instant,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum PaceVerdict {
    Keep(Option<PaceMark>),
    Reset,
}

/// Judges an exchange that holds `pending` bytes for its client at a look. The time to finish the backlog of the
/// mark at the pace since the mark, read with one `PACE_STEP` in its favour, resets it past `FINISH_ALLOWANCE`
/// halved at each level above 1. A look that sets a mark does not judge, and level 0 does not judge.
pub(crate) fn judge_pace(
    mark: Option<PaceMark>,
    pending: usize,
    delivered: usize,
    now: Instant,
    level: u32,
) -> PaceVerdict {
    if pending == 0 {
        return PaceVerdict::Keep(None);
    }
    let fresh = PaceMark {
        pending,
        delivered,
        at: now,
    };
    let Some(mark) = mark else {
        return PaceVerdict::Keep(Some(fresh));
    };
    let moved = delivered.saturating_sub(mark.delivered);
    if level > 0 && is_past_allowance(mark, moved, now, level) {
        return PaceVerdict::Reset;
    }
    if moved > 0 {
        PaceVerdict::Keep(Some(fresh))
    } else {
        PaceVerdict::Keep(Some(PaceMark { pending, ..mark }))
    }
}

/// `(pending - moved) × dt / (moved + PACE_STEP) > FINISH_ALLOWANCE / 2^(level - 1)` over nanoseconds in `u128`,
/// with both sides multiplied out so the test does not divide.
fn is_past_allowance(mark: PaceMark, moved: usize, now: Instant, level: u32) -> bool {
    let rem = mark.pending.saturating_sub(moved) as u128;
    let dt = now.saturating_duration_since(mark.at).as_nanos();
    let spent = rem * dt * (1 << (level.min(MAX_LEVEL) - 1));
    spent > FINISH_ALLOWANCE.as_nanos() * (moved + PACE_STEP) as u128
}

#[cfg(test)]
mod tests;
