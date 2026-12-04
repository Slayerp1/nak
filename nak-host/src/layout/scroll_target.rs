//! Ancestor scroll walk that brings a focused element, `#fragment` target, or guest scroll request into sight during
//! layout, stopping at any enclosing top layer so overlays do not scroll the page behind them.

use std::mem;
use std::ops::Range;

use super::{
    HOST_HIDDEN, LayoutSolver, PlaceKey, ScrollContainer, is_top_layer, top_layer::lies_in,
};
use crate::scale::rescale_device_px;
use crate::scroll::{
    HORIZONTAL, LANDED_AXIS, SCROLL_BITS, SavedScroll, ScrollOffset, ScrollStates, ScrollTarget,
    TOP_FRAGMENT_ID, TargetMove, TargetOutcome, VERTICAL, calculate_glide_start,
};
use nak_ui::ScrollAlign;

impl LayoutSolver {
    /// The first element of the last solve, in the order of the frame, whose id is `plain` or `item`, outside what the solve
    /// hid, a compacted element, a hidden top layer and a closed tooltip.
    pub fn find_element_by_ids(&self, plain: u64, item: Option<u64>) -> Option<usize> {
        let elements = self.frame.elements();
        let hidden = self.collect_hidden_spans();
        (0..self.solved_node_count).find(|&index| {
            let id = elements[index].id;
            (id == plain || Some(id) == item) && !self.is_unshown(index, &hidden)
        })
    }

    /// Computes target scroll offsets for each scrollable ancestor of `index` up to an enclosing top layer, aligning each
    /// axis to the start edge when `starts[axis]` is `true` and to the nearest edge otherwise. A scrollable top layer is
    /// the outermost container walked, and a top-layer root itself moves zero containers. Subtracts the inset of stuck
    /// sticky headers that can cover `index` so the target lands clear of them, using `read_offset` as each container's
    /// starting position.
    pub fn calculate_into_view_offsets(
        &self,
        index: usize,
        starts: [bool; 2],
        read_offset: impl Fn(&ScrollContainer) -> [i32; 2],
    ) -> Vec<ScrollOffset> {
        let mut offsets = Vec::new();
        let elements = self.frame.elements();
        let rect = self.get_node_rect(index);
        let mut places = [rect.x, rect.y].map(i64::from);
        let lengths = [rect.w, rect.h].map(i64::from);
        let mut at = index;
        while at != 0 && !is_top_layer(elements[at].layout_flags) {
            at = elements[at].parent_idx as usize;
            if (elements[at].layout_flags & SCROLL_BITS) == 0 {
                continue;
            }
            let Some(record_at) = self.frame.find_scroll_record(at) else {
                continue;
            };
            let record = self.frame.scroll_containers[record_at];
            let max = self.calculate_max_scroll(&record);
            let container_box = self.get_node_rect(at);
            let boxes = [
                [container_box.x, container_box.w],
                [container_box.y, container_box.h],
            ];
            let current = read_offset(&record).map(i64::from);
            let mut offset = record.offset;
            for axis in [HORIZONTAL, VERTICAL] {
                let placed = i64::from(record.offset[axis]);
                let [box_start, box_length] = boxes[axis].map(i64::from);
                let [start_cover, end_cover] =
                    self.calculate_sticky_cover(index, at, axis).map(i64::from);
                let start_cover = start_cover.min(box_length.max(0));
                let range_start = box_start + start_cover;
                let range_length = (box_length - start_cover - end_cover).max(0);
                let start = places[axis] - (current[axis] - placed);
                let past_end = start + lengths[axis] - (range_start + range_length);
                let delta = if starts[axis] || start < range_start {
                    range_start - start
                } else if past_end > 0 {
                    -past_end.min(start - range_start)
                } else {
                    0
                };
                let after = (current[axis] - delta).clamp(0, max[axis].into());
                offset[axis] = after as i32;
                places[axis] -= after - placed;
            }
            offsets.push(ScrollOffset {
                id: record.id,
                offset,
            });
        }
        offsets
    }

