#![forbid(unsafe_code)]

use std::net::Ipv4Addr;

use nak_abi::route::{RouteParts, split_route};

use super::ResolvedTarget;
use super::external::{MAIL_SCHEME, WEB_SCHEMES};
use crate::view::{GuestAddress, format_document_path};

const ELISION: &str = "...";
const NAK_SCHEME: &str = "nak://";
const MAX_KEPT_PART_LEN: usize = 3;
const FOLDER_SEPARATORS: [char; 2] = ['/', '\\'];
const ADDRESS_STEPS: [CutStep; 7] = [
    CutStep::Query,
    CutStep::Fragment,
    CutStep::MiddleSegments,
    CutStep::FirstSegment,
    CutStep::Path,
    CutStep::HeadUnits,
    CutStep::HeadChars,
];
const MAIL_STEPS: [CutStep; 3] = [CutStep::Query, CutStep::HeadUnits, CutStep::HeadChars];

#[rustfmt::skip]
pub struct AddressParts {
    scheme   : &'static str,
    head     : String,
    units    : HeadUnits,
    port     : String,
    path     : String,
    query    : Option<String>,
    fragment : Option<String>,
}

impl AddressParts {
    pub fn from_target(target: &ResolvedTarget) -> Self {
        match target {
            ResolvedTarget::Nak(GuestAddress::Remote(remote)) => {
                let text = remote.to_string();
                Self::from_web_address(NAK_SCHEME, &text[NAK_SCHEME.len()..])
            }
            ResolvedTarget::Nak(GuestAddress::File { path, route } | GuestAddress::Folder { folder: path, route }) => {
                let route = if route == "/" { "" } else { route };
                Self::from_local_address(path.display().to_string(), split_route(route))
            }
            ResolvedTarget::Nak(GuestAddress::Document { folder, route }) => {
                let parts = RouteParts {
                    path: "",
                    ..split_route(route)
                };
                Self::from_local_address(format_document_path(folder, route), parts)
            }
            ResolvedTarget::Nak(GuestAddress::Bundle { route }) => {
                Self::from_local_address(String::new(), split_route(route))
            }
            ResolvedTarget::External(url) => match url.strip_prefix(MAIL_SCHEME) {
                Some(rest) => {
                    let (recipients, query) = match rest.split_once('?') {
                        Some((recipients, query)) => (recipients, Some(query.to_owned())),
                        None => (rest, None),
                    };
                    Self {
                        scheme: MAIL_SCHEME,
                        head: recipients.to_owned(),
                        units: HeadUnits::Recipients,
                        port: String::new(),
                        path: String::new(),
                        query,
                        fragment: None,
                    }
                }
                None => {
                    let (scheme, rest) = (WEB_SCHEMES.iter())
                        .find_map(|(scheme, _)| Some((*scheme, url.strip_prefix(scheme)?)))
                        .unwrap_or_default();
                    Self::from_web_address(scheme, rest)
                }
            },
        }
    }

    pub fn format_whole(&self) -> String {
        self.format(PreviewCut::default())
    }

    /// The address preview at most `max_w` wide by `measure`, or its shortest form when none fits. The query and the
    /// fragment become `...` first, then the segments of the path from its middle, then the path, then the head from its
    /// left, so the scheme, the right end of a host and its port stay on screen at every width.
    pub fn format_address_preview(&self, max_w: i32, mut measure: impl FnMut(&str) -> i32) -> String {
        let mut measure_cut = |cut: PreviewCut| measure(&self.format(cut));
        let mut cut = PreviewCut::default();
        let mut width = measure_cut(cut);
        if width <= max_w {
            return self.format(cut);
        }
        let steps: &[CutStep] = if self.units == HeadUnits::Recipients {
            &MAIL_STEPS
        } else {
            &ADDRESS_STEPS
        };
        for &step in steps {
            let count = self.count_cuts(step);
            if count == 0 {
                continue;
            }
            let shortest = step.apply(cut, count);
            let shortest_w = measure_cut(shortest);
            // A step whose shortest cut is not narrower, such as a tail of /b that would become /..., stays out, so the
            // steps after it measure the narrower text
            if shortest_w >= width {
                continue;
            }
            if shortest_w > max_w {
                cut = shortest;
                width = shortest_w;
                continue;
            }
            // @INVARIANT Each cut of a step removes one more part, so the cuts after one that fits fit too
            let (mut low, mut high) = (1, count);
            while low < high {
                let middle = (low + high) / 2;
                if measure_cut(step.apply(cut, middle)) <= max_w {
                    high = middle;
                } else {
                    low = middle + 1;
                }
            }
            return self.format(step.apply(cut, high));
        }
        self.format(cut)
    }

