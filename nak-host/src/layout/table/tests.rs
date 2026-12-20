use super::*;
use crate::gpu_primitive::GpuPrimitive;
use crate::layout::tests::{PRIMITIVE_CAPACITY, TestArena, build_column_root, find_element};
use crate::layout::{
    ClipRect, DeterministicAtlas, DeterministicFonts, NodeRect, PIXELS_LEAF, TEXT_INPUT_LEAF, TextPos, TextSelection,
};
use crate::scroll::{HORIZONTAL, ScrollStates, VERTICAL};
use crate::sim_world::SplitMix64;
use nak_abi::element::{
    CQ_LERP_FONT_SIZE, CROSS_ALIGN_SHIFT, EXT_CQ_TRACK, LAYOUT_EXPAND_H, LAYOUT_OPTIONAL, LAYOUT_SCROLL_X,
    LAYOUT_SCROLL_Y, PLACEMENT_OVERLAY, PLACEMENT_SHIFT, PLACEMENT_STICKY_Y, PLACEMENT_TOP_LAYER,
};
use nak_ui::{Ext, Style, Ui, Variant, id};

const PLACE: u64 = id("place");
const FILES: u64 = id("files");
const INNER: u64 = id("inner");
const NOTE: u64 = id("note");
const EXTRA: u64 = id("extra");
// At 32 px, each glyph advances by 19 px, keeping test widths exact whole integers.
const FONT_PX: u16 = 32;
const CHAR_W: i32 = 19;
const VIEW_H: i32 = 600;
const RANDOM_TABLES: usize = 6_000;
const HOSTILE_FRAMES: usize = 4_000;
const LONG_ROW_CELLS: u32 = 200_000;
const SHORT_ROWS: u32 = 60_000;
const DEEP_TABLES: u32 = 60_000;

type HostUi<'a> = Ui<'a, &'a mut LayoutSolver>;

#[derive(Clone, Debug)]
enum Content {
    Cut(String),
    Wrapped(String),
    Runs(Vec<String>),
    Short(String),
    Box(u16),
    Line {
        w: u16,
        gap: u16,
        text: String,
        expands: bool,
    },
    Titled([String; 2]),
    Table(Box<RandomTable>),
}

#[derive(Copy, Clone, Debug, PartialEq)]
enum Width {
    Fit,
    Set(u16),
    Share(u16),
    Expand { basis: u16, weight: u8 },
}

#[rustfmt::skip]
#[derive(Clone, Debug)]
struct Cell {
    font_px : u16,
    pads    : [u16; 2],
    width   : Width,
    min_w   : u16,
    max_w   : u16,
    content : Content,
}

#[derive(Clone, Debug)]
enum Child {
    Row { spacing: [u16; 3], cells: Vec<Cell> },
    Caption(u16),
}

#[rustfmt::skip]
#[derive(Clone, Debug)]
struct RandomTable {
    place_w  : u16,
    scrolls  : bool,
    expands  : bool,
    is_right : bool,
    pads     : [u16; 2],
    children : Vec<Child>,
}

#[derive(Copy, Clone, Debug)]
struct Column {
    width: Width,
    bounds: [i64; 2],
    pref_w: i64,
    least_w: i64,
}

impl Column {
    fn cut(&self, w: i64) -> i64 {
        w.min(self.bounds[1]).max(self.bounds[0])
    }
}

fn generate_words(random: &mut SplitMix64) -> String {
    (0..random.below(22))
        .map(|_| match random.below(12) {
            0..3 => ' ',
            3 => '\n',
            draw => char::from(b'a' + draw as u8),
        })
        .collect()
}

fn generate_content(random: &mut SplitMix64, depth: u32) -> Content {
    match random.below(12) {
        0 => Content::Cut(generate_words(random)),
        1..4 => Content::Wrapped(generate_words(random)),
        4..6 => Content::Runs((0..random.below(4)).map(|_| generate_words(random)).collect()),
        6 => Content::Box(random.below(90) as u16),
        7 => Content::Short(generate_words(random)),
        8 => Content::Titled([(); 2].map(|()| generate_words(random))),
        9 if depth > 0 => Content::Table(Box::new(generate_table(random, depth - 1))),
        _ => Content::Line {
            w: random.below(40) as u16,
            gap: random.below(8) as u16,
            text: generate_words(random),
            expands: random.chance(50),
        },
    }
}

fn generate_cell(random: &mut SplitMix64, depth: u32) -> Cell {
    let width = match random.below(10) {
        0 => Width::Set(1 + random.below(120) as u16),
        1 => Width::Share(random.below(400) as u16),
        2..5 => Width::Expand {
            basis: if random.chance(30) { random.below(90) as u16 } else { 0 },
            weight: 1 + random.below(3) as u8,
        },
        _ => Width::Fit,
    };
    Cell {
        font_px: 8 + random.below(12) as u16,
        pads: [(); 2].map(|()| random.below(9) as u16),
        width,
        min_w: if random.chance(15) { random.below(80) as u16 } else { 0 },
        max_w: if random.chance(15) {
            1 + random.below(120) as u16
        } else {
            0
        },
        content: generate_content(random, depth),
    }
}

fn generate_table(random: &mut SplitMix64, depth: u32) -> RandomTable {
    let children = (0..1 + random.below(6))
        .map(|_| {
            if random.chance(15) {
                return Child::Caption(random.below(300) as u16);
            }
            Child::Row {
                spacing: [(); 3].map(|()| random.below(9) as u16),
                cells: (0..random.below(6)).map(|_| generate_cell(random, depth)).collect(),
            }
        })
        .collect();
    RandomTable {
        place_w: 1 + random.below(900) as u16,
        scrolls: random.chance(50),
        expands: random.chance(50),
        is_right: random.chance(50),
        pads: [(); 2].map(|()| random.below(9) as u16),
        children,
    }
}

