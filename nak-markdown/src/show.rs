//! Emits `nak-ui` elements from parsed `Page` nodes on each frame.

use core::iter;
use core::ops::Range;

use nak_abi::icon;
use nak_ui::{ElementSink, Paint, Palette, Role, Style, Ui, Variant, item_id, with_alpha};

use crate::page::{
    ALIGN_CENTER, ALIGN_LEFT, ALIGN_MASK, ALIGN_RIGHT, BOLD, CODE, ITALIC, Kind, LIST_LOOSE, LIST_NUMBERED, Node, Page,
    SIZE_HEIGHT, SIZE_PERMILLE, SIZE_WIDTH, SMALL, STRIKE, TASK_DONE, strip_line_end,
};
use crate::toggles::Toggles;

pub const BLOCK_GAP: u16 = 12;
pub const TEXT_SIZE: u16 = 16;
const CODE_SIZE: u16 = 14;
const CODE_LINE_GAP: u16 = 4;
/// Opacity of the fill behind inline code, 10 % of the text color.
const CODE_FILL_ALPHA: u8 = 26;
const ITEM_GAP: u16 = 8;
const HEADING_SIZES: [u16; 6] = [32, 24, 20, 16, 14, 14];
/// Horizontal offset of list item text after a bullet or single-digit number. Wider numbers push text further right.
const ITEM_TEXT_X: u16 = 28;
const MARK_WIDTH: u16 = 18;
const DIGIT_WIDTH: u16 = 10;
const NUMBER_DOT_WIDTH: u16 = 6;
const NUMBER_GAP: u16 = 6;
const TASK_SIZE: u16 = 16;
const TASK_GAP: u16 = 6;
const PICTURE_RADIUS: u16 = 6;
const SUMMARY_PADDING: u16 = 4;
const SUMMARY_GAP: u16 = 6;
const DETAILS_BODY_X: u16 = 26;
const ELEMENT_BYTES: usize = 16 * 1024;
const MAX_SPACED_BYTES: usize = 4 * 1024 * 1024;
const MAX_SPACED_LINES: usize = 250_000;
/// 16 px text with 24 px line pitch. Vertical padding keeps inline code boxes inside the first and last line clips.
const TEXT: Style = Style::new().font_size(TEXT_SIZE).expand_w().gap(5).pad_xy(0, 2);
const CELL: Style = Style::new().font_size(TEXT_SIZE).gap(5).pad_xy(13, 6).expand_h();
const CODE_TEXT: Style = Style::new().mono().font_size(CODE_SIZE);
const PLAIN: RunStyle = RunStyle {
    size: TEXT_SIZE,
    marks: 0,
    base: Style::new(),
    picture_radius: 0,
};

/// `bar_height` is the height of the bar at the top of the window, where the head of a table stops.
pub fn show_page<'p, S: ElementSink>(
    ui: &mut Ui<'p, S>,
    page: &Page,
    source: &str,
    toggles: &Toggles,
    bar_height: u32,
) {
    let mut elements = PageElements::new(ui, page, source, toggles);
    elements.bar_height = bar_height;
    elements.show(ui);
}

pub fn show_plain_text<S: ElementSink>(ui: &mut Ui<'_, S>, text: &str) {
    let text = strip_line_end(text);
    let has_line_gaps = fits_line_gaps(text);
    let gap = if has_line_gaps { CODE_LINE_GAP } else { 0 };
    let style = CODE_TEXT.expand_w();
    ui.container(Style::new().expand_w().gap(gap), |ui| {
        if has_line_gaps {
            show_code_text(ui, style, text);
        } else {
            split_elements(text).for_each(|lines| ui.text(style.wrap(), lines));
        }
    });
}

pub fn show_message<S: ElementSink>(ui: &mut Ui<'_, S>, text: &'static str) {
    ui.text(TEXT.wrap(), text);
}

/// Returns whether `text` fits within the Host's 1,048,576 paragraph fragment budget so it can be drawn with line gaps.
pub fn fits_line_gaps(text: &str) -> bool {
    text.len() <= MAX_SPACED_BYTES && text.matches('\n').nth(MAX_SPACED_LINES).is_none()
}

