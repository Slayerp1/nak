//! Packs a Markdown file or a folder of pages into one signed `.nak` file holding the viewer and every file linked
//! from its pages. Links resolve with `nak-markdown`, shared with `guests/viewer` and `nak-host`.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs;
use std::io::{self, Read};
use std::iter;
use std::ops::RangeInclusive;
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use pulldown_cmark::{Event, LinkType, Parser, Tag, TagEnd};

use nak_abi::nak_file::{MAX_TITLE_BYTES, is_forbidden_metadata_char};
use nak_abi::route::{split_route, write_encoded_file_path};
use nak_markdown::html::{Name, Token, decode, read_tokens};
use nak_markdown::links::{find_page_path, write_target};
use nak_markdown::markdown::{OPTIONS, skip_front_matter};
use nak_pack::asset_index::index_assets;
use nak_pack::includes::{expand_includes, find_book_src};
use nak_pack::pages::{
    MAX_PAGES, MENU_FILE_NAME, OMITTED_PAGES_ROW, build_menu, build_page_list, is_document_path, read_document_title,
};
use nak_pack::site::{ROOT_STEM, decode_file_path, find_relative_path, open_regular_file, resolve_site_file};
use nak_pack::{PackOptions, pack_viewer};

use crate::{
    Pack, build_index_path, build_sym_path, check_out_path, read_publisher_key, refuse_key_bytes, remove_earlier_file,
    write_one_file,
};

const HOME_ROUTE: &str = "/";
const MENU_ROUTE: &str = "/SUMMARY.md";

/// Whether `pack` reads `input` as Markdown pages.
pub(crate) fn is_site(input: &Path) -> bool {
    is_document_path(&input.to_string_lossy()) || input.is_dir()
}

pub(crate) fn write_site(pack: &Pack) -> Result<String, String> {
    for (flag, is_given) in [("--assets", pack.assets.is_some()), ("--one-file", pack.is_one_file)] {
        if is_given {
            let shown = pack.input.display();
            return Err(format!(
                "{shown}: a site already packs its assets into one file and does not take {flag}"
            ));
        }
    }
    let input = &find_site_input(&pack.input)?;
    check_out_path(&pack.out, true)?;
    let stem = pack.out.file_stem().and_then(OsStr::to_str);
    let name = (pack.name.as_deref())
        .or(stem.filter(|stem| !stem.eq_ignore_ascii_case(ROOT_STEM)))
        .ok_or_else(|| {
            format!(
                "--out {} does not name the site, pass --name <name>",
                pack.out.display()
            )
        })?;
    let key = read_publisher_key(&pack.key)?;
    let site = Site::collect(input)?;
    let files = site.routes().map(|route| {
        let (path, reader) = site.open(route);
        (route, path, reader)
    });
    let index = index_assets(files).map_err(|e| format!("{}: {e}", input.display()))?;
    refuse_key_bytes(&index, &pack.key, &input.display().to_string())?;

    let title = (pack.title.clone())
        .or_else(|| clean_title(&read_document_title(site.open_file(site.home.as_ref()?).ok()?)?))
        .or_else(|| clean_title(name));
    let options = PackOptions {
        title: title.as_deref(),
        description: pack.description.as_deref(),
        key_chain: key.key_chain(),
        binary_name: Some(name),
        asset_index: Some(&index),
    };
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let app_version = pack.app_version.unwrap_or(now as u32);
    let packed = pack_viewer(&key.seed, app_version, options).map_err(|e| format!("{}: {e}", input.display()))?;
    let parsed = write_one_file(&packed, &pack.out, |route| {
        let (path, reader) = site.open(route);
        let reader = reader.map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        Ok((path.to_owned(), reader))
    })?;
    remove_earlier_file(&build_sym_path(&pack.out))?;
    remove_earlier_file(&build_index_path(&pack.out))?;

    let menu_file_route = site.menu.is_none().then_some(MENU_ROUTE);
    let pages: Vec<&str> = (menu_file_route.into_iter())
        .chain(site.pages.iter().map(|(route, _)| &**route))
        .collect();
    let others = (site.files.keys()).filter(|route| !is_document_path(route) && *route != HOME_ROUTE);
    let bytes = (packed.image.len() + index.len()) as u64 + parsed.assets_total_bytes();
    let count = |count: usize, noun: &str| format!("{count} {noun}{}", if count == 1 { "" } else { "s" });
    let wrote = format!(
        "wrote {} ({bytes} bytes), named {name}, {} and {}",
        pack.out.display(),
        count(pages.len(), "page"),
        count(others.count(), "file")
    );
    let packed_line = if pages.is_empty() {
        format!("{} has no pages, so every path goes to the backend", input.display())
    } else {
        format!("packed {}", pages.join(", "))
    };
    let warnings = site.warnings.iter().map(|warning| format!("warning: {warning}"));
    let lines: Vec<String> = [packed_line, wrote].into_iter().chain(warnings).collect();
    Ok(lines.join("\n"))
}

