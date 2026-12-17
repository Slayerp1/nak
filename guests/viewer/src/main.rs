//! Embedded Markdown viewer shipped inside `nak`. The Host opens it over a local folder and passes the file path as the
//! route.
#![no_std]
#![no_main]

extern crate alloc;

use core::mem;

use nak_abi::route::split_route;
use nak_abi::wire::MAX_ROUTE_BYTES;
use nak_sdk::net::{NetError, Query, TransportError};
use nak_sdk::{Frame, MIB, ScrollAlign, Style, TextBuffer, Ui, VirtualRows, nak_main, replace_route};

use arena::{ARENA, ARENA_BYTES};
use menu::{MENU_BAR, MENU_BUTTON, MENU_ID, MENU_LIST, MENU_PATH, Menu};
use page::Page;
use show::{BLOCK_GAP, fits_line_gaps, show_error, show_message, show_page, show_plain_text};
use toggles::Toggles;

mod arena;
mod html;
mod links;
mod menu;
mod page;
mod show;
mod toggles;
mod weights;

const MAX_FILE_BYTES: u32 = 16 * MIB;
const MENU_BUFFER_BYTES: u32 = MIB / 2;
/// Heavier menus parse in their own frame so they do not share frame fuel with a heavy page.
const MAX_SHARED_MENU_WEIGHT: u32 = 15_000_000;
const MENU_MIN_VIEW_WIDTH: u16 = 896;
const TEXT_WIDTH: u16 = 768;
const PAGE_PADDING: u16 = 24;
const DOCUMENT_EXTENSIONS: [&str; 2] = ["md", "markdown"];
const FOLDER_PAGES: [&str; 2] = ["index.md", "README.md"];
const ROOT: &str = "/";
const BYTE_ORDER_MARK: char = '\u{FEFF}';

#[rustfmt::skip]
struct Viewer {
    /// Path of `file`, which differs from the route at `/` and for folder links.
    file_path      : TextBuffer<MAX_ROUTE_BYTES>,
    file           : Query,
    page           : Option<Page>,
    folder_tries   : usize,
    /// True once the route was `/`, which a document opened by its file does not have.
    has_root       : bool,
    menu_file      : Query,
    menu           : Option<Menu>,
    menu_rows      : VirtualRows,
    is_menu_open   : bool,
    /// Menu row last scrolled into view, or `None` while the menu is closed.
    shown_row      : Option<usize>,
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
            has_root: false,
            menu_file: Query::new(),
            menu: None,
            menu_rows: VirtualRows::new(),
            is_menu_open: false,
            shown_row: None,
            toggles: Toggles::new(),
            seeks_fragment: false,
        }
    }

    fn read_menu(&mut self) -> bool {
        if !self.menu_file.take_changed() {
            return !self.menu_file.is_loading();
        }
        let Some(source) = read_text(&self.menu_file) else {
            return true;
        };
        let is_light = weights::fits_fuel(source, MAX_SHARED_MENU_WEIGHT);
        if is_light || weights::fits_fuel(source, weights::LIMIT) {
            self.menu = Some(Menu::parse(source));
        }
        ARENA.keep();
        is_light
    }

    fn find_file_path(&mut self, frame: &Frame) {
        let path = split_route(frame.route()).path;
        let is_missing = matches!(self.file.error(), Some(NetError::Transport(TransportError::NotFound)));
        if frame.is_route_changed() || self.file_path.is_empty() {
            self.file_path.set(path);
            self.folder_tries = 0;
            self.is_menu_open = false;
        } else if is_missing && path != ROOT && self.folder_tries < FOLDER_PAGES.len() && is_folder_path(path) {
            let slash = if path.ends_with('/') { "" } else { "/" };
            let page = FOLDER_PAGES[self.folder_tries];
            self.file_path.set(&[path, slash, page].concat());
            self.folder_tries += 1;
        }
        if path == ROOT {
            self.has_root = true;
            if let Some(home) = find_home(&self.menu, &self.menu_file) {
                self.file_path.set(home);
            }
        }
    }

    fn replace_route(&self, frame: &Frame) {
        let path = self.file_path.as_str();
        let is_home = self.has_root && find_home(&self.menu, &self.menu_file) == Some(path);
        let path = if is_home { ROOT } else { path };
        let parts = split_route(frame.route());
        if (is_home || self.folder_tries > 0) && self.file.data().is_some() && parts.path != path {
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
        // @SAFETY `self.page` was the only value holding arena allocations above the menu across frames.
        unsafe { ARENA.reset() };
        let Some(source) = read_text(&self.file) else {
            return;
        };
        let path = self.file_path.as_str();
        if !is_markdown_path(path) {
            self.page = fits_line_gaps(source).then(|| Page::from_code(source));
        } else if weights::fits_fuel(source, weights::LIMIT) {
            self.page = Some(Page::parse(source, path));
        }
    }

    fn show_file(&self, ui: &mut Ui, menu: Option<(&Menu, &str)>, current: Option<usize>, bar_height: u32) {
        let is_document = is_markdown_path(self.file_path.as_str());
        let text = read_text(&self.file);
        let column = Style::new().expand_w().pad(PAGE_PADDING).gap(BLOCK_GAP);
        let width = if is_document {
            TEXT_WIDTH + 2 * PAGE_PADDING
        } else {
            u16::MAX
        };
        ui.container(column.max_w(width), |ui| match (&self.page, text) {
            (Some(page), Some(source)) => {
                show_page(ui, page, source, &self.toggles, bar_height);
                if let (Some((menu, source)), Some(current)) = (menu, current) {
                    menu.show_neighbors(ui, source, current);
                }
            }
            (None, Some(source)) => {
                if is_document {
                    show_message(ui, "This page is too large to format, so it is shown as plain text.");
                }
                show_plain_text(ui, source);
            }
            _ if self.file.data().is_some() => show_message(ui, "This file is not UTF-8 text."),
            _ if self.file_path.as_str() == ROOT && self.file.error().is_some() => {
                show_message(ui, "This folder has no pages.")
            }
            _ => show_error(ui, self.file.error()),
        });
    }
}

