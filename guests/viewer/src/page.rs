//! Flat node representation of a parsed Markdown page, built once per file revision.

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write;
use core::mem;
use core::ops::Range;

use nak_abi::wire::MAX_ROUTE_BYTES;
use nak_sdk::id;
use pulldown_cmark::{Alignment, BlockQuoteKind, Event, LinkType, Options, Parser, Tag, TagEnd};

use crate::links::{WWW_SCHEME, find_web_address, write_email_target, write_picture_path, write_target};

mod tags;

pub const BOLD: u8 = 1;
pub const ITALIC: u8 = 2;
pub const STRIKE: u8 = 4;
pub const CODE: u8 = 8;
pub const SMALL: u8 = 32;
/// Run holding image alt text, which GitHub omits when generating heading anchor slugs.
const PICTURE_TEXT: u8 = 16;
/// `Node::number` flags for loose (paragraph-containing) and ordered lists.
pub const LIST_LOOSE: u16 = 1;
pub const LIST_NUMBERED: u16 = 2;
/// `Node::number` values for task list items.
const TASK_OPEN: u16 = 1;
pub const TASK_DONE: u16 = 2;
/// Alignment stored in `Node::marks` for paragraphs and headings, and in `Node::number` for groups and cells.
pub const ALIGN_LEFT: u8 = 1;
pub const ALIGN_CENTER: u8 = 2;
pub const ALIGN_RIGHT: u8 = 3;
pub const ALIGN_MASK: u8 = 3;
/// Unit of `Node::number` on a picture, stored in `Node::marks`.
pub const SIZE_WIDTH: u8 = 1;
pub const SIZE_HEIGHT: u8 = 2;
pub const SIZE_PERMILLE: u8 = 3;
const MARK_COUNT: usize = 6;
const IN_BUILT_TEXT: u32 = 1 << 31;
const MAX_CONTAINERS: usize = 16;
/// Maximum open stack depth: `MAX_CONTAINERS` plus table, row, cell, link, and picture.
const MAX_OPEN: usize = MAX_CONTAINERS + 5;
/// Cap on bare web URL scans per page, since byte weights do not model them.
const MAX_ADDRESS_TRIES: u32 = 1_000;
const BYTES_PER_NODE: usize = 16;
const BYTES_PER_BUILT_BYTE: usize = 4;
const OPTIONS: Options = Options::ENABLE_TABLES
    .union(Options::ENABLE_STRIKETHROUGH)
    .union(Options::ENABLE_TASKLISTS)
    .union(Options::ENABLE_GFM);

#[derive(Copy, Clone, PartialEq, Eq)]
pub enum Kind {
    Paragraph,
    Heading,
    Quote,
    List,
    Item,
    Code,
    Rule,
    Group,
    Details,
    Summary,
    Table,
    Row,
    Cell,
    Link,
    Picture,
    /// An old `<a name>` or `id` anchor, drawn only inside headings.
    Anchor,
    Text,
}

/// A block or inline node in flat pre-order. Its descendants occupy the indices up to `next`.
#[rustfmt::skip]
#[derive(Copy, Clone)]
pub struct Node {
    pub kind   : Kind,
    pub marks  : u8,
    /// Heading level, `LIST_*` flags, `TASK_*` state, `ALIGN_*` side of a group or cell, picture length, or `1` for open
    /// `<details>`.
    pub number : u16,
    /// Byte range for text or link/picture targets, high/low halves of an id, or `[start, end)` item numbers for a list.
    pub start  : u32,
    pub end    : u32,
    pub next   : u32,
}

impl Node {
    pub fn id(self) -> u64 {
        u64::from(self.start) << 32 | u64::from(self.end)
    }

    fn set_id(&mut self, id: u64) {
        (self.start, self.end) = ((id >> 32) as u32, id as u32);
    }

    pub fn is_inline(self) -> bool {
        matches!(self.kind, Kind::Link | Kind::Picture | Kind::Anchor | Kind::Text)
    }
}