fn write_cell(ui: &mut HostUi<'_>, cell: &Cell) {
    let [left, right] = cell.pads;
    let style = Style::new().font_size(cell.font_px);
    let padded = style.pad_left(left).pad_right(right);
    let padded = match cell.width {
        Width::Fit => padded,
        Width::Set(w) => padded.w(w),
        Width::Share(permille) => padded.w_permille(permille),
        Width::Expand { basis, .. } => padded.w(basis).expand_w(),
    };
    let weight = match cell.width {
        Width::Expand { weight, .. } => weight,
        _ => 1,
    };
    let bounded = Style::<Ext>::from(padded).when(cell.min_w > 0, |style| style.min_w(cell.min_w));
    let bounded = bounded
        .when(cell.max_w > 0, |style| style.max_w(cell.max_w))
        .when(weight > 1, |style| style.grow_w(weight));
    match &cell.content {
        Content::Cut(text) => ui.text(bounded, text.as_str()),
        Content::Wrapped(text) => ui.text(bounded.wrap(), text.as_str()),
        Content::Runs(runs) => ui.paragraph(bounded, |ui| {
            for run in runs {
                ui.text(style, run.as_str());
            }
        }),
        Content::Box(w) => ui.container(bounded, |ui| ui.element(Style::new().w(*w).h(3))),
        Content::Short(text) => ui.text(bounded.wrap().ellipsis(), text.as_str()),
        Content::Line { w, gap, text, expands } => ui.container(bounded.row().gap(*gap), |ui| {
            ui.element(Style::new().w(*w).h(3));
            ui.text(style.wrap().when(*expands, Style::expand_w), text.as_str());
        }),
        Content::Titled([title, text]) => ui.container(bounded, |ui| {
            ui.text(style, title.as_str());
            ui.text(style.wrap().expand_w(), text.as_str());
        }),
        Content::Table(table) => ui.container(bounded, |ui| write_table_element(ui, table, 0)),
    }
}

fn write_table_element(ui: &mut HostUi<'_>, table: &RandomTable, id: u64) {
    let style = Style::new().pad_left(table.pads[0]).pad_right(table.pads[1]);
    let style = style
        .when(table.expands, Style::expand_w)
        .when(table.is_right, Style::align_right);
    ui.aligned_rows(style.id(id), |ui| {
        for child in &table.children {
            match child {
                Child::Row { spacing, cells } => {
                    let [gap, left, right] = *spacing;
                    ui.row(Style::new().gap(gap).pad_left(left).pad_right(right), |ui| {
                        for cell in cells {
                            write_cell(ui, cell);
                        }
                    });
                }
                Child::Caption(w) => ui.container(Style::new(), |ui| ui.element(Style::new().w(*w).h(5))),
            }
        }
    });
}

fn write_table(solver: &mut LayoutSolver, table: &RandomTable) {
    let mut ui = solver.begin_host_frame(0);
    let place = Style::new().w(table.place_w).id(PLACE);
    ui.container(Style::new(), |ui| {
        ui.container(place.when(table.scrolls, Style::scroll_x), |ui| {
            write_table_element(ui, table, FILES)
        });
    });
}

fn advance_of(font_px: u16) -> i64 {
    DeterministicAtlas::at(font_px).measure_advance_26_6('a').into()
}

fn measure_text(text: &str, font_px: u16) -> [i64; 2] {
    let widest = |ends_at_spaces: bool| {
        let segments = text.split(|ch| ch == '\n' || (ends_at_spaces && ch == ' '));
        let chars = segments.map(str::len).max().unwrap_or_default() as i64;
        (chars * advance_of(font_px) + 63) >> 6
    };
    [false, true].map(widest)
}

fn cut_to_cell(cell: &Cell, w: i64) -> i64 {
    let most = if cell.max_w == 0 { i64::MAX } else { cell.max_w.into() };
    w.min(most).max(cell.min_w.into())
}

fn measure_cell(cell: &Cell) -> [i64; 2] {
    let [pref_w, least_w] = match &cell.content {
        Content::Cut(text) => [measure_text(text, cell.font_px)[0]; 2],
        Content::Wrapped(text) => measure_text(text, cell.font_px),
        Content::Runs(runs) => measure_text(&runs.concat(), cell.font_px),
        Content::Box(w) => [i64::from(*w); 2],
        Content::Short(text) => [measure_text(text, cell.font_px)[0], 0],
        Content::Line { w, gap, text, .. } => {
            measure_text(text, cell.font_px).map(|text_w| i64::from(*w) + i64::from(*gap) + text_w)
        }
        Content::Titled([title, text]) => {
            let [title_w, _] = measure_text(title, cell.font_px);
            measure_text(text, cell.font_px).map(|text_w| text_w.max(title_w))
        }
        Content::Table(table) => measure_table(table),
    };
    let pad_h = i64::from(cell.pads[0]) + i64::from(cell.pads[1]);
    match cell.width {
        Width::Share(_) => [0; 2],
        Width::Set(w) | Width::Expand { basis: w @ 1.., .. } => [cut_to_cell(cell, w.into()); 2],
        Width::Fit | Width::Expand { .. } => [pref_w, least_w].map(|w| cut_to_cell(cell, w + pad_h)),
    }
}

fn collect_rows(table: &RandomTable) -> impl Iterator<Item = &Vec<Cell>> {
    table.children.iter().filter_map(|child| match child {
        Child::Row { cells, .. } => Some(cells),
        Child::Caption(_) => None,
    })
}

fn measure_spacing(table: &RandomTable) -> [u16; 3] {
    let mut largest = [0; 3];
    for child in &table.children {
        if let Child::Row { spacing, .. } = child {
            largest = [0, 1, 2].map(|at| spacing[at].max(largest[at]));
        }
    }
    largest
}

fn build_columns(table: &RandomTable) -> Vec<Column> {
    let mut columns: Vec<Column> = Vec::new();
    for (at, row) in collect_rows(table).enumerate() {
        for (k, cell) in row.iter().enumerate() {
            if k == columns.len() {
                let is_first = at == 0;
                columns.push(Column {
                    width: if is_first { cell.width } else { Width::Fit },
                    bounds: if is_first {
                        [0, i64::MAX].map(|end| cut_to_cell(cell, end))
                    } else {
                        [0, i64::MAX]
                    },
                    pref_w: 0,
                    least_w: 0,
                });
            }
            let column = &mut columns[k];
            if let (Width::Fit, Width::Expand { weight, .. }) = (column.width, cell.width) {
                column.width = Width::Expand { basis: 0, weight };
            }
            let [pref_w, least_w] = measure_cell(cell);
            let basis = match column.width {
                Width::Share(_) => continue,
                Width::Set(w) => {
                    let w = column.cut(w.into());
                    [column.pref_w, column.least_w] = [w; 2];
                    continue;
                }
                Width::Expand { basis, .. } => basis.into(),
                Width::Fit => 0,
            };
            column.pref_w = column.pref_w.max(column.cut(pref_w.max(basis)));
            column.least_w = column.least_w.max(column.cut(least_w.max(basis)));
        }
    }
    columns
}

fn measure_table(table: &RandomTable) -> [i64; 2] {
    let columns = build_columns(table);
    let [gap, left, right] = measure_spacing(table);
    let caption_w = (table.children.iter())
        .map(|child| match child {
            Child::Caption(w) => i64::from(*w),
            Child::Row { .. } => 0,
        })
        .max()
        .unwrap_or_default();
    let measure = |read_w: fn(&Column) -> i64| {
        let row_w = if collect_rows(table).next().is_some() {
            let gaps = columns.len().saturating_sub(1) as i64 * i64::from(gap);
            columns.iter().map(read_w).sum::<i64>() + gaps + sum_pads([left, right])
        } else {
            0
        };
        row_w.max(caption_w) + sum_pads(table.pads)
    };
    [measure(|column| column.pref_w), measure(|column| column.least_w)]
}

