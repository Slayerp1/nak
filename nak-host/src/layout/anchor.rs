use super::scroll_target::is_target_moved;
use super::{FocusedField, HOST_HIDDEN, LayoutSolver, PlaceKey, ScrollContainer, clamp_to_i32};
use crate::scroll::{ScrollStates, TargetOutcome, VERTICAL};
use nak_abi::element::{DISABLED_ID, LAYOUT_SCROLL_Y, PLACEMENT_MASK, UiElement};

/// The element a scroll container keeps in place on y when its content changes above it, chosen as CSS Scroll Anchoring
/// chooses it, with its id, its index in the frame it was chosen in and its y in the content, its distance from the top of
/// the box of the container at a scroll of 0. A container scrolled to its top has none, and its id is 0.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct Anchor {
    pub id: u64,
    pub index: u32,
    pub content_y: i32,
}

impl LayoutSolver {
    // @PERF Stays cold and out of line, so the place of a frame without a scroll container or a scroll target pays two tests.
    // A place keeps the anchor of a container that has not scrolled since it was chosen, so a scroll of the page
    // around a long list cut by the window walks none of its rows
    // @INVARIANT A solve that measured moves the scroll of each container by how far its anchor moved inside the content,
    // from the scroll the anchor was chosen at, and one second place settles nested containers too, since an outer scroll
    // moves the box of an inner container and its content together. A container stuck to the bottom keeps the bottom, and
    // so does the scroll container of a virtual list that seeks its end
    #[cold]
    #[inline(never)]
    pub(super) fn anchor_scroll_containers(
        &mut self,
        scrolls: &ScrollStates,
        has_measured: bool,
        placed: PlaceKey,
        focused_field: Option<FocusedField>,
    ) -> Option<TargetOutcome> {
        if has_measured && self.correct_scroll_offsets(scrolls) {
            self.place_again(placed);
        }
        let outcome = self.apply_scroll_target(scrolls, placed);
        let moves = outcome
            .as_ref()
            .map_or(&[][..], |outcome| &outcome.moves[..]);
        let field_index = focused_field.and_then(|focus| self.find_field_index(focus.id));
        for at in 0..self.frame.scroll_containers.len() {
            let record = self.frame.scroll_containers[at];
            let anchor = if record.offset[VERTICAL] <= 0 {
                Anchor::default()
            } else if !is_target_moved(moves, record.id)
                && let Some(index) = self.find_kept_anchor(&record, scrolls)
            {
                self.build_anchor(&record, index)
            } else {
                self.choose_anchor(&record, field_index)
            };
            self.frame.scroll_anchors[at] = anchor;
        }
        outcome
    }

    pub(super) fn place_again(&mut self, placed: PlaceKey) {
        if self.frame.aligns_baselines {
            self.place_elements::<true>(placed);
        } else {
            self.place_elements::<false>(placed);
        }
    }

    fn correct_scroll_offsets(&mut self, scrolls: &ScrollStates) -> bool {
        let mut has_moved = false;
        for at in 0..self.frame.scroll_containers.len() {
            let record = self.frame.scroll_containers[at];
            let anchor = scrolls.find_anchor(record.id);
            let base = scrolls.find_offset(record.id)[VERTICAL];
            if anchor.id == 0 || base <= 0 || self.keeps_end(&record, scrolls) {
                continue;
            }
            let container = record.index as usize;
            let Some(index) = self.find_anchored_element(container, anchor) else {
                continue;
            };
            let content_y =
                self.calculate_anchor_content_y(container, index, record.offset[VERTICAL]);
            let delta = content_y - i64::from(anchor.content_y);
            let max = self.calculate_max_scroll(&record)[VERTICAL];
            let offset = (i64::from(base) + delta).clamp(0, max.into()) as i32;
            if offset != record.offset[VERTICAL] {
                self.frame.scroll_containers[at].offset[VERTICAL] = offset;
                has_moved = true;
            }
        }
        has_moved
    }

