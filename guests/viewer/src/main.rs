//! Embedded Markdown viewer shipped inside `nak`. The Host opens it over a local folder, and `nak-pack pack` signs it
//! as the app of a packed site.
#![no_std]
#![no_main]

extern crate alloc;

use alloc::borrow::ToOwned;
use core::mem;

use nak_abi::id::id;
use nak_abi::route::{RouteParts, split_route};
use nak_abi::wire::{CONTENT_UTF8, MAX_ROUTE_BYTES};
use nak_sdk::net::{NetError, Query, TransportError};
use nak_sdk::{
    ENV_DARK, ENV_HIGH_CONTRAST, FRAME_INPUT_FILES_CHANGED, Frame, MIB, Palette, ScrollAlign, Style, TextBuffer, Ui,
    VirtualRows, nak_main, replace_route,
};

use arena::{ARENA, ARENA_BYTES};
use links::find_page_path;
use menu::{MENU_BAR, MENU_BUTTON, MENU_ID, MENU_LIST, MENU_PATH, Menu};
use page::Page;
use show::{BLOCK_GAP, fits_line_gaps, show_error, show_message, show_page, show_plain_text};
use toggles::Toggles;

mod arena;
#[path = "../../../nak-pack/src/site_pack/html.rs"]
mod html;
#[path = "../../../nak-pack/src/site_pack/links.rs"]
mod links;
#[path = "../../../nak-pack/src/site_pack/markdown.rs"]
mod markdown;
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
const ROOT: &str = "/";
const BYTE_ORDER_MARK: char = '\u{FEFF}';
const LIGHT: Palette = Palette {
    bg: 0xFFFF_FFFF,
    card: 0xF6F8_FAFF,
    surface: 0xEAEE_F2FF,
    surface_hover: 0xD8DE_E4FF,
    surface_active: 0xCED5_DCFF,
    border: 0xD0D7_DEFF,
    text: 0x1F23_28FF,
    text_muted: 0x5963_6EFF,
    primary: 0x0969_DAFF,
    primary_hover: 0x0550_AEFF,
    primary_active: 0x033D_8BFF,
    on_primary: 0xFFFF_FFFF,
    accent: 0x0969_DAFF,
    accent_hover: 0x0550_AEFF,
    success: 0x1A7F_37FF,
    warning: 0x9A67_00FF,
    danger: 0xCF22_2EFF,
};
const DARK_HIGH_CONTRAST: Palette = Palette {
    bg: 0x0A0C_10FF,
    card: 0x0104_09FF,
    surface: 0x272B_33FF,
    surface_hover: 0x3D42_4DFF,
    surface_active: 0x5259_64FF,
    border: 0x9EA7_B3FF,
    text: 0xFFFF_FFFF,
    text_muted: 0xD9DE_E3FF,
    primary: 0x71B7_FFFF,
    primary_hover: 0x91CB_FFFF,
    primary_active: 0x409E_FFFF,
    on_primary: 0x0A0C_10FF,
    accent: 0x71B7_FFFF,
    accent_hover: 0x91CB_FFFF,
    success: 0x26CD_4DFF,
    warning: 0xF0B7_2FFF,
    danger: 0xFF6A_69FF,
};
const LIGHT_HIGH_CONTRAST: Palette = Palette {
    bg: 0xFFFF_FFFF,
    card: 0xFFFF_FFFF,
    surface: 0xE7EC_F0FF,
    surface_hover: 0xCED5_DCFF,
    surface_active: 0xACB6_C0FF,
    border: 0x2025_2CFF,
    text: 0x0E11_16FF,
    text_muted: 0x3036_3DFF,
    primary: 0x0349_B4FF,
    primary_hover: 0x023B_95FF,
    primary_active: 0x022F_7AFF,
    on_primary: 0xFFFF_FFFF,
    accent: 0x0349_B4FF,
    accent_hover: 0x023B_95FF,
    success: 0x055D_20FF,
    warning: 0x7445_00FF,
    danger: 0xA011_1FFF,
};

#[rustfmt::skip]
struct Viewer {
    /// Route last passed to `find_request`, without its `#fragment`.
    route          : TextBuffer<MAX_ROUTE_BYTES>,
    /// Path and `?query` fetched by `file`, which can differ from the route when a page resolves under a fallback name.
    request        : TextBuffer<MAX_ROUTE_BYTES>,
    file           : Query,
    page           : Option<Page>,
    tries          : usize,
    /// True once the route was `/`, which a document opened by its file does not have.
    has_root       : bool,
    menu_file      : Query,
    menu           : Option<Menu>,
    menu_hash      : u64,
    menu_rows      : VirtualRows,
    is_menu_open   : bool,
    /// Menu row last scrolled into view, or `None` while the menu is closed.
    shown_row      : Option<usize>,
    toggles        : Toggles,
    /// True after a menu rebuild cleared the page arena, so the page must be reparsed from `file`.
    needs_reparse  : bool,
    /// True until any `<details>` enclosing the current route fragment have been opened.
    seeks_fragment : bool,
    palette        : &'static Palette,
}

impl Viewer {
    const fn new() -> Self {
        Self {
            route: TextBuffer::new(),
            request: TextBuffer::new(),
            file: Query::new(),
            page: None,
            tries: 0,
            has_root: false,
            menu_file: Query::new(),
            menu: None,
            menu_hash: 0,
            menu_rows: VirtualRows::new(),
            is_menu_open: false,
            shown_row: None,
            toggles: Toggles::new(),
            needs_reparse: false,
            seeks_fragment: true,
            palette: &LIGHT,
        }
    }

