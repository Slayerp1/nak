//! The scroll containers of the solver, the checks of their ids in Pass 0, the widths of the children of a container that
//! scrolls on x in Pass 2, the content and the heights of the panes in Pass 3, their offsets before place, and their borders
//! and thumbs in emit.

use super::{
    Anchor, CapturedFrame, ClipRect, FontMetrics, HOST_HIDDEN, IdRefusal, LAYOUT_OPTIONAL,
    LayoutError, LayoutSolver, MAX_PX, PointerTarget, ScrollContainer, StickyNode, TopLayer,
    VirtualList, WrapLine, align_wrap_line, build_box_primitive, clamp_to_px, container_mode,
    is_baseline_row, is_fit_content_box, is_hover_layer, is_overlay, is_pixels, is_sticky,
    is_top_layer, measure_unwrapped_text, read_border_sides, read_size_bounds, takes_pointer,
};
use crate::gpu_primitive::{GpuPrimitive, PRIM_KIND_BOX};
use crate::scale::{to_device_px, to_device_size};

use crate::scroll::{
    HORIZONTAL, SCROLL_AXIS_BITS, SCROLL_BITS, SCROLLBAR_BAND_PX, SCROLLBAR_HOT_THUMB_PX,
    SCROLLBAR_THUMB_PX, ScrollStates, ScrollThumb, Scrollbar, THUMB_HOT_FILL, THUMB_REST_FILL,
    VERTICAL, calculate_scroll_thumb,
};
use nak_abi::element::{
    BORDER_BOTTOM, BORDER_LEFT, BORDER_RIGHT, BORDER_TOP, CONTAINER_COL, CONTAINER_ROW,
    DISABLED_ID, EXT_VIRTUAL_LIST, LAYOUT_EXPAND_H, LAYOUT_HIDE_SCROLLBAR, LAYOUT_HOST_VIRTUAL,
    LAYOUT_SCROLL_X, LAYOUT_SCROLL_Y, LAYOUT_STICK_TO_BOTTOM, LAYOUT_TEXT_WRAP,
    LAYOUT_WIDTH_PERMILLE, MAIN_ALIGN_MASK, UiElement, count_ext_words_before,
};

/// The `parent` that makes `close_scroll_containers` close every open container, the root included.
pub(super) const CLOSES_ALL: u32 = u32::MAX;

impl LayoutSolver {
    /// The scroll containers of the frame, with the content and the offsets of the last solve.
    pub fn scroll_containers(&self) -> &[ScrollContainer] {
        &self.frame.scroll_containers
    }

    /// The anchor the last place chose for each scroll container, by the position of its record.
    pub fn scroll_anchors(&self) -> &[Anchor] {
        &self.frame.scroll_anchors
    }

    pub fn virtual_lists(&self) -> &[VirtualList] {
        &self.frame.virtual_lists
    }

    /// The record of the root when the root scrolls.
    pub fn find_root_scroll(&self) -> Option<ScrollContainer> {
        (self.frame.scroll_containers.first())
            .filter(|record| record.index == 0)
            .copied()
    }

    pub fn find_scroll_record_by_id(&self, id: u64) -> Option<usize> {
        (self.frame.scroll_containers.iter()).position(|record| record.id == id)
    }

    /// The content height of the root in the last solve, as tall as its box when the root does not scroll vertically.
    pub fn calculate_root_content_h(&self) -> i32 {
        match self.find_root_scroll() {
            Some(record) => self.calculate_scroll_content(&record)[VERTICAL],
            None => self.scratch.first().map_or(0, |root| root.h),
        }
    }

    /// The content of the container of `record` on each axis in the last solve, as long as its box on an axis it does not
    /// scroll, and 0 before its first solve.
    pub fn calculate_scroll_content(&self, record: &ScrollContainer) -> [i32; 2] {
        let index = record.index as usize;
        if index >= self.solved_node_count {
            return [0; 2];
        }
        let node = &self.scratch[index];
        let flags = self.frame.elements()[index].layout_flags;
        // The content of a hidden scroller is empty, so its offset clamps to 0, its glide ends and the keys pass to the next
        // container
        if (flags & HOST_HIDDEN) != 0 {
            return [0; 2];
        }
        let boxes = [node.w, node.h];
        [HORIZONTAL, VERTICAL].map(|axis| {
            if (flags & SCROLL_AXIS_BITS[axis]) != 0 {
                record.content[axis]
            } else {
                boxes[axis]
            }
        })
    }

