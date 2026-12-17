//! When the tooltip of a trigger shows. The pointer or the keyboard focus that comes onto a trigger shows its tooltip after
//! `TOOLTIP_DELAY`, and at once while another tooltip shows or within `TOOLTIP_RESHOW` after one hid, as Windows switches
//! between the tools of a bar. A press, a key and a scroll hide it and keep its trigger quiet until the pointer leaves it.
#![forbid(unsafe_code)]

use std::time::{Duration, Instant};

use crate::layout::TooltipTrigger;

pub const TOOLTIP_DELAY: Duration = Duration::from_millis(300);
pub const TOOLTIP_RESHOW: Duration = Duration::from_millis(100);

/// The tooltip state of one solver, the trigger under the pointer or the focus, the tooltip shown, and the times that show
/// one. Every change takes the instant of its event and returns whether the shown tooltip changed.
#[rustfmt::skip]
#[derive(Copy, Clone, Debug, Default)]
pub struct TooltipState {
    hovered      : Option<TooltipTrigger>,
    shown        : Option<TooltipTrigger>,
    show_at      : Option<Instant>,
    reshow_until : Option<Instant>,
    quiet        : Option<TooltipTrigger>,
}

impl TooltipState {
    /// Updates the active trigger under the pointer or keyboard focus at `now`. Once shown, a tooltip stays anchored to its
    /// line while the pointer moves across other lines of the same trigger.
    pub fn track(&mut self, trigger: Option<TooltipTrigger>, now: Instant) -> bool {
        if is_same(trigger, self.hovered) {
            // The same trigger at another index of a new frame keeps the index fresh
            if is_same(trigger, self.shown) {
                self.shown = (self.shown.zip(trigger)).map(|(shown, trigger)| TooltipTrigger {
                    line: shown.line,
                    ..trigger
                });
            }
            self.hovered = trigger;
            return false;
        }
        self.hovered = trigger;
        if !is_same(trigger, self.quiet) {
            self.quiet = None;
        }
        let Some(trigger) = trigger.filter(|_| self.quiet.is_none()) else {
            self.show_at = None;
            return self.hide_shown(now);
        };
        let switches = self.shown.is_some() || self.reshow_until.is_some_and(|until| now < until);
        if switches {
            self.show_at = None;
            self.reshow_until = None;
            self.shown = Some(trigger);
            return true;
        }
        self.show_at = Some(now + TOOLTIP_DELAY);
        false
    }

    /// Shows the tooltip of the trigger once its delay passed at `now`.
    pub fn advance(&mut self, now: Instant) -> bool {
        if self.show_at.is_none_or(|show_at| now < show_at) {
            return false;
        }
        self.show_at = None;
        self.shown = self.hovered;
        self.shown.is_some()
    }

    /// Hides the tooltip for a press, a key or a scroll, and keeps its trigger quiet until another one comes.
    pub fn silence(&mut self) -> bool {
        self.quiet = self.hovered;
        self.show_at = None;
        self.reshow_until = None;
        self.shown.take().is_some()
    }

    /// Forgets the trigger and the tooltip, for a View that reloads, closes or hides.
    pub fn clear(&mut self) -> bool {
        let was_shown = self.shown.is_some();
        *self = Self::default();
        was_shown
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.show_at
    }

    pub fn shown(&self) -> Option<TooltipTrigger> {
        self.shown
    }

    fn hide_shown(&mut self, now: Instant) -> bool {
        if self.shown.take().is_none() {
            return false;
        }
        self.reshow_until = Some(now + TOOLTIP_RESHOW);
        true
    }
}

