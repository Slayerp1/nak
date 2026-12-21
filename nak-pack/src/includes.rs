//! Expands `{{#include}}` and `{{#rustdoc_include}}` directives in mdBook pages. Included files must lie inside the
//! folder containing `book.toml` and pass [`crate::site`] path checks.

use std::fs::{self, Metadata};
use std::io::Read;
use std::ops::RangeInclusive;
use std::path::{Component, Path, PathBuf};

use crate::pages::MENU_FILE_NAME;
use crate::site::{find_relative_path, is_inside_canonical, is_safe_segment, open_regular_file, resolve_site_file};

/// Maximum page size read for include expansion.
pub const MAX_PAGE_BYTES: u64 = 16 * 1024 * 1024;
/// Combined read and write byte limit across all includes on a single page.
const MAX_INCLUDE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_INCLUDES: usize = 256;
const MAX_DEPTH: usize = 10;
const MAX_MISSING_FOLDERS: usize = 32;
const MAX_BOOK_FILE_BYTES: u64 = 64 * 1024;
const BOOK_FILE_NAME: &str = "book.toml";
const DEFAULT_SRC: &str = "src";
const DIRECTIVE_START: &str = "{{#";
const DIRECTIVE_END: &str = "}}";
const ANCHOR_START: &str = "ANCHOR:";
const ANCHOR_END: &str = "ANCHOR_END:";
const OUTSIDE_BOOK: &str = "is outside the folder containing book.toml";
const NOT_OPENED: &str = "is missing or not allowed";

#[derive(Debug, Default)]
pub struct ExpandedPage {
    pub text: String,
    /// Joined path of each in-book include and its metadata captured before opening (`None` when missing).
    pub files: Vec<(PathBuf, Option<Metadata>)>,
    /// Output line range of each top-level include in `text`, paired with the include's source line.
    pub ranges: Vec<(RangeInclusive<usize>, usize)>,
    /// Source line and reason for each include left unexpanded, including nested ones.
    pub failures: Vec<(usize, String)>,
}

/// Expands includes in `source` for the page at canonical path `page`. Returns `None` when `source` contains no `{{#`,
/// when `page` is `SUMMARY.md`, or when `page` lies outside a book's `src` directory.
pub fn expand_includes(page: &Path, source: &str) -> Option<ExpandedPage> {
    if !source.contains(DIRECTIVE_START) || page.file_name()? == MENU_FILE_NAME {
        return None;
    }
    let page_folder = page.parent()?;
    let book = page_folder
        .ancestors()
        .find(|folder| folder.join(BOOK_FILE_NAME).is_file())?;
    if !page.starts_with(fs::canonicalize(build_src_path(book)?).ok()?) {
        return None;
    }
    let mut folder = String::new();
    for component in page_folder.strip_prefix(book).ok()?.components() {
        folder.push('/');
        folder.push_str(component.as_os_str().to_str()?);
    }
    let mut expander = Expander {
        book,
        page: ExpandedPage::default(),
        open_files: vec![page.to_path_buf()],
        bytes_left: MAX_INCLUDE_BYTES,
        includes_left: MAX_INCLUDES,
        line: 0,
        added_lines: 0,
    };
    let text = expander.expand(&folder, source);
    Some(ExpandedPage { text, ..expander.page })
}

/// Returns the book's `src` directory under `folder` when it contains `SUMMARY.md`, or `None` if `folder` has no
/// `book.toml` or `src` resolves outside `folder` (including via symlinks).
pub fn find_book_src(folder: &Path) -> Option<PathBuf> {
    let src = build_src_path(folder)?;
    let is_accepted = is_in_book(&fs::canonicalize(&src).ok()?, &fs::canonicalize(folder).ok()?);
    (is_accepted && src.join(MENU_FILE_NAME).is_file()).then_some(src)
}

#[rustfmt::skip]
struct Expander<'a> {
    /// Canonical directory containing `book.toml`.
    book          : &'a Path,
    page          : ExpandedPage,
    /// Canonical paths of the page and currently open includes, innermost last.
    open_files    : Vec<PathBuf>,
    bytes_left    : u64,
    includes_left : usize,
    /// Current 1-based line in the top-level page.
    line          : usize,
    added_lines   : usize,
}

