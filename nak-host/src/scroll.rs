#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use crate::layout::{Anchor, ScrollContainer, VirtualList};
use crate::scale::{rescale_device_px, to_device_size};
use nak_abi::{DEFAULT_SCALE_PERMILLE, LAYOUT_SCROLL_X, LAYOUT_SCROLL_Y};

pub const DEFAULT_WHEEL_LINES: u32 = 3;
/// The axis of a horizontal scroll in the two offsets of a container.
pub const HORIZONTAL: usize = 0;
/// The axis of a vertical scroll in the two offsets of a container, the way `TextEdit::get_scroll_axis` numbers it.
pub const VERTICAL: usize = 1;
/// The bit of `layout_flags` that scrolls each axis, by the number of the axis.
pub const SCROLL_AXIS_BITS: [u32; 2] = [LAYOUT_SCROLL_X, LAYOUT_SCROLL_Y];
/// The bits of `layout_flags` that scroll an element on either axis.
pub const SCROLL_BITS: u32 = LAYOUT_SCROLL_X | LAYOUT_SCROLL_Y;
pub const SCROLLBAR_BAND_PX: u16 = 14;
pub const SCROLLBAR_THUMB_PX: u16 = 6;
pub const SCROLLBAR_HOT_THUMB_PX: u16 = 10;
pub const SCROLL_THUMB_MIN_PX: u16 = 32;
pub const THUMB_REST_FILL: u32 = 0x0000_0073;
pub const THUMB_REST_EDGE: u32 = 0xFFFF_FF8C;
pub const THUMB_HOT_FILL: u32 = 0x0000_00A6;
pub const THUMB_HOT_EDGE: u32 = 0xFFFF_FFBF;
pub const THUMB_EDGE_PX: u16 = 1;
const GLIDE_ANGULAR_FREQUENCY: f64 = 44.0;
const SETTLED_DISTANCE_PX: f64 = 0.5;
const SETTLED_SPEED_PX_PER_S: f64 = GLIDE_ANGULAR_FREQUENCY * SETTLED_DISTANCE_PX;
// @INVARIANT One counter for the whole process, so two `ScrollStates` with the same epoch hold the same offsets and a
// solver that one of them placed never skips the place of the other
static NEXT_SCROLL_EPOCH: AtomicU64 = AtomicU64::new(1);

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

/// One scrollbar of a View, the scroll container named by its key and the axis of the bar.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Scrollbar {
    pub id: u64,
    pub axis: usize,
}

/// The place of a thumb along its track, from the start of the track.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct ScrollThumb {
    pub offset: i32,
    pub length: i32,
}

/// The scroll of every scroll container of a View by its key, what the scrollbars of its next solve look like, and the bar its
/// last solve drew wide.
#[rustfmt::skip]
pub struct ScrollStates {
    /// The bar the last solve drew wide, the one a drag held or the one under the pointer.
    pub active_bar            : Option<Scrollbar>,
    /// The bar a drag holds, which the next solve draws wide wherever the pointer lies.
    pub dragged_bar           : Option<Scrollbar>,
    /// Whether the pointer of the next solve takes the bar under it, as no drag runs and no chrome lies over the View there.
    pub hovers_bars           : bool,
    pub chrome_scale_permille : u16,
    pub draws_scrollbars      : bool,
    by_id                     : HashMap<u64, ScrollState>,
    epoch                     : u64,
    kept_ids                  : Vec<u64>,
}

impl Default for ScrollStates {
    fn default() -> Self {
        Self {
            active_bar: None,
            dragged_bar: None,
            hovers_bars: true,
            chrome_scale_permille: DEFAULT_SCALE_PERMILLE,
            draws_scrollbars: true,
            by_id: HashMap::new(),
            epoch: 0,
            kept_ids: Vec::new(),
        }
    }
}

impl ScrollStates {
    /// Moves with every offset an input sets, so a solve with another epoch places the frame again.
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    pub fn find_offset(&self, id: u64) -> [i32; 2] {
        self.by_id.get(&id).map_or([0; 2], |state| state.offset)
    }

