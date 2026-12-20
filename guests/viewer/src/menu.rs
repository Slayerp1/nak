//! Navigation menu parsed from `SUMMARY.md` (or a Host-generated folder menu), with mdBook chapter numbering.

use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write;
use core::ops::Range;

use nak_abi::route::split_route;
use nak_markdown::links::can_open;
use nak_markdown::page::{BOLD, Kind, Page};
use nak_markdown::show::{BLOCK_GAP, PageElements, TEXT_SIZE};
use nak_markdown::toggles::Toggles;
use nak_sdk::{Ext, Paint, Style, Ui, Variant, VirtualList, VirtualRows, icon, id, item_id};

pub const MENU_PATH: &str = "/SUMMARY.md";
pub const MENU_ID: u64 = id("/menu_box");
pub const MENU_LIST: u64 = id("/menu_list");
pub const MENU_BUTTON: u64 = id("/menu_button");
pub const MENU_BAR: u64 = id("/menu_bar");
const ROW_ID_NAME: &str = "/menu";
const NEIGHBOR_ID_NAME: &str = "/neighbor";
/// First line of a Host-generated menu for a folder without `SUMMARY.md`.
const GENERATED_MENU_MARKER: &str = "<!-- Pages of this folder -->";
const ROW_HEIGHT: u32 = 33;
const FIRST_VIEW_HEIGHT: u32 = 1200;
const WIDTH: u16 = 280;
const PADDING: u16 = 8;
const BAR_HEIGHT: u16 = 44;
const ROW_TEXT_SIZE: u16 = 14;
const ROW_PADDING: u16 = 12;
const INDENT: u16 = 16;
const MAX_INDENTS: u16 = 5;
static NO_TOGGLES: Toggles = Toggles::new();

pub struct Entry {
    at: u32,
    end: u32,
    depth: u16,
    number: Range<usize>,
}

pub struct Menu {
    page: Page,
    entries: Vec<Entry>,
    numbers: String,
}

impl Menu {
    pub fn parse(source: &str) -> Self {
        let mut menu = Self {
            page: Page::parse(source, MENU_PATH),
            entries: Vec::new(),
            numbers: String::new(),
        };
        let is_numbered = !source.starts_with(GENERATED_MENU_MARKER);
        menu.read_blocks(0..menu.page.nodes.len() as u32, 0, is_numbered.then_some(0..0));
        menu
    }

    pub fn has_multiple_pages(&self, source: &str) -> bool {
        let is_page = |entry: &&Entry| self.page_route(source, entry).is_some();
        self.entries.iter().filter(is_page).nth(1).is_some()
    }

    pub fn first_route<'a>(&'a self, source: &'a str) -> Option<&'a str> {
        self.entries.iter().find_map(|entry| self.page_route(source, entry))
    }

    /// Finds the menu row for `route`, preferring an exact path match over an extensionless or folder fallback.
    pub fn find_entry(&self, source: &str, route: &str) -> Option<usize> {
        let find = |is_entry: fn(&str, &str) -> bool| {
            let mut entries = self.entries.iter();
            entries.position(|entry| self.page_route(source, entry).is_some_and(|path| is_entry(path, route)))
        };
        find(|path, route| path == route).or_else(|| find(can_open))
    }

    pub fn list(&self) -> VirtualList {
        VirtualList {
            total: self.entries.len() as u32,
            row_height: ROW_HEIGHT,
            view_height: FIRST_VIEW_HEIGHT,
            row_id_name: ROW_ID_NAME,
        }
    }

    /// The current row links to the path on screen, given beside it, so that a click on it adds no history step.
    pub fn show(&self, ui: &mut Ui, source: &str, rows: &VirtualRows, current: Option<(usize, &str)>, is_wide: bool) {
        let elements = PageElements::new(ui, &self.page, source, &NO_TOGGLES);
        let hover: Style<Ext> = Style::new().hover(Paint::new().bg(ui.palette.surface));
        let row = ui.bake(hover).row().expand_w().baseline_cross().gap(6).radius(6);
        let list = Style::new().expand_w().id(MENU_LIST);
        let sidebar = Style::new()
            .w(WIDTH)
            .pad(PADDING)
            .scroll_y()
            .bg(ui.palette.card)
            .id(MENU_ID)
            .h_view_permille(1000)
            .keeps_scroll()
            .border_right(ui.palette.border, 1);
        let sidebar = if is_wide {
            sidebar.sticky_y()
        } else {
            sidebar.top_layer().layer_inside()
        };
        ui.container(sidebar, |ui| {
            ui.container(list.virtual_list(rows.above_height, rows.below_height), |ui| {
                for at in rows.range() {
                    let route = current
                        .filter(|&(current, _)| current == at as usize)
                        .map(|(_, route)| route);
                    self.show_row(ui, &elements, source, at, row, route);
                }
            });
        });
    }

    pub fn show_bar(&self, ui: &mut Ui, source: &str, current: Option<usize>) {
        let elements = PageElements::new(ui, &self.page, source, &NO_TOGGLES);
        let bar = Style::new()
            .center_cross()
            .expand_w()
            .min_h(BAR_HEIGHT)
            .pad_xy(PADDING, 0)
            .gap(PADDING)
            .sticky_y()
            .takes_pointer()
            .bg(ui.palette.card)
            .border_bottom(ui.palette.border, 1)
            .id(MENU_BAR)
            .watch_size_and_visibility();
        ui.row(bar, |ui| {
            ui.icon_button(MENU_BUTTON, icon::MENU, Variant::Ghost);
            if let Some(entry) = current.map(|at| &self.entries[at]) {
                elements.show_label(ui, ROW_TEXT_SIZE, 0, ui.palette.text, entry.at + 1..entry.end);
            }
        });
    }

