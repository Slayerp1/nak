#![forbid(unsafe_code)]

use std::time::Duration;

pub const DEFAULT_WHEEL_LINES: u32 = 3;
const GLIDE_ANGULAR_FREQUENCY: f64 = 44.0;
const SETTLED_DISTANCE_PX: f64 = 0.5;
const SETTLED_SPEED_PX_PER_S: f64 = GLIDE_ANGULAR_FREQUENCY * SETTLED_DISTANCE_PX;

/// The glide of one scroll position inside `[0, max_scroll]`, a critically damped spring toward its destination. A positive delta moves toward the top, the way a wheel notch away from the user does.
#[derive(Default)]
pub struct Glide {
    remaining_px: f64,
    velocity: f64,
    carry_px: f64,
}

impl Glide {
    /// Adds `delta_px` to the distance left while the destination can move that way, and keeps the velocity, so quick notches build up speed with no stop between them.
    pub fn add(&mut self, delta_px: i32, scroll: i32, max_scroll: i32) -> bool {
        let destination = self.calculate_destination(scroll);
        let can_move =
            (delta_px > 0 && destination > 0) || (delta_px < 0 && destination < max_scroll);
        if can_move {
            self.remaining_px += f64::from(delta_px);
        }
        can_move
    }

    /// Moves `scroll` by the whole pixels the spring covers in `elapsed`. At an end of `[0, max_scroll]` the glide ends once its destination lies at or past that end, so a notch back from the end moves at once, and a step the end cuts short gives its pixels back to a glide that heads away from it.
    pub fn step(&mut self, elapsed: Duration, scroll: &mut i32, max_scroll: i32) {
        if !self.is_active() {
            return;
        }
        let delta_px = self.advance(elapsed.as_secs_f64());
        let target = scroll.saturating_sub(delta_px).clamp(0, max_scroll);
        let unapplied_px = delta_px - (*scroll - target);
        *scroll = target;
        if unapplied_px != 0 {
            self.remaining_px += f64::from(unapplied_px);
            self.velocity = 0.0;
        }
        let destination = self.calculate_destination(target);
        if (target == 0 && destination <= 0) || (target == max_scroll && destination >= max_scroll)
        {
            *self = Self::default();
        }
    }

    pub fn finish(&mut self) -> i32 {
        let pending_px = self.calculate_pending_px();
        *self = Self::default();
        pending_px
    }

    pub fn is_active(&self) -> bool {
        self.remaining_px != 0.0 || self.velocity != 0.0 || self.carry_px != 0.0
    }

    /// The scroll position the glide comes to rest at, before `[0, max_scroll]` cuts it.
    pub fn calculate_destination(&self, scroll: i32) -> i32 {
        scroll.saturating_sub(self.calculate_pending_px())
    }

    fn calculate_pending_px(&self) -> i32 {
        (self.remaining_px + self.carry_px).round() as i32
    }

    // @INVARIANT The pixels handed out plus the carry and the distance left always add up to the notches added, so a glide lands on the same pixel as the same notches with no glide at any refresh rate
    fn advance(&mut self, dt: f64) -> i32 {
        let omega = GLIDE_ANGULAR_FREQUENCY;
        let [r0, v0] = [self.remaining_px, self.velocity];
        let decay = (-omega * dt).exp();
        let pull = omega * r0 - v0;
        let r1 = decay * (r0 + pull * dt);
        let v1 = decay * (v0 + omega * pull * dt);
        self.carry_px += r0 - r1;
        if r1.abs() < SETTLED_DISTANCE_PX && v1.abs() < SETTLED_SPEED_PX_PER_S {
            let rest_px = (self.carry_px + r1).round() as i32;
            *self = Self::default();
            return rest_px;
        }
        let whole_px = self.carry_px.round();
        self.carry_px -= whole_px;
        self.remaining_px = r1;
        self.velocity = v1;
        whole_px as i32
    }
}

#[derive(Copy, Clone)]
pub struct ScrollPreferences {
    pub is_smooth: bool,
    pub wheel_step: WheelStep,
    pub track_pages: bool,
}

impl Default for ScrollPreferences {
    fn default() -> Self {
        Self {
            is_smooth: false,
            wheel_step: WheelStep::Lines(DEFAULT_WHEEL_LINES),
            track_pages: false,
        }
    }
}

#[derive(Copy, Clone)]
pub enum WheelStep {
    Lines(u32),
    Page,
}