    /// The anchor the last solve that wrote its states back chose for the container `id`, gone after a `scroll_to` moved it.
    pub fn find_anchor(&self, id: u64) -> Anchor {
        self.by_id
            .get(&id)
            .map_or(Anchor::default(), |state| state.anchor)
    }

    /// The anchor of the container `id` while its offset on y is the one the anchor was chosen at, so a place keeps it as
    /// Chromium does until the container scrolls itself, and an anchor with the id 0 once it scrolled.
    pub fn find_kept_anchor(&self, id: u64) -> Anchor {
        (self.by_id.get(&id))
            .filter(|state| state.offset[VERTICAL] == state.anchored_offset)
            .map_or(Anchor::default(), |state| state.anchor)
    }

    pub fn find_max(&self, bar: Scrollbar) -> i32 {
        self.by_id
            .get(&bar.id)
            .map_or(0, |state| state.max[bar.axis])
    }

    /// Whether the vertical scroll of the container `id` keeps to the bottom of its content, as it does before its first
    /// user move and after a user move whose destination reached the bottom.
    pub fn is_stuck(&self, id: u64) -> bool {
        self.by_id.get(&id).is_none_or(|state| state.is_stuck)
    }

    /// Whether the vertical scroll of the container `id` keeps to its end until the virtual lists inside it write their last
    /// rows, as it does after End or a thumb dragged to the end.
    pub fn seeks_end(&self, id: u64) -> bool {
        self.by_id.get(&id).is_some_and(|state| state.seeks_end)
    }

    pub fn is_gliding(&self, bar: Scrollbar) -> bool {
        (self.by_id.get(&bar.id)).is_some_and(|state| state.glides[bar.axis].is_active())
    }

    /// Moves `bar` by `delta_px` toward its start inside its range, and returns whether it moved.
    pub fn scroll_by(&mut self, bar: Scrollbar, delta_px: i32) -> bool {
        let Some(state) = self.by_id.get_mut(&bar.id) else {
            return false;
        };
        let offset = state.offset[bar.axis];
        state.offset[bar.axis] = offset
            .saturating_sub(delta_px)
            .clamp(0, state.max[bar.axis]);
        let has_moved = state.offset[bar.axis] != offset;
        if has_moved && bar.axis == VERTICAL {
            state.seeks_end = false;
        }
        if has_moved {
            self.advance_epoch();
            self.record_user_move(bar);
        }
        has_moved
    }

    /// Puts `bar` at `offset` inside its range with its glide ended, and returns whether it moved. A move drops the anchor,
    /// since a jump of the thumb, Home, End or the focus can land far from it.
    pub fn scroll_to(&mut self, bar: Scrollbar, offset: i32) -> bool {
        let Some(state) = self.by_id.get_mut(&bar.id) else {
            return false;
        };
        state.glides[bar.axis] = Glide::default();
        let previous = state.offset[bar.axis];
        state.offset[bar.axis] = offset.clamp(0, state.max[bar.axis]);
        let has_moved = state.offset[bar.axis] != previous;
        if has_moved {
            state.anchor = Anchor::default();
            self.advance_epoch();
            self.record_user_move(bar);
        }
        has_moved
    }

    pub fn glide_by(&mut self, bar: Scrollbar, delta_px: i32) -> bool {
        let Some(state) = self.by_id.get_mut(&bar.id) else {
            return false;
        };
        let [offset, max] = [state.offset[bar.axis], state.max[bar.axis]];
        let has_taken = state.glides[bar.axis].add(delta_px, offset, max);
        if has_taken && bar.axis == VERTICAL {
            state.seeks_end = false;
        }
        if has_taken {
            self.record_user_move(bar);
        }
        has_taken
    }

    pub fn set_seeks_end(&mut self, id: u64, seeks_end: bool) {
        if let Some(state) = self.by_id.get_mut(&id) {
            state.seeks_end = seeks_end;
        }
    }

    /// Ends the glide of `bar` and returns the pixels it had left.
    pub fn finish_glide(&mut self, bar: Scrollbar) -> i32 {
        (self.by_id.get_mut(&bar.id)).map_or(0, |state| state.glides[bar.axis].finish())
    }

