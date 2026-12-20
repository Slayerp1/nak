//! Link and picture target resolution relative to a page route, plus GitHub-style bare web URL detection.

use alloc::borrow::Cow;
use alloc::string::String;
use alloc::vec;
use core::ops::Range;

use nak_abi::nak_file::{NAK_FILE_SUFFIX, is_forbidden_metadata_char};
use nak_abi::route::{RouteParts, decode_percent, split_route, write_encoded_file_path, write_percent_encoded};
use nak_abi::wire::MAX_ROUTE_BYTES;

pub const WWW_SCHEME: &str = "http://";
const WWW: &str = "www";
const WEB_SCHEMES: [&str; 2] = ["https", "http"];
const MAX_HOST_BYTES: usize = 253;
const PAGE_ENDS: [&str; 3] = [".md", "/index.md", "/README.md"];
/// The end of a link to the built page of a chapter, as mdBook sources write it.
const BUILT_PAGE_END: &str = ".html";
const TRAILING_MARKS: [char; 8] = ['?', '!', '.', ',', ':', '*', '_', '~'];

/// Resolves `target` relative to `page` and appends the result to `out`. Relative paths become routes within the open
/// folder, and `.nak` targets become `nak:` app targets. Returns `false` without writing for empty targets, scheme-relative
/// `//host` URLs, paths escaping above the folder root, or segments whose `%XX` escapes do not give a file name.
pub fn write_target(out: &mut String, page: &str, target: &str) -> bool {
    if target.starts_with(['#', '?']) || has_scheme(target) {
        push_encoded(out, target);
        return true;
    }
    let parts = split_route(target);
    let start = out.len();
    if !write_path(out, page, parts.path) {
        return false;
    }
    if ends_with_ignore_case(out, NAK_FILE_SUFFIX) {
        out.truncate(out.len() - NAK_FILE_SUFFIX.len());
        out.insert_str(start, "nak:");
    }
    push_query_and_fragment(out, parts);
    true
}

/// Resolves local picture `target` relative to `page` and appends the path to `out`. Returns `false` for URLs with a
/// scheme or paths outside the open folder.
pub fn write_picture_path(out: &mut String, page: &str, target: &str) -> bool {
    !has_scheme(target) && write_path(out, page, split_route(target).path)
}

/// Returns the `tries`-th fallback page path when no file exists at `path` (`.md`, `/index.md`, `/README.md`, or
/// `.md` in place of `.html`).
pub fn find_page_path(path: &str, tries: usize) -> Option<String> {
    let (folder, ends) = split_page_ends(path);
    Some([folder, ends.get(tries)?].concat())
}

pub fn can_open(path: &str, page: &str) -> bool {
    let (folder, ends) = split_page_ends(path);
    path == page || page.strip_prefix(folder).is_some_and(|end| ends.contains(&end))
}

pub fn write_email_target(out: &mut String, _page: &str, address: &str) -> bool {
    out.push_str("mailto:");
    push_encoded(out, address);
    true
}

/// Finds the first bare web address in `text` starting at byte `from` using GitHub autolink rules, returning its byte range
/// and `true` if it starts with `www.` without a scheme. Each candidate consumes one attempt from `tries`.
pub fn find_web_address(text: &str, from: usize, tries: &mut u32) -> Option<(Range<usize>, bool)> {
    let bytes = text.as_bytes();
    let mut next = from;
    while let Some(len) = bytes[next..].iter().position(|byte| matches!(byte, b':' | b'.')) {
        let at = next + len;
        let byte = bytes[at];
        next = at + 1;
        let (name_len, rest_at) = match byte {
            b':' if bytes[at..].starts_with(b"://") => {
                let Some(scheme) = WEB_SCHEMES
                    .iter()
                    .find(|scheme| ends_with_ignore_case(&text[..at], scheme))
                else {
                    continue;
                };
                (scheme.len(), at + 3)
            }
            b'.' if ends_with_ignore_case(&text[..at], WWW) => (WWW.len(), at + 1),
            _ => continue,
        };
        let start = at - name_len;
        let is_open =
            start == 0 || matches!(bytes[start - 1], b'*' | b'_' | b'~' | b'(') || is_space_before(text, start);
        if start < from || !is_open {
            continue;
        }
        *tries = tries.checked_sub(1)?;
        if !has_valid_host(&text[rest_at..], byte == b'.') {
            continue;
        }
        let end = find_address_end(text, start);
        if end > rest_at && end - start <= MAX_ROUTE_BYTES - WWW_SCHEME.len() {
            return Some((start..end, byte == b'.'));
        }
        next = next.max(end);
    }
    None
}