    fn from_local_address(head: String, parts: RouteParts<'_>) -> Self {
        Self {
            scheme: "",
            head,
            units: HeadUnits::Folders,
            port: String::new(),
            path: parts.path.to_owned(),
            query: parts.query.map(str::to_owned),
            fragment: parts.fragment.map(str::to_owned),
        }
    }

    // The address after its scheme, which `RemoteAddress` and the web parser both write with a path that starts with /
    fn from_web_address(scheme: &'static str, rest: &str) -> Self {
        let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        let (authority, tail) = rest.split_at(authority_end);
        let host_end = match authority.find(']') {
            Some(bracket) => bracket + 1,
            None => authority.find(':').unwrap_or(authority.len()),
        };
        let (host, port) = authority.split_at(host_end);
        let is_literal = host.starts_with('[') || host.parse::<Ipv4Addr>().is_ok();
        let parts = split_route(tail);
        Self {
            scheme,
            head: host.to_owned(),
            units: if is_literal {
                HeadUnits::Whole
            } else {
                HeadUnits::Labels
            },
            port: port.to_owned(),
            path: parts.path.to_owned(),
            query: parts.query.map(str::to_owned),
            fragment: parts.fragment.map(str::to_owned),
        }
    }

    fn count_cuts(&self, step: CutStep) -> usize {
        let is_long = |part: &Option<String>| part.as_ref().is_some_and(|part| part.len() > MAX_KEPT_PART_LEN);
        let segments = self.collect_segments().len();
        match step {
            CutStep::Query => usize::from(is_long(&self.query)),
            CutStep::Fragment => usize::from(is_long(&self.fragment)),
            CutStep::MiddleSegments => segments.saturating_sub(2),
            CutStep::FirstSegment => usize::from(segments >= 2),
            CutStep::Path => usize::from(self.has_tail()),
            CutStep::HeadUnits => match self.units {
                HeadUnits::Recipients => self.head.split(',').count().saturating_sub(2),
                HeadUnits::Labels | HeadUnits::Folders => self.find_separators().count(),
                HeadUnits::Whole => 0,
            },
            CutStep::HeadChars => self.find_last_unit().chars().count(),
        }
    }

    fn format(&self, cut: PreviewCut) -> String {
        let mut text = String::from(self.scheme);
        self.write_head(&mut text, cut.head);
        text.push_str(&self.port);
        let segments = self.collect_segments();
        match cut.path {
            PathCut::Gone if self.has_tail() => {
                text.push('/');
                text.push_str(ELISION);
                return text;
            }
            PathCut::Middle(count) => {
                let mut segments = segments.iter();
                text.push('/');
                text.push_str(segments.next().copied().unwrap_or_default());
                text.push('/');
                text.push_str(ELISION);
                for segment in segments.skip(count) {
                    text.push('/');
                    text.push_str(segment);
                }
                self.write_trailing_slash(&mut text);
            }
            PathCut::Last => {
                text.push('/');
                text.push_str(ELISION);
                text.push('/');
                text.push_str(segments.last().copied().unwrap_or_default());
                self.write_trailing_slash(&mut text);
            }
            PathCut::Whole | PathCut::Gone => text.push_str(&self.path),
        }
        for (mark, part, is_cut) in [
            ('?', &self.query, cut.is_query_cut),
            ('#', &self.fragment, cut.is_fragment_cut),
        ] {
            if let Some(part) = part {
                text.push(mark);
                text.push_str(if is_cut { ELISION } else { part });
            }
        }
        text
    }