#[rustfmt::skip]
struct Site {
    root     : PathBuf,
    /// Packed files by route path, including `/` for the home page and excluding a generated menu.
    files    : BTreeMap<String, PathBuf>,
    /// Discovered pages in link-traversal order.
    pages    : Vec<(String, PathBuf)>,
    /// First page of the menu, which is at `/` only when its relative links resolve the same from there.
    home     : Option<PathBuf>,
    /// Expanded text for each page whose includes changed, keyed by disk path.
    expanded : BTreeMap<PathBuf, String>,
    /// Generated menu when the folder has no `SUMMARY.md`.
    menu     : Option<String>,
    warnings : Vec<String>,
    is_full  : bool,
}

struct Link {
    target: String,
    is_picture: bool,
    line: usize,
}

impl Site {
    fn collect(input: &Path) -> Result<Self, String> {
        let is_folder = input.is_dir();
        let root = if is_folder { Some(input) } else { input.parent() };
        let mut site = Self {
            root: root
                .filter(|root| !root.as_os_str().is_empty())
                .unwrap_or(Path::new("."))
                .to_owned(),
            files: BTreeMap::new(),
            pages: Vec::new(),
            home: None,
            expanded: BTreeMap::new(),
            menu: None,
            warnings: Vec::new(),
            is_full: false,
        };
        let menu_file = is_folder.then(|| site.find_file(MENU_ROUTE)).flatten();
        let has_menu_file = menu_file.is_some();
        let menu = if !is_folder {
            let name = input.file_name().unwrap_or_default().to_string_lossy();
            let mut route = HOME_ROUTE.to_owned();
            let _ = write_encoded_file_path(&mut route, &name);
            let file =
                (site.find_file(&route)).ok_or_else(|| site.explain_miss(&input.to_string_lossy(), Some(&route)))?;
            site.add(route, file);
            site.walk_pages();
            build_page_list(&site.pages)
        } else {
            let menu = match menu_file {
                Some(file) => {
                    let menu = site.read_source(MENU_ROUTE, &file);
                    site.files.insert(MENU_ROUTE.to_owned(), file);
                    menu
                }
                None => build_menu(&site.root),
            };
            site.follow_links(MENU_ROUTE, &menu, &[]);
            site.walk_pages();
            menu
        };
        if let Some(link) = find_home_link(&menu).filter(|link| link != HOME_ROUTE)
            && let Some((route, file)) = site.find_page(&link, false)
            && is_document_path(&route)
        {
            let folder_end = |path: &str| path.rfind('/');
            if folder_end(&link) == folder_end(&route) {
                site.files.insert(HOME_ROUTE.to_owned(), file.clone());
            }
            site.home = Some(file);
        }
        if !has_menu_file && menu.ends_with(OMITTED_PAGES_ROW) {
            let shown = site.show_path(HOME_ROUTE);
            (site.warnings).push(format!("{shown} has pages that the generated menu leaves out"));
        }
        site.menu = (!has_menu_file).then_some(menu);
        Ok(site)
    }

