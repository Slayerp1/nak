use super::{
    HOST_HIDDEN, LayoutSolver, MAX_PX, is_hover_layer, is_overlay, is_sticky, is_top_layer,
};
use crate::scroll::{HORIZONTAL, SCROLL_AXIS_BITS, VERTICAL};
use nak_abi::element::{
    ANCHOR_BLOCK_END, ANCHOR_INLINE_END, PLACEMENT_SHIFT, PLACEMENT_STICKY_X, PLACEMENT_STICKY_Y,
    UiElement,
};

const STICKY_AXIS_BITS: [u32; 2] = [
    PLACEMENT_STICKY_X << PLACEMENT_SHIFT,
    PLACEMENT_STICKY_Y << PLACEMENT_SHIFT,
];

/// A sticky element of a frame other than the root, and the element it sticks to on each axis, the nearest ancestor that
/// scrolls on that axis or else the root. Pass 0 or the host sink records the element and Pass 1 finds the two ancestors.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct StickyNode {
    pub(super) index: u32,
    pub(super) scrollers: [u32; 2],
}

impl LayoutSolver {
    /// How far into the box of the scroll container `container` on `axis` the sticky elements that can cover the element
    /// `index` reach once stuck, from the start of the box and from its end, in the last solve. A sticky element counts when
    /// it sticks to `container` on `axis`, is neither the element nor one of its ancestors, has a parent among those
    /// ancestors, since it stays inside its parent, and overlaps the element on the other axis.
    pub fn calculate_sticky_cover(&self, index: usize, container: usize, axis: usize) -> [i32; 2] {
        let count = self.solved_node_count;
        if self.frame.stickies.is_empty() || index >= count || container >= count {
            return [0; 2];
        }
        let elements = self.frame.elements();
        let mut ancestors = Vec::new();
        let mut at = index;
        while at != 0 {
            at = elements[at].parent_idx as usize;
            ancestors.push(at as u32);
        }
        ancestors.reverse();
        let target = self.get_node_rect(index);
        let other = 1 - axis;
        let target_span = [[target.x, target.w], [target.y, target.h]][other];
        let node = self.get_node_rect(container);
        let [box_start, box_length] = [[node.x, node.w], [node.y, node.h]][axis];
        let port = self.calculate_sticky_port(container);
        let [port_start, port_end] = [port[axis], port[axis + 2]];
        let port_sizes = [port[2] - port[0], port[3] - port[1]].map(|size| size.max(0));
        let edges = [port_start - box_start, box_start + box_length - port_end].map(i64::from);
        let end_anchors = [ANCHOR_INLINE_END, ANCHOR_BLOCK_END];
        let mut cover = [0i64; 2];
        for sticky in &self.frame.stickies {
            let sticky_index = sticky.index as usize;
            let flags = elements[sticky_index].layout_flags;
            let parent = elements[sticky_index].parent_idx;
            if sticky_index >= count
                || (flags & HOST_HIDDEN) != 0
                || sticky.scrollers[axis] as usize != container
                || (flags & STICKY_AXIS_BITS[axis]) == 0
                || sticky_index == index
                || ancestors.binary_search(&sticky.index).is_ok()
                || ancestors.binary_search(&parent).is_err()
            {
                continue;
            }
            let rect = self.get_node_rect(sticky_index);
            let span = [[rect.x, rect.w], [rect.y, rect.h]][other];
            let overlaps =
                span[0] < target_span[0] + target_span[1] && target_span[0] < span[0] + span[1];
            if !overlaps {
                continue;
            }
            let inset = self.read_offset_block(sticky_index, port_sizes)[axis];
            let size = i64::from([rect.w, rect.h][axis]);
            let side = usize::from((flags & end_anchors[axis]) != 0);
            cover[side] = cover[side].max(edges[side] + inset + size);
        }
        cover.map(|reach| reach.clamp(0, MAX_PX.into()) as i32)
    }