#[derive(Copy, Clone)]
struct RunStyle {
    size: u16,
    marks: u8,
    base: Style,
    picture_radius: u16,
}

#[rustfmt::skip]
pub struct PageElements<'a, 'p> {
    page           : &'a Page,
    source         : &'a str,
    toggles        : &'a Toggles,
    palette        : &'p Palette,
    link           : Style,
    bar_height     : u32,
    shows_pictures : bool,
}

impl<'a, 'p> PageElements<'a, 'p> {
    pub fn new<S: ElementSink>(ui: &mut Ui<'p, S>, page: &'a Page, source: &'a str, toggles: &'a Toggles) -> Self {
        let palette = ui.palette;
        let link = Style::new()
            .text_color(palette.accent)
            .hover(Paint::new().text_color(palette.accent_hover));
        Self {
            page,
            source,
            toggles,
            palette,
            link: ui.bake(link),
            bar_height: 0,
            shows_pictures: true,
        }
    }

    pub fn without_pictures(mut self) -> Self {
        self.shows_pictures = false;
        self
    }

    pub fn show(&self, ui: &mut Ui<'p, impl ElementSink>) {
        self.show_blocks(ui, 0..self.page.nodes.len() as u32, 0);
    }

    pub fn show_label<S: ElementSink>(&self, ui: &mut Ui<'p, S>, size: u16, marks: u8, color: u32, range: Range<u32>) {
        let run_style = RunStyle {
            size,
            marks,
            base: Style::new().text_color(color),
            ..PLAIN
        };
        self.show_text(ui, Style::new().font_size(size).gap(4), run_style, range);
    }

    // Tight list items place inline runs alongside blocks, so group adjacent inline runs into one paragraph.
    fn show_blocks<S: ElementSink>(&self, ui: &mut Ui<'p, S>, range: Range<u32>, align: u8) {
        let mut at = range.start;
        while at < range.end {
            let node = self.node(at);
            let end = if node.is_inline() {
                self.find_inline_end(at..range.end)
            } else {
                node.next
            };
            match node.kind {
                _ if node.is_inline() => self.show_paragraph(ui, 0, align, at..end),
                Kind::Paragraph => self.show_paragraph(ui, node.marks, align, at + 1..end),
                Kind::Heading => self.show_heading(ui, at, node, at == range.start, align),
                Kind::Quote => {
                    let quote = Style::new().expand_w().pad_left(16).gap(BLOCK_GAP).role(Role::Quote);
                    let quote = quote.border_left(self.palette.border, 4);
                    ui.container(quote, |ui| self.show_blocks(ui, at + 1..end, align));
                }
                Kind::Group => {
                    let group = Style::new().expand_w().gap(BLOCK_GAP);
                    ui.container(group, |ui| self.show_blocks(ui, at + 1..end, node.number as u8));
                }
                Kind::Details => self.show_details(ui, at, node, align),
                Kind::List => self.show_list(ui, at, node),
                Kind::Code => self.show_code(ui, at, node),
                Kind::Table => self.show_table(ui, at, node, align),
                Kind::Rule => ui.element(Style::new().expand_w().h(4).bg(self.palette.surface_active)),
                _ => {}
            }
            at = end;
        }
    }

    fn show_paragraph<S: ElementSink>(&self, ui: &mut Ui<'p, S>, own: u8, group: u8, range: Range<u32>) {
        self.show_text(ui, align_lines(TEXT, own, group), PLAIN, range);
    }

    fn show_heading<S: ElementSink>(&self, ui: &mut Ui<'p, S>, at: u32, node: Node, is_first: bool, align: u8) {
        let level = usize::from(node.number);
        let top = match level {
            _ if is_first => 0,
            1 | 2 => 12,
            _ => 6,
        };
        let mut run_style = RunStyle {
            size: HEADING_SIZES[level - 1],
            marks: BOLD,
            ..PLAIN
        };
        if level == HEADING_SIZES.len() {
            run_style.base = run_style.base.text_color(self.palette.text_muted);
        }
        let frame = Style::new().expand_w().pad_top(top).gap(8).id(node.id());
        ui.container(frame, |ui| {
            for inside in &self.page.nodes[at as usize + 1..node.next as usize] {
                if inside.kind == Kind::Anchor {
                    ui.element(Style::new().overlay().id(inside.id()));
                }
            }
            let line = Style::new().font_size(run_style.size).expand_w().gap(4).pad_xy(0, 2);
            let line = line.heading(node.number as u8);
            self.show_text(ui, align_lines(line, node.marks, align), run_style, at + 1..node.next);
            if level <= 2 {
                ui.element(Style::new().expand_w().h(1).bg(self.palette.border));
            }
        });
    }

