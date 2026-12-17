#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::layout::{Anchor, ScrollContainer, VirtualList};
use crate::scale::{rescale_device_px, to_device_size};
use nak_abi::element::{LAYOUT_SCROLL_X, LAYOUT_SCROLL_Y};
use nak_abi::frame::DEFAULT_SCALE_PERMILLE;
use nak_abi::id::{id, item_id};
use nak_abi::route::decode_percent;
use nak_ui::ScrollAlign;

pub const DEFAULT_WHEEL_LINES: u32 = 3;
/// Sentinel offset marking an axis whose saved restoration already landed (kept at the solved offset) or whose active
/// glide already brings a requested element into view (preserving that glide).
pub const LANDED_AXIS: i32 = -1;
pub const TOP_FRAGMENT_ID: u64 = id(b"top");
/// The axis of a horizontal scroll in the two offsets of a container.
pub const HORIZONTAL: usize = 0;
/// The axis of a vertical scroll in the two offsets of a container, the way `TextEdit::scroll_axis` numbers it.
pub const VERTICAL: usize = 1;
/// The bit of `layout_flags` that scrolls each axis, by the number of the axis.
pub const SCROLL_AXIS_BITS: [u32; 2] = [LAYOUT_SCROLL_X, LAYOUT_SCROLL_Y];
/// The bits of `layout_flags` that scroll an element on either axis.
pub const SCROLL_BITS: u32 = LAYOUT_SCROLL_X | LAYOUT_SCROLL_Y;
pub const SCROLLBAR_BAND_PX: u16 = 14;
pub const SCROLLBAR_THUMB_PX: u16 = 6;
pub const SCROLLBAR_HOT_THUMB_PX: u16 = 10;
pub const SCROLL_THUMB_MIN_PX: u16 = 32;
pub const THUMB_REST_FILL: u32 = 0xA6AD_C880;
pub const THUMB_HOT_FILL: u32 = 0xA6AD_C8FF;
const GLIDE_JUMP_PANES: i32 = 2;
const GLIDE_ANGULAR_FREQUENCY: f64 = 44.0;
const SETTLED_DISTANCE_PX: f64 = 0.5;
const SETTLED_SPEED_PX_PER_S: f64 = GLIDE_ANGULAR_FREQUENCY * SETTLED_DISTANCE_PX;
// @INVARIANT One counter for the whole process, so two `ScrollStates` with the same epoch hold the same offsets and a
// solver that one of them placed never skips the place of the other
static NEXT_SCROLL_EPOCH: AtomicU64 = AtomicU64::new(1);

/// The glide of one scroll position inside `[0, max_scroll]`, a critically damped spring toward its destination. A
/// positive delta moves toward the top, the way a wheel notch away from the user does.
#[derive(Default)]
pub struct Glide {
    remaining_px: f64,
    velocity: f64,
    carry_px: f64,
}

impl Glide {
    /// Adds `delta_px` to the distance left while the destination can move that way, and keeps the velocity, so quick
    /// notches build up speed with no stop between them.
    pub fn add(&mut self, delta_px: i32, scroll: i32, max_scroll: i32) -> bool {
        let destination = self.calculate_destination(scroll);
        let can_move = (delta_px > 0 && destination > 0) || (delta_px < 0 && destination < max_scroll);
        if can_move {
            self.remaining_px += f64::from(delta_px);
        }
        can_move
    }