type WriteTarget = fn(&mut String, &str, &str) -> bool;

#[derive(Copy, Clone, Default, PartialEq, Eq)]
enum OpenLink {
    #[default]
    None,
    Markdown,
    Tag,
}

#[derive(Default)]
pub struct Page {
    pub nodes: Vec<Node>,
    /// Synthesized strings not borrowed directly from `source` (resolved targets, joined multi-line runs, and the title).
    built_text: String,
    title: Range<u32>,
}

impl Page {
    pub fn parse(source: &str, path: &str) -> Self {
        let mut builder = Builder::new(source, path);
        for event in Parser::new_ext(skip_front_matter(source), OPTIONS) {
            builder.read(event);
        }
        builder.close_groups();
        builder.page
    }

    pub fn from_code(source: &str) -> Self {
        let nodes = [Kind::Code, Kind::Text].map(|kind| Node {
            kind,
            marks: 0,
            number: 0,
            start: 0,
            end: strip_line_end(source).len() as u32,
            next: 2,
        });
        Self {
            nodes: nodes.into(),
            ..Self::default()
        }
    }

    pub fn read<'a>(&'a self, source: &'a str, node: Node) -> &'a str {
        read_range(source, &self.built_text, node.start..node.end)
    }

    pub fn title<'a>(&'a self, source: &'a str) -> &'a str {
        read_range(source, &self.built_text, self.title.clone())
    }
}

#[rustfmt::skip]
#[derive(Default)]
struct Builder<'a> {
    page           : Page,
    source         : &'a str,
    path           : &'a str,
    open           : [u32; MAX_OPEN],
    depth          : usize,
    skipped        : usize,
    /// Nodes below this index are finalized and cannot accept appended text.
    finished       : usize,
    marks          : u8,
    /// Nesting depths per mark so inner closing tags do not clear outer marks.
    mark_depths    : [u32; MARK_COUNT],
    /// True once any HTML tag appears in the current block, letting pure-Markdown blocks skip `end_tags`.
    has_tags       : bool,
    link           : OpenLink,
    picture_depth  : usize,
    address_tries  : u32,
    buffer         : String,
    /// Maps each base slug hash to the last numeric suffix tried for duplicate headings.
    slugs          : BTreeMap<u64, u32>,
    html           : String,
    is_in_html     : bool,
    /// Open HTML text block. `Summary` can stay open across Markdown paragraphs following its HTML block.
    html_text      : Option<Kind>,
    is_after_break : bool,
    inner_divs     : [u32; MAX_CONTAINERS + 1],
    /// Groups whose end tags stood inside the current block, with `None` for a `<div>` that opened there.
    late_tags      : Vec<Option<Kind>>,
    table_aligns   : Vec<Alignment>,
    column         : usize,
    /// Anchors that stood alone on the line above, for a heading that follows.
    anchors        : Vec<u64>,
}

impl<'a> Builder<'a> {
    fn new(source: &'a str, path: &'a str) -> Self {
        Self {
            page: Page {
                nodes: Vec::with_capacity(source.len() / BYTES_PER_NODE + MAX_OPEN),
                built_text: String::with_capacity(source.len() / BYTES_PER_BUILT_BYTE),
                title: 0..0,
            },
            source,
            path,
            address_tries: MAX_ADDRESS_TRIES,
            ..Self::default()
        }
    }

