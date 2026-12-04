//! The top layer of the solver. It holds the records Pass 0 keeps of the top layers, their widths in Pass 2 and their
//! place outside their anchor, and answers the shell with the layers a press closes, the moves of the keys in a menu and
//! the trigger of a tooltip.

use super::{
    CapturedFrame, ClipRect, FontMetrics, HOST_HIDDEN, LayoutSolver, MAX_PX,
    calculate_permille_width, find_nearest_ancestor_role, is_focusable, is_hover_layer,
    is_top_layer, read_size_bounds, resolve_font_size, takes_pointer,
};
use std::collections::HashSet;
use std::ops::Range;

use crate::layout::anchor::find_subtree_end;
use crate::scale::to_device_size;
use crate::scroll::{HORIZONTAL, VERTICAL};
use nak_abi::element::{
    A11Y_MODAL, A11Y_TIP_WHEN_CUT, DISABLED_ID, FONT_ELLIPSIS, LAYER_ALIGN_CENTER, LAYER_ALIGN_END,
    LAYER_ALIGN_INSIDE, LAYER_ALIGN_MASK, LAYER_SIDE_BLOCK_END, LAYER_SIDE_INLINE_END,
    LAYER_SIDE_INLINE_START, LAYER_SIDE_MASK, LAYOUT_EXPAND_W, LAYOUT_TEXT_WRAP,
    LAYOUT_WIDTH_PERMILLE, ROLE_LISTBOX, ROLE_MENU, ROLE_MENU_ITEM, ROLE_OPTION, UiElement,
};

/// The room a top layer keeps from the edges of the View on a side of its anchor, in logical pixels.
const LAYER_MARGIN_PX: u32 = 4;
/// The room between a tooltip and its anchor, in logical pixels.
const TOOLTIP_GAP_PX: u32 = 4;

/// The trigger of a tooltip, the anchor of a hover layer or a text cut by `FONT_ELLIPSIS` with `A11Y_TIP_WHEN_CUT`, by its
/// index in the frame of the last solve and its id.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct TipTrigger {
    pub index: u32,
    pub id: u64,
    pub is_cut_text: bool,
}

impl TipTrigger {
    /// The trigger of the anchor `index` with the id `id`, which names it by its index when the id is `DISABLED_ID`.
    pub fn of_anchor(index: usize, id: u64) -> Self {
        Self {
            index: index as u32,
            id: to_tip_id(id),
            is_cut_text: false,
        }
    }

    /// Whether `other` names the same trigger, by the id when either has one and by the index otherwise, so a trigger with
    /// an id stays the same in a new frame that moves it.
    pub fn is_same(self, other: Self) -> bool {
        let is_same_element = if self.id != 0 || other.id != 0 {
            self.id == other.id
        } else {
            self.index == other.index
        };
        is_same_element && self.is_cut_text == other.is_cut_text
    }
}

/// The top layers a press closes, the innermost first, and whether the press reaches the element under it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PressDismissals {
    pub layers: Vec<OpenLayer>,
    pub delivers: bool,
}

/// A top layer of the last solve, its index, its id and the id of its anchor.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct OpenLayer {
    pub index: usize,
    pub id: u64,
    pub anchor_id: u64,
}

/// A move of the keyboard focus over the items of a menu or a list of choices.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum GroupStep {
    Previous,
    Next,
    First,
    Last,
}

/// A text cut by `FONT_ELLIPSIS` with `A11Y_TIP_WHEN_CUT` in the last solve, its box inside the padding from the start of its
/// first drawn line in device pixels, its font in device pixels without `FONT_ELLIPSIS`, whether it wraps and its whole
/// frame text.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct CutText<'a> {
    pub inner: ClipRect,
    pub font_size: u16,
    pub wraps: bool,
    pub text: &'a str,
}

/// A top layer of a frame, its index and the index of its anchor, whether it shows on hover, and the width and the height
/// Passes 2 and 3 gave it, which every place starts from.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct TopLayer {
    pub(super) index: u32,
    pub(super) anchor: u32,
    pub(super) is_hover: bool,
    pub(super) measured: [i32; 2],
}

impl TopLayer {
    pub(super) fn new(index: usize, anchor: u32, is_hover: bool) -> Self {
        Self {
            index: index as u32,
            anchor,
            is_hover,
            measured: [0; 2],
        }
    }
}