    /// How far the container of `record` scrolls on each axis in the last solve, 0 on an axis it does not scroll and before
    /// its first solve.
    pub fn calculate_max_scroll(&self, record: &ScrollContainer) -> [i32; 2] {
        let index = record.index as usize;
        if index >= self.solved_node_count {
            return [0; 2];
        }
        let node = &self.scratch[index];
        let content = self.calculate_scroll_content(record);
        [content[0] - node.w, content[1] - node.h].map(|excess| excess.max(0))
    }

    /// The band of the scrollbar on `axis` of the container `index` in the last solve, at the right edge of its box for the
    /// vertical axis and at the bottom edge for the horizontal one, inside each side its border draws at rest, where no
    /// side set draws all four, at the scale of the chrome. When the container draws both bars, each band stops one band
    /// width before the corner of the box.
    pub fn calculate_scroll_band(
        &self,
        index: usize,
        axis: usize,
        chrome_scale_permille: u16,
    ) -> ClipRect {
        let band_px = to_device_size(SCROLLBAR_BAND_PX.into(), chrome_scale_permille) as i32;
        let [left, top, right, bottom] = self.calculate_scrollport(index);
        let corner = if self.has_scroll_corner(index) {
            band_px
        } else {
            0
        };
        if axis == VERTICAL {
            ClipRect::from_rect(
                right - band_px,
                top,
                band_px,
                (bottom - corner - top).max(0),
            )
        } else {
            ClipRect::from_rect(
                left,
                bottom - band_px,
                (right - corner - left).max(0),
                band_px,
            )
        }
    }

    /// The scrollbar whose band lies under the pointer in the last placement, of a visible container with a thumb whose
    /// subtree holds the top element under the pointer, so an overlay painted later hides the band. The outermost wins, since
    /// it paints last. The square where the bands of a container with both bars meet belongs to no band.
    pub fn find_scrollbar_at(
        &self,
        mouse_x: i32,
        mouse_y: i32,
        scrolls: &ScrollStates,
    ) -> Option<Scrollbar> {
        if !scrolls.draws_scrollbars || self.frame.scroll_containers.is_empty() {
            return None;
        }
        let top = self.hit_test_index(mouse_x, mouse_y)?;
        self.find_scrollbar_around(top, mouse_x, mouse_y, scrolls)
    }

    /// What the pointer takes in the next solve on the boxes of the last placement, the bar under it when `scrolls` lets it
    /// take one, and else the top element under it that takes the pointer.
    pub fn find_pointer_target(
        &self,
        mouse_x: i32,
        mouse_y: i32,
        scrolls: &ScrollStates,
    ) -> PointerTarget {
        let takes_bar = scrolls.hovers_bars
            && scrolls.draws_scrollbars
            && !self.frame.scroll_containers.is_empty();
        if !takes_bar {
            let hot_index = self.find_hot_index(mouse_x, mouse_y);
            return PointerTarget {
                bar: None,
                hot_index,
            };
        }
        // @PERF One walk of the visible elements from the top finds the top element and the hot element, so a solve with the
        // pointer in a View with a scroll container walks them once
        let solved_nodes = self.get_solved_nodes();
        let elements = self.frame.elements();
        let mut top = None;
        let mut hot_index = None;
        for &index in self.paint_indices().iter().rev() {
            let index = index as usize;
            if solved_nodes[index].clip_rect.contains(mouse_x, mouse_y) {
                top = top.or(Some(index));
                if takes_pointer(&elements[index]) {
                    hot_index = Some(index);
                    break;
                }
            }
        }
        let bar = top.and_then(|top| self.find_scrollbar_around(top, mouse_x, mouse_y, scrolls));
        PointerTarget {
            bar,
            hot_index: hot_index.filter(|_| bar.is_none()),
        }
    }

