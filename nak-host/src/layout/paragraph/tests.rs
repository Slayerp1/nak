use std::ops::{ControlFlow, Range};

use super::*;
use crate::layout::tests::{PRIMITIVE_CAPACITY, TestArena, build_column_root, find_element};
use crate::layout::{
    DeterministicAtlas, DeterministicFonts, LAYOUT_HOST_SIZED, NodeRect, PIXELS_LEAF, TextPos, TextSelection,
    for_each_text_line,
};
use crate::scroll::{ScrollStates, VERTICAL};
use crate::sim_world::SplitMix64;
use nak_abi::element::{
    ALIGN_CENTER, ALIGN_END, ALIGN_SPACE_BETWEEN, LAYOUT_OPTIONAL, LAYOUT_SCROLL_X, LAYOUT_SCROLL_Y, MAIN_ALIGN_SHIFT,
    PLACEMENT_OVERLAY, PLACEMENT_SHIFT, PLACEMENT_STICKY_Y, PLACEMENT_TOP_LAYER,
};
use nak_ui::{Ext, Style, Ui, id};

const PAGE: u64 = id("page");
const PARAGRAPH: u64 = id("paragraph");
const LINK: u64 = id("link");
const BADGE: u64 = id("badge");
const PICTURE: u64 = id("picture");
const LABEL: u64 = id("label");
const PARAGRAPH_INDEX: usize = 1;
const RANDOM_PARAGRAPHS: usize = 4_000;
const RANDOM_TREES: usize = 2_000;
const RANDOM_WINDOWS: usize = 2_000;
const RANDOM_GUEST_FRAMES: usize = 500;
const HOSTILE_FRAMES: usize = 3_000;
const VIEW_H: i32 = 300;
const WHOLE_VIEW: i32 = 60_000;
const CODE_BG: u32 = 0x3132_44FF;
const TEXT_COLOR: u32 = 0xCDD6_F4FF;
const BORDER_COLOR: u32 = 0x89B4_FAFF;

type HostUi<'a> = Ui<&'a mut LayoutSolver>;

// Parts of a generated paragraph tree. Padding follows the order of `UiElement`, top, right, bottom and left.
#[derive(Clone, Debug)]
enum Part {
    Flow(Flow),
    Box { w: u16, h: u16, text: Option<[u16; 2]> },
}

#[rustfmt::skip]
#[derive(Clone, Debug)]
struct Flow {
    font_px : u16,
    pads    : [u16; 4],
    radius  : u16,
    border  : u8,
    shadow  : u8,
    text    : String,
    parts   : Vec<Part>,
}

#[rustfmt::skip]
#[derive(Clone, Debug)]
struct RandomParagraph {
    width    : u16,
    height   : u16,
    align    : u32,
    gap      : u16,
    line_gap : Option<u16>,
    flow     : Flow,
}

#[derive(Copy, Clone, Debug, PartialEq)]
enum ItemKind {
    Word,
    Space,
    NewLine,
    // Empty run marker, or the start of text immediately after `\n`.
    Mark,
}

// One character or inline box in flattened paragraph order.
#[rustfmt::skip]
#[derive(Copy, Clone, Debug)]
struct Item {
    node    : usize,
    byte    : usize,
    len     : usize,
    kind    : ItemKind,
    advance : i64,
}

// Node metadata for the reference model (root at 0). `extent` is the ascent and descent contributed to lines,
// `own_extent` is the node's own font or box extent, and `overhang` is the split-edge paint overhang.
#[rustfmt::skip]
#[derive(Clone, Debug)]
struct PlainNode {
    parent     : usize,
    pads       : [i32; 4],
    size       : Option<[i32; 2]>,
    names_font : bool,
    overhang   : Option<i32>,
    blur       : i32,
    extent     : [i32; 2],
    own_extent : [i32; 2],
    items      : Range<usize>,
}

#[rustfmt::skip]
#[derive(Clone, Debug, PartialEq)]
struct PlainFragment {
    node  : usize,
    bytes : Range<usize>,
    x     : i32,
    w     : i32,
    phase : u8,
}

#[derive(Clone, Debug, PartialEq)]
struct PlainLine {
    top: i32,
    h: i32,
    baseline: i32,
    fragments: Vec<PlainFragment>,
}

fn font_metrics(font_px: u16) -> [i32; 2] {
    let size = DeterministicAtlas::at(if font_px == 0 { 14 } else { font_px });
    [size.ascent(), size.line_height() - size.ascent()]
}

fn advance_of(font_px: u16) -> i64 {
    let px = if font_px == 0 { 14 } else { font_px };
    DeterministicAtlas::at(px).measure_advance_26_6('a').into()
}

fn generate_text(random: &mut SplitMix64, max_len: u64) -> String {
    let len = random.below(max_len);
    (0..len)
        .map(|_| match random.below(24) {
            0..6 => ' ',
            6 => '\n',
            7 => '\u{e9}',
            8 => '\u{6f22}',
            draw => char::from(b'a' + draw as u8 - 9),
        })
        .collect()
}

fn generate_flow(random: &mut SplitMix64, depth: u32) -> Flow {
    let pads = [(); 4].map(|()| if random.chance(25) { random.below(9) as u16 } else { 0 });
    let radius = if random.chance(20) { random.below(12) as u16 } else { 0 };
    let border = if random.chance(20) { random.below(4) as u8 } else { 0 };
    let shadow = if random.chance(15) {
        1 + random.below(12) as u8
    } else {
        0
    };
    let font_px = if random.chance(25) {
        0
    } else {
        8 + random.below(17) as u16
    };
    let text = generate_text(random, 24);
    let part_count = if depth == 0 { 0 } else { random.below(5) };
    let parts = (0..part_count)
        .map(|_| {
            if random.below(5) == 0 {
                Part::Box {
                    w: 1 + random.below(60) as u16,
                    h: 1 + random.below(40) as u16,
                    text: (random.below(2) == 0).then(|| [8 + random.below(17) as u16, random.below(6) as u16]),
                }
            } else {
                Part::Flow(generate_flow(random, depth - 1))
            }
        })
        .collect();
    Flow {
        font_px,
        pads,
        radius,
        border,
        shadow,
        text,
        parts,
    }
}

fn generate_paragraph(random: &mut SplitMix64) -> RandomParagraph {
    RandomParagraph {
        width: 1 + random.below(200) as u16,
        height: if random.chance(15) {
            1 + random.below(200) as u16
        } else {
            0
        },
        align: random.below(3) as u32,
        gap: random.below(6) as u16,
        line_gap: random.chance(25).then(|| random.below(9) as u16),
        flow: generate_flow(random, 3),
    }
}

fn flow_style(flow: &Flow) -> Style {
    let Flow {
        font_px,
        pads,
        radius,
        border,
        shadow,
        ..
    } = *flow;
    let [top, right, bottom, left] = pads;
    let style = Style::new().font_size(font_px).pad_left(left).pad_right(right);
    let style = style
        .pad_top(top)
        .pad_bottom(bottom)
        .text_color(TEXT_COLOR)
        .shadow(shadow);
    let style = style.when(pads != [0; 4] || radius > 0, |style| {
        style.bg(CODE_BG).radius(radius).underline()
    });
    style.when(border > 0, |style| style.border(BORDER_COLOR, border))
}

fn write_parts(ui: &mut HostUi<'_>, parts: &[Part]) {
    for part in parts {
        match part {
            Part::Flow(flow) => write_flow(ui, flow_style(flow).into(), flow),
            Part::Box { w, h, text: None } => ui.element(Style::new().w(*w).h(*h)),
            Part::Box {
                w,
                h,
                text: Some([font_px, pad_top]),
            } => ui.text(
                Style::new()
                    .w(*w)
                    .h(*h)
                    .font_size(*font_px)
                    .pad_top(*pad_top)
                    .text_color(BORDER_COLOR),
                "x",
            ),
        }
    }
}

// Emits a paragraph node carrying both its own text and inline children.
fn write_flow(ui: &mut HostUi<'_>, style: Style<Ext>, flow: &Flow) {
    ui.paragraph(style, |ui| write_parts(ui, &flow.parts));
    let index = ui.element_count() as usize;
    let written = count_elements(&flow.parts);
    let solver = ui.sink_mut(());
    let holder = index - written - 1;
    let start = solver.frame.text_scratch.len();
    solver.frame.text_scratch.push_str(&flow.text);
    let element = &mut solver.frame.elements[holder].0;
    element.text_offset = start as u32;
    element.text_len = flow.text.len() as u32;
    solver.frame.snap_text_offsets[holder] = start as u32;
}

fn count_elements(parts: &[Part]) -> usize {
    parts.iter().map(count_part_elements).sum()
}

fn count_part_elements(part: &Part) -> usize {
    match part {
        Part::Flow(flow) => 1 + count_elements(&flow.parts),
        Part::Box { .. } => 1,
    }
}

// Copy vertical padding onto the paragraph root so its content width stays equal to `width`.
fn paragraph_style(paragraph: &RandomParagraph) -> Style<Ext> {
    let [top, _, bottom, _] = paragraph.flow.pads;
    let style = Style::new()
        .id(PARAGRAPH)
        .font_size(paragraph.flow.font_px)
        .w(paragraph.width)
        .h(paragraph.height)
        .pad_top(top)
        .pad_bottom(bottom)
        .gap(paragraph.gap);
    let style = match paragraph.align {
        0 => style,
        1 => style.center_main(),
        _ => style.end_main(),
    };
    match paragraph.line_gap {
        Some(line_gap) => style.line_gap(line_gap),
        None => style.into(),
    }
}

fn write_random_paragraph(solver: &mut LayoutSolver, paragraph: &RandomParagraph) {
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().scroll_y().id(PAGE), |ui| {
        write_flow(ui, paragraph_style(paragraph), &paragraph.flow)
    });
}

fn solve_at(solver: &mut LayoutSolver, width: i32, scroll_y: i32) -> Vec<GpuPrimitive> {
    solve_in(solver, [width, VIEW_H], scroll_y)
}

