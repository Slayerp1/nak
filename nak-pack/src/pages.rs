//! Generates a `SUMMARY.md`-format menu for a folder of Markdown pages without a `SUMMARY.md`, and lists top-level
//! Markdown documents for mixed app and document folders.

use std::borrow::Cow;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::thread;

use crate::asset_index::FolderWalk;
use crate::site::{decode_file_path, open_regular_file};

pub const MENU_FILE_NAME: &str = "SUMMARY.md";
pub const DOCUMENT_EXTENSIONS: [&str; 2] = ["md", "markdown"];
/// Tells the viewer to omit chapter numbers for generated folder menus.
const GENERATED_MENU_MARKER: &str = "<!-- Pages of this folder -->\n\n";
/// Last row of a generated menu that does not hold every page.
pub const OMITTED_PAGES_ROW: &str = "- [Remaining pages omitted]()\n";
const SKIPPED_FOLDERS: [&str; 2] = ["target", "node_modules"];
const HOME_STEMS: [&str; 2] = ["index", "readme"];
/// Recursion depth cap for folder menus, which run on a thread with a small stack.
const MAX_MENU_DEPTH: usize = 32;
const MAX_FOLDER_ENTRIES: usize = 20_000;
/// Maximum number of pages in a generated menu or packed site.
pub const MAX_PAGES: usize = 2_000;
const PAGES_PER_READER: usize = 125;
const MAX_MENU_BYTES: usize = 512 * 1024;
const TITLE_SCAN_BYTES: u64 = 16 * 1024;
const MAX_TITLE_BYTES: usize = 512;
const MAX_HTML_HEADING_BYTES: usize = 2 * 1024;
const MARKDOWN_MARKS: &str = "\\`*_~[]()<>&";

/// A Markdown document discovered in a folder.
pub struct FolderPage {
    /// Percent-encoded path relative to the folder root.
    pub path: String,
    pub title: String,
    pub size: u64,
}

struct FolderPages {
    pages: Vec<FolderPage>,
    is_truncated: bool,
}

struct MenuWriter {
    text: String,
    /// Set to 0 once a row no longer fits, preventing later rows from shifting into another folder.
    room: usize,
    is_truncated: bool,
}

impl MenuWriter {
    fn new(is_truncated: bool) -> Self {
        Self {
            text: GENERATED_MENU_MARKER.to_owned(),
            room: MAX_MENU_BYTES - GENERATED_MENU_MARKER.len() - OMITTED_PAGES_ROW.len(),
            is_truncated,
        }
    }

    fn finish(mut self) -> String {
        if self.is_truncated {
            self.text.push_str(OMITTED_PAGES_ROW);
        }
        self.text
    }

    fn write_folder(&mut self, pages: &[FolderPage], folder_len: usize, depth: usize) {
        let mut rest = pages;
        let mut rows_depth = depth;
        if folder_len > 0 {
            rows_depth += 1;
            let Some((first, others)) = pages.split_first() else {
                return;
            };
            if find_home_rank(first.path.get(folder_len..)) < HOME_STEMS.len() {
                self.write_row(depth, &first.title, &first.path);
                rest = others;
            } else {
                let folder = first.path.get(..folder_len - 1).unwrap_or_default();
                self.write_row(depth, &escape_name(&decode_file_name(folder)), "");
            }
        }
        while let Some((first, others)) = rest.split_first() {
            let Some(len) = first.path.get(folder_len..).and_then(|name| name.find('/')) else {
                self.write_row(rows_depth, &first.title, &first.path);
                rest = others;
                continue;
            };
            let inner_len = folder_len + len + 1;
            let inner = first.path.get(..inner_len).unwrap_or_default();
            let is_outside = |page: &FolderPage| !page.path.starts_with(inner);
            let count = rest.iter().position(is_outside).unwrap_or(rest.len());
            let (inside, after) = rest.split_at(count);
            self.write_folder(inside, inner_len, rows_depth);
            rest = after;
        }
    }

    fn write_row(&mut self, depth: usize, title: &str, path: &str) {
        let row = format!("{:indent$}- [{title}]({})\n", "", escape_name(path), indent = 2 * depth);
        if row.len() > self.room {
            self.room = 0;
            self.is_truncated = true;
            return;
        }
        self.room -= row.len();
        self.text.push_str(&row);
    }
}

/// Lists the pages of `folder` as nested links titled by their first heading or file stem, placing each folder's
/// `index.md` or `README.md` first. Skips `target`, `node_modules`, dotfiles/dot-folders, and `SUMMARY.md`.
pub fn build_menu(folder: &Path) -> String {
    build_limited_menu(folder, MAX_FOLDER_ENTRIES, MAX_PAGES)
}

/// Lists top-level Markdown files in `folder` in menu order, with plain-text titles.
pub fn list_documents(folder: &Path) -> Vec<FolderPage> {
    let mut pages = read_pages(folder, 0, MAX_FOLDER_ENTRIES, MAX_PAGES).pages;
    for page in &mut pages {
        page.title = strip_marks(&page.title);
    }
    pages
}

