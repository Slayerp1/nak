//! Tables. Pass 0 validates and records the tables of a frame and converts each table to a column, Pass 1 collects
//! preferred column widths, and the first row in Pass 2 solves the columns so every row writes the same widths to
//! its cells.

use std::fmt;
use std::ops::Range;

use super::{
    CapturedFrame, FontMetrics, LAYOUT_HOST_SIZED, LayoutError, LayoutSolver, MAX_PERMILLE, MinWidthNode, RunningShare,
    SizeMetrics, clamp_to_px, container_mode, fills_width_from_parent, find_layout_block, is_expanding_w, is_overlay,
    is_text_input, read_bounds_and_weights, read_ext_mask,
};
use crate::layout::paragraph::{PARAGRAPH_ROOT, PARAGRAPH_RUN};
use nak_abi::element::{
    CONTAINER_COL, CONTAINER_MODE_MASK, CONTAINER_ROW, CONTAINER_TABLE, CQ_LERP_FLAGS_SHIFT, CQ_LERP_WIDTH,
    EXT_CQ_LERP, FONT_ELLIPSIS, LAYOUT_EXPAND_W, LAYOUT_TEXT_WRAP, LAYOUT_WIDTH_PERMILLE, LEAF_KIND_MASK, ROLE_BANNER,
    ROLE_BUTTON, ROLE_CHECKBOX, ROLE_RADIO, ROLE_SLIDER, ROLE_SWITCH, UiElement,
};

pub(super) const TABLE: u8 = 1;
pub(super) const TABLE_ROW: u8 = 1 << 1;
pub(super) const INSIDE_TABLE: u8 = 1 << 2;
// Widgets that `nak-ui` builds from a row. Directly under a table they stay whole, as a caption does.
const WIDGET_ROW_ROLES: [u8; 6] = [
    ROLE_BANNER,
    ROLE_BUTTON,
    ROLE_CHECKBOX,
    ROLE_RADIO,
    ROLE_SLIDER,
    ROLE_SWITCH,
];

/// Reason Pass 0 rejected a table, row, or cell.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum TableRefusal {
    Leaf,
    FluidLengths,
    FluidCellWidth,
    OptionalCell,
}

impl TableRefusal {
    #[cold]
    pub(super) fn write_text(self, f: &mut fmt::Formatter<'_>, index: usize) -> fmt::Result {
        match self {
            Self::Leaf => write!(f, "element {index} sets CONTAINER_TABLE on a leaf"),
            Self::FluidLengths => write!(f, "element {index} attaches EXT_CQ_LERP to a table or table row"),
            Self::FluidCellWidth => write!(f, "element {index} sets CQ_LERP_WIDTH on a table cell"),
            Self::OptionalCell => write!(f, "element {index} sets LAYOUT_OPTIONAL on a table cell"),
        }
    }
}

// @PERF Boxed so `CapturedFrame` grows by one pointer. Stored inline on the frame and solver, the three vectors slowed
// 1,000 rows of 12 cells under `LAYOUT_SCROLL_X` by 2 to 6 % on frames without tables.
#[derive(Default)]
pub(super) struct FrameTables {
    pub(super) list: Vec<Table>,
    pub(super) kinds: Vec<u8>,
    pub(super) columns: Vec<TableColumn>,
}

impl FrameTables {
    pub(super) fn clear(&mut self) {
        self.list.clear();
        self.kinds.clear();
        self.columns.clear();
    }
}

// `first_row` is 0 when a table has no rows, since the root element (index 0) cannot be a child row.
#[rustfmt::skip]
#[derive(Copy, Clone)]
pub(super) struct Table {
    index        : u32,
    first_row    : u32,
    first_column : u32,
    column_count : u32,
    spacing      : [u16; 3],
}

impl Table {
    fn columns(&self) -> Range<usize> {
        let first = self.first_column as usize;
        first..first + self.column_count as usize
    }
}

#[derive(Copy, Clone, PartialEq)]
enum ColumnKind {
    Fit,
    Set,
    Share(u16),
    Expand { basis: i32, weight: i32 },
}

