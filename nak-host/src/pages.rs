#![forbid(unsafe_code)]

use crate::layout::LayoutSolver;
use crate::os_associations::Registration;
use crate::os_startup::IS_SMOOTH_SCROLL_SETTABLE;
use crate::scroll::WheelStep;
use crate::settings::{CloseLastView, SettingsAction, SettingsState};
use nak_ui::{Style, Tone, Ui, Variant, id, with_alpha};

pub const ABOUT_SCHEME: &str = "about:";
pub const DISABLED_ALPHA: u8 = 0x60;
const HOME_ADDRESS: &str = "about:home";
const LICENSES_ADDRESS: &str = "about:licenses";
const SETTINGS_ADDRESS: &str = "about:settings";
const PAGES: [HostPage; 3] = [HostPage::Home, HostPage::Licenses, HostPage::Settings];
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
const SECTION_GAP: u16 = 32;
const SETTING_GAP: u16 = 16;
const LABEL_GAP: u16 = 4;
const CONTROL_GAP: u16 = 8;
const WHEEL_LINES_WIDTH: u16 = 56;
const NAME_FONT_PX: u16 = 24;
const HEADING_FONT_PX: u16 = 20;
const BODY_FONT_PX: u16 = 16;
const DETAIL_FONT_PX: u16 = 14;
const TRACK_SHORTCUT: &str = "Shift+click track";
const SCROLL_BY_PAGE_TOWARD_POINTER: &str = "Scroll by page toward pointer";
const JUMP_TO_CLICKED_SPOT_LABEL: &str = "Jump to clicked spot";
const SMOOTH_SCROLL_TOGGLE: u64 = id("settings_smooth_scroll");
const DECREASE_WHEEL_LINES: u64 = id("settings_decrease_wheel_lines");
const INCREASE_WHEEL_LINES: u64 = id("settings_increase_wheel_lines");
const JUMP_TO_CLICKED_SPOT: u64 = id("settings_jump_to_clicked_spot");
const SCROLL_BY_PAGE: u64 = id("settings_scroll_by_page");
const USE_SYSTEM_SCROLL: u64 = id("settings_use_system_scroll");
const SHOW_HOME_ON_LAST_TAB: u64 = id("settings_show_home_on_last_tab");
const SHOW_HOME_ON_EVERY_TAB: u64 = id("settings_show_home_on_every_tab");
const NEVER_SHOW_HOME: u64 = id("settings_never_show_home");
const AUTO_HIDE_ADDRESS_BAR: u64 = id("settings_auto_hide_address_bar");
const ALWAYS_SHOW_ADDRESS_BAR: u64 = id("settings_always_show_address_bar");
const FETCH_SYMBOLS_ON_FAULT: u64 = id("settings_fetch_symbols_on_fault");
const FETCH_SYMBOLS_ON_LOAD: u64 = id("settings_fetch_symbols_on_load");
const REGISTER: u64 = id("settings_register");
const UNREGISTER: u64 = id("settings_unregister");
const OPEN_LATEST_CRASH_REPORT: u64 = id("settings_open_latest_crash_report");
const OPEN_CRASH_REPORTS: u64 = id("settings_open_crash_reports");
const OPEN_DATA_DIR: u64 = id("settings_open_data_dir");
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
            (TRACK_SHORTCUT,      SCROLL_BY_PAGE_TOWARD_POINTER),
        ],
    },
];