    /// The offset the glide of `bar` comes to rest at inside its range.
    pub fn calculate_glide_destination(&self, bar: Scrollbar) -> i32 {
        self.by_id.get(&bar.id).map_or(0, |state| {
            let offset = state.offset[bar.axis];
            let destination = state.glides[bar.axis].calculate_destination(offset);
            destination.clamp(0, state.max[bar.axis])
        })
    }

    /// Adds `delta_px` of a touchpad or an autoscroll to the fraction `bar` keeps, and returns the whole pixels. A text area
    /// keeps its fraction under its own id until the next frame drops it.
    pub fn take_whole_px(&mut self, bar: Scrollbar, delta_px: f64) -> i32 {
        let state = self.by_id.entry(bar.id).or_default();
        let remainder = &mut state.remainder[bar.axis];
        *remainder += delta_px;
        let whole = remainder.trunc();
        *remainder -= whole;
        whole as i32
    }

    pub fn step_glides(&mut self, elapsed: Duration) {
        let mut has_moved = false;
        for state in self.by_id.values_mut() {
            for axis in 0..2 {
                let offset = state.offset[axis];
                state.glides[axis].step(elapsed, &mut state.offset[axis], state.max[axis]);
                has_moved |= state.offset[axis] != offset;
            }
        }
        if has_moved {
            self.advance_epoch();
        }
    }

    pub fn finish_glides(&mut self) {
        let mut has_moved = false;
        for state in self.by_id.values_mut() {
            for axis in 0..2 {
                let pending_px = state.glides[axis].finish();
                let offset = state.offset[axis];
                state.offset[axis] = offset.saturating_sub(pending_px).clamp(0, state.max[axis]);
                has_moved |= state.offset[axis] != offset;
            }
        }
        if has_moved {
            self.advance_epoch();
        }
    }

    pub fn has_glide(&self) -> bool {
        (self.by_id.values()).any(|state| state.glides.iter().any(Glide::is_active))
    }

    /// Writes back the offsets the solve placed `records` at, their `anchors` and the range `find_max` gives each, with no new
    /// epoch, so a content that shrank and grew again keeps the scroll the shrink cut. A glide of a container stuck to the
    /// bottom, or of the scroll container of one of `lists` that seeks its end, takes the growth of its range, so it ends at
    /// the new bottom. A container stops seeking its end once no list inside it has rows below and no glide moves it, and at
    /// once when it holds no list. With `prunes`, the states of the containers the frame no longer holds go, their glides with
    /// them.
    pub fn keep_solved(
        &mut self,
        records: &[ScrollContainer],
        anchors: &[Anchor],
        lists: &[VirtualList],
        find_max: impl Fn(&ScrollContainer) -> [i32; 2],
        prunes: bool,
    ) {
        for (record, &anchor) in records.iter().zip(anchors) {
            let state = self.by_id.entry(record.id).or_default();
            let max = find_max(record);
            let growth = max[VERTICAL] - state.max[VERTICAL];
            state.offset = record.offset;
            state.anchor = anchor;
            state.anchored_offset = record.offset[VERTICAL];
            let mut inner_lists = lists.iter().filter(|list| list.scroller == record.index);
            let seeks_end = state.seeks_end && inner_lists.clone().next().is_some();
            let follows_end = (record.sticks_to_bottom && state.is_stuck) || seeks_end;
            let glide = &mut state.glides[VERTICAL];
            if follows_end && glide.is_active() && growth > 0 {
                glide.add(-growth, record.offset[VERTICAL], max[VERTICAL]);
            }
            if !seeks_end || (!glide.is_active() && !inner_lists.any(|list| list.below_h > 0)) {
                state.seeks_end = false;
            }
            state.max = max;
        }
        if prunes {
            let kept = &mut self.kept_ids;
            kept.clear();
            kept.extend(records.iter().map(|record| record.id));
            kept.sort_unstable();
            self.by_id.retain(|id, _| kept.binary_search(id).is_ok());
        }
    }

