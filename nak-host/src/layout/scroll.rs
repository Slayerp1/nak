//! The scroll containers of the solver, the checks of their ids in Pass 0, the heights of the panes in Pass 3, their
//! offsets before place, and their borders and thumbs in emit.

use super::{
    CapturedFrame, ClipRect, FontMetrics, IdRefusal, LayoutError, LayoutSolver, ScrollContainer,
    build_box_primitive, clamp_to_px, container_mode, is_baseline_row, is_overlay,
    read_border_sides, read_size_bounds,
};
use crate::scale::to_device_size;
use crate::scroll::{
    SCROLLBAR_BAND_PX, SCROLLBAR_HOT_THUMB_PX, SCROLLBAR_THUMB_PX, ScrollStates, Scrollbar,
    THUMB_EDGE_PX, THUMB_HOT_EDGE, THUMB_HOT_FILL, THUMB_REST_EDGE, THUMB_REST_FILL, VERTICAL,
    calculate_scroll_thumb,
};
use nak_abi::{
    BORDER_BOTTOM, BORDER_RIGHT, BORDER_TOP, CONTAINER_COL, CONTAINER_ROW, DISABLED_ID,
    GpuPrimitive, LAYOUT_EXPAND_H, LAYOUT_HIDE_SCROLLBAR, LAYOUT_SCROLL_Y, PRIM_KIND_BOX,
    UiElement,
};

impl LayoutSolver {
    /// The scroll containers of the frame, with the content and the offsets of the last solve.
    pub fn scroll_containers(&self) -> &[ScrollContainer] {
        &self.frame.scroll_containers
    }

    /// The record of the root when the root scrolls.
    pub fn find_root_scroll(&self) -> Option<ScrollContainer> {
        (self.frame.scroll_containers.first())
            .filter(|record| record.index == 0)
            .copied()
    }

    /// The content height of the root in the last solve, as tall as its box when the root does not scroll.
    pub fn calculate_root_content_h(&self) -> i32 {
        match self.find_root_scroll() {
            Some(record) => record.content[VERTICAL],
            None => self.scratch.first().map_or(0, |root| root.h),
        }
    }

    /// How far the container of `record` scrolls on each axis in the last solve, 0 before its first solve.
    pub fn calculate_max_scroll(&self, record: &ScrollContainer) -> [i32; 2] {
        let index = record.index as usize;
        if index >= self.solved_node_count {
            return [0; 2];
        }
        let node = &self.scratch[index];
        [record.content[0] - node.w, record.content[1] - node.h].map(|excess| excess.max(0))
    }

    /// The band of the vertical scrollbar of the container `index` in the last solve, at the right edge of its box and
    /// inside each side its border draws at rest, where no side set draws all four, at the scale of the chrome.
    pub fn calculate_scroll_band(&self, index: usize, chrome_scale_permille: u16) -> ClipRect {
        let elem = &self.frame.elements()[index];
        let border_sides = read_border_sides(&self.frame.ext_words, elem);
        let inset = |side: u8| {
            if border_sides == 0 || (border_sides & side) != 0 {
                i32::from(elem.border_width)
            } else {
                0
            }
        };
        let node = &self.scratch[index];
        let band_w = to_device_size(SCROLLBAR_BAND_PX.into(), chrome_scale_permille) as i32;
        let right = node.x + node.w - inset(BORDER_RIGHT);
        let top = node.y + inset(BORDER_TOP);
        let bottom = node.y + node.h - inset(BORDER_BOTTOM);
        ClipRect::from_rect(right - band_w, top, band_w, (bottom - top).max(0))
    }
}

impl CapturedFrame {
    // @PERF Stays cold and out of line, so a frame with no scroll container pays one test of the length of the list
    // @INVARIANT The root keys its scroll by any id, its 0 included, because no other container can have the id 0, and
    // every key of a frame differs, so a container never takes the scroll of another
    #[cold]
    #[inline(never)]
    pub(super) fn check_scroll_ids(&mut self) -> Result<(), LayoutError> {
        let records = &mut self.scroll_containers;
        for record in records.iter().filter(|record| record.index != 0) {
            let reason = match record.id {
                0 => IdRefusal::Zero,
                DISABLED_ID => IdRefusal::Disabled,
                _ => continue,
            };
            let index = record.index as usize;
            return Err(LayoutError::InvalidScroll { index, reason });
        }
        if records.len() < 2 {
            return Ok(());
        }
        // @PERF Sorts the list by id in place and back by index, error or not, so a warm Pass 0 allocates nothing
        records.sort_unstable_by_key(|record| (record.id, record.index));
        let repeated = (records.windows(2))
            .find(|pair| pair[0].id == pair[1].id)
            .map(|pair| pair[1].index as usize);
        records.sort_unstable_by_key(|record| record.index);
        match repeated {
            Some(index) => Err(LayoutError::InvalidScroll {
                index,
                reason: IdRefusal::Repeated,
            }),
            None => Ok(()),
        }
    }

