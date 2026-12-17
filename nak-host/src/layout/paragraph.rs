//! Inline paragraph layout. Pass 0 classifies inline elements, Pass 1 measures unwrapped content width, Pass 3 breaks
//! lines into fragments, and placement and Pass 4 consume those fragments.

#[cfg(test)]
use std::cell::Cell;
use std::collections::HashMap;
use std::ops::{ControlFlow, Range};
use std::{fmt, iter, mem};

use super::{
    CapturedFrame, ClipRect, ElementLine, FontMetrics, IntrinsicNode, LAYOUT_HOST_VIRTUAL, LayoutError,
    LayoutNodeScratch, LayoutSolver, MAX_PX, SelectableText, SizeMetrics, TextPos, build_box_primitive,
    calculate_text_halves_hv, clamp_to_px, container_mode, find_layout_block, is_main_spread, is_overlay, is_pixels,
    is_sticky, is_top_layer, read_border_sides, read_ext_mask, read_line_gap, resolve_font_size,
};
use crate::gpu_primitive::{GpuPrimitive, PRIM_KIND_BOX};
use crate::layout::table::INSIDE_TABLE;
use crate::scroll::SCROLL_BITS;
use crate::text_edit::{TextUnit, find_next_char, find_unit_range};
use nak_abi::element::{
    CONTAINER_MODE_MASK, CONTAINER_PARAGRAPH, CQ_LERP_FLAGS_SHIFT, CQ_LERP_FONT_SIZE, EXT_CQ_LERP, EXT_OFFSET,
    EXT_SIZING, FONT_ELLIPSIS, FONT_PX_MASK, LAYOUT_EXPAND_H, LAYOUT_EXPAND_W, LAYOUT_SCROLL_X, LAYOUT_TEXT_WRAP,
    LAYOUT_WIDTH_PERMILLE, LEAF_KIND_MASK, UiElement,
};

// Per-element inline flags (0 outside paragraphs). Inline groups carry `PARAGRAPH_RUN`, and a sized nested paragraph
// carries both `PARAGRAPH_ROOT` and `PARAGRAPH_BOX`. `NAMED_FONT` records an explicit app font size before scale
// conversion or fluid tracks replace 0. `ADDED_WRAP`, `ADDED_EXPAND_W` and `ADDED_MODE` record flags injected by the Host.
pub(super) const PARAGRAPH_ROOT: u8 = 1;
pub(super) const PARAGRAPH_RUN: u8 = 1 << 1;
pub(super) const PARAGRAPH_BOX: u8 = 1 << 2;
pub(super) const PARAGRAPH_CHILD: u8 = PARAGRAPH_RUN | PARAGRAPH_BOX;
pub(super) const PARAGRAPH_FLOW: u8 = PARAGRAPH_ROOT | PARAGRAPH_RUN;
const NAMED_FONT: u8 = 1 << 3;
const ADDED_WRAP: u8 = 1 << 4;
const ADDED_EXPAND_W: u8 = 1 << 5;
const ADDED_MODE: u8 = 1 << 6;
const TEXT_BOX_BITS: u32 = CONTAINER_MODE_MASK | LEAF_KIND_MASK | SCROLL_BITS | LAYOUT_HOST_VIRTUAL;
// @SECURITY Caps ancestor walks from a fragment to its paragraph root at 16 groups plus 1 run, keeping line layout linear
// in element and text count.
const MAX_GROUP_DEPTH: usize = 16;
// @SECURITY Caps fragments per frame so 16 MiB of text at 1 px width cannot allocate a fragment per character. Text past
// the cap produces no fragments (a 1 MB page uses roughly 60,000 fragments). Longer text belongs in `ui.text` with
// `wrap()`, which keeps no fragment list.
const MAX_FRAGMENTS: usize = 1 << 20;
const UNPLACED: i32 = i32::MIN;
// @SECURITY Caps the climb of `shares_paragraph_flow` for a pair of texts. Two chains of 50,000 containers with texts that
// alternate between their ends would otherwise make a copy take billions of steps.
const MAX_FLOW_CLIMB: usize = 256;

/// Reason Pass 0 rejected a paragraph element.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ParagraphRefusal {
    Leaf,
    Scrolls,
    SpaceBetween,
    Ellipsis,
    Optional,
    Sticky,
    ExpandH,
    Offset,
    TooDeep,
}

impl ParagraphRefusal {
    #[cold]
    pub(super) fn write_text(self, f: &mut fmt::Formatter<'_>, index: usize) -> fmt::Result {
        match self {
            Self::Leaf => write!(f, "element {index} sets CONTAINER_PARAGRAPH on a leaf"),
            Self::Scrolls => write!(f, "element {index} enables scrolling on a paragraph"),
            Self::SpaceBetween => write!(f, "element {index} sets ALIGN_SPACE_BETWEEN on a paragraph"),
            Self::Ellipsis => write!(f, "element {index} sets FONT_ELLIPSIS on a paragraph"),
            Self::Optional => write!(f, "element {index} sets LAYOUT_OPTIONAL inside a paragraph"),
            Self::Sticky => write!(f, "element {index} sets sticky placement inside a paragraph"),
            Self::ExpandH => write!(f, "element {index} sets LAYOUT_EXPAND_H inside a paragraph"),
            Self::Offset => write!(f, "element {index} attaches EXT_OFFSET to an inline run or group"),
            Self::TooDeep => write!(
                f,
                "element {index} exceeds {MAX_GROUP_DEPTH} levels of nested inline groups"
            ),
        }
    }
}

/// Solved line boxes and fragments for all paragraphs in the latest layout pass. `anchor_rects` keeps, for one place pass,
/// the rect that the top layers of an inline run or group attach to, by `[anchor, line]`, and `None` while it is out of sight.
#[rustfmt::skip]
#[derive(Default)]
pub(super) struct ParagraphLines {
    spans         : Vec<InlineSpan>,
    fragments     : Vec<Fragment>,
    lines         : Vec<InlineLine>,
    pieces        : Vec<Piece>,
    anchor_rects  : HashMap<[u32; 2], Option<ClipRect>>,
    #[cfg(test)]
    visited_boxes : Cell<usize>,
}

impl ParagraphLines {
    pub(super) fn clear(&mut self) {
        self.fragments.clear();
        self.lines.clear();
    }

    pub(super) fn clear_anchor_rects(&mut self) {
        self.anchor_rects.clear();
    }
}

/// Painted box of an inline run or group on a single line, before split-edge overhangs for corners, borders, or shadows.
/// `clip` is the external clip rect, `line` is the 0-based line offset from the node's first line, `fragments` is the
/// fragment range on that line, and `cuts` marks whether the left and right edges are split by a line break.
#[rustfmt::skip]
pub(super) struct FragmentBox {
    pub(super) rect      : ClipRect,
    pub(super) clip      : ClipRect,
    pub(super) line      : u32,
    pub(super) fragments : Range<usize>,
    cuts                 : [bool; 2],
}

// Byte range of a selectable run within a paragraph's concatenated text.
struct JoinedRun {
    element_index: usize,
    start: usize,
    end: usize,
}

// Fragment range of a paragraph, run, or group, plus its offset relative to the paragraph content box. `extent` caches
// the font `[ascent, descent]` stored by `add_own_text` so paint, hit tests, and top layers compute matching boxes
// without font metrics. `reach` tracks the maximum vertical padding `[above, below]` of this node and its descendants.
#[rustfmt::skip]
#[derive(Copy, Clone, Default)]
struct InlineSpan {
    first  : u32,
    end    : u32,
    x      : i32,
    y      : i32,
    extent : [u16; 2],
    reach  : [u16; 2],
}

impl InlineSpan {
    fn has_edge(self, at: usize) -> bool {
        self.first as usize == at || self.end as usize == at + 1
    }

    fn edge_padding(self, element: &UiElement, at: usize) -> [i32; 2] {
        let [_, right, _, left] = element.padding.map(i32::from);
        [
            if self.first as usize == at { left } else { 0 },
            if self.end as usize == at + 1 { right } else { 0 },
        ]
    }
}

// Slice of a text run or an inline box on one line. `x` is the integer pixel offset from the paragraph content box, and
// `phase` is the 26.6 subpixel remainder.
#[rustfmt::skip]
#[derive(Copy, Clone)]
struct Fragment {
    node  : u32,
    start : u32,
    end   : u32,
    line  : u32,
    x     : i32,
    w     : i32,
    phase : u8,
}

#[derive(Copy, Clone)]
struct InlineLine {
    top: i32,
    h: i32,
    baseline: i32,
}