    fn read(&mut self, event: Event<'_>) {
        match event {
            Event::Start(tag) => self.start(tag),
            Event::End(end) => self.end(end),
            Event::Text(text) | Event::Html(text) if self.is_in_html => self.html.push_str(&text),
            Event::InlineHtml(text) => self.read_inline_html(&text),
            Event::Text(text) => {
                let text = if self.is_after_break {
                    text.trim_start_matches(' ')
                } else {
                    &text
                };
                if !text.is_empty() {
                    self.is_after_break = false;
                    self.push_text(text);
                }
            }
            Event::Code(text) => {
                let range = self.locate(&text);
                let marks = self.marks;
                self.marks |= CODE;
                self.push(Kind::Text, 0, range);
                self.marks = marks;
                self.finished = self.page.nodes.len();
                self.is_after_break = false;
            }
            Event::SoftBreak if self.is_after_break => {}
            Event::SoftBreak => self.push_text(" "),
            Event::HardBreak => self.push_text("\n"),
            Event::Rule => {
                self.start_block();
                self.push(Kind::Rule, 0, 0..0);
            }
            Event::TaskListMarker(is_done) if self.skipped == 0 => {
                let opened = &self.open[..self.depth];
                let item = opened
                    .iter()
                    .rfind(|&&at| self.page.nodes[at as usize].kind == Kind::Item);
                if let Some(&item) = item {
                    self.page.nodes[item as usize].number = if is_done { TASK_DONE } else { TASK_OPEN };
                }
            }
            _ => {}
        }
    }

    fn start(&mut self, tag: Tag<'_>) {
        match tag {
            Tag::Paragraph if self.html_text.is_some() => {}
            Tag::Paragraph => {
                if let Some([list, item]) = self.open[..self.depth].last_chunk()
                    && self.page.nodes[*item as usize].kind == Kind::Item
                {
                    self.page.nodes[*list as usize].number |= LIST_LOOSE;
                }
                self.open(Kind::Paragraph, 0, 0..0);
            }
            Tag::Heading { level, .. } => self.open(Kind::Heading, level as u16, 0..0),
            Tag::HtmlBlock => {
                self.end_block_tags();
                self.html.clear();
                self.is_in_html = true;
            }
            Tag::CodeBlock(_) => self.open(Kind::Code, 0, 0..0),
            Tag::BlockQuote(_) | Tag::List(_) | Tag::Item if self.skipped > 0 || !self.fits_container(&tag) => {
                self.start_block();
                self.skipped += 1;
                self.finish_run();
                if self.page.nodes.last().is_some_and(|node| node.kind == Kind::Text) {
                    self.push_text("\n");
                }
            }
            Tag::BlockQuote(kind) => {
                self.open(Kind::Quote, 0, 0..0);
                if let Some(kind) = kind {
                    self.push_alert_name(kind);
                }
            }
            Tag::List(first) => {
                let number = if first.is_some() { LIST_NUMBERED } else { 0 };
                let first = first.unwrap_or(0) as u32;
                self.open(Kind::List, number, first..first);
            }
            Tag::Item => {
                if let Some(&list) = self.open[..self.depth].last() {
                    self.page.nodes[list as usize].end += 1;
                }
                self.open(Kind::Item, 0, 0..0);
            }
            Tag::Table(aligns) => {
                self.table_aligns = aligns;
                self.open(Kind::Table, 0, 0..0);
            }
            Tag::TableHead | Tag::TableRow => {
                self.column = 0;
                self.open(Kind::Row, 0, 0..0);
            }
            Tag::TableCell => {
                let align = match self.table_aligns.get(self.column) {
                    Some(Alignment::Left) => ALIGN_LEFT,
                    Some(Alignment::Center) => ALIGN_CENTER,
                    Some(Alignment::Right) => ALIGN_RIGHT,
                    _ => 0,
                };
                self.column += 1;
                self.open(Kind::Cell, align.into(), 0..0);
            }
            Tag::Strong => self.open_mark(BOLD),
            Tag::Emphasis => self.open_mark(ITALIC),
            Tag::Strikethrough => self.open_mark(STRIKE),
            Tag::Link {
                link_type, dest_url, ..
            } if self.picture_depth == 0 && self.link == OpenLink::None => {
                let write = if link_type == LinkType::Email {
                    write_email_target
                } else {
                    write_target
                };
                self.open_link(OpenLink::Markdown, &dest_url, write);
            }
            Tag::Image { dest_url, .. } => self.open_picture(&dest_url),
            _ => {}
        }
    }