fn render(frame: &Frame, ui: &mut Ui, viewer: &mut Viewer) {
    if frame.is_first_frame() {
        // @SAFETY The arena does not hold an allocation yet. Its block comes before those of the queries, which can grow.
        unsafe { ARENA.reset() };
        viewer.menu_file.set_buffer_bytes(MENU_BUFFER_BYTES);
        viewer.file.set_buffer_bytes(MAX_FILE_BYTES);
    }
    viewer.menu_file.fetch(ui, MENU_PATH);
    let can_read_page = viewer.read_menu();
    viewer.find_file_path(frame);
    viewer.file.fetch(ui, viewer.file_path.as_str());
    if can_read_page {
        viewer.read_page();
        viewer.replace_route(frame);
    } else if !viewer.menu_file.is_loading() {
        ui.request_wake_at(frame.timestamp_us() + 1);
    }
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
    let menu = find_menu(&viewer.menu, &viewer.menu_file).filter(|(menu, source)| menu.has_multiple_pages(source));
    let is_wide = menu.is_some() && ui.viewport_width().at_least(MENU_MIN_VIEW_WIDTH);
    let current = menu.and_then(|(menu, source)| menu.find_entry(source, viewer.file_path.as_str()));
    viewer.is_menu_open |= frame.clicked_id() == MENU_BUTTON;
    viewer.is_menu_open &= !is_wide && !frame.is_dismissed(MENU_ID);
    let shown_row = current.filter(|_| is_wide || viewer.is_menu_open);
    if let Some((menu, _)) = menu {
        let list = menu.list();
        viewer.menu_rows.update(frame.find_watch(MENU_LIST), &list);
        if let Some(row) = shown_row.filter(|_| shown_row != viewer.shown_row) {
            (viewer.menu_rows).scroll_to_row(ui, &list, row as u32, ScrollAlign::Nearest);
        }
    }
    viewer.shown_row = shown_row;
    let background = ui.style_page().expand_w().expand_h().when(is_wide, |style| style.row());
    ui.container(background, |ui| {
        if let Some((menu, source)) = menu {
            if !is_wide {
                menu.show_bar(ui, source, current);
            }
            if is_wide || viewer.is_menu_open {
                let current = current.map(|row| (row, split_route(frame.route()).path));
                menu.show(ui, source, &viewer.menu_rows, current, is_wide);
            }
        }
        if can_read_page {
            let beside = Style::new().expand_w().center_cross();
            let bar_height = frame.find_watch(MENU_BAR).map_or(0, |bar| bar.height);
            ui.container(beside, |ui| viewer.show_file(ui, menu, current, bar_height));
        }
    });
}

fn find_menu<'a>(menu: &'a Option<Menu>, menu_file: &'a Query) -> Option<(&'a Menu, &'a str)> {
    menu.as_ref().zip(read_text(menu_file))
}

fn find_home<'a>(menu: &'a Option<Menu>, menu_file: &'a Query) -> Option<&'a str> {
    find_menu(menu, menu_file).and_then(|(menu, source)| menu.first_route(source))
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