    pub fn show_neighbors(&self, ui: &mut Ui, source: &str, current: usize) {
        let elements = PageElements::new(ui, &self.page, source, &NO_TOGGLES);
        let is_page = |entry: &&Entry| self.page_route(source, entry).is_some();
        let previous = self.entries[..current].iter().rfind(is_page);
        let next = self.entries[current + 1..].iter().find(is_page);
        let half = Style::new().expand_w().gap(2);
        ui.row(Style::new().expand_w().gap(BLOCK_GAP).pad_top(2 * BLOCK_GAP), |ui| {
            for (side, label, entry, style) in [(0, "Previous", previous, half), (1, "Next", next, half.align_right())]
            {
                let Some(entry) = entry else {
                    ui.element(half);
                    continue;
                };
                let target = self.page.read(source, self.page.nodes[entry.at as usize]);
                let style = ui.with_link(item_id(NEIGHBOR_ID_NAME, side), style, target);
                ui.container(style, |ui| {
                    ui.text(ui.style_text_muted().font_size(ROW_TEXT_SIZE), label);
                    elements.show_label(ui, TEXT_SIZE, 0, ui.palette.accent, entry.at + 1..entry.end);
                });
            }
        });
    }

    fn show_row(
        &self,
        ui: &mut Ui,
        elements: &PageElements<'_, 'static>,
        source: &str,
        at: u32,
        row: Style,
        current_route: Option<&str>,
    ) {
        let palette = ui.palette;
        let entry = &self.entries[at as usize];
        let node = self.page.nodes[entry.at as usize];
        let row_id = item_id(ROW_ID_NAME, at);
        if node.kind == Kind::Rule {
            let frame = Style::new().expand_w().pad_xy(ROW_PADDING, PADDING).id(row_id);
            ui.container(frame, |ui| ui.element(Style::new().expand_w().h(1).bg(palette.border)));
            return;
        }
        let (color, first) = match node.kind {
            Kind::Link if current_route.is_some() => (palette.accent, entry.at + 1),
            Kind::Link | Kind::Heading => (palette.text, entry.at + 1),
            _ => (palette.text_muted, entry.at),
        };
        let row = row
            .pad_xy(ROW_PADDING, 6)
            .pad_left(ROW_PADDING + INDENT * entry.depth.min(MAX_INDENTS));
        let row = match node.kind {
            Kind::Link => {
                let target = self.page.read(source, node);
                match current_route {
                    Some(route) => {
                        let after_path = &target[split_route(target).path.len()..];
                        ui.with_link(
                            row_id,
                            row.bg(palette.surface_hover).selected(true),
                            (route, after_path),
                        )
                    }
                    None => ui.with_link(row_id, row, target),
                }
            }
            _ => row.id(row_id),
        };
        let marks = if node.kind == Kind::Heading { BOLD } else { 0 };
        ui.container(row, |ui| {
            if !entry.number.is_empty() {
                ui.text(
                    Style::new().font_size(ROW_TEXT_SIZE).text_color(color),
                    &self.numbers[entry.number.clone()],
                );
            }
            elements.show_label(ui, ROW_TEXT_SIZE, marks, color, first..entry.end);
        });
    }

    fn page_route<'a>(&'a self, source: &'a str, entry: &Entry) -> Option<&'a str> {
        let node = self.page.nodes[entry.at as usize];
        let target = (node.kind == Kind::Link).then(|| self.page.read(source, node))?;
        target.starts_with('/').then(|| split_route(target).path)
    }

    fn read_blocks(&mut self, range: Range<u32>, depth: u16, number: Option<Range<usize>>) {
        let mut chapters = 0;
        let mut at = range.start;
        while at < range.end {
            let node = self.page.nodes[at as usize];
            let mut next = node.next;
            match node.kind {
                Kind::List | Kind::Paragraph => next = at + 1,
                Kind::Item => {
                    chapters += 1;
                    let number = number.clone().map(|number| self.push_number(number, chapters));
                    self.read_item(at + 1..node.next, depth, number);
                }
                Kind::Heading if at > 0 => self.push(at, next, depth, 0..0),
                Kind::Link | Kind::Rule => self.push(at, next, depth, 0..0),
                _ => {}
            }
            at = next;
        }
    }

    fn read_item(&mut self, range: Range<u32>, depth: u16, number: Option<Range<usize>>) {
        let nodes = &self.page.nodes;
        let is_loose = nodes
            .get(range.start as usize)
            .is_some_and(|node| node.kind == Kind::Paragraph);
        let first = range.start + u32::from(is_loose);
        let mut end = first;
        while end < range.end && nodes[end as usize].is_inline() {
            end = nodes[end as usize].next;
            if nodes[first as usize].kind == Kind::Link {
                break;
            }
        }
        if end > first {
            self.push(first, end, depth, number.clone().unwrap_or_default());
        }
        self.read_blocks(end..range.end, depth + 1, number);
    }

    fn push(&mut self, at: u32, end: u32, depth: u16, number: Range<usize>) {
        self.entries.push(Entry { at, end, depth, number });
    }

    fn push_number(&mut self, parent: Range<usize>, chapter: u32) -> Range<usize> {
        let start = self.numbers.len();
        self.numbers.extend_from_within(parent);
        let _ = write!(self.numbers, "{chapter}.");
        start..self.numbers.len()
    }
}