impl LayoutSolver {
    /// Shows the tooltip of `trigger` in the next solves, the hover layers of that anchor, or none.
    pub fn set_shown_tip(&mut self, trigger: Option<TipTrigger>) {
        self.shown_tip = trigger;
    }

    /// Names the elements `anchors` of a host frame as anchors of tooltips, so `find_tip_trigger` finds them while the frame
    /// writes the tooltip it shows alone.
    pub fn add_tip_anchors(&mut self, anchors: impl Iterator<Item = u32>) {
        for anchor in anchors {
            self.frame.insert_hover_anchor(anchor);
        }
    }

    /// Whether the frame holds a hover layer or a text that shows a tooltip while it is cut.
    pub fn has_tooltips(&self) -> bool {
        !self.frame.hover_anchors.is_empty() || self.frame.has_cut_tips
    }

    /// The top layers a press closes in the last solve, with `hot_index` the element the press hits. A layer that does not
    /// hold that element closes, a hidden one too since it stays open. A shown modal layer stays, and takes a press on an
    /// element painted under it. A press on the anchor of a closed layer, an anchor other than the root, only closes it.
    pub fn find_press_dismissals(&self, hot_index: Option<usize>) -> PressDismissals {
        let top_layers = &self.frame.top_layers;
        if top_layers.iter().all(|layer| layer.is_hover) {
            return PressDismissals {
                layers: Vec::new(),
                delivers: true,
            };
        }
        let elements = self.frame.elements();
        let ends = self.collect_layer_ends();
        let modals: Vec<usize> = (elements.iter().enumerate())
            .filter(|(_, elem)| {
                (elem.a11y_flags & A11Y_MODAL) != 0 && (elem.layout_flags & HOST_HIDDEN) == 0
            })
            .map(|(index, _)| index)
            .collect();
        // The element under the press and its ancestors from the root on, so an element holds the press when it is in it
        let mut hot_chain = Vec::new();
        let mut at = hot_index;
        while let Some(index) = at {
            hot_chain.push(index);
            at = (index != 0).then(|| elements[index].parent_idx as usize);
        }
        hot_chain.reverse();
        let holds = |index: usize| hot_chain.binary_search(&index).is_ok();
        let non_hover = || (top_layers.iter().zip(&ends)).filter(|(layer, _)| !layer.is_hover);
        // The layer painted last that holds the element, the press reaching every layer painted after none of it
        let hot_layer = (non_hover().rev())
            .map(|(layer, _)| layer.index as usize)
            .find(|&index| holds(index));
        let mut layers = Vec::new();
        let mut absorbs = false;
        for (layer, &end) in non_hover() {
            let index = layer.index as usize;
            if holds(index) {
                continue;
            }
            let first_modal = modals.partition_point(|&modal| modal < index);
            let is_modal = modals.get(first_modal).is_some_and(|&modal| modal < end);
            if is_modal && !self.is_layer_hidden(index) {
                absorbs |= hot_layer.is_none_or(|hot_layer| hot_layer < index);
                continue;
            }
            let anchor = layer.anchor as usize;
            layers.push(OpenLayer {
                index,
                id: elements[index].id,
                anchor_id: elements[anchor].id,
            });
            // A press inside a layer of the anchor painted after the anchor reaches that layer
            let is_behind = hot_layer.is_none_or(|hot_layer| hot_layer <= anchor);
            absorbs |= anchor != 0 && is_behind && holds(anchor);
        }
        layers.reverse();
        PressDismissals {
            layers,
            delivers: !absorbs,
        }
    }

    /// Whether the subtree of one of the top layers `layers` holds an element with the id `id`.
    pub fn layers_hold(&self, layers: &[OpenLayer], id: u64) -> bool {
        let mut indices: Vec<usize> = layers.iter().map(|layer| layer.index).collect();
        indices.sort_unstable();
        let elements = self.frame.elements();
        let spans = self.collect_layer_spans(indices.into_iter());
        (spans.into_iter()).any(|span| elements[span].iter().any(|elem| elem.id == id))
    }