fn sum_pads(pads: [u16; 2]) -> i64 {
    i64::from(pads[0]) + i64::from(pads[1])
}

fn solve_in(solver: &mut LayoutSolver, width: i32, scrolls: &ScrollStates) -> Vec<GpuPrimitive> {
    let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
    let solved = solver.solve(
        ClipRect::from_viewport(0, 0, width, VIEW_H),
        scrolls,
        -1,
        -1,
        0,
        None,
        None,
        &mut DeterministicFonts::default(),
        &mut prims,
    );
    prims.truncate(solved.emitted_primitives);
    prims
}

fn solve_at(solver: &mut LayoutSolver, width: i32) -> Vec<GpuPrimitive> {
    solve_in(solver, width, &ScrollStates::default())
}

fn collect_rects(solver: &LayoutSolver) -> Vec<NodeRect> {
    (0..solver.elements().len())
        .map(|index| solver.node_rect(index))
        .collect()
}

fn collect_children(solver: &LayoutSolver, parent: usize) -> Vec<usize> {
    let elements = solver.elements();
    (parent + 1..elements.len())
        .filter(|&index| elements[index].parent_index as usize == parent)
        .collect()
}

fn collect_cell_widths(solver: &LayoutSolver, id: u64) -> Vec<Vec<i32>> {
    let rows = collect_children(solver, find_element(solver, id)).into_iter();
    rows.map(|row| {
        let cells = collect_children(solver, row).into_iter();
        cells.map(|cell| solver.node_rect(cell).w).collect()
    })
    .collect()
}

fn find_rect(solver: &LayoutSolver, id: u64) -> NodeRect {
    solver.node_rect(find_element(solver, id))
}

fn check_shared_widths(columns: &[Column], widths: &[i64], room_w: i64) -> Result<(), String> {
    let of_kind = |expands: bool| {
        columns
            .iter()
            .zip(widths)
            .filter(move |(column, _)| match column.width {
                Width::Expand { .. } => expands,
                Width::Fit => !expands,
                Width::Set(_) | Width::Share(_) => false,
            })
    };
    let fit_pref_w: i64 = of_kind(false).map(|(column, _)| column.pref_w).sum();
    let fit_least_w: i64 = of_kind(false).map(|(column, _)| column.least_w).sum();
    let expanding_least_w: i64 = of_kind(true).map(|(column, _)| column.least_w).sum();
    let deficit_w = fit_pref_w + expanding_least_w - room_w;
    if deficit_w > 0 {
        if of_kind(true).any(|(column, &w)| w != column.least_w) {
            return Err("an expanding column above its least width in deficit".to_owned());
        }
        let fit_room_w = fit_pref_w - fit_least_w;
        let loss_w = deficit_w.min(fit_room_w);
        let lost_w: i64 = of_kind(false).map(|(column, w)| column.pref_w - w).sum();
        if lost_w != loss_w {
            return Err(format!("the fit columns lose {lost_w} of {loss_w}"));
        }
        let is_apart = |(column, w): (&Column, &i64)| {
            let exact = loss_w * (column.pref_w - column.least_w);
            ((column.pref_w - w) * fit_room_w - exact).abs() > fit_room_w
        };
        return if of_kind(false).any(is_apart) {
            Err("a loss out of proportion".to_owned())
        } else {
            Ok(())
        };
    }
    if of_kind(false).any(|(column, &w)| w != column.pref_w) {
        return Err("a fit column off its widest cell".to_owned());
    }
    // Every free column lies between two successive levels, so one level fits them all.
    let mut levels = [0, i64::MAX];
    let mut is_full = true;
    for (column, &w) in of_kind(true) {
        let Width::Expand { basis, weight } = column.width else {
            continue;
        };
        let most_w = column.bounds[1].max(column.bounds[0]);
        if w < column.least_w || w > most_w.max(column.least_w) {
            return Err(format!("an expanding column of {w} outside its bounds"));
        }
        let [basis, weight] = [i64::from(basis), i64::from(weight)];
        if w < most_w {
            is_full = false;
            levels[1] = levels[1].min((w - basis).div_euclid(weight));
        }
        if w > column.least_w {
            levels[0] = levels[0].max((w - basis + weight - 1).div_euclid(weight) - 1);
        }
    }
    if levels[0] > levels[1] {
        return Err(format!("expanding columns at different levels {levels:?}"));
    }
    let expanding_w: i64 = of_kind(true).map(|(_, w)| w).sum();
    let has_rest = expanding_w != room_w - fit_pref_w;
    if has_rest && !is_full {
        return Err(format!(
            "the expanding columns take {expanding_w} of {}",
            room_w - fit_pref_w
        ));
    }
    Ok(())
}

fn check_table(solver: &LayoutSolver, index: usize, table: &RandomTable, place_w: i64) -> Result<(), String> {
    let columns = build_columns(table);
    let [gap, left, right] = measure_spacing(table);
    let [pref_w, least_w] = measure_table(table);
    let floor_w = place_w.max(least_w);
    let table_w = if table.expands { floor_w } else { pref_w.min(floor_w) };
    let context = |reason: &str| format!("{reason}, element {index} in {place_w} px: {table:#?}\n{columns:#?}");
    let placed = solver.node_rect(index);
    if i64::from(placed.w) != table_w {
        return Err(context(&format!("a table of {} px for {table_w}", placed.w)));
    }
    let inner_w = (table_w - sum_pads(table.pads)).max(0);
    let row_inner_w = (inner_w - sum_pads([left, right])).max(0);
    let mut widths: Vec<Option<i64>> = vec![None; columns.len()];
    for (child, index) in table.children.iter().zip(collect_children(solver, index)) {
        let rect = solver.node_rect(index);
        let Child::Row { cells, .. } = child else {
            let free_w = if table.is_right { inner_w - i64::from(rect.w) } else { 0 };
            if i64::from(rect.x - placed.x) - i64::from(table.pads[0]) != free_w {
                return Err(context("a caption off its side"));
            }
            continue;
        };
        if i64::from(rect.w) != inner_w {
            return Err(context(&format!("a row of {} px for {inner_w}", rect.w)));
        }
        let mut x = rect.x + i32::from(left);
        for (k, (cell, index)) in cells.iter().zip(collect_children(solver, index)).enumerate() {
            let rect = solver.node_rect(index);
            if rect.x != x || *widths[k].get_or_insert(rect.w.into()) != i64::from(rect.w) {
                return Err(context(&format!("the cell {index} off the column {k}")));
            }
            x += rect.w + i32::from(gap);
            if let Content::Table(nested) = &cell.content {
                let cell_w = (i64::from(rect.w) - sum_pads(cell.pads)).max(0);
                check_table(solver, index + 1, nested, cell_w)?;
            }
        }
    }
    let widths: Vec<i64> = widths.into_iter().map(Option::unwrap).collect();
    let mut permille = 0;
    let mut room_w = row_inner_w - columns.len().saturating_sub(1) as i64 * i64::from(gap);
    for (column, &w) in columns.iter().zip(&widths) {
        let expected = match column.width {
            Width::Set(_) => column.pref_w,
            Width::Share(share) => {
                let before = row_inner_w * permille / 1_000;
                permille += i64::from(share);
                column.cut(row_inner_w * permille / 1_000 - before)
            }
            Width::Fit | Width::Expand { .. } => continue,
        };
        if w != expected {
            return Err(context(&format!("a column of {w} px for {expected}")));
        }
        room_w -= w;
    }
    check_shared_widths(&columns, &widths, room_w)
        .map_err(|reason| context(&format!("{reason}, widths {widths:?}, room {room_w}")))
}