    fn write_head(&self, text: &mut String, cut: HeadCut) {
        let head = self.head.as_str();
        match (cut, self.units) {
            (HeadCut::Whole, _) => text.push_str(head),
            (HeadCut::Units(count), HeadUnits::Recipients) => {
                let mut recipients = head.split(',');
                text.push_str(recipients.next().unwrap_or_default());
                text.push(',');
                text.push_str(ELISION);
                for recipient in recipients.skip(count) {
                    text.push(',');
                    text.push_str(recipient);
                }
            }
            (HeadCut::Units(count), units) => {
                let separator = self.find_separators().nth(count - 1).unwrap_or(0);
                let kept_from = if units == HeadUnits::Labels {
                    separator + 1
                } else {
                    separator
                };
                text.push_str(ELISION);
                text.push_str(&head[kept_from..]);
            }
            (HeadCut::Chars(count), _) => {
                let unit = self.find_last_unit();
                let mut kept_from = (unit.char_indices()).nth(count - 1).map_or(unit.len(), |(at, _)| at);
                // A cut inside a %XX escape of a recipient moves to its end, so the text does not show half of an escape
                let escape_end = (unit[..kept_from].rfind('%'))
                    .filter(|_| self.units == HeadUnits::Recipients)
                    .map(|percent| percent + 3)
                    .filter(|&end| kept_from < end)
                    .filter(|&end| {
                        unit.as_bytes()
                            .get(end - 2..end)
                            .is_some_and(|pair| pair.iter().all(u8::is_ascii_hexdigit))
                    });
                if let Some(end) = escape_end {
                    kept_from = end;
                }
                text.push_str(ELISION);
                text.push_str(&unit[kept_from..]);
            }
        }
    }

    fn find_separators(&self) -> impl Iterator<Item = usize> + '_ {
        let separators: &[char] = match self.units {
            HeadUnits::Labels => &['.'],
            HeadUnits::Folders => &FOLDER_SEPARATORS,
            HeadUnits::Recipients => &[','],
            HeadUnits::Whole => &[],
        };
        self.head.match_indices(separators).map(|(at, _)| at)
    }

    fn find_last_unit(&self) -> &str {
        let start = self.find_separators().last().map_or(0, |at| at + 1);
        &self.head[start..]
    }

    fn collect_segments(&self) -> Vec<&str> {
        let path = self.path.trim_matches('/');
        if path.is_empty() {
            return Vec::new();
        }
        path.split('/').collect()
    }

    fn write_trailing_slash(&self, text: &mut String) {
        if self.path.len() > 1 && self.path.ends_with('/') {
            text.push('/');
        }
    }

    fn has_tail(&self) -> bool {
        !matches!(self.path.as_str(), "" | "/") || self.query.is_some() || self.fragment.is_some()
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum HeadUnits {
    /// A DNS name loses its labels from the left, so its right end stays.
    Labels,
    /// A file path loses its folders from the left, so the file name stays.
    Folders,
    /// The recipients of a mail address lose the ones in the middle.
    Recipients,
    /// An IP literal loses characters at its left only.
    Whole,
}

#[derive(Copy, Clone)]
enum CutStep {
    Query,
    Fragment,
    MiddleSegments,
    FirstSegment,
    Path,
    HeadUnits,
    HeadChars,
}

impl CutStep {
    fn apply(self, cut: PreviewCut, count: usize) -> PreviewCut {
        match self {
            Self::Query => PreviewCut {
                is_query_cut: true,
                ..cut
            },
            Self::Fragment => PreviewCut {
                is_fragment_cut: true,
                ..cut
            },
            Self::MiddleSegments => PreviewCut {
                path: PathCut::Middle(count),
                ..cut
            },
            Self::FirstSegment => PreviewCut {
                path: PathCut::Last,
                ..cut
            },
            Self::Path => PreviewCut {
                path: PathCut::Gone,
                ..cut
            },
            Self::HeadUnits => PreviewCut {
                head: HeadCut::Units(count),
                ..cut
            },
            Self::HeadChars => PreviewCut {
                head: HeadCut::Chars(count),
                ..cut
            },
        }
    }
}

#[derive(Copy, Clone, Default)]
struct PreviewCut {
    is_query_cut: bool,
    is_fragment_cut: bool,
    path: PathCut,
    head: HeadCut,
}

#[derive(Copy, Clone, Default)]
enum PathCut {
    #[default]
    Whole,
    /// The segments after the first one, this many of them, as one `...`.
    Middle(usize),
    /// Every segment before the last one as one `...`.
    Last,
    /// The path, the query and the fragment as `/...`.
    Gone,
}

#[derive(Copy, Clone, Default)]
enum HeadCut {
    #[default]
    Whole,
    /// This many labels, folders or recipients as one `...`.
    Units(usize),
    /// Every unit before the last one, and one less than this many characters at the left of the last one, as one `...`.
    Chars(usize),
}

#[cfg(test)]
mod tests;