fn solve_in(solver: &mut LayoutSolver, [width, height]: [i32; 2], scroll_y: i32) -> Vec<GpuPrimitive> {
    let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
    let solved = solver.solve(
        ClipRect::from_viewport(0, 0, width, height),
        &ScrollStates::with_offset(PAGE, VERTICAL, scroll_y),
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

// Reference layout for one paragraph, computing each line directly from the flattened item list.
struct Reference {
    items: Vec<Item>,
    nodes: Vec<PlainNode>,
    lines: Vec<PlainLine>,
}

struct Cut {
    end: usize,
    next: usize,
}

impl Reference {
    fn new(paragraph: &RandomParagraph) -> Self {
        let mut reference = Self {
            items: Vec::new(),
            nodes: Vec::new(),
            lines: Vec::new(),
        };
        reference.add_flow(&paragraph.flow, 0, [i32::MIN; 2]);
        reference.break_lines(i64::from(paragraph.width) * 64);
        let mut next_top = 0;
        for line in &mut reference.lines {
            line.top = next_top;
            line.baseline += next_top;
            next_top += line.h + i32::from(paragraph.line_gap.unwrap_or(paragraph.gap));
        }
        reference.place_lines(paragraph);
        reference
    }

    fn add_flow(&mut self, flow: &Flow, parent: usize, above: [i32; 2]) {
        let index = self.nodes.len();
        let own_extent = font_metrics(flow.font_px);
        let named = if flow.font_px == 0 {
            above
        } else {
            merge_extents(above, own_extent)
        };
        let first = self.items.len();
        self.nodes.push(PlainNode {
            parent,
            pads: if index == 0 { [0; 4] } else { flow.pads.map(i32::from) },
            size: None,
            names_font: flow.font_px != 0,
            overhang: (index > 0 && (flow.pads != [0; 4] || flow.radius > 0 || flow.border > 0 || flow.shadow > 0))
                .then(|| i32::from(flow.radius.max(flow.border.max(flow.shadow).into()))),
            blur: flow.shadow.into(),
            extent: merge_extents(named, own_extent),
            own_extent,
            items: 0..0,
        });
        let mut push = |byte: usize, len: usize, kind: ItemKind, advance: i64| {
            self.items.push(Item {
                node: index,
                byte,
                len,
                kind,
                advance,
            });
        };
        if flow.text.is_empty() && flow.parts.is_empty() && index > 0 {
            push(0, 0, ItemKind::Mark, 0);
        }
        for (byte, ch) in flow.text.char_indices() {
            match ch {
                '\n' => {
                    push(byte, 1, ItemKind::NewLine, 0);
                    push(byte + 1, 0, ItemKind::Mark, 0);
                }
                ' ' => push(byte, 1, ItemKind::Space, advance_of(flow.font_px)),
                _ => push(byte, ch.len_utf8(), ItemKind::Word, advance_of(flow.font_px)),
            }
        }
        for part in &flow.parts {
            match part {
                Part::Flow(flow) => self.add_flow(flow, index, named),
                Part::Box { w, h, text } => {
                    let [w, h] = [*w, *h].map(i32::from);
                    let baseline = text.map_or(h, |[font_px, pad_top]| i32::from(pad_top) + font_metrics(font_px)[0]);
                    let own_extent = [baseline, h - baseline];
                    self.items.push(Item {
                        node: self.nodes.len(),
                        byte: 0,
                        len: 0,
                        kind: ItemKind::Word,
                        advance: i64::from(w) * 64,
                    });
                    self.nodes.push(PlainNode {
                        parent: index,
                        pads: [0; 4],
                        size: Some([w, h]),
                        names_font: false,
                        overhang: None,
                        blur: 0,
                        extent: merge_extents(named, own_extent),
                        own_extent,
                        items: self.items.len() - 1..self.items.len(),
                    });
                }
            }
        }
        self.nodes[index].items = first..self.items.len();
    }

    // The node and the runs and groups around it, without the paragraph.
    fn around(&self, node: usize) -> impl Iterator<Item = usize> {
        std::iter::successors(Some(node), |&at| Some(self.nodes[at].parent)).take_while(|&at| at != 0)
    }

    // Line width covering `items`, including left padding of nodes starting here and right padding of nodes ending at
    // or before `closed`.
    fn measure_line(&self, items: Range<usize>, closed: usize, is_placed: &[bool]) -> i64 {
        let advances: i64 = self.items[items.clone()].iter().map(|item| item.advance).sum();
        let pads: i32 = (self.nodes.iter().enumerate())
            .filter(|(_, node)| {
                let shared = node.items.start.max(items.start)..node.items.end.min(items.end);
                (self.items.get(shared).unwrap_or_default()).iter().any(is_drawn)
            })
            .map(|(index, node)| {
                let left = if is_placed[index] { 0 } else { node.pads[3] };
                left + if node.items.end <= closed { node.pads[1] } else { 0 }
            })
            .sum();
        advances + i64::from(pads) * 64
    }

    fn find_cut(&self, start: usize, limit: i64, is_placed: &[bool]) -> Cut {
        let mut spaces: Option<Range<usize>> = None;
        // The first space past the edge, used as the line end when no later word breaks the line
        let mut first_overflow_space = None;
        for (at, item) in self.items.iter().enumerate().skip(start) {
            let cut_at_spaces = |spaces: Range<usize>| Cut {
                end: spaces.start,
                next: spaces.end,
            };
            let has_unit = self.items[start..at].iter().any(is_drawn);
            let is_past_edge = is_drawn(item) && self.measure_line(start..at + 1, at, is_placed) > limit;
            if is_past_edge && has_unit && item.kind == ItemKind::Word {
                return spaces.map_or(Cut { end: at, next: at }, cut_at_spaces);
            }
            match item.kind {
                ItemKind::NewLine => {
                    return Cut {
                        end: first_overflow_space.unwrap_or(at),
                        next: at + 1,
                    };
                }
                ItemKind::Space => {
                    if is_past_edge {
                        first_overflow_space = first_overflow_space.or(Some(at));
                    }
                    let is_joined = |spaces: &Range<usize>| {
                        (self.items[spaces.end..at].iter()).all(|item| item.kind != ItemKind::Word)
                    };
                    let first = spaces.filter(is_joined).map_or(at, |spaces| spaces.start);
                    spaces = Some(first..at + 1);
                }
                ItemKind::Word | ItemKind::Mark => {}
            }
            let [open, closed] = [at, at + 1].map(|closed| self.measure_line(start..at + 1, closed, is_placed));
            if let Some(spaces) = &spaces
                && closed > open.max(limit)
                && (self.items[spaces.end..=at].iter()).any(|item| item.kind == ItemKind::Word)
            {
                return cut_at_spaces(spaces.clone());
            }
        }
        Cut {
            end: first_overflow_space.unwrap_or(self.items.len()),
            next: self.items.len(),
        }
    }

    fn break_lines(&mut self, limit: i64) {
        let mut is_placed = vec![false; self.nodes.len()];
        let mut start = 0;
        let mut has_more = !self.items.is_empty();
        while has_more {
            let cut = self.find_cut(start, limit, &is_placed);
            let mut pen = 0;
            let mut end_pen = 0;
            let mut fragments: Vec<PlainFragment> = Vec::new();
            for item in self.items[start..cut.end].iter().filter(|item| is_drawn(item)) {
                end_pen = pen + item.advance;
                match fragments.last_mut().filter(|fragment| fragment.node == item.node) {
                    Some(fragment) => {
                        fragment.bytes.end = item.byte + item.len;
                        fragment.w = (end_pen >> 6) as i32 - fragment.x;
                    }
                    None => fragments.push(PlainFragment {
                        node: item.node,
                        bytes: item.byte..item.byte + item.len,
                        x: (pen >> 6) as i32,
                        w: ((end_pen >> 6) - (pen >> 6)) as i32,
                        phase: (pen & 63) as u8,
                    }),
                }
                pen = end_pen;
            }
            let last = &self.items[cut.end.min(self.items.len() - 1)];
            match fragments.last_mut() {
                Some(fragment) if self.nodes[fragment.node].size.is_none() => {
                    fragment.w += i32::from(end_pen % 64 != 0);
                }
                Some(_) => {}
                // A blank line belongs to the run that closes it, and the last line has no run without a character
                None if cut.next < self.items.len() => {
                    let byte = self.items[start..].iter().find(|item| item.node == last.node);
                    let byte = byte.map_or(last.byte, |item| item.byte);
                    fragments.push(PlainFragment {
                        node: last.node,
                        bytes: byte..byte,
                        x: 0,
                        w: 0,
                        phase: 0,
                    });
                }
                None => {}
            }
            let extents = fragments.iter().map(|fragment| self.nodes[fragment.node].extent);
            let [ascent, descent] = extents.reduce(merge_extents).unwrap_or(self.nodes[last.node].extent);
            for fragment in &fragments {
                for node in self.around(fragment.node) {
                    is_placed[node] = true;
                }
            }
            self.lines.push(PlainLine {
                top: 0,
                h: ascent + descent,
                baseline: ascent,
                fragments,
            });
            has_more = cut.next < self.items.len();
            start = cut.next;
        }
    }

    // The first and the last fragment of a node, counted over all lines.
    fn find_edges(&self, node: usize) -> [usize; 2] {
        let holds = |fragment: &PlainFragment| self.around(fragment.node).any(|at| at == node);
        let mut fragments = self.lines.iter().flat_map(|line| &line.fragments);
        let first = fragments.position(holds).unwrap_or(usize::MAX);
        let count = self
            .lines
            .iter()
            .flat_map(|line| &line.fragments)
            .filter(|fragment| holds(fragment))
            .count();
        [first, first.saturating_add(count) - 1]
    }

    // Left and right padding of `outermost` and the nodes in it that start or end at the fragment `at` of `node`.
    fn sum_edge_pads(&self, edges: &[[usize; 2]], at: usize, node: usize, outermost: usize) -> [i32; 2] {
        (self.around(node).filter(|&holder| holder >= outermost)).fold([0; 2], |[left, right], holder| {
            let [first, last] = edges[holder];
            let [_, pad_right, _, pad_left] = self.nodes[holder].pads;
            [
                left + if first == at { pad_left } else { 0 },
                right + if last == at { pad_right } else { 0 },
            ]
        })
    }

    fn place_lines(&mut self, paragraph: &RandomParagraph) {
        let edges: Vec<[usize; 2]> = (0..self.nodes.len()).map(|node| self.find_edges(node)).collect();
        let mut lines = std::mem::take(&mut self.lines);
        let mut at = 0;
        for line in &mut lines {
            let mut pad = 0;
            let mut line_w = 0;
            for fragment in &mut line.fragments {
                let [left, right] = self.sum_edge_pads(&edges, at, fragment.node, 0);
                fragment.x += pad + left;
                pad += left + right;
                line_w = fragment.x + fragment.w + right;
                at += 1;
            }
            let shift = (i32::from(paragraph.width) - line_w).max(0) * paragraph.align as i32 / 2;
            line.fragments.iter_mut().for_each(|fragment| fragment.x += shift);
        }
        self.lines = lines;
    }

    // A line that ends with a box on a fraction of a pixel takes the whole pixel.
    fn measure_widest_line(&self) -> u16 {
        let edges: Vec<[usize; 2]> = (0..self.nodes.len()).map(|node| self.find_edges(node)).collect();
        let fragments = self.lines.iter().flat_map(|line| &line.fragments).enumerate();
        fragments
            .map(|(at, fragment)| {
                let right = self.sum_edge_pads(&edges, at, fragment.node, 0)[1];
                let is_cut_box = self.nodes[fragment.node].size.is_some() && fragment.phase != 0;
                fragment.x + fragment.w + right + i32::from(is_cut_box)
            })
            .max()
            .unwrap_or(0) as u16
    }

    // The box of every node but the paragraph from the corner of its content, 0 by 0 for one that is on no line.
    fn find_rects(&self) -> Vec<Option<[i32; 4]>> {
        let edges: Vec<[usize; 2]> = (0..self.nodes.len()).map(|node| self.find_edges(node)).collect();
        let fragments: Vec<(&PlainLine, &PlainFragment)> = (self.lines.iter())
            .flat_map(|line| line.fragments.iter().map(move |fragment| (line, fragment)))
            .collect();
        (1..self.nodes.len())
            .map(|index| {
                let node = &self.nodes[index];
                let [pad_top, _, pad_bottom, _] = node.pads;
                let [first, last] = edges[index];
                let on_lines = fragments.get(first..=last)?;
                if let Some([w, h]) = node.size {
                    let (line, fragment) = on_lines[0];
                    return Some([fragment.x, line.baseline - node.own_extent[0], w, h]);
                }
                let sides = on_lines.iter().zip(first..).map(|((_, fragment), at)| {
                    let [left, right] = self.sum_edge_pads(&edges, at, fragment.node, index);
                    [fragment.x - left, fragment.x + fragment.w + right]
                });
                let [min_x, max_x] = sides.reduce(|one, two| [one[0].min(two[0]), one[1].max(two[1])])?;
                let y = on_lines[0].0.top - pad_top;
                let bottom = on_lines[on_lines.len() - 1].0;
                Some([min_x, y, max_x - min_x, bottom.top + bottom.h + pad_bottom - y])
            })
            .collect()
    }
}

// The painted box and the clip of every run and group on every line, each as its left, top, right and bottom side, for a
// paragraph whose box is `shown` in a View that cuts none of it. `content_top` is the top of its first line.
fn find_painted_boxes(reference: &Reference, shown: [i32; 4], content_top: i32, view: [i32; 2]) -> Vec<[[i32; 4]; 2]> {
    let [root_x, root_y, root_w, root_h] = shown;
    let edges: Vec<[usize; 2]> = (0..reference.nodes.len())
        .map(|node| reference.find_edges(node))
        .collect();
    let mut boxes = Vec::new();
    for (index, node) in reference.nodes.iter().enumerate() {
        let Some(overhang) = node.overhang else {
            continue;
        };
        let [first, last] = edges[index];
        let mut at = 0;
        for line in &reference.lines {
            let on_line: Vec<(usize, &PlainFragment)> = (at..)
                .zip(&line.fragments)
                .filter(|(at, _)| (first..=last).contains(at))
                .collect();
            at += line.fragments.len();
            let top = content_top + line.top;
            let ([(start, left), ..], [.., (end, right)]) = (&on_line[..], &on_line[..]) else {
                continue;
            };
            if top >= root_y + root_h {
                continue;
            }
            let min_x = root_x + left.x - reference.sum_edge_pads(&edges, *start, left.node, index)[0];
            let max_x = root_x + right.x + right.w + reference.sum_edge_pads(&edges, *end, right.node, index)[1];
            let [ascent, descent] = if node.names_font {
                node.own_extent
            } else {
                (on_line
                    .iter()
                    .map(|(_, fragment)| reference.nodes[fragment.node].own_extent))
                .reduce(merge_extents)
                .unwrap()
            };
            let baseline = content_top + line.baseline;
            let [is_first, is_last] = [*start == first, *end == last];
            let is_cut = top + line.h > root_y + root_h;
            let rect = [
                if is_first { min_x } else { min_x - overhang },
                baseline - ascent - node.pads[0],
                if is_last { max_x } else { max_x + overhang },
                baseline + descent + node.pads[2],
            ];
            let clip = [
                if is_first { root_x } else { root_x.max(min_x) },
                0,
                if is_last {
                    root_x + root_w
                } else {
                    (root_x + root_w).min(max_x)
                },
                if is_cut { root_y + root_h } else { view[1] },
            ];
            let is_shown = (0..2).all(|axis| {
                (rect[axis] - node.blur).max(clip[axis]) < (rect[axis + 2] + node.blur).min(clip[axis + 2])
            });
            if is_shown && min_x < max_x {
                boxes.push([rect, clip]);
            }
        }
    }
    boxes
}

fn unpack_clip(prim: &GpuPrimitive) -> [i32; 4] {
    let [min, max] = [prim.clip_min_xy, prim.clip_max_xy].map(|xy| [xy & 0xFFFF, xy >> 16].map(|side| side as i32));
    [min[0], min[1], max[0], max[1]]
}

fn is_drawn(item: &Item) -> bool {
    matches!(item.kind, ItemKind::Word | ItemKind::Space)
}

fn merge_extents(left: [i32; 2], right: [i32; 2]) -> [i32; 2] {
    [left[0].max(right[0]), left[1].max(right[1])]
}

// Every paragraph adds its lines after those of the paragraphs solved before it, and its last line can have no fragment.
// `root` is the only paragraph of the frame when none of its lines has one.
fn collect_solved_lines(solver: &LayoutSolver, root: usize) -> Vec<PlainLine> {
    let ParagraphLines {
        spans,
        fragments,
        lines,
        ..
    } = &*solver.paragraphs;
    let find_first_line = |root: usize| {
        let span = spans[root];
        (fragments[span.first as usize..span.end as usize].first()).map(|fragment| fragment.line as usize)
    };
    let first = find_first_line(root).unwrap_or(0);
    let end = (0..solver.elements().len())
        .filter(|&index| solver.frame.has_inline_kind(index, PARAGRAPH_ROOT))
        .filter_map(find_first_line)
        .filter(|&line| line > first)
        .min();
    (first..end.unwrap_or(lines.len()))
        .map(|at| PlainLine {
            top: lines[at].top,
            h: lines[at].h,
            baseline: lines[at].baseline,
            fragments: (fragments[spans[root].first as usize..spans[root].end as usize].iter())
                .filter(|fragment| fragment.line as usize == at)
                .map(|fragment| PlainFragment {
                    node: fragment.node as usize,
                    bytes: fragment.start as usize..fragment.end as usize,
                    x: fragment.x,
                    w: fragment.w,
                    phase: fragment.phase,
                })
                .collect(),
        })
        .collect()
}

fn as_xywh(rect: NodeRect) -> [i32; 4] {
    [rect.x, rect.y, rect.w, rect.h]
}

fn rect_of(solver: &LayoutSolver, id: u64) -> [i32; 4] {
    as_xywh(solver.node_rect(find_element(solver, id)))
}

// What the solver shows of a paragraph at (0, 0), as text that names the first difference from `reference`.
fn find_difference(solver: &LayoutSolver, paragraph: &RandomParagraph, reference: &Reference) -> Option<String> {
    let found = collect_solved_lines(solver, PARAGRAPH_INDEX);
    for at in 0..found.len().max(reference.lines.len()) {
        let mut expected = reference.lines.get(at).cloned();
        for fragment in expected.iter_mut().flat_map(|line| &mut line.fragments) {
            fragment.node += PARAGRAPH_INDEX;
        }
        if found.get(at) != expected.as_ref() {
            return Some(format!(
                "line {at}\nfound    {:?}\nexpected {expected:?}",
                found.get(at)
            ));
        }
    }
    let [pad_top, _, pad_bottom, _] = paragraph.flow.pads.map(i32::from);
    let content_h = reference.lines.last().map_or(0, |line| line.top + line.h);
    let height = match paragraph.height {
        0 => content_h + pad_top + pad_bottom,
        height => height.into(),
    };
    let found = as_xywh(solver.node_rect(PARAGRAPH_INDEX));
    let expected = [0, 0, paragraph.width.into(), height];
    if found != expected {
        return Some(format!("the paragraph at {found:?}, expected {expected:?}"));
    }
    for (index, expected) in (PARAGRAPH_INDEX + 1..).zip(reference.find_rects()) {
        let found = as_xywh(solver.node_rect(index));
        let is_same = match expected {
            Some([x, y, w, h]) => found == [x, y + pad_top, w, h],
            None => found[2..] == [0, 0],
        };
        if !is_same {
            return Some(format!("element {index} at {found:?}, expected {expected:?}"));
        }
    }
    None
}

// Catches breaks at run boundaries, words wrapping without their leading runs, trailing spaces keeping width, a run on a
// line where none of its characters is drawn, padding on the wrong line, mismatched baselines or line heights, uneven
// alignment shifts, dropped subpixel phases, boxes of runs and groups that leave out a line, and layout drifting on scroll.
#[test]
fn random_paragraphs_match_reference_line_breaker() {
    let mut random = SplitMix64::new(0x51A7_0000_0001);
    let mut solver = LayoutSolver::new();
    let mut smallest: Option<(usize, String)> = None;
    for case in 0..RANDOM_PARAGRAPHS {
        let paragraph = generate_paragraph(&mut random);
        write_random_paragraph(&mut solver, &paragraph);
        solve_at(&mut solver, 400, 0);
        let reference = Reference::new(&paragraph);
        if let Some(difference) = find_difference(&solver, &paragraph, &reference) {
            let shown = format!("{paragraph:?}");
            if smallest.as_ref().is_none_or(|(smallest, _)| shown.len() < *smallest) {
                smallest = Some((shown.len(), format!("case {case}, {difference}\n{shown}")));
            }
            continue;
        }
        let read_rects = |solver: &LayoutSolver| -> Vec<[i32; 4]> {
            let nodes = PARAGRAPH_INDEX..solver.elements().len();
            nodes.map(|node| as_xywh(solver.node_rect(node))).collect()
        };
        let lines = collect_solved_lines(&solver, PARAGRAPH_INDEX);
        let rects = read_rects(&solver);
        let scroll_y = (rects[0][3] - VIEW_H).clamp(0, 40);
        solve_at(&mut solver, 400, scroll_y);
        assert_eq!(collect_solved_lines(&solver, PARAGRAPH_INDEX), lines, "case {case}");
        let moved: Vec<_> = rects.iter().map(|&[x, y, w, h]| [x, y - scroll_y, w, h]).collect();
        assert_eq!(read_rects(&solver), moved, "case {case}");
    }
    if let Some((_, report)) = smallest {
        panic!("the smallest paragraph that differs is {report}");
    }
}

// Catches a paragraph without a set width that is wider or narrower than its longest line, from the padding of an empty
// run, a run of only `\n`, or a group that closes after one.
#[test]
fn fit_paragraph_is_as_wide_as_the_widest_reference_line() {
    let mut random = SplitMix64::new(0x51A7_0000_0008);
    let mut solver = LayoutSolver::new();
    for case in 0..RANDOM_PARAGRAPHS {
        let mut paragraph = RandomParagraph {
            width: 0,
            align: 0,
            ..generate_paragraph(&mut random)
        };
        write_random_paragraph(&mut solver, &paragraph);
        solve_at(&mut solver, WHOLE_VIEW, 0);
        paragraph.width = WHOLE_VIEW as u16;
        let reference = Reference::new(&paragraph);
        paragraph.width = reference.measure_widest_line();
        let difference = find_difference(&solver, &paragraph, &reference);
        assert!(
            difference.is_none(),
            "case {case}, {}\n{paragraph:?}",
            difference.unwrap_or_default()
        );
    }
}

// Moves primitives by `offset` and cuts their clips to the window, and leaves out those that draw no pixel in it.
fn move_into_window(prims: &[GpuPrimitive], offset: [i32; 2], window: [i32; 2]) -> Vec<GpuPrimitive> {
    (prims.iter())
        .filter_map(|prim| {
            let cut = |packed: u32, axis: usize| {
                let side = (packed >> (16 * axis)) as u16;
                (i32::from(side) + offset[axis]).clamp(0, window[axis])
            };
            let [clip_min, clip_max] =
                [prim.clip_min_xy, prim.clip_max_xy].map(|packed| [0, 1].map(|axis| cut(packed, axis)));
            let pos = [0, 1].map(|axis| prim.pos[axis] + offset[axis] as f32);
            let is_shown = (0..2).all(|axis| {
                let blur = f32::from_bits(prim.shadow_blur);
                let start = (pos[axis] - blur).max(clip_min[axis] as f32);
                start < (pos[axis] + prim.size[axis] + blur).min(clip_max[axis] as f32)
            });
            let pack = |[x, y]: [i32; 2]| x as u32 | (y as u32) << 16;
            is_shown.then(|| GpuPrimitive {
                pos,
                clip_min_xy: pack(clip_min),
                clip_max_xy: pack(clip_max),
                ..*prim
            })
        })
        .collect()
}

// Catches glyphs clipped at fragment edges, vertical padding clipped at the paragraph, hidden-line strips, rounded or
// bordered split edges, and scrolled painting diverging from full-paragraph painting.
#[test]
fn paragraphs_paint_the_same_pixels_in_a_short_window() {
    let mut random = SplitMix64::new(0x51A7_0000_0007);
    let mut solver = LayoutSolver::new();
    let mut compared = 0;
    for case in 0..RANDOM_WINDOWS {
        let paragraph = RandomParagraph {
            width: 20 + random.below(180) as u16,
            ..generate_paragraph(&mut random)
        };
        // A top layer stays with its anchor, so the anchor stays in the window
        let is_layer = case % 3 == 0;
        let window = [400, 1 + random.below(200) as i32];
        let above_h = if is_layer { random.below(window[1] as u64) } else { 40 };
        let mut ui = solver.begin_host_frame(0);
        ui.container(Style::new().scroll_y().hide_scrollbar().id(PAGE), |ui| {
            ui.element(Style::new().h(above_h as u16));
            let style = paragraph_style(&paragraph);
            if is_layer {
                ui.container(Style::new(), |ui| write_flow(ui, style.top_layer(), &paragraph.flow));
            } else {
                write_flow(ui, style, &paragraph.flow);
            }
            ui.element(Style::new().h(2_000));
        });
        let whole = solve_in(&mut solver, [400, WHOLE_VIEW], 0);
        let [x, y, w, h] = rect_of(&solver, PARAGRAPH);
        let scroll_y = if is_layer {
            0
        } else {
            // Padding and a shadow show up to 20 px past the paragraph
            random.below((y + h + 20) as u64) as i32
        };
        let shown = solve_in(&mut solver, window, scroll_y);
        let moved = rect_of(&solver, PARAGRAPH);
        if whole.len() == PRIMITIVE_CAPACITY || moved[2..] != [w, h] {
            continue;
        }
        compared += 1;
        let boxes: Vec<[[i32; 4]; 2]> = (whole.iter())
            .filter(|prim| prim.bg_color == CODE_BG || prim.border_width_and_sides != 0 || prim.shadow_blur != 0)
            .map(|prim| {
                let [x, y] = prim.pos.map(|side| side as i32);
                let [w, h] = prim.size.map(|side| side as i32);
                [[x, y, x + w, y + h], unpack_clip(prim)]
            })
            .collect();
        let content_top = y + i32::from(paragraph.flow.pads[0]);
        let reference = Reference::new(&paragraph);
        let expected = find_painted_boxes(&reference, [x, y, w, h], content_top, [400, WHOLE_VIEW]);
        assert_eq!(boxes, expected, "case {case}, {paragraph:?}");
        for glyph in (whole.iter()).filter(|prim| prim.kind_and_offset >> 24 != PRIM_KIND_BOX) {
            if glyph.bg_color == TEXT_COLOR {
                assert_eq!(unpack_clip(glyph), [x, y, x + w, y + h], "case {case}, {paragraph:?}");
            }
        }
        let expected = move_into_window(&whole, [moved[0] - x, moved[1] - y], window);
        let found = move_into_window(&shown, [0, 0], window);
        let at = (0..found.len().max(expected.len())).find(|&at| found.get(at) != expected.get(at));
        assert!(
            at.is_none(),
            "case {case}, primitive {at:?}, {window:?} at {scroll_y}\nfound    {:?}\nexpected {:?}\n{paragraph:?}",
            at.and_then(|at| found.get(at)),
            at.and_then(|at| expected.get(at))
        );
    }
    assert!(compared > RANDOM_WINDOWS / 2, "{compared}");
}

// Catches a run whose paragraph lies just outside the window losing the edge of its padding or shadow that still shows.
#[test]
fn edge_of_a_run_shows_while_its_paragraph_is_outside_the_window() {
    let line_h: i32 = font_metrics(0).iter().sum();
    // The window ends 2 px above the paragraph at one scroll and starts 2 px below it at the other
    let [before, after] = [0, 100 + line_h + 2];
    let run = Style::new().bg(CODE_BG);
    let cut = Style::new().h(10);
    for (paragraph, style, scroll_y) in [
        (Style::new(), run.pad_top(4), before),
        (Style::new(), run.pad_bottom(4), after),
        (Style::new(), run.shadow(4), before),
        (Style::new(), run.shadow(4), after),
        (cut, run.shadow(4), before),
    ] {
        let mut solver = LayoutSolver::new();
        let mut ui = solver.begin_host_frame(0);
        ui.container(Style::new().scroll_y().hide_scrollbar().id(PAGE), |ui| {
            ui.element(Style::new().h(100));
            ui.paragraph(paragraph, |ui| ui.span(style, "run"));
            ui.element(Style::new().h(400));
        });
        let prims = solve_in(&mut solver, [400, 98], scroll_y);
        assert_eq!(prims.iter().filter(|prim| prim.bg_color == CODE_BG).count(), 1);
    }
}

// Catches runs under the bottom of a paragraph with a set height staying in the visible list, where every paint walks them.
#[test]
fn runs_below_a_set_height_stay_out_of_the_visible_list() {
    for padding in [0, 2] {
        let mut solver = LayoutSolver::new();
        let mut ui = solver.begin_host_frame(0);
        ui.container(Style::new(), |ui| {
            ui.paragraph(Style::new().w(100).h(20), |ui| {
                for _ in 0..10 {
                    ui.span(Style::new().pad_xy(0, padding).bg(CODE_BG), "row\n");
                }
            });
        });
        solve_at(&mut solver, 400, 0);
        assert_eq!(solver.visible_indices, [0, 1, 2, 3], "{padding} px");
    }
}

// Catches a space that does not fit and ends the line of a word that does, which leaves an empty line before the next word.
#[test]
fn word_that_fits_keeps_its_line_when_its_space_does_not() {
    let mut solver = LayoutSolver::new();
    for width in 30..40 {
        let mut ui = solver.begin_host_frame(0);
        let style = Style::new().font_size(13);
        ui.container(Style::new(), |ui| {
            ui.paragraph(Style::new().w(width), |ui| {
                ui.span(style, "aa");
                ui.span(style, "aa bbbb");
            });
            ui.text(style.w(width).wrap(), "aaaa bbbb");
        });
        solve_at(&mut solver, 400, 0);
        let metrics = &mut DeterministicFonts::default().metrics;
        let line_h = metrics.find_size(13).line_height();
        // A word of 4 letters is 30.9 px wide and its space 7.7 px
        let line_count = if width == 30 { 4 } else { 2 };
        assert_eq!(
            collect_solved_lines(&solver, PARAGRAPH_INDEX).len(),
            line_count,
            "{width} px"
        );
        let heights = [PARAGRAPH_INDEX, PARAGRAPH_INDEX + 3].map(|index| solver.node_rect(index).h);
        assert_eq!(heights, [line_count as i32 * line_h; 2], "{width} px");
    }
}

// Catches paragraph line breaking diverging from wrapped `ui.text` or breaking at run boundaries.
#[test]
fn single_font_paragraph_matches_wrapped_text_across_run_splits() {
    let mut random = SplitMix64::new(0x51A7_0000_0002);
    let mut solver = LayoutSolver::new();
    for case in 0..RANDOM_PARAGRAPHS {
        let text = generate_text(&mut random, 80);
        if text.is_empty() {
            continue;
        }
        let width = 1 + random.below(220) as u16;
        let style = Style::new().font_size(13);
        let mut run_starts = Vec::new();
        let mut ui = solver.begin_host_frame(0);
        ui.container(Style::new(), |ui| {
            ui.paragraph(Style::new().w(width), |ui| {
                let mut start = 0;
                while start < text.len() {
                    let end = text
                        .ceil_char_boundary(start + 1 + random.below(20) as usize)
                        .min(text.len());
                    ui.span(style, &text[start..end]);
                    run_starts.push(start);
                    start = end;
                }
            });
            ui.span(style.w(width), &text);
            ui.text(style.w(width).wrap(), &text);
        });
        solve_at(&mut solver, 400, 0);
        let metrics = &mut DeterministicFonts::default().metrics;
        let mut text_lines = Vec::new();
        for_each_text_line(
            &text,
            metrics.find_size(13),
            Some(width.into()),
            false,
            |_, line, _, start| {
                text_lines.push(start..start + line.len());
                ControlFlow::Continue(())
            },
        );
        let leaf = solver.elements().len() - 1;
        for root in [PARAGRAPH_INDEX, leaf - 1] {
            // A paragraph of spaces past the edge has one line and no fragment that names it
            let span = solver.paragraphs.spans[root];
            let lines = if span.first == span.end {
                assert_eq!(text_lines.len(), 1, "case {case}, {width} px, {text:?}");
                Vec::new()
            } else {
                let lines = collect_solved_lines(&solver, root);
                assert_eq!(lines.len(), text_lines.len(), "case {case}, {width} px, {text:?}");
                lines
            };
            for (line, text_line) in lines.iter().zip(&text_lines) {
                let start_of = |fragment: &PlainFragment| match fragment.node {
                    node if node == root => 0,
                    node => run_starts[node - root - 1],
                };
                // The last line after a `\n` has no fragment
                if let Some(first) = line.fragments.first()
                    && let Some(last) = line.fragments.last()
                {
                    let bytes = start_of(first) + first.bytes.start..start_of(last) + last.bytes.end;
                    assert_eq!(&bytes, text_line, "case {case}, {width} px, {text:?}");
                }
            }
            assert_eq!(solver.node_rect(root).h, solver.node_rect(leaf).h, "case {case}");
        }
    }
}

// Catches Pass 0 accepting invalid paragraph flags or reporting the wrong offending element index.
#[test]
fn pass0_rejects_invalid_paragraph_flags_at_offending_element() {
    let paragraph = |parent_index: u32, layout_flags: u32| UiElement {
        parent_index,
        id: 7 + u64::from(parent_index),
        layout_flags: CONTAINER_PARAGRAPH | layout_flags,
        ..UiElement::default()
    };
    let child = |layout_flags: u32| UiElement {
        parent_index: 1,
        layout_flags,
        ..UiElement::default()
    };
    let sticky = PLACEMENT_STICKY_Y << PLACEMENT_SHIFT;
    let spread = ALIGN_SPACE_BETWEEN << MAIN_ALIGN_SHIFT;
    let cut = UiElement {
        font_size: FONT_ELLIPSIS,
        ..paragraph(0, 0)
    };
    let cut_group = UiElement {
        font_size: FONT_ELLIPSIS,
        ..paragraph(1, 0)
    };
    let shifted = UiElement {
        ext_index: 1,
        ..paragraph(1, 0)
    };
    let rows: [(Vec<UiElement>, usize, ParagraphRefusal); 14] = [
        (vec![paragraph(0, PIXELS_LEAF)], 1, ParagraphRefusal::Leaf),
        (vec![paragraph(0, LAYOUT_SCROLL_Y)], 1, ParagraphRefusal::Scrolls),
        (
            vec![paragraph(0, 0), paragraph(1, LAYOUT_SCROLL_X)],
            2,
            ParagraphRefusal::Scrolls,
        ),
        (vec![paragraph(0, spread)], 1, ParagraphRefusal::SpaceBetween),
        (
            vec![paragraph(0, 0), paragraph(1, spread)],
            2,
            ParagraphRefusal::SpaceBetween,
        ),
        (vec![cut], 1, ParagraphRefusal::Ellipsis),
        (vec![paragraph(0, 0), cut_group], 2, ParagraphRefusal::Ellipsis),
        (
            vec![paragraph(0, 0), child(LAYOUT_OPTIONAL)],
            2,
            ParagraphRefusal::Optional,
        ),
        (
            vec![paragraph(0, 0), paragraph(1, LAYOUT_OPTIONAL)],
            2,
            ParagraphRefusal::Optional,
        ),
        (vec![paragraph(0, 0), child(sticky)], 2, ParagraphRefusal::Sticky),
        (
            vec![paragraph(0, 0), child(LAYOUT_EXPAND_H)],
            2,
            ParagraphRefusal::ExpandH,
        ),
        (
            vec![paragraph(0, 0), paragraph(1, LAYOUT_EXPAND_H)],
            2,
            ParagraphRefusal::ExpandH,
        ),
        (vec![paragraph(0, 0), shifted], 2, ParagraphRefusal::Offset),
        (
            vec![paragraph(0, 0), child(0), paragraph(1, sticky)],
            3,
            ParagraphRefusal::Sticky,
        ),
    ];
    let mut arena = TestArena::new();
    let table_bytes = arena.write_ext_table(&[EXT_OFFSET, 1, 1]);
    let mut solver = LayoutSolver::new();
    for (elements, index, reason) in rows {
        let mut frame = vec![build_column_root()];
        frame.extend(elements);
        if reason == ParagraphRefusal::Leaf {
            frame[1].text_len = 0;
        }
        assert_eq!(
            arena.capture(&mut solver, &frame, table_bytes),
            Err(LayoutError::InvalidParagraph { index, reason }),
            "{frame:#?}"
        );
    }
    // Overlays stay out of inline flow and keep all placement flags.
    let overlay = child(PLACEMENT_OVERLAY << PLACEMENT_SHIFT | LAYOUT_EXPAND_H);
    let frame = [build_column_root(), paragraph(0, 0), overlay];
    assert_eq!(arena.capture(&mut solver, &frame, table_bytes), Ok(()));
}

// Catches off-by-one group nesting limits or counting the innermost leaf run as a nested group.
#[test]
fn nested_inline_groups_allow_sixteen_levels_and_reject_seventeen() {
    let mut arena = TestArena::new();
    let mut solver = LayoutSolver::new();
    for (groups, expected) in [
        (16, Ok(())),
        (
            17,
            Err(LayoutError::InvalidParagraph {
                index: 18,
                reason: ParagraphRefusal::TooDeep,
            }),
        ),
    ] {
        let mut frame = vec![build_column_root()];
        // Paragraph root, nested groups, and the leaf run inside the innermost group.
        for parent_index in 0..groups + 2 {
            frame.push(UiElement {
                parent_index,
                layout_flags: CONTAINER_PARAGRAPH,
                ..UiElement::default()
            });
        }
        assert_eq!(arena.capture(&mut solver, &frame, 0), expected, "{groups} groups");
    }
}

// Catches 1 px wrapping allocating unbounded fragments across huge text inputs.
#[test]
fn huge_text_at_one_pixel_width_stops_at_fragment_cap() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new(), |ui| {
        ui.paragraph(Style::new().w(1), |ui| {
            ui.span(Style::new(), &"a".repeat(16 << 20));
            ui.element(Style::new().id(BADGE).w(9).h(9));
            ui.span(Style::new().id(LINK), "b");
        });
    });
    solve_at(&mut solver, 400, 0);
    assert_eq!(solver.paragraphs.fragments.len(), MAX_FRAGMENTS);
    assert_eq!(solver.paragraphs.lines.len(), MAX_FRAGMENTS);
    assert_eq!(rect_of(&solver, BADGE)[2..], [0, 0]);
    assert_eq!(rect_of(&solver, LINK)[2..], [0, 0]);
}