// `min_w` stays 0 until `measure_min_widths_with_tables` runs, before any width is handed out.
#[rustfmt::skip]
#[derive(Copy, Clone)]
pub(super) struct TableColumn {
    kind   : ColumnKind,
    bounds : [i64; 2],
    pref_w : i32,
    min_w  : i32,
    w      : i32,
}

impl TableColumn {
    const FIT: Self = Self {
        kind: ColumnKind::Fit,
        bounds: [0, i64::MAX],
        pref_w: 0,
        min_w: 0,
        w: 0,
    };

    fn from_first_cell(ext_words: &[u32], cell: &UiElement) -> Self {
        let (bounds, [weight, _]) = read_bounds_and_weights(ext_words, cell);
        let kind = if (cell.layout_flags & LAYOUT_WIDTH_PERMILLE) != 0 {
            ColumnKind::Share(cell.width.min(MAX_PERMILLE))
        } else if (cell.layout_flags & LAYOUT_EXPAND_W) != 0 {
            ColumnKind::Expand {
                basis: cell.width.into(),
                weight: weight as i32,
            }
        } else if cell.width != 0 {
            ColumnKind::Set
        } else {
            ColumnKind::Fit
        };
        Self {
            kind,
            bounds: [bounds.min_w, bounds.max_w],
            ..Self::FIT
        }
    }

    // Any cell that expands makes a fitting column expand, so the kind of the first row's controls does not matter.
    fn expand(&mut self, ext_words: &[u32], cell: &UiElement) {
        if self.kind == ColumnKind::Fit && is_expanding_w(cell) {
            let (_, [weight, _]) = read_bounds_and_weights(ext_words, cell);
            self.kind = ColumnKind::Expand {
                basis: 0,
                weight: weight as i32,
            };
        }
    }

    fn widen(&mut self, w: i32, is_first_row: bool) {
        match self.kind {
            ColumnKind::Share(_) => {}
            ColumnKind::Set if !is_first_row => {}
            _ => self.pref_w = self.pref_w.max(self.cut(w)),
        }
    }

    fn raise_min(&mut self, min_w: i32) {
        match self.kind {
            ColumnKind::Share(_) => {}
            ColumnKind::Set => self.min_w = self.pref_w,
            ColumnKind::Fit | ColumnKind::Expand { .. } => self.min_w = self.min_w.max(self.cut(min_w)),
        }
    }

    fn cut(&self, w: i32) -> i32 {
        clamp_to_px(self.cut_to_bounds(w.into()))
    }

    // `min_w` wins over `max_w`, matching `SizeBounds::cut_width`.
    fn cut_to_bounds(&self, w: i64) -> i64 {
        let [least, most] = self.bounds;
        w.min(most).max(least)
    }

    fn calculate_expanded_w(&self, level: i64) -> i64 {
        let ColumnKind::Expand { basis, weight } = self.kind else {
            return 0;
        };
        let w = i64::from(basis) + i64::from(weight) * level;
        self.cut_to_bounds(w.max(self.min_w.into()))
    }
}

