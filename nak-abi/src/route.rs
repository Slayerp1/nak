//! The route of an app, the path after its `/<slug>` with the query and the fragment, and the one check that the text
//! of every route passes before a client sends it or a guest reads it.

use core::fmt;

use crate::nak_file::is_forbidden_metadata_char;
use crate::wire::MAX_ROUTE_BYTES;

const NAK_SCHEME: &str = "nak:";
const UNRESERVED_MARKS: &[u8] = b"-._~";

/// The path, the query and the fragment of a route, as `split_route` finds them.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct RouteParts<'a> {
    /// The text before the first `?` or `#`, empty when the route starts with one of them.
    pub path: &'a str,
    /// The text between the first `?` and the first `#`, without the `?`, when a `?` comes before any `#`.
    pub query: Option<&'a str>,
    /// The text after the first `#`, without the `#`.
    pub fragment: Option<&'a str>,
}

impl RouteParts<'_> {
    /// Refuses more than `MAX_ROUTE_BYTES` bytes, whitespace or a character `is_forbidden_metadata_char` refuses, a
    /// `.`, `..` or empty segment of the path, with `%2e` read as `.`, and a `\`, `%2f` or `%5c` in the path. A `.`,
    /// a `..`, a `//` or an escaped separator in the query or the fragment passes.
    pub fn validate(&self) -> Result<(), RouteError> {
        let query_len = self.query.map_or(0, |query| query.len() + 1);
        let fragment_len = self.fragment.map_or(0, |fragment| fragment.len() + 1);
        if self.path.len() + query_len + fragment_len > MAX_ROUTE_BYTES {
            return Err(RouteError::TooLong);
        }
        let refused = [Some(self.path), self.query, self.fragment]
            .into_iter()
            .flatten()
            .flat_map(str::chars)
            .find(|&ch| ch.is_whitespace() || is_forbidden_metadata_char(ch));
        if let Some(ch) = refused {
            return Err(RouteError::Character(ch));
        }
        // @SECURITY A `.` segment, or its escaped form `%2e`, would let `/./doom` reach the root app of a server and
        // `/./admin` pass the prefix test of a guest on its route.
        if self.path.split('/').any(is_dot_segment) {
            return Err(RouteError::DotSegment);
        }
        if self.path.contains("//") {
            return Err(RouteError::EmptySegment);
        }
        // @SECURITY A backend that reads `\` or an escaped slash as a separator turns `/api/..\admin` into a path
        // outside the prefix that a server matched
        if self.path.contains('\\') || holds_escaped_separator(self.path) {
            return Err(RouteError::Separator);
        }
        Ok(())
    }
}

impl fmt::Display for RouteParts<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.path)?;
        if let Some(query) = self.query {
            write!(f, "?{query}")?;
        }
        if let Some(fragment) = self.fragment {
            write!(f, "#{fragment}")?;
        }
        Ok(())
    }
}

/// Why `RouteParts::validate` refuses a route.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum RouteError {
    /// The path, the query and the fragment with their `?` and `#` pass `MAX_ROUTE_BYTES` bytes.
    TooLong,
    /// The first whitespace character, or the first character `is_forbidden_metadata_char` refuses.
    Character(char),
    /// The path holds a `.` or `..` segment, each dot written as `.` or as `%2e` in either case.
    DotSegment,
    /// The path holds an empty segment between two slashes.
    EmptySegment,
    /// The path holds a `\`, or a `/` or `\` escaped as `%2f` or `%5c` in either case.
    Separator,
}

/// What a link target names, by the start of its text.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum LinkKind<'a> {
    /// A target that starts with `/`, `?` or `#`, a route of the app on screen.
    Route(RouteParts<'a>),
    /// A target of the `nak` scheme with one slash, a path from the root of the same server. Its parts start at that
    /// slash.
    App(RouteParts<'a>),
    /// A target of the `nak` scheme with two slashes, an address of any server. It holds the whole text.
    Remote(&'a str),
    /// Any other target.
    Other,
}

/// Writes the path a server receives for the app `slug` at the guest route `route`. A route whose path is `/` gives
/// `/<slug>` and the rest of the route after its `/`, any other gives `/<slug>` and the route, and slug `""` gives the
/// route.
pub fn write_app_route(out: &mut impl fmt::Write, slug: &str, route: &str) -> fmt::Result {
    if slug.is_empty() {
        return out.write_str(route);
    }
    write!(out, "/{slug}")?;
    if split_route(route).path == "/" {
        out.write_str(&route[1..])
    } else {
        out.write_str(route)
    }
}

/// Sorts `target` by its start. The `nak` scheme is read in any ASCII case, two slashes after it before one.
pub fn classify_link_target(target: &str) -> LinkKind<'_> {
    if target.starts_with(['/', '?', '#']) {
        return LinkKind::Route(split_route(target));
    }
    let after_scheme = target
        .get(..NAK_SCHEME.len())
        .filter(|scheme| scheme.eq_ignore_ascii_case(NAK_SCHEME))
        .map(|_| &target[NAK_SCHEME.len()..]);
    match after_scheme {
        Some(rest) if rest.starts_with("//") => LinkKind::Remote(target),
        Some(rest) if rest.starts_with('/') => LinkKind::App(split_route(rest)),
        _ => LinkKind::Other,
    }
}

/// Splits `route` at its first `#` for the fragment, then at the first `?` before it for the query. The parts joined
/// again with their `?` and `#` give `route` back.
pub fn split_route(route: &str) -> RouteParts<'_> {
    let (rest, fragment) = match route.split_once('#') {
        Some((rest, fragment)) => (rest, Some(fragment)),
        None => (route, None),
    };
    let (path, query) = match rest.split_once('?') {
        Some((path, query)) => (path, Some(query)),
        None => (rest, None),
    };
    RouteParts { path, query, fragment }
}