    /// The thumb on `axis` of the container of `record` scrolled to `offset`, in its band of the last solve at the scale of
    /// the chrome, and none for a container with no room on that axis or one that hides its bars.
    pub fn calculate_record_thumb(
        &self,
        record: &ScrollContainer,
        axis: usize,
        offset: i32,
        chrome_scale_permille: u16,
    ) -> Option<ScrollThumb> {
        let index = record.index as usize;
        if index >= self.solved_node_count
            || (self.frame.elements()[index].layout_flags & LAYOUT_HIDE_SCROLLBAR) != 0
        {
            return None;
        }
        let band = self.calculate_scroll_band(index, axis, chrome_scale_permille);
        let node = &self.scratch[index];
        let [start, end] = band.span(axis);
        let content = self.calculate_scroll_content(record)[axis];
        let length = [node.w, node.h][axis];
        calculate_scroll_thumb(end - start, length, content, offset, chrome_scale_permille)
    }

    /// The bar the last solve drew wide, from the mark it left on the record of the container of the bar.
    #[cold]
    #[inline(never)]
    pub fn find_marked_bar(&self) -> Option<Scrollbar> {
        (self.frame.scroll_containers.iter()).find_map(|record| {
            let axis = record.active_bars.iter().position(|&is_active| is_active)?;
            Some(Scrollbar {
                id: record.id,
                axis,
            })
        })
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
    // @INVARIANT The root is placed as the root, so its sticky bits need no record, and a top layer sets a sticky bit with
    // the bit of an overlay, so it takes the record of a top layer
    #[cold]
    #[inline(never)]
    pub(super) fn record_marked_element(&mut self, element: &mut UiElement) {
        let UiElement {
            id,
            layout_flags: flags,
            parent_idx,
            ..
        } = *element;
        let index = self.elements.len() as u32;
        if (flags & LAYOUT_OPTIONAL) != 0 {
            self.optionals.push(index);
            element.layout_flags &= !LAYOUT_OPTIONAL;
        }
        if (flags & SCROLL_BITS) != 0 {
            self.scroll_containers.push(ScrollContainer {
                index,
                id,
                sticks_to_bottom: (flags & LAYOUT_STICK_TO_BOTTOM) != 0,
                ..ScrollContainer::default()
            });
            self.scroll_anchors.push(Anchor::default());
            self.has_fit_content |= is_fit_content_box(flags);
        }
        if is_top_layer(flags) && index != 0 {
            let is_hover = is_hover_layer(flags);
            self.top_layers
                .push(TopLayer::new(index as usize, parent_idx, is_hover));
            if is_hover {
                self.insert_hover_anchor(parent_idx);
            }
        } else if is_sticky(flags) && index != 0 {
            self.stickies.push(StickyNode {
                index,
                ..StickyNode::default()
            });
        }
    }

    #[cold]
    #[inline(never)]
    pub(super) fn record_virtual_list(&mut self, parent_idx: u32, ext_idx: usize) {
        let mask = self.ext_words[ext_idx - 1];
        let block = ext_idx - 1 + count_ext_words_before(mask, EXT_VIRTUAL_LIST);
        self.virtual_lists.push(VirtualList {
            index: self.elements.len() as u32,
            scroller: find_list_scroller(self.elements(), parent_idx),
            above_h: self.ext_words[block],
            below_h: self.ext_words[block + 1],
            ..VirtualList::default()
        });
    }

    #[cold]
    #[inline(never)]
    pub(super) fn assign_list_scrollers(&mut self) {
        let elements: &[UiElement] = bytemuck::cast_slice(&self.elements);
        for list in &mut self.virtual_lists {
            let parent_idx = elements[list.index as usize].parent_idx;
            list.scroller = find_list_scroller(elements, parent_idx);
        }
    }

    pub(super) fn find_scroll_record(&self, index: usize) -> Option<usize> {
        (self.scroll_containers)
            .binary_search_by_key(&(index as u32), |record| record.index)
            .ok()
    }

    pub(super) fn find_virtual_list(&self, index: usize) -> Option<usize> {
        (self.virtual_lists)
            .binary_search_by_key(&(index as u32), |list| list.index)
            .ok()
    }

    // @PERF Stays cold and out of line, so the place loop keeps no cursor into the records in a register or on the stack.
    // A cursor that lived across the loop spilled the flags of every element, and the place and emit row of the dashboard
    // was 3.4 % slower
    #[cold]
    #[inline(never)]
    pub(super) fn find_scroll_offset(&self, index: usize) -> [i32; 2] {
        if let Some(at) = self.find_scroll_record(index) {
            return self.scroll_containers[at].offset;
        }
        self.find_virtual_list(index)
            .map_or([0; 2], |at| [0, -self.virtual_lists[at].above_px])
    }
}

impl LayoutSolver {
    // The left, top, right and bottom edges of the box of `index` in the last placement inside each side its border draws at
    // rest, where no side set draws all four, the padding box of CSS that a scroll container scrolls in
    pub(super) fn calculate_scrollport(&self, index: usize) -> [i32; 4] {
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
        [
            node.x + inset(BORDER_LEFT),
            node.y + inset(BORDER_TOP),
            node.x + node.w - inset(BORDER_RIGHT),
            node.y + node.h - inset(BORDER_BOTTOM),
        ]
    }