    // @INVARIANT The target of `scrolls` moves the records between the correction by the anchors and the choice of the next
    // anchors, so the correction does not undo it, and a moved record chooses its anchor at the place the target gave it.
    // A fragment whose element is absent does not move a container and stays armed, and an element the guest asked for
    // clears with its solve, found or missing
    pub(super) fn apply_scroll_target(
        &mut self,
        scrolls: &ScrollStates,
        placed: PlaceKey,
    ) -> Option<TargetOutcome> {
        let target = scrolls.target()?;
        let sticks_at_end = matches!(
            target,
            ScrollTarget::Fragment { .. } | ScrollTarget::Element { .. }
        );
        let keeps_landed = matches!(target, ScrollTarget::Element { .. });
        let mut outcome = match target {
            ScrollTarget::Top => TargetOutcome {
                moves: self.collect_root_start(),
                left: None,
            },
            ScrollTarget::Fragment { plain, item } => {
                let moves = match self.find_element_by_ids(*plain, *item) {
                    Some(index) => self.collect_into_view_moves(index, [false, true]),
                    None if *plain == TOP_FRAGMENT_ID => self.collect_root_start(),
                    None => return None,
                };
                TargetOutcome { moves, left: None }
            }
            ScrollTarget::Offsets(saved) => self.take_saved_offsets(saved, scrolls),
            // The element is judged where the glides of its containers land. An axis already at its destination keeps
            // its glide as `LANDED_AXIS`, and a landed y keeps the stick to the bottom
            ScrollTarget::Element { id, align } => {
                let starts = [*align == ScrollAlign::Start; 2];
                let moves = (self.find_element_by_ids(*id, None)).map_or_else(Vec::new, |index| {
                    self.collect_element_moves(index, starts, scrolls)
                });
                TargetOutcome { moves, left: None }
            }
        };
        let glides = scrolls.allows_target_glide() && scrolls.is_smooth;
        let mut has_moved = false;
        let requested = mem::take(&mut outcome.moves);
        for pair in requested {
            let Some(at) = self.find_scroll_record_by_id(pair.id) else {
                continue;
            };
            let record = self.frame.scroll_containers[at];
            let max = self.calculate_max_scroll(&record);
            let container_box = self.get_node_rect(record.index as usize);
            let boxes = [container_box.w, container_box.h];
            let destination = [HORIZONTAL, VERTICAL].map(|axis| match pair.offset[axis] {
                LANDED_AXIS => record.offset[axis],
                offset => offset.clamp(0, max[axis]),
            });
            let moved = &mut self.frame.scroll_containers[at];
            for axis in [HORIZONTAL, VERTICAL] {
                let start = calculate_glide_start(
                    moved.offset[axis],
                    destination[axis],
                    boxes[axis],
                    glides,
                );
                has_moved |= start != moved.offset[axis];
                moved.offset[axis] = start;
            }
            let reaches_end = max[VERTICAL] > 0 && destination[VERTICAL] >= max[VERTICAL];
            let offset = [HORIZONTAL, VERTICAL].map(|axis| {
                if keeps_landed && pair.offset[axis] == LANDED_AXIS {
                    LANDED_AXIS
                } else {
                    destination[axis]
                }
            });
            outcome.moves.push(TargetMove {
                id: pair.id,
                offset,
                sticks: if sticks_at_end {
                    reaches_end
                } else {
                    pair.sticks
                },
            });
        }
        if has_moved {
            self.place_again(placed);
        }
        Some(outcome)
    }

    fn collect_root_start(&self) -> Vec<TargetMove> {
        (self.find_root_scroll().into_iter())
            .map(|record| TargetMove {
                id: record.id,
                offset: [0; 2],
                sticks: false,
            })
            .collect()
    }

    fn collect_into_view_moves(&self, index: usize, starts: [bool; 2]) -> Vec<TargetMove> {
        (self
            .calculate_into_view_offsets(index, starts, |record| record.offset)
            .into_iter())
        .map(|pair| TargetMove {
            id: pair.id,
            offset: pair.offset,
            sticks: false,
        })
        .collect()
    }