// Catches wrong column kinds, bounds, shares, or deficit losses, misaligned cells, misplaced rows or tables, and boxes
// or nested tables inside cells that ask for less than their content.
#[test]
fn random_tables_follow_the_rules_of_their_columns() {
    let mut random = SplitMix64::new(0x51A7_0000_0101);
    let mut solver = LayoutSolver::new();
    for case in 0..RANDOM_TABLES {
        let table = generate_table(&mut random, 2);
        write_table(&mut solver, &table);
        solve_at(&mut solver, 1_000);
        let index = find_element(&solver, FILES);
        if let Err(reason) = check_table(&solver, index, &table, table.place_w.into()) {
            panic!("case {case}: {reason}");
        }
    }
}

// Catches stale state from an earlier solve (such as column widths or minimum widths) leaking into the next solve.
#[test]
fn a_table_solves_as_a_fresh_one_after_every_resize_scale_and_scroll() {
    let mut random = SplitMix64::new(0x51A7_0000_0102);
    let mut kept = LayoutSolver::new();
    for case in 0..1_000 {
        let table = RandomTable {
            place_w: 0,
            ..generate_table(&mut random, 2)
        };
        write_table(&mut kept, &table);
        let mut width = 700;
        for step in 0..6 {
            let scale_permille = [1_000, 1_250, 1_500][random.below(3) as usize];
            width = if random.chance(50) {
                width - 1
            } else {
                1 + random.below(700) as i32
            };
            let scrolls = ScrollStates::with_offset(PLACE, HORIZONTAL, random.below(40) as i32);
            let mut fresh = LayoutSolver::new();
            write_table(&mut fresh, &table);
            kept.set_scale(scale_permille);
            fresh.set_scale(scale_permille);
            let painted = solve_in(&mut kept, width, &scrolls);
            assert!(
                painted == solve_in(&mut fresh, width, &scrolls),
                "case {case}, step {step}, {table:#?}"
            );
            assert_eq!(collect_rects(&kept), collect_rects(&fresh), "case {case}, step {step}");
            assert_eq!(
                kept.frame.tables.columns.len(),
                fresh.frame.tables.columns.len(),
                "case {case}, step {step}"
            );
        }
    }
}

// Catches missing or misindexed Pass 0 table refusals, as well as false refusals of valid table trees.
#[test]
fn pass0_rejects_invalid_tables_at_the_offending_element() {
    let element = |parent_index: u32, layout_flags: u32| UiElement {
        parent_index,
        layout_flags,
        ..UiElement::default()
    };
    let with_record = |element: UiElement, ext_index: u32| UiElement { ext_index, ..element };
    let table = element(0, CONTAINER_TABLE);
    let row = element(1, CONTAINER_ROW);
    let cell = element(2, 0);
    let lerp = |flags: u8| {
        [
            EXT_CQ_LERP,
            0,
            0,
            10 << 16,
            u32::from(flags) << CQ_LERP_FLAGS_SHIFT,
            10,
            0,
        ]
    };
    let mut words = vec![EXT_CQ_TRACK, 300 | 600 << 16, 0];
    let font = words.len() as u32 + 1;
    words.extend(lerp(CQ_LERP_FONT_SIZE));
    let width = words.len() as u32 + 1;
    words.extend(lerp(CQ_LERP_WIDTH));
    let mut arena = TestArena::new();
    let text = arena.layout.rodata_offset;
    arena.write_bytes(text, b"text");
    let table_bytes = arena.write_ext_table(&words);
    let mut solver = LayoutSolver::new();
    let mut capture = |elements: &[UiElement]| {
        let frame = [&[build_column_root()], elements].concat();
        arena.capture(&mut solver, &frame, table_bytes)
    };

    let leaf = UiElement {
        text_offset: text,
        text_len: 4,
        ..table
    };
    let fluid_font = UiElement {
        font_size: 20,
        ..with_record(cell, font)
    };
    let fluid_row = UiElement {
        font_size: 20,
        ..with_record(row, font)
    };
    let fluid_table = UiElement {
        font_size: 20,
        ..with_record(table, font)
    };
    let fluid_width = UiElement {
        width: 20,
        ..with_record(cell, width)
    };
    let refused: [(Vec<UiElement>, usize, TableRefusal); 6] = [
        (vec![leaf], 1, TableRefusal::Leaf),
        (vec![fluid_table], 1, TableRefusal::FluidLengths),
        (vec![table, row, fluid_row], 3, TableRefusal::FluidLengths),
        (vec![table, row, cell, fluid_width], 4, TableRefusal::FluidCellWidth),
        (
            vec![table, row, element(2, LAYOUT_OPTIONAL)],
            3,
            TableRefusal::OptionalCell,
        ),
        (
            vec![
                table,
                row,
                cell,
                element(3, CONTAINER_TABLE),
                element(4, CONTAINER_ROW),
                element(5, LAYOUT_OPTIONAL),
            ],
            6,
            TableRefusal::OptionalCell,
        ),
    ];
    for (elements, index, reason) in refused {
        assert_eq!(
            capture(&elements),
            Err(LayoutError::InvalidTable { index, reason }),
            "{elements:#?}"
        );
    }
    let allowed = [
        vec![table],
        vec![table, row, with_record(cell, 1), element(3, LAYOUT_OPTIONAL)],
        vec![table, row, fluid_font],
        vec![table, row, element(1, LAYOUT_OPTIONAL)],
        vec![table, element(1, CONTAINER_ROW | PLACEMENT_STICKY_Y << PLACEMENT_SHIFT)],
    ];
    for elements in allowed {
        assert_eq!(capture(&elements), Ok(()), "{elements:#?}");
    }
}