impl CapturedFrame {
    // @PERF Kept cold and out of line so Pass 0 on frames without paragraphs pays only one max-mode check.
    // @INVARIANT Inline runs receive `LAYOUT_EXPAND_W` and `LAYOUT_TEXT_WRAP` so Pass 1 skips intrinsic width and Pass 2
    // assigns the parent inner width.
    #[cold]
    #[inline(never)]
    pub(super) fn mark_paragraphs(&mut self) -> Result<(), LayoutError> {
        let mut refusal = None;
        self.awaits_paragraphs = false;
        self.inline_kinds.reserve(self.elements.len());
        let mut has_paragraph = false;
        for index in 0..self.elements.len() {
            let element = self.elements[index].0;
            let flags = element.layout_flags;
            let mask = read_ext_mask(&self.ext_words, element.ext_index);
            let parent = if index == 0 || is_overlay(flags) {
                0
            } else {
                self.inline_kinds[element.parent_index as usize]
            };
            let is_in_paragraph = (parent & PARAGRAPH_FLOW) != 0;
            let has_set_size = is_in_paragraph
                && (element.width != 0
                    || element.height != 0
                    || (flags & LAYOUT_WIDTH_PERMILLE) != 0
                    || ((mask & EXT_SIZING) != 0 && self.has_bound(&element)));
            let is_plain_run = is_in_paragraph && !has_set_size && is_plain_text(&element, mask);
            let is_paragraph = is_plain_run || container_mode(flags) == CONTAINER_PARAGRAPH;
            let kind = match (is_paragraph, is_in_paragraph) {
                (false, false) => 0,
                (false, true) => PARAGRAPH_BOX,
                (true, false) => PARAGRAPH_ROOT,
                (true, true) if has_set_size => PARAGRAPH_ROOT | PARAGRAPH_BOX,
                (true, true) => PARAGRAPH_RUN,
            };
            if kind == 0 {
                self.inline_kinds.push(0);
                continue;
            }
            if refusal.is_none() {
                refusal = if (parent & PARAGRAPH_RUN) != 0 && self.is_past_group_depth(element.parent_index) {
                    Some((element.parent_index as usize, ParagraphRefusal::TooDeep))
                } else {
                    (self.find_paragraph_refusal(index, &element, mask, kind)).map(|reason| (index, reason))
                };
            }
            let has_fluid_font = find_layout_block(&self.ext_words, element.ext_index, EXT_CQ_LERP)
                .is_some_and(|block| (self.ext_words[block + 3] >> CQ_LERP_FLAGS_SHIFT) as u8 & CQ_LERP_FONT_SIZE != 0);
            has_paragraph = true;
            let mut bits = if is_plain_run { kind | ADDED_MODE } else { kind };
            if (element.font_size & FONT_PX_MASK) != 0 || has_fluid_font {
                bits |= NAMED_FONT;
            }
            if (kind & PARAGRAPH_FLOW) != 0 && (flags & LAYOUT_TEXT_WRAP) == 0 {
                bits |= ADDED_WRAP;
            }
            if (kind & PARAGRAPH_RUN) != 0 && (flags & LAYOUT_EXPAND_W) == 0 {
                bits |= ADDED_EXPAND_W;
            }
            self.inline_kinds.push(bits);
            self.elements[index].0.layout_flags |= self.added_paragraph_flags(index);
        }
        // Frames whose highest container mode is `CONTAINER_TABLE` also reach this walk, so clear `inline_kinds` when
        // no paragraph is present to keep later passes on the non-paragraph loops.
        if !has_paragraph {
            self.inline_kinds.clear();
        }
        match refusal {
            Some((index, reason)) => Err(LayoutError::InvalidParagraph { index, reason }),
            None => Ok(()),
        }
    }

    pub(super) fn has_inline_kind(&self, index: usize, kinds: u8) -> bool {
        self.inline_kinds.get(index).is_some_and(|&kind| (kind & kinds) != 0)
    }

    /// Layout flags injected by `mark_paragraphs` that were absent in the app's element.
    pub(super) fn added_paragraph_flags(&self, index: usize) -> u32 {
        let added = |kind: u8, flag: u32| if self.has_inline_kind(index, kind) { flag } else { 0 };
        added(ADDED_WRAP, LAYOUT_TEXT_WRAP)
            | added(ADDED_EXPAND_W, LAYOUT_EXPAND_W)
            | added(ADDED_MODE, CONTAINER_PARAGRAPH)
    }

    pub(super) fn find_paragraph(&self, index: usize) -> usize {
        let mut at = index;
        while !self.has_inline_kind(at, PARAGRAPH_ROOT) {
            at = self.elements()[at].parent_index as usize;
        }
        at
    }

    // Returns whether paragraph `index` keeps the width of its longest line because its direct parent has `LAYOUT_SCROLL_X`.
    // Indirect descendants (such as table cells inside a horizontally scrolling box) continue to wrap.
    pub(super) fn keeps_whole_lines(&self, index: usize) -> bool {
        index > 0 && self.has_inline_kind(index, PARAGRAPH_ROOT) && {
            let parent = self.elements()[index].parent_index as usize;
            (self.elements()[parent].layout_flags & LAYOUT_SCROLL_X) != 0
        }
    }

    // Word 2 of a sizing block holds the line gap and the weights, which leave a run in its line
    fn has_bound(&self, element: &UiElement) -> bool {
        find_layout_block(&self.ext_words, element.ext_index, EXT_SIZING)
            .is_some_and(|block| [0, 1, 3].iter().any(|word| self.ext_words[block + word] != 0))
    }

    fn find_paragraph_refusal(
        &self,
        index: usize,
        element: &UiElement,
        mask: u32,
        kind: u8,
    ) -> Option<ParagraphRefusal> {
        let flags = element.layout_flags;
        if (kind & PARAGRAPH_FLOW) != 0 {
            if (flags & LEAF_KIND_MASK) != 0 {
                return Some(ParagraphRefusal::Leaf);
            }
            if (flags & SCROLL_BITS) != 0 {
                return Some(ParagraphRefusal::Scrolls);
            }
            if is_main_spread(flags) {
                return Some(ParagraphRefusal::SpaceBetween);
            }
            if (element.font_size & FONT_ELLIPSIS) != 0 {
                return Some(ParagraphRefusal::Ellipsis);
            }
        }
        if (kind & PARAGRAPH_CHILD) != 0 {
            if self.is_optional(index) {
                return Some(ParagraphRefusal::Optional);
            }
            if is_sticky(flags) {
                return Some(ParagraphRefusal::Sticky);
            }
            if (flags & LAYOUT_EXPAND_H) != 0 {
                return Some(ParagraphRefusal::ExpandH);
            }
        }
        ((kind & PARAGRAPH_RUN) != 0 && (mask & EXT_OFFSET) != 0).then_some(ParagraphRefusal::Offset)
    }

    // Returns true when `group` and its enclosing inline groups exceed `MAX_GROUP_DEPTH`.
    fn is_past_group_depth(&self, group: u32) -> bool {
        iter::successors(Some(group), |&at| Some(self.elements()[at as usize].parent_index))
            .take_while(|&at| self.has_inline_kind(at as usize, PARAGRAPH_RUN))
            .nth(MAX_GROUP_DEPTH)
            .is_some()
    }

    // Enclosing inline runs and groups from `node` up to (excluding) `root`, skipping inline boxes.
    fn inline_ancestors(&self, root: usize, node: usize) -> impl Iterator<Item = usize> {
        iter::successors(Some(node), |&at| Some(self.elements()[at].parent_index as usize))
            .take_while(move |&at| at != root)
            .filter(|&at| self.has_inline_kind(at, PARAGRAPH_RUN))
    }

    // Left and right padding of `outermost` and the nodes inside it that start or end at fragment `at` of `node`.
    // @SECURITY A fragment at neither edge of an inline node cannot be at an edge of any outer group, so the climb stops
    // there. Walking all 16 groups per line makes hostile frames pay that walk on every repaint.
    fn sum_edge_padding(
        &self,
        spans: &[InlineSpan],
        at: usize,
        node: usize,
        root: usize,
        outermost: usize,
    ) -> [i32; 2] {
        self.inline_ancestors(root, node)
            .take_while(|&holder| holder >= outermost && spans[holder].has_edge(at))
            .fold([0; 2], |sums, holder| {
                let pads = spans[holder].edge_padding(&self.elements()[holder], at);
                [sums[0] + pads[0], sums[1] + pads[1]]
            })
    }
}