// Catches inline pictures exceeding the paragraph inner width or losing aspect ratio when clamped.
#[test]
fn inline_picture_clamps_to_paragraph_width_and_keeps_aspect() {
    let pixels = vec![[0xFF; 4]; 200 * 100];
    for (style, expected) in [
        (Style::new(), [120, 60]),
        (Style::new().w(180), [120, 60]),
        (Style::new().w(60), [60, 30]),
        (Style::new().w(180).h(50), [120, 50]),
        (Style::new().w(180).expand_w(), [120, 60]),
        (Style::new().w_permille(500), [60, 30]),
    ]
    .map(|(style, expected)| (Style::<Ext>::from(style), expected))
    .into_iter()
    .chain([
        (Style::new().min_w(180), [120, 60]),
        (Style::new().max_w(50), [50, 25]),
        (Style::new().w_permille(500).min_w(180), [120, 60]),
    ]) {
        let mut solver = LayoutSolver::new();
        let mut ui = solver.begin_host_frame(0);
        ui.container(Style::new(), |ui| {
            ui.paragraph(Style::new().w(124), |ui| {
                ui.paragraph(Style::new().pad_xy(2, 0), |ui| {
                    ui.pixels(style.id(PICTURE), &pixels, 200, 100);
                });
            });
        });
        solve_at(&mut solver, 400, 0);
        assert_eq!(rect_of(&solver, PICTURE)[2..], expected);
    }
}