    // Remote pictures render their alt text as a link, or as plain text inside an enclosing link.
    fn open_picture(&mut self, target: &str) {
        self.finish_run();
        self.is_after_break = false;
        self.picture_depth += 1;
        if self.picture_depth > 1 {
            return;
        }
        self.marks |= PICTURE_TEXT;
        if let Some(path) = self.build_target(target, write_picture_path) {
            self.open(Kind::Picture, 0, path);
        } else if self.link == OpenLink::None
            && let Some(target) = self.build_target(target, write_target)
        {
            self.open(Kind::Link, 0, target);
        }
    }

    fn close_picture(&mut self) {
        self.finish_run();
        self.picture_depth -= 1;
        if self.picture_depth == 0 {
            match self.find_open_kind() {
                Some(Kind::Picture) => self.close(),
                Some(Kind::Link) if self.link == OpenLink::None => self.close_link(),
                _ => {}
            }
            self.marks &= !PICTURE_TEXT;
        }
    }

    fn build_target(&mut self, target: &str, write: WriteTarget) -> Option<Range<u32>> {
        let start = self.page.built_text.len();
        let is_valid = write(&mut self.page.built_text, self.path, target);
        if !is_valid || self.page.built_text.len() - start > MAX_ROUTE_BYTES {
            self.page.built_text.truncate(start);
            return None;
        }
        Some(self.built_range(start))
    }

    fn end(&mut self, end: TagEnd) {
        match end {
            TagEnd::Strong => self.close_mark(BOLD),
            TagEnd::Emphasis => self.close_mark(ITALIC),
            TagEnd::Strikethrough => self.close_mark(STRIKE),
            TagEnd::BlockQuote(_) | TagEnd::List(_) | TagEnd::Item if self.skipped > 0 => {
                self.end_block_tags();
                self.skipped -= 1;
                self.finish_run();
            }
            TagEnd::BlockQuote(_) | TagEnd::List(_) | TagEnd::Item => {
                self.end_block_tags();
                self.close_groups();
                self.close();
            }
            TagEnd::Paragraph if self.html_text.is_some() => {
                self.end_tags();
                self.separate_summary_text();
                self.replay_late_tags();
            }
            TagEnd::Paragraph => {
                if !self.has_tags {
                    self.close();
                    return;
                }
                self.end_tags();
                if !self.take_lone_anchors() {
                    self.close();
                }
                self.replay_late_tags();
            }
            TagEnd::TableCell => {
                self.end_block_tags();
                self.close();
            }
            TagEnd::Table | TagEnd::TableHead | TagEnd::TableRow => self.close(),
            TagEnd::HtmlBlock => self.read_html_block(),
            TagEnd::CodeBlock => {
                self.trim_trailing_newline();
                self.close();
            }
            TagEnd::Heading(_) => {
                if !self.has_tags {
                    self.close_heading();
                    return;
                }
                self.end_tags();
                self.close_heading();
                self.replay_late_tags();
            }
            TagEnd::Image => self.close_picture(),
            TagEnd::Link if self.picture_depth == 0 && self.link == OpenLink::Markdown => self.end_link(),
            _ => {}
        }
    }

    // A list requires a nested `Item` to hold text, so reserve two slots instead of opening a list at the last level.
    fn fits_container(&self, tag: &Tag<'_>) -> bool {
        let needed = if matches!(tag, Tag::List(_)) { 2 } else { 1 };
        self.depth + needed <= MAX_CONTAINERS
    }

    fn open_mark(&mut self, mark: u8) {
        self.mark_depths[mark.trailing_zeros() as usize] += 1;
        self.marks |= mark;
    }

    fn close_mark(&mut self, mark: u8) {
        let depth = &mut self.mark_depths[mark.trailing_zeros() as usize];
        *depth = depth.saturating_sub(1);
        if *depth == 0 {
            self.marks &= !mark;
        }
    }

