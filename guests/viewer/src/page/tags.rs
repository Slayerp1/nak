use core::fmt::Write;
use core::mem;

use nak_sdk::id;

use super::{
    ALIGN_CENTER, ALIGN_LEFT, ALIGN_RIGHT, BOLD, Builder, CODE, ITALIC, Kind, MARK_COUNT, MAX_CONTAINERS, Node,
    OpenLink, SIZE_HEIGHT, SIZE_PERMILLE, SIZE_WIDTH, SMALL,
};
use crate::html::{Name, Tag, Token, decode, push_decoded, read_tokens};
use crate::links::write_target;

struct HtmlFlow {
    align: u8,
    ends_in_space: bool,
    starts_item: bool,
}

impl Builder<'_> {
    #[inline(never)]
    pub(super) fn read_html_block(&mut self) {
        self.is_in_html = false;
        let html = mem::take(&mut self.html);
        let mut flow = HtmlFlow {
            align: 0,
            ends_in_space: true,
            starts_item: false,
        };
        for token in read_tokens(&html) {
            match token {
                Token::Text(text) if self.html_text == Some(Kind::Code) => self.push_preformatted(text),
                Token::Text(text) => self.push_html_text(&mut flow, text),
                Token::Tag(tag) => self.read_block_tag(&mut flow, &tag),
            }
        }
        self.html = html;
        if self.html_text == Some(Kind::Summary) {
            self.end_tags();
            self.separate_summary_text();
        } else {
            self.close_html_text();
        }
    }

    #[inline(never)]
    pub(super) fn read_inline_html(&mut self, html: &str) {
        self.has_tags = true;
        let Some(Token::Tag(tag)) = read_tokens(html).next() else {
            return;
        };
        let late_tag = match tag.name {
            Name::Div => tag.is_end.then_some(Kind::Group),
            Name::Details if tag.is_end => Some(Kind::Details),
            Name::Summary if tag.is_end => Some(Kind::Summary),
            _ => return self.read_text_tag(&tag),
        };
        self.late_tags.push(late_tag);
    }

    #[inline(never)]
    pub(super) fn end_tags(&mut self) {
        self.has_tags = false;
        if mem::take(&mut self.is_after_break) {
            self.trim_trailing_newline();
        }
        if self.link == OpenLink::Tag {
            self.end_link();
        }
        self.mark_depths = [0; MARK_COUNT];
        self.marks = 0;
    }

    #[inline(never)]
    pub(super) fn replay_late_tags(&mut self) {
        let mut tags = mem::take(&mut self.late_tags);
        for tag in tags.drain(..) {
            match tag {
                Some(kind) => self.end_group(kind),
                None => self.count_inner_div(),
            }
        }
        self.late_tags = tags;
    }

    pub(super) fn separate_summary_text(&mut self) {
        let last = self.page.nodes.last().filter(|last| last.kind == Kind::Text);
        if last.is_some_and(|&last| !self.page.read(self.source, last).ends_with(' ')) {
            self.push_text(" ");
        }
    }

    pub(super) fn close_groups(&mut self) {
        if self.html_text.is_some() {
            self.close_html_text();
        }
        while matches!(self.find_open_kind(), Some(Kind::Group | Kind::Details)) {
            self.close_group();
        }
    }

    #[inline(never)]
    pub(super) fn take_lone_anchors(&mut self) -> bool {
        let at = self.open[self.depth - 1] as usize;
        let inside = &self.page.nodes[at + 1..];
        let is_blank = |node: &Node| match node.kind {
            Kind::Anchor => true,
            Kind::Text => self.page.read(self.source, *node).trim().is_empty(),
            _ => false,
        };
        if !inside.iter().all(is_blank) {
            return false;
        }
        let anchors = inside.iter().filter(|node| node.kind == Kind::Anchor);
        self.anchors = anchors.map(|node| node.id()).collect();
        self.page.nodes.truncate(at);
        self.finished = at;
        self.depth -= 1;
        true
    }

    pub(super) fn push_anchor(&mut self, anchor_id: u64) {
        self.push(Kind::Anchor, 0, (anchor_id >> 32) as u32..anchor_id as u32);
        self.finished = self.page.nodes.len();
    }

    #[inline(never)]
    pub(super) fn close_html_text(&mut self) {
        let Some(kind) = self.html_text.take() else {
            return;
        };
        self.end_tags();
        if kind == Kind::Code {
            self.trim_trailing_newline();
        } else {
            self.trim_html_text();
        }
        if kind == Kind::Heading {
            self.close_heading();
        } else {
            self.close();
        }
    }

    fn read_block_tag(&mut self, flow: &mut HtmlFlow, tag: &Tag<'_>) {
        match (self.html_text, tag.name) {
            (Some(Kind::Code), Name::Preformatted) if tag.is_end => self.close_html_text(),
            (Some(Kind::Code), Name::Break) => self.push_text("\n"),
            (Some(Kind::Code), _) => {}
            (Some(Kind::Summary), name) if name.is_block() && !matches!(name, Name::Details | Name::Summary) => {
                self.push_html_text(flow, " ");
            }
            (_, name) => {
                if name.is_block() {
                    self.close_html_text();
                    flow.align = 0;
                }
                self.apply_flow_tag(flow, tag);
            }
        }
    }

    fn apply_flow_tag(&mut self, flow: &mut HtmlFlow, tag: &Tag<'_>) {
        match tag.name {
            Name::Paragraph if !tag.is_end => flow.align = read_align(tag),
            Name::Paragraph | Name::Block => {}
            Name::Item => flow.starts_item = !tag.is_end,
            Name::Cell => self.push_html_text(flow, " "),
            Name::Preformatted if !tag.is_end => self.open_html_text(flow, Kind::Code, 0, 0),
            Name::Preformatted => {}
            Name::Div => {
                let align = read_align(tag);
                if tag.is_end {
                    self.end_group(Kind::Group);
                } else if align > 0 {
                    self.open_group(Kind::Group, align.into());
                } else {
                    self.count_inner_div();
                }
            }
            Name::Details => {
                flow.starts_item = false;
                if tag.is_end {
                    self.end_group(Kind::Details);
                } else {
                    self.open_group(Kind::Details, tag.find_attributes(["open"])[0].is_some().into());
                }
            }
            Name::Summary => {
                let is_first = self.depth > 0 && self.open[self.depth - 1] + 1 == self.page.nodes.len() as u32;
                if !tag.is_end && is_first && self.skipped == 0 && self.find_open_kind() == Some(Kind::Details) {
                    self.open_html_text(flow, Kind::Summary, 0, 0);
                    self.inner_divs[self.depth - 1] = 0;
                }
            }
            Name::Heading(level) => {
                if !tag.is_end {
                    self.open_html_text(flow, Kind::Heading, level.into(), read_align(tag));
                    self.read_anchor(tag);
                }
            }
            Name::Rule => {
                self.start_block();
                self.push(Kind::Rule, 0, 0..0);
            }
            Name::Break | Name::Other if self.html_text.is_none() => {}
            _ => {
                if self.html_text.is_none() && !tag.is_end {
                    if tag.name == Name::Anchor && tag.find_attributes(["href"]) == [None] {
                        return self.anchors.extend(find_anchor(tag));
                    }
                    self.open_html_text(flow, Kind::Paragraph, 0, flow.align);
                }
                self.read_text_tag(tag);
                flow.ends_in_space &= tag.name != Name::Image;
            }
        }
    }

    fn read_text_tag(&mut self, tag: &Tag<'_>) {
        if self.picture_depth > 0 {
            return;
        }
        match tag.name {
            Name::Bold => self.read_mark_tag(BOLD, tag.is_end),
            Name::Italic => self.read_mark_tag(ITALIC, tag.is_end),
            Name::Code => self.read_mark_tag(CODE, tag.is_end),
            Name::Small => self.read_mark_tag(SMALL, tag.is_end),
            Name::Break => self.push_break(),
            Name::Image if !tag.is_end => self.push_picture(tag),
            Name::Anchor if tag.is_end => {
                if self.link == OpenLink::Tag {
                    self.end_link();
                }
            }
            Name::Anchor => {
                self.read_anchor(tag);
                let [target] = tag.find_attributes(["href"]);
                if let Some(target) = target.filter(|_| self.link == OpenLink::None) {
                    self.open_link(OpenLink::Tag, decode(target).trim_ascii(), write_target);
                }
            }
            _ => {}
        }
    }

    fn push_break(&mut self) {
        self.push_text("\n");
        self.is_after_break = true;
    }

    fn read_anchor(&mut self, tag: &Tag<'_>) {
        if let Some(anchor_id) = find_anchor(tag) {
            self.push_anchor(anchor_id);
        }
    }

    fn read_mark_tag(&mut self, mark: u8, is_end: bool) {
        if is_end {
            self.close_mark(mark);
        } else {
            self.open_mark(mark);
        }
    }

    #[inline(never)]
    fn push_picture(&mut self, tag: &Tag<'_>) {
        let [source, alt, width, height] = tag.find_attributes(["src", "alt", "width", "height"]);
        let Some(source) = source.filter(|source| !source.is_empty()) else {
            return;
        };
        self.open_picture(decode(source).trim_ascii());
        if self.find_open_kind() == Some(Kind::Picture) {
            let mut opened = self.open[..self.depth].iter();
            let is_in_cell = opened.any(|&at| self.page.nodes[at as usize].kind == Kind::Cell);
            // A percentage width contributes no intrinsic column width, so the picture would shrink to sibling cell text.
            let width = (width.and_then(read_length)).filter(|&(_, is_percent)| !is_percent || !is_in_cell);
            let size = match (width, height.and_then(read_length)) {
                (Some((share, true)), _) => Some((SIZE_PERMILLE, share)),
                (Some((px, false)), _) => Some((SIZE_WIDTH, px)),
                (None, Some((px, false))) => Some((SIZE_HEIGHT, px)),
                _ => None,
            };
            let at = self.open[self.depth - 1] as usize;
            if let Some((unit, length)) = size {
                (self.page.nodes[at].marks, self.page.nodes[at].number) = (unit, length);
            }
        }
        if let Some(alt) = alt.filter(|alt| !alt.is_empty()) {
            self.push_text(&decode(alt));
        }
        self.close_picture();
    }

    fn push_preformatted(&mut self, text: &str) {
        let is_start = self.page.nodes.last().is_some_and(|node| node.kind == Kind::Code);
        let text = if is_start {
            text.trim_start_matches(['\r', '\n'])
        } else {
            text
        };
        self.push_text(&decode(text));
    }

    // Collapses ASCII whitespace runs to one space, trimming leading whitespace and space after `<br>`. Entities decode
    // afterward so `&nbsp;` is preserved.
    fn push_html_text(&mut self, flow: &mut HtmlFlow, text: &str) {
        if self.html_text.is_none() {
            if text.trim_ascii().is_empty() {
                return;
            }
            self.open_html_text(flow, Kind::Paragraph, 0, flow.align);
        }
        let is_after_space = flow.ends_in_space || self.is_after_break;
        let mut joined = mem::take(&mut self.buffer);
        joined.clear();
        if !is_after_space && text.starts_with(|ch: char| ch.is_ascii_whitespace()) {
            joined.push(' ');
        }
        for word in text.split_ascii_whitespace() {
            push_decoded(&mut joined, word);
            joined.push(' ');
        }
        if !text.ends_with(|ch: char| ch.is_ascii_whitespace()) {
            joined.pop();
        }
        if !joined.is_empty() {
            self.is_after_break = false;
            flow.ends_in_space = joined.ends_with(' ');
            self.push_text(&joined);
        }
        self.buffer = joined;
    }

    #[inline(never)]
    fn open_html_text(&mut self, flow: &mut HtmlFlow, kind: Kind, number: u16, align: u8) {
        self.open(kind, number, 0..0);
        self.has_tags = true;
        let at = self.open[self.depth - 1] as usize;
        self.page.nodes[at].marks |= align;
        self.html_text = Some(kind);
        flow.ends_in_space = true;
        if kind == Kind::Paragraph && mem::take(&mut flow.starts_item) {
            self.push_text("\u{2022} ");
        }
    }

    // Drops an emptied trailing run so a preceding picture still stands alone in its paragraph.
    fn trim_html_text(&mut self) {
        self.trim_trailing_newline();
        let count = self.page.nodes.len() as u32;
        let Some(&last) = self.page.nodes.last().filter(|last| last.kind == Kind::Text) else {
            return;
        };
        if !self.page.read(self.source, last).ends_with(' ') {
            return;
        }
        let mut child = self.open[self.depth - 1] + 1;
        while self.page.nodes[child as usize].next < count {
            child = self.page.nodes[child as usize].next;
        }
        if last.end - last.start == 1 && child == count - 1 {
            self.page.nodes.pop();
            self.finished = count as usize - 1;
        } else {
            self.page.nodes[count as usize - 1].end -= 1;
        }
    }

    // Past the container depth cap, count nested groups so their end tags do not close the enclosing group.
    fn open_group(&mut self, kind: Kind, number: u16) {
        if self.skipped == 0 && self.depth < MAX_CONTAINERS {
            self.open(kind, number, 0..0);
            self.inner_divs[self.depth - 1] = 0;
        } else if kind == Kind::Group {
            self.count_inner_div();
        }
    }

    // Counting on the innermost group lets it take the tags left open inside it along when it closes.
    fn count_inner_div(&mut self) {
        if self.skipped == 0 && self.find_open_kind().is_some_and(is_group) {
            self.inner_divs[self.depth - 1] += 1;
        }
    }

    // End tags do not cross out of the enclosing list item or blockquote, skipped ones included.
    fn end_group(&mut self, kind: Kind) {
        if self.skipped > 0 {
            return;
        }
        for level in (0..self.depth).rev() {
            let opened = self.page.nodes[self.open[level] as usize].kind;
            if !is_group(opened) {
                return;
            }
            let is_inner = kind == Kind::Group && self.inner_divs[level] > 0;
            if is_inner || opened == kind {
                self.inner_divs[level] -= u32::from(is_inner);
                let kept = level + usize::from(is_inner);
                while self.depth > kept {
                    self.close_group();
                }
                return;
            }
        }
    }

    #[inline(never)]
    fn close_group(&mut self) {
        let group = self.page.nodes[self.open[self.depth - 1] as usize];
        if group.kind == Kind::Summary {
            self.close_html_text();
            return;
        }
        if group.kind == Kind::Details {
            self.assign_details_key();
        }
        self.close();
    }

    // Prefix with the page path and `/details/`, which heading slugs cannot contain.
    #[inline(never)]
    fn assign_details_key(&mut self) {
        let at = self.open[self.depth - 1] as usize;
        self.buffer.clear();
        let _ = write!(self.buffer, "{}/details/", self.path);
        if let Some(summary) = self.page.nodes.get(at + 1).filter(|node| node.kind == Kind::Summary) {
            for node in &self.page.nodes[at + 2..summary.next as usize] {
                if node.kind == Kind::Text {
                    self.buffer.push_str(self.page.read(self.source, *node));
                }
            }
        }
        let key = self.assign_heading_id();
        self.page.nodes[at].set_id(key);
    }
}