// Catches a fluid inline group collapsing to 0 width and clamping inline box children inside it to 0.
#[test]
fn inline_box_in_fluid_group_keeps_its_width() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().cq_track(100, 500), |ui| {
        ui.paragraph(Style::new(), |ui| {
            ui.paragraph(Style::new().cq_font_size(12, 20).cq_linear(), |ui| {
                ui.text(Style::new().id(BADGE).font_size(10), "boxed");
            });
        });
    });
    for width in [400, 200, 300] {
        solve_at(&mut solver, width, 0);
        let metrics = &mut DeterministicFonts::default().metrics;
        let text_w = crate::layout::measure_text_width(metrics, "boxed", 10);
        assert_eq!(rect_of(&solver, BADGE)[2], text_w, "{width} px");
    }
}

// Generates a random tree style. Flow children inside paragraphs skip `optional` and `expand_h`.
fn generate_tree_style(random: &mut SplitMix64, flows: bool) -> Style<Ext> {
    let length = |random: &mut SplitMix64| match random.below(8) {
        0 => u16::MAX,
        1 => 0,
        _ => random.below(120) as u16,
    };
    let mut style = Style::new().font_size(random.below(30) as u16).gap(length(random));
    if random.chance(30) {
        style = style.pad_xy(random.below(256) as u16, random.below(20) as u16);
    }
    style = match random.below(8) {
        0 => style.w(length(random)),
        1 => style.h(length(random)),
        2 => style.expand_w(),
        3 => style.w_permille(random.below(1001) as u16),
        4 => style.center_main(),
        5 => style.end_main(),
        _ => style,
    };
    if !flows && random.chance(20) {
        style = style.expand_h();
    }
    if !flows && random.chance(20) {
        style = style.optional();
    }
    let mut style = style.bg(CODE_BG).cq_linear();
    if random.chance(20) {
        style = style.cq_track(50, 600);
    }
    if random.chance(30) {
        style = style.cq_font_size(9, 33);
    }
    if random.chance(20) {
        style = style.cq_pad(1, 30);
    }
    if random.chance(20) {
        style = style.cq_w(10, 200);
    }
    match random.below(8) {
        0 => style.min_w(length(random)),
        1 => style.max_w(length(random)),
        _ => style,
    }
}