    /// The top layer that Esc closes, the shown one of the placement 5 with the highest index.
    pub fn find_innermost_layer(&self) -> Option<OpenLayer> {
        let elements = self.frame.elements();
        let layer = (self.frame.top_layers.iter().rev())
            .find(|layer| !layer.is_hover && !self.is_layer_hidden(layer.index as usize))?;
        Some(OpenLayer {
            index: layer.index as usize,
            id: elements[layer.index as usize].id,
            anchor_id: elements[layer.anchor as usize].id,
        })
    }

    /// The item of the menu or the list of choices around `focused_id` that `step` moves the focus to, wrapping at both
    /// ends, inside the focus scope and outside the layers the last solve hid, or `None` when `focused_id` is no item of
    /// such a group. A group of one item gives `focused_id` back.
    pub fn find_group_step(&self, focused_id: u64, step: GroupStep) -> Option<u64> {
        let elements = self.frame.elements();
        let hidden = self.collect_hidden_spans();
        let scope = self.find_focus_scope_outside(&hidden);
        let index = self.find_focusable_index_in(scope.clone(), &hidden, focused_id)?;
        let item_role = elements[index].role;
        let group_role = match item_role {
            ROLE_MENU_ITEM => ROLE_MENU,
            ROLE_OPTION => ROLE_LISTBOX,
            _ => return None,
        };
        let group = find_nearest_ancestor_role(elements, scope.start, index, group_role)?;
        let end = find_subtree_end(elements, group);
        let mut items = Vec::new();
        let mut seen = HashSet::new();
        let mut at = group + 1;
        while at < end {
            let elem = &elements[at];
            // A nested group and a hidden layer keep their items to themselves
            if elem.role == group_role
                || (is_top_layer(elem.layout_flags) && self.is_layer_hidden(at))
            {
                at = find_subtree_end(elements, at);
                continue;
            }
            if elem.role == item_role && is_focusable(elem) && seen.insert(elem.id) {
                items.push(elem.id);
            }
            at += 1;
        }
        let position = items.iter().position(|&id| id == focused_id)?;
        let count = items.len();
        let next = match step {
            GroupStep::Previous => (position + count - 1) % count,
            GroupStep::Next => (position + 1) % count,
            GroupStep::First => 0,
            GroupStep::Last => count - 1,
        };
        items.get(next).copied()
    }

    /// The trigger of the tooltip under the pointer in the last solve. From the topmost visible element under it up
    /// through its ancestors, it is the first that is the anchor of a hover layer or a text with `A11Y_TIP_WHEN_CUT` that
    /// a line cuts with `…`. A trigger in a control whose layer of the placement 5 shows gives none, so a tooltip never
    /// covers its menu.
    pub fn find_tip_trigger(
        &self,
        mouse_x: i32,
        mouse_y: i32,
        metrics: &mut impl FontMetrics,
    ) -> Option<TipTrigger> {
        if !self.has_tooltips() {
            return None;
        }
        let elements = self.frame.elements();
        let mut index = self.hit_test_index(mouse_x, mouse_y)?;
        loop {
            let elem = &elements[index];
            let is_anchor = (self.frame.hover_anchors)
                .binary_search(&(index as u32))
                .is_ok();
            let is_cut_text = !is_anchor
                && (elem.a11y_flags & A11Y_TIP_WHEN_CUT) != 0
                && (elem.font_size & FONT_ELLIPSIS) != 0
                && self.is_text_cut(index, metrics);
            if is_anchor || is_cut_text {
                if self.has_shown_layer(self.find_control(index)) {
                    return None;
                }
                return Some(TipTrigger {
                    index: index as u32,
                    id: to_tip_id(elem.id),
                    is_cut_text,
                });
            }
            // A menu or a popover ends the walk, so its items take no tooltip of the element it opened from, and a tooltip
            // keeps the walk to its anchor
            let flags = elem.layout_flags;
            if index == 0 || (is_top_layer(flags) && !is_hover_layer(flags)) {
                return None;
            }
            index = elem.parent_idx as usize;
        }
    }

    /// Whether the last solve showed the tooltip of a hover layer.
    pub fn has_shown_tip(&self) -> bool {
        self.shown_anchor.is_some_and(|anchor| {
            (self.frame.top_layers.iter()).any(|layer| {
                layer.is_hover
                    && layer.anchor == anchor
                    && !self.is_layer_hidden(layer.index as usize)
            })
        })
    }

