use alloc::string::String;
use core::iter;

#[rustfmt::skip]
const ENTITIES: [(&str, &str); 10] = [
    ("amp",    "&"),
    ("lt",     "<"),
    ("gt",     ">"),
    ("quot",   "\""),
    ("apos",   "'"),
    ("nbsp",   "\u{A0}"),
    ("ensp",   "\u{2002}"),
    ("emsp",   "\u{2003}"),
    ("copy",   "\u{A9}"),
    ("middot", "\u{B7}"),
];
const MAX_ENTITY_BYTES: usize = 8;
const MAX_NAME_BYTES: usize = 10;

pub enum Token<'a> {
    Text(&'a str),
    Tag(Tag<'a>),
}

pub struct Tag<'a> {
    pub name: Name,
    pub is_end: bool,
    attributes: &'a str,
}

#[derive(Copy, Clone, PartialEq, Eq)]
pub enum Name {
    Anchor,
    Block,
    Bold,
    Break,
    Cell,
    Code,
    Details,
    Div,
    Heading(u8),
    Image,
    Italic,
    Item,
    Paragraph,
    Preformatted,
    Rule,
    Script,
    Small,
    Style,
    Summary,
    Other,
}

impl Name {
    /// Returns whether the tag ends surrounding text at both its opening and closing tags.
    pub fn is_block(self) -> bool {
        matches!(
            self,
            Self::Block
                | Self::Details
                | Self::Div
                | Self::Heading(_)
                | Self::Item
                | Self::Paragraph
                | Self::Preformatted
                | Self::Rule
                | Self::Summary
        )
    }
}

impl<'a> Tag<'a> {
    /// Returns the first occurrence of each requested attribute name (ASCII case-insensitive).
    pub fn find_attributes<const N: usize>(&self, wanted: [&str; N]) -> [Option<&'a str>; N] {
        let mut values = [None; N];
        let mut rest = self.attributes;
        let ends_name = |ch: char| ch.is_ascii_whitespace() || matches!(ch, '/' | '=');
        loop {
            rest = rest.trim_start_matches(ends_name);
            if rest.is_empty() {
                return values;
            }
            let (name, after) = rest.split_at(rest.find(ends_name).unwrap_or(rest.len()));
            let mut value = "";
            rest = after.trim_ascii_start();
            if let Some(given) = rest.strip_prefix('=') {
                (value, rest) = split_value(given.trim_ascii_start());
            }
            let found = wanted.iter().position(|wanted| name.eq_ignore_ascii_case(wanted));
            if let Some(found) = found.and_then(|found| values.get_mut(found)) {
                found.get_or_insert(value);
            }
        }
    }
}

// An unclosed tag or comment consumes the remaining input so malformed pages scan in linear time.
pub fn read_tokens(html: &str) -> impl Iterator<Item = Token<'_>> {
    let mut rest = html;
    iter::from_fn(move || {
        loop {
            if rest.is_empty() {
                return None;
            }
            if rest.starts_with("<!--") {
                // `<!-->` is a whole comment, so its end can share the dashes of its start.
                rest = rest[2..].split_once("-->").map_or("", |(_, after)| after);
                continue;
            }
            if starts_tag(rest) {
                let Some(end) = find_tag_end(rest) else {
                    return Some(Token::Text(core::mem::take(&mut rest)));
                };
                let tag = read_tag(&rest[1..end]);
                rest = &rest[end + 1..];
                if !matches!(tag.name, Name::Script | Name::Style) {
                    return Some(Token::Tag(tag));
                }
                if !tag.is_end {
                    rest = skip_raw_text(rest, tag.name);
                }
                continue;
            }
            let mut end = usize::from(rest.starts_with('<'));
            while let Some(len) = rest.get(end..).and_then(|text| text.find('<')) {
                end += len;
                if starts_tag(&rest[end..]) || rest[end..].starts_with("<!--") {
                    let (text, after) = rest.split_at(end);
                    rest = after;
                    return Some(Token::Text(text));
                }
                end += 1;
            }
            return Some(Token::Text(core::mem::take(&mut rest)));
        }
    })
}

pub fn decode(text: &str) -> String {
    let mut decoded = String::new();
    push_decoded(&mut decoded, text);
    decoded
}

pub fn push_decoded(out: &mut String, text: &str) {
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        let entity = &rest[at + 1..];
        let end = (entity.bytes().take(MAX_ENTITY_BYTES + 1)).position(|byte| byte == b';');
        let is_decoded = end.is_some_and(|end| push_entity(out, &entity[..end]));
        rest = match end {
            Some(end) if is_decoded => &entity[end + 1..],
            _ => {
                out.push('&');
                entity
            }
        };
    }
    out.push_str(rest);
}