    // @PERF Stays cold and out of line, so `write_element` keeps the body `Ui::emit` takes inline
    #[cold]
    #[inline(never)]
    pub(super) fn record_scroll_container(&mut self, id: u64) {
        let index = self.elements.len() as u32;
        self.scroll_containers.push(ScrollContainer {
            index,
            id,
            ..ScrollContainer::default()
        });
    }

    pub(super) fn find_scroll_record(&self, index: usize) -> Option<usize> {
        (self.scroll_containers)
            .binary_search_by_key(&(index as u32), |record| record.index)
            .ok()
    }

    // @PERF Stays cold and out of line, so the place loop keeps no cursor into the records in a register or on the stack.
    // A cursor that lived across the loop spilled the flags of every element, and the place and emit row of the dashboard
    // was 3.4 % slower
    #[cold]
    #[inline(never)]
    pub(super) fn find_scroll_offset(&self, index: usize) -> [i32; 2] {
        self.find_scroll_record(index)
            .map_or([0; 2], |at| self.scroll_containers[at].offset)
    }
}

impl LayoutSolver {
    // @PERF Stays cold and out of line, so the Pass 3 loop pays one test for the boxes with bounds and the scroll containers
    // @INVARIANT A scroll container measures its content at every height and keeps it in its record. Its box is its height,
    // the least of its bounds where a parent whose height does not come from its children hands out the height left to an
    // `expand_h` child, and its content inside its bounds everywhere else. The `expand_h` pass then cuts it to a column that
    // `max_h` cuts and stretches it to a row, and a wrap, a stack, a masonry and a row on the baseline stretch it only to
    // its line
    #[cold]
    #[inline(never)]
    pub(super) fn measure_bounded_height<const ALIGNS_BASELINES: bool, const HAS_CQ: bool>(
        &mut self,
        index: usize,
        h: i64,
        scale_permille: u16,
        metrics: &mut impl FontMetrics,
    ) -> i64 {
        let elem = self.frame.elements()[index];
        let flags = elem.layout_flags;
        let bounds = read_size_bounds(&self.frame.ext_words, &elem);
        if (flags & LAYOUT_SCROLL_Y) == 0 {
            return bounds.cut_height(h);
        }
        let content_h = if elem.height > 0 {
            self.measure_content_height::<ALIGNS_BASELINES, HAS_CQ>(
                index,
                &elem,
                true,
                scale_permille,
                metrics,
            )
        } else {
            h
        };
        if let Some(at) = self.frame.find_scroll_record(index) {
            self.frame.scroll_containers[at].content =
                [self.scratch[index].w, clamp_to_px(content_h)];
        }
        if elem.height > 0 {
            bounds.cut_height(h)
        } else if (flags & LAYOUT_EXPAND_H) != 0 && index != 0 && self.has_given_height(index) {
            bounds.min_h
        } else {
            bounds.cut_height(content_h)
        }
    }