    // @PERF Stays cold and out of line, so the Pass 3 loop pays one test for the boxes with bounds and the scroll containers
    // @INVARIANT A scroll container measures its content at every height and keeps it in its record, on x from the final
    // widths of Pass 2. With `scroll_y` its box is its height, the least of its bounds where a parent whose height does not
    // come from its children hands out the height left to an `expand_h` child, and its content inside its bounds everywhere
    // else. The `expand_h` pass then cuts it to a column that `max_h` cuts and stretches it to a row, and a wrap, a stack, a
    // masonry and a row on the baseline stretch it only to its line
    #[cold]
    #[inline(never)]
    pub(super) fn measure_bounded_height<const ALIGNS_BASELINES: bool, const HAS_CQ: bool>(
        &mut self,
        index: usize,
        h: i64,
        metrics: &mut impl FontMetrics,
    ) -> i64 {
        let elem = self.frame.elements()[index];
        let flags = elem.layout_flags;
        let bounds = read_size_bounds(&self.frame.ext_words, &elem);
        let h = if is_pixels(flags) && elem.height == 0 {
            let inner_w = i64::from(self.scratch[index].inner_w);
            let pad_v = i64::from(elem.padding[0]) + i64::from(elem.padding[2]);
            self.frame.read_image_size(index).calculate_side(inner_w, 0) + pad_v
        } else {
            h
        };
        if (flags & SCROLL_BITS) == 0 {
            if (flags & LAYOUT_HOST_VIRTUAL) != 0 {
                return bounds.cut_height(self.measure_virtual_height(index, h));
            }
            return bounds.cut_height(h);
        }
        let scrolls_y = (flags & LAYOUT_SCROLL_Y) != 0;
        let content_h = if scrolls_y && elem.height > 0 {
            self.measure_content_height::<ALIGNS_BASELINES, HAS_CQ>(index, &elem, true, metrics)
        } else {
            h
        };
        let content_w = if (flags & LAYOUT_SCROLL_X) != 0 {
            self.measure_content_width(index, metrics)
        } else {
            i64::from(self.scratch[index].w)
        };
        if let Some(at) = self.frame.find_scroll_record(index) {
            self.frame.scroll_containers[at].content = [content_w, content_h].map(clamp_to_px);
        }
        if !scrolls_y || elem.height > 0 {
            bounds.cut_height(h)
        } else if (flags & LAYOUT_EXPAND_H) != 0 && index != 0 && self.has_given_height(index) {
            bounds.min_h
        } else {
            bounds.cut_height(content_h)
        }
    }