fn write_random_tree(ui: &mut HostUi<'_>, random: &mut SplitMix64, pixels: &[[u8; 4]], depth: u32, flows: bool) {
    for _ in 0..1 + random.below(4) {
        let style = generate_tree_style(random, flows);
        if depth == 0 || random.chance(40) {
            let text = generate_text(random, 40);
            match random.below(5) {
                0 => ui.text(style, &text),
                1 => ui.text(style.wrap(), &text),
                2 => ui.pixels(style, pixels, 80, 40),
                _ => ui.span(style, &text),
            }
            continue;
        }
        let kind = random.below(10);
        let style = match kind {
            0 => style.row(),
            1 => style.row().baseline_cross(),
            2 => style.row().wrap(),
            3 => style.masonry(),
            4 => style.row_or_col(),
            5 => style,
            _ => style.paragraph(),
        };
        ui.container(style, |ui| write_random_tree(ui, random, pixels, depth - 1, kind > 5));
    }
}

// Catches stale widths or fragment positions surviving across resizes and arithmetic overflows on extreme dimensions.
#[test]
fn random_trees_with_paragraphs_produce_same_layout_after_resize() {
    let pixels = vec![[0xFF; 4]; 80 * 40];
    let mut random = SplitMix64::new(0x51A7_0000_0004);
    let mut resized = LayoutSolver::new();
    let mut fresh = LayoutSolver::new();
    for case in 0..RANDOM_TREES {
        let seed = random.next_u64();
        let write = |solver: &mut LayoutSolver| {
            let mut ui = solver.begin_host_frame(0);
            ui.container(Style::new().scroll_y().id(PAGE).cq_track(100, 900), |ui| {
                write_random_tree(ui, &mut SplitMix64::new(seed), &pixels, 4, false);
            });
        };
        write(&mut resized);
        for width in [700, 1, 260, 5_000, 700] {
            let painted = solve_at(&mut resized, width, 0);
            write(&mut fresh);
            assert!(painted == solve_at(&mut fresh, width, 0), "case {case}, {width} px");
            for index in 0..fresh.elements().len() {
                let [found, expected] = [&resized, &fresh].map(|solver| solver.node_rect(index));
                assert_eq!(found, expected, "case {case}, {width} px, element {index}");
            }
        }
    }
}