fn write_path(out: &mut String, page: &str, path: &str) -> bool {
    let start = out.len();
    if path.is_empty() || path.starts_with("//") {
        return false;
    }
    if !path.starts_with('/') {
        let folder_end = page.rfind('/').unwrap_or_default();
        out.push_str(&page[..folder_end]);
    }
    let mut ends_in_folder = false;
    for segment in path.split('/') {
        let Some(segment) = decode_segment(segment) else {
            out.truncate(start);
            return false;
        };
        ends_in_folder = matches!(&*segment, "" | "." | "..");
        match &*segment {
            "" | "." => {}
            ".." => match out[start..].rfind('/') {
                Some(at) => out.truncate(start + at),
                None => {
                    out.truncate(start);
                    return false;
                }
            },
            name => {
                out.push('/');
                // The canonical route form of site asset indexes and folder reads.
                let _ = write_encoded_file_path(out, name);
            }
        }
    }
    if ends_in_folder {
        out.push('/');
    }
    true
}

// Reject percent-escapes that decode to path separators or invalid UTF-8, matching folder reads.
fn decode_segment(segment: &str) -> Option<Cow<'_, str>> {
    if !segment.contains(['%', '\\']) {
        return Some(Cow::Borrowed(segment));
    }
    let mut bytes = vec![0; segment.len()];
    let len = decode_percent(segment, &mut bytes)?.len();
    bytes.truncate(len);
    let name = String::from_utf8(bytes).ok()?;
    (!name.contains(['/', '\\'])).then_some(Cow::Owned(name))
}

fn split_page_ends(path: &str) -> (&str, &'static [&'static str]) {
    if let Some(page) = path.strip_suffix(BUILT_PAGE_END) {
        return (page, &PAGE_ENDS[..1]);
    }
    match path.strip_suffix('/') {
        Some("") => (path, &[]),
        Some(folder) => (folder, &PAGE_ENDS[1..]),
        None if path.rsplit('/').next().is_some_and(|name| name.contains('.')) => (path, &[]),
        None => (path, &PAGE_ENDS),
    }
}

fn push_query_and_fragment(out: &mut String, parts: RouteParts<'_>) {
    for (mark, part) in [('?', parts.query), ('#', parts.fragment)] {
        if let Some(part) = part {
            out.push(mark);
            push_encoded(out, part);
        }
    }
}

// Encodes characters rejected by route validation while preserving valid existing `%XX` escapes.
fn push_encoded(out: &mut String, text: &str) {
    if text.bytes().all(|byte| byte.is_ascii_graphic() && byte != b'%') {
        out.push_str(text);
        return;
    }
    for (at, ch) in text.char_indices() {
        let is_lone_percent = ch == '%'
            && !(text.as_bytes()[at + 1..].first_chunk::<2>())
                .is_some_and(|pair| pair.iter().all(u8::is_ascii_hexdigit));
        if is_lone_percent || ch.is_whitespace() || is_forbidden_metadata_char(ch) {
            let _ = write_percent_encoded(out, ch.encode_utf8(&mut [0; 4]).as_bytes());
        } else {
            out.push(ch);
        }
    }
}

fn has_scheme(target: &str) -> bool {
    let end = target.find([':', '/', '?', '#']).unwrap_or(target.len());
    target[end..].starts_with(':')
        && target.starts_with(|ch: char| ch.is_ascii_alphabetic())
        && (target[..end].bytes()).all(|byte| byte.is_ascii_alphanumeric() || b"+-.".contains(&byte))
}

fn ends_with_ignore_case(text: &str, end: &str) -> bool {
    let bytes = text.as_bytes();
    (bytes.len().checked_sub(end.len())).is_some_and(|at| bytes[at..].eq_ignore_ascii_case(end.as_bytes()))
}

fn is_space_before(text: &str, at: usize) -> bool {
    text[..at].chars().next_back().is_some_and(char::is_whitespace)
}

// The last two host labels cannot contain `_`, and bare `www.` addresses require at least one dot after `www.`.
fn has_valid_host(rest: &str, needs_dot: bool) -> bool {
    let is_end = |ch: char| !ch.is_alphanumeric() && !matches!(ch, '-' | '_' | '.');
    let rest = &rest[..rest.floor_char_boundary(MAX_HOST_BYTES)];
    let host = rest.split(is_end).next().unwrap_or_default().trim_end_matches('.');
    let mut names = host.rsplit('.');
    let is_valid = |name: &str| !name.is_empty() && !name.contains('_');
    names.next().is_some_and(is_valid) && names.next().map_or(!needs_dot, is_valid)
}

fn find_address_end(text: &str, start: usize) -> usize {
    let is_end = |ch: char| ch.is_whitespace() || ch == '<';
    let end = text[start..].find(is_end).map_or(text.len(), |len| start + len);
    let mut address = &text[start..end];
    let mut unopened = address
        .matches(')')
        .count()
        .saturating_sub(address.matches('(').count());
    loop {
        let cut = address.trim_end_matches(TRAILING_MARKS);
        let cut = match cut.as_bytes().last() {
            Some(b')') if unopened > 0 => {
                unopened -= 1;
                &cut[..cut.len() - 1]
            }
            _ => cut,
        };
        if cut.len() == address.len() {
            return start + cut.len();
        }
        address = cut;
    }
}