fn push_entity(out: &mut String, name: &str) -> bool {
    let Some(number) = name.strip_prefix('#') else {
        let found = ENTITIES.iter().find(|(known, _)| *known == name);
        out.push_str(found.map_or("", |(_, text)| text));
        return found.is_some();
    };
    let code = match number.strip_prefix(['x', 'X']) {
        Some(hex) => u32::from_str_radix(hex, 16),
        None => number.parse(),
    };
    let ch = code.ok().filter(|&code| code > 0).and_then(char::from_u32);
    out.extend(ch);
    ch.is_some()
}

// Raw text element (`<script>` / `<style>`): `<` inside it does not start a nested tag, and only its own name ends it.
fn skip_raw_text(text: &str, name: Name) -> &str {
    let end = if name == Name::Script { "</script" } else { "</style" };
    let is_end = |at: usize| (text.get(at..at + end.len())).is_some_and(|found| found.eq_ignore_ascii_case(end));
    let at = text.match_indices("</").map(|(at, _)| at).find(|&at| is_end(at));
    let after = at.and_then(|at| text[at + end.len()..].split_once('>'));
    after.map_or("", |(_, after)| after)
}

fn starts_tag(text: &str) -> bool {
    match text.as_bytes() {
        [b'<', b'/', name, ..] => name.is_ascii_alphabetic(),
        [b'<', name, ..] => name.is_ascii_alphabetic() || matches!(name, b'!' | b'?') && !text.starts_with("<!--"),
        _ => false,
    }
}

fn split_value(text: &str) -> (&str, &str) {
    for quote in ['"', '\''] {
        if let Some(quoted) = text.strip_prefix(quote) {
            return quoted.split_once(quote).unwrap_or((quoted, ""));
        }
    }
    let end = text.find(|ch: char| ch.is_ascii_whitespace());
    text.split_at(end.unwrap_or(text.len()))
}

// Finds the closing `>` of a tag, skipping `>` inside quoted attribute values (a quote inside an unquoted value is part
// of that value).
fn find_tag_end(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut at = 1;
    loop {
        match *bytes.get(at)? {
            b'>' => return Some(at),
            b'=' => {
                at += 1;
                while bytes.get(at)?.is_ascii_whitespace() {
                    at += 1;
                }
                if let quote @ (b'"' | b'\'') = bytes[at] {
                    at += text[at + 1..].find(char::from(quote))? + 2;
                } else {
                    at += bytes[at..]
                        .iter()
                        .position(|&byte| byte == b'>' || byte.is_ascii_whitespace())?;
                }
            }
            _ => at += 1,
        }
    }
}

fn read_tag(inside: &str) -> Tag<'_> {
    let (is_end, inside) = match inside.strip_prefix('/') {
        Some(inside) => (true, inside),
        None => (false, inside),
    };
    let end = inside.find(|ch: char| ch.is_ascii_whitespace() || ch == '/');
    let (name, attributes) = inside.split_at(end.unwrap_or(inside.len()));
    Tag {
        name: find_name(name),
        is_end,
        attributes,
    }
}

fn find_name(name: &str) -> Name {
    let mut lower = [0; MAX_NAME_BYTES];
    let Some(lower) = lower.get_mut(..name.len()) else {
        return Name::Other;
    };
    lower.copy_from_slice(name.as_bytes());
    lower.make_ascii_lowercase();
    match &*lower {
        b"a" => Name::Anchor,
        b"address" | b"article" | b"aside" | b"blockquote" | b"caption" | b"center" | b"dd" | b"dl" | b"dt"
        | b"fieldset" | b"figcaption" | b"figure" | b"footer" | b"form" | b"header" | b"legend" | b"main" | b"menu"
        | b"nav" | b"ol" | b"section" | b"table" | b"tbody" | b"tfoot" | b"thead" | b"tr" | b"ul" => Name::Block,
        b"b" | b"strong" => Name::Bold,
        b"br" => Name::Break,
        b"td" | b"th" => Name::Cell,
        b"code" => Name::Code,
        b"details" => Name::Details,
        b"div" => Name::Div,
        [b'h', level @ b'1'..=b'6'] => Name::Heading(*level - b'0'),
        b"img" => Name::Image,
        b"i" | b"em" => Name::Italic,
        b"li" => Name::Item,
        b"p" => Name::Paragraph,
        b"pre" => Name::Preformatted,
        b"hr" => Name::Rule,
        b"script" => Name::Script,
        b"sub" | b"sup" => Name::Small,
        b"style" => Name::Style,
        b"summary" => Name::Summary,
        _ => Name::Other,
    }
}