impl LayoutSolver {
    /// Returns the start and end positions of the word or line containing `pos`, spanning across runs of the same paragraph.
    /// Inline boxes and non-selectable runs break words, and a `\n` in a non-selectable run ends the line.
    pub fn find_unit_positions(&self, pos: TextPos, unit: TextUnit) -> [TextPos; 2] {
        let index = pos.element_index;
        if unit == TextUnit::Char || !self.frame.has_inline_kind(index, PARAGRAPH_FLOW) {
            let range = find_unit_range(self.element_text(index), pos.byte_offset, unit);
            return [range.start, range.end].map(|byte_offset| TextPos { byte_offset, ..pos });
        }
        let root = self.frame.find_paragraph(index);
        let mut text = String::new();
        let mut runs = Vec::new();
        let mut byte = 0;
        let mut step = InlineStep::Open(root);
        loop {
            match step {
                InlineStep::Open(run) if run == root || !self.solved_nodes()[run].no_select => {
                    if run == index {
                        byte = text.len() + pos.byte_offset;
                    }
                    runs.push(JoinedRun {
                        element_index: run,
                        start: text.len(),
                        end: text.len() + self.element_text(run).len(),
                    });
                    text.push_str(self.element_text(run));
                }
                InlineStep::Open(run) if self.element_text(run).contains('\n') => text.push('\n'),
                InlineStep::Open(_) | InlineStep::Box(_) => text.push(char::REPLACEMENT_CHARACTER),
                InlineStep::Close(run) if run == root => break,
                InlineStep::Close(_) => {}
            }
            step = next_inline_step(&self.frame, &self.intrinsic, step);
        }
        let range = find_unit_range(&text, byte, unit);
        if range.is_empty() {
            return [pos; 2];
        }
        // Both ends stay in the runs, so an inline box at the start or at the end of a line stays out of it
        let mut in_range = (runs.iter()).filter(|run| run.start < range.end && run.end > range.start);
        let Some(first) = in_range.next() else {
            return [pos; 2];
        };
        let last = in_range.next_back().unwrap_or(first);
        [(first, range.start.max(first.start)), (last, range.end.min(last.end))].map(|(run, byte)| TextPos {
            element_index: run.element_index,
            byte_offset: byte - run.start,
        })
    }

    // @INVARIANT Treat a paragraph with children like a single-child row of its longest unwrapped line so Pass 1 and fluid
    // tracks size it normally (using full unscaled sizes on a track). Expanding paragraphs report 0 content width and fill
    // their parent, matching wrapped expanding text. Inside a table, both report their content width.
    #[cold]
    #[inline(never)]
    pub(super) fn measure_paragraph_intrinsic_node(
        &mut self,
        root: usize,
        scale_permille: u16,
        metrics: &mut impl FontMetrics,
    ) {
        if self.intrinsic[root].first_child != 0 {
            let element = &self.frame.elements()[root];
            let taken_flags = if self.frame.has_table_kind(root, INSIDE_TABLE) {
                LAYOUT_WIDTH_PERMILLE
            } else {
                LAYOUT_EXPAND_W | LAYOUT_WIDTH_PERMILLE
            };
            let needs_content_w = element.width == 0 && (element.layout_flags & taken_flags) == 0;
            let content_w = if needs_content_w {
                self.measure_paragraph_content_w(root, metrics)
            } else {
                0
            };
            let node = &mut self.intrinsic[root];
            node.used_child_w = clamp_to_px(content_w);
            node.child_count = 0;
        }
        self.measure_sized_intrinsic_node(root, scale_permille, metrics);
    }

    // @INVARIANT Runs and groups receive their geometry when their enclosing paragraph breaks later in reverse order, so
    // skip them here. Inline boxes record their baseline before their parent breaks.
    #[cold]
    #[inline(never)]
    pub(super) fn measure_paragraph_heights<const ALIGNS_BASELINES: bool, const HAS_CQ: bool>(
        &mut self,
        metrics: &mut impl FontMetrics,
    ) {
        let n = self.frame.elements.len();
        self.paragraphs.clear();
        if self.baselines.len() < n {
            self.baselines.resize(n, 0);
        }
        let mut end = n;
        for i in (0..n).rev() {
            if self.frame.inline_kinds[i] == 0 {
                continue;
            }
            self.measure_height_range::<ALIGNS_BASELINES, HAS_CQ>(i + 1..end, metrics);
            end = i;
            if self.frame.has_inline_kind(i, PARAGRAPH_RUN) {
                continue;
            }
            if self.frame.has_inline_kind(i, PARAGRAPH_ROOT) {
                let lines_h = self.break_paragraph(i, metrics);
                let element = self.frame.elements()[i];
                let h = if element.height > 0 {
                    i64::from(element.height)
                } else {
                    lines_h + i64::from(element.padding[0]) + i64::from(element.padding[2])
                };
                self.finish_height::<ALIGNS_BASELINES, HAS_CQ>(i, &element, h, metrics);
            } else {
                self.measure_height_range::<ALIGNS_BASELINES, HAS_CQ>(i..i + 1, metrics);
            }
            if self.frame.has_inline_kind(i, PARAGRAPH_BOX) {
                self.write_baseline(i, metrics);
            }
        }
        self.measure_height_range::<ALIGNS_BASELINES, HAS_CQ>(0..end, metrics);
    }

    /// First line baseline offset from the top of the paragraph content box.
    #[cold]
    #[inline(never)]
    pub(super) fn find_paragraph_baseline(&self, root: usize) -> Option<i64> {
        let span = self.paragraphs.spans[root];
        let first = self.paragraphs.fragments[span.first as usize..span.end as usize].first()?;
        Some(self.paragraphs.lines[first.line as usize].baseline.into())
    }

    // Elements past `MAX_FRAGMENTS` remain `UNPLACED` and collapse to a 0x0 hidden box.
    pub(super) fn place_in_line(&mut self, index: usize, parent: usize) {
        let InlineSpan { x, y, .. } = self.paragraphs.spans[index];
        if x == UNPLACED {
            self.place_hidden_node(index, parent);
            return;
        }
        let paragraph = &self.scratch[self.frame.find_paragraph(parent)];
        let place = [paragraph.cursor_x + x, paragraph.cursor_y + y].map(|at| at.min(MAX_PX));
        let node = &mut self.scratch[index];
        [node.x, node.y] = place;
    }

    // Vertical padding and shadows can extend past an enclosing group or paragraph, so a run with an empty clip may
    // still paint visible pixels.
    #[cold]
    #[inline(never)]
    pub(super) fn list_shown_run(&mut self, index: usize, view_rect: ClipRect) {
        let LayoutNodeScratch { x, y, w, h, .. } = self.scratch[index];
        let element = &self.frame.elements()[index];
        let pad_top = i32::from(element.padding[0]);
        let painted = ClipRect::from_rect(x, y, w, h);
        let shown = view_rect.intersect(painted.grow(element.shadow_blur.into()));
        if painted.is_empty() || shown.is_empty() {
            return;
        }
        let root = self.frame.find_paragraph(index);
        let paragraph = &self.scratch[root];
        let clip = ClipRect {
            min_x: paragraph.clip_rect.min_x,
            max_x: paragraph.clip_rect.max_x,
            ..self.find_outer_clip(root, view_rect)
        };
        if y + pad_top < paragraph.y + paragraph.h && !clip.intersect(shown).is_empty() {
            self.list_with_containers(index);
        }
    }

    // Inline runs clip to their paragraph box so glyphs extending past fragment edges stay visible.
    #[cold]
    #[inline(never)]
    pub(super) fn find_text_clip(&self, index: usize) -> ClipRect {
        if self.frame.has_inline_kind(index, PARAGRAPH_RUN) {
            return self.scratch[self.frame.find_paragraph(index)].clip_rect;
        }
        self.calculate_content_clip(index)
    }

