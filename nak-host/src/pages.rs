#![forbid(unsafe_code)]

use crate::layout::LayoutSolver;
use nak_ui::{Style, Ui};

pub const ABOUT_SCHEME: &str = "about:";
const HOME_ADDRESS: &str = "about:home";
const LICENSES_ADDRESS: &str = "about:licenses";
const PAGES: [HostPage; 2] = [HostPage::Home, HostPage::Licenses];
const INTER_LICENSE: &str = include_str!("../fonts/Inter-LICENSE");
const PAGE_PADDING: u16 = 16;
const PAGE_GAP: u16 = 8;
const PANEL_PADDING: u16 = 12;
const PANEL_GAP: u16 = 8;
const ROW_GAP: u16 = 4;
const LICENSE_GAP: u16 = 12;
const NAME_FONT_PX: u16 = 24;
const HEADING_FONT_PX: u16 = 20;
const BODY_FONT_PX: u16 = 16;
const DETAIL_FONT_PX: u16 = 14;
const SHORTCUTS: [(&str, &str); 6] = [
    ("Ctrl+L", "Focus or reveal the address bar"),
    ("Ctrl+T", "Open a new tab"),
    ("Ctrl+W", "Close the active tab"),
    ("Ctrl+Tab", "Switch to the next tab"),
    ("F5", "Reload the active pane"),
    ("F12", "Toggle DevTools"),
];
const GUIDE_ROWS: [(&str, &str); 3] = [
    (
        "Multi-drop",
        "Drop files on a pane to split up to 2x2, or on the tab bar for new tabs",
    ),
    (
        "Address bar",
        "Point at the top edge of a loaded pane to reveal its bar",
    ),
    ("Host pages", "about:home, about:licenses"),
];

#[derive(Copy, Clone)]
pub enum HostPage {
    Home,
    Licenses,
}

impl HostPage {
    pub fn find(address: &str) -> Result<Self, String> {
        if let Some(page) = PAGES
            .into_iter()
            .find(|page| page.get_address().eq_ignore_ascii_case(address))
        {
            return Ok(page);
        }
        let addresses: Vec<&str> = PAGES.iter().map(|page| page.get_address()).collect();
        Err(format!(
            "there is no page at {address}, nak has {}",
            addresses.join(", ")
        ))
    }

    pub fn get_address(self) -> &'static str {
        match self {
            Self::Home => HOME_ADDRESS,
            Self::Licenses => LICENSES_ADDRESS,
        }
    }

    pub fn get_title(self) -> &'static str {
        match self {
            Self::Home => "Home",
            Self::Licenses => "Licenses",
        }
    }

    pub fn build(self, ui: &mut Ui<&mut LayoutSolver>) {
        match self {
            Self::Home => build_home(ui),
            Self::Licenses => build_licenses(ui),
        }
    }
}

fn build_home(ui: &mut Ui<&mut LayoutSolver>) {
    let theme = ui.theme;
    let page = Style::new()
        .col()
        .center_main()
        .center_cross()
        .pad(PAGE_PADDING)
        .gap(PAGE_GAP)
        .bg(theme.surface);
    ui.container(page, |ui| {
        let name = Style::new().font(NAME_FONT_PX).text_color(theme.text);
        ui.text(name, "nak");
        let version = Style::new()
            .font(DETAIL_FONT_PX)
            .text_color(theme.text_muted);
        ui.text_fmt(
            version,
            format_args!("version {}", env!("CARGO_PKG_VERSION")),
        );
        let invite = Style::new().font(BODY_FONT_PX).text_color(theme.text);
        ui.text(
            invite,
            "Drop a .nak file on this window or type its path in the address bar",
        );
        let panel = ui
            .style_panel()
            .col()
            .pad(PANEL_PADDING)
            .gap(PANEL_GAP)
            .bg(theme.bg);
        ui.container(panel, |ui| {
            write_rows(ui, &SHORTCUTS);
            ui.separator();
            write_rows(ui, &GUIDE_ROWS);
        });
    });
}

fn write_rows(ui: &mut Ui<&mut LayoutSolver>, rows: &[(&str, &str)]) {
    let value_style = Style::new().font(DETAIL_FONT_PX).text_color(ui.theme.text);
    ui.container(Style::new().col().gap(ROW_GAP), |ui| {
        for &(key, value) in rows {
            ui.kv_row_with(key, |ui| {
                ui.text(value_style, value);
            });
        }
    });
}

fn build_licenses(ui: &mut Ui<&mut LayoutSolver>) {
    let theme = ui.theme;
    let page = Style::new()
        .col()
        .pad(PAGE_PADDING)
        .gap(LICENSE_GAP)
        .bg(theme.surface);
    ui.container(page, |ui| {
        let heading = Style::new().font(HEADING_FONT_PX).text_color(theme.text);
        ui.text(heading, "Inter");
        let text = Style::new()
            .font(DETAIL_FONT_PX)
            .text_color(theme.text_muted);
        ui.text(text, INTER_LICENSE);
    });
}