#[derive(Copy, Clone)]
pub enum HostPage {
    Home,
    Licenses,
    Settings,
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
            Self::Settings => SETTINGS_ADDRESS,
        }
    }

    pub fn get_title(self) -> &'static str {
        match self {
            Self::Home => "Home",
            Self::Licenses => "Licenses",
            Self::Settings => "Settings",
        }
    }

    pub fn build(self, ui: &mut Ui<&mut LayoutSolver>, settings: &SettingsState) {
        match self {
            Self::Home => build_home(ui, settings.values.scroll.track_pages),
            Self::Licenses => build_licenses(ui),
            Self::Settings => build_settings(ui, settings),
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

pub fn find_settings_action(id: u64) -> Option<SettingsAction> {
    let action = match id {
        SMOOTH_SCROLL_TOGGLE => SettingsAction::ToggleSmoothScroll,
        DECREASE_WHEEL_LINES => SettingsAction::DecreaseWheelLines,
        INCREASE_WHEEL_LINES => SettingsAction::IncreaseWheelLines,
        JUMP_TO_CLICKED_SPOT => SettingsAction::JumpToClickedSpot,
        SCROLL_BY_PAGE => SettingsAction::ScrollByPage,
        USE_SYSTEM_SCROLL => SettingsAction::UseSystemScroll,
        SHOW_HOME_ON_LAST_TAB => SettingsAction::ShowHomeOnLastTab,
        SHOW_HOME_ON_EVERY_TAB => SettingsAction::ShowHomeOnEveryTab,
        NEVER_SHOW_HOME => SettingsAction::NeverShowHome,
        AUTO_HIDE_ADDRESS_BAR => SettingsAction::AutoHideAddressBar,
        ALWAYS_SHOW_ADDRESS_BAR => SettingsAction::AlwaysShowAddressBar,
        FETCH_SYMBOLS_ON_FAULT => SettingsAction::FetchSymbolsOnFault,
        FETCH_SYMBOLS_ON_LOAD => SettingsAction::FetchSymbolsOnLoad,
        REGISTER => SettingsAction::Register,
        UNREGISTER => SettingsAction::Unregister,
        OPEN_LATEST_CRASH_REPORT => SettingsAction::OpenLatestCrashReport,
        OPEN_CRASH_REPORTS => SettingsAction::OpenCrashReports,
        OPEN_DATA_DIR => SettingsAction::OpenDataDir,
        _ => return None,
    };
    Some(action)
}

struct ShortcutGroup {
    title: &'static str,
    shortcuts: &'static [(&'static str, &'static str)],
}

fn build_home(ui: &mut Ui<&mut LayoutSolver>, track_pages: bool) {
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
        write_shortcuts(ui, track_pages);
    });
}