    // @INVARIANT An element's own text precedes its children, so its own text fragments sit at the start of its span. A run
    // listed only for its padding or its shadow has an empty clip and paints no text, so it shows no line.
    #[cold]
    #[inline(never)]
    pub(super) fn for_each_visible_fragment<M: FontMetrics>(
        &self,
        index: usize,
        metrics: &mut M,
        on_line: &mut dyn FnMut(&mut M::Size, ElementLine<'_>),
    ) {
        let root = self.frame.find_paragraph(index);
        let LayoutNodeScratch {
            cursor_x: origin_x,
            cursor_y: origin_y,
            clip_rect: clip,
            ..
        } = self.solved_nodes()[root];
        if clip.is_empty() || self.solved_nodes()[index].clip_rect.is_empty() {
            return;
        }
        let text = self.frame_text(index);
        let font_size = resolve_font_size(self.frame.elements()[index].font_size);
        let size = self.find_text_size(index, metrics);
        let shown = self.find_visible_fragments(index, origin_y, clip.min_y, 0);
        for fragment in &self.paragraphs.fragments[shown] {
            let line = self.paragraphs.lines[fragment.line as usize];
            let top_y = origin_y + line.top;
            if fragment.node as usize != index || top_y >= clip.max_y {
                return;
            }
            on_line(
                size,
                ElementLine {
                    text: &text[fragment.start as usize..fragment.end as usize],
                    byte_offset: fragment.start as usize,
                    start_x: (origin_x + fragment.x).into(),
                    top_y: top_y.into(),
                    line_h: line.h.into(),
                    ascent: (line.baseline - line.top).into(),
                    font_size,
                    ellipsis: None,
                    phase: fragment.phase,
                    fragment_w: Some(fragment.w.into()),
                },
            );
        }
    }

    // Paints one background box per line for a run or group. Split edges extend by the corner, border, or shadow
    // overhang and clip at the break so they render square without a border (matching CSS slice decoration breaking).
    #[cold]
    #[inline(never)]
    pub(super) fn emit_fragment_boxes(
        &self,
        index: usize,
        element: &UiElement,
        view_rect: ClipRect,
        out_primitives: &mut [GpuPrimitive],
        written: &mut usize,
        dropped: &mut usize,
        remaining_pixels: &mut u64,
    ) {
        let border_sides = read_border_sides(&self.frame.ext_words, element);
        let blur = i32::from(element.shadow_blur);
        let overhang = i32::from(element.corner_radius.max(element.border_width.into())).max(blur);
        self.for_each_fragment_box(index, view_rect, blur, &mut |shown| {
            let FragmentBox {
                mut rect,
                mut clip,
                cuts: [cuts_left, cuts_right],
                ..
            } = shown;
            if cuts_left {
                clip.min_x = clip.min_x.max(rect.min_x);
                rect.min_x -= overhang;
            }
            if cuts_right {
                clip.max_x = clip.max_x.min(rect.max_x);
                rect.max_x += overhang;
            }
            if clip.intersect(rect.grow(blur)).is_empty() {
                return ControlFlow::Continue(());
            }
            if *written == out_primitives.len() || *remaining_pixels == 0 {
                *dropped += 1;
                return ControlFlow::Continue(());
            }
            let [w, h] = [rect.max_x - rect.min_x, rect.max_y - rect.min_y];
            let primitive = build_box_primitive(
                *element,
                border_sides,
                rect.min_x,
                rect.min_y,
                w,
                h,
                clip,
                PRIM_KIND_BOX,
            );
            *remaining_pixels = remaining_pixels.saturating_sub(primitive.calculate_drawn_area());
            out_primitives[*written] = primitive;
            *written += 1;
            ControlFlow::Continue(())
        });
    }

    // Visits the painted box of a run or group on each line intersecting `area` (expanded vertically by `blur` plus
    // descendant vertical padding `reach`), top to bottom, until `on_box` breaks. Horizontal clipping uses the paragraph
    // box, and vertical clipping uses the outer clip clamped to the paragraph bottom when a fixed height cuts the line.
    // Lines starting at or below the paragraph bottom are skipped along with their padding.
    #[cold]
    #[inline(never)]
    pub(super) fn for_each_fragment_box(
        &self,
        index: usize,
        area: ClipRect,
        blur: i32,
        on_box: &mut dyn FnMut(FragmentBox) -> ControlFlow<()>,
    ) {
        let root = self.frame.find_paragraph(index);
        let outer_clip = self.find_outer_clip(root, area).intersect(area);
        let LayoutNodeScratch {
            y: root_y,
            h: root_h,
            cursor_y: origin_y,
            clip_rect: clip,
            ..
        } = self.scratch[root];
        let root_bottom = root_y + root_h;
        let ParagraphLines {
            spans,
            fragments,
            lines,
            ..
        } = &*self.paragraphs;
        let span = spans[index];
        let [above, below] = span.reach.map(|pad| i32::from(pad) + blur);
        let shown = self.find_visible_fragments(index, origin_y, outer_clip.min_y, below);
        let mut first = shown.start;
        while first < shown.end {
            let line_index = fragments[first].line;
            let line = lines[line_index as usize];
            let top = origin_y + line.top;
            if top >= root_bottom || top - above >= outer_clip.max_y {
                return;
            }
            let on_line = fragments[first..shown.end].iter();
            let next = first + on_line.take_while(|fragment| fragment.line == line_index).count();
            let rect = self.build_fragments_rect(index, root, first..next);
            let mut box_clip = ClipRect {
                min_x: clip.min_x,
                max_x: clip.max_x,
                ..outer_clip
            };
            if top + line.h > root_bottom {
                box_clip.max_y = box_clip.max_y.min(root_bottom);
            }
            if !rect.is_empty() {
                #[cfg(test)]
                self.paragraphs.visited_boxes.update(|count| count + 1);
                let visited = on_box(FragmentBox {
                    rect,
                    clip: box_clip,
                    line: line_index - fragments[span.first as usize].line,
                    fragments: first..next,
                    cuts: [first > span.first as usize, next < shown.end],
                });
                if visited.is_break() {
                    return;
                }
            }
            first = next;
        }
    }

    /// Returns the painted box `shown` of run or group `index` joined with the boxes of everything it holds on that line.
    /// The focus ring surrounds it and top layers attach to it.
    pub(super) fn measure_line_contents(&self, index: usize, shown: &FragmentBox) -> ClipRect {
        let mut rect = shown.rect;
        self.for_each_inner_box(index, shown.fragments.clone(), &mut |inner| rect = rect.union(inner));
        rect
    }

    // Visits the boxes of inline boxes, runs, and nested groups inside `index` on the line slice `on_line`.
    fn for_each_inner_box(&self, index: usize, on_line: Range<usize>, on_box: &mut dyn FnMut(ClipRect)) {
        let root = self.frame.find_paragraph(index);
        let ParagraphLines { spans, fragments, .. } = &*self.paragraphs;
        for at in on_line.clone() {
            let node = fragments[at].node as usize;
            if self.frame.has_inline_kind(node, PARAGRAPH_BOX) {
                on_box(self.build_fragments_rect(node, root, at..at + 1));
            }
            // A group containing an earlier fragment on this line was already visited there, along with its enclosing groups.
            let starts_here = |holder: usize| at == on_line.start || spans[holder].first as usize == at;
            let holders =
                (self.frame.inline_ancestors(root, node)).take_while(|&holder| holder != index && starts_here(holder));
            for holder in holders {
                let end = on_line.end.min(spans[holder].end as usize);
                on_box(self.build_fragments_rect(holder, root, at..end));
            }
        }
    }

    /// Returns the 0-based line offset of run or group `index` at `(x, y)` (hitting its painted box or any inner box on that
    /// line), or `None` for non-run elements, misses, and points outside the View, which a drag can ask for.
    #[cold]
    #[inline(never)]
    pub(super) fn find_run_line_at(&self, index: usize, x: i32, y: i32) -> Option<u32> {
        if !self.frame.has_inline_kind(index, PARAGRAPH_RUN) {
            return None;
        }
        let LayoutNodeScratch {
            y: node_y, h: node_h, ..
        } = self.scratch[index];
        let [pad_top, _, pad_bottom, _] = self.frame.elements()[index].padding.map(i32::from);
        let [above, below] = self.paragraphs.spans[index].reach.map(i32::from);
        let rows = node_y + pad_top - above..node_y + node_h - pad_bottom + below;
        if !rows.contains(&y) || !self.solved_view_rect().contains(x, y) {
            return None;
        }
        let mut found = None;
        self.for_each_fragment_box(index, ClipRect::from_rect(x, y, 1, 1), 0, &mut |shown| {
            if !shown.clip.contains(x, y) {
                return ControlFlow::Continue(());
            }
            let mut is_hit = shown.rect.contains(x, y);
            if !is_hit {
                self.for_each_inner_box(index, shown.fragments, &mut |rect| is_hit |= rect.contains(x, y));
            }
            if !is_hit {
                return ControlFlow::Continue(());
            }
            found = Some(shown.line);
            ControlFlow::Break(())
        });
        found
    }

    /// Returns the anchor rect for a top layer attached to run or group `anchor`: the contents of the last visible line at
    /// or before `line`, or otherwise of the first visible line. Returns `None` when no line is visible. Stops walking once
    /// that line is settled.
    // @SECURITY A place pass walks the lines of an anchor once for each line asked, since an app can hang 100,000 menus on
    // one link
    pub(super) fn find_anchor_line_rect(&mut self, anchor: usize, line: u32, view_rect: ClipRect) -> Option<ClipRect> {
        let key = [anchor as u32, line];
        if let Some(&rect) = self.paragraphs.anchor_rects.get(&key) {
            return rect;
        }
        let mut found = None;
        self.for_each_fragment_box(anchor, view_rect, 0, &mut |shown| {
            let rect = self.measure_line_contents(anchor, &shown);
            if !rect.intersect(shown.clip).is_empty() && (found.is_none() || shown.line <= line) {
                found = Some(rect);
            }
            if found.is_some() && shown.line >= line {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        });
        self.paragraphs.anchor_rects.insert(key, found);
        found
    }

    /// Returns the run, inline box, or root with text nearest to `(x, y)` among visible fragments of `root` accepted by
    /// `holds_text`. Ranks by vertical distance to the line first, then horizontal distance on that line. Above or below all
    /// lines, picks the first fragment below or the last fragment above, matching plain-text drag clamping. With
    /// `is_on_line`, the pointer lies on the line around `root`, so horizontal distance picks the fragment at any height.
    pub(super) fn find_nearest_text_fragment(
        &self,
        root: usize,
        x: i32,
        y: i32,
        is_on_line: bool,
        holds_text: &dyn Fn(usize) -> bool,
    ) -> Option<SelectableText> {
        let LayoutNodeScratch {
            cursor_x: origin_x,
            cursor_y: origin_y,
            clip_rect: clip,
            ..
        } = self.solved_nodes()[root];
        let ParagraphLines { fragments, lines, .. } = &*self.paragraphs;
        // The gap under the last line in sight ends at the edge that cuts the paragraph
        let find_bottom = |line: u32| {
            let InlineLine { top, h, .. } = lines[line as usize];
            (origin_y + self.find_line_hit_bottom(root, line)).min(clip.max_y.max(origin_y + top + h))
        };
        self.find_visible_fragments(root, origin_y, clip.min_y, 0)
            .take_while(|&at| origin_y + lines[fragments[at].line as usize].top < clip.max_y)
            .filter(|&at| holds_text(fragments[at].node as usize))
            .min_by_key(|&at| {
                let Fragment { line, x: left, w, .. } = fragments[at];
                let top = origin_y + lines[line as usize].top;
                let bottom = find_bottom(line);
                let left = origin_x + left;
                let distance = (top - y).max(y - bottom + 1).max(0);
                if is_on_line || distance == 0 {
                    (distance, i64::from((left - x).max(x - left - w + 1).max(0)))
                } else if y < top {
                    (distance, at as i64)
                } else {
                    (distance, -(at as i64))
                }
            })
            .map(|at| {
                let Fragment { node, line, .. } = fragments[at];
                SelectableText {
                    index: node as usize,
                    is_on_line: (origin_y + lines[line as usize].top..find_bottom(line)).contains(&y),
                }
            })
    }

    /// Returns whether `index` continues the inline flow of `previous` in the same paragraph so copy concatenates them
    /// without inserting a separator. Texts inside the same inline box or separated by an overlay return `false`, as do
    /// texts nested deeper than `MAX_FLOW_CLIMB` containers between them.
    pub(super) fn shares_paragraph_flow(&self, previous: usize, index: usize) -> bool {
        let elements = self.frame.elements();
        let [mut left, mut right] = [previous, index];
        if self.frame.inline_kinds.is_empty() {
            return false;
        }
        for _ in 0..MAX_FLOW_CLIMB {
            if left == right {
                return self.frame.has_inline_kind(left, PARAGRAPH_FLOW);
            }
            let deeper = if left > right { &mut left } else { &mut right };
            let element = &elements[*deeper];
            if is_overlay(element.layout_flags) {
                return false;
            }
            *deeper = element.parent_index as usize;
        }
        false
    }

    fn find_outer_clip(&self, root: usize, view_rect: ClipRect) -> ClipRect {
        let element = &self.frame.elements()[root];
        if root == 0 || is_top_layer(element.layout_flags) {
            return view_rect;
        }
        self.calculate_content_clip(element.parent_index as usize)
    }

    // Unwrapped content width across explicit `\n` breaks, in whole pixels.
    fn measure_paragraph_content_w(&self, root: usize, metrics: &mut impl FontMetrics) -> i64 {
        self.measure_widest_segment::<false>(root, metrics)
    }

    // Widest word of the paragraph, in whole pixels. Words continue across run boundaries and include adjacent inline
    // boxes at their minimum widths. Inline pictures shrink with their line and count as 0.
    pub(super) fn measure_paragraph_word_w(&self, root: usize, metrics: &mut impl FontMetrics) -> i64 {
        self.measure_widest_segment::<true>(root, metrics)
    }

    fn measure_widest_segment<const ENDS_AT_SPACES: bool>(&self, root: usize, metrics: &mut impl FontMetrics) -> i64 {
        let elements = self.frame.elements();
        let padding = |index: usize| elements[index].padding.map(|pad| i64::from(pad) << 6);
        let mut line = UnwrappedLine::default();
        self.add_text_w::<ENDS_AT_SPACES>(root, &mut line, metrics);
        let mut step = InlineStep::Open(root);
        loop {
            step = next_inline_step(&self.frame, &self.intrinsic, step);
            match step {
                InlineStep::Close(index) if index == root => return (line.widest.max(line.pen) + 63) >> 6,
                InlineStep::Open(index) => {
                    line.pending_pad += padding(index)[3];
                    line.pending_count += 1;
                    self.add_text_w::<ENDS_AT_SPACES>(index, &mut line, metrics);
                }
                InlineStep::Close(index) => {
                    let [_, right, _, left] = padding(index);
                    if line.pending_count > 0 {
                        line.pending_count -= 1;
                        line.pending_pad -= left;
                    } else {
                        line.pen += right;
                    }
                }
                InlineStep::Box(index) => {
                    let w = if !ENDS_AT_SPACES {
                        self.intrinsic[index].pref_w
                    } else if is_pixels(elements[index].layout_flags) {
                        0
                    } else {
                        self.min_widths[index].min_w
                    };
                    line.add_unit(i64::from(w) << 6);
                }
            }
        }
    }

    fn add_text_w<const ENDS_AT_SPACES: bool>(
        &self,
        index: usize,
        line: &mut UnwrappedLine,
        metrics: &mut impl FontMetrics,
    ) {
        let size = self.find_text_size(index, metrics);
        // @PERF Letters pass a single compare. Testing for `\r` on every character slowed 200 code blocks by 5 %.
        let last_break = if ENDS_AT_SPACES { ' ' } else { '\r' };
        for ch in self.frame_text(index).chars() {
            if ch <= last_break {
                match ch {
                    // Pending left padding stays with the next word, matching line breaks here.
                    ' ' | '\n' if ENDS_AT_SPACES => {
                        line.has_unit = false;
                        continue;
                    }
                    '\n' => {
                        line.end();
                        continue;
                    }
                    '\r' => continue,
                    _ => {}
                }
            }
            line.add_unit(size.measure_advance_26_6(ch).into());
        }
    }

    // Returns the painted box of a run or group across `on_line`, or of the inline box named by `on_line`.
    fn build_fragments_rect(&self, index: usize, root: usize, on_line: Range<usize>) -> ClipRect {
        let ParagraphLines {
            spans,
            fragments,
            lines,
            ..
        } = &*self.paragraphs;
        let LayoutNodeScratch { cursor_x, cursor_y, .. } = self.scratch[root];
        let [first, last] = [on_line.start, on_line.end - 1];
        let [left, right] = [&fragments[first], &fragments[last]];
        let baseline = cursor_y + lines[left.line as usize].baseline;
        if self.frame.has_inline_kind(index, PARAGRAPH_BOX) {
            // A top layer is placed before the boxes after it, so the rect comes from the line and the offset of the box
            let h = self.scratch[index].h;
            let place = [cursor_x + left.x, baseline - self.baselines[index]];
            let [x, y] = self.add_flow_offset(index, place);
            return ClipRect::from_rect(x, y, left.w, h);
        }
        // Inline groups without an explicit font size wrap the max ascent and descent of their own fragments on the line.
        // Intermediate group fonts do not contribute.
        let [ascent, descent] = if self.frame.has_inline_kind(index, NAMED_FONT) {
            spans[index].extent.map(i32::from)
        } else {
            (fragments[on_line].iter()).fold([i32::MIN; 2], |[ascent, descent], fragment| {
                let own = self.find_fragment_extent(fragment.node as usize, root);
                [ascent.max(own[0]), descent.max(own[1])]
            })
        };
        let edge_padding =
            |at: usize| (self.frame).sum_edge_padding(spans, at, fragments[at].node as usize, root, index);
        let [pad_top, _, pad_bottom, _] = self.frame.elements()[index].padding.map(i32::from);
        ClipRect {
            min_x: cursor_x + left.x - edge_padding(first)[0],
            min_y: baseline - ascent - pad_top,
            max_x: cursor_x + right.x + right.w + edge_padding(last)[1],
            max_y: baseline + descent + pad_bottom,
        }
    }

    fn find_fragment_extent(&self, node: usize, root: usize) -> [i32; 2] {
        if node != root && self.frame.has_inline_kind(node, PARAGRAPH_BOX) {
            let baseline = self.baselines[node];
            return [baseline, self.scratch[node].h - baseline];
        }
        self.paragraphs.spans[node].extent.map(i32::from)
    }

    // Hit-test bottom of `line` relative to `root`'s content box. The gap between consecutive lines belongs to the upper
    // line.
    fn find_line_hit_bottom(&self, root: usize, line: u32) -> i32 {
        let ParagraphLines {
            spans,
            fragments,
            lines,
            ..
        } = &*self.paragraphs;
        if line < fragments[spans[root].end as usize - 1].line {
            lines[line as usize + 1].top
        } else {
            lines[line as usize].top + lines[line as usize].h
        }
    }

    // Pass 3 visits the root after its children, so all inline box sizes and baselines are already final.
    fn break_paragraph(&mut self, root: usize, metrics: &mut impl FontMetrics) -> i64 {
        let element = self.frame.elements()[root];
        let inner_w = i64::from(self.scratch[root].inner_w);
        let paragraphs = &mut *self.paragraphs;
        let count = self.frame.elements.len();
        if paragraphs.spans.len() < count {
            paragraphs.spans.resize(count, InlineSpan::default());
        }
        let first = paragraphs.fragments.len();
        let first_line = paragraphs.lines.len();
        paragraphs.pieces.clear();
        let mut breaker = LineBreaker {
            root,
            frame: &self.frame,
            baselines: &self.baselines,
            nodes: &mut self.scratch,
            spans: &mut paragraphs.spans,
            fragments: &mut paragraphs.fragments,
            lines: &mut paragraphs.lines,
            pieces: &mut paragraphs.pieces,
            inner_w,
            limit: inner_w.max(1) << 6,
            halves: calculate_text_halves_hv(element.layout_flags)[0],
            line_gap: read_line_gap(&self.frame.ext_words, &element),
            next_top: 0,
            pen: 0,
            line_pad: 0,
            pending_pad: 0,
            pending_count: 0,
            start: BreakPos::default(),
            space: None,
            space_cut: None,
            line_has_unit: false,
            in_word: false,
            extent_parent: usize::MAX,
            parent_extent: [i32::MIN; 2],
        };
        breaker.add_own_text(root, element.text_len > 0, metrics);
        let mut step = InlineStep::Open(root);
        loop {
            step = next_inline_step(&self.frame, &self.intrinsic, step);
            match step {
                InlineStep::Close(index) if index == root => break,
                InlineStep::Open(index) => breaker.open_inline(index, &self.intrinsic[index], metrics),
                InlineStep::Close(index) => breaker.close_inline(index),
                InlineStep::Box(index) => breaker.add_box(index),
            }
        }
        if !breaker.pieces.is_empty() {
            let end = BreakPos {
                piece: breaker.pieces.len(),
                byte: 0,
                pen: breaker.pen,
            };
            breaker.end_line(breaker.space_cut.unwrap_or(end), end);
        }
        breaker.place_fragments(first);
        let span = &mut paragraphs.spans[root];
        [span.first, span.end] = [first, paragraphs.fragments.len()].map(|at| at as u32);
        let last_line = paragraphs.lines[first_line..].last();
        last_line.map_or(0, |line| i64::from(line.top) + i64::from(line.h))
    }

    // Fragments of `index` from the first line that reaches below `min_y` with its bottom padding.
    fn find_visible_fragments(&self, index: usize, origin_y: i32, min_y: i32, pad_bottom: i32) -> Range<usize> {
        let ParagraphLines {
            spans,
            fragments,
            lines,
            ..
        } = &*self.paragraphs;
        let [first, end] = [spans[index].first, spans[index].end].map(|at| at as usize);
        let above = fragments[first..end].partition_point(|fragment| {
            let line = lines[fragment.line as usize];
            origin_y + line.top + line.h + pad_bottom <= min_y
        });
        first + above..end
    }
}

// Run or inline box in paragraph order, with cumulative 26.6 pens and ascent/descent metrics.
#[rustfmt::skip]
#[derive(Copy, Clone)]
struct Piece {
    node    : u32,
    end     : u32,
    ascent  : i32,
    descent : i32,
    pen     : i64,
}

// Cursor within a paragraph's piece list, with cumulative 26.6 pens excluding inline padding.
#[derive(Copy, Clone, Default)]
struct BreakPos {
    piece: usize,
    byte: u32,
    pen: i64,
}

// Last breakable whitespace run on the line. `word_pad` records `line_pad` when the following word starts.
#[derive(Copy, Clone)]
struct SpaceBreak {
    end: BreakPos,
    next: BreakPos,
    word_pad: i64,
}

// Unwrapped line width accumulator across explicit `\n` breaks. `pending_pad` tracks left padding for the
// `pending_count` innermost open nodes awaiting their first character. After `\n`, `pen` stays on the previous line
// until the next character arrives so closing right padding adds to that line.
#[rustfmt::skip]
#[derive(Default)]
struct UnwrappedLine {
    widest        : i64,
    pen           : i64,
    pending_pad   : i64,
    pending_count : u32,
    has_unit      : bool,
}

impl UnwrappedLine {
    fn add_unit(&mut self, advance: i64) {
        if !self.has_unit {
            self.widest = self.widest.max(self.pen);
            self.pen = 0;
        }
        self.pen += self.pending_pad + advance;
        self.pending_pad = 0;
        self.pending_count = 0;
        self.has_unit = true;
    }

    fn end(&mut self) {
        // Blank lines belong to the run that closes them, including its pending left padding.
        if !self.has_unit {
            self.add_unit(0);
        }
        self.has_unit = false;
    }
}

#[derive(Copy, Clone)]
enum InlineStep {
    Open(usize),
    Close(usize),
    Box(usize),
}

// Greedy line breaker operating in cumulative 26.6 pen coordinates. `line_pad` is the padding on the current line, and
// `pending_pad` the left padding of the `pending_count` innermost open nodes, which wait for their first character or box.
// @INVARIANT Breaks match `for_each_text_line` for single-font text (at the last spaces or before the overflowing unit).
// Run boundaries are not break opportunities, and inline boxes act as single unbreakable units. A space does not end a
// line. `space_cut` is the position before the first space past the edge, used as the line end when the line closes on
// spaces. The pen stays past the edge after it, so the next word or box breaks the line at `space` and clears it.
#[rustfmt::skip]
struct LineBreaker<'a> {
    root          : usize,
    frame         : &'a CapturedFrame,
    baselines     : &'a [i32],
    nodes         : &'a mut [LayoutNodeScratch],
    spans         : &'a mut [InlineSpan],
    fragments     : &'a mut Vec<Fragment>,
    lines         : &'a mut Vec<InlineLine>,
    pieces        : &'a mut Vec<Piece>,
    inner_w       : i64,
    limit         : i64,
    halves        : i64,
    line_gap      : i64,
    next_top      : i64,
    pen           : i64,
    line_pad      : i64,
    pending_pad   : i64,
    pending_count : u32,
    start         : BreakPos,
    space         : Option<SpaceBreak>,
    space_cut     : Option<BreakPos>,
    line_has_unit : bool,
    in_word       : bool,
    extent_parent : usize,
    parent_extent : [i32; 2],
}

impl LineBreaker<'_> {
    fn open_inline(&mut self, index: usize, node: &IntrinsicNode, metrics: &mut impl FontMetrics) {
        let element = &self.frame.elements()[index];
        self.spans[index] = InlineSpan {
            x: UNPLACED,
            reach: [element.padding[0], element.padding[2]],
            ..InlineSpan::default()
        };
        self.pending_pad += i64::from(element.padding[3]) << 6;
        self.pending_count += 1;
        self.add_own_text(index, element.text_len > 0 || node.first_child == 0, metrics);
    }