impl Expander<'_> {
    /// Expands `source`, resolving include paths relative to `folder` (a book-relative path such as `/src/guide`).
    // @SECURITY Scans forward once per line and stops at the first unclosed directive so repeated marks stay linear.
    fn expand(&mut self, folder: &str, source: &str) -> String {
        let is_page = self.open_files.len() == 1;
        let mut text = String::with_capacity(source.len());
        for line in strip_byte_order_mark(source).split_inclusive('\n') {
            self.line += usize::from(is_page);
            let mut line_start = text.len();
            let mut rest = line;
            while let Some((before, link)) = rest.split_once(DIRECTIVE_START) {
                if let Some(before) = before.strip_suffix('\\') {
                    if link.contains(DIRECTIVE_END) {
                        text.push_str(before);
                        text.push_str(DIRECTIVE_START);
                        rest = link;
                    }
                    break;
                }
                text.push_str(before);
                let name = link.strip_prefix("rustdoc_").unwrap_or(link);
                let args = (name.strip_prefix("include")).filter(|args| args.starts_with(char::is_whitespace));
                let Some((args, after)) = args.and_then(|args| args.split_once(DIRECTIVE_END)) else {
                    text.push_str(DIRECTIVE_START);
                    rest = link;
                    if args.is_some() {
                        break;
                    }
                    continue;
                };
                let args = args.trim();
                let prefix = line_start..text.len();
                match self.read_include(folder, args, name.len() < link.len(), prefix.len()) {
                    Ok(included) => {
                        let first_line = self.line + self.added_lines;
                        for (index, line) in included.lines().enumerate() {
                            if index > 0 {
                                text.push('\n');
                                line_start = text.len();
                                text.extend_from_within(prefix.clone());
                                self.added_lines += usize::from(is_page);
                            }
                            text.push_str(line);
                        }
                        if is_page {
                            let lines = first_line..=self.line + self.added_lines;
                            self.page.ranges.push((lines, self.line));
                        }
                    }
                    Err(reason) => {
                        self.page.failures.push((self.line, format!("`{args}` {reason}")));
                        let kept = rest.len() - after.len();
                        text.push_str(rest.get(before.len()..kept).unwrap_or_default());
                    }
                }
                rest = after;
            }
            text.push_str(rest);
        }
        text
    }

    // @SECURITY Books are untrusted input. Includes open only via `resolve_site_file` inside the book root, and paths
    // or links escaping the book are excluded from `files` so the watcher does not poll them.
    fn read_include(
        &mut self,
        folder: &str,
        args: &str,
        takes_every_section: bool,
        prefix_len: usize,
    ) -> Result<String, &'static str> {
        self.includes_left = (self.includes_left.checked_sub(1)).ok_or("exceeds the limit of 256 includes per page")?;
        if self.open_files.len() > MAX_DEPTH {
            return Err("exceeds the nesting limit of 10 includes");
        }
        let (path, lines) = split_args(args).ok_or("does not specify a file path")?;
        let path = join_path(folder, &path).ok_or(OUTSIDE_BOOK)?;
        let disk_path = self.book.join(find_relative_path(&path).ok_or(NOT_OPENED)?);
        let mut folders = disk_path.ancestors().take(MAX_MISSING_FOLDERS);
        let existing = folders.find_map(|path| fs::canonicalize(path).ok()).ok_or(NOT_OPENED)?;
        if !is_in_book(&existing, self.book) {
            return Err(OUTSIDE_BOOK);
        }
        if self.page.files.iter().all(|(known, _)| *known != disk_path) {
            let metadata = fs::metadata(&disk_path).ok();
            self.page.files.push((disk_path, metadata));
        }
        let file_path = resolve_site_file(self.book, "", &path).ok_or(NOT_OPENED)?.canon_file;
        if self.open_files.contains(&file_path) {
            return Err("forms an include cycle");
        }
        let (file, metadata) = open_regular_file(&file_path).map_err(|_| NOT_OPENED)?;
        self.take_bytes(metadata.len())?;
        let mut source = String::new();
        (file.take(metadata.len()).read_to_string(&mut source)).map_err(|_| "is not valid UTF-8")?;
        let taken = take_lines(&source, lines, takes_every_section).ok_or("references a missing anchor")?;
        self.open_files.push(file_path);
        let (folder, _) = path.rsplit_once('/').unwrap_or_default();
        let text = self.expand(folder, &taken);
        self.open_files.pop();
        let prefixes_len = text.lines().count().saturating_sub(1) * prefix_len;
        self.take_bytes((text.len() + prefixes_len) as u64)?;
        Ok(text)
    }

    fn take_bytes(&mut self, count: u64) -> Result<(), &'static str> {
        self.bytes_left = self
            .bytes_left
            .checked_sub(count)
            .ok_or("exceeds the 64 MiB include budget for this page")?;
        Ok(())
    }
}