    /// Moves `scroll` by the whole pixels the spring covers in `elapsed`. At an end of `[0, max_scroll]` the glide
    /// ends once its destination lies at or past that end, so a notch back from the end moves at once, and a step
    /// the end cuts short gives its pixels back to a glide that heads away from it.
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
        if (target == 0 && destination <= 0) || (target == max_scroll && destination >= max_scroll) {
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

    // @INVARIANT The pixels handed out plus the carry and the distance left always add up to the notches added, so
    // a glide lands on the same pixel as the same notches with no glide at any refresh rate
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

pub fn calculate_glide_start(offset: i32, destination: i32, box_length: i32, glides: bool) -> i32 {
    let reach = if glides {
        GLIDE_JUMP_PANES.saturating_mul(box_length.max(0))
    } else {
        0
    };
    offset.clamp(destination.saturating_sub(reach), destination.saturating_add(reach))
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

/// Where a navigation scrolls a View, which the first solve whose frame holds the place applies.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScrollTarget {
    /// The root at 0 on both axes, for an empty `#` and a link to the address on screen without a fragment.
    Top,
    /// The first shown element whose id is `plain` or `item`, the ids of a `#name` and of a `#name-42` fragment.
    Fragment {
        plain: u64,
        item: Option<u64>,
    },
    Offsets(SavedScroll),
    /// First visible element matching `id`, scrolled into view with `align` and cleared after one solve even if absent.
    Element {
        id: u64,
        align: ScrollAlign,
    },
}

impl ScrollTarget {
    /// The target of the fragment `fragment` of a route, without its `#`. The ids hash its percent-decoded bytes.
    pub fn from_fragment(fragment: &str) -> Self {
        let mut decoded = vec![0; fragment.len()];
        let name = decode_percent(fragment, &mut decoded).unwrap_or_default();
        if name.is_empty() {
            return Self::Top;
        }
        let item = (name.iter().rposition(|&byte| byte == b'-'))
            .filter(|&dash| dash > 0)
            .and_then(|dash| Some(item_id(&name[..dash], parse_canonical_u32(&name[dash + 1..])?)));
        Self::Fragment { plain: id(name), item }
    }
}

/// Offsets in the device pixels of `scale_permille`. `stuck_ids` names the containers that kept to their bottom, which
/// return to the bottom of their new content.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SavedScroll {
    pub scale_permille: u16,
    pub offsets: Vec<ScrollOffset>,
    pub stuck_ids: Vec<u64>,
}

impl SavedScroll {
    /// Puts each pair of `newer` in the place of the pair of the same container, at the scale of these offsets. An axis of
    /// `newer` that landed keeps the value of these offsets.
    pub fn merge(&mut self, newer: &SavedScroll) {
        for pair in &newer.offsets {
            let at = self.offsets.iter().position(|kept| kept.id == pair.id);
            let kept = at.map_or([0; 2], |at| self.offsets[at].offset);
            let offset = [HORIZONTAL, VERTICAL].map(|axis| match pair.offset[axis] {
                LANDED_AXIS => kept[axis],
                offset => rescale_device_px(offset, newer.scale_permille, self.scale_permille),
            });
            match at {
                Some(at) => self.offsets[at].offset = offset,
                None => self.offsets.push(ScrollOffset { id: pair.id, offset }),
            }
            if pair.offset[VERTICAL] != LANDED_AXIS {
                self.stuck_ids.retain(|&id| id != pair.id);
                if newer.stuck_ids.contains(&pair.id) {
                    self.stuck_ids.push(pair.id);
                }
            }
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct TargetMove {
    pub id: u64,
    pub offset: [i32; 2],
    pub sticks: bool,
}

/// The destination of each container a scroll target moved in one solve, and what of an `Offsets` target waits for a later
/// solve.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TargetOutcome {
    pub moves: Vec<TargetMove>,
    pub left: Option<ScrollTarget>,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct ScrollOffset {
    pub id: u64,
    pub offset: [i32; 2],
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
    pub is_smooth             : bool,
    by_id                     : HashMap<u64, ScrollState>,
    epoch                     : u64,
    kept_ids                  : Vec<u64>,
    target                    : Option<ScrollTarget>,
    target_allows_glide       : bool,
    target_glided_at          : Option<Instant>,
}

impl Default for ScrollStates {
    fn default() -> Self {
        Self {
            active_bar: None,
            dragged_bar: None,
            hovers_bars: true,
            chrome_scale_permille: DEFAULT_SCALE_PERMILLE,
            draws_scrollbars: true,
            is_smooth: false,
            by_id: HashMap::new(),
            epoch: 0,
            kept_ids: Vec::new(),
            target: None,
            target_allows_glide: false,
            target_glided_at: None,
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
        self.by_id.get(&id).map_or(Anchor::default(), |state| state.anchor)
    }

    /// The anchor of the container `id` while its offset on y is the one the anchor was chosen at, so a place keeps it as
    /// Chromium does until the container scrolls itself, and an anchor with the id 0 once it scrolled.
    pub fn find_kept_anchor(&self, id: u64) -> Anchor {
        (self.by_id.get(&id))
            .filter(|state| state.offset[VERTICAL] == state.anchored_offset)
            .map_or(Anchor::default(), |state| state.anchor)
    }

    pub fn find_max(&self, bar: Scrollbar) -> i32 {
        self.by_id.get(&bar.id).map_or(0, |state| state.max[bar.axis])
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
        state.offset[bar.axis] = offset.saturating_sub(delta_px).clamp(0, state.max[bar.axis]);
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

    /// Remaining glide distance in device pixels per axis for container `id` (positive when gliding toward `0`).
    pub fn calculate_pending_glide_px(&self, id: u64) -> [i32; 2] {
        (self.by_id.get(&id)).map_or([0; 2], |state| state.glides.each_ref().map(Glide::calculate_pending_px))
    }

    /// Adds `delta_px` of a touchpad or an autoscroll to the fraction `bar` keeps, and returns the whole pixels. A
    /// text area keeps its fraction under its own id until the next frame drops it.
    pub fn take_whole_px(&mut self, bar: Scrollbar, delta_px: f64) -> i32 {
        let state = self.by_id.entry(bar.id).or_default();
        let remainder = &mut state.remainder[bar.axis];
        *remainder += delta_px;
        let whole = remainder.trunc();
        *remainder -= whole;
        whole as i32
    }

    pub fn advance_glides(&mut self, elapsed: Duration) {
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
            state.sticks_to_bottom = record.sticks_to_bottom;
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

    /// Runs right after `keep_solved`, which writes the offsets these glides start from. The part of the target that waits
    /// replaces the target with the epoch unmoved, and a glide that starts keeps the time of this solve for
    /// `take_target_glide_start`.
    pub fn keep_target_outcome(&mut self, outcome: &TargetOutcome) {
        self.target = outcome.left.clone();
        let mut has_glide = false;
        for moved in &outcome.moves {
            if let Some(state) = self.by_id.get_mut(&moved.id) {
                has_glide |= state.take_target_glides(moved.offset, moved.sticks);
            }
        }
        if has_glide {
            self.target_glided_at = Some(Instant::now());
        }
    }

    /// The time of the solve that started a glide of the scroll target since the last call, if one did.
    pub fn take_target_glide_start(&mut self) -> Option<Instant> {
        self.target_glided_at.take()
    }

    /// The offset of each container of the last solve, an offset of 0 included, and the destination of a container with a
    /// glide, in the device pixels of `scale_permille`. A text area keeps its fraction under the id of the area and does not
    /// give a pair. The containers that stick to the bottom and keep to it go into `stuck_ids`.
    pub fn collect_offsets(&self, scale_permille: u16) -> SavedScroll {
        let offsets = (self.kept_ids.iter())
            .filter_map(|&id| {
                let state = self.by_id.get(&id)?;
                let offset = [HORIZONTAL, VERTICAL].map(|axis| {
                    let destination = state.glides[axis].calculate_destination(state.offset[axis]);
                    destination.clamp(0, state.max[axis])
                });
                Some(ScrollOffset { id, offset })
            })
            .collect();
        let stuck_ids = (self.kept_ids.iter().copied())
            .filter(|id| (self.by_id.get(id)).is_some_and(|state| state.sticks_to_bottom && state.is_stuck))
            .collect();
        SavedScroll {
            scale_permille,
            offsets,
            stuck_ids,
        }
    }

    /// Drops scroll state for every container except those `records`, the containers of the new frame, flag to keep their
    /// scroll across route changes, letting their glides continue.
    pub fn clear_offsets(&mut self, records: &[ScrollContainer]) {
        let by_id = &mut self.by_id;
        by_id.retain(|&id, _| has_kept_record(records, id));
        self.kept_ids.retain(|id| by_id.contains_key(id));
        self.target = None;
        self.advance_epoch();
    }

    /// Removes from `saved` any container live in `self` that `records`, the containers of the new frame, flag to keep
    /// its scroll, so Back within the same app leaves it in place while a new View or a route that omitted the container
    /// still restores it.
    pub fn drop_kept_offsets(&self, saved: &mut SavedScroll, records: &[ScrollContainer]) {
        let returns = |id: u64| !(self.by_id.contains_key(&id) && has_kept_record(records, id));
        saved.offsets.retain(|pair| returns(pair.id));
        saved.stuck_ids.retain(|&id| returns(id));
    }

    /// Arms `target` for the next solve that places, which applies it once its element or its containers are in the frame.
    /// With `allows_glide` and `is_smooth` the containers glide to the place.
    pub fn arm_target(&mut self, target: ScrollTarget, allows_glide: bool) {
        self.target = Some(target);
        self.target_allows_glide = allows_glide;
        self.advance_epoch();
    }

    pub fn clear_target(&mut self) {
        self.target = None;
    }

    pub fn target(&self) -> Option<&ScrollTarget> {
        self.target.as_ref()
    }

    pub fn allows_target_glide(&self) -> bool {
        self.target_allows_glide
    }

    /// Moves every offset, range and anchor to the device pixels of `to`, with the glides ended first and the fractions
    /// dropped.
    pub fn rescale(&mut self, from: u16, to: u16) {
        self.finish_glides();
        for state in self.by_id.values_mut() {
            state.offset = state.offset.map(|offset| rescale_device_px(offset, from, to));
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
    offset           : [i32; 2],
    max              : [i32; 2],
    remainder        : [f64; 2],
    glides           : [Glide; 2],
    is_stuck         : bool,
    sticks_to_bottom : bool,
    seeks_end        : bool,
    anchor           : Anchor,
    anchored_offset  : i32,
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
            sticks_to_bottom: false,
            seeks_end: false,
            anchor: Anchor::default(),
            anchored_offset: 0,
        }
    }
}

impl ScrollState {
    // @INVARIANT A container the scroll of a navigation moved lets go of its end unless its destination lies at its end, as a
    // user move does, so `take_scroll_offsets` does not put it back at the bottom in the next solve. An axis at
    // `LANDED_AXIS`, which only an element the guest asked for gives, keeps its glide, and a landed y keeps `is_stuck`
    // and `seeks_end`
    fn take_target_glides(&mut self, destination: [i32; 2], sticks: bool) -> bool {
        let mut has_glide = false;
        for axis in [HORIZONTAL, VERTICAL] {
            if destination[axis] == LANDED_AXIS {
                continue;
            }
            self.glides[axis] = Glide::default();
            let glide_px = self.offset[axis] - destination[axis];
            if glide_px != 0 {
                has_glide |= self.glides[axis].add(glide_px, self.offset[axis], self.max[axis]);
            }
        }
        if destination[VERTICAL] != LANDED_AXIS {
            self.is_stuck = sticks;
            self.seeks_end = false;
        }
        has_glide
    }
}

fn has_kept_record(records: &[ScrollContainer], id: u64) -> bool {
    records.iter().any(|record| record.id == id && record.keeps_scroll)
}

fn parse_canonical_u32(digits: &[u8]) -> Option<u32> {
    let is_canonical = match digits {
        [b'0'] => true,
        [b'1'..=b'9', rest @ ..] => rest.iter().all(u8::is_ascii_digit),
        _ => false,
    };
    if !is_canonical {
        return None;
    }
    (digits.iter()).try_fold(0u32, |value, &digit| {
        value.checked_mul(10)?.checked_add(u32::from(digit - b'0'))
    })
}

#[cfg(test)]
impl Scrollbar {
    pub const fn horizontal(id: u64) -> Self {
        Self { id, axis: HORIZONTAL }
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