    fn read_menu(&mut self) -> bool {
        if !self.menu_file.take_changed() {
            return !self.menu_file.is_loading() || self.menu_file.data().is_some();
        }
        let hash = read_text(&self.menu_file).map_or(0, |text| id(text.as_bytes()));
        if mem::replace(&mut self.menu_hash, hash) == hash && self.menu.is_some() {
            return true;
        }
        self.menu = None;
        self.page = None;
        self.needs_reparse = true;
        // @SAFETY `self.menu` and `self.page` were the only values holding arena allocations across frames.
        unsafe { ARENA.reset_all() };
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

    /// Base file path for relative links and menu highlighting, using the first menu page when `/` is a static file.
    fn page_path(&self) -> &str {
        let path = split_route(self.request.as_str()).path;
        let home = find_home(&self.menu, &self.menu_file).filter(|_| path == ROOT && !is_backend_page(&self.file));
        home.unwrap_or(path)
    }

    fn is_document(&self) -> bool {
        let is_at_root = self.file.data().is_some() && split_route(self.request.as_str()).path == ROOT;
        is_at_root || is_markdown_path(self.page_path()) || is_backend_page(&self.file)
    }

    fn is_missing(&self) -> bool {
        self.file.data().is_none() && matches!(self.file.error(), Some(NetError::Transport(TransportError::NotFound)))
    }

    fn find_request(&mut self, frame: &Frame) {
        let route = frame.route().split('#').next().unwrap_or_default();
        let RouteParts { path, query, .. } = split_route(route);
        let home = find_home(&self.menu, &self.menu_file).filter(|_| path == ROOT);
        self.has_root |= path == ROOT;
        let is_retry = frame.input_flags() & FRAME_INPUT_FILES_CHANGED != 0 && self.is_missing();
        if frame.is_route_changed() || self.request.is_empty() || is_retry {
            let is_shown = self.file.data().is_some()
                && home.unwrap_or(path) == self.page_path()
                && split_route(self.request.as_str()).query == query;
            if is_retry || !is_shown && self.route.as_str() != route {
                self.request.set(route);
                self.tries = 0;
            }
            self.route.set(route);
            self.is_menu_open &= !frame.is_route_changed();
        } else if self.is_missing() && (path != ROOT || home.is_some()) {
            let is_home_untried = path == ROOT && self.request.as_str() == route;
            let target = home.unwrap_or(path);
            let page = if is_home_untried {
                Some(target.to_owned())
            } else {
                find_page_path(target, self.tries).inspect(|_| self.tries += 1)
            };
            if let Some(page) = page {
                self.request.set(&[&page, &route[path.len()..]].concat());
            }
        }
    }

    fn replace_route(&self, frame: &Frame) {
        let path = split_route(frame.route()).path;
        if path == ROOT || self.file.data().is_none() {
            return;
        }
        let page = self.page_path();
        let is_home = self.has_root && find_home(&self.menu, &self.menu_file) == Some(page);
        let target = if is_home { ROOT } else { page };
        if (is_home || self.tries > 0) && path != target {
            replace_route((target, &frame.route()[path.len()..]));
        }
    }

    fn read_page(&mut self) {
        let is_due = self.file.take_changed() | mem::take(&mut self.needs_reparse);
        if !is_due {
            return;
        }
        self.page = None;
        // @SAFETY `self.page` was the only value holding arena allocations above the menu across frames.
        unsafe { ARENA.reset() };
        let Some(source) = read_text(&self.file) else {
            return;
        };
        let page = if !self.is_document() {
            fits_line_gaps(source).then(|| Page::from_code(source))
        } else {
            weights::fits_fuel(source, weights::LIMIT).then(|| Page::parse(source, self.page_path()))
        };
        self.page = page;
    }

    fn show_file(&self, ui: &mut Ui, menu: Option<(&Menu, &str)>, current: Option<usize>, bar_height: u32) {
        let is_document = self.is_document();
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
            _ if self.request.as_str() == ROOT && self.is_missing() => show_message(ui, "This folder has no pages."),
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
    for event in frame.events() {
        if let Some(environment) = event.environment() {
            viewer.palette = pick_palette(environment.env_flags);
        }
    }
    ui.palette = viewer.palette;
    viewer.menu_file.fetch(ui, MENU_PATH);
    let can_read_page = viewer.read_menu();
    viewer.find_request(frame);
    viewer.file.fetch(ui, viewer.request.as_str());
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
    let current = menu.and_then(|(menu, source)| menu.find_entry(source, viewer.page_path()));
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

fn pick_palette(env_flags: u16) -> &'static Palette {
    match (env_flags & ENV_HIGH_CONTRAST != 0, env_flags & ENV_DARK != 0) {
        (true, true) => &DARK_HIGH_CONTRAST,
        (true, false) => &LIGHT_HIGH_CONTRAST,
        (false, true) => &Palette::SLATE,
        (false, false) => &LIGHT,
    }
}

// Static files arrive as `CONTENT_BYTES`, backend pages as `CONTENT_UTF8`.
fn is_backend_page(file: &Query) -> bool {
    (file.data()).is_some_and(|data| data.content_type() == CONTENT_UTF8)
}

nak_main!(
    render,
    state: Viewer = Viewer::new(),
    prefetch_route = true,
    frame_arena_size = 16 * MIB,
    heap_size = MAX_FILE_BYTES + ARENA_BYTES + 2 * MIB
);