    // @PERF Stays cold and out of line, so the `expand_h` pass tests one bit for the expanding children of a column
    // @INVARIANT A pane gives a column whose height comes from its children its content, so when the `max_h` of the column
    // cuts it, the panes of `expand_h` and `scroll_y` share the overflow in proportion to their heights, as `flex-shrink`
    // does, each down to its `min_h`. A pane that its share takes below its `min_h` stops there, and the next round shares
    // the rest over the others
    #[cold]
    #[inline(never)]
    pub(super) fn shrink_scroll_panes(&mut self, column: usize) {
        let elem = self.frame.elements()[column];
        let child_count = self.intrinsic[column].child_count;
        let gaps = i64::from(child_count.saturating_sub(1)) * i64::from(elem.gap);
        let used_h = i64::from(self.scratch[column].used_child_h);
        let mut overflow = used_h + gaps - i64::from(self.scratch[column].inner_h);
        let first = self.intrinsic[column].first_child as usize;
        let read_room = |solver: &Self, child: usize| {
            let elem = &solver.frame.elements()[child];
            let flags = elem.layout_flags;
            let pane_bits = LAYOUT_EXPAND_H | LAYOUT_SCROLL_Y;
            let is_pane =
                (flags & pane_bits) == pane_bits && elem.height == 0 && !is_overlay(flags);
            let h = i64::from(solver.scratch[child].h);
            let min_h = read_size_bounds(&solver.frame.ext_words, elem).min_h;
            (is_pane && h > min_h).then_some((h, min_h))
        };
        let mut shrunk = 0;
        while overflow > 0 {
            let mut weight = 0i128;
            let mut child = first;
            while child != 0 {
                if let Some((h, _)) = read_room(self, child) {
                    weight += i128::from(h);
                }
                child = self.intrinsic[child].next_sibling as usize;
            }
            if weight == 0 {
                break;
            }
            let mut is_capped = false;
            let mut child = first;
            while child != 0 {
                if let Some((h, min_h)) = read_room(self, child)
                    && i128::from(overflow) * i128::from(h) >= i128::from(h - min_h) * weight
                {
                    self.scratch[child].h = clamp_to_px(min_h);
                    overflow -= h - min_h;
                    shrunk += h - min_h;
                    is_capped = true;
                }
                child = self.intrinsic[child].next_sibling as usize;
            }
            if is_capped {
                continue;
            }
            let mut weight_before = 0i128;
            let mut handed = 0i128;
            let mut child = first;
            while child != 0 {
                if let Some((h, _)) = read_room(self, child) {
                    weight_before += i128::from(h);
                    let after = (2 * i128::from(overflow) * weight_before + weight) / (2 * weight);
                    self.scratch[child].h = clamp_to_px(h - (after - handed) as i64);
                    handed = after;
                }
                child = self.intrinsic[child].next_sibling as usize;
            }
            shrunk += overflow;
            overflow = 0;
        }
        self.scratch[column].used_child_h = clamp_to_px(used_h - shrunk);
    }

    // @PERF Stays cold and out of line, so the `expand_h` pass tests one word for the children with bounds and the panes
    // @INVARIANT A row and an overlay stretch a pane of `scroll_y` to the inner height of the parent, below the content of the
    // pane too, and any other child only up from its height. Both stay inside their bounds
    #[cold]
    #[inline(never)]
    pub(super) fn calculate_stretched_height(&self, index: usize, h: i64) -> i64 {
        let elem = &self.frame.elements()[index];
        let h = if (elem.layout_flags & LAYOUT_SCROLL_Y) != 0 && elem.height == 0 {
            i64::from(self.scratch[elem.parent_idx as usize].inner_h)
        } else {
            h
        };
        read_size_bounds(&self.frame.ext_words, elem).cut_height(h)
    }

    // @INVARIANT Place runs at offsets inside the content, so a container whose content lost height draws its end in this
    // frame and the hit test lands on what is drawn
    #[cold]
    #[inline(never)]
    pub(super) fn take_scroll_offsets(&mut self, scrolls: &ScrollStates) {
        for at in 0..self.frame.scroll_containers.len() {
            let record = self.frame.scroll_containers[at];
            let max = self.calculate_max_scroll(&record);
            let offset = scrolls.find_offset(record.id);
            self.frame.scroll_containers[at].offset =
                [0, 1].map(|axis| offset[axis].clamp(0, max[axis]));
        }
    }

    // @INVARIANT The border of a scroll container goes to the close of its subtree, as its paint gave it here, so the
    // content that scrolls passes under it as in CSS, and a hover or a press paints it there too
    #[cold]
    #[inline(never)]
    pub(super) fn open_scroll_container(&mut self, index: usize, elem: &mut UiElement) -> u32 {
        let record = self.frame.find_scroll_record(index).unwrap_or_default();
        self.open_scrolls.push(OpenScroll {
            index: index as u32,
            record,
            border_color: elem.border_color,
            border_width: elem.border_width,
            border_sides: read_border_sides(&self.frame.ext_words, elem),
            corner_radius: elem.corner_radius,
        });
        elem.border_width = 0;
        index as u32
    }

    // Writes the closing primitives of every open container whose subtree ends before an element under `parent`, and returns
    // the index of the container left open, or 0
    #[cold]
    #[inline(never)]
    pub(super) fn close_scroll_containers(
        &mut self,
        parent: u32,
        view_rect: ClipRect,
        scrolls: &ScrollStates,
        out_primitives: &mut [GpuPrimitive],
        written: &mut usize,
        dropped: &mut usize,
    ) -> u32 {
        while let Some(&open) = self.open_scrolls.last()
            && parent < open.index
        {
            self.open_scrolls.pop();
            self.write_scroll_closing(open, view_rect, scrolls, out_primitives, written, dropped);
        }
        self.open_scrolls.last().map_or(0, |open| open.index)
    }