    #[inline(never)]
    fn show_details<S: ElementSink>(&self, ui: &mut Ui<'p, S>, at: u32, node: Node, align: u8) {
        let is_open = self.toggles.is_open(node);
        let chevron = if is_open {
            icon::CHEVRON_DOWN
        } else {
            icon::CHEVRON_RIGHT
        };
        let header = ui
            .style_button(node.id(), Variant::Ghost)
            .row()
            .start_main()
            .baseline_cross()
            .expand_w()
            .h(0)
            .pad_xy(SUMMARY_PADDING, SUMMARY_PADDING)
            .gap(SUMMARY_GAP)
            .expanded(is_open);
        let summary = (at + 1 < node.next)
            .then(|| self.node(at + 1))
            .filter(|summary| summary.kind == Kind::Summary);
        ui.container(Style::new().expand_w().gap(SUMMARY_GAP), |ui| {
            ui.container(header, |ui| {
                ui.text(Style::new().font_size(TEXT_SIZE), chevron);
                match summary {
                    Some(summary) if summary.next > at + 2 => self.show_paragraph(ui, 0, 0, at + 2..summary.next),
                    _ => ui.text(TEXT.wrap(), "Details"),
                }
            });
            if is_open {
                let body = Style::new().expand_w().gap(BLOCK_GAP).pad_left(DETAILS_BODY_X);
                let start = summary.map_or(at + 1, |summary| summary.next);
                ui.container(body, |ui| self.show_blocks(ui, start..node.next, align));
            }
        });
    }

    fn show_list<S: ElementSink>(&self, ui: &mut Ui<'p, S>, at: u32, node: Node) {
        let is_loose = node.number & LIST_LOOSE != 0;
        let gap = if is_loose { BLOCK_GAP } else { ITEM_GAP };
        let digits = (node.end.saturating_sub(1)).max(1).ilog10() as u16 + 1;
        let is_numbered = node.number & LIST_NUMBERED != 0;
        let (mark_width, mark_gap) = if is_numbered {
            (digits * DIGIT_WIDTH + NUMBER_DOT_WIDTH, NUMBER_GAP)
        } else {
            (MARK_WIDTH, 0)
        };
        let row = Style::new()
            .row()
            .baseline_cross()
            .expand_w()
            .gap(mark_gap)
            .pad_left(ITEM_TEXT_X.saturating_sub(mark_width + mark_gap))
            .role(Role::ListItem);
        let task_row = row.gap(TASK_GAP).pad_left(ITEM_TEXT_X - TASK_SIZE - TASK_GAP);
        let mark = Style::new().font_size(TEXT_SIZE).w(mark_width).no_select();
        let inside = Style::new().expand_w().gap(gap);
        ui.container(Style::new().expand_w().gap(gap).role(Role::List), |ui| {
            let mut item_at = at + 1;
            let mut number = node.start;
            while item_at < node.next {
                let item = self.node(item_at);
                let is_task = item.number > 0;
                ui.container(if is_task { task_row } else { row }, |ui| {
                    if is_task {
                        self.show_task(ui, item.number == TASK_DONE);
                    } else if is_numbered {
                        ui.text(mark.end_cross(), (number, "."));
                    } else {
                        ui.text(mark, "\u{2022}");
                    }
                    let first = item_at + 1;
                    if first < item.next && self.find_inline_end(first..item.next) == item.next {
                        self.show_paragraph(ui, 0, 0, first..item.next);
                    } else {
                        ui.container(inside, |ui| self.show_blocks(ui, first..item.next, 0));
                    }
                });
                number = number.wrapping_add(1);
                item_at = item.next;
            }
        });
    }