fn write_shortcuts(ui: &mut Ui<&mut LayoutSolver>, track_pages: bool) {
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
                            let value = if key == TRACK_SHORTCUT && track_pages {
                                JUMP_TO_CLICKED_SPOT_LABEL
                            } else {
                                value
                            };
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

fn build_settings(ui: &mut Ui<&mut LayoutSolver>, settings: &SettingsState) {
    let theme = ui.theme;
    let page = Style::new()
        .col()
        .center_cross()
        .pad(PAGE_PADDING)
        .bg(theme.surface);
    ui.container(page, |ui| {
        ui.container(Style::new().col().gap(SECTION_GAP), |ui| {
            if let Some(banner) = settings.get_banner() {
                ui.banner(Tone::Warning, banner, |_| {});
            }
            write_scroll_settings(ui, settings);
            write_tab_settings(ui, settings);
            write_guest_settings(ui, settings);
            write_system_settings(ui, settings);
        });
    });
}

fn write_scroll_settings(ui: &mut Ui<&mut LayoutSolver>, settings: &SettingsState) {
    let theme = ui.theme;
    let scroll = settings.values.scroll;
    ui.container(Style::new().col().expand_w().gap(SETTING_GAP), |ui| {
        let heading = Style::new().row().center_cross().expand_w().gap(COLUMN_GAP);
        ui.container(heading, |ui| {
            write_heading(ui, "Scroll");
            ui.node(Style::new().expand_w());
            let has_keys = settings.has_scroll_keys();
            write_button(ui, USE_SYSTEM_SCROLL, "Use system settings", has_keys);
        });
        if IS_SMOOTH_SCROLL_SETTABLE {
            write_setting(ui, "Smooth scrolling", None, |ui| {
                ui.toggle(SMOOTH_SCROLL_TOGGLE, "", scroll.is_smooth);
            });
        }
        write_setting(ui, "Scroll speed (lines per notch)", None, |ui| {
            let can_decrease = !matches!(scroll.wheel_step, WheelStep::Lines(0 | 1));
            write_button(ui, DECREASE_WHEEL_LINES, "-", can_decrease);
            let value = Style::new()
                .w(WHEEL_LINES_WIDTH)
                .center_main()
                .font(BODY_FONT_PX)
                .text_color(theme.text);
            match scroll.wheel_step {
                WheelStep::Lines(lines) => ui.text(value, lines),
                WheelStep::Page => ui.text(value, "Page"),
            };
            let can_increase = matches!(scroll.wheel_step, WheelStep::Lines(_));
            write_button(ui, INCREASE_WHEEL_LINES, "+", can_increase);
        });
        let track_note = Some("Shift+click does the other one");
        write_setting(ui, "Click on the scrollbar track", track_note, |ui| {
            let page = scroll.track_pages;
            write_option(ui, JUMP_TO_CLICKED_SPOT, JUMP_TO_CLICKED_SPOT_LABEL, !page);
            write_option(ui, SCROLL_BY_PAGE, "Scroll by page", page);
        });
    });
}

fn write_tab_settings(ui: &mut Ui<&mut LayoutSolver>, settings: &SettingsState) {
    let values = settings.values;
    ui.container(Style::new().col().expand_w().gap(SETTING_GAP), |ui| {
        write_heading(ui, "Tabs and views");
        let close_label = "Show Home before closing the last view of a tab";
        let close_note = Some("Applies to Ctrl+W");
        write_setting(ui, close_label, close_note, |ui| {
            let close = values.close_last_view;
            let on_last_tab = close == CloseLastView::HomeOnLastTab;
            write_option(ui, SHOW_HOME_ON_LAST_TAB, "On the last tab", on_last_tab);
            let on_every_tab = close == CloseLastView::HomeOnEveryTab;
            write_option(ui, SHOW_HOME_ON_EVERY_TAB, "On every tab", on_every_tab);
            write_option(ui, NEVER_SHOW_HOME, "Never", close == CloseLastView::Close);
        });
        write_setting(ui, "Address bar", None, |ui| {
            let always = values.always_shows_address_bar;
            write_option(ui, AUTO_HIDE_ADDRESS_BAR, "Auto-hide", !always);
            write_option(ui, ALWAYS_SHOW_ADDRESS_BAR, "Always visible", always);
        });
    });
}

fn write_guest_settings(ui: &mut Ui<&mut LayoutSolver>, settings: &SettingsState) {
    ui.container(Style::new().col().expand_w().gap(SETTING_GAP), |ui| {
        write_heading(ui, "Guests");
        let fetch_label = "Fetch the symbol table of a nak:// guest";
        let fetch_note = Some("It names the function where a guest stopped");
        write_setting(ui, fetch_label, fetch_note, |ui| {
            let on_load = settings.values.fetches_symbols_on_load;
            write_option(ui, FETCH_SYMBOLS_ON_FAULT, "When it stops", !on_load);
            write_option(ui, FETCH_SYMBOLS_ON_LOAD, "On every load", on_load);
        });
    });
}

fn write_system_settings(ui: &mut Ui<&mut LayoutSolver>, settings: &SettingsState) {
    ui.container(Style::new().col().expand_w().gap(SETTING_GAP), |ui| {
        write_heading(ui, "System");
        let registration = settings.registration;
        let state = match registration {
            Registration::RegisteredToThisNak => "Registered to this nak",
            Registration::NotRegistered => "Not registered",
            Registration::RegisteredToAnotherPath => "Registered to another path",
        };
        write_setting(ui, ".nak files and nak:// links", Some(state), |ui| {
            let can_register = registration != Registration::RegisteredToThisNak;
            write_button(ui, REGISTER, "Register", can_register);
            let can_unregister = registration != Registration::NotRegistered;
            write_button(ui, UNREGISTER, "Unregister", can_unregister);
        });
        if let Some(crashes) = &settings.crashes {
            let noun = if crashes.count == 1 {
                "report"
            } else {
                "reports"
            };
            let latest = crashes.latest.file_name().unwrap_or_default();
            let summary = format!("{} {noun}, latest {}", crashes.count, latest.display());
            write_setting(ui, "Crash reports", Some(&summary), |ui| {
                write_button(ui, OPEN_LATEST_CRASH_REPORT, "Open latest", true);
                write_button(ui, OPEN_CRASH_REPORTS, "Open folder", true);
            });
        }
        let location = match &settings.data_dir {
            Some(data_dir) => format!("{} ({})", data_dir.path.display(), data_dir.source),
            None => "unavailable".to_owned(),
        };
        write_setting(ui, "Data folder", Some(&location), |ui| {
            if settings.data_dir.is_some() {
                write_button(ui, OPEN_DATA_DIR, "Open folder", true);
            }
        });
    });
}

fn write_heading(ui: &mut Ui<&mut LayoutSolver>, title: &str) {
    let heading = Style::new()
        .font(HEADING_FONT_PX)
        .text_color(ui.theme.primary);
    ui.text(heading, title);
}

fn write_setting(
    ui: &mut Ui<&mut LayoutSolver>,
    label: &str,
    explanation: Option<&str>,
    controls: impl FnOnce(&mut Ui<&mut LayoutSolver>),
) {
    let text = Style::new()
        .wrap()
        .font(BODY_FONT_PX)
        .text_color(ui.theme.text);
    let row = Style::new().row().center_cross().expand_w().gap(COLUMN_GAP);
    ui.container(row, |ui| {
        ui.container(Style::new().col().gap(LABEL_GAP), |ui| {
            ui.text(text, label);
            if let Some(explanation) = explanation {
                ui.text(text, explanation);
            }
        });
        ui.node(Style::new().expand_w());
        ui.container(Style::new().row().center_cross().gap(CONTROL_GAP), controls);
    });
}

fn write_button(ui: &mut Ui<&mut LayoutSolver>, id: u64, label: &str, is_enabled: bool) {
    let style = if is_enabled {
        ui.style_button(id, Variant::Secondary)
    } else {
        let color = with_alpha(ui.theme.text_muted, DISABLED_ALPHA);
        ui.style_button(0, Variant::Secondary).text_color(color)
    };
    ui.text(style.font(BODY_FONT_PX), label);
}

fn write_option(ui: &mut Ui<&mut LayoutSolver>, id: u64, label: &str, is_selected: bool) {
    let id = if is_selected { 0 } else { id };
    ui.selectable_pill(id, label, is_selected);
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use super::*;
    use crate::atlas::BakedAtlas;
    use crate::data_dir::DataDir;
    use crate::data_dir::tests::TempDir;
    use crate::layout::tests::DeterministicAtlas;
    use crate::layout::{ClipRect, NodeRect};
    use crate::settings::{CrashReports, Settings};
    use nak_abi::LAYOUT_WRAP;

    const PANE_WIDTH: i32 = 640;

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
            HostPage::Home.build(&mut ui, &SettingsState::default());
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

    #[test]
    fn a_settings_button_carries_its_action_only_while_the_action_can_change_something() {
        let collect_actions = |settings: &SettingsState| -> Vec<SettingsAction> {
            let mut solver = LayoutSolver::new();
            let mut ui = solver.begin_host_frame(0, 0);
            HostPage::Settings.build(&mut ui, settings);
            (solver.elements().iter())
                .filter_map(|element| find_settings_action(element.id))
                .collect()
        };
        let smooth = IS_SMOOTH_SCROLL_SETTABLE.then_some(SettingsAction::ToggleSmoothScroll);
        let mut settings = SettingsState::default();
        let at_start = [
            SettingsAction::DecreaseWheelLines,
            SettingsAction::IncreaseWheelLines,
            SettingsAction::ScrollByPage,
            SettingsAction::ShowHomeOnEveryTab,
            SettingsAction::NeverShowHome,
            SettingsAction::AlwaysShowAddressBar,
            SettingsAction::FetchSymbolsOnLoad,
            SettingsAction::Register,
        ];
        let expected: Vec<SettingsAction> = smooth.into_iter().chain(at_start).collect();
        assert_eq!(collect_actions(&settings), expected);

        let scroll = &mut settings.values.scroll;
        scroll.wheel_step = WheelStep::Page;
        scroll.track_pages = true;
        settings.values.close_last_view = CloseLastView::Close;
        settings.values.always_shows_address_bar = true;
        settings.values.fetches_symbols_on_load = true;
        settings.registration = Registration::RegisteredToThisNak;
        settings.data_dir = Some(DataDir {
            path: PathBuf::from("data"),
            source: "default",
        });
        settings.crashes = Some(CrashReports {
            count: 1,
            latest: PathBuf::from("data/crashes/nak-crash-1-1.txt"),
        });
        let at_page = [
            SettingsAction::DecreaseWheelLines,
            SettingsAction::JumpToClickedSpot,
            SettingsAction::ShowHomeOnLastTab,
            SettingsAction::ShowHomeOnEveryTab,
            SettingsAction::AutoHideAddressBar,
            SettingsAction::FetchSymbolsOnFault,
            SettingsAction::Unregister,
            SettingsAction::OpenLatestCrashReport,
            SettingsAction::OpenCrashReports,
            SettingsAction::OpenDataDir,
        ];
        let expected: Vec<SettingsAction> = smooth.into_iter().chain(at_page).collect();
        assert_eq!(collect_actions(&settings), expected);

        settings.registration = Registration::RegisteredToAnotherPath;
        let registration_actions: Vec<SettingsAction> = collect_actions(&settings)
            .into_iter()
            .filter(|action| {
                matches!(
                    action,
                    SettingsAction::Register | SettingsAction::Unregister
                )
            })
            .collect();
        assert_eq!(
            registration_actions,
            [SettingsAction::Register, SettingsAction::Unregister]
        );
    }

    #[test]
    fn every_element_of_the_settings_page_stays_inside_a_narrow_pane() {
        let dir = TempDir::create("pages-settings-width");
        let invalid = "wheel_lines=20\nscrollbar_track=left\nclose_last_view=sometimes\naddress_bar=maybe\nsymbol_fetch=never\n";
        fs::write(dir.path.join("settings.cfg"), invalid).unwrap();
        let data_dir = DataDir {
            path: dir.path.clone(),
            source: "--data-dir",
        };
        let mut settings = SettingsState::read(Settings::default(), Some(data_dir));
        assert!(settings.get_banner().is_some());
        settings.registration = Registration::RegisteredToAnotherPath;
        let long_path = PathBuf::from(
            "C:/Users/someone with a long name/AppData/Local/Programs/nak/portable/nak-data/profile",
        );
        settings.crashes = Some(CrashReports {
            count: 12,
            latest: long_path.join("crashes/nak-crash-1763460000-123456.txt"),
        });
        settings.data_dir = Some(DataDir {
            path: long_path,
            source: "portable nak-data",
        });

        let mut solver = LayoutSolver::new();
        let mut ui = solver.begin_host_frame(0, 0);
        HostPage::Settings.build(&mut ui, &settings);
        let viewport = ClipRect::from_viewport(0, 0, PANE_WIDTH, 2000);
        solver.solve(viewport, 0, -1, -1, 0, None, None, &BakedAtlas, &mut []);
        for index in 0..solver.elements().len() {
            let rect = solver.get_node_rect(index);
            assert!(
                rect.x >= 0 && rect.x + rect.w <= PANE_WIDTH,
                "element {index} at {rect:?}"
            );
        }
    }
}