    /// Moves every offset, range and anchor to the device pixels of `to`, with the glides ended first and the fractions
    /// dropped.
    pub fn rescale(&mut self, from: u16, to: u16) {
        self.finish_glides();
        for state in self.by_id.values_mut() {
            state.offset = state
                .offset
                .map(|offset| rescale_device_px(offset, from, to));
            state.max = state.max.map(|max| rescale_device_px(max, from, to));
            state.anchor.content_y = rescale_device_px(state.anchor.content_y, from, to);
            state.anchored_offset = rescale_device_px(state.anchored_offset, from, to);
            state.remainder = [0.0; 2];
        }
        self.advance_epoch();
    }

    fn advance_epoch(&mut self) {
        self.epoch = NEXT_SCROLL_EPOCH.fetch_add(1, Ordering::Relaxed);
    }

    // @INVARIANT A user move on y keeps the container stuck to the bottom when its destination reaches the bottom, so a
    // glide toward the bottom sticks from its first notch and a move up lets go before its glide starts
    fn record_user_move(&mut self, bar: Scrollbar) {
        if bar.axis != VERTICAL {
            return;
        }
        let destination = self.calculate_glide_destination(bar);
        if let Some(state) = self.by_id.get_mut(&bar.id) {
            state.is_stuck = destination >= state.max[VERTICAL];
        }
    }
}

/// The thumb of a track `track` long beside a box `view` long over a content `content` long scrolled by `scroll`, at
/// least `SCROLL_THUMB_MIN_PX` of the chrome long, or `None` when the content fits or the track has no room past it.
pub fn calculate_scroll_thumb(
    track: i32,
    view: i32,
    content: i32,
    scroll: i32,
    chrome_scale_permille: u16,
) -> Option<ScrollThumb> {
    let min_length = to_device_size(SCROLL_THUMB_MIN_PX.into(), chrome_scale_permille) as i32;
    if content <= view || track <= min_length {
        return None;
    }
    let [track, view, content, scroll] = [track, view, content, scroll].map(i64::from);
    let length = (track * view / content).max(i64::from(min_length));
    let offset = scroll.clamp(0, content - view) * (track - length) / (content - view);
    Some(ScrollThumb {
        offset: offset as i32,
        length: length as i32,
    })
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

// The scroll of one container, with the largest scroll its last solve allowed, which every input reads, since the record
// of a new frame holds no content until it is solved
#[rustfmt::skip]
struct ScrollState {
    offset          : [i32; 2],
    max             : [i32; 2],
    remainder       : [f64; 2],
    glides          : [Glide; 2],
    is_stuck        : bool,
    seeks_end       : bool,
    anchor          : Anchor,
    anchored_offset : i32,
}

// @INVARIANT A container starts stuck to the bottom, so a chat opens at its bottom and a content that fits keeps to the
// bottom once it overflows
impl Default for ScrollState {
    fn default() -> Self {
        Self {
            offset: [0; 2],
            max: [0; 2],
            remainder: [0.0; 2],
            glides: Default::default(),
            is_stuck: true,
            seeks_end: false,
            anchor: Anchor::default(),
            anchored_offset: 0,
        }
    }
}

#[cfg(test)]
impl Scrollbar {
    pub const fn horizontal(id: u64) -> Self {
        Self {
            id,
            axis: HORIZONTAL,
        }
    }

    pub const fn vertical(id: u64) -> Self {
        Self { id, axis: VERTICAL }
    }
}

#[cfg(test)]
impl ScrollStates {
    /// The states of a solve that places the container `id` at `offset` on `axis`, inside the range its content gives.
    pub fn with_offset(id: u64, axis: usize, offset: i32) -> Self {
        Self::default().add_offset(id, axis, offset)
    }

    /// These states with the container `id` placed at `offset` on `axis` too.
    pub fn add_offset(mut self, id: u64, axis: usize, offset: i32) -> Self {
        let state = self.by_id.entry(id).or_default();
        state.offset[axis] = offset;
        state.max[axis] = i32::MAX;
        self.advance_epoch();
        self
    }
}