fn is_group(kind: Kind) -> bool {
    matches!(kind, Kind::Group | Kind::Details | Kind::Summary)
}

fn find_anchor(tag: &Tag<'_>) -> Option<u64> {
    let names = tag.find_attributes(["name", "id"]);
    let name = names.into_iter().flatten().find(|name| !name.is_empty())?;
    Some(id(&decode(name)))
}

fn read_align(tag: &Tag<'_>) -> u8 {
    match tag.find_attributes(["align"])[0] {
        Some(side) if side.eq_ignore_ascii_case("center") => ALIGN_CENTER,
        Some(side) if side.eq_ignore_ascii_case("left") => ALIGN_LEFT,
        Some(side) if side.eq_ignore_ascii_case("right") => ALIGN_RIGHT,
        _ => 0,
    }
}

fn read_length(value: &str) -> Option<(u16, bool)> {
    let value = value.trim_ascii_start();
    let unit = value.trim_start_matches(|ch: char| ch.is_ascii_digit());
    let length: u16 = value[..value.len() - unit.len()]
        .parse()
        .ok()
        .filter(|&length| length > 0)?;
    let unit = unit.trim_start_matches(|ch: char| ch == '.' || ch.is_ascii_digit());
    let is_percent = unit.starts_with('%');
    Some((if is_percent { length.saturating_mul(10) } else { length }, is_percent))
}