// Catches DevTools hiding app-authored `wrap` or `expand_w`, exposing Host-injected flags, or re-marking changing
// recorded bits.
#[test]
fn paragraph_marks_keep_written_flags_and_repeat() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    ui.paragraph(Style::new().wrap(), |ui| {
        for style in [Style::new(), Style::new().wrap(), Style::new().expand_w()] {
            ui.span(style.font_size(10), "run");
        }
    });
    let written: Vec<u32> = solver.elements().iter().map(|element| element.layout_flags).collect();
    solver.frame.mark_paragraphs().unwrap();
    let marked = (solver.elements().to_vec(), solver.frame.inline_kinds.clone());
    solver.frame.mark_paragraphs().unwrap();
    assert!(marked == (solver.elements().to_vec(), solver.frame.inline_kinds.clone()));
    solve_at(&mut solver, 400, 0);
    let shown: Vec<u32> = (0..written.len())
        .map(|index| solver.restore_written_element(index).layout_flags)
        .collect();
    assert_eq!(shown, written);
}

// Catches scaled or fluid default fonts overriding `font_size == 0` and inflating smaller runs.
#[test]
fn paragraph_without_font_size_keeps_lines_of_small_text_small() {
    let solve = |style: Style<Ext>, scale_permille: u16| {
        let mut solver = LayoutSolver::new();
        solver.set_scale(scale_permille);
        let mut ui = solver.begin_host_frame(0);
        ui.container(Style::new().cq_track(100, 900), |ui| {
            ui.paragraph(style, |ui| {
                ui.paragraph(style, |ui| ui.span(Style::new().font_size(10), "small"));
            });
        });
        solve_at(&mut solver, 400, 0);
        collect_solved_lines(&solver, PARAGRAPH_INDEX)[0].h
    };
    let line_h = |font_px: u16| font_metrics(font_px).iter().sum::<i32>();
    assert_eq!(solve(Style::new().into(), 2_000), line_h(20));
    assert_eq!(solve(Style::new().cq_gap(2, 6), 1_000), line_h(10));
    assert_eq!(solve(Style::new().cq_font_size(30, 30), 1_000), line_h(30));
}

// Catches divergence between guest Pass 0 and host-sink paragraph marking, and Host-injected flags leaking to DevTools.
#[test]
fn guest_paragraphs_match_host_sink_and_restore_written_flags() {
    let mut random = SplitMix64::new(0x51A7_0000_0005);
    let mut arena = TestArena::with_rodata_size(64 * 1024);
    let [mut host, mut guest] = [LayoutSolver::new(), LayoutSolver::new()];
    for case in 0..RANDOM_GUEST_FRAMES {
        write_random_paragraph(&mut host, &generate_paragraph(&mut random));
        let mut elements = host.elements().to_vec();
        let texts = arena.layout.rodata_offset;
        for element in &mut elements {
            element.layout_flags &= !LAYOUT_HOST_SIZED;
            element.ext_index += if element.ext_index > 0 { 3 } else { 0 };
            element.text_offset += if element.text_len > 0 { texts } else { 0 };
        }
        arena.write_bytes(texts, host.frame.text_scratch.as_bytes());
        // The record in front makes a table for a frame that has none, so the index of each record moves behind it
        let words = [&[EXT_OFFSET, 0, 0][..], &host.frame.ext_words].concat();
        let table_bytes = arena.write_ext_table(&words);
        let captured = arena.capture(&mut guest, &elements, table_bytes);
        assert_eq!(captured, Ok(()), "case {case}");
        let painted = solve_at(&mut guest, 400, 0);
        assert!(painted == solve_at(&mut host, 400, 0), "case {case}");
        for (index, written) in elements.iter().enumerate() {
            let shown = guest.restore_written_element(index);
            let shown_flags = shown.layout_flags & !LAYOUT_HOST_SIZED;
            assert_eq!(shown_flags, written.layout_flags, "case {case}, element {index}");
            let [found, expected] = [&guest, &host].map(|solver| solver.node_rect(index));
            assert_eq!(found, expected, "case {case}, element {index}");
        }
    }
}

fn generate_hostile_length(random: &mut SplitMix64) -> u16 {
    match random.below(8) {
        0..3 => 0,
        3 => u16::MAX,
        _ => random.below(300) as u16,
    }
}

// Generates elements with random parents, modes, flags, lengths, one sizing ext record, and one offset ext record.
fn generate_hostile_frame(random: &mut SplitMix64) -> (Vec<UiElement>, String, [u32; 7]) {
    let most = if random.chance(10) { 400 } else { 40 };
    let count = 2 + random.below(most) as u32;
    let flag_odds = [
        (LAYOUT_EXPAND_W, 100),
        (LAYOUT_TEXT_WRAP, 200),
        (LAYOUT_EXPAND_H, 3),
        (LAYOUT_WIDTH_PERMILLE, 10),
        (LAYOUT_OPTIONAL, 3),
        (LAYOUT_SCROLL_X, 2),
        (LAYOUT_SCROLL_Y, 2),
        (PLACEMENT_OVERLAY << PLACEMENT_SHIFT, 50),
        (PLACEMENT_STICKY_Y << PLACEMENT_SHIFT, 2),
        (PLACEMENT_TOP_LAYER << PLACEMENT_SHIFT, 10),
    ];
    let mut texts = String::new();
    let mut elements = vec![build_column_root()];
    for index in 1..count {
        let mut layout_flags = match random.below(10) {
            0..5 => CONTAINER_PARAGRAPH,
            draw => draw as u32 - 5,
        };
        for (flag, odds) in flag_odds {
            layout_flags |= if random.below(1_000) < odds { flag } else { 0 };
        }
        layout_flags |= if random.chance(10) {
            (random.below(3) as u32) << MAIN_ALIGN_SHIFT
        } else {
            0
        };
        let text_len = if random.chance(10) { 400 } else { 20 };
        let text = generate_text(random, text_len);
        elements.push(UiElement {
            id: u64::from(index) + 1,
            parent_index: if random.chance(70) {
                index - 1
            } else {
                random.below(index.into()) as u32
            },
            layout_flags,
            text_offset: texts.len() as u32,
            text_len: text.len() as u32,
            width: if random.chance(20) {
                generate_hostile_length(random)
            } else {
                0
            },
            height: if random.chance(15) {
                generate_hostile_length(random)
            } else {
                0
            },
            padding: [(); 4].map(|()| {
                if random.chance(30) {
                    generate_hostile_length(random)
                } else {
                    0
                }
            }),
            font_size: [0, 1, FONT_PX_MASK, 14, 30][random.pick(5)],
            gap: if random.chance(30) {
                generate_hostile_length(random)
            } else {
                0
            },
            bg_color: if random.chance(50) { CODE_BG } else { 0 },
            text_color: TEXT_COLOR,
            corner_radius: if random.chance(20) {
                generate_hostile_length(random)
            } else {
                0
            },
            ext_index: [0, 1, 5][if random.chance(5) { random.pick(3) } else { 0 }],
            ..UiElement::default()
        });
        texts.push_str(&text);
    }
    let mut draw_word = || random.next_u64() as u32;
    let bounds = [draw_word(), draw_word(), draw_word() & 0xFF];
    let words = [EXT_SIZING, bounds[0], bounds[1], bounds[2], EXT_OFFSET, 9, 30];
    (elements, texts, words)
}