fn build_src_path(folder: &Path) -> Option<PathBuf> {
    let (file, _) = open_regular_file(&folder.join(BOOK_FILE_NAME)).ok()?;
    let mut bytes = Vec::new();
    file.take(MAX_BOOK_FILE_BYTES).read_to_end(&mut bytes).ok()?;
    let text = String::from_utf8_lossy(&bytes);
    let src = find_src_value(strip_byte_order_mark(&text)).unwrap_or(DEFAULT_SRC);
    let mut path = folder.to_path_buf();
    for component in Path::new(src).components() {
        match component {
            Component::Normal(name) if name.to_str().is_some_and(is_safe_segment) => path.push(name),
            Component::CurDir => {}
            _ => return None,
        }
    }
    Some(path)
}

fn find_src_value(text: &str) -> Option<&str> {
    let mut is_book_table = false;
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            is_book_table = line.split(['[', ']']).nth(1).is_some_and(|name| name.trim() == "book");
        } else if is_book_table
            && let Some((key, value)) = line.split_once('=')
            && key.trim() == "src"
        {
            let value = value.trim();
            return value.split(value.chars().next()?).nth(1);
        }
    }
    None
}

fn strip_byte_order_mark(text: &str) -> &str {
    text.strip_prefix('\u{FEFF}').unwrap_or(text)
}

fn is_in_book(canon_path: &Path, canon_book: &Path) -> bool {
    canon_path == canon_book || is_inside_canonical(canon_path, canon_book)
}

fn split_args(args: &str) -> Option<(String, &str)> {
    let Some(quoted) = args.strip_prefix('"') else {
        let target = args.split_whitespace().next()?;
        let (path, lines) = target.split_once(':').unwrap_or((target, ""));
        return Some((path.to_owned(), lines));
    };
    let mut path = String::new();
    let mut chars = quoted.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '"' => {
                let lines = chars.as_str().trim_start().strip_prefix(':');
                return Some((path, lines.unwrap_or_default()));
            }
            '\\' if chars.as_str().starts_with(['"', '\\']) => path.extend(chars.next()),
            _ => path.push(ch),
        }
    }
    None
}

fn join_path(folder: &str, target: &str) -> Option<String> {
    if target.starts_with('/') {
        return None;
    }
    let mut path = folder.to_owned();
    for segment in target.split('/') {
        match segment {
            "" | "." => {}
            ".." => path.truncate(path.rfind('/')?),
            _ => {
                path.push('/');
                path.push_str(segment);
            }
        }
    }
    Some(path)
}

fn take_lines(source: &str, lines: &str, takes_every_section: bool) -> Option<String> {
    let mut parts = lines.split(':');
    let first = parts.next().unwrap_or_default();
    let last = parts.next();
    let mut taken = String::new();
    let mut push = |line: &str| {
        taken.push_str(line);
        taken.push('\n');
    };
    match first.parse::<usize>() {
        Err(_) if !first.is_empty() => {
            let mut is_inside = false;
            let mut is_found = false;
            for line in source.lines() {
                let [start, end] = [ANCHOR_START, ANCHOR_END].map(|mark| find_anchor_name(line, mark));
                if is_inside && end == Some(first) {
                    if !takes_every_section {
                        break;
                    }
                    is_inside = false;
                } else if start == Some(first) {
                    is_inside = true;
                    is_found = true;
                } else if is_inside && start.is_none() && end.is_none() {
                    push(line);
                }
            }
            if !is_found {
                return None;
            }
        }
        start => {
            let skipped = start.as_ref().map_or(0, |start| start.saturating_sub(1));
            let end = match last {
                None if start.is_ok() => skipped + 1,
                last => last.and_then(|last| last.parse().ok()).unwrap_or(usize::MAX),
            };
            source.lines().take(end).skip(skipped).for_each(push);
        }
    }
    taken.pop();
    Some(taken)
}

fn find_anchor_name<'a>(line: &'a str, mark: &str) -> Option<&'a str> {
    let (_, name) = line.split_once(mark)?;
    let is_name_char = |ch: char| ch.is_alphanumeric() || matches!(ch, '_' | '-');
    let name = name.trim_start().split(|ch| !is_name_char(ch)).next();
    name.filter(|name| !name.is_empty())
}

#[cfg(test)]
mod tests;