    fn push_alert_name(&mut self, kind: BlockQuoteKind) {
        let name = match kind {
            BlockQuoteKind::Note => "Note",
            BlockQuoteKind::Tip => "Tip",
            BlockQuoteKind::Important => "Important",
            BlockQuoteKind::Warning => "Warning",
            BlockQuoteKind::Caution => "Caution",
        };
        self.open(Kind::Paragraph, 0, 0..0);
        self.marks = BOLD;
        self.push_text(name);
        self.marks = 0;
        self.close();
    }

    /// Appends `text` to the trailing run when marks match, or starts a new run. Non-contiguous continuations copy into
    /// `built_text` so multi-line paragraphs stay a single run per style.
    fn push_text(&mut self, text: &str) {
        let count = self.page.nodes.len();
        let last = (self.page.nodes.last_mut())
            .filter(|last| self.finished < count && last.kind == Kind::Text && last.marks == self.marks);
        let Some(last) = last else {
            let range = self.locate(text);
            self.push(Kind::Text, 0, range);
            return;
        };
        let built_text = &mut self.page.built_text;
        let at = find_offset(self.source, text);
        if last.end & IN_BUILT_TEXT == 0 {
            if at == Some(last.end) {
                last.end += text.len() as u32;
                return;
            }
        } else if (last.end & !IN_BUILT_TEXT) as usize == built_text.len() {
            built_text.push_str(text);
            last.end += text.len() as u32;
            return;
        }
        let start = built_text.len() as u32 | IN_BUILT_TEXT;
        append_range(built_text, self.source, last.start..last.end);
        built_text.push_str(text);
        (last.start, last.end) = (start, built_text.len() as u32 | IN_BUILT_TEXT);
    }

    fn push(&mut self, kind: Kind, number: u16, range: Range<u32>) {
        self.finish_run();
        let next = self.page.nodes.len() as u32 + 1;
        self.page.nodes.push(Node {
            kind,
            marks: if kind == Kind::Text { self.marks } else { 0 },
            number,
            start: range.start,
            end: range.end,
            next,
        });
    }

    fn open(&mut self, kind: Kind, number: u16, range: Range<u32>) {
        let anchors = mem::take(&mut self.anchors);
        if !matches!(kind, Kind::Link | Kind::Picture) {
            self.start_block();
        }
        self.push(kind, number, range);
        self.finished = self.page.nodes.len();
        self.open[self.depth] = self.page.nodes.len() as u32 - 1;
        self.depth += 1;
        if kind == Kind::Heading {
            anchors.into_iter().for_each(|anchor_id| self.push_anchor(anchor_id));
        }
    }

    // An inline tag in a tight list item can still be open when the next block starts.
    fn start_block(&mut self) {
        self.end_block_tags();
        if self.html_text.is_some() {
            self.close_html_text();
        }
        self.anchors.clear();
        self.is_after_break = false;
    }

    fn end_block_tags(&mut self) {
        if self.has_tags {
            self.end_tags();
            self.replay_late_tags();
        }
    }

    fn close(&mut self) {
        self.finish_run();
        self.depth -= 1;
        self.page.nodes[self.open[self.depth] as usize].next = self.page.nodes.len() as u32;
    }

    fn open_link(&mut self, link: OpenLink, target: &str, write: WriteTarget) {
        self.finish_run();
        self.link = link;
        if let Some(target) = self.build_target(target, write) {
            self.open(Kind::Link, 0, target);
        }
    }

    fn end_link(&mut self) {
        if self.find_open_kind() == Some(Kind::Link) {
            self.close_link();
        }
        self.finish_run();
        self.link = OpenLink::None;
    }

    fn close_link(&mut self) {
        let at = self.open[self.depth - 1];
        let Node { start, end, .. } = self.page.nodes[at as usize];
        if self.page.nodes.len() as u32 == at + 1 {
            self.push(Kind::Text, 0, start..end);
        }
        self.close();
    }