// Catches out-of-bounds indices, arithmetic overflows, and infinite loops across solve, hit-testing, and selection on hostile frames.
#[test]
fn hostile_paragraph_frames_solve_and_hit_test_without_panicking() {
    let mut random = SplitMix64::new(0x51A7_0000_0006);
    let mut arena = TestArena::with_rodata_size(1 << 20);
    let mut solver = LayoutSolver::new();
    let mut solved = 0;
    for _ in 0..HOSTILE_FRAMES {
        let (mut elements, texts, words) = generate_hostile_frame(&mut random);
        let rodata = arena.layout.rodata_offset;
        for element in &mut elements {
            element.text_offset = if element.text_len > 0 {
                element.text_offset + rodata
            } else {
                0
            };
        }
        arena.write_bytes(rodata, texts.as_bytes());
        let table_bytes = arena.write_ext_table(&words);
        solver.set_scale([1_000, 1_250, 2_000][random.pick(3)]);
        if arena.capture(&mut solver, &elements, table_bytes).is_err() {
            continue;
        }
        solved += 1;
        for width in [1, 1 + random.below(1_200) as i32, 32_000] {
            solve_at(&mut solver, width, random.below(5_000) as i32);
            let [x, y] = [width, VIEW_H].map(|side| random.below(side as u64) as i32);
            solver.find_hot_index(x, y);
            let metrics = &mut DeterministicFonts::default().metrics;
            solver.find_text_pos_at(x, y, random.chance(50), random.chance(50), metrics);
            let [first, last] = [0, elements.len() - 1].map(|element_index| TextPos {
                element_index,
                byte_offset: 0,
            });
            solver.collect_selected_text(TextSelection {
                anchor: first,
                focus: last,
                element_count: elements.len(),
            });
        }
    }
    assert!(solved > HOSTILE_FRAMES / 2, "{solved}");
}

// Catches `expand_w` turning a run or inline group into a full-width inline box when copied from the paragraph style.
#[test]
fn expand_w_on_run_or_group_has_no_effect() {
    let lines = [false, true].map(|expands| {
        let mut solver = LayoutSolver::new();
        let mut ui = solver.begin_host_frame(0);
        ui.container(Style::new(), |ui| {
            ui.paragraph(Style::new().w(90), |ui| {
                let style = Style::new().when(expands, Style::expand_w);
                ui.span(style, "some words ");
                ui.paragraph(style, |ui| ui.span(style, "in a group of runs"));
            });
        });
        solve_at(&mut solver, 400, 0);
        collect_solved_lines(&solver, PARAGRAPH_INDEX)
    });
    assert!(lines[0].len() > 1);
    assert_eq!(lines[0], lines[1]);
}

// Catches runs with explicit `h`, `w_permille`, or sizing bounds flowing inline as text runs.
#[test]
fn sized_run_becomes_an_inline_box() {
    let sizes: [Style<Ext>; 3] = [
        Style::new().h(30).into(),
        Style::new().w_permille(500).into(),
        Style::new().max_w(40),
    ];
    for style in sizes {
        let mut solver = LayoutSolver::new();
        let mut ui = solver.begin_host_frame(0);
        ui.container(Style::new(), |ui| {
            ui.paragraph(Style::new().w(100), |ui| {
                ui.span(Style::new(), "ab ");
                ui.span(style.id(BADGE), "one two three four");
            });
        });
        solve_at(&mut solver, 400, 0);
        let badge = find_element(&solver, BADGE);
        let fragments: Vec<PlainFragment> = (collect_solved_lines(&solver, PARAGRAPH_INDEX).into_iter())
            .flat_map(|line| line.fragments)
            .filter(|fragment| fragment.node == badge)
            .collect();
        assert_eq!(fragments.len(), 1);
        assert_eq!(fragments[0].w, rect_of(&solver, BADGE)[2]);
    }
}

// Catches an `offset` on an inline box shifting its line or following text.
#[test]
fn offset_on_inline_box_moves_only_the_box() {
    let rects = [None, Some([5, 7])].map(|offset: Option<[i32; 2]>| {
        let mut solver = LayoutSolver::new();
        let mut ui = solver.begin_host_frame(0);
        ui.container(Style::new(), |ui| {
            ui.paragraph(Style::new().id(PARAGRAPH), |ui| {
                ui.span(Style::new(), "ab");
                let style: Style<Ext> = Style::new().id(BADGE).into();
                ui.text(offset.map_or(style, |[x, y]| style.offset(x, y)), "box");
                ui.span(Style::new().id(LINK), "cd");
            });
        });
        solve_at(&mut solver, 400, 0);
        [PARAGRAPH, BADGE, LINK].map(|id| rect_of(&solver, id))
    });
    let [paragraph, [x, y, w, h], link] = rects[0];
    assert_eq!(rects[1], [paragraph, [x + 5, y + 7, w, h], link]);
}

// Catches a run starting with `\n` leaving its left padding on the preceding line.
#[test]
fn padding_of_a_run_waits_for_its_first_character() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new(), |ui| {
        ui.paragraph(Style::new().id(PARAGRAPH), |ui| {
            ui.span(Style::new(), "abc");
            ui.span(Style::new().pad_left(9).id(LINK), "\ndef");
        });
    });
    solve_at(&mut solver, 400, 0);
    let lines = collect_solved_lines(&solver, PARAGRAPH_INDEX);
    let text_w = ((advance_of(0) * 3 + 63) >> 6) as i32;
    assert_eq!(
        lines.iter().map(|line| line.fragments.len()).collect::<Vec<_>>(),
        [1, 1]
    );
    assert_eq!(lines[1].fragments[0].x, 9);
    assert_eq!(rect_of(&solver, LINK), [0, lines[1].top, 9 + text_w, lines[1].h]);
    assert_eq!(rect_of(&solver, PARAGRAPH)[2], 9 + text_w);
}

// Catches an overlay child inside an inline group altering line breaking or reserving inline space.
#[test]
fn overlay_child_of_run_does_not_affect_line_layout() {
    let lines = [false, true].map(|has_overlay| {
        let mut solver = LayoutSolver::new();
        let mut ui = solver.begin_host_frame(0);
        ui.container(Style::new(), |ui| {
            ui.paragraph(Style::new().w(90), |ui| {
                ui.span(Style::new(), "some words ");
                ui.paragraph(Style::new(), |ui| {
                    ui.span(Style::new(), "and a link ");
                    ui.span(Style::new(), "in it");
                    if has_overlay {
                        ui.element(Style::new().overlay().id(BADGE).w(30).h(20));
                    }
                });
            });
        });
        solve_at(&mut solver, 400, 0);
        if has_overlay {
            assert_eq!(rect_of(&solver, BADGE)[2..], [30, 20]);
        }
        collect_solved_lines(&solver, PARAGRAPH_INDEX)
    });
    assert_eq!(lines[0], lines[1]);
}

// Catches gaps or overlaps between underlines of adjacent runs on the same line.
#[test]
fn adjacent_run_underlines_join_without_gap_or_overlap() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new(), |ui| {
        ui.paragraph(Style::new(), |ui| {
            for text in ["abc", "de", "fghi"] {
                ui.span(Style::new().font_size(13).underline().text_color(TEXT_COLOR), text);
            }
        });
    });
    let lines: Vec<[f32; 2]> = (solve_at(&mut solver, 400, 0).iter())
        .filter(|prim| prim.bg_color == TEXT_COLOR && prim.kind_and_offset >> 24 == PRIM_KIND_BOX)
        .map(|prim| [prim.pos[0], prim.pos[0] + prim.size[0]])
        .collect();
    assert_eq!(lines.len(), 3);
    assert!(lines.windows(2).all(|pair| pair[0][1] == pair[1][0]), "{lines:?}");
    let text_w = (advance_of(13) * 9 + 63) >> 6;
    assert_eq!([lines[0][0], lines[2][1]], [0.0, text_w as f32]);
}

// Catches an expanding paragraph in a wrapping row squeezing into leftover width alongside a sibling.
#[test]
fn expanding_paragraph_in_wrapping_row_takes_its_own_line() {
    let write = |style: Style<Ext>| {
        let mut solver = LayoutSolver::new();
        let mut ui = solver.begin_host_frame(0);
        ui.container(Style::new().cq_track(100, 900), |ui| {
            ui.container(Style::new().row().wrap().w(400), |ui| {
                ui.element(Style::new().w(390).h(20));
                ui.paragraph(style.id(PARAGRAPH), |ui| {
                    ui.span(Style::new(), "a text of two runs that is wider than ");
                    ui.span(Style::new().bold(), "the room beside the box of its row");
                });
            });
        });
        solve_at(&mut solver, 700, 0);
        rect_of(&solver, PARAGRAPH)
    };
    let expanding = Style::new().expand_w();
    let [fixed, fluid] = [expanding.into(), expanding.cq_font_size(14, 14)].map(write);
    assert_eq!(fixed[..3], [0, 20, 400]);
    assert_eq!(fluid, fixed);
}

// Catches runs and inline boxes lagging behind when an offset or a sticky clamp moves their paragraph.
#[test]
fn paragraph_runs_follow_offset_and_sticky() {
    let still_style = Style::new().w(90);
    let moves = [
        ("offset", still_style.offset(7, 30), 0, [7, 30]),
        ("sticky", still_style.sticky_y().into(), 60, [0, -20]),
    ];
    for (name, style, scroll_y, [dx, dy]) in moves {
        let solve = |style: Style<Ext>, scroll_y: i32| {
            let mut solver = LayoutSolver::new();
            let mut ui = solver.begin_host_frame(0);
            ui.container(Style::new().scroll_y().id(PAGE), |ui| {
                ui.element(Style::new().h(20));
                ui.paragraph(style.id(PARAGRAPH), |ui| {
                    ui.span(Style::new().bg(CODE_BG), "some words ");
                    ui.text(Style::new().id(BADGE).pad(4), "box");
                    ui.span(Style::new().id(LINK), " and a link of some words");
                });
                ui.element(Style::new().h(2_000));
            });
            solve_at(&mut solver, 200, scroll_y);
            let rects = [PARAGRAPH, BADGE, LINK].map(|id| rect_of(&solver, id));
            (rects, collect_solved_lines(&solver, PARAGRAPH_INDEX + 1))
        };
        let (still, still_lines) = solve(still_style.into(), 0);
        let (moved, moved_lines) = solve(style, scroll_y);
        assert_eq!(moved_lines, still_lines, "{name}");
        assert_eq!(moved, still.map(|[x, y, w, h]| [x + dx, y + dy, w, h]), "{name}");
    }
}