    // @PERF Stays cold and out of line, so Pass 1 of a frame with no sticky element pays one test of the length of the list
    // @INVARIANT Each axis sticks to the nearest ancestor that scrolls on it, the root where none does, so a container that
    // scrolls only on x leaves its sticky headers to the page on y. A top layer stops the walk as the root does, so a sticky
    // header of a dropdown stays inside it. One walk in index order gives every element up to the last sticky the two
    // containers above it, since a parent comes before its children, so a chain of any depth stays linear
    #[cold]
    #[inline(never)]
    pub(super) fn find_sticky_scrollers(&mut self) {
        let elements = self.frame.elements();
        let last = self
            .frame
            .stickies
            .last()
            .map_or(0, |node| node.index as usize);
        let nearest = &mut self.sticky_walk_indices;
        nearest.clear();
        nearest.resize(2 * (last + 1), 0);
        for index in 1..=last {
            let parent = elements[index].parent_idx as usize;
            let p_flags = elements[parent].layout_flags;
            for axis in [HORIZONTAL, VERTICAL] {
                nearest[2 * index + axis] =
                    if (p_flags & SCROLL_AXIS_BITS[axis]) != 0 || is_top_layer(p_flags) {
                        parent as u32
                    } else {
                        nearest[2 * parent + axis]
                    };
            }
        }
        for node in &mut self.frame.stickies {
            let at = 2 * node.index as usize;
            node.scrollers = [nearest[at], nearest[at + 1]];
        }
    }

    // @PERF Stays cold and out of line, so the place of a frame with no sticky element and no top layer shown pays two tests
    // @INVARIANT The paint order holds the visible elements, a sticky element with its subtree right after the flow siblings
    // before it and before the first overlay sibling after it, or else at the end of the subtree of its parent. Every top
    // layer follows them with its subtree in the order of the frame, the hover layers and the layers inside them last, and
    // leaves out the top layers inside it, which follow it. Every subtree stays one run, so the ends of the runs and a walk
    // with a stack order them in linear time. A child that a frame writes after the subtree of its parent closed starts a
    // run under the nearest open element whose index is at most that of its parent, so every visible element is painted
    // once. `visible_indices` keeps the tree order for the binary searches
    #[cold]
    #[inline(never)]
    pub(super) fn order_paint(&mut self) {
        let elements = self.frame.elements();
        let visible = &self.visible_indices;
        let count = visible.len();
        if count == 0 {
            return;
        }
        // The end of the subtree of each position comes first, and the positions of the open ancestors follow it
        let scratch = &mut self.sticky_walk_indices;
        scratch.clear();
        scratch.resize(count, count as u32);
        for position in 0..count {
            let parent = elements[visible[position] as usize].parent_idx;
            while scratch.len() > count {
                let open = scratch[scratch.len() - 1] as usize;
                if visible[open] <= parent {
                    break;
                }
                scratch[open] = position as u32;
                scratch.pop();
            }
            scratch.push(position as u32);
        }
        scratch.truncate(count);
        let order = &mut self.paint_order;
        order.clear();
        let flags_of = |position: usize| elements[visible[position] as usize].layout_flags;
        // Every run at the top of the visible elements, one under the root, or many when the root itself is not visible
        let mut start = 0;
        while start < count {
            if !is_top_layer(flags_of(start)) {
                push_paint_runs(elements, visible, scratch, order, start);
            }
            start = scratch[start] as usize;
        }
        if self.shown_layer_count == 0 {
            return;
        }
        let is_hover = |position: usize| is_hover_layer(flags_of(position));
        let mut hover_end = 0;
        for position in 0..count {
            if position < hover_end || !is_top_layer(flags_of(position)) {
                continue;
            }
            if is_hover(position) {
                hover_end = scratch[position] as usize;
                continue;
            }
            push_paint_runs(elements, visible, scratch, order, position);
        }
        let mut hover_end = 0;
        for position in 0..count {
            if !is_top_layer(flags_of(position)) || (position >= hover_end && !is_hover(position)) {
                continue;
            }
            if is_hover(position) {
                hover_end = hover_end.max(scratch[position] as usize);
            }
            push_paint_runs(elements, visible, scratch, order, position);
        }
    }

