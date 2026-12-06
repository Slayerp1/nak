#![forbid(unsafe_code)]

pub(crate) const MAX_COMMENT_BYTES: usize = 280;
pub(crate) const WORD_LIST: &str = include_str!("../../wordlist.txt");

const _: () = assert!(MAX_COMMENT_BYTES == 280);
const SPACES: &[u8] = b" \t\n\r\x0b\x0c";
const EDGE_PUNCTUATION: &[u8] = b"()[]{}<>\"',.;:!?";

pub(crate) enum Refusal<'a> {
    Empty,
    TooLong,
    Link(&'a str),
    Email(&'a str),
    Word,
}

pub(crate) fn judge<'a>(text: &'a str, list: &str) -> Option<Refusal<'a>> {
    let bytes = text.as_bytes();
    if bytes.iter().all(|byte| SPACES.contains(byte)) {
        return Some(Refusal::Empty);
    }
    if bytes.len() > MAX_COMMENT_BYTES {
        return Some(Refusal::TooLong);
    }
    for token in text.split(|c: char| c.is_ascii() && SPACES.contains(&(c as u8))) {
        let token = trim_punctuation(token);
        if token.is_empty() {
            continue;
        }
        if let Some(refusal) = find_address(token, list) {
            return Some(refusal);
        }
    }
    let mut start = None;
    for (at, byte) in bytes.iter().enumerate() {
        match (byte.is_ascii_alphanumeric(), start) {
            (true, None) => start = Some(at),
            (false, Some(from)) => {
                if is_blocked_word(&bytes[from..at], list) {
                    return Some(Refusal::Word);
                }
                start = None;
            }
            _ => {}
        }
    }
    if let Some(from) = start
        && is_blocked_word(&bytes[from..], list)
    {
        return Some(Refusal::Word);
    }
    None
}

pub(crate) fn write_reason(refusal: &Refusal, out: &mut impl core::fmt::Write) -> core::fmt::Result {
    match refusal {
        Refusal::Empty => out.write_str("Comment refused because it is empty."),
        Refusal::TooLong => out.write_str("Comment refused because it is longer than 280 bytes."),
        Refusal::Link(token) => write!(out, "Comment refused because it contains the link {token}."),
        Refusal::Email(token) => write!(out, "Comment refused because it contains the email address {token}."),
        Refusal::Word => out.write_str("Comment refused because it contains a blocked word."),
    }
}

fn trim_punctuation(token: &str) -> &str {
    token.trim_matches(|c: char| c.is_ascii() && EDGE_PUNCTUATION.contains(&(c as u8)))
}

fn find_address<'a>(token: &'a str, list: &str) -> Option<Refusal<'a>> {
    let bytes = token.as_bytes();
    if bytes.windows(3).any(|window| window == b"://") {
        return Some(Refusal::Link(token));
    }
    if bytes.len() >= 4 && bytes[..4].eq_ignore_ascii_case(b"www.") {
        return Some(Refusal::Link(token));
    }
    if let Some(at) = bytes.iter().rposition(|&byte| byte == b'@')
        && at > 0
        && is_domain(&bytes[at + 1..], list)
    {
        return Some(Refusal::Email(token));
    }
    let host_end = bytes.iter().position(|&byte| byte == b'/').unwrap_or(bytes.len());
    if is_domain(&bytes[..host_end], list) {
        return Some(Refusal::Link(token));
    }
    None
}

fn is_domain(host: &[u8], list: &str) -> bool {
    let mut labels = 0;
    let mut last: &[u8] = &[];
    for label in host.split(|&byte| byte == b'.') {
        let is_label = !label.is_empty() && label.iter().all(|byte| byte.is_ascii_alphanumeric() || *byte == b'-');
        if !is_label {
            return false;
        }
        labels += 1;
        last = label;
    }
    labels >= 2 && read_section(list, "[tlds]").any(|tld| tld.as_bytes().eq_ignore_ascii_case(last))
}

fn is_blocked_word(word: &[u8], list: &str) -> bool {
    read_section(list, "[words]").any(|entry| match entry.strip_suffix('*') {
        Some(prefix) => word.len() >= prefix.len() && word[..prefix.len()].eq_ignore_ascii_case(prefix.as_bytes()),
        None => word.eq_ignore_ascii_case(entry.as_bytes()),
    })
}

fn read_section<'a>(list: &'a str, header: &'a str) -> impl Iterator<Item = &'a str> {
    let mut is_inside = false;
    list.lines().filter_map(move |line| {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            return None;
        }
        if line.starts_with('[') {
            is_inside = line == header;
            return None;
        }
        is_inside.then_some(line)
    })
}