// Catches expanding text deep inside a cell asking for 0 width, or shrinking below its widest word inside a scrollable
// container.
#[test]
fn no_word_breaks_deep_inside_a_cell_at_the_least_width() {
    let mut random = SplitMix64::new(0x51A7_0000_0106);
    let mut solver = LayoutSolver::new();
    let mut checked = 0;
    for case in 0..2_000 {
        let expands = random.chance(50);
        let mut ui = solver.begin_host_frame(0);
        ui.container(Style::new().w(1).scroll_x(), |ui| {
            ui.aligned_rows(Style::new().when(expands, Style::expand_w), |ui| {
                for _ in 0..1 + random.below(3) {
                    ui.row(Style::new(), |ui| {
                        write_deep_cells(ui, &mut random, 0);
                    });
                }
            });
        });
        for width in [800, 799] {
            solve_at(&mut solver, width);
            for index in 0..solver.elements().len() {
                let element = &solver.elements()[index];
                let text = solver.element_text(index);
                if text.is_empty() {
                    continue;
                }
                let is_run = solver.frame.has_inline_kind(index, PARAGRAPH_RUN);
                let holder = if is_run { element.parent_index as usize } else { index };
                checked += 1;
                let least_w = measure_text(text, element.font_size)[1];
                let w = i64::from(solver.node_rect(holder).w);
                assert!(
                    w >= least_w,
                    "case {case}, element {index}, {text:?} at {w} px for {least_w}"
                );
            }
        }
    }
    assert!(checked > 10_000, "{checked}");
}

fn write_deep_cells(ui: &mut HostUi<'_>, random: &mut SplitMix64, depth: u32) {
    for _ in 0..1 + random.below(3) {
        write_deep_cell(ui, random, depth);
    }
}

fn write_deep_cell(ui: &mut HostUi<'_>, random: &mut SplitMix64, depth: u32) {
    let style = Style::new().font_size(8 + random.below(12) as u16);
    let style = style.when(random.chance(50), Style::expand_w);
    let text = generate_words(random);
    let kind = if depth > 3 { random.below(2) } else { random.below(5) };
    match kind {
        0 => ui.text(style.wrap(), text.as_str()),
        1 => ui.paragraph(style, |ui| ui.text(style, text.as_str())),
        2 => ui.container(style, |ui| write_deep_cells(ui, random, depth + 1)),
        3 => ui.row(style.gap(5), |ui| {
            ui.element(Style::new().w(20).h(4));
            write_deep_cell(ui, random, depth + 1);
        }),
        _ => ui.aligned_rows(style, |ui| {
            ui.row(Style::new(), |ui| write_deep_cells(ui, random, depth + 1))
        }),
    }
}

// Catches a table narrower than its columns in a column, row, or wrap parent, and a sibling overlapping it.
#[test]
fn a_table_is_as_wide_as_its_columns_in_every_parent() {
    let cell = Style::new().font_size(FONT_PX).wrap();
    let parents: [fn(Style) -> Style; 5] = [
        Style::row,
        |style| style,
        Style::wrap,
        Style::row_or_col,
        Style::wrap_columns,
    ];
    let expanding = Style::new().expand_w();
    let styles: [Style<Ext>; 3] = [Style::new().into(), expanding.into(), expanding.min_w(20)];
    let least_w = 10 * CHAR_W;
    for (at, parent) in parents.into_iter().enumerate() {
        let is_row = at == 0;
        // A row gives an expanding child its share, so the row itself has to be wide enough for the table
        let place = Style::new().id(PLACE).when(is_row, Style::scroll_x);
        for style in styles {
            let mut solver = LayoutSolver::new();
            let mut ui = solver.begin_host_frame(0);
            ui.container(place, |ui| {
                ui.container(parent(Style::new().when(!is_row, Style::expand_w)), |ui| {
                    ui.aligned_rows(style.id(FILES), |ui| {
                        ui.row(Style::new(), |ui| {
                            ui.text(cell.expand_w(), "alpha beta");
                            ui.text(cell, "gamma");
                        });
                    });
                    ui.element(Style::new().w(30).h(9).id(NOTE));
                });
            });
            for width in [120, 1] {
                solve_at(&mut solver, width);
                let [table, note] = [FILES, NOTE].map(|id| find_rect(&solver, id));
                assert_eq!(table.w, least_w, "parent {at}, {width} px");
                assert_eq!(collect_cell_widths(&solver, FILES), [[5 * CHAR_W; 2]]);
                assert!(if is_row {
                    note.x == least_w
                } else {
                    note.y >= table.y + table.h
                });
            }
        }
    }
}

// Catches a table ignoring its explicit width, a top layer exceeding the viewport, and a short row ending early.
#[test]
fn the_rows_of_a_table_with_a_set_width_reach_the_end_of_its_columns() {
    let mut arena = TestArena::new();
    let element = |parent_index: u32, layout_flags: u32, width: u16| UiElement {
        parent_index,
        layout_flags,
        width,
        height: 10,
        ..UiElement::default()
    };
    let layer = PLACEMENT_TOP_LAYER << PLACEMENT_SHIFT;
    for (table, table_w) in [
        (element(0, CONTAINER_TABLE, 50), 50),
        (element(0, CONTAINER_TABLE | layer, 0), 52),
    ] {
        let elements = [
            build_column_root(),
            UiElement { id: FILES, ..table },
            element(1, CONTAINER_ROW, 0),
            element(2, 0, 40),
            element(2, 0, 40),
            element(1, CONTAINER_ROW, 0),
            element(5, 0, 40),
        ];
        let mut solver = LayoutSolver::new();
        assert_eq!(arena.capture(&mut solver, &elements, 0), Ok(()));
        solve_at(&mut solver, 60);
        assert_eq!([1, 2, 5].map(|index| solver.node_rect(index).w), [table_w, 80, 80]);
    }
}