    // @INVARIANT On each axis it sticks on, a sticky element moves only toward the edge of the scrollport it sticks to, as
    // `ComputeStickyOffset` of Chromium does, so a box that overflows its parent stays where the flow put it. It stays
    // inside the content box of its parent, which for a parent that scrolls on that axis is the whole content
    #[cold]
    #[inline(never)]
    pub(super) fn stick_to_scrollport(&mut self, index: usize, parent: usize) {
        let Some(at) = (self.frame.stickies)
            .binary_search_by_key(&(index as u32), |node| node.index)
            .ok()
        else {
            return;
        };
        let scrollers = self.frame.stickies[at].scrollers;
        let flags = self.frame.elements()[index].layout_flags;
        let ports = scrollers.map(|scroller| self.calculate_sticky_port(scroller as usize));
        let port_sizes = [ports[0][2] - ports[0][0], ports[1][3] - ports[1][1]];
        let insets = self.read_offset_block(index, port_sizes.map(|size| size.max(0)));
        let end_anchors = [ANCHOR_INLINE_END, ANCHOR_BLOCK_END];
        let node = self.scratch[index];
        let mut position = [node.x, node.y];
        let sizes = [i64::from(node.w), i64::from(node.h)];
        for axis in [HORIZONTAL, VERTICAL] {
            if (flags & STICKY_AXIS_BITS[axis]) == 0 {
                continue;
            }
            let [port_start, port_end] = [ports[axis][axis], ports[axis][axis + 2]].map(i64::from);
            let [parent_start, parent_end] = self.calculate_sticky_bounds(parent, axis);
            let natural = i64::from(position[axis]);
            let at = if (flags & end_anchors[axis]) != 0 {
                natural.min((port_end - insets[axis] - sizes[axis]).max(parent_start))
            } else {
                natural.max((port_start + insets[axis]).min(parent_end - sizes[axis]))
            };
            position[axis] = at.clamp(-2 * i64::from(MAX_PX), MAX_PX.into()) as i32;
        }
        [self.scratch[index].x, self.scratch[index].y] = position;
    }

    // The left, top, right and bottom edges of the box of `scroller` inside its padding, where its flow children start at a
    // scroll of 0. Chromium and Firefox hold a sticky box inside the content box of its scroll container. A border in NAK
    // draws over the box and leaves the children where the padding puts them, and a sticky child starts there too
    fn calculate_sticky_port(&self, scroller: usize) -> [i32; 4] {
        let node = &self.scratch[scroller];
        let [pad_top, pad_right, pad_bottom, pad_left] =
            self.frame.elements()[scroller].padding.map(i32::from);
        let [left, top] = [node.x + pad_left, node.y + pad_top];
        [
            left,
            top,
            left.max(node.x + node.w - pad_right),
            top.max(node.y + node.h - pad_bottom),
        ]
    }

    fn calculate_sticky_bounds(&self, parent: usize, axis: usize) -> [i64; 2] {
        let elem = &self.frame.elements()[parent];
        let node = &self.scratch[parent];
        let [pad_start, pad_end] = if axis == VERTICAL {
            [elem.padding[0], elem.padding[2]]
        } else {
            [elem.padding[3], elem.padding[1]]
        }
        .map(i64::from);
        let box_start = i64::from([node.x, node.y][axis]);
        if (elem.layout_flags & SCROLL_AXIS_BITS[axis]) != 0
            && let Some(at) = self.frame.find_scroll_record(parent)
        {
            let record = &self.frame.scroll_containers[at];
            let content_start = box_start - i64::from(record.offset[axis]);
            let length = i64::from(record.content[axis]).max([node.w, node.h][axis].into());
            return [content_start + pad_start, content_start + length - pad_end];
        }
        let inner = i64::from([node.inner_w, node.inner_h][axis]);
        [box_start + pad_start, box_start + pad_start + inner]
    }
}

// Pushes the paint order of the run that starts at the visible position `start`, each element pushing its children in
// reverse paint order on the stack past the ends of the runs. A top layer inside the run stays out of it
fn push_paint_runs(
    elements: &[UiElement],
    visible: &[u32],
    scratch: &mut Vec<u32>,
    order: &mut Vec<u32>,
    start: usize,
) {
    let count = visible.len();
    let flags_of = |position: usize| elements[visible[position] as usize].layout_flags;
    scratch.push(start as u32);
    while scratch.len() > count {
        let start = scratch[scratch.len() - 1] as usize;
        scratch.pop();
        order.push(visible[start]);
        let end = scratch[start] as usize;
        let first_pushed = scratch.len();
        let mut segment = start + 1;
        let mut child = start + 1;
        loop {
            let is_end = child >= end;
            if is_end || is_overlay(flags_of(child)) {
                // A top layer sets the bit of an overlay and paints after the runs, so the stickies before it stay in their run
                if !is_end && is_top_layer(flags_of(child)) {
                    child = scratch[child] as usize;
                    continue;
                }
                let mut sticky = segment;
                while sticky < child {
                    if is_sticky(flags_of(sticky)) {
                        scratch.push(sticky as u32);
                    }
                    sticky = scratch[sticky] as usize;
                }
                if is_end {
                    break;
                }
                scratch.push(child as u32);
                child = scratch[child] as usize;
                segment = child;
            } else {
                if !is_sticky(flags_of(child)) {
                    scratch.push(child as u32);
                }
                child = scratch[child] as usize;
            }
        }
        scratch[first_pushed..].reverse();
    }
}