    fn find_kept_anchor(&self, record: &ScrollContainer, scrolls: &ScrollStates) -> Option<usize> {
        let anchor = scrolls.find_kept_anchor(record.id);
        if anchor.id == 0 {
            return None;
        }
        let container = record.index as usize;
        let port = self.calculate_scrollport(container);
        self.find_anchored_element(container, anchor)
            .filter(|&index| meets_port(self.read_box(index), port))
    }

    // The text input with focus comes first, as in Chromium. The walk runs over the visible elements while no outer clip
    // cuts the scrollport, so the anchor stays the same at any scroll of the page around the container
    fn choose_anchor(&self, record: &ScrollContainer, field_index: Option<usize>) -> Anchor {
        let container = record.index as usize;
        let port = self.calculate_scrollport(container);
        let [port_left, port_top, port_right, port_bottom] = port;
        let clip = self.scratch[container].clip_rect;
        let is_focused_anchor = |index: usize| {
            let id = self.frame.elements()[index].id;
            id != 0
                && id != DISABLED_ID
                && self.is_walked_by(container, index)
                && meets_port(self.read_box(index), port)
        };
        let index = if let Some(index) = field_index.filter(|&index| is_focused_anchor(index)) {
            Some(index)
        } else if clip.min_x <= port_left
            && clip.min_y <= port_top
            && clip.max_x >= port_right
            && clip.max_y >= port_bottom
        {
            self.walk_visible_elements(container, port)
        } else {
            self.walk_children(container, port)
        };
        index.map_or(Anchor::default(), |index| self.build_anchor(record, index))
    }

    // An element with the id 0 is no candidate, since a new frame finds its anchor only by the id
    fn walk_visible_elements(&self, container: usize, port: [i32; 4]) -> Option<usize> {
        let elements = self.frame.elements();
        let visible = &self.visible_indices;
        let mut position = visible.partition_point(|&index| index as usize <= container);
        let mut bound = container;
        let mut fallback = None;
        while let Some(&index) = visible.get(position) {
            let index = index as usize;
            let elem = &elements[index];
            if (elem.parent_idx as usize) < bound {
                break;
            }
            position += 1;
            let rect = self.read_box(index);
            let flags = elem.layout_flags;
            if (flags & PLACEMENT_MASK) != 0
                || self.frame.has_flow_offset(index)
                || !meets_port(rect, port)
            {
                position = skip_visible_subtree(elements, visible, position, index);
                continue;
            }
            if elem.id != 0 && elem.id != DISABLED_ID {
                if lies_inside_port(rect, port) {
                    return Some(index);
                }
                fallback = Some(index);
                bound = index;
            }
            if (flags & LAYOUT_SCROLL_Y) != 0 {
                position = skip_visible_subtree(elements, visible, position, index);
            }
        }
        fallback
    }

    fn walk_children(&self, container: usize, port: [i32; 4]) -> Option<usize> {
        let elements = self.frame.elements();
        let mut bound = container;
        let mut fallback = None;
        let mut index = self.intrinsic[container].first_child as usize;
        while index != 0 {
            let elem = &elements[index];
            let rect = self.read_box(index);
            let flags = elem.layout_flags;
            if (flags & PLACEMENT_MASK) != 0
                || self.frame.has_flow_offset(index)
                || !meets_port(rect, port)
            {
                index = self.find_next_in_walk(index, false, bound);
                continue;
            }
            if elem.id != 0 && elem.id != DISABLED_ID {
                if lies_inside_port(rect, port) {
                    return Some(index);
                }
                fallback = Some(index);
                bound = index;
            }
            index = self.find_next_in_walk(index, (flags & LAYOUT_SCROLL_Y) == 0, bound);
        }
        fallback
    }

    fn find_next_in_walk(&self, index: usize, descends: bool, bound: usize) -> usize {
        let first_child = self.intrinsic[index].first_child as usize;
        if descends && first_child != 0 {
            return first_child;
        }
        let mut at = index;
        while at != bound {
            let sibling = self.intrinsic[at].next_sibling as usize;
            if sibling != 0 {
                return sibling;
            }
            at = self.frame.elements()[at].parent_idx as usize;
        }
        0
    }

