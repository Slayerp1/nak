//! Embedded Markdown viewer shipped inside `nak`. The Host opens it over a local folder and passes the file path as the
//! route.
#![no_std]
#![no_main]

extern crate alloc;

use core::mem;

use nak_abi::route::split_route;
use nak_abi::wire::MAX_ROUTE_BYTES;
use nak_sdk::net::{NetError, Query, TransportError};
use nak_sdk::{Frame, MIB, Style, TextBuffer, Ui, nak_main, replace_route};

use arena::{ARENA, ARENA_BYTES};
use page::Page;
use show::{BLOCK_GAP, fits_line_gaps, show_error, show_message, show_page, show_plain_text};
use toggles::Toggles;

mod arena;
mod html;
mod links;
mod page;
mod show;
mod toggles;
mod weights;

const MAX_FILE_BYTES: u32 = 16 * MIB;
const TEXT_WIDTH: u16 = 768;
const PAGE_PADDING: u16 = 24;
const DOCUMENT_EXTENSIONS: [&str; 2] = ["md", "markdown"];
const FOLDER_PAGES: [&str; 2] = ["index.md", "README.md"];
const BYTE_ORDER_MARK: char = '\u{FEFF}';

#[rustfmt::skip]
struct Viewer {
    /// Path of `file`, which differs from the route for folder links.
    file_path      : TextBuffer<MAX_ROUTE_BYTES>,
    file           : Query,
    page           : Option<Page>,
    folder_tries   : usize,
    toggles        : Toggles,
    /// True until any `<details>` enclosing the current route fragment have been opened.
    seeks_fragment : bool,
}

impl Viewer {
    const fn new() -> Self {
        Self {
            file_path: TextBuffer::new(),
            file: Query::new(),
            page: None,
            folder_tries: 0,
            toggles: Toggles::new(),
            seeks_fragment: false,
        }
    }

    fn find_file_path(&mut self, frame: &Frame) {
        let path = split_route(frame.route()).path;
        let is_missing = matches!(self.file.error(), Some(NetError::Transport(TransportError::NotFound)));
        if frame.is_route_changed() || self.file_path.is_empty() {
            self.file_path.set(path);
            self.folder_tries = 0;
        } else if is_missing && self.folder_tries < FOLDER_PAGES.len() && is_folder_path(path) {
            let slash = if path.ends_with('/') { "" } else { "/" };
            let page = FOLDER_PAGES[self.folder_tries];
            self.file_path.set(&[path, slash, page].concat());
            self.folder_tries += 1;
        }
    }

    fn replace_route(&self, frame: &Frame) {
        let path = self.file_path.as_str();
        let parts = split_route(frame.route());
        if self.folder_tries > 0 && self.file.data().is_some() && parts.path != path {
            match parts.fragment {
                Some(fragment) => replace_route((path, "#", fragment)),
                None => replace_route(path),
            }
        }
    }

    fn read_page(&mut self) {
        if !self.file.take_changed() {
            return;
        }
        self.seeks_fragment = true;
        self.page = None;
        // @SAFETY `self.page` was the only value holding arena allocations across frames.
        unsafe { ARENA.reset() };
        let Some(source) = read_text(&self.file) else {
            return;
        };
        let path = self.file_path.as_str();
        if !is_markdown_path(path) {
            self.page = fits_line_gaps(source).then(|| Page::from_code(source));
        } else if weights::fits_fuel(source) {
            self.page = Some(Page::parse(source, path));
        }
    }

    fn show_file(&self, ui: &mut Ui) {
        let is_document = is_markdown_path(self.file_path.as_str());
        let text = read_text(&self.file);
        let column = Style::new().expand_w().pad(PAGE_PADDING).gap(BLOCK_GAP);
        let width = if is_document {
            TEXT_WIDTH + 2 * PAGE_PADDING
        } else {
            u16::MAX
        };
        ui.container(column.max_w(width), |ui| match (&self.page, text) {
            (Some(page), Some(source)) => show_page(ui, page, source, &self.toggles),
            (None, Some(source)) => {
                if is_document {
                    show_message(ui, "This page is too large to format, so it is shown as plain text.");
                }
                show_plain_text(ui, source);
            }
            _ if self.file.data().is_some() => show_message(ui, "This file is not UTF-8 text."),
            _ => show_error(ui, self.file.error()),
        });
    }
}

fn render(frame: &Frame, ui: &mut Ui, viewer: &mut Viewer) {
    if frame.is_first_frame() {
        // @SAFETY The arena does not hold an allocation yet. Its block comes before those of the queries, which can grow.
        unsafe { ARENA.reset() };
        viewer.file.set_buffer_bytes(MAX_FILE_BYTES);
    }
    viewer.find_file_path(frame);
    viewer.file.fetch(ui, viewer.file_path.as_str());
    viewer.read_page();
    viewer.replace_route(frame);
    if let (Some(page), Some(source)) = (&viewer.page, read_text(&viewer.file)) {
        ui.title(page.title(source));
    }
    viewer.seeks_fragment |= frame.is_route_changed();
    if frame.is_hidden() {
        return;
    }
    if let Some(page) = &viewer.page {
        viewer.toggles.toggle_clicked(page, frame.clicked_id());
        if mem::take(&mut viewer.seeks_fragment)
            && let Some(fragment) = frame.route_fragment()
        {
            viewer.toggles.open_details_for(page, fragment);
        }
    }
    let background = ui.style_page().expand_w().expand_h().center_cross();
    ui.container(background, |ui| viewer.show_file(ui));
}

fn read_text(file: &Query) -> Option<&str> {
    let text = file.data()?.text()?;
    Some(text.strip_prefix(BYTE_ORDER_MARK).unwrap_or(text))
}

fn is_markdown_path(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or_default();
    (name.rsplit_once('.'))
        .is_some_and(|(_, end)| (DOCUMENT_EXTENSIONS.iter()).any(|known| end.eq_ignore_ascii_case(known)))
}

// A link to a file without an extension, such as `LICENSE`, shows that file when it exists.
fn is_folder_path(path: &str) -> bool {
    !path.rsplit('/').next().is_some_and(|name| name.contains('.'))
}

nak_main!(
    render,
    state: Viewer = Viewer::new(),
    frame_arena_size = 16 * MIB,
    heap_size = MAX_FILE_BYTES + ARENA_BYTES + 2 * MIB
);