fn is_same(left: Option<TooltipTrigger>, right: Option<TooltipTrigger>) -> bool {
    match (left, right) {
        (None, None) => true,
        (Some(left), Some(right)) => left.is_same(right),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAVE: TooltipTrigger = TooltipTrigger {
        index: 3,
        id: 30,
        is_cut_text: false,
        line: 0,
    };
    const OPEN: TooltipTrigger = TooltipTrigger {
        index: 5,
        id: 50,
        is_cut_text: false,
        line: 0,
    };

    #[test]
    fn a_tooltip_shows_after_its_delay_and_switches_at_once_to_the_next_trigger() {
        let start = Instant::now();
        let mut tooltips = TooltipState::default();
        assert!(!tooltips.track(Some(SAVE), start));
        assert_eq!(tooltips.deadline(), Some(start + TOOLTIP_DELAY));
        assert!(!tooltips.advance(start + TOOLTIP_DELAY - Duration::from_millis(1)));
        assert!(tooltips.advance(start + TOOLTIP_DELAY));
        assert_eq!(tooltips.shown(), Some(SAVE));
        let later = start + TOOLTIP_DELAY * 2;
        assert!(tooltips.track(Some(OPEN), later));
        assert_eq!(tooltips.shown(), Some(OPEN));
        assert_eq!(tooltips.deadline(), None);
    }

    #[test]
    fn a_gap_shorter_than_the_reshow_time_keeps_the_switch_and_a_longer_one_waits_again() {
        let start = Instant::now();
        let mut tooltips = TooltipState::default();
        tooltips.track(Some(SAVE), start);
        tooltips.advance(start + TOOLTIP_DELAY);
        let left = start + TOOLTIP_DELAY * 2;
        assert!(tooltips.track(None, left));
        assert!(tooltips.track(Some(OPEN), left + TOOLTIP_RESHOW / 2));
        assert_eq!(tooltips.shown(), Some(OPEN));
        let left_again = left + TOOLTIP_DELAY;
        assert!(tooltips.track(None, left_again));
        assert!(!tooltips.track(Some(SAVE), left_again + TOOLTIP_RESHOW));
        assert_eq!(tooltips.shown(), None);
        assert_eq!(tooltips.deadline(), Some(left_again + TOOLTIP_RESHOW + TOOLTIP_DELAY));
    }

    #[test]
    fn a_press_hides_the_tooltip_until_the_pointer_leaves_its_trigger() {
        let start = Instant::now();
        let mut tooltips = TooltipState::default();
        tooltips.track(Some(SAVE), start);
        tooltips.advance(start + TOOLTIP_DELAY);
        assert!(tooltips.silence());
        assert!(!tooltips.advance(start + TOOLTIP_DELAY * 4));
        assert_eq!(tooltips.shown(), None);
        assert!(!tooltips.track(Some(SAVE), start + TOOLTIP_DELAY * 5));
        assert_eq!(tooltips.deadline(), None);
        tooltips.track(None, start + TOOLTIP_DELAY * 6);
        tooltips.track(Some(SAVE), start + TOOLTIP_DELAY * 7);
        assert_eq!(tooltips.deadline(), Some(start + TOOLTIP_DELAY * 8));
    }

    #[test]
    fn a_trigger_with_an_id_stays_shown_at_its_new_index_and_one_without_follows_its_index() {
        let start = Instant::now();
        let mut tooltips = TooltipState::default();
        tooltips.track(Some(SAVE), start);
        tooltips.advance(start + TOOLTIP_DELAY);
        let moved = TooltipTrigger { index: 9, ..SAVE };
        assert!(!tooltips.track(Some(moved), start + TOOLTIP_DELAY * 2));
        assert_eq!(tooltips.shown(), Some(moved));
        let text = TooltipTrigger {
            index: 4,
            id: 0,
            is_cut_text: true,
            line: 0,
        };
        tooltips.track(Some(text), start + TOOLTIP_DELAY * 3);
        assert!(!tooltips.track(Some(text), start + TOOLTIP_DELAY * 4));
        assert!(tooltips.track(Some(TooltipTrigger { index: 7, ..text }), start + TOOLTIP_DELAY * 4));
    }

    // Catches a tooltip showing on the entry line after moving during its delay, or jumping to a new line once shown.
    #[test]
    fn a_tooltip_shows_on_the_line_the_pointer_rests_on_and_stays_there() {
        let start = Instant::now();
        let on_line = |line: u32| Some(TooltipTrigger { line, ..SAVE });
        let mut tooltips = TooltipState::default();
        tooltips.track(on_line(0), start);
        assert!(!tooltips.track(on_line(1), start + TOOLTIP_DELAY / 2));
        assert!(tooltips.advance(start + TOOLTIP_DELAY));
        assert_eq!(tooltips.shown(), on_line(1));
        assert!(!tooltips.track(on_line(0), start + TOOLTIP_DELAY * 2));
        assert_eq!(tooltips.shown(), on_line(1));
    }
}