    /// The id of the anchor of the innermost top layer of the placement 5 that holds the element `index`, or 0 when no such
    /// layer holds it.
    pub fn find_layer_anchor_id(&self, index: usize) -> u64 {
        if self.frame.top_layers.is_empty() {
            return 0;
        }
        let elements = self.frame.elements();
        let mut at = index;
        while at != 0 {
            let elem = &elements[at];
            let parent = elem.parent_idx as usize;
            if is_top_layer(elem.layout_flags) && !is_hover_layer(elem.layout_flags) {
                return elements[parent].id;
            }
            at = parent;
        }
        0
    }

    /// The trigger of the tooltip of the focusable element `id`, when it is the anchor of a hover layer.
    pub fn find_focus_tip_trigger(&self, id: u64) -> Option<TipTrigger> {
        let index = self.find_focusable_index(id)?;
        (self.frame.hover_anchors)
            .binary_search(&(index as u32))
            .ok()?;
        if self.has_shown_layer(index) {
            return None;
        }
        Some(TipTrigger::of_anchor(index, id))
    }

    /// The text of the cut text of `trigger` while a line of the last solve cuts it with `…`, at the index of `trigger` or,
    /// for a trigger with an id that a new frame moved, at the element of that id.
    pub fn find_cut_text(
        &self,
        trigger: TipTrigger,
        metrics: &mut impl FontMetrics,
    ) -> Option<CutText<'_>> {
        let elements = self.frame.elements();
        let is_trigger = |elem: &UiElement| {
            to_tip_id(elem.id) == trigger.id && (elem.a11y_flags & A11Y_TIP_WHEN_CUT) != 0
        };
        let at = trigger.index as usize;
        let index = if elements.get(at).is_some_and(is_trigger) {
            at
        } else if trigger.id != 0 {
            elements.iter().position(is_trigger)?
        } else {
            return None;
        };
        let elem = &elements[index];
        if index >= self.solved_node_count {
            return None;
        }
        let mut is_cut = false;
        let mut first_line = None;
        self.for_each_visible_element_line(index, metrics, |_, line| {
            is_cut |= line.ellipsis.is_some();
            first_line.get_or_insert([line.start_x, line.top_y]);
        });
        let [start_x, top_y] = first_line.filter(|_| is_cut)?.map(|at| at as i32);
        let node = &self.scratch[index];
        let [top, _, _, left] = elem.padding.map(i32::from);
        let [inner_end_x, inner_end_y] =
            [node.x + left + node.inner_w, node.y + top + node.inner_h];
        Some(CutText {
            inner: ClipRect::from_rect(start_x, top_y, inner_end_x - start_x, inner_end_y - top_y),
            font_size: resolve_font_size(elem.font_size) & !FONT_ELLIPSIS,
            wraps: (elem.layout_flags & LAYOUT_TEXT_WRAP) != 0,
            text: self.get_element_text(index),
        })
    }

    // @PERF Stays cold and out of line, so a frame with no top layer pays one test of the length of a list per solve
    #[cold]
    #[inline(never)]
    pub(super) fn prepare_top_layers(&mut self, viewport: [i64; 2]) {
        self.layer_view = viewport.map(|length| length as i32);
        self.shown_anchor = self.find_shown_anchor();
    }

    // @INVARIANT A top layer carries `LAYOUT_HOST_SIZED`, so Pass 2 sends it here. Its width follows its own lengths and the
    // border box of its anchor, and stops at the View minus the margins of a side
    #[cold]
    #[inline(never)]
    pub(super) fn calculate_layer_width(&self, index: usize, p_inner_w: i64) -> i64 {
        let elem = self.frame.elements()[index];
        let flags = elem.layout_flags;
        let bounds = read_size_bounds(&self.frame.ext_words, &elem);
        let anchor_w = i64::from(self.scratch[elem.parent_idx as usize].w);
        let w = if (flags & LAYOUT_WIDTH_PERMILLE) != 0 {
            calculate_permille_width(p_inner_w, elem.width)
        } else if (flags & LAYOUT_EXPAND_W) != 0 {
            bounds.calculate_basis(&elem).max(anchor_w)
        } else {
            i64::from(self.intrinsic[index].pref_w)
        };
        let view_w = i64::from(self.layer_view[HORIZONTAL]);
        let margins = 2 * self.calculate_layer_margin();
        let cap = if (flags & LAYER_ALIGN_MASK) == LAYER_ALIGN_INSIDE || view_w <= margins {
            view_w
        } else {
            view_w - margins
        };
        bounds.cut_width(w).min(cap).max(0)
    }

    #[cold]
    #[inline(never)]
    pub(super) fn keep_layer_sizes(&mut self) {
        for at in 0..self.frame.top_layers.len() {
            let index = self.frame.top_layers[at].index as usize;
            let node = &self.scratch[index];
            self.frame.top_layers[at].measured = [node.w, node.h];
        }
    }

    // Places the top layer `index` against its anchor `parent` and returns the clip of its box, the View while it shows
    // and an empty clip while it hides. A hidden layer sits on its anchor with its measured size
    // @INVARIANT Every place starts from the size Passes 2 and 3 gave the layer, so a cut lasts while the anchor stays where
    // it was, and the scroll of the layer is clamped to the box this place leaves
    #[cold]
    #[inline(never)]
    pub(super) fn place_top_layer(
        &mut self,
        index: usize,
        parent: usize,
        view_rect: ClipRect,
    ) -> ClipRect {
        let Some(layer) = self.frame.find_top_layer(index) else {
            return ClipRect::default();
        };
        let elem = self.frame.elements()[index];
        let flags = elem.layout_flags;
        if (flags & HOST_HIDDEN) != 0 {
            self.place_hidden_node(index, parent);
            return ClipRect::default();
        }
        let anchor = self.scratch[parent];
        let is_shown = self.is_layer_shown(index, view_rect);
        let size = layer.measured.map(i64::from);
        let mut position = [anchor.x, anchor.y].map(i64::from);
        let mut cut = size;
        if is_shown {
            let offset = self.read_offset_block(index, [anchor.inner_w, anchor.inner_h]);
            let spans =
                [[anchor.x, anchor.w], [anchor.y, anchor.h]].map(|span| span.map(i64::from));
            let view = [
                [view_rect.min_x, view_rect.max_x],
                [view_rect.min_y, view_rect.max_y],
            ]
            .map(|span| span.map(i64::from));
            if (flags & LAYER_ALIGN_MASK) == LAYER_ALIGN_INSIDE {
                for axis in [HORIZONTAL, VERTICAL] {
                    let [start, end] = view[axis];
                    let at = (spans[axis][0] + offset[axis])
                        .min(end - size[axis])
                        .max(start);
                    position[axis] = at;
                    cut[axis] = size[axis].min(end - at).max(0);
                }
            } else {
                let side = flags & LAYER_SIDE_MASK;
                let main = if matches!(side, LAYER_SIDE_INLINE_END | LAYER_SIDE_INLINE_START) {
                    HORIZONTAL
                } else {
                    VERTICAL
                };
                let cross = 1 - main;
                let margin = self.calculate_layer_margin();
                let inset = |[start, end]: [i64; 2]| {
                    if end - start > 2 * margin {
                        [start + margin, end - margin]
                    } else {
                        [start, end]
                    }
                };
                let [start, end] = inset(view[main]);
                let gap = if layer.is_hover {
                    to_device_size(TOOLTIP_GAP_PX, self.scale_permille()).into()
                } else {
                    0
                };
                let prefers_after = matches!(side, LAYER_SIDE_BLOCK_END | LAYER_SIDE_INLINE_END);
                // The offset on the main axis moves the layer away from its anchor on its side, so a flip negates it. An
                // anchor that passes an edge leaves its layer at the edge
                let away = if prefers_after {
                    offset[main]
                } else {
                    -offset[main]
                };
                let [anchor_start, anchor_len] = spans[main];
                let after_at = (anchor_start + anchor_len + gap + away).max(start);
                let before_end = (anchor_start - gap - away).min(end);
                let fits_after = after_at + size[main] <= end;
                let fits_before = before_end - size[main] >= start;
                let room_after = end - after_at;
                let room_before = before_end - start;
                let goes_after = match (prefers_after, fits_after, fits_before) {
                    (true, true, _) | (false, true, false) => true,
                    (false, _, true) | (true, false, true) => false,
                    (true, false, false) => room_after >= room_before,
                    (false, false, false) => room_after > room_before,
                };
                if goes_after {
                    position[main] = after_at;
                    cut[main] = size[main].min(end - after_at).max(0);
                } else {
                    let at = (before_end - size[main]).max(start);
                    position[main] = at;
                    cut[main] = size[main].min(before_end - at).max(0);
                }
                let [cross_start, cross_len] = spans[cross];
                let aligned = match flags & LAYER_ALIGN_MASK {
                    LAYER_ALIGN_CENTER => cross_start + (cross_len - size[cross]) / 2,
                    LAYER_ALIGN_END => cross_start + cross_len - size[cross],
                    _ => cross_start,
                } + offset[cross];
                let [start, end] = inset(view[cross]);
                let at = aligned.min(end - size[cross]).max(start);
                position[cross] = at;
                cut[cross] = size[cross].min(end - at).max(0);
            }
        }
        let [pad_top, pad_right, pad_bottom, pad_left] = elem.padding.map(i32::from);
        let node = &mut self.scratch[index];
        node.x = position[HORIZONTAL].clamp(-2 * i64::from(MAX_PX), MAX_PX.into()) as i32;
        node.y = position[VERTICAL].clamp(-2 * i64::from(MAX_PX), MAX_PX.into()) as i32;
        node.w = cut[HORIZONTAL].clamp(0, MAX_PX.into()) as i32;
        node.h = cut[VERTICAL].clamp(0, MAX_PX.into()) as i32;
        node.inner_w = (node.w - pad_left - pad_right).max(0);
        node.inner_h = (node.h - pad_top - pad_bottom).max(0);
        if let Some(at) = self.frame.find_scroll_record(index) {
            let record = self.frame.scroll_containers[at];
            let max = self.calculate_max_scroll(&record);
            self.frame.scroll_containers[at].offset =
                [HORIZONTAL, VERTICAL].map(|axis| record.offset[axis].clamp(0, max[axis]));
        }
        if !is_shown {
            return ClipRect::default();
        }
        self.shown_layer_count += 1;
        view_rect
    }

    /// Whether the top layer `index` stays out of the paint, the hit tests and the focus, a hover layer whose anchor shows
    /// no tooltip and a layer the last solve hid.
    pub(super) fn is_layer_hidden(&self, index: usize) -> bool {
        let elem = &self.frame.elements()[index];
        if is_hover_layer(elem.layout_flags) && self.shown_anchor != Some(elem.parent_idx) {
            return true;
        }
        index < self.solved_node_count && self.scratch[index].clip_rect.is_empty()
    }

    /// Whether the top layer `index` takes its place outside its anchor, a hover layer while its anchor shows its tooltip
    /// and any layer while its anchor is in sight.
    pub(super) fn is_layer_shown(&self, index: usize, view_rect: ClipRect) -> bool {
        let elem = &self.frame.elements()[index];
        (!is_hover_layer(elem.layout_flags) || self.shown_anchor == Some(elem.parent_idx))
            && self.is_anchor_in_sight(elem.parent_idx as usize, view_rect)
    }

    /// The subtrees of the top layers the last solve hid, in the order of the frame and apart from each other.
    pub(super) fn collect_hidden_spans(&self) -> Vec<Range<usize>> {
        let hidden = (self.frame.top_layers.iter())
            .map(|layer| layer.index as usize)
            .filter(|&index| self.is_layer_hidden(index));
        self.collect_layer_spans(hidden)
    }

    // An anchor with a box shows while its clip holds a part of it, and an anchor of no width or no height while its point
    // lies inside the clip of its parent, edges included, so a context menu on a point inside the View shows
    fn is_anchor_in_sight(&self, anchor: usize, view_rect: ClipRect) -> bool {
        if (self.frame.elements()[anchor].layout_flags & HOST_HIDDEN) != 0 {
            return false;
        }
        let node = &self.scratch[anchor];
        if node.w > 0 && node.h > 0 {
            return !node.clip_rect.is_empty();
        }
        let clip = if anchor == 0 {
            view_rect
        } else {
            self.calculate_content_clip(self.frame.elements()[anchor].parent_idx as usize)
        };
        !clip.is_empty()
            && (clip.min_x..=clip.max_x).contains(&node.x)
            && (clip.min_y..=clip.max_y).contains(&node.y)
    }

    // The subtrees of the top layers `indices`, which come in the order of the frame, each apart from the ones before it, so
    // a layer inside an earlier one adds none and the spans cover each element once at most
    fn collect_layer_spans(&self, indices: impl Iterator<Item = usize>) -> Vec<Range<usize>> {
        let elements = self.frame.elements();
        let mut spans: Vec<Range<usize>> = Vec::new();
        for index in indices {
            if spans.last().is_none_or(|span| index >= span.end) {
                spans.push(index..find_subtree_end(elements, index));
            }
        }
        spans
    }

    // The end of the subtree of every top layer, in the order of `top_layers`, from one walk over the frame from the first of
    // them. An element ends every open layer that comes after its parent
    fn collect_layer_ends(&self) -> Vec<usize> {
        let elements = self.frame.elements();
        let layers = &self.frame.top_layers;
        let mut ends = vec![elements.len(); layers.len()];
        let mut open: Vec<usize> = Vec::new();
        let mut next = 0;
        let first = layers
            .first()
            .map_or(elements.len(), |layer| layer.index as usize);
        for (at, elem) in elements.iter().enumerate().skip(first) {
            let parent = elem.parent_idx as usize;
            while let Some(&last) = open.last()
                && parent < layers[last].index as usize
            {
                ends[last] = at;
                open.pop();
            }
            if layers
                .get(next)
                .is_some_and(|layer| layer.index as usize == at)
            {
                open.push(next);
                next += 1;
            }
        }
        ends
    }

    fn calculate_layer_margin(&self) -> i64 {
        to_device_size(LAYER_MARGIN_PX, self.scale_permille()).into()
    }

    // The element that takes the pointer and holds the element `index`, itself included, the control a pointer on it points at
    fn find_control(&self, index: usize) -> usize {
        let elements = self.frame.elements();
        let mut at = index;
        while at != 0 && !takes_pointer(&elements[at]) {
            at = elements[at].parent_idx as usize;
        }
        at
    }

    fn has_shown_layer(&self, anchor: usize) -> bool {
        (self.frame.top_layers.iter()).any(|layer| {
            !layer.is_hover
                && layer.anchor as usize == anchor
                && !self.is_layer_hidden(layer.index as usize)
        })
    }

    fn is_text_cut(&self, index: usize, metrics: &mut impl FontMetrics) -> bool {
        let mut is_cut = false;
        self.for_each_visible_element_line(index, metrics, |_, line| {
            is_cut |= line.ellipsis.is_some();
        });
        is_cut
    }

    // The anchor of the shown tooltip in this frame, by its id, or by its index for an anchor with the id 0
    fn find_shown_anchor(&self) -> Option<u32> {
        let trigger = self.shown_tip.filter(|trigger| !trigger.is_cut_text)?;
        let elements = self.frame.elements();
        let anchors = &self.frame.hover_anchors;
        if trigger.id != 0 {
            return (anchors.iter().copied())
                .find(|&anchor| elements[anchor as usize].id == trigger.id);
        }
        let is_anchor = anchors.binary_search(&trigger.index).is_ok();
        (is_anchor && to_tip_id(elements[trigger.index as usize].id) == 0).then_some(trigger.index)
    }
}