// Catches optional-element compaction re-measuring an enclosing paragraph as a plain row of runs.
#[test]
fn optional_child_in_inline_box_preserves_paragraph_width() {
    let write = |solver: &mut LayoutSolver, is_optional: bool| {
        let mut ui = solver.begin_host_frame(0);
        ui.row(Style::new(), |ui| {
            ui.paragraph(Style::new().id(PARAGRAPH), |ui| {
                ui.span(Style::new(), "some words before ");
                ui.row(Style::new().id(BADGE), |ui| {
                    ui.label("box");
                    ui.text(Style::new().when(is_optional, Style::optional), "extra");
                });
            });
            ui.text(Style::new(), "a text that keeps its width beside it");
        });
    };
    let rects = [true, false].map(|is_optional| {
        let mut solver = LayoutSolver::new();
        write(&mut solver, is_optional);
        solve_at(&mut solver, 400, 0);
        [PARAGRAPH, BADGE].map(|id| rect_of(&solver, id))
    });
    assert_eq!(rects[0], rects[1]);
    assert!(rects[0][0][2] > 0);
}

// Catches a wrapped link reporting only its first line's box, which would scroll its later lines out of view on Tab.
#[test]
fn scroll_into_view_includes_all_lines_of_wrapped_link() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().scroll_y().id(PAGE), |ui| {
        ui.element(Style::new().h(600));
        ui.paragraph(Style::new().w(90).id(PARAGRAPH), |ui| {
            ui.span(Style::new(), "before ");
            ui.link(LINK, "a link of some words");
            ui.span(Style::new(), " after");
        });
        ui.element(Style::new().h(600));
    });
    solve_at(&mut solver, 400, 0);
    let link = find_element(&solver, LINK);
    let lines = collect_solved_lines(&solver, PARAGRAPH_INDEX + 1);
    let shown: Vec<&PlainLine> = (lines.iter())
        .filter(|line| line.fragments.iter().any(|fragment| fragment.node == link))
        .collect();
    assert!(shown.len() > 1);
    let [_, top, _, _] = rect_of(&solver, PARAGRAPH);
    let [_, y, _, h] = rect_of(&solver, LINK);
    let last = shown[shown.len() - 1];
    assert_eq!([y, y + h], [top + shown[0].top, top + last.top + last.h]);
    let offsets = solver.calculate_into_view_offsets(link, [false; 2], |record| record.offset);
    assert_eq!(offsets[0].offset[VERTICAL], y + h - VIEW_H);
}

// Catches a wrapped run background rounding split edges, leaving gaps at breaks, clipping vertical padding at the
// paragraph, or inflating line height.
#[test]
fn wrapped_run_background_paints_per_line_with_square_break_edges() {
    const RADIUS: u16 = 6;
    let code = Style::new()
        .font_size(16)
        .pad_xy(5, 3)
        .bg(CODE_BG)
        .radius(RADIUS)
        .text_color(TEXT_COLOR);
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().pad(20), |ui| {
        ui.paragraph(Style::new().font_size(16).w(120).id(PARAGRAPH), |ui| {
            ui.span(code.id(LINK), "code of more words than one line holds");
        });
    });
    let prims = solve_at(&mut solver, 400, 0);
    let boxes: Vec<&GpuPrimitive> = prims.iter().filter(|prim| prim.bg_color == CODE_BG).collect();
    let lines = collect_solved_lines(&solver, PARAGRAPH_INDEX);
    assert!(lines.len() > 2);
    assert_eq!(boxes.len(), lines.len());
    let [ascent, descent] = font_metrics(16);
    let overhang = f32::from(RADIUS);
    for (at, (painted, line)) in boxes.iter().zip(&lines).enumerate() {
        assert_eq!(line.h, ascent + descent);
        let [left, right] = [20 + line.fragments[0].x, 20 + line.fragments[0].x + line.fragments[0].w];
        let [is_first, is_last] = [at == 0, at + 1 == lines.len()];
        let min_x = if is_first {
            left as f32 - 5.0
        } else {
            left as f32 - overhang
        };
        let max_x = if is_last {
            right as f32 + 5.0
        } else {
            right as f32 + overhang
        };
        assert_eq!(painted.pos, [min_x, (20 + line.top - 3) as f32], "line {at}");
        assert_eq!(painted.size, [max_x - min_x, (line.h + 6) as f32], "line {at}");
        let [clip_min, clip_max] = [painted.clip_min_xy, painted.clip_max_xy].map(|xy| [xy & 0xFFFF, xy >> 16]);
        let cut_left = if is_first { 20 } else { left as u32 };
        let cut_right = if is_last { 140 } else { right as u32 };
        assert_eq!(
            [clip_min, clip_max],
            [[cut_left, 0], [cut_right, VIEW_H as u32]],
            "line {at}"
        );
    }
}

// Catches an inline group background excluding child horizontal padding or inline boxes inside it.
#[test]
fn group_background_wraps_child_padding_and_inline_boxes() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new(), |ui| {
        ui.paragraph(Style::new().id(PARAGRAPH), |ui| {
            ui.span(Style::new(), "ab");
            ui.paragraph(Style::new().pad_left(3).bg(CODE_BG).id(LINK), |ui| {
                ui.span(Style::new().pad_xy(4, 0), "code");
                ui.element(Style::new().w(30).h(10).id(BADGE));
            });
        });
    });
    let prims = solve_at(&mut solver, 400, 0);
    let painted = prims.iter().find(|prim| prim.bg_color == CODE_BG).unwrap();
    let [x, _, w, _] = rect_of(&solver, LINK);
    let [badge_x, badge_y, badge_w, badge_h] = rect_of(&solver, BADGE);
    let before_w = advance_of(0) * 2;
    let code_w = before_w + (3 + 4) * 64 + advance_of(0) * 4 + 4 * 64;
    assert_eq!(i64::from(x), before_w >> 6);
    assert_eq!(i64::from(badge_x), code_w >> 6);
    assert_eq!(x + w, badge_x + badge_w);
    assert_eq!([painted.pos[0], painted.size[0]], [x as f32, w as f32]);
    // Textless inline boxes align their bottom edge to the line baseline.
    assert_eq!(badge_y + badge_h, font_metrics(0)[0]);
}

// Catches adjacent runs snapping to integer pixels between runs or drifting off the shared line baseline.
#[test]
fn adjacent_run_glyphs_continue_pen_on_shared_baseline() {
    let color_of = |index: usize| 0x1010_10FF + ((index as u32) << 24);
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new(), |ui| {
        ui.paragraph(Style::new(), |ui| {
            for (index, font_px) in [13, 20, 13].into_iter().enumerate() {
                ui.span(Style::new().font_size(font_px).text_color(color_of(index)), "abc");
            }
        });
    });
    let prims = solve_at(&mut solver, 400, 0);
    let mut pen = 0;
    let baseline = font_metrics(20)[0];
    for (index, font_px) in [13u16, 20, 13].into_iter().enumerate() {
        let glyphs: Vec<&GpuPrimitive> = prims.iter().filter(|prim| prim.bg_color == color_of(index)).collect();
        assert_eq!(glyphs.len(), 3);
        for glyph in glyphs {
            let top = baseline - i32::from(font_px) * 4 / 5;
            assert_eq!(glyph.pos, [(pen >> 6) as f32, top as f32], "run {index}");
            pen += advance_of(font_px);
        }
    }
}

// Catches a paragraph inside a baseline-aligned row aligning by its box bottom like a textless container.
#[test]
fn paragraph_in_baseline_row_aligns_on_first_line_baseline() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new(), |ui| {
        ui.row(Style::new().baseline_cross(), |ui| {
            ui.paragraph(Style::new().w(60).pad_top(7).id(PARAGRAPH), |ui| {
                ui.span(Style::new().font_size(10), "small ");
                ui.span(Style::new().font_size(24), "big words");
            });
            ui.text(Style::new().font_size(40).id(LABEL), "label");
        });
    });
    solve_at(&mut solver, 400, 0);
    let first = &collect_solved_lines(&solver, 2)[0];
    let [_, paragraph_y, _, _] = rect_of(&solver, PARAGRAPH);
    let [_, label_y, _, _] = rect_of(&solver, LABEL);
    assert_eq!(paragraph_y + 7 + first.baseline, label_y + font_metrics(40)[0]);
}

// Catches a nested paragraph with an explicit width flowing into its parent's lines.
#[test]
fn sized_nested_paragraph_lays_out_as_inline_box() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new(), |ui| {
        ui.paragraph(Style::new().w(200).id(PARAGRAPH), |ui| {
            ui.span(Style::new(), "ab ");
            ui.paragraph(Style::new().w(50).id(BADGE), |ui| {
                ui.span(Style::new(), "one two three")
            });
        });
    });
    solve_at(&mut solver, 400, 0);
    let badge = find_element(&solver, BADGE);
    assert!(collect_solved_lines(&solver, badge).len() > 1);
    let outer = collect_solved_lines(&solver, PARAGRAPH_INDEX);
    assert_eq!(outer.len(), 1);
    assert_eq!(outer[0].fragments[1].node, badge);
    assert_eq!(rect_of(&solver, BADGE)[2], 50);
    assert_eq!(rect_of(&solver, PARAGRAPH)[3], outer[0].h);
    let inner_baseline = collect_solved_lines(&solver, badge)[0].baseline;
    assert_eq!(rect_of(&solver, BADGE)[1] + inner_baseline, outer[0].baseline);
}

#[test]
fn fit_paragraph_matches_longest_line_and_expanding_fills_parent() {
    for (align, halves) in [(ALIGN_CENTER, 1), (ALIGN_END, 2)] {
        let mut solver = LayoutSolver::new();
        let mut ui = solver.begin_host_frame(0);
        ui.container(Style::new(), |ui| {
            let runs = |ui: &mut HostUi<'_>| {
                ui.span(Style::new().pad_xy(2, 0), "ab\nabc");
                ui.element(Style::new().w(11).h(4));
            };
            let aligned = match align {
                ALIGN_CENTER => Style::new().center_main(),
                _ => Style::new().end_main(),
            };
            ui.paragraph(Style::new().id(PARAGRAPH), runs);
            ui.paragraph(aligned.expand_w().id(LABEL), runs);
        });
        solve_at(&mut solver, 400, 0);
        let widest = (advance_of(0) * 3 + (2 + 11) * 64 + 63) >> 6;
        assert_eq!(i64::from(rect_of(&solver, PARAGRAPH)[2]), widest);
        assert_eq!(rect_of(&solver, LABEL)[2], 400);
        let last = &collect_solved_lines(&solver, find_element(&solver, LABEL))[1];
        let last_w = ((advance_of(0) * 3) >> 6) + 2 + 11;
        assert_eq!(i64::from(last.fragments[0].x), (400 - last_w) * halves / 2);
    }
}