    // Both states contain a text child so the baseline-aligned row aligns the checkbox with the item's first line.
    fn show_task<S: ElementSink>(&self, ui: &mut Ui<'p, S>, is_done: bool) {
        let square = Style::new()
            .w(TASK_SIZE)
            .h(TASK_SIZE)
            .radius(4)
            .center_main()
            .center_cross();
        let mark = Style::new()
            .font_size(CODE_SIZE)
            .text_color(self.palette.on_primary)
            .no_select();
        if is_done {
            ui.container(square.bg(self.palette.primary), |ui| ui.text(mark, "\u{2713}"));
        } else {
            ui.container(square.border(self.palette.border, 1), |ui| ui.text(mark, " "));
        }
    }

    fn show_code<S: ElementSink>(&self, ui: &mut Ui<'p, S>, at: u32, node: Node) {
        let frame = Style::new()
            .expand_w()
            .pad(16)
            .radius(6)
            .bg(self.palette.card)
            .gap(CODE_LINE_GAP)
            .scroll_x()
            .role(Role::Code)
            .id(item_id("/code", at));
        ui.container(frame, |ui| {
            for run in self
                .page
                .nodes
                .get(at as usize + 1..node.next as usize)
                .unwrap_or_default()
            {
                show_code_text(ui, CODE_TEXT, self.page.read(self.source, *run));
            }
        });
    }

    // Each cell draws its right and bottom border, and the table its top and left one, so every border is one pixel.
    #[inline(never)]
    fn show_table<S: ElementSink>(&self, ui: &mut Ui<'p, S>, at: u32, node: Node, align: u8) {
        let border = self.palette.border;
        let cell = ui.bake(CELL.border_right(border, 1).border_bottom(border, 1));
        let table = Style::new()
            .pad_left(1)
            .pad_top(1)
            .border_left(border, 1)
            .border_top(border, 1);
        let head = Style::new().bg(self.palette.bg).takes_pointer().sticky_y();
        let head = head.offset(0, self.bar_height as i32);
        let frame = Style::new().expand_w().scroll_x().id(item_id("/table", at));
        ui.container(align_lines(frame, 0, align), |ui| {
            ui.table(table, |ui| {
                let mut row_at = at + 1;
                let mut index = 0;
                while row_at < node.next {
                    let row = self.node(row_at);
                    let cells = row_at + 1..row.next;
                    if index == 0 {
                        ui.header_row(head, |ui| self.show_cells(ui, cell, true, cells));
                    } else {
                        let stripe = if index % 2 == 0 { self.palette.card } else { 0 };
                        ui.row(Style::new().bg(stripe), |ui| self.show_cells(ui, cell, false, cells));
                    }
                    index += 1;
                    row_at = row.next;
                }
            });
        });
    }

    fn show_cells<S: ElementSink>(&self, ui: &mut Ui<'p, S>, style: Style, is_header: bool, range: Range<u32>) {
        let (marks, default_align) = if is_header { (BOLD, ALIGN_CENTER) } else { (0, 0) };
        let run_style = RunStyle { marks, ..PLAIN };
        let mut at = range.start;
        while at < range.end {
            let cell = self.node(at);
            let style = align_lines(style, cell.number as u8, default_align);
            if cell.next == at + 1 {
                ui.element(style);
            } else {
                self.show_text(ui, style, run_style, at + 1..cell.next);
            }
            at = cell.next;
        }
    }

    fn show_text<S: ElementSink>(&self, ui: &mut Ui<'p, S>, style: Style, run_style: RunStyle, range: Range<u32>) {
        if range.is_empty() {
            return;
        }
        let first = self.node(range.start);
        let is_one = first.next >= range.end;
        let inner = if first.kind == Kind::Link {
            self.node(range.start + 1)
        } else {
            first
        };
        let stands_alone = is_one && inner.kind == Kind::Picture && inner.next >= range.end;
        let picture_radius = if stands_alone { PICTURE_RADIUS } else { 0 };
        ui.paragraph(style, |ui| {
            self.show_runs(
                ui,
                RunStyle {
                    picture_radius,
                    ..run_style
                },
                range,
            );
        });
    }

