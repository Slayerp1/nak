#![forbid(unsafe_code)]

use crate::layout::LayoutSolver;
use nak_ui::{Style, Ui};

pub const ABOUT_SCHEME: &str = "about:";
const HOME_ADDRESS: &str = "about:home";
const LICENSES_ADDRESS: &str = "about:licenses";
const PAGES: [HostPage; 2] = [HostPage::Home, HostPage::Licenses];
const INTER_LICENSE: &str = include_str!("../fonts/Inter-LICENSE");
const PAGE_PADDING: u16 = 24;
const PAGE_GAP: u16 = 36;
const HEADER_GAP: u16 = 8;
const ROW_GAP: u16 = 8;
const KEY_WIDTH: u16 = 160;
const COLUMN_GAP: u16 = 16;
const GROUP_WIDTH: u16 = 432;
const GROUP_GAP: u16 = 16;
const LICENSE_GAP: u16 = 12;
const NAME_FONT_PX: u16 = 24;
const HEADING_FONT_PX: u16 = 20;
const BODY_FONT_PX: u16 = 16;
const DETAIL_FONT_PX: u16 = 14;
#[rustfmt::skip]
const SHORTCUT_GROUPS: [ShortcutGroup; 4] = [
    ShortcutGroup {
        title: "Tabs",
        shortcuts: &[
            ("Ctrl+T",         "New tab"),
            ("Ctrl+Shift+W",   "Close tab"),
            ("Ctrl+Tab",       "Next tab"),
            ("Ctrl+Shift+Tab", "Previous tab"),
            ("Middle click",   "Close tab under pointer"),
        ],
    },
    ShortcutGroup {
        title: "Views",
        shortcuts: &[
            ("Ctrl+\\",  "New view"),
            ("Ctrl+W",   "Close view"),
            ("Ctrl+.",   "Next view"),
            ("Ctrl+,",   "Previous view"),
            ("Alt+1..4", "Select view"),
        ],
    },
    ShortcutGroup {
        title: "Layout",
        shortcuts: &[
            ("Alt+\\",          "Next layout"),
            ("Shift+Alt+\\",    "Previous layout"),
            ("Shift+Alt+Arrow", "Move divider, also WASD"),
            ("Shift+Alt+0",     "Reset dividers"),
        ],
    },
    ShortcutGroup {
        title: "Page",
        shortcuts: &[
            ("Ctrl+L",            "Focus address bar"),
            ("Alt+Enter",         "Open address in new tab"),
            ("Shift+Alt+Enter",   "Open address in new view"),
            ("F5 or Ctrl+R",      "Reload view"),
            ("F12",               "Toggle DevTools"),
            ("PgUp/PgDn",         "Scroll by page, also Space"),
            ("Home/End",          "Scroll to top or bottom"),
            ("Shift+click track", "Scroll by page toward pointer"),
        ],
    },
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

pub fn build_status_page(ui: &mut Ui<&mut LayoutSolver>, address: &str, status: &str) {
    let theme = ui.theme;
    let page = Style::new()
        .col()
        .center_main()
        .center_cross()
        .pad(PAGE_PADDING)
        .gap(HEADER_GAP)
        .bg(theme.surface);
    ui.container(page, |ui| {
        let address_style = Style::new().font(BODY_FONT_PX).text_color(theme.text);
        ui.text(address_style, address);
        let status_style = Style::new().font(BODY_FONT_PX).text_color(theme.text_muted);
        ui.text(status_style, status);
    });
}

struct ShortcutGroup {
    title: &'static str,
    shortcuts: &'static [(&'static str, &'static str)],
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
        let header = Style::new().col().center_cross().gap(HEADER_GAP);
        ui.container(header, |ui| {
            let name = Style::new().font(NAME_FONT_PX).text_color(theme.text);
            ui.text(name, "nak");
            let version = Style::new().font(BODY_FONT_PX).text_color(theme.text_muted);
            ui.text(
                version,
                format_args!("version {}", env!("CARGO_PKG_VERSION")),
            );
            let invite = Style::new().font(BODY_FONT_PX).text_color(theme.text);
            ui.text(
                invite,
                "Drop a .nak file on this window or type its path in the address bar",
            );
        });
        write_shortcuts(ui);
    });
}

fn write_shortcuts(ui: &mut Ui<&mut LayoutSolver>) {
    let theme = ui.theme;
    let title_style = Style::new().font(HEADING_FONT_PX).text_color(theme.primary);
    let key_style = Style::new()
        .w(KEY_WIDTH)
        .font(HEADING_FONT_PX)
        .text_color(theme.text);
    let value_style = Style::new().font(BODY_FONT_PX).text_color(theme.text_muted);
    let pairs = Style::new().row().wrap().center_main().gap(GROUP_GAP);
    ui.container(pairs, |ui| {
        for pair in SHORTCUT_GROUPS.chunks(2) {
            ui.container(pairs, |ui| {
                for group in pair {
                    ui.container(Style::new().col().w(GROUP_WIDTH).gap(ROW_GAP), |ui| {
                        ui.text(title_style, group.title);
                        for &(key, value) in group.shortcuts {
                            let row = Style::new().row().center_cross().gap(COLUMN_GAP);
                            ui.container(row, |ui| {
                                ui.text(key_style, key);
                                ui.text(value_style, value);
                            });
                        }
                    });
                }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::tests::DeterministicAtlas;
    use crate::layout::{ClipRect, NodeRect};
    use nak_abi::LAYOUT_WRAP;

    #[test]
    fn the_shortcut_groups_land_in_four_two_or_one_columns_with_every_line_centered() {
        let pair_w = i32::from(2 * GROUP_WIDTH + GROUP_GAP);
        let all_w = 2 * pair_w + i32::from(GROUP_GAP);
        let padding = i32::from(PAGE_PADDING);
        let cases: [(i32, &[usize]); 3] = [
            (all_w + 100, &[4]),
            (pair_w, &[2, 2]),
            (pair_w - 1, &[1, 1, 1, 1]),
        ];
        let mut solver = LayoutSolver::new();
        let atlas = DeterministicAtlas;
        for (inner_w, shape) in cases {
            let mut ui = solver.begin_host_frame(0, 0);
            HostPage::Home.build(&mut ui);
            let viewport = ClipRect::from_viewport(0, 0, inner_w + 2 * padding, 2000);
            solver.solve(viewport, 0, -1, -1, 0, None, None, &atlas, &mut []);
            let elements = solver.elements();
            let outer = (elements.iter())
                .position(|element| element.layout_flags & LAYOUT_WRAP != 0)
                .unwrap();
            let groups: Vec<NodeRect> = (outer..elements.len())
                .filter(|&index| {
                    let parent = elements[index].parent_idx as usize;
                    parent > outer && elements[parent].parent_idx as usize == outer
                })
                .map(|index| solver.get_node_rect(index))
                .collect();
            assert_eq!(solver.get_node_rect(outer).w, inner_w.min(all_w));
            let lines: Vec<&[NodeRect]> = groups.chunk_by(|a, b| a.y == b.y).collect();
            let found: Vec<usize> = lines.iter().map(|line| line.len()).collect();
            assert_eq!(found, shape, "inner width {inner_w}");
            for line in lines {
                let last = line[line.len() - 1];
                let left = line[0].x - padding;
                let right = padding + inner_w - (last.x + last.w);
                assert!(left.abs_diff(right) <= 1, "inner width {inner_w}");
            }
        }
    }
}