    // @PERF Stays cold and out of line, so the Pass 2 loop tests the width of a fit child against its parent where it cut it
    // before, and only a child wider than its parent comes here
    // @INVARIANT A fit flow child of a container that scrolls on x and is no row takes the fit-content of CSS, its preferred
    // width cut at the inner width of the parent and at least its minimum width, so a row of fixed cells keeps its width
    // and a wrapping text wraps at the inner width. Every other child is cut at the inner width of its parent
    #[cold]
    #[inline(never)]
    pub(super) fn calculate_overflowing_width(&self, index: usize, p_inner_w: i64) -> i64 {
        let elem = &self.frame.elements()[index];
        let p_flags = self.frame.elements()[elem.parent_idx as usize].layout_flags;
        if is_overlay(elem.layout_flags) || (p_flags & LAYOUT_SCROLL_X) == 0 {
            return p_inner_w;
        }
        i64::from(self.min_widths[index].min_w).max(p_inner_w)
    }

    // @PERF Stays cold and out of line, so the walk of the minimum widths tests one word for the boxes with bounds and the
    // containers that scroll on x
    // @INVARIANT A container that scrolls on x with no width shrinks to its `min_w` as a box of CSS with `min-width 0` does,
    // since what passes its box scrolls. A width in pixels stays the minimum, and a box with bounds keeps its minimum inside
    // them
    #[cold]
    #[inline(never)]
    pub(super) fn cut_min_width(&self, index: usize, min_w: i64) -> i64 {
        let elem = &self.frame.elements()[index];
        let flags = elem.layout_flags;
        if (flags & LAYOUT_WIDTH_PERMILLE) != 0 {
            return min_w;
        }
        let pref_w = i64::from(self.intrinsic[index].pref_w);
        let bounds = read_size_bounds(&self.frame.ext_words, elem);
        if (flags & LAYOUT_SCROLL_X) != 0 && elem.width == 0 {
            return bounds.min_w.min(pref_w);
        }
        bounds.cut_width(min_w).min(pref_w)
    }

    // @PERF Stays cold and out of line, so a line of a wrap that neither aligns nor scrolls on x keeps the start it had before
    // the scroll
    // @INVARIANT Every line of a wrap or a stack that scrolls on x starts at the offset of the container, as the first child
    // of a row does, with the floor that keeps deep containers of huge content inside `i32`
    #[cold]
    #[inline(never)]
    pub(super) fn calculate_wrap_line_start(
        &mut self,
        row: usize,
        line_start: u32,
        line: &WrapLine,
        free: i32,
        inner_x: i32,
    ) -> i32 {
        let flags = self.frame.elements()[row].layout_flags;
        let lead = if (flags & MAIN_ALIGN_MASK) != 0 {
            align_wrap_line(
                &mut self.scratch,
                &self.intrinsic,
                flags,
                row,
                line_start,
                line,
                free,
            )
        } else {
            0
        };
        let offset = if (flags & LAYOUT_SCROLL_X) != 0 {
            self.frame.find_scroll_offset(row)[HORIZONTAL]
        } else {
            0
        };
        (inner_x + lead - offset).max(-2 * MAX_PX)
    }

    // @PERF Stays cold and out of line, so the `expand_h` pass tests one bit for the expanding children of a column
    // @INVARIANT A pane gives a column whose height comes from its children its content, so when the `max_h` of the column
    // cuts it, the panes of `expand_h` and `scroll_y` share the overflow in proportion to their heights, as `flex-shrink`
    // does, each down to its `min_h`. A pane that its share takes below its `min_h` stops there, and the next round shares
    // the rest over the others. A column that scrolls loses from its content what its panes lost, so it scrolls no further
    // than its cut panes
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
        if shrunk > 0
            && let Some(at) = self.frame.find_scroll_record(column)
        {
            let content = &mut self.frame.scroll_containers[at].content[VERTICAL];
            *content = clamp_to_px(i64::from(*content) - shrunk);
        }
    }