    fn close_heading(&mut self) {
        self.close();
        let at = self.open[self.depth] as usize;
        self.buffer.clear();
        let title_start = self.page.built_text.len();
        let has_title = !self.page.title.is_empty();
        let mut inside = at + 1;
        let mut is_start = self
            .page
            .nodes
            .get(at + 1)
            .is_some_and(|node| node.kind == Kind::Anchor);
        while let Some(&node) = self.page.nodes.get(inside) {
            let text_at = inside;
            inside = if node.kind == Kind::Link {
                inside + 1
            } else {
                node.next as usize
            };
            if node.kind != Kind::Text || node.marks & PICTURE_TEXT != 0 {
                continue;
            }
            let run = read_range(self.source, &self.page.built_text, node.start..node.end);
            // Keep the space after an anchor in the slug (matching GitHub), while trimming it from displayed text.
            if mem::take(&mut is_start) {
                self.page.nodes[text_at].start += (run.len() - run.trim_start().len()) as u32;
            }
            push_slug(&mut self.buffer, run);
            if !has_title {
                append_range(&mut self.page.built_text, self.source, node.start..node.end);
            }
        }
        if !has_title {
            let title = self.page.built_text.split_off(title_start).replace('\n', " ");
            self.page.title = self.locate(title.trim());
        }
        let heading_id = if self.buffer.is_empty() {
            0
        } else {
            self.assign_heading_id()
        };
        self.page.nodes[at].set_id(heading_id);
    }

    // Tracks the last tried numeric suffix per base slug so repeated identical headings stay linear.
    fn assign_heading_id(&mut self) -> u64 {
        let first = id(&self.buffer);
        let len = self.buffer.len();
        let mut found = first;
        while self.slugs.contains_key(&found) {
            let tried = self.slugs.entry(first).or_default();
            *tried += 1;
            self.buffer.truncate(len);
            let _ = write!(self.buffer, "-{tried}");
            found = id(&self.buffer);
        }
        self.slugs.insert(found, 0);
        found
    }

    fn finish_run(&mut self) {
        let count = self.page.nodes.len();
        if mem::replace(&mut self.finished, count) == count || self.link != OpenLink::None || self.picture_depth > 0 {
            return;
        }
        let Some(&run) = self.page.nodes.last().filter(|node| node.kind == Kind::Text) else {
            return;
        };
        if run.marks & CODE != 0 || self.find_open_kind() == Some(Kind::Code) {
            return;
        }
        let mut at = 0;
        loop {
            let text = self.page.read(self.source, run);
            let Some((range, is_bare)) = find_web_address(text, at, &mut self.address_tries) else {
                break;
            };
            if at == 0 {
                self.page.nodes.pop();
            }
            let [before, start, end] = [at, range.start, range.end].map(|byte| run.start + byte as u32);
            let target = if is_bare {
                let built_start = self.page.built_text.len();
                self.page.built_text.push_str(WWW_SCHEME);
                append_range(&mut self.page.built_text, self.source, start..end);
                self.built_range(built_start)
            } else {
                start..end
            };
            self.push_run(run, before..start);
            let link = self.page.nodes.len() as u32;
            self.page.nodes.push(Node {
                kind: Kind::Link,
                marks: 0,
                number: 0,
                start: target.start,
                end: target.end,
                next: link + 2,
            });
            self.push_run(run, start..end);
            at = range.end;
        }
        if at > 0 {
            self.push_run(run, run.start + at as u32..run.end);
        }
        self.finished = self.page.nodes.len();
    }

    fn push_run(&mut self, run: Node, range: Range<u32>) {
        if !range.is_empty() {
            let next = self.page.nodes.len() as u32 + 1;
            self.page.nodes.push(Node {
                start: range.start,
                end: range.end,
                next,
                ..run
            });
        }
    }