    fn routes(&self) -> impl Iterator<Item = &str> {
        let menu = self.menu.as_ref().map(|_| MENU_ROUTE);
        self.files.keys().map(String::as_str).chain(menu)
    }

    fn open(&self, route: &str) -> (&Path, io::Result<Box<dyn Read + '_>>) {
        match (&self.menu, self.files.get(route)) {
            (_, Some(path)) => (path, self.open_file(path)),
            (menu, None) => (
                Path::new(MENU_FILE_NAME),
                Ok(Box::new(menu.as_deref().unwrap_or_default().as_bytes())),
            ),
        }
    }

    fn open_file(&self, path: &Path) -> io::Result<Box<dyn Read + '_>> {
        match self.expanded.get(path) {
            Some(text) => Ok(Box::new(text.as_bytes())),
            None => Ok(Box::new(open_regular_file(path)?.0)),
        }
    }

    fn walk_pages(&mut self) {
        let mut at = 0;
        while let Some((route, file)) = self.pages.get(at).cloned() {
            let source = self.read_source(&route, &file);
            if let Some(page) = expand_includes(&file, &source) {
                let shown = self.show_path(&route);
                let failures = page.failures.iter();
                (self.warnings).extend(failures.map(|(line, reason)| format!("{shown}:{line}: {reason}")));
                self.follow_links(&route, &page.text, &page.ranges);
                self.expanded.insert(file, page.text);
            } else {
                self.follow_links(&route, &source, &[]);
            }
            at += 1;
        }
    }

    fn read_source(&mut self, route: &str, file: &Path) -> String {
        let bytes = fs::read(file).unwrap_or_default();
        let source = String::from_utf8(bytes).unwrap_or_else(|_| {
            let shown = self.show_path(route);
            (self.warnings).push(format!("{shown} is not UTF-8 text, so its links are not followed"));
            String::new()
        });
        source.strip_prefix('\u{FEFF}').map(str::to_owned).unwrap_or(source)
    }

    fn follow_links(&mut self, page: &str, source: &str, includes: &[(RangeInclusive<usize>, usize)]) {
        for link in find_links(source) {
            let path = resolve_target(page, &link.target);
            let is_elsewhere = |path: &str| !path.starts_with('/') || path == HOME_ROUTE;
            if link.target.is_empty() || path.as_deref().is_some_and(is_elsewhere) {
                continue;
            }
            let found = path.as_deref().and_then(|path| self.find_page(path, link.is_picture));
            if let Some((route, file)) = found {
                self.add(route, file);
                continue;
            }
            let shown = self.show_path(page);
            let reason = self.explain_miss(&link.target, path.as_deref());
            let line = find_source_line(link.line, includes);
            self.warnings.push(format!("{shown}:{line}: {reason}"));
        }
    }

    fn add(&mut self, route: String, file: PathBuf) {
        if self.files.contains_key(&route) || route == MENU_ROUTE {
            return;
        }
        if is_document_path(&route) {
            if self.pages.len() == MAX_PAGES {
                if !self.is_full {
                    self.is_full = true;
                    (self.warnings).push(format!(
                        "a site holds at most {MAX_PAGES} pages, skipping {route} and later pages"
                    ));
                }
                return;
            }
            self.pages.push((route.clone(), file.clone()));
        }
        self.files.insert(route, file);
    }

    fn find_page(&self, path: &str, is_picture: bool) -> Option<(String, PathBuf)> {
        let tries = (0..).map_while(|tries| find_page_path(path, tries).filter(|_| !is_picture));
        let mut routes = iter::once(path.to_owned()).chain(tries);
        routes.find_map(|route| self.find_file(&route).map(|file| (route, file)))
    }

    fn find_file(&self, route: &str) -> Option<PathBuf> {
        if let Some(file) = self.files.get(route) {
            return Some(file.clone());
        }
        let file = resolve_site_file(&self.root, "", &decode_file_path(route)?)?.canon_file;
        file.is_file().then_some(file)
    }

    fn show_path(&self, route: &str) -> String {
        let name = decode_file_path(route).unwrap_or_default();
        let name = name.trim_start_matches('/');
        match (self.root == Path::new("."), name) {
            (true, "") => "this folder".to_owned(),
            (true, name) => name.to_owned(),
            (false, "") => self.root.display().to_string(),
            (false, name) => format!("{}/{name}", self.root.display()),
        }
    }

    fn explain_miss(&self, target: &str, path: Option<&str>) -> String {
        let path = path.and_then(|path| decode_file_path(path.trim_end_matches('/')));
        let Some(path) = path else {
            return if target.contains("..") {
                format!("{target} is outside {}", self.show_path(HOME_ROUTE))
            } else {
                format!("{target} is not a valid site path")
            };
        };
        let Some(relative) = find_relative_path(&path) else {
            return format!("{target} has a name that nak does not serve");
        };
        if let Some(held) = find_other_case(&self.root, &relative) {
            return format!("{target} does not exist, the folder holds {held}");
        }
        let file = self.root.join(relative);
        if file.is_dir() {
            format!("{target} is a folder without index.md or README.md")
        } else if file.exists() {
            format!("{target} is a link that leaves {}", self.show_path(HOME_ROUTE))
        } else {
            format!("{target} does not exist")
        }
    }
}