    // Right padding attaches to the preceding character and can push that word onto the next line. Empty nodes drop
    // their padding, and nodes ending on an earlier line receive their right padding in `place_line`.
    fn close_inline(&mut self, index: usize) {
        let element = &self.frame.elements()[index];
        let holder = element.parent_index as usize;
        let [above, below] = self.spans[index].reach;
        if (above | below) != 0 && holder != self.root {
            let reach = &mut self.spans[holder].reach;
            *reach = [reach[0].max(above), reach[1].max(below)];
        }
        let [_, right, _, left] = element.padding.map(|pad| i64::from(pad) << 6);
        if self.pending_count > 0 {
            self.pending_count -= 1;
            self.pending_pad -= left;
        } else if self.line_has_unit {
            self.line_pad += right;
            if right > 0
                && self.in_word
                && self.overflows_line(0)
                && let Some(space) = self.space
            {
                self.end_line(space.end, space.next);
            }
        }
    }

    fn add_box(&mut self, index: usize) {
        self.spans[index].x = UNPLACED;
        let LayoutNodeScratch { w, h, .. } = self.nodes[index];
        let baseline = self.baselines[index];
        self.read_parent_fonts(index);
        self.start_piece(index, [baseline, h - baseline]);
        let advance = i64::from(w) << 6;
        self.break_if_overflows(0, advance);
        self.add_unit(advance, false);
        self.end_piece(0);
    }