    fn show_runs<S: ElementSink>(&self, ui: &mut Ui<'p, S>, run_style: RunStyle, range: Range<u32>) {
        let mut at = range.start;
        while at < range.end {
            let node_at = at;
            let node = self.node(at);
            at = node.next;
            if node.kind == Kind::Anchor {
                continue;
            }
            let text = self.page.read(self.source, node);
            match node.kind {
                Kind::Link => self.show_link(ui, run_style, node_at, text),
                Kind::Picture => {
                    if !self.shows_pictures {
                        continue;
                    }
                    let has_alt = node.next > node_at + 1;
                    let alt = has_alt.then(|| self.page.read(self.source, self.node(node_at + 1)));
                    let style = style_picture(ui, node).radius(run_style.picture_radius);
                    ui.image_path(style, text, alt.unwrap_or_default());
                }
                _ => ui.text(self.style_run(run_style, node.marks), text),
            }
        }
    }

    fn show_link<S: ElementSink>(&self, ui: &mut Ui<'p, S>, run_style: RunStyle, at: u32, target: &str) {
        let link_id = item_id("/link", at);
        let end = self.node(at).next;
        let first = self.node(at + 1);
        let link_style = RunStyle {
            base: self.link,
            ..run_style
        };
        if first.kind == Kind::Text && first.next >= end {
            let style = ui.with_link(link_id, self.style_run(link_style, first.marks), target);
            ui.text(style, self.page.read(self.source, first));
            return;
        }
        let style = ui.with_link(link_id, Style::new().font_size(run_style.size), target);
        ui.paragraph(style, |ui| self.show_runs(ui, link_style, at + 1..end));
    }

    fn style_run(&self, run_style: RunStyle, marks: u8) -> Style {
        let marks = marks | run_style.marks;
        let mut size = run_style.size;
        if marks & SMALL != 0 {
            size = (size * CODE_SIZE / TEXT_SIZE).max(CODE_SIZE);
        }
        let mut style = run_style.base.font_size(size);
        if marks & CODE != 0 {
            let size = run_style.size * CODE_SIZE / TEXT_SIZE;
            style = style
                .mono()
                .font_size(size)
                .pad_xy(5, 2)
                .radius(5)
                .bg(with_alpha(self.palette.text, CODE_FILL_ALPHA))
                .role(Role::Code);
        }
        if marks & BOLD != 0 {
            style = style.bold();
        }
        if marks & ITALIC != 0 {
            style = style.italic();
        }
        if marks & STRIKE != 0 {
            style = style.strikethrough();
        }
        style
    }

    fn find_inline_end(&self, range: Range<u32>) -> u32 {
        let mut at = range.start;
        while at < range.end && self.node(at).is_inline() {
            at = self.node(at).next;
        }
        at
    }

    fn node(&self, at: u32) -> Node {
        self.page.nodes[at as usize]
    }
}

fn align_lines(style: Style, own: u8, group: u8) -> Style {
    let own = own & ALIGN_MASK;
    match if own == 0 { group } else { own } {
        ALIGN_LEFT => style.align_left(),
        ALIGN_CENTER => style.align_center(),
        ALIGN_RIGHT => style.align_right(),
        _ => style,
    }
}

fn style_picture<S: ElementSink>(ui: &mut Ui<'_, S>, node: Node) -> Style {
    let style = Style::new();
    match node.marks {
        SIZE_WIDTH => style.w(node.number),
        SIZE_HEIGHT => ui.bake(style.max_h(node.number)),
        SIZE_PERMILLE => style.w_permille(node.number),
        _ => style,
    }
}

fn show_code_text<S: ElementSink>(ui: &mut Ui<'_, S>, style: Style, text: &str) {
    for lines in split_elements(text) {
        ui.paragraph(style.gap(CODE_LINE_GAP), |ui| ui.text(CODE_TEXT, lines));
    }
}

// Splits `text` on a newline roughly every 16 KB so the Host can cull off-screen chunks.
fn split_elements(text: &str) -> impl Iterator<Item = &str> {
    let mut rest = Some(text);
    iter::from_fn(move || {
        let text = rest.filter(|text| !text.is_empty())?;
        let start = text.floor_char_boundary(ELEMENT_BYTES);
        let end = text[start..].find('\n').map_or(text.len(), |at| start + at);
        rest = text.get(end + 1..);
        Some(text.get(..=end).map_or(text, strip_line_end))
    })
}