impl CapturedFrame {
    pub(super) fn collect_hover_anchors(&mut self) {
        self.hover_anchors.clear();
        let hovers = self.top_layers.iter().filter(|layer| layer.is_hover);
        self.hover_anchors.extend(hovers.map(|layer| layer.anchor));
        self.hover_anchors.sort_unstable();
        self.hover_anchors.dedup();
    }

    pub(super) fn insert_hover_anchor(&mut self, anchor: u32) {
        if let Err(at) = self.hover_anchors.binary_search(&anchor) {
            self.hover_anchors.insert(at, anchor);
        }
    }

    pub(super) fn find_top_layer(&self, index: usize) -> Option<TopLayer> {
        let at = (self.top_layers)
            .binary_search_by_key(&(index as u32), |layer| layer.index)
            .ok()?;
        Some(self.top_layers[at])
    }
}

/// Whether the element `index` lies in one of `spans`, which come in the order of the frame and apart from each other.
pub(super) fn lies_in(spans: &[Range<usize>], index: usize) -> bool {
    let at = spans.partition_point(|span| span.end <= index);
    spans.get(at).is_some_and(|span| span.start <= index)
}

// A disabled element names no trigger by its id, since many of them share `DISABLED_ID`
const fn to_tip_id(id: u64) -> u64 {
    if id == DISABLED_ID { 0 } else { id }
}

#[cfg(test)]
mod tests;