    // Records font extent for runs and groups with an explicit font size, then breaks `index`'s own text when `is_run`.
    // Groups without an explicit font size derive their height from their fragments.
    // @PERF Inlined into both callers. Keeping it out of line slowed the 1 MB page solve by 1 %.
    #[inline(always)]
    fn add_own_text(&mut self, index: usize, is_run: bool, metrics: &mut impl FontMetrics) {
        if !is_run && !self.frame.has_inline_kind(index, NAMED_FONT) {
            return;
        }
        let frame = self.frame;
        let size = frame.find_text_size(index, metrics);
        let extent = [size.ascent(), size.line_height() - size.ascent()];
        self.spans[index].extent = extent.map(|px| px as u16);
        if !is_run {
            return;
        }
        self.read_parent_fonts(index);
        self.start_piece(index, extent);
        let start = frame.snap_text_offsets[index] as usize;
        let text = &frame.text_scratch[start..start + frame.elements()[index].text_len as usize];
        self.scan_run(text, size);
        self.end_piece(text.len());
    }

    // Trailing spaces at the end of a previous run advance `space.next` to the start of this piece.
    fn start_piece(&mut self, node: usize, [ascent, descent]: [i32; 2]) {
        if let Some(space) = &mut self.space
            && !self.in_word
        {
            space.next = BreakPos {
                piece: self.pieces.len(),
                byte: 0,
                pen: self.pen,
            };
        }
        self.pieces.push(Piece {
            node: node as u32,
            end: 0,
            ascent: ascent.max(self.parent_extent[0]),
            descent: descent.max(self.parent_extent[1]),
            pen: self.pen,
        });
    }