/// Formats `files` (pairs of route path and disk path) as a flat `SUMMARY.md` list in order.
pub fn build_page_list(files: &[(String, PathBuf)]) -> String {
    let mut writer = MenuWriter::new(false);
    for (route, path) in files {
        let page = read_page(route, path);
        writer.write_row(0, &page.title, &page.path);
    }
    writer.finish()
}

/// Reads the first heading from a Markdown reader as plain text.
pub fn read_document_title(page: impl Read) -> Option<String> {
    find_page_title(&read_page_head(page)).map(|title| strip_marks(&title))
}

/// Returns whether `path` ends with an extension in [`DOCUMENT_EXTENSIONS`] (case-insensitive).
pub fn is_document_path(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or_default();
    (name.rsplit_once('.'))
        .is_some_and(|(_, end)| DOCUMENT_EXTENSIONS.iter().any(|known| end.eq_ignore_ascii_case(known)))
}

fn build_limited_menu(folder: &Path, max_entries: usize, max_pages: usize) -> String {
    let FolderPages { pages, is_truncated } = read_pages(folder, MAX_MENU_DEPTH, max_entries, max_pages);
    let mut writer = MenuWriter::new(is_truncated);
    writer.write_folder(&pages, 0, 0);
    writer.finish()
}

fn read_pages(folder: &Path, max_depth: usize, max_entries: usize, max_pages: usize) -> FolderPages {
    let mut walk = FolderWalk::default();
    walk.skipped_folders = &SKIPPED_FOLDERS;
    walk.max_entries = max_entries;
    walk.for_menu = true;
    walk.max_depth = max_depth;
    let _ = walk.collect_files(folder);
    let mut files = walk.files;
    files.retain(|file| is_document_path(&file.route) && file.route.rsplit('/').next() != Some(MENU_FILE_NAME));
    files.sort_by_cached_key(|file| build_order_key(&file.route));
    let is_truncated = walk.is_truncated || files.len() > max_pages;
    files.truncate(max_pages);
    // @PERF Concurrent small reads saturate NVMe queues: 2,000 cold pages take 45 ms on a Ryzen 5 5600 vs 156 ms on
    // one thread.
    let pages = thread::scope(|scope| {
        let readers: Vec<_> = (files.chunks(PAGES_PER_READER))
            .map(|files| {
                scope.spawn(|| {
                    files
                        .iter()
                        .map(|file| read_page(&file.route, &file.path))
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        (readers.into_iter())
            .flat_map(|reader| reader.join().unwrap_or_default())
            .collect()
    });
    FolderPages { pages, is_truncated }
}

fn find_page_title(text: &str) -> Option<String> {
    let mut is_in_code = false;
    let mut line_before = "";
    let mut rest = text;
    while !rest.is_empty() {
        let (line, after) = rest.split_once('\n').unwrap_or((rest, ""));
        let body = line.trim();
        let is_fence = ["```", "~~~"].iter().any(|fence| body.starts_with(fence));
        is_in_code ^= is_fence;
        let is_underline = !body.is_empty() && body.bytes().all(|byte| byte == b'=');
        let heading = if is_in_code || is_fence {
            None
        } else if is_underline {
            Some(Cow::Borrowed(line_before))
        } else {
            (find_heading(body).map(Cow::Borrowed)).or_else(|| find_html_heading(body, rest).map(Cow::Owned))
        };
        let title = escape_title(truncate_str(&heading.unwrap_or_default(), MAX_TITLE_BYTES));
        if !title.is_empty() {
            return Some(title);
        }
        line_before = body;
        rest = after;
    }
    None
}

fn read_page(route: &str, path: &Path) -> FolderPage {
    let opened = open_regular_file(path).ok();
    let size = opened.as_ref().map_or(0, |(_, metadata)| metadata.len());
    let head = opened.map(|(file, _)| read_page_head(file)).unwrap_or_default();
    let path = route.trim_start_matches('/').to_owned();
    let title = find_page_title(&head).unwrap_or_else(|| {
        let name = decode_file_name(&path);
        escape_name(name.rsplit_once('.').map_or(&name, |(stem, _)| stem))
    });
    FolderPage { path, title, size }
}

fn read_page_head(page: impl Read) -> String {
    let mut head = Vec::new();
    let _ = page.take(TITLE_SCAN_BYTES).read_to_end(&mut head);
    let text = match str::from_utf8(&head) {
        Ok(text) => text,
        Err(error) if error.error_len().is_none() => head.utf8_chunks().next().map_or("", |chunk| chunk.valid()),
        Err(_) => "",
    };
    text.trim_start_matches('\u{FEFF}').to_owned()
}

fn build_order_key(route: &str) -> Vec<(usize, String)> {
    (route.split('/'))
        .map(|name| (find_home_rank(Some(name)), name.to_lowercase()))
        .collect()
}

fn find_home_rank(name: Option<&str>) -> usize {
    let stem = name.and_then(|name| name.rsplit_once('.')).map_or("", |(stem, _)| stem);
    (HOME_STEMS.iter().position(|home| stem.eq_ignore_ascii_case(home))).unwrap_or(HOME_STEMS.len())
}

fn decode_file_name(path: &str) -> String {
    decode_file_path(path.rsplit('/').next().unwrap_or_default()).unwrap_or_default()
}

fn find_heading(body: &str) -> Option<&str> {
    let heading = body.trim_start_matches('#');
    let is_heading = (1..=6).contains(&(body.len() - heading.len())) && heading.starts_with([' ', '\t']);
    let open = heading.trim_end_matches('#');
    is_heading.then_some(if open.ends_with(' ') { open } else { heading })
}

fn find_html_heading(line: &str, text: &str) -> Option<String> {
    line.strip_prefix("<h1")?;
    let tag = truncate_str(text.trim_start(), MAX_HTML_HEADING_BYTES);
    let (heading, _) = tag.split_once("</h1>")?;
    let mut title = String::new();
    for piece in heading.split('<') {
        title.push_str(if piece.starts_with("br") { " " } else { "" });
        title.push_str(piece.split_once('>').map_or("", |(_, after)| after));
    }
    Some(title)
}

fn truncate_str(text: &str, max_bytes: usize) -> &str {
    &text[..text.floor_char_boundary(max_bytes)]
}

// Markdown links cannot nest, so flatten inner links to their labels, drop images, and escape brackets outside code.
fn escape_title(heading: &str) -> String {
    let mut title = String::new();
    let mut rest = heading;
    while let Some(at) = rest.find(['\\', '`', '[', ']']) {
        let (before, marked) = rest.split_at(at);
        title.push_str(before);
        let len = if let Some((label, len)) = find_link_label(marked) {
            if before.ends_with('!') {
                title.pop();
            } else {
                title.push_str(&escape_title(label));
            }
            len
        } else if marked.starts_with('`') {
            let run = count_backticks(marked);
            let code_end = find_code_end(marked, run);
            match code_end {
                Some(end) => title.push_str(&marked[..end]),
                None => title.push_str(&"\\`".repeat(run)),
            }
            code_end.unwrap_or(run)
        } else {
            let escaped = marked.strip_prefix('\\').and_then(|after| after.chars().next());
            let len = 1 + escaped.map_or(0, char::len_utf8);
            if !marked.starts_with('\\') {
                title.push('\\');
            }
            title.push_str(&marked[..len]);
            len
        };
        rest = &marked[len..];
    }
    title.push_str(rest);
    let words: Vec<&str> = title.split_whitespace().collect();
    let mut title = words.join(" ");
    let backslashes = title.len() - title.trim_end_matches('\\').len();
    if backslashes % 2 == 1 {
        title.push('\\');
    }
    title
}

fn strip_marks(title: &str) -> String {
    let mut text = String::with_capacity(title.len());
    let mut is_in_code = false;
    let mut chars = title.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '`' => is_in_code = !is_in_code,
            '<' if !is_in_code && starts_tag(chars.clone()) => {
                chars.by_ref().find(|&ch| ch == '>');
            }
            '*' if !is_in_code => {}
            '\\' if !is_in_code => text.push(chars.next_if(char::is_ascii_punctuation).unwrap_or(ch)),
            _ => text.push(ch),
        }
    }
    text
}

fn starts_tag(mut after: impl Iterator<Item = char>) -> bool {
    after.next().is_some_and(|ch| ch.is_ascii_alphabetic() || ch == '/') && after.any(|ch| ch == '>')
}

fn escape_name(name: &str) -> String {
    let mut escaped = String::with_capacity(name.len());
    for ch in name.chars() {
        if MARKDOWN_MARKS.contains(ch) {
            escaped.push('\\');
        }
        escaped.push(if ch.is_whitespace() { ' ' } else { ch });
    }
    escaped
}

// A code span closes only at a run of as many backticks as the one that opened it.
fn find_code_end(text: &str, run: usize) -> Option<usize> {
    let mut at = run;
    while let Some(len) = text[at..].find('`') {
        let found = count_backticks(&text[at + len..]);
        at += len + found;
        if found == run {
            return Some(at);
        }
    }
    None
}

fn count_backticks(text: &str) -> usize {
    text.len() - text.trim_start_matches('`').len()
}

fn find_link_label(text: &str) -> Option<(&str, usize)> {
    let label_end = find_bracket_end(text, '[', ']')?;
    let target_len = find_bracket_end(&text[label_end + 1..], '(', ')')? + 1;
    Some((&text[1..label_end], label_end + 1 + target_len))
}

fn find_bracket_end(text: &str, open: char, close: char) -> Option<usize> {
    let mut depth = 0;
    for (at, ch) in text.char_indices() {
        depth += i32::from(ch == open) - i32::from(ch == close);
        if depth <= 0 {
            return (at > 0).then_some(at);
        }
    }
    None
}

#[cfg(test)]
mod tests;