    fn build_anchor(&self, record: &ScrollContainer, index: usize) -> Anchor {
        let container = record.index as usize;
        let content_y = self.calculate_anchor_content_y(container, index, record.offset[VERTICAL]);
        Anchor {
            id: self.frame.elements()[index].id,
            index: index as u32,
            content_y: clamp_to_i32(content_y),
        }
    }

    fn find_anchored_element(&self, container: usize, anchor: Anchor) -> Option<usize> {
        let elements = self.frame.elements();
        let stored = anchor.index as usize;
        if elements
            .get(stored)
            .is_some_and(|elem| elem.id == anchor.id)
            && self.is_walked_by(container, stored)
        {
            return Some(stored);
        }
        let mut index = container + 1;
        while index < elements.len() && elements[index].parent_idx as usize >= container {
            let flags = elements[index].layout_flags;
            let has_flow_offset = self.frame.has_flow_offset(index);
            if (flags & (PLACEMENT_MASK | HOST_HIDDEN)) == 0
                && !has_flow_offset
                && elements[index].id == anchor.id
            {
                return Some(index);
            }
            index = if (flags & (PLACEMENT_MASK | LAYOUT_SCROLL_Y | HOST_HIDDEN)) != 0
                || has_flow_offset
            {
                find_subtree_end(elements, index)
            } else {
                index + 1
            };
        }
        None
    }

    fn is_walked_by(&self, container: usize, index: usize) -> bool {
        let elements = self.frame.elements();
        if index <= container
            || (elements[index].layout_flags & (PLACEMENT_MASK | HOST_HIDDEN)) != 0
            || self.frame.has_flow_offset(index)
        {
            return false;
        }
        let mut at = elements[index].parent_idx as usize;
        while at > container {
            if (elements[at].layout_flags & (PLACEMENT_MASK | LAYOUT_SCROLL_Y)) != 0
                || self.frame.has_flow_offset(at)
            {
                return false;
            }
            at = elements[at].parent_idx as usize;
        }
        at == container
    }

    fn read_box(&self, index: usize) -> [i64; 4] {
        let node = &self.scratch[index];
        let [left, top] = [node.x, node.y].map(i64::from);
        [left, top, left + i64::from(node.w), top + i64::from(node.h)]
    }

    fn calculate_anchor_content_y(&self, container: usize, index: usize, offset: i32) -> i64 {
        let [anchor_y, container_y] = [index, container].map(|at| i64::from(self.scratch[at].y));
        anchor_y - container_y + i64::from(offset)
    }
}

fn meets_port(rect: [i64; 4], [left, top, right, bottom]: [i32; 4]) -> bool {
    let [port_left, port_top, port_right, port_bottom] = [left, top, right, bottom].map(i64::from);
    rect[0] < port_right && rect[2] > port_left && rect[1] < port_bottom && rect[3] > port_top
}

fn lies_inside_port(rect: [i64; 4], [left, top, right, bottom]: [i32; 4]) -> bool {
    let [port_left, port_top, port_right, port_bottom] = [left, top, right, bottom].map(i64::from);
    rect[0] >= port_left && rect[1] >= port_top && rect[2] <= port_right && rect[3] <= port_bottom
}

pub(super) fn find_subtree_end(elements: &[UiElement], index: usize) -> usize {
    (index + 1..elements.len())
        .find(|&at| (elements[at].parent_idx as usize) < index)
        .unwrap_or(elements.len())
}

fn skip_visible_subtree(
    elements: &[UiElement],
    visible: &[u32],
    mut position: usize,
    index: usize,
) -> usize {
    while visible
        .get(position)
        .is_some_and(|&next| elements[next as usize].parent_idx as usize >= index)
    {
        position += 1;
    }
    position
}