    fn end_piece(&mut self, end: usize) {
        if let Some(piece) = self.pieces.last_mut() {
            piece.end = end as u32;
        }
    }

    // Stores in `parent_extent` the ascent and descent that the groups around `node` and the paragraph root carrying
    // `NAMED_FONT` ask of its line. Siblings share them, so a paragraph reads them again only for another parent.
    #[inline(always)]
    fn read_parent_fonts(&mut self, node: usize) {
        if node == self.root {
            return;
        }
        let elements = self.frame.elements();
        let parent = elements[node].parent_index as usize;
        if mem::replace(&mut self.extent_parent, parent) == parent {
            return;
        }
        self.parent_extent = [i32::MIN; 2];
        let mut at = parent;
        loop {
            if self.frame.has_inline_kind(at, NAMED_FONT) {
                let [ascent, descent] = self.parent_extent;
                let named = self.spans[at].extent.map(i32::from);
                self.parent_extent = [ascent.max(named[0]), descent.max(named[1])];
            }
            if at == self.root {
                return;
            }
            at = elements[at].parent_index as usize;
        }
    }

    // @PERF Kept out of line so the per-character loop in `scan_fitting` avoids extra stack spills. Inlining into
    // `add_own_text` slowed the 1 MB page solve by 10 %.
    #[inline(never)]
    fn scan_run(&mut self, text: &str, size: &mut impl SizeMetrics) {
        let bytes = text.as_bytes();
        let mut cur = 0;
        while cur < bytes.len() {
            if self.fragments.len() == MAX_FRAGMENTS {
                return;
            }
            // @PERF The `<= b'\r'` guard looks redundant, but removing it slowed the Greek paragraph probe by ~38 %.
            if bytes[cur] <= b'\r' && matches!(bytes[cur], b'\n' | b'\r') {
                let next = find_next_char(text, cur);
                if bytes[next - 1] == b'\n' {
                    self.in_word = false;
                    self.end_line(self.space_cut.unwrap_or(self.pos_at(cur, 0)), self.pos_at(next, 0));
                }
                cur = next;
                continue;
            }
            let ch = text[cur..].chars().next().unwrap_or_default();
            let advance = i64::from(size.measure_advance_26_6(ch));
            if ch == ' ' {
                self.record_space(cur, advance, self.in_word);
                if self.pen + advance > self.find_pen_limit() {
                    self.space_cut = self.space_cut.or(Some(self.pos_at(cur, 0)));
                }
            } else {
                self.break_if_overflows(cur, advance);
            }
            self.add_unit(advance, ch == ' ');
            cur = self.scan_fitting(bytes, cur + ch.len_utf8(), size);
        }
    }

    // Adds the printable ASCII characters that fit on the line from `from` and returns the byte of the first other one.
    // @PERF A unit before `from` already placed the padding that waited, so a letter costs one advance lookup and one
    // compare, and `pen` stays in a register.
    fn scan_fitting(&mut self, bytes: &[u8], from: usize, size: &mut impl SizeMetrics) -> usize {
        let limit = self.find_pen_limit();
        let mut pen = self.pen;
        let mut word_start = from;
        let mut cur = from;
        while let Some(&byte) = bytes.get(cur)
            && matches!(byte, b' '..=b'~')
        {
            let advance = i64::from(size.measure_advance_26_6(char::from(byte)));
            if pen + advance > limit {
                break;
            }
            if byte == b' ' {
                self.pen = pen;
                self.record_space(cur, advance, self.in_word || cur > word_start);
                self.in_word = false;
                word_start = cur + 1;
            }
            pen += advance;
            cur += 1;
        }
        self.pen = pen;
        self.in_word |= cur > word_start;
        cur
    }

    fn pos_at(&self, byte: usize, advance: i64) -> BreakPos {
        BreakPos {
            piece: self.pieces.len() - 1,
            byte: byte as u32,
            pen: self.pen + advance,
        }
    }

    // Consecutive spaces collapse into one break opportunity so all trailing spaces drop at the line end.
    fn record_space(&mut self, byte: usize, advance: i64, follows_word: bool) {
        let end = match self.space {
            Some(space) if !follows_word => space.end,
            _ => self.pos_at(byte, 0),
        };
        self.space = Some(SpaceBreak {
            end,
            next: self.pos_at(byte + 1, advance),
            word_pad: self.line_pad + self.pending_pad,
        });
    }

    fn add_unit(&mut self, advance: i64, is_space: bool) {
        self.pen += advance;
        self.line_pad += self.pending_pad;
        self.pending_pad = 0;
        self.pending_count = 0;
        self.line_has_unit = true;
        if let Some(space) = &mut self.space
            && !is_space
            && !self.in_word
        {
            space.word_pad = self.line_pad;
        }
        self.in_word = !is_space;
    }

    // Wrap at the last recorded space first, or before the overflowing unit when no space fits. The first unit stays on
    // the line.
    fn break_if_overflows(&mut self, byte: usize, advance: i64) {
        if self.overflows_line(advance)
            && let Some(space) = self.space
        {
            self.end_line(space.end, space.next);
        }
        if self.overflows_line(advance) {
            let here = self.pos_at(byte, 0);
            self.in_word = false;
            self.end_line(here, here);
        }
    }

    fn overflows_line(&self, advance: i64) -> bool {
        self.line_has_unit && self.pen + advance > self.find_pen_limit()
    }

    fn find_pen_limit(&self) -> i64 {
        self.start.pen + self.limit - self.line_pad - self.pending_pad
    }