fn resolve_target(page: &str, target: &str) -> Option<String> {
    let mut route = String::new();
    if !write_target(&mut route, page, target) {
        return None;
    }
    route.truncate(split_route(&route).path.len());
    Some(route)
}

// The link of the first page row in the menu of the viewer. A heading and a list item that starts with text are rows
// without a page, whatever links they hold.
fn find_home_link(menu: &str) -> Option<String> {
    let (mut is_in_heading, mut is_in_item, mut is_after_text) = (false, false, false);
    for event in Parser::new_ext(skip_front_matter(menu), OPTIONS) {
        match event {
            Event::Start(Tag::Heading { .. }) => is_in_heading = true,
            Event::End(TagEnd::Heading(_)) => is_in_heading = false,
            _ if is_in_heading => {}
            Event::Start(Tag::Item) => (is_in_item, is_after_text) = (true, false),
            Event::End(TagEnd::Item) => (is_in_item, is_after_text) = (false, false),
            Event::Text(_) => is_after_text = is_in_item,
            Event::Start(Tag::Link { dest_url, .. }) if !is_after_text => {
                let route = resolve_target(MENU_ROUTE, &dest_url).filter(|route| route.starts_with('/'));
                if route.is_some() {
                    return route;
                }
            }
            _ => {}
        }
    }
    None
}

fn find_links(source: &str) -> Vec<Link> {
    let text = skip_front_matter(source);
    let skipped = source.len() - text.len();
    let mut find_line = count_lines(source, 1);
    let mut links = Vec::new();
    let mut html = String::new();
    let mut html_line = None;
    for (event, range) in Parser::new_ext(text, OPTIONS).into_offset_iter() {
        match event {
            Event::Start(Tag::Link {
                link_type, dest_url, ..
            }) if link_type != LinkType::Email => links.push(Link {
                target: dest_url.into_string(),
                is_picture: false,
                line: find_line(skipped + range.start),
            }),
            Event::Start(Tag::Image { dest_url, .. }) => links.push(Link {
                target: dest_url.into_string(),
                is_picture: true,
                line: find_line(skipped + range.start),
            }),
            Event::Start(Tag::HtmlBlock) => {
                html.clear();
                html_line = Some(find_line(skipped + range.start));
            }
            Event::Html(text) | Event::Text(text) if html_line.is_some() => html.push_str(&text),
            Event::End(TagEnd::HtmlBlock) => {
                push_tag_links(&mut links, &html, html_line.take().unwrap_or(1));
            }
            Event::InlineHtml(tag) => push_tag_links(&mut links, &tag, find_line(skipped + range.start)),
            _ => {}
        }
    }
    links
}