// Catches a row-based text or widget directly inside a table being treated as a table row and altering row spacing,
// and a row that is a link losing its columns.
#[test]
fn widget_child_of_table_is_not_a_row() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new(), |ui| {
        ui.table(Style::new().id(FILES), |ui| {
            ui.text(Style::new().row().gap(3).font_size(FONT_PX).id(EXTRA), "name");
            ui.checkbox(INNER, "All", true);
            ui.button(PLACE, "Save", Variant::Primary);
            ui.row(Style::new(), |ui| ui.element(Style::new().w(250).h(5)));
            let link = ui.with_link(NOTE, Style::new(), "/note");
            ui.row(link, |ui| {
                for _ in 0..2 {
                    ui.element(Style::new().w(200).h(5));
                }
            });
        });
    });
    solve_at(&mut solver, 900);
    let widths = [FILES, NOTE, EXTRA].map(|id| find_rect(&solver, id).w);
    assert_eq!(widths, [450, 450, 4 * CHAR_W]);
    assert_eq!(collect_cell_widths(&solver, FILES)[4], [250, 200]);
    for id in [INNER, PLACE] {
        assert!((1..200).contains(&find_rect(&solver, id).w));
    }
    assert_eq!(solver.elements()[find_element(&solver, NOTE)].gap, 0);
}

// Catches typed text in a text input or wrapping text area widening its column, including deep inside a cell.
#[test]
fn a_text_input_asks_its_column_for_no_width() {
    let mut arena = TestArena::new();
    let data = arena.layout.data_offset;
    arena.write_text_input(data, 18, b"a long typed text.");
    let element = |parent_index: u32, layout_flags: u32| UiElement {
        parent_index,
        layout_flags,
        height: 40,
        ..UiElement::default()
    };
    let field = |parent_index: u32| UiElement {
        id: u64::from(parent_index) + 1,
        text_offset: data,
        text_len: 32,
        font_size: FONT_PX,
        padding: [0, 3, 0, 4],
        ..element(parent_index, TEXT_INPUT_LEAF | LAYOUT_EXPAND_W)
    };
    let mut area = field(6);
    area.layout_flags |= LAYOUT_TEXT_WRAP;
    let elements = [
        build_column_root(),
        element(0, CONTAINER_TABLE),
        element(1, CONTAINER_ROW),
        field(2),
        element(2, 0),
        field(4),
        element(2, CONTAINER_ROW),
        area,
    ];
    let mut solver = LayoutSolver::new();
    assert_eq!(arena.capture(&mut solver, &elements, 0), Ok(()));
    for width in [500, 1] {
        solve_at(&mut solver, width);
        assert_eq!(
            [3, 4, 5, 6, 7].map(|index| solver.node_rect(index).w),
            [7; 5],
            "{width}"
        );
    }
}

// Catches a picture inside a cell paragraph holding its column open, or a picture cell unable to shrink.
#[test]
fn a_picture_in_a_cell_shrinks_with_its_column() {
    static PIXELS: [[u8; 4]; 400 * 2] = [[9; 4]; 400 * 2];
    let mut solver = LayoutSolver::new();
    let cell = Style::new().font_size(FONT_PX);
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new(), |ui| {
        ui.aligned_rows(Style::new().id(FILES), |ui| {
            ui.row(Style::new(), |ui| {
                ui.paragraph(cell, |ui| ui.pixels(Style::new().id(NOTE), &PIXELS, 400, 2, ""));
                ui.text(cell, "name");
            });
        });
    });
    for (width, picture_w) in [(600, 400), (300, 300 - 4 * CHAR_W), (4 * CHAR_W + 5, 5)] {
        solve_at(&mut solver, width);
        assert_eq!(find_rect(&solver, NOTE).w, picture_w);
        assert_eq!(collect_cell_widths(&solver, FILES), [[picture_w, 4 * CHAR_W]]);
    }
}

// Catches an inline box inside a cell paragraph holding its column open at full unwrapped text width.
#[test]
fn a_box_in_a_paragraph_of_a_cell_counts_at_its_widest_word() {
    let mut solver = LayoutSolver::new();
    let cell = Style::new().font_size(FONT_PX);
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().scroll_x().id(PLACE), |ui| {
        ui.aligned_rows(Style::new().id(FILES), |ui| {
            ui.row(Style::new(), |ui| {
                ui.paragraph(cell, |ui| {
                    ui.text(cell, "a b ");
                    ui.container(Style::new(), |ui| ui.text(cell.wrap(), "one three"));
                });
            });
        });
    });
    for (width, cell_w) in [(800, 13 * CHAR_W), (10, 5 * CHAR_W)] {
        solve_at(&mut solver, width);
        assert_eq!(collect_cell_widths(&solver, FILES), [[cell_w]]);
    }
}

// Catches a track-scaled font shifting table columns or the columns of one row, a track-scaled text inside a cell
// shrinking below its widest word, and a paragraph with runs shrinking to 0.
#[test]
fn a_cell_on_a_track_keeps_its_columns_and_its_words() {
    let mut solver = LayoutSolver::new();
    let cell = Style::new().font_size(FONT_PX);
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().cq_track(300, 600), |ui| {
        ui.aligned_rows(Style::new().id(FILES), |ui| {
            for text in ["some", "words"] {
                ui.row(Style::new(), |ui| {
                    ui.text(cell.cq_font_size(16, FONT_PX), text);
                    ui.text(cell, "x");
                });
            }
        });
    });
    for width in [700, 450, 300] {
        solve_at(&mut solver, width);
        let widths = vec![5 * CHAR_W, CHAR_W];
        assert_eq!(collect_cell_widths(&solver, FILES), [widths.clone(), widths], "{width}");
    }

    let cell = cell.wrap();
    for has_runs in [false, true] {
        let mut solver = LayoutSolver::new();
        let mut ui = solver.begin_host_frame(0);
        ui.container(Style::new().cq_track(300, 600), |ui| {
            ui.aligned_rows(Style::new().w(10 * CHAR_W as u16), |ui| {
                ui.row(Style::new(), |ui| {
                    ui.row(Style::new(), |ui| {
                        let label = cell.cq_font_size(16, FONT_PX).id(INNER);
                        if has_runs {
                            ui.paragraph(label, |ui| {
                                let run = cell.cq_font_size(16, FONT_PX);
                                ui.text(run, "alpha ");
                                ui.text(run, "beta");
                            });
                        } else {
                            ui.text(label, "alpha beta");
                        }
                        ui.text(cell.id(NOTE), "gamma delta");
                    });
                });
            });
        });
        for width in [700, 450, 300, 700] {
            solve_at(&mut solver, width);
            let [label_w, note_w] = [INNER, NOTE].map(|id| find_rect(&solver, id).w);
            let font_px = match width {
                300 if !has_runs => 16,
                450 if !has_runs => 24,
                _ => FONT_PX,
            };
            let least_w = measure_text("alpha", font_px)[1];
            assert!(i64::from(label_w) >= least_w, "{width}: {label_w} for {least_w}");
            assert!(note_w >= 5 * CHAR_W, "{width}: {note_w}");
            assert_eq!(label_w + note_w, 10 * CHAR_W, "{width}");
        }
    }
}