impl CapturedFrame {
    // @PERF Kept cold and out of line so Pass 0 on frames without tables pays only one max-mode check.
    // @INVARIANT Each table is rewritten to `CONTAINER_COL` in the Host's copy so later passes never dispatch on
    // `CONTAINER_TABLE`. `LAYOUT_HOST_SIZED` routes tables and rows to cold helpers that look them up in
    // `FrameTables::kinds`.
    // @SECURITY One forward scan propagates parent kinds, so deeply nested tables cost the same as a flat page.
    #[cold]
    #[inline(never)]
    pub(super) fn mark_tables(&mut self) -> Result<(), LayoutError> {
        let mut refusal = None;
        self.awaits_tables = false;
        self.tables.kinds.reserve(self.elements.len());
        for index in 0..self.elements.len() {
            let element = self.elements[index].0;
            let flags = element.layout_flags;
            let parent = if index == 0 || is_overlay(flags) {
                0
            } else {
                self.tables.kinds[element.parent_index as usize]
            };
            let mut kind = if parent != 0 { INSIDE_TABLE } else { 0 };
            if container_mode(flags) == CONTAINER_TABLE {
                kind |= TABLE;
            }
            if (parent & TABLE) != 0 && is_table_row(&element) {
                kind |= TABLE_ROW;
            }
            self.tables.kinds.push(kind);
            if fills_width_from_parent(&element) && self.uses_content_width(index, flags) {
                self.elements[index].0.layout_flags |= LAYOUT_HOST_SIZED;
            }
            if ((kind & (TABLE | TABLE_ROW)) | (parent & TABLE_ROW)) == 0 {
                continue;
            }
            if refusal.is_none() {
                refusal = self
                    .find_table_refusal(index, &element, kind, parent)
                    .map(|reason| (index, reason));
            }
            let flags = &mut self.elements[index].0.layout_flags;
            if (kind & (TABLE | TABLE_ROW)) != 0 {
                *flags |= LAYOUT_HOST_SIZED;
            }
            if (kind & TABLE) != 0 {
                *flags = (*flags & !CONTAINER_MODE_MASK) | CONTAINER_COL;
                self.tables.list.push(Table {
                    index: index as u32,
                    first_row: 0,
                    first_column: 0,
                    column_count: 0,
                    spacing: [0; 3],
                });
            }
            if (kind & TABLE_ROW) != 0
                && let Some(at) = self.find_table(element.parent_index)
            {
                let table = &mut self.tables.list[at];
                if table.first_row == 0 {
                    table.first_row = index as u32;
                }
                let spacing = [element.gap, element.padding[1], element.padding[3]];
                for (largest, length) in table.spacing.iter_mut().zip(spacing) {
                    *largest = length.max(*largest);
                }
            }
        }
        for index in 0..self.elements.len() {
            if self.has_table_kind(index, TABLE_ROW)
                && let Some(at) = self.find_table(self.elements[index].0.parent_index)
            {
                let row = &mut self.elements[index].0;
                [row.gap, row.padding[1], row.padding[3]] = self.tables.list[at].spacing;
            }
        }
        match refusal {
            Some((index, reason)) => Err(LayoutError::InvalidTable { index, reason }),
            None => Ok(()),
        }
    }

    pub(super) fn has_table_kind(&self, index: usize, kinds: u8) -> bool {
        self.tables.kinds.get(index).is_some_and(|&kind| (kind & kinds) != 0)
    }

    // A text input asks for no content width so typing never shifts columns.
    pub(super) fn uses_content_width(&self, index: usize, flags: u32) -> bool {
        self.has_table_kind(index, INSIDE_TABLE) && !is_text_input(flags) && !self.has_inline_kind(index, PARAGRAPH_RUN)
    }

    pub(super) fn is_in_table(&self, index: usize) -> bool {
        self.has_table_kind(index, TABLE | INSIDE_TABLE)
    }

    // @INVARIANT `mark_tables` pushes tables in frame index order.
    fn find_table(&self, index: u32) -> Option<usize> {
        self.tables.list.binary_search_by_key(&index, |table| table.index).ok()
    }

    fn find_table_refusal(&self, index: usize, element: &UiElement, kind: u8, parent: u8) -> Option<TableRefusal> {
        let mask = read_ext_mask(&self.ext_words, element.ext_index);
        if (kind & TABLE) != 0 && is_leaf(element) {
            return Some(TableRefusal::Leaf);
        }
        if (kind & (TABLE | TABLE_ROW)) != 0 && (mask & EXT_CQ_LERP) != 0 {
            return Some(TableRefusal::FluidLengths);
        }
        if (parent & TABLE_ROW) != 0 {
            let has_fluid_width = find_layout_block(&self.ext_words, element.ext_index, EXT_CQ_LERP)
                .is_some_and(|block| (self.ext_words[block + 3] >> CQ_LERP_FLAGS_SHIFT) as u8 & CQ_LERP_WIDTH != 0);
            if has_fluid_width {
                return Some(TableRefusal::FluidCellWidth);
            }
            if self.is_optional(index) {
                return Some(TableRefusal::OptionalCell);
            }
        }
        None
    }
}