    // The border of the container as its paint draws it, and its thumb, which lies centered in the band at the right edge of
    // the box, inside the sides of the border at rest that the View hit-tests, wider and darker while the pointer is on the
    // band or drags it
    pub(super) fn write_scroll_closing(
        &self,
        open: OpenScroll,
        view_rect: ClipRect,
        scrolls: &ScrollStates,
        out_primitives: &mut [GpuPrimitive],
        written: &mut usize,
        dropped: &mut usize,
    ) {
        let index = open.index as usize;
        let node = self.scratch[index];
        let elem = &self.frame.elements()[index];
        let mut write = |primitive: GpuPrimitive| {
            if *written == out_primitives.len() {
                *dropped += 1;
            } else {
                out_primitives[*written] = primitive;
                *written += 1;
            }
        };
        if open.border_width > 0 && (open.border_color & 0xFF) != 0 {
            let parent_clip = if index == 0 {
                view_rect
            } else {
                self.calculate_content_clip(elem.parent_idx as usize)
            };
            let border = UiElement {
                border_color: open.border_color,
                border_width: open.border_width,
                corner_radius: open.corner_radius,
                ..UiElement::default()
            };
            let [x, y, w, h] = [node.x, node.y, node.w, node.h];
            write(build_box_primitive(
                border,
                open.border_sides,
                x,
                y,
                w,
                h,
                parent_clip,
                PRIM_KIND_BOX,
            ));
        }
        let Some(record) = self.frame.scroll_containers.get(open.record) else {
            return;
        };
        if !scrolls.draws_scrollbars || (elem.layout_flags & LAYOUT_HIDE_SCROLLBAR) != 0 {
            return;
        }
        let chrome_scale = scrolls.chrome_scale_permille;
        let band = self.calculate_scroll_band(index, chrome_scale);
        let track = band.max_y - band.min_y;
        let content = record.content[VERTICAL];
        let offset = record.offset[VERTICAL];
        let Some(thumb) = calculate_scroll_thumb(track, node.h, content, offset, chrome_scale)
        else {
            return;
        };
        let bar = Scrollbar::vertical(record.id);
        let is_hot = scrolls.active_bar == Some(bar);
        let [thumb_px, fill, edge] = if is_hot {
            [
                SCROLLBAR_HOT_THUMB_PX.into(),
                THUMB_HOT_FILL,
                THUMB_HOT_EDGE,
            ]
        } else {
            [SCROLLBAR_THUMB_PX.into(), THUMB_REST_FILL, THUMB_REST_EDGE]
        };
        let thumb_w = to_device_size(thumb_px, chrome_scale) as i32;
        let edge_px = to_device_size(THUMB_EDGE_PX.into(), chrome_scale).min(u8::MAX.into()) as u8;
        let thumb_x = band.min_x + (band.max_x - band.min_x - thumb_w) / 2;
        let primitive = UiElement {
            bg_color: fill,
            border_color: edge,
            border_width: edge_px,
            corner_radius: (thumb_w / 2) as u16,
            ..UiElement::default()
        };
        let thumb_y = band.min_y + thumb.offset;
        write(build_box_primitive(
            primitive,
            0,
            thumb_x,
            thumb_y,
            thumb_w,
            thumb.length,
            node.clip_rect,
            PRIM_KIND_BOX,
        ));
    }

    // Whether the height of the element `index` comes from above its children, as the height of the root and a height of
    // the element do, and the height an overlay with `expand_h` takes from its parent or an `expand_h` child takes from such
    // a parent
    fn has_given_height(&self, index: usize) -> bool {
        let elements = self.frame.elements();
        let mut at = index;
        loop {
            let elem = &elements[at];
            if at == 0 || elem.height > 0 {
                return true;
            }
            let flags = elem.layout_flags;
            if (flags & LAYOUT_EXPAND_H) == 0 {
                return false;
            }
            if is_overlay(flags) {
                return true;
            }
            let parent = elem.parent_idx as usize;
            if !hands_height_left(elements[parent].layout_flags) {
                return false;
            }
            at = parent;
        }
    }
}

// A scroll container whose subtree the emit loop is inside, with its border as the paint of its element gave it
#[rustfmt::skip]
#[derive(Copy, Clone)]
pub(super) struct OpenScroll {
    index         : u32,
    record        : usize,
    border_color  : u32,
    border_width  : u8,
    border_sides  : u8,
    corner_radius : u16,
}

// A column and a row with no baseline give an `expand_h` child the height they have left
#[inline(always)]
const fn hands_height_left(flags: u32) -> bool {
    container_mode(flags) == CONTAINER_COL
        || (container_mode(flags) == CONTAINER_ROW && !is_baseline_row(flags))
}