    fn collect_element_moves(
        &self,
        index: usize,
        starts: [bool; 2],
        scrolls: &ScrollStates,
    ) -> Vec<TargetMove> {
        let resting = |record: &ScrollContainer| {
            let pending = scrolls.calculate_pending_glide_px(record.id);
            let max = self.calculate_max_scroll(record);
            [HORIZONTAL, VERTICAL]
                .map(|axis| (record.offset[axis].saturating_sub(pending[axis])).clamp(0, max[axis]))
        };
        (self
            .calculate_into_view_offsets(index, starts, resting)
            .into_iter())
        .filter_map(|pair| {
            let at = self.find_scroll_record_by_id(pair.id)?;
            let rest = resting(&self.frame.scroll_containers[at]);
            let offset = [HORIZONTAL, VERTICAL].map(|axis| {
                if pair.offset[axis] == rest[axis] {
                    LANDED_AXIS
                } else {
                    pair.offset[axis]
                }
            });
            (offset != [LANDED_AXIS; 2]).then_some(TargetMove {
                id: pair.id,
                offset,
                sticks: false,
            })
        })
        .collect()
    }

    // An axis whose container is absent, hidden or too short stays as the target, so a later frame with more content takes
    // it, and an axis that landed does not move again over the correction of its anchor. A container that kept to its bottom
    // lands at the bottom of its new content
    fn take_saved_offsets(&self, saved: &SavedScroll, scrolls: &ScrollStates) -> TargetOutcome {
        let scale_permille = self.scale_permille();
        let hidden = self.collect_hidden_spans();
        let mut moves = Vec::new();
        let mut waiting = SavedScroll {
            scale_permille,
            ..SavedScroll::default()
        };
        for pair in &saved.offsets {
            let mut offset = pair.offset.map(|offset| match offset {
                LANDED_AXIS => LANDED_AXIS,
                offset => rescale_device_px(offset, saved.scale_permille, scale_permille),
            });
            let record = (self.find_scroll_record_by_id(pair.id))
                .map(|at| self.frame.scroll_containers[at])
                .filter(|record| !self.is_unshown(record.index as usize, &hidden));
            let Some(record) = record else {
                waiting.offsets.push(ScrollOffset {
                    id: pair.id,
                    offset,
                });
                if saved.stuck_ids.contains(&pair.id) {
                    waiting.stuck_ids.push(pair.id);
                }
                continue;
            };
            let max = self.calculate_max_scroll(&record);
            if record.sticks_to_bottom && saved.stuck_ids.contains(&pair.id) {
                offset[VERTICAL] = max[VERTICAL];
            }
            let fits = [HORIZONTAL, VERTICAL].map(|axis| offset[axis] <= max[axis]);
            if fits.contains(&false) {
                let left = [HORIZONTAL, VERTICAL].map(|axis| {
                    if fits[axis] {
                        LANDED_AXIS
                    } else {
                        offset[axis]
                    }
                });
                waiting.offsets.push(ScrollOffset {
                    id: pair.id,
                    offset: left,
                });
            }
            let sticks = match offset[VERTICAL] {
                LANDED_AXIS => scrolls.is_stuck(pair.id),
                _ => saved.stuck_ids.contains(&pair.id),
            };
            moves.push(TargetMove {
                id: pair.id,
                offset,
                sticks,
            });
        }
        let left = (!waiting.offsets.is_empty()).then_some(ScrollTarget::Offsets(waiting));
        TargetOutcome { moves, left }
    }

    fn is_unshown(&self, index: usize, hidden: &[Range<usize>]) -> bool {
        if index >= self.solved_node_count || lies_in(hidden, index) {
            return true;
        }
        if self.compact.hidden.is_empty() {
            return false;
        }
        let elements = self.frame.elements();
        let mut at = index;
        loop {
            if (elements[at].layout_flags & HOST_HIDDEN) != 0 {
                return true;
            }
            if at == 0 {
                return false;
            }
            at = elements[at].parent_idx as usize;
        }
    }
}

pub(super) fn is_target_moved(moves: &[TargetMove], id: u64) -> bool {
    moves.iter().any(|moved| moved.id == id)
}