fn push_tag_links(links: &mut Vec<Link>, html: &str, first_line: usize) {
    let mut find_line = count_lines(html, first_line);
    for token in read_tokens(html) {
        let Token::Tag(tag) = token else { continue };
        let (attribute, is_picture) = match tag.name {
            Name::Anchor => ("href", false),
            Name::Image => ("src", true),
            _ => continue,
        };
        if let [Some(value)] = tag.find_attributes([attribute])
            && !value.is_empty()
        {
            links.push(Link {
                target: decode(value).trim_ascii().to_owned(),
                is_picture,
                line: find_line(value.as_ptr().addr() - html.as_ptr().addr()),
            });
        }
    }
}

// Maps monotonically increasing byte offsets in `text` to 1-based line numbers in one scan.
fn count_lines(text: &str, first_line: usize) -> impl FnMut(usize) -> usize {
    let (mut line, mut counted) = (first_line, 0);
    move |at| {
        line += text.get(counted..at).unwrap_or_default().matches('\n').count();
        counted = counted.max(at);
        line
    }
}

// Includes only add lines, so a line after a range keeps the same offset from its end as in the source file.
fn find_source_line(line: usize, includes: &[(RangeInclusive<usize>, usize)]) -> usize {
    match includes.iter().rfind(|(lines, _)| *lines.start() <= line) {
        Some((lines, include_line)) => include_line + line.saturating_sub(*lines.end()),
        None => line,
    }
}

fn find_other_case(root: &Path, relative: &Path) -> Option<String> {
    let mut folder = root.to_owned();
    let mut held = Vec::new();
    for component in relative.components() {
        let Component::Normal(name) = component else {
            return None;
        };
        let name = name.to_str()?;
        let names: Vec<String> = (fs::read_dir(&folder).ok()?.flatten())
            .filter_map(|entry| entry.file_name().into_string().ok())
            .collect();
        let found = (names.iter().find(|known| *known == name))
            .or_else(|| names.iter().find(|known| known.to_lowercase() == name.to_lowercase()))?;
        folder.push(found);
        held.push(found.clone());
    }
    let held = held.join("/");
    (Path::new(&held) != relative).then_some(held)
}

fn find_site_input(input: &Path) -> Result<PathBuf, String> {
    let shown = input.display();
    if input.is_file() && input.file_name() == Some(OsStr::new(MENU_FILE_NAME)) {
        return Err(format!(
            "{shown} is the menu of its folder, pass the folder to pack its pages"
        ));
    }
    let holds = |name: &str| input.join(name).is_file();
    if holds("book.toml") {
        return find_book_src(input).ok_or_else(|| {
            format!("{shown} is an mdBook project whose src is not a directory inside it containing SUMMARY.md")
        });
    }
    if holds(MENU_FILE_NAME) {
        return Ok(input.to_owned());
    }
    if holds("Cargo.toml") && !holds("index.md") {
        return Err(format!(
            "{shown} is a Cargo project, so run nak-pack build {shown} for its app or nak-pack pack {shown}/README.md for its pages"
        ));
    }
    Ok(input.to_owned())
}

fn clean_title(text: &str) -> Option<String> {
    let text: String = text.chars().filter(|&ch| !is_forbidden_metadata_char(ch)).collect();
    let text = text.trim();
    let title = text
        .get(..text.floor_char_boundary(MAX_TITLE_BYTES))
        .unwrap_or_default()
        .trim_end();
    (!title.is_empty()).then(|| title.to_owned())
}

#[cfg(test)]
mod tests;