impl LayoutSolver {
    // @INVARIANT Pass 1 already visited every cell, so columns collect preferred cell widths here. Each row sets
    // `used_child_w = i32::MAX` so Pass 2 routes it to `hand_out_table_widths`, and clears `expand_w_weight` and
    // `handed_out_child_count` so Pass 2 reads each cell's width from `inner_w` without extra walks.
    #[cold]
    #[inline(never)]
    pub(super) fn measure_table_intrinsic_node(
        &mut self,
        index: usize,
        scale_permille: u16,
        metrics: &mut impl FontMetrics,
    ) {
        if let Some(at) = self.frame.find_table(index as u32) {
            self.collect_table_columns(at);
        }
        self.measure_sized_intrinsic_node(index, scale_permille, metrics);
    }

    #[inline(never)]
    pub(super) fn hand_out_table_widths(&mut self, row: usize) {
        let Some(at) = self.frame.find_table(self.frame.elements()[row].parent_index) else {
            return;
        };
        let table = self.frame.tables.list[at];
        if table.first_row == row as u32 {
            self.size_table_columns(&table);
        }
        let mut child = self.intrinsic[row].first_child as usize;
        for column in &self.frame.tables.columns[table.columns()] {
            if child == 0 {
                break;
            }
            self.scratch[child].inner_w = column.w;
            child = self.intrinsic[child].next_sibling as usize;
        }
    }