    // @PERF Stays cold and out of line, so the `expand_h` pass tests one word for the children with bounds and the panes
    // @INVARIANT A row and an overlay stretch a pane of `scroll_y` to the inner height of the parent, below the content of the
    // pane too, and any other child only up from its height. Both stay inside their bounds. A row that scrolls takes its
    // tallest child with the new height of the pane as its content, so it scrolls no further than its cut pane
    #[cold]
    #[inline(never)]
    pub(super) fn calculate_stretched_height(&mut self, index: usize, h: i64) -> i64 {
        let elem = self.frame.elements()[index];
        let parent = elem.parent_idx as usize;
        let is_pane = (elem.layout_flags & LAYOUT_SCROLL_Y) != 0 && elem.height == 0;
        if is_top_layer(elem.layout_flags) {
            // A top layer that expands takes the height of the border box of its anchor
            let anchor_h = i64::from(self.scratch[parent].h);
            let h = if is_pane { anchor_h } else { h.max(anchor_h) };
            return read_size_bounds(&self.frame.ext_words, &elem).cut_height(h);
        }
        let h = if is_pane {
            i64::from(self.scratch[parent].inner_h)
        } else {
            h
        };
        let h = read_size_bounds(&self.frame.ext_words, &elem).cut_height(h);
        if is_pane && !is_overlay(elem.layout_flags) {
            self.write_row_content_height(parent, index, h);
        }
        h
    }

    // @PERF Stays cold and out of line, so the solve of a frame with no scroll container pays one test of the length of the
    // list. Every record of the frame takes the mark of this solve, so the mark of the last solve goes wherever it was
    #[cold]
    #[inline(never)]
    pub(super) fn mark_active_bar(&mut self, active_bar: Option<Scrollbar>) {
        for record in &mut self.frame.scroll_containers {
            let mut marks = [false; 2];
            if let Some(bar) = active_bar.filter(|bar| bar.id == record.id) {
                marks[bar.axis] = true;
            }
            if record.active_bars != marks {
                record.active_bars = marks;
            }
        }
    }

    // @INVARIANT Place runs at offsets inside the content, so a container whose content lost height draws its end in this
    // frame and the hit test lands on what is drawn. A container stuck to the bottom, and the scroll container of a virtual
    // list that End or the thumb sent to its end, with no glide on y takes the bottom of this solve, so the content of a new
    // frame lands in view in the frame that brings it
    #[cold]
    #[inline(never)]
    pub(super) fn take_scroll_offsets(&mut self, scrolls: &ScrollStates) {
        for at in 0..self.frame.scroll_containers.len() {
            let record = self.frame.scroll_containers[at];
            // A top layer takes the size of its box in its place, which clamps its scroll then
            let flags = self.frame.elements()[record.index as usize].layout_flags;
            let max = if is_top_layer(flags) && (flags & HOST_HIDDEN) == 0 {
                [MAX_PX; 2]
            } else {
                self.calculate_max_scroll(&record)
            };
            let mut offset = scrolls.find_offset(record.id);
            let bar = Scrollbar {
                id: record.id,
                axis: VERTICAL,
            };
            if self.keeps_end(&record, scrolls) && !scrolls.is_gliding(bar) {
                offset[VERTICAL] = max[VERTICAL];
            }
            self.frame.scroll_containers[at].offset =
                [0, 1].map(|axis| offset[axis].clamp(0, max[axis]));
        }
    }

    pub(super) fn keeps_end(&self, record: &ScrollContainer, scrolls: &ScrollStates) -> bool {
        (record.sticks_to_bottom && scrolls.is_stuck(record.id))
            || (!self.frame.virtual_lists.is_empty()
                && scrolls.seeks_end(record.id)
                && (self.frame.virtual_lists.iter()).any(|list| list.scroller == record.index))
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

    // Writes the closing primitives of every open container whose subtree ends before an element under `parent`, every open
    // container with `CLOSES_ALL`, which a top layer passes, and returns the index of the container left open, or 0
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
            && (parent == CLOSES_ALL || parent < open.index)
        {
            self.open_scrolls.pop();
            self.write_scroll_closing(open, view_rect, scrolls, out_primitives, written, dropped);
        }
        self.open_scrolls.last().map_or(0, |open| open.index)
    }