// Catches an optional element inside a cell hiding for an outer row, shifting a column when hidden, or taking the word
// width of the label beside it.
#[test]
fn an_optional_inside_a_cell_hides_there_and_keeps_the_columns_and_the_words() {
    let mut solver = LayoutSolver::new();
    let cell = Style::new().font_size(FONT_PX);
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new(), |ui| {
        ui.row(Style::new(), |ui| {
            ui.aligned_rows(Style::new().id(FILES), |ui| {
                ui.row(Style::new(), |ui| {
                    ui.container(Style::new().row(), |ui| {
                        ui.text(cell.wrap(), "some words");
                        ui.element(Style::new().w(60).h(4).optional().id(EXTRA));
                    });
                    ui.text(cell, "size");
                });
            });
            ui.element(Style::new().w(100).h(9));
        });
    });
    let first_w = 10 * CHAR_W + 60;
    let full_w = first_w + 4 * CHAR_W + 100;
    solve_at(&mut solver, full_w);
    assert!(!solver.is_hidden_id(EXTRA));
    assert_eq!(collect_cell_widths(&solver, FILES), [[first_w, 4 * CHAR_W]]);
    solve_at(&mut solver, full_w - 7);
    assert!(solver.is_hidden_id(EXTRA));
    assert_eq!(collect_cell_widths(&solver, FILES), [[first_w - 7, 4 * CHAR_W]]);

    let cell = cell.wrap();
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new(), |ui| {
        ui.aligned_rows(Style::new().w(10 * CHAR_W as u16), |ui| {
            ui.row(Style::new(), |ui| {
                ui.row(Style::new().w(10 * CHAR_W as u16), |ui| {
                    ui.row(Style::new(), |ui| {
                        ui.text(cell.expand_w().id(INNER), "alpha");
                        ui.element(Style::new().w(40).h(4).optional().id(EXTRA));
                    });
                    ui.text(cell.id(NOTE), "gamma delta beta");
                });
            });
        });
    });
    solve_at(&mut solver, 800);
    assert!(solver.is_hidden_id(EXTRA));
    let widths = [INNER, NOTE].map(|id| find_rect(&solver, id).w);
    assert_eq!(widths, [5 * CHAR_W; 2]);
}

// Catches guest-frame tables diverging from the host sink, restoring altered flags, or losing tables on re-marking.
#[test]
fn guest_tables_match_the_host_sink_and_restore_written_flags() {
    let mut random = SplitMix64::new(0x51A7_0000_0104);
    let mut arena = TestArena::with_rodata_size(64 * 1024);
    let [mut host, mut guest] = [LayoutSolver::new(), LayoutSolver::new()];
    for case in 0..500 {
        write_table(&mut host, &generate_table(&mut random, 2));
        let mut elements = host.elements().to_vec();
        let texts = arena.layout.rodata_offset;
        for element in &mut elements {
            element.layout_flags &= !LAYOUT_HOST_SIZED;
            element.ext_index += if element.ext_index > 0 { 3 } else { 0 };
            element.text_offset += if element.text_len > 0 { texts } else { 0 };
        }
        arena.write_bytes(texts, host.frame.text_scratch.as_bytes());
        // Prepending one record ensures a non-empty ext table and shifts every subsequent record index by 3.
        let words = [&[EXT_CQ_TRACK, 1 | 2 << 16, 0][..], &host.frame.ext_words].concat();
        let table_bytes = arena.write_ext_table(&words);
        assert_eq!(arena.capture(&mut guest, &elements, table_bytes), Ok(()), "case {case}");
        let painted = solve_at(&mut guest, 500);
        assert!(painted == solve_at(&mut host, 500), "case {case}");
        assert_eq!(collect_rects(&guest), collect_rects(&host), "case {case}");
        for (index, written) in elements.iter().enumerate() {
            let shown = guest.restore_written_element(index).layout_flags & !LAYOUT_HOST_SIZED;
            assert_eq!(shown, written.layout_flags, "case {case}, element {index}");
        }
    }
}

fn generate_hostile_frame(random: &mut SplitMix64) -> Vec<UiElement> {
    let flag_odds = [
        (LAYOUT_EXPAND_W, 200),
        (LAYOUT_TEXT_WRAP, 300),
        (LAYOUT_EXPAND_H, 60),
        (LAYOUT_WIDTH_PERMILLE, 60),
        (LAYOUT_SCROLL_X, 40),
        (LAYOUT_SCROLL_Y, 20),
        (PLACEMENT_OVERLAY << PLACEMENT_SHIFT, 50),
        (PLACEMENT_STICKY_Y << PLACEMENT_SHIFT, 20),
        (1 << CROSS_ALIGN_SHIFT, 80),
    ];
    let count = 2 + random.below(60) as u32;
    let mut elements = vec![build_column_root()];
    for index in 1..count {
        let mut layout_flags = match random.below(10) {
            0..3 => CONTAINER_TABLE,
            3..7 => CONTAINER_ROW,
            draw => draw as u32 - 5,
        };
        for (flag, odds) in flag_odds {
            layout_flags |= if random.below(1_000) < odds { flag } else { 0 };
        }
        let length = |random: &mut SplitMix64| match random.below(8) {
            0..4 => 0,
            4 => u16::MAX,
            _ => random.below(300) as u16,
        };
        let is_leaf = container_mode(layout_flags) != CONTAINER_TABLE && random.chance(40);
        elements.push(UiElement {
            id: u64::from(index),
            parent_index: if random.chance(50) {
                index - 1
            } else {
                random.below(index.into()) as u32
            },
            layout_flags,
            width: length(random),
            height: length(random),
            text_len: if is_leaf { random.below(40) as u32 } else { 0 },
            font_size: random.below(30) as u16,
            ..UiElement::default()
        });
    }
    elements
}

// Catches panics on malformed or extreme tables of arbitrary shape and size at any viewport width.
#[test]
fn hostile_tables_solve_without_panicking() {
    const TEXT: &[u8] = b"words of a hostile table\n and one more";
    let mut random = SplitMix64::new(0x51A7_0000_0105);
    let mut arena = TestArena::new();
    let rodata = arena.layout.rodata_offset;
    arena.write_bytes(rodata, &TEXT.repeat(2));
    let mut solver = LayoutSolver::new();
    let mut solved = 0;
    for _ in 0..HOSTILE_FRAMES {
        let mut elements = generate_hostile_frame(&mut random);
        for element in elements.iter_mut().filter(|element| element.text_len > 0) {
            element.text_offset = rodata;
        }
        if arena.capture(&mut solver, &elements, 0).is_err() {
            continue;
        }
        solved += usize::from(!solver.frame.tables.list.is_empty());
        for _ in 0..3 {
            solver.set_scale(1_000 + 250 * random.below(3) as u16);
            let width = [0, 1, random.below(2_000) as i32, 100_000][random.below(4) as usize];
            solve_in(
                &mut solver,
                width,
                &ScrollStates::with_offset(1, VERTICAL, random.below(90) as i32),
            );
        }
    }
    assert!(solved > HOSTILE_FRAMES / 3, "{solved}");
}