    fn trim_trailing_newline(&mut self) {
        let Some(&last) = self.page.nodes.last().filter(|node| node.kind == Kind::Text) else {
            return;
        };
        let text = self.page.read(self.source, last);
        let end = last.start + strip_line_end(text).len() as u32;
        if let Some(last) = self.page.nodes.last_mut() {
            last.end = end;
        }
    }

    fn find_open_kind(&self) -> Option<Kind> {
        let &at = self.open[..self.depth].last()?;
        Some(self.page.nodes[at as usize].kind)
    }

    fn locate(&mut self, text: &str) -> Range<u32> {
        if let Some(start) = find_offset(self.source, text) {
            return start..start + text.len() as u32;
        }
        let start = self.page.built_text.len();
        self.page.built_text.push_str(text);
        self.built_range(start)
    }

    fn built_range(&self, start: usize) -> Range<u32> {
        start as u32 | IN_BUILT_TEXT..self.page.built_text.len() as u32 | IN_BUILT_TEXT
    }
}

pub fn strip_line_end(text: &str) -> &str {
    (text.strip_suffix("\r\n"))
        .or_else(|| text.strip_suffix('\n'))
        .unwrap_or(text)
}

// @WORKAROUND `pulldown-cmark` 0.13.1 with `ENABLE_YAML_STYLE_METADATA_BLOCKS` scans to EOF at every `---` (including
// inside list items), making repeated `1. ---` quadratic. Remove once upstream restricts YAML front matter to file start.
fn skip_front_matter(source: &str) -> &str {
    let mut lines = source.split_inclusive('\n').map(|line| (line.len(), line.trim_end()));
    let Some((mut len, "---")) = lines.next() else {
        return source;
    };
    for (index, (line_len, line)) in lines.enumerate() {
        len += line_len;
        match line {
            _ if index == 0 && !starts_with_key(line) => break,
            "---" => return &source[len..],
            _ => {}
        }
    }
    source
}

fn starts_with_key(line: &str) -> bool {
    line.split_once(':')
        .is_some_and(|(key, value)| !key.is_empty() && !key.contains(char::is_whitespace) && !value.starts_with('/'))
}

fn read_range<'a>(source: &'a str, built_text: &'a str, range: Range<u32>) -> &'a str {
    let bytes = (range.start & !IN_BUILT_TEXT) as usize..(range.end & !IN_BUILT_TEXT) as usize;
    if range.start & IN_BUILT_TEXT == 0 {
        &source[bytes]
    } else {
        &built_text[bytes]
    }
}

fn append_range(built_text: &mut String, source: &str, range: Range<u32>) {
    let bytes = (range.start & !IN_BUILT_TEXT) as usize..(range.end & !IN_BUILT_TEXT) as usize;
    if range.start & IN_BUILT_TEXT == 0 {
        built_text.push_str(&source[bytes]);
    } else {
        built_text.extend_from_within(bytes);
    }
}

// Returns the byte offset of `text` within `source` if the parser borrowed it directly from `source`.
fn find_offset(source: &str, text: &str) -> Option<u32> {
    let at = text.as_ptr().addr().checked_sub(source.as_ptr().addr())?;
    (at + text.len() <= source.len()).then_some(at as u32)
}

// GitHub heading slugger: keeps letters, marks, digits, `_`, and `-`, and maps spaces to `-`.
fn push_slug(slug: &mut String, text: &str) {
    for ch in text.chars() {
        match ch {
            ' ' => slug.push('-'),
            '-' | '_' | '\u{300}'..='\u{36F}' | '\u{FE00}'..='\u{FE0F}' => slug.push(ch),
            _ if ch.is_ascii_alphanumeric() => slug.push(ch.to_ascii_lowercase()),
            '\0'..='\u{7F}' | '²' | '³' | '¹' | '¼'..='¾' => {}
            _ if ch.is_alphanumeric() => slug.extend(ch.to_lowercase()),
            _ => {}
        }
    }
}