    // The border of the container as its paint draws it, and its thumbs, each centered in its band at the right or the bottom
    // edge of the box, inside the sides of the border at rest that the View hit-tests, wider and darker while the pointer is
    // on the band or drags it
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
            let parent_clip = if index == 0 || is_top_layer(elem.layout_flags) {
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
        let content = self.calculate_scroll_content(record);
        let boxes = [node.w, node.h];
        for axis in [HORIZONTAL, VERTICAL] {
            // @PERF An axis whose content fits its box has no thumb, so it skips the work of its band
            if content[axis] <= boxes[axis] {
                continue;
            }
            let band = self.calculate_scroll_band(index, axis, chrome_scale);
            let [start, end] = band.span(axis);
            let offset = record.offset[axis];
            let thumb = calculate_scroll_thumb(
                end - start,
                boxes[axis],
                content[axis],
                offset,
                chrome_scale,
            );
            let Some(thumb) = thumb else {
                continue;
            };
            let [thumb_px, fill] = if record.active_bars[axis] {
                [SCROLLBAR_HOT_THUMB_PX.into(), THUMB_HOT_FILL]
            } else {
                [SCROLLBAR_THUMB_PX.into(), THUMB_REST_FILL]
            };
            let thickness = to_device_size(thumb_px, chrome_scale) as i32;
            let [across_start, across_end] = band.span(1 - axis);
            let across = across_start + (across_end - across_start - thickness) / 2;
            let along = start + thumb.offset;
            let [x, y, w, h] = if axis == VERTICAL {
                [across, along, thickness, thumb.length]
            } else {
                [along, across, thumb.length, thickness]
            };
            let primitive = UiElement {
                bg_color: fill,
                corner_radius: (thickness / 2) as u16,
                ..UiElement::default()
            };
            let clip = node.clip_rect;
            write(build_box_primitive(
                primitive,
                0,
                x,
                y,
                w,
                h,
                clip,
                PRIM_KIND_BOX,
            ));
        }
    }

    // The content of the container `index` on x, at least its box, with its padding around the flow children of a row side by
    // side with their gaps, the widest flow child of any other mode, or its text when the text does not wrap. A line of a
    // wrap or a stack with more than one child never passes the inner width, so the widest child holds their content too
    fn measure_content_width(&self, index: usize, metrics: &mut impl FontMetrics) -> i64 {
        let elem = &self.frame.elements()[index];
        let flags = elem.layout_flags;
        let is_row = container_mode(flags) == CONTAINER_ROW;
        let node = self.intrinsic[index];
        let mut children_w = 0i64;
        let mut child = node.first_child as usize;
        while child != 0 {
            let w = i64::from(self.scratch[child].w);
            children_w = if is_row {
                children_w + w
            } else {
                children_w.max(w)
            };
            child = self.intrinsic[child].next_sibling as usize;
        }
        if is_row {
            children_w += i64::from(node.child_count.saturating_sub(1)) * i64::from(elem.gap);
        }
        let text_w = if elem.text_len > 0 && (flags & LAYOUT_TEXT_WRAP) == 0 {
            let size = self.find_text_size(index, metrics);
            i64::from(measure_unwrapped_text(size, self.get_element_text(index), true).w)
        } else {
            0
        };
        let pad_h = i64::from(elem.padding[1]) + i64::from(elem.padding[3]);
        (children_w.max(text_w) + pad_h).max(self.scratch[index].w.into())
    }