/// The path after `/<slug>`, or `None` when `/<slug>` is not followed by the end of the path or a `/`. An empty slug,
/// the root app of a server, takes the whole path.
pub fn strip_slug<'a>(path: &'a str, slug: &str) -> Option<&'a str> {
    if slug.is_empty() {
        return Some(if path.is_empty() { "/" } else { path });
    }
    let rest = path.strip_prefix('/')?.strip_prefix(slug)?;
    if rest.is_empty() {
        Some("/")
    } else if rest.starts_with('/') {
        Some(rest)
    } else {
        None
    }
}

/// Splits a query (the part of a route after its `?`) into its `key=value` pairs on `&`, skipping empty pairs.
/// A pair without `=` has an empty value, and both halves stay percent-encoded for `decode_percent`.
pub fn split_query_params(query: &str) -> impl Iterator<Item = (&str, &str)> {
    query
        .split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| pair.split_once('=').unwrap_or((pair, "")))
}

/// Decodes the `%XX` escapes of `raw` into `out` and returns the decoded bytes, or `None` when `out` is shorter than
/// `raw`. A `%` without two hex digits after it stays a literal byte, the rule of the WHATWG URL standard.
#[expect(
    clippy::indexing_slicing,
    reason = "written stays at most read, below bytes.len(), the length of out"
)]
pub fn decode_percent<'a>(raw: &str, out: &'a mut [u8]) -> Option<&'a [u8]> {
    let bytes = raw.as_bytes();
    let out = out.get_mut(..bytes.len())?;
    let mut read = 0;
    let mut written = 0;
    while let Some(&byte) = bytes.get(read) {
        let escaped = if byte == b'%' {
            bytes
                .get(read + 1..)
                .and_then(<[u8]>::first_chunk)
                .and_then(parse_hex_pair)
        } else {
            None
        };
        match escaped {
            Some(value) => {
                out[written] = value;
                read += 3;
            }
            None => {
                out[written] = byte;
                read += 1;
            }
        }
        written += 1;
    }
    Some(&out[..written])
}

/// Writes `bytes` with `A-Za-z0-9` and `-._~` kept and every other byte as `%XX` in uppercase, the unreserved set of
/// RFC 3986. A space becomes `%20`, since `decode_percent` keeps a `+` as it is.
pub fn write_percent_encoded(out: &mut impl fmt::Write, bytes: &[u8]) -> fmt::Result {
    for &byte in bytes {
        if byte.is_ascii_alphanumeric() || UNRESERVED_MARKS.contains(&byte) {
            out.write_char(char::from(byte))?;
        } else {
            write!(out, "%{byte:02X}")?;
        }
    }
    Ok(())
}

/// Encodes a `/`-separated file path as a route path, escaping route-forbidden characters along with `%`, `?`, and `#`
/// as `%XX` so the route round-trips back to the same file.
pub fn write_encoded_file_path(out: &mut impl fmt::Write, path: &str) -> fmt::Result {
    let is_plain = |byte: u8| byte.is_ascii_graphic() && !matches!(byte, b'%' | b'?' | b'#');
    if path.bytes().all(is_plain) {
        return out.write_str(path);
    }
    for ch in path.chars() {
        if ch.is_whitespace() || is_forbidden_metadata_char(ch) || matches!(ch, '%' | '?' | '#') {
            for byte in ch.encode_utf8(&mut [0; 4]).bytes() {
                write!(out, "%{byte:02X}")?;
            }
        } else {
            out.write_char(ch)?;
        }
    }
    Ok(())
}

fn is_dot_segment(segment: &str) -> bool {
    let is_dot = |part: &str| part == "." || part.eq_ignore_ascii_case("%2e");
    is_dot(segment)
        || [1, 3]
            .into_iter()
            .any(|at| segment.get(..at).is_some_and(is_dot) && segment.get(at..).is_some_and(is_dot))
}

fn holds_escaped_separator(path: &str) -> bool {
    (path.as_bytes().windows(3)).any(|window| matches!(window, [b'%', b'2', b'f' | b'F'] | [b'%', b'5', b'c' | b'C']))
}

fn parse_hex_pair(&[high, low]: &[u8; 2]) -> Option<u8> {
    let high = char::from(high).to_digit(16)?;
    let low = char::from(low).to_digit(16)?;
    Some((high * 16 + low) as u8)
}

#[cfg(test)]
mod tests;