    // The text a copied table gets in front of `index`, a line break for the first cell of a row and a tab for the next
    // ones. It is empty for a child of the table, and a table inside a cell has none, so its texts stay in that cell.
    pub(super) fn find_table_break(&self, index: usize) -> Option<&'static str> {
        if !self.frame.has_table_kind(index, INSIDE_TABLE) {
            return None;
        }
        let elements = self.frame.elements();
        let is_outer_table =
            |index: usize| self.frame.has_table_kind(index, TABLE) && !self.frame.has_table_kind(index, INSIDE_TABLE);
        let parent = elements[index].parent_index as usize;
        if is_outer_table(parent) {
            return Some("");
        }
        let is_cell =
            self.frame.has_table_kind(parent, TABLE_ROW) && is_outer_table(elements[parent].parent_index as usize);
        let is_first = self.intrinsic[parent].first_child as usize == index;
        is_cell.then_some(if is_first { "\n" } else { "\t" })
    }

    pub(super) fn clamp_to_column_min_w(&self, index: usize, w: i64) -> i64 {
        if self.frame.has_table_kind(index, TABLE | TABLE_ROW) {
            w.max(self.min_widths[index].min_w.into())
        } else {
            w
        }
    }

    // @INVARIANT The reverse order computes each cell's minimum width before its table. Rows take the column minimum
    // sum before the table reads its widest child.
    #[cold]
    #[inline(never)]
    pub(super) fn measure_min_widths_with_tables(&mut self, metrics: &mut impl FontMetrics) {
        let n = self.frame.elements.len();
        self.min_widths.resize(n, MinWidthNode::default());
        for i in (0..n).rev() {
            if self.frame.has_table_kind(i, TABLE) {
                self.measure_table_min_widths(i);
            }
            self.measure_min_width(i, |solver, child_min_w| {
                if solver.frame.has_table_kind(i, INSIDE_TABLE) {
                    solver.measure_min_content_in_table(i, child_min_w, metrics)
                } else {
                    child_min_w
                }
            });
        }
    }

    #[inline(never)]
    pub(super) fn measure_min_content_in_table(
        &mut self,
        index: usize,
        child_min_w: i64,
        metrics: &mut impl FontMetrics,
    ) -> i64 {
        if self.frame.has_inline_kind(index, PARAGRAPH_ROOT) {
            let word_w = self.measure_paragraph_word_w(index, metrics);
            self.min_widths[index].child_min_w = clamp_to_px(word_w);
            return word_w;
        }
        let element = &self.frame.elements()[index];
        let wraps = (element.layout_flags & LAYOUT_TEXT_WRAP) != 0 && (element.font_size & FONT_ELLIPSIS) == 0;
        if !wraps || self.frame.has_inline_kind(index, PARAGRAPH_RUN) {
            return child_min_w;
        }
        let size = self.find_text_size(index, metrics);
        child_min_w.max(measure_widest_word(size, self.element_text(index)))
    }

    fn measure_table_min_widths(&mut self, index: usize) {
        let Some(at) = self.frame.find_table(index as u32) else {
            return;
        };
        let table = self.frame.tables.list[at];
        let mut child_min_w = 0;
        let mut child = self.intrinsic[index].first_child as usize;
        while child != 0 {
            if self.frame.has_table_kind(child, TABLE_ROW) {
                let mut cell = self.intrinsic[child].first_child as usize;
                for column in &mut self.frame.tables.columns[table.columns()] {
                    if cell == 0 {
                        break;
                    }
                    column.raise_min(self.min_widths[cell].min_w);
                    cell = self.intrinsic[cell].next_sibling as usize;
                }
            } else {
                child_min_w = child_min_w.max(self.min_widths[child].min_w);
            }
            child = self.intrinsic[child].next_sibling as usize;
        }
        let row_min_w = self.sum_row_width(&table, |column| column.min_w);
        self.for_each_table_row(index, |solver, row| solver.min_widths[row].min_w = row_min_w);
        self.min_widths[index].child_min_w = child_min_w.max(row_min_w);
    }

    #[inline(never)]
    fn collect_table_columns(&mut self, at: usize) {
        let table = &mut self.frame.tables.list[at];
        let index = table.index as usize;
        let first_row = table.first_row as usize;
        let first_column = self.frame.tables.columns.len();
        table.first_column = first_column as u32;
        let mut max_child_w = 0;
        let mut child = self.intrinsic[index].first_child as usize;
        while child != 0 {
            if self.frame.has_table_kind(child, TABLE_ROW) {
                let is_first_row = child == first_row;
                let mut column = first_column;
                let mut cell = self.intrinsic[child].first_child as usize;
                while cell != 0 {
                    let element = self.frame.elements()[cell];
                    let ext_words = &self.frame.ext_words;
                    let columns = &mut self.frame.tables.columns;
                    if column == columns.len() {
                        columns.push(if is_first_row {
                            TableColumn::from_first_cell(ext_words, &element)
                        } else {
                            TableColumn::FIT
                        });
                    }
                    columns[column].expand(ext_words, &element);
                    columns[column].widen(self.intrinsic[cell].pref_w, is_first_row);
                    column += 1;
                    cell = self.intrinsic[cell].next_sibling as usize;
                }
            } else {
                max_child_w = max_child_w.max(self.intrinsic[child].pref_w);
            }
            child = self.intrinsic[child].next_sibling as usize;
        }
        self.frame.tables.list[at].column_count = (self.frame.tables.columns.len() - first_column) as u32;
        let row_w = self.sum_row_width(&self.frame.tables.list[at], |column| column.pref_w);
        self.for_each_table_row(index, |solver, row| {
            let node = &mut solver.intrinsic[row];
            node.used_child_w = i32::MAX;
            node.expand_w_weight = 0;
            node.handed_out_child_count = 0;
        });
        self.child_width_maxima[index].max_child_w = max_child_w.max(row_w);
    }

    fn size_table_columns(&mut self, table: &Table) {
        let row = table.first_row as usize;
        let inner_w = i64::from(self.scratch[row].inner_w);
        let gaps = i64::from(table.column_count.saturating_sub(1)) * i64::from(self.frame.elements()[row].gap);
        let columns = &mut self.frame.tables.columns[table.columns()];
        let fixed_w = hand_out_fixed_widths(columns, inner_w);
        hand_out_column_widths(columns, inner_w - gaps - fixed_w);
    }

    fn sum_row_width(&self, table: &Table, read_w: impl Fn(&TableColumn) -> i32) -> i32 {
        if table.first_row == 0 {
            return 0;
        }
        let row = &self.frame.elements()[table.first_row as usize];
        let columns_w = (self.frame.tables.columns[table.columns()].iter())
            .map(|column| i64::from(read_w(column)))
            .sum::<i64>();
        let gaps = i64::from(table.column_count.saturating_sub(1)) * i64::from(row.gap);
        clamp_to_px(columns_w + gaps + i64::from(row.padding[1]) + i64::from(row.padding[3]))
    }

    fn for_each_table_row(&mut self, table: usize, mut visit: impl FnMut(&mut Self, usize)) {
        let mut child = self.intrinsic[table].first_child as usize;
        while child != 0 {
            if self.frame.has_table_kind(child, TABLE_ROW) {
                visit(self, child);
            }
            child = self.intrinsic[child].next_sibling as usize;
        }
    }
}