    // Emits fragments for `[start, end)` and advances `start` to `next`. A run joins a line when it draws a character
    // there or closes a blank line. Runs with only trimmed spaces, empty runs, or leading `\n` on a non-empty line
    // receive no fragment, deferring their padding until their first drawn character.
    fn end_line(&mut self, end: BreakPos, next: BreakPos) {
        let start = mem::replace(&mut self.start, next);
        let space = self.space.take();
        self.space_cut = None;
        let first = self.fragments.len();
        if first == MAX_FRAGMENTS {
            return;
        }
        let last = end.piece.min(self.pieces.len() - 1);
        let mut extent = [i32::MIN; 2];
        let mut last_run_pen = None;
        for at in start.piece..=last {
            let piece = self.pieces[at];
            let [from, pen] = if at == start.piece {
                [start.byte.into(), start.pen]
            } else {
                [0, piece.pen]
            };
            let [to, end_pen] = if at == end.piece {
                [end.byte.into(), end.pen]
            } else {
                // The pen moves only inside a piece, so a piece ends where the next one starts
                let end_pen = self.pieces.get(at + 1).map_or(end.pen, |next| next.pen);
                [piece.end.into(), end_pen]
            };
            let is_box = self.is_box(piece.node as usize);
            let is_drawn = to > from || (at < end.piece && is_box);
            if is_drawn && self.fragments.len() < MAX_FRAGMENTS {
                last_run_pen = (!is_box).then_some(end_pen - start.pen);
                extent = [extent[0].max(piece.ascent), extent[1].max(piece.descent)];
                self.push_fragment(
                    piece.node,
                    [from as u32, to as u32],
                    [pen - start.pen, end_pen - start.pen],
                );
            }
        }
        // Round up the right edge of a run that ends the line to cover fractional pen pixels. Inline boxes keep exact widths.
        if let Some(fragment) = self.fragments[first..].last_mut()
            && let Some(end_pen) = last_run_pen
        {
            fragment.w += i32::from(end_pen & 63 != 0);
        }
        if self.fragments.len() == first {
            let piece = self.pieces[last];
            extent = [piece.ascent, piece.descent];
            // A trailing `\n` at the end of the paragraph adds an empty line box without attaching a fragment to the
            // run, as does a paragraph of only empty runs.
            if next.piece < self.pieces.len() {
                let byte = if last == start.piece { start.byte } else { 0 };
                self.push_fragment(piece.node, [byte; 2], [0; 2]);
            }
        }
        let [ascent, descent] = extent.map(i64::from);
        self.lines.push(InlineLine {
            top: clamp_to_px(self.next_top),
            h: clamp_to_px(ascent + descent),
            baseline: clamp_to_px(self.next_top + ascent),
        });
        self.next_top += ascent + descent + self.line_gap;
        if next.piece == self.pieces.len() {
            return;
        }
        self.line_has_unit = self.in_word;
        if self.in_word
            && let Some(space) = space
        {
            self.line_pad += self.sum_unplaced_padding(next.piece).1 - space.word_pad;
        } else {
            self.line_pad = 0;
            (self.pending_count, self.pending_pad) = self.sum_unplaced_padding(self.pieces.len() - 1);
        }
    }

    // `x` omits inline padding and alignment shift, which `place_line` applies once fragment edges are final.
    fn push_fragment(&mut self, node: u32, [start, end]: [u32; 2], [pen, end_pen]: [i64; 2]) {
        let at = self.fragments.len() as u32;
        let x = pen >> 6;
        self.fragments.push(Fragment {
            node,
            start,
            end,
            line: self.lines.len() as u32,
            x: clamp_to_px(x),
            w: clamp_to_px((end_pen >> 6) - x),
            phase: (pen & 63) as u8,
        });
        for holder in self.frame.inline_ancestors(self.root, node as usize) {
            let span = &mut self.spans[holder];
            if span.end == 0 {
                span.first = at;
            }
            span.end = at + 1;
        }
    }

    // Count and total left padding of unplaced inline ancestors enclosing `piece`.
    fn sum_unplaced_padding(&self, piece: usize) -> (u32, i64) {
        let node = self.pieces[piece].node as usize;
        self.frame
            .inline_ancestors(self.root, node)
            .take_while(|&holder| self.spans[holder].end == 0)
            .fold((0, 0), |(count, pad), holder| {
                let left = self.frame.elements()[holder].padding[3];
                (count + 1, pad + (i64::from(left) << 6))
            })
    }

    // Shifts every fragment by the padding before it and by the alignment of its line, then stores inline box offsets and
    // the bounding boxes of runs and groups, overwriting the provisional widths set in Pass 2.
    fn place_fragments(&mut self, first: usize) {
        let mut at = first;
        while at < self.fragments.len() {
            let line = self.fragments[at].line;
            let count = (self.fragments[at..].iter())
                .take_while(|fragment| fragment.line == line)
                .count();
            self.place_line(at..at + count);
            at += count;
        }
    }

    fn place_line(&mut self, on_line: Range<usize>) {
        let mut pad = 0;
        let mut line_w = 0;
        for at in on_line.clone() {
            let Fragment { node, x, w, .. } = self.fragments[at];
            let [left, right] = (self.frame).sum_edge_padding(self.spans, at, node as usize, self.root, 0);
            pad += i64::from(left);
            self.fragments[at].x = clamp_to_px(i64::from(x) + pad);
            pad += i64::from(right);
            line_w = i64::from(x) + i64::from(w) + pad;
        }
        if self.halves != 0 {
            let shift = (((self.inner_w - line_w).max(0) * self.halves) >> 1) as i32;
            for fragment in &mut self.fragments[on_line.clone()] {
                fragment.x += shift;
            }
        }
        let elements = self.frame.elements();
        for at in on_line {
            let Fragment { node, line, x, w, .. } = self.fragments[at];
            let line = self.lines[line as usize];
            let node = node as usize;
            if self.is_box(node) {
                self.spans[node].x = x;
                self.spans[node].y = line.baseline - self.baselines[node];
            }
            let [mut min_x, mut max_x] = [x, x + w];
            for holder in self.frame.inline_ancestors(self.root, node) {
                let span = &mut self.spans[holder];
                let holder_node = &mut self.nodes[holder];
                let [left, right] = span.edge_padding(&elements[holder], at);
                min_x -= left;
                max_x += right;
                let [pad_top, pad_right, pad_bottom, pad_left] = elements[holder].padding.map(i32::from);
                let mut rect = ClipRect {
                    min_x,
                    min_y: line.top - pad_top,
                    max_x,
                    max_y: line.top + line.h + pad_bottom,
                };
                if span.x != UNPLACED {
                    rect = rect.union(ClipRect::from_rect(span.x, span.y, holder_node.w, holder_node.h));
                }
                [span.x, span.y] = [rect.min_x, rect.min_y];
                holder_node.w = (rect.max_x - rect.min_x).min(MAX_PX);
                holder_node.h = (rect.max_y - rect.min_y).min(MAX_PX);
                holder_node.inner_w = (holder_node.w - pad_left - pad_right).max(0);
                holder_node.inner_h = (holder_node.h - pad_top - pad_bottom).max(0);
            }
        }
    }

    // A nested sized paragraph is both `root` when breaking itself and a `PARAGRAPH_BOX` in its parent.
    fn is_box(&self, node: usize) -> bool {
        node != self.root && self.frame.has_inline_kind(node, PARAGRAPH_BOX)
    }
}

// An empty text has an offset, and an element without a text has neither an offset nor a length
const fn is_plain_text(element: &UiElement, mask: u32) -> bool {
    (element.text_offset | element.text_len) != 0
        && (element.layout_flags & TEXT_BOX_BITS) == 0
        && (element.font_size & FONT_ELLIPSIS) == 0
        && (mask & EXT_OFFSET) == 0
}

// Pre-order traversal over Pass 1's flow child lists (which exclude overlays), opening and closing inline groups.
fn next_inline_step(frame: &CapturedFrame, intrinsic: &[IntrinsicNode], step: InlineStep) -> InlineStep {
    let [next, holder] = match step {
        InlineStep::Open(at) => [intrinsic[at].first_child as usize, at],
        InlineStep::Close(at) | InlineStep::Box(at) => {
            [intrinsic[at].next_sibling, frame.elements()[at].parent_index].map(|index| index as usize)
        }
    };
    if next == 0 {
        InlineStep::Close(holder)
    } else if frame.has_inline_kind(next, PARAGRAPH_RUN) {
        InlineStep::Open(next)
    } else {
        InlineStep::Box(next)
    }
}

#[cfg(test)]
mod tests;