    // The outermost bar of the containers around the element `top`, itself included, whose band holds the pointer and whose
    // thumb exists. Only an element with a scroll bit has a record to look up
    fn find_scrollbar_around(
        &self,
        top: usize,
        mouse_x: i32,
        mouse_y: i32,
        scrolls: &ScrollStates,
    ) -> Option<Scrollbar> {
        let chrome_scale = scrolls.chrome_scale_permille;
        let elements = self.frame.elements();
        let mut at = top;
        let mut outermost = None;
        loop {
            let elem = &elements[at];
            if (elem.layout_flags & SCROLL_BITS) != 0
                && let Some(record) = self.frame.find_scroll_record(at)
            {
                let record = &self.frame.scroll_containers[record];
                let axis = [HORIZONTAL, VERTICAL].into_iter().find(|&axis| {
                    let band = self.calculate_scroll_band(at, axis, chrome_scale);
                    let offset = record.offset[axis];
                    band.intersect(self.get_node_clip(at))
                        .contains(mouse_x, mouse_y)
                        && (self.calculate_record_thumb(record, axis, offset, chrome_scale))
                            .is_some()
                });
                if let Some(axis) = axis {
                    outermost = Some(Scrollbar {
                        id: record.id,
                        axis,
                    });
                }
            }
            // A top layer that takes the press hides the bars of the page under it, and a tooltip lets the press through
            if at == 0 || (is_top_layer(elem.layout_flags) && !is_hover_layer(elem.layout_flags)) {
                return outermost;
            }
            at = elem.parent_idx as usize;
        }
    }

    // Whether the container `index` draws both scrollbars in the last solve, which leave the square at the bottom right
    // corner of its box to the page
    fn has_scroll_corner(&self, index: usize) -> bool {
        let flags = self.frame.elements()[index].layout_flags;
        if (flags & SCROLL_BITS) != SCROLL_BITS || (flags & LAYOUT_HIDE_SCROLLBAR) != 0 {
            return false;
        }
        let record = self.frame.find_scroll_record(index);
        record.is_some_and(|at| {
            let max = self.calculate_max_scroll(&self.frame.scroll_containers[at]);
            max.iter().all(|&max| max > 0)
        })
    }

    fn write_row_content_height(&mut self, row: usize, index: usize, h: i64) {
        let Some(at) = self.frame.find_scroll_record(row) else {
            return;
        };
        let elements = self.frame.elements();
        let mut tallest = 0;
        let mut child = self.intrinsic[row].first_child as usize;
        while child != 0 {
            if !is_overlay(elements[child].layout_flags) {
                let child_h = if child == index {
                    h
                } else {
                    i64::from(self.scratch[child].h)
                };
                tallest = tallest.max(child_h);
            }
            child = self.intrinsic[child].next_sibling as usize;
        }
        let pad_v = i64::from(elements[row].padding[0]) + i64::from(elements[row].padding[2]);
        self.frame.scroll_containers[at].content[VERTICAL] = clamp_to_px(tallest + pad_v);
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

    fn measure_virtual_height(&mut self, index: usize, h: i64) -> i64 {
        let Some(at) = self.frame.find_virtual_list(index) else {
            return h;
        };
        let scale_permille = self.frame.find_block_scale(index);
        let padding = self.frame.elements()[index].padding;
        let pads = i64::from(padding[0]) + i64::from(padding[2]);
        let list = &mut self.frame.virtual_lists[at];
        let [above_px, below_px] = [list.above_h, list.below_h]
            .map(|logical| i64::from(to_device_px(logical, scale_permille).min(MAX_PX as u32)));
        list.above_px = above_px as i32;
        list.rows_px = clamp_to_px(h - pads);
        let used_child_h = i64::from(self.scratch[index].used_child_h);
        self.scratch[index].used_child_h = clamp_to_px(used_child_h + above_px + below_px);
        h + above_px + below_px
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

fn find_list_scroller(elements: &[UiElement], parent_idx: u32) -> u32 {
    let mut at = parent_idx;
    while at != 0 && (elements[at as usize].layout_flags & LAYOUT_SCROLL_Y) == 0 {
        at = elements[at as usize].parent_idx;
    }
    at
}

// A column and a row with no baseline give an `expand_h` child the height they have left
#[inline(always)]
const fn hands_height_left(flags: u32) -> bool {
    container_mode(flags) == CONTAINER_COL
        || (container_mode(flags) == CONTAINER_ROW && !is_baseline_row(flags))
}