fn is_table_row(element: &UiElement) -> bool {
    container_mode(element.layout_flags) == CONTAINER_ROW
        && !is_leaf(element)
        && !WIDGET_ROW_ROLES.contains(&element.role)
}

fn is_leaf(element: &UiElement) -> bool {
    element.text_len != 0 || (element.layout_flags & LEAF_KIND_MASK) != 0
}

// Cumulative share boundaries ensure proportional columns sum to their part of the row without losing pixels.
fn hand_out_fixed_widths(columns: &mut [TableColumn], inner_w: i64) -> i64 {
    let mut shared = RunningShare::new(inner_w, MAX_PERMILLE.into());
    let mut fixed_w = 0;
    for column in columns {
        match column.kind {
            ColumnKind::Set => column.w = column.pref_w,
            ColumnKind::Share(permille) => column.w = column.cut(clamp_to_px(shared.take(permille.into()))),
            ColumnKind::Fit | ColumnKind::Expand { .. } => continue,
        }
        fixed_w += i64::from(column.w);
    }
    fixed_w
}

// Deficit shrinkage follows CSS Tables 3, 3.9.3.
// @SECURITY `room_w` stays at `MAX_PX` or below, so the search for the greatest level that fits walks the columns at
// most 30 times for any widths and weights.
fn hand_out_column_widths(columns: &mut [TableColumn], room_w: i64) {
    let mut pref_sum_w = 0;
    let mut fit_room_w = 0;
    let mut expands = false;
    for column in columns.iter() {
        match column.kind {
            ColumnKind::Fit => {
                pref_sum_w += i64::from(column.pref_w);
                fit_room_w += i64::from(column.pref_w - column.min_w);
            }
            ColumnKind::Expand { .. } => expands = true,
            ColumnKind::Set | ColumnKind::Share(_) => {}
        }
    }
    let sum_expanded_w = |columns: &[TableColumn], level: i64| {
        (columns.iter())
            .map(|column| column.calculate_expanded_w(level))
            .sum::<i64>()
    };
    let least_expanded_w = sum_expanded_w(columns, 0);
    let deficit_w = (pref_sum_w + least_expanded_w - room_w).max(0);
    let loss_w = deficit_w.min(fit_room_w);
    let free_w = room_w - pref_sum_w;
    let mut level = 0;
    let mut expanded_w = least_expanded_w;
    if expands && free_w > least_expanded_w {
        let mut highest = free_w;
        while level < highest {
            let probe = level + (highest - level + 1) / 2;
            let probe_w = sum_expanded_w(columns, probe);
            if probe_w <= free_w {
                [level, expanded_w] = [probe, probe_w];
            } else {
                highest = probe - 1;
            }
        }
    }
    let residue_sum = sum_expanded_w(columns, level + 1) - expanded_w;
    let left_w = (free_w - expanded_w).clamp(0, residue_sum);
    let mut lost = RunningShare::new(loss_w, fit_room_w);
    let mut added = RunningShare::new(left_w, residue_sum);
    for column in columns {
        let w = match column.kind {
            ColumnKind::Fit => i64::from(column.pref_w) - lost.take(i64::from(column.pref_w - column.min_w)),
            ColumnKind::Expand { .. } => {
                let w = column.calculate_expanded_w(level);
                w + added.take(column.calculate_expanded_w(level + 1) - w)
            }
            ColumnKind::Set | ColumnKind::Share(_) => continue,
        };
        column.w = clamp_to_px(w);
    }
}

// @INVARIANT Lines break at spaces and `\n` while words fit, matching `for_each_text_line`, so no word breaks at or
// above this width.
fn measure_widest_word(size: &mut impl SizeMetrics, text: &str) -> i64 {
    let mut widest = 0;
    let mut pen = 0;
    for ch in text.chars() {
        if ch == ' ' || ch == '\n' {
            pen = 0;
            continue;
        }
        pen += i64::from(size.measure_advance_26_6(ch));
        widest = widest.max(pen);
    }
    (widest + 63) >> 6
}

#[cfg(test)]
mod tests;