// Catches quadratic walks across columns per cell, tables per row, or nested table chains.
#[test]
fn a_long_row_deep_tables_and_many_tables_solve_in_one_walk() {
    let mut solver = LayoutSolver::new();
    let cell = Style::new().font_size(8);
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new(), |ui| {
        ui.aligned_rows(Style::new().w(900).id(FILES), |ui| {
            for _ in 0..2 {
                ui.row(Style::new(), |ui| {
                    for at in 0..LONG_ROW_CELLS {
                        ui.text(cell.wrap().when(at % 2 == 0, Style::expand_w), "a word");
                    }
                });
            }
            for _ in 0..SHORT_ROWS {
                ui.row(Style::new(), |ui| ui.text(cell, "a"));
            }
        });
    });
    solve_at(&mut solver, 1_000);
    let row = collect_children(&solver, find_element(&solver, FILES))[0];
    let word_w = (4 * advance_of(8) + 63) >> 6;
    assert_eq!(i64::from(solver.node_rect(row + 1).w), word_w);

    let mut elements = vec![build_column_root()];
    for at in 0..DEEP_TABLES {
        let layout_flags = if at % 2 == 0 { CONTAINER_TABLE } else { CONTAINER_ROW };
        elements.push(UiElement {
            parent_index: at,
            layout_flags,
            ..UiElement::default()
        });
    }
    let mut arena = TestArena::new();
    assert_eq!(arena.capture(&mut solver, &elements, 0), Ok(()));
    solve_at(&mut solver, 1_000);
    assert_eq!(solver.node_rect(1).w, 0);

    for at in 1..elements.len() as u32 {
        elements[at as usize].parent_index = if at % 2 == 1 { 0 } else { at - 1 };
    }
    assert_eq!(arena.capture(&mut solver, &elements, 0), Ok(()));
    solve_at(&mut solver, 1_000);
    assert_eq!(solver.frame.tables.list.len(), DEEP_TABLES as usize / 2);
}

// Catches overlays or leaves counted as rows or cells, empty tables, and table-only frames keeping paragraph marks.
#[test]
fn overlays_and_leaves_hold_no_column() {
    let mut arena = TestArena::new();
    let overlay = PLACEMENT_OVERLAY << PLACEMENT_SHIFT;
    let element = |parent_index: u32, layout_flags: u32, width: u16| UiElement {
        parent_index,
        layout_flags,
        width,
        height: 10,
        ..UiElement::default()
    };
    let elements = [
        build_column_root(),
        element(0, CONTAINER_TABLE, 0),
        element(1, CONTAINER_ROW | overlay, 300),
        element(1, CONTAINER_ROW | PIXELS_LEAF, 0),
        element(1, CONTAINER_ROW, 0),
        element(4, overlay, 200),
        element(4, 0, 30),
        element(4, 0, 40),
    ];
    let mut solver = LayoutSolver::new();
    assert_eq!(arena.capture(&mut solver, &elements, 0), Ok(()));
    solve_at(&mut solver, 500);
    let widths = [1, 3, 4, 5, 6, 7].map(|index| solver.node_rect(index).w);
    assert_eq!(widths, [70, 0, 70, 200, 30, 40]);
    assert!(solver.frame.inline_kinds.is_empty());
    let empty = [build_column_root(), element(0, CONTAINER_TABLE, 0)];
    assert_eq!(arena.capture(&mut solver, &empty, 0), Ok(()));
    solve_at(&mut solver, 500);
    assert_eq!(solver.node_rect(1).w, 0);
}

// Catches a column that moves in the pasted text after an empty cell, a separator that adds a line, a cell that spreads
// over two lines, and a selection inside one cell that loses its line breaks.
#[test]
fn a_copied_table_keeps_its_rows_and_columns() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    let text = Style::new().font_size(8);
    ui.container(Style::new(), |ui| {
        ui.table(Style::new(), |ui| {
            ui.text(text, "caption");
            ui.header_row(Style::new(), |ui| {
                for head in ["", "Jan", "Feb"] {
                    ui.text(text, head);
                }
            });
            ui.separator();
            ui.row(Style::new(), |ui| {
                ui.paragraph(text, |ui| {
                    ui.text(text, "Sa");
                    ui.text(text, "les\nnet");
                });
                ui.element(Style::new().w(5).h(5));
                ui.container(Style::new(), |ui| {
                    ui.text(text, "one");
                    ui.text(text, "two");
                });
            });
            ui.text(text, "a\ngroup");
            ui.row(Style::new(), |ui| ui.text(text, "short"));
            ui.row(Style::new(), |ui| {
                ui.text(text, "a\r\nb");
                ui.aligned_rows(Style::new(), |ui| {
                    for value in ["x", "y"] {
                        ui.row(Style::new(), |ui| ui.text(text, value));
                    }
                });
                ui.element(Style::new().w(5).h(5));
            });
        });
        ui.text(text, "after");
    });
    solve_at(&mut solver, 800);
    let find = |text: &str| (0..).find(|&index| solver.element_text(index) == text).unwrap();
    let copy = |from: usize, to: usize| {
        let [anchor, focus] = [(from, 0), (to, usize::MAX)].map(|(element_index, byte_offset)| TextPos {
            element_index,
            byte_offset,
        });
        let element_count = solver.elements().len();
        solver.collect_selected_text(TextSelection {
            anchor,
            focus,
            element_count,
        })
    };
    let last = solver.elements().len() - 1;
    let whole = "caption\n\tJan\tFeb\nSales net\t\tone two\na\ngroup\nshort\na b\tx y\nafter";
    assert_eq!(copy(0, last).as_deref(), Some(whole));
    let first_row = find("caption") + 1;
    assert_eq!(copy(first_row, find("Feb")).as_deref(), Some("\tJan\tFeb"));
    assert_eq!(copy(find("Feb"), find("Sa")).as_deref(), Some("Feb\nSa"));
    let from_a_cell = copy(find("les\nnet"), find("one"));
    assert_eq!(from_a_cell.as_deref(), Some("les net\t\tone"));
    assert_eq!(copy(find("Sa"), find("les\nnet")).as_deref(), Some("Sales\nnet"));
    assert_eq!(copy(find("x"), find("y")).as_deref(), Some("x\ny"));
}
