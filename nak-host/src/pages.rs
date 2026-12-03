#![forbid(unsafe_code)]

use std::env;

use crate::layout::{FontMetrics, LayoutSolver, measure_text_width};
use crate::net::{KeySource, LoadError, RemoteAddress};
use crate::os::associations::Registration;
use crate::os::desktop::IS_SMOOTH_SCROLL_SETTABLE;
use crate::pins::{HostPin, PinStoreError, format_pinned_date};
use crate::scale::ZOOM_STEPS;
use crate::scroll::WheelStep;
use crate::settings::{CloseLastView, Settings, SettingsAction, SettingsState};
use nak_abi::element::DISABLED_ID;
use nak_abi::{RELEASE_DATE, encode_pubkey_hex, icon};
use nak_ui::{Ext, Style, Tone, Ui, Variant, icon_text, id, item_id, item_index};

pub const ABOUT_SCHEME: &str = "about:";
const HOME_ADDRESS: &str = "about:home";
const LICENSES_ADDRESS: &str = "about:licenses";
const SETTINGS_ADDRESS: &str = "about:settings";
const PAGES: [HostPage; 3] = [HostPage::Home, HostPage::Licenses, HostPage::Settings];
const INTER_LICENSE: &str = include_str!("../fonts/Inter-LICENSE");
const CASCADIA_LICENSE: &str = include_str!("../fonts/CascadiaCode-LICENSE");
const PAGE_PADDING: u16 = 24;
const PAGE_GAP: u16 = 36;
const HEADER_GAP: u16 = 8;
const ROW_GAP: u16 = 8;
const COLUMN_GAP: u16 = 16;
const GROUP_WIDTH: u16 = 448;
const GROUP_GAP: u16 = 16;
const LICENSE_GAP: u16 = 12;
const SETTINGS_PADDING_Y: u16 = 40;
const SETTINGS_MAX_WIDTH: u16 = 720;
const SECTION_GAP: u16 = 36;
const HEADING_GAP: u16 = 12;
const HEADING_INDENT: u16 = 4;
const CARD_RADIUS: u16 = 12;
const SETTING_PADDING_X: u16 = 20;
const SETTING_PADDING_Y: u16 = 14;
const SETTING_COLUMN_GAP: u16 = 24;
const SETTING_MIN_HEIGHT: u16 = 68;
const SETTING_TEXT_MIN_WIDTH: u16 = 230;
const LABEL_GAP: u16 = 3;
const CONTROL_GAP: u16 = 8;
const STEPPER_RADIUS: u16 = 8;
const STEP_BUTTON_RADIUS: u16 = 7;
const STEP_BUTTON_WIDTH: u16 = 40;
const STEP_BUTTON_HEIGHT: u16 = 38;
const STEP_VALUE_WIDTH: u16 = 64;
const NAME_FONT_PX: u16 = 24;
const TITLE_FONT_PX: u16 = 28;
const HEADING_FONT_PX: u16 = 20;
const LABEL_FONT_PX: u16 = 18;
const STEP_FONT_PX: u16 = 20;
const DETAIL_FONT_PX: u16 = 14;
const PIN_PAGE_MAX_WIDTH: u16 = 720;
const PIN_PAGE_GAP: u16 = 16;
const KEY_LINE_GAP: u16 = 4;
const KEY_GROUP_DIGITS: usize = 8;
const KEY_DOT_SIZE: u16 = 5;
const KEY_DOT_GAP: u16 = 2;
const KEY_DOT_COLORS: [u32; 16] = [
    0xE619_4BFF,
    0xF582_31FF,
    0xFFE1_19FF,
    0x84E1_2EFF,
    0x3CB4_4BFF,
    0xAAFF_C3FF,
    0x00BF_A5FF,
    0x42D4_F4FF,
    0x5B7B_F0FF,
    0xDCBE_FFFF,
    0xB45E_E8FF,
    0xF032_E6FF,
    0xFF70_96FF,
    0xB579_3AFF,
    0xFFFF_FFFF,
    0xA9A9_A9FF,
];
const TAB_DOTS_ON_COLORS: [u32; 3] = [KEY_DOT_COLORS[0], KEY_DOT_COLORS[4], KEY_DOT_COLORS[8]];
const TRACK_SHORTCUT: &str = "Shift+click scrollbar";
const SCROLL_BY_PAGE_TOWARD_POINTER: &str = "Scroll one page toward click";
const JUMP_TO_CLICKED_SPOT_LABEL: &str = "Jump to clicked spot";
const SMOOTH_SCROLL_TOGGLE: u64 = id("settings_smooth_scroll");
const DECREASE_WHEEL_LINES: u64 = id("settings_decrease_wheel_lines");
const INCREASE_WHEEL_LINES: u64 = id("settings_increase_wheel_lines");
const JUMP_TO_CLICKED_SPOT: u64 = id("settings_jump_to_clicked_spot");
const SCROLL_BY_PAGE: u64 = id("settings_scroll_by_page");
const SHOW_HOME_ON_LAST_TAB: u64 = id("settings_show_home_on_last_tab");
const SHOW_HOME_ON_EVERY_TAB: u64 = id("settings_show_home_on_every_tab");
const NEVER_SHOW_HOME: u64 = id("settings_never_show_home");
const AUTO_HIDE_ADDRESS_BAR: u64 = id("settings_auto_hide_address_bar");
const ALWAYS_SHOW_ADDRESS_BAR: u64 = id("settings_always_show_address_bar");
const FETCH_SYMBOLS_ON_FAULT: u64 = id("settings_fetch_symbols_on_fault");
const FETCH_SYMBOLS_ON_LOAD: u64 = id("settings_fetch_symbols_on_load");
const DEFAULT_ZOOM_ID_NAME: &str = "settings_default_zoom";
const UI_ZOOM_ID_NAME: &str = "settings_ui_zoom";
const WHEEL_ZOOM_TOGGLE: u64 = id("settings_wheel_zoom");
const TAB_DOTS_TOGGLE: u64 = id("settings_tab_dots");
const TAB_DOTS_INFO: u64 = id("settings_tab_dots_info");
const REGISTER: u64 = id("settings_register");
const UNREGISTER: u64 = id("settings_unregister");
const OPEN_LATEST_CRASH_REPORT: u64 = id("settings_open_latest_crash_report");
const OPEN_CRASH_REPORTS: u64 = id("settings_open_crash_reports");
const OPEN_DATA_DIR: u64 = id("settings_open_data_dir");
const RESET_TO_DEFAULTS: u64 = id("settings_reset_to_defaults");
const PIN_LEAVE: u64 = id("pin_failure_leave");
const PIN_RELOAD: u64 = id("pin_failure_reload");
const PIN_TRUST_NEW_KEY: u64 = id("pin_failure_trust_new_key");
const PIN_OPEN_WITHOUT_LINK_KEY: u64 = id("pin_failure_open_without_link_key");
const PIN_START_NEW_STORE: u64 = id("pin_failure_start_new_store");
const SETTING_ROW: Style<Ext> = Style::new()
    .row()
    .center_cross()
    .expand_w()
    .pad_xy(SETTING_PADDING_X, SETTING_PADDING_Y)
    .min_h(SETTING_MIN_HEIGHT);
const SETTING_TEXT: Style<Ext> = Style::new()
    .expand_w()
    .gap(LABEL_GAP)
    .min_w(SETTING_TEXT_MIN_WIDTH);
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
            ("Ctrl++ or Ctrl+-",  "Zoom view, also Ctrl+wheel"),
            ("Ctrl+0",            "Reset zoom"),
            ("F12",               "Toggle DevTools"),
            ("PgUp/PgDn",         "Scroll by page, also Space"),
            ("Home/End",          "Scroll to top or bottom"),
            (TRACK_SHORTCUT,      SCROLL_BY_PAGE_TOWARD_POINTER),
        ],
    },
];

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum PinFailureAction {
    Leave,
    Reload,
    TrustNewKey,
    OpenWithoutLinkKey,
    StartNewStore,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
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

    pub fn build(
        self,
        ui: &mut Ui<&mut LayoutSolver>,
        settings: &SettingsState,
        metrics: &mut impl FontMetrics,
    ) {
        match self {
            Self::Home => build_home(ui, settings.values.scroll.track_pages, metrics),
            Self::Licenses => build_licenses(ui),
            Self::Settings => build_settings(ui, settings),
        }
    }
}

pub fn build_status_page(ui: &mut Ui<&mut LayoutSolver>, address: &str, status: &str) {
    let theme = ui.theme;
    let page = Style::new()
        .center_main()
        .center_cross()
        .pad(PAGE_PADDING)
        .gap(HEADER_GAP)
        .bg(theme.surface);
    ui.container(page, |ui| {
        let address_style = Style::new();
        ui.text(address_style, address);
        let status_style = ui.style_text_muted();
        ui.text(status_style, status);
    });
}

pub fn build_pin_failure_page(
    ui: &mut Ui<&mut LayoutSolver>,
    remote: &RemoteAddress,
    error: &LoadError,
    now_secs: u64,
) {
    let theme = ui.theme;
    let page = Style::new()
        .scroll_y()
        .center_main()
        .center_cross()
        .pad(PAGE_PADDING)
        .bg(theme.surface);
    let column = Style::new()
        .expand_w()
        .gap(PIN_PAGE_GAP)
        .max_w(PIN_PAGE_MAX_WIDTH);
    let host = remote.format_host_with_port();
    ui.container(page, |ui| {
        ui.container(column, |ui| match error {
            LoadError::PinMismatch {
                saved,
                shown,
                source: KeySource::Server,
            } => {
                write_line(ui, &format!("{host} answered with a different key from the one saved for it"));
                write_saved_key(ui, saved, now_secs);
                write_key(ui, "New key from the server", shown);
                write_buttons(
                    ui,
                    &[
                        (PIN_LEAVE, "Leave"),
                        (PIN_RELOAD, "Reload"),
                        (PIN_TRUST_NEW_KEY, "Trust this key"),
                    ],
                );
                write_line(ui, &format!(
                    "Someone else may be impersonating {host}. Trust this key only if the publisher confirmed the change through another channel"
                ));
            }
            LoadError::PinMismatch {
                saved,
                shown,
                source: KeySource::Link,
            } => {
                write_line(ui, &format!("This link asks for a different key from the one saved for {host}"));
                write_saved_key(ui, saved, now_secs);
                write_key(ui, "Key in this link", shown);
                write_buttons(
                    ui,
                    &[
                        (PIN_OPEN_WITHOUT_LINK_KEY, "Open with saved key"),
                        (PIN_LEAVE, "Leave"),
                    ],
                );
            }
            LoadError::Rollback { floor, version } => {
                write_line(ui, &format!(
                    "{host} sent an older version of this app ({version}) after this computer already ran version {floor}"
                ));
                write_line(ui, "nak blocks older app versions so a server cannot roll an app back");
                write_buttons(ui, &[(PIN_LEAVE, "Leave"), (PIN_RELOAD, "Reload")]);
            }
            LoadError::PinStore(PinStoreError::Damaged(reason)) => {
                write_line(ui, "nak cannot read its saved host keys, so nak:// addresses are blocked until the file is fixed or reset");
                write_line(ui, reason);
                write_buttons(ui, &[(PIN_START_NEW_STORE, "Reset saved keys")]);
                write_line(ui, "The unreadable file is kept in your data folder under a backup name, and hosts will save their keys again on next visit");
            }
            LoadError::PinStore(PinStoreError::Newer) => write_line(
                ui,
                "A newer nak wrote the saved keys of this data folder. Update nak to open nak:// addresses",
            ),
            _ => {}
        });
    });
}

pub fn find_pin_failure_action(id: u64) -> Option<PinFailureAction> {
    match id {
        PIN_LEAVE => Some(PinFailureAction::Leave),
        PIN_RELOAD => Some(PinFailureAction::Reload),
        PIN_TRUST_NEW_KEY => Some(PinFailureAction::TrustNewKey),
        PIN_OPEN_WITHOUT_LINK_KEY => Some(PinFailureAction::OpenWithoutLinkKey),
        PIN_START_NEW_STORE => Some(PinFailureAction::StartNewStore),
        _ => None,
    }
}

pub fn find_settings_action(id: u64, values: &Settings) -> Option<SettingsAction> {
    let action = match id {
        SMOOTH_SCROLL_TOGGLE => SettingsAction::ToggleSmoothScroll,
        DECREASE_WHEEL_LINES => SettingsAction::DecreaseWheelLines,
        INCREASE_WHEEL_LINES => SettingsAction::IncreaseWheelLines,
        JUMP_TO_CLICKED_SPOT => SettingsAction::JumpToClickedSpot,
        SCROLL_BY_PAGE => SettingsAction::ScrollByPage,
        SHOW_HOME_ON_LAST_TAB => SettingsAction::ShowHomeOnLastTab,
        SHOW_HOME_ON_EVERY_TAB => SettingsAction::ShowHomeOnEveryTab,
        NEVER_SHOW_HOME => SettingsAction::NeverShowHome,
        AUTO_HIDE_ADDRESS_BAR => SettingsAction::AutoHideAddressBar,
        ALWAYS_SHOW_ADDRESS_BAR => SettingsAction::AlwaysShowAddressBar,
        FETCH_SYMBOLS_ON_FAULT => SettingsAction::FetchSymbolsOnFault,
        FETCH_SYMBOLS_ON_LOAD => SettingsAction::FetchSymbolsOnLoad,
        WHEEL_ZOOM_TOGGLE => SettingsAction::ToggleWheelZoom,
        TAB_DOTS_TOGGLE => SettingsAction::ToggleTabDots,
        REGISTER => SettingsAction::Register,
        UNREGISTER => SettingsAction::Unregister,
        OPEN_LATEST_CRASH_REPORT => SettingsAction::OpenLatestCrashReport,
        OPEN_CRASH_REPORTS => SettingsAction::OpenCrashReports,
        OPEN_DATA_DIR => SettingsAction::OpenDataDir,
        RESET_TO_DEFAULTS => SettingsAction::ResetToDefaults,
        _ => {
            if let Some(zoom_pct) = find_zoom_step_item(id, DEFAULT_ZOOM_ID_NAME) {
                SettingsAction::SetDefaultZoom(zoom_pct)
            } else {
                SettingsAction::SetUiZoom(find_zoom_step_item(id, UI_ZOOM_ID_NAME)?)
            }
        }
    };
    let is_already_selected = match action {
        SettingsAction::JumpToClickedSpot => !values.scroll.track_pages,
        SettingsAction::ScrollByPage => values.scroll.track_pages,
        SettingsAction::ShowHomeOnLastTab => values.close_last_view == CloseLastView::HomeOnLastTab,
        SettingsAction::ShowHomeOnEveryTab => {
            values.close_last_view == CloseLastView::HomeOnEveryTab
        }
        SettingsAction::NeverShowHome => values.close_last_view == CloseLastView::Close,
        SettingsAction::AutoHideAddressBar => !values.always_shows_address_bar,
        SettingsAction::AlwaysShowAddressBar => values.always_shows_address_bar,
        SettingsAction::FetchSymbolsOnFault => !values.fetches_symbols_on_load,
        SettingsAction::FetchSymbolsOnLoad => values.fetches_symbols_on_load,
        SettingsAction::SetDefaultZoom(zoom_pct) => zoom_pct == values.default_zoom_pct,
        SettingsAction::SetUiZoom(zoom_pct) => zoom_pct == values.ui_zoom_pct,
        _ => false,
    };
    (!is_already_selected).then_some(action)
}

pub fn pick_key_colors(key: &[u8; 32]) -> [u32; 3] {
    [0, 1, 2].map(|index| KEY_DOT_COLORS[usize::from(key[index] & 0x0F)])
}

pub fn write_key_dots(ui: &mut Ui<&mut LayoutSolver>, key: &[u8; 32]) {
    write_dot_triangle(ui, pick_key_colors(key));
}

/// A key on a line under its dots and its label, in 8 groups of 8 hex digits, so a narrow pane wraps the line between
/// two groups.
pub fn write_key(ui: &mut Ui<&mut LayoutSolver>, label: &str, key: &[u8; 32]) {
    let hex = encode_pubkey_hex(key);
    let groups: Vec<&str> = hex
        .chunks(KEY_GROUP_DIGITS)
        .map(|group| std::str::from_utf8(group).expect("ASCII hex digits"))
        .collect();
    let line = groups.join(" ");
    ui.container(Style::new().gap(KEY_LINE_GAP), |ui| {
        let head = Style::new().row().center_cross().gap(CONTROL_GAP);
        ui.container(head, |ui| {
            write_key_dots(ui, key);
            ui.text(Style::new().wrap(), label);
        });
        ui.text(Style::new().mono().wrap(), line.as_str());
    });
}

struct ShortcutGroup {
    title: &'static str,
    shortcuts: &'static [(&'static str, &'static str)],
}

struct Choice {
    id: u64,
    label: &'static str,
    is_selected: bool,
}

#[derive(Copy, Clone)]
struct SettingStyles {
    row: Style,
    text: Style,
}

struct SettingLabel<'a> {
    text: &'a str,
    info: Option<(u64, &'a str)>,
    dot_colors: Option<[u32; 3]>,
}

impl<'a> From<&'a str> for SettingLabel<'a> {
    fn from(text: &'a str) -> Self {
        Self {
            text,
            info: None,
            dot_colors: None,
        }
    }
}

fn write_saved_key(ui: &mut Ui<&mut LayoutSolver>, saved: &HostPin, now_secs: u64) {
    let label = format_pinned_date(saved.pinned_at, now_secs).map_or_else(
        || "Saved key".to_owned(),
        |date| format!("Saved key (since {date})"),
    );
    write_key(ui, &label, &saved.genesis);
}

fn write_line(ui: &mut Ui<&mut LayoutSolver>, text: &str) {
    ui.text(Style::new().wrap(), text);
}

/// The first button is the main action of the row, the others are secondary.
fn write_buttons(ui: &mut Ui<&mut LayoutSolver>, buttons: &[(u64, &str)]) {
    ui.container(Style::new().row().wrap().gap(CONTROL_GAP), |ui| {
        for (index, &(id, label)) in buttons.iter().enumerate() {
            let variant = if index == 0 {
                Variant::Primary
            } else {
                Variant::Secondary
            };
            ui.button(id, label, variant);
        }
    });
}

fn build_home(ui: &mut Ui<&mut LayoutSolver>, track_pages: bool, metrics: &mut impl FontMetrics) {
    let theme = ui.theme;
    let page = Style::new()
        .scroll_y()
        .center_main()
        .center_cross()
        .pad(PAGE_PADDING)
        .gap(PAGE_GAP)
        .bg(theme.surface);
    ui.container(page, |ui| {
        let header = Style::new().center_cross().gap(HEADER_GAP);
        ui.container(header, |ui| {
            let name = Style::new().font_size(NAME_FONT_PX);
            ui.text(name, "nak");
            let version = Style::new();
            let number = env!("CARGO_PKG_VERSION");
            match RELEASE_DATE {
                Some(date) => ui.text(version, format_args!("version {number} ({date})")),
                None => ui.text(version, format_args!("version {number}")),
            };
            let invite = Style::new();
            ui.text(
                invite,
                "Drop a .nak file on this window or type its path in the address bar",
            );
        });
        write_shortcuts(ui, track_pages, metrics);
    });
}

fn write_shortcuts(
    ui: &mut Ui<&mut LayoutSolver>,
    track_pages: bool,
    metrics: &mut impl FontMetrics,
) {
    let theme = ui.theme;
    let title_style = Style::new()
        .font_size(HEADING_FONT_PX)
        .text_color(theme.primary);
    let key_style = Style::new()
        .w(measure_widest_key(metrics))
        .font_size(HEADING_FONT_PX);
    let value_style = ui.style_text_muted();
    let pairs = Style::new().row().wrap().center_main().gap(GROUP_GAP);
    ui.container(pairs, |ui| {
        for pair in SHORTCUT_GROUPS.chunks(2) {
            ui.container(pairs, |ui| {
                for group in pair {
                    ui.container(Style::new().w(GROUP_WIDTH).gap(ROW_GAP), |ui| {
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

fn measure_widest_key(metrics: &mut impl FontMetrics) -> u16 {
    let widest = (SHORTCUT_GROUPS.iter())
        .flat_map(|group| group.shortcuts)
        .map(|&(key, _)| measure_text_width(metrics, key, HEADING_FONT_PX))
        .max()
        .unwrap_or(0);
    widest.clamp(0, i32::from(u16::MAX)) as u16
}

fn build_licenses(ui: &mut Ui<&mut LayoutSolver>) {
    let theme = ui.theme;
    let page = Style::new()
        .scroll_y()
        .pad(PAGE_PADDING)
        .gap(LICENSE_GAP)
        .bg(theme.surface);
    ui.container(page, |ui| {
        let heading = Style::new().font_size(HEADING_FONT_PX);
        let text = ui.style_text_muted().font_size(DETAIL_FONT_PX);
        ui.text(heading, "Inter");
        ui.text(text, INTER_LICENSE);
        ui.text(heading, "Cascadia Mono");
        ui.text(text, CASCADIA_LICENSE);
    });
}

fn build_settings(ui: &mut Ui<&mut LayoutSolver>, settings: &SettingsState) {
    let theme = ui.theme;
    let page = Style::new()
        .scroll_y()
        .center_cross()
        .pad_xy(PAGE_PADDING, SETTINGS_PADDING_Y)
        .bg(theme.surface);
    let column = Style::new()
        .expand_w()
        .gap(SECTION_GAP)
        .max_w(SETTINGS_MAX_WIDTH);
    let styles = SettingStyles {
        row: ui.bake(SETTING_ROW),
        text: ui.bake(SETTING_TEXT),
    };
    ui.container(page, |ui| {
        ui.container(column, |ui| {
            let title = Style::new().font_size(TITLE_FONT_PX);
            ui.text(title, "Settings");
            if let Some(banner) = settings.get_banner() {
                ui.banner(Tone::Warning, banner, |_| {});
            }
            write_scroll_settings(ui, styles, settings);
            write_zoom_settings(ui, styles, settings);
            write_tab_settings(ui, styles, settings);
            write_guest_settings(ui, styles, settings);
            write_system_settings(ui, styles, settings);
        });
    });
}

fn write_scroll_settings(
    ui: &mut Ui<&mut LayoutSolver>,
    styles: SettingStyles,
    settings: &SettingsState,
) {
    let scroll = settings.values.scroll;
    write_section(ui, "Scroll", |ui| {
        if IS_SMOOTH_SCROLL_SETTABLE {
            write_setting(ui, styles, "Smooth scrolling", &[], |ui| {
                ui.toggle(SMOOTH_SCROLL_TOGGLE, "", scroll.is_smooth);
            });
            write_separator(ui);
        }
        let speed_note = match scroll.wheel_step {
            WheelStep::Lines(_) => "Lines per wheel notch",
            WheelStep::Page => "One page per wheel notch",
        };
        write_setting(ui, styles, "Scroll speed", &[speed_note], |ui| {
            write_wheel_step(ui, scroll.wheel_step);
        });
        write_separator(ui);
        let page = scroll.track_pages;
        let track_note = if page {
            "Shift+click jumps to the spot"
        } else {
            "Shift+click moves one page"
        };
        let track_label = "Click on the scrollbar track";
        write_setting(ui, styles, track_label, &[track_note], |ui| {
            write_choices(
                ui,
                &[
                    Choice {
                        id: JUMP_TO_CLICKED_SPOT,
                        label: "Jump to the spot",
                        is_selected: !page,
                    },
                    Choice {
                        id: SCROLL_BY_PAGE,
                        label: "Move one page",
                        is_selected: page,
                    },
                ],
            );
        });
    });
}

fn write_zoom_settings(
    ui: &mut Ui<&mut LayoutSolver>,
    styles: SettingStyles,
    settings: &SettingsState,
) {
    let values = settings.values;
    write_section(ui, "Zoom", |ui| {
        let page_notes = [
            "Pages open at this zoom",
            "A page zoomed with Ctrl keeps its zoom",
        ];
        write_setting(ui, styles, "Page zoom", &page_notes, |ui| {
            write_zoom_steps(ui, DEFAULT_ZOOM_ID_NAME, values.default_zoom_pct);
        });
        write_separator(ui);
        let interface_note = "Scales the bar, the tabs, the menus and DevTools";
        write_setting(ui, styles, "Interface zoom", &[interface_note], |ui| {
            write_zoom_steps(ui, UI_ZOOM_ID_NAME, values.ui_zoom_pct);
        });
        write_separator(ui);
        let wheel_label = "Zoom with Ctrl and the mouse wheel";
        let wheel_note = "Ctrl with + and - always zooms the page";
        write_setting(ui, styles, wheel_label, &[wheel_note], |ui| {
            ui.toggle(WHEEL_ZOOM_TOGGLE, "", values.zooms_with_wheel);
        });
    });
}

fn write_tab_settings(
    ui: &mut Ui<&mut LayoutSolver>,
    styles: SettingStyles,
    settings: &SettingsState,
) {
    let values = settings.values;
    write_section(ui, "Tabs and views", |ui| {
        let close = values.close_last_view;
        let close_note = match close {
            CloseLastView::HomeOnLastTab => {
                "On the last tab Ctrl+W shows Home first, so nak stays open"
            }
            CloseLastView::HomeOnEveryTab => {
                "Ctrl+W shows Home first, and a second Ctrl+W closes the tab"
            }
            CloseLastView::Close => "Ctrl+W closes the tab, and on the last tab it closes nak",
        };
        let close_label = "Show Home before Ctrl+W closes a tab";
        write_setting(ui, styles, close_label, &[close_note], |ui| {
            write_choices(
                ui,
                &[
                    Choice {
                        id: SHOW_HOME_ON_LAST_TAB,
                        label: "Last tab",
                        is_selected: close == CloseLastView::HomeOnLastTab,
                    },
                    Choice {
                        id: SHOW_HOME_ON_EVERY_TAB,
                        label: "Every tab",
                        is_selected: close == CloseLastView::HomeOnEveryTab,
                    },
                    Choice {
                        id: NEVER_SHOW_HOME,
                        label: "Never",
                        is_selected: close == CloseLastView::Close,
                    },
                ],
            );
        });
        write_separator(ui);
        let always = values.always_shows_address_bar;
        write_setting(ui, styles, "Address bar", &[], |ui| {
            write_choices(
                ui,
                &[
                    Choice {
                        id: AUTO_HIDE_ADDRESS_BAR,
                        label: "Auto-hide",
                        is_selected: !always,
                    },
                    Choice {
                        id: ALWAYS_SHOW_ADDRESS_BAR,
                        label: "Always shown",
                        is_selected: always,
                    },
                ],
            );
        });
        write_separator(ui);
        let dots_notes = [
            "Three colored dots before the title of each tab, derived from the publisher's public key",
            "Helps tell publishers apart at a glance",
        ];
        let dots_info = "A different key can have the same colors, so the dots are not a complete proof of authenticity. Authenticity is assured by the full publisher key, which nak checks on every load.";
        let dot_colors = if values.shows_tab_dots {
            TAB_DOTS_ON_COLORS
        } else {
            [ui.theme.text_muted; 3]
        };
        let dots_label = SettingLabel {
            text: "Publisher key dots on tabs",
            info: Some((TAB_DOTS_INFO, dots_info)),
            dot_colors: Some(dot_colors),
        };
        write_setting(ui, styles, dots_label, &dots_notes, |ui| {
            ui.toggle(TAB_DOTS_TOGGLE, "", values.shows_tab_dots);
        });
    });
}

fn write_guest_settings(
    ui: &mut Ui<&mut LayoutSolver>,
    styles: SettingStyles,
    settings: &SettingsState,
) {
    let on_load = settings.values.fetches_symbols_on_load;
    write_section(ui, "Guests", |ui| {
        let symbols_note = if on_load {
            "Symbols turn a crash address into a function name, even when the server is gone by then"
        } else {
            "Symbols turn a crash address into a function name"
        };
        let symbols_label = "Download debug symbols of nak:// guests";
        write_setting(ui, styles, symbols_label, &[symbols_note], |ui| {
            write_choices(
                ui,
                &[
                    Choice {
                        id: FETCH_SYMBOLS_ON_FAULT,
                        label: "After a crash",
                        is_selected: !on_load,
                    },
                    Choice {
                        id: FETCH_SYMBOLS_ON_LOAD,
                        label: "With every load",
                        is_selected: on_load,
                    },
                ],
            );
        });
    });
}

fn write_system_settings(
    ui: &mut Ui<&mut LayoutSolver>,
    styles: SettingStyles,
    settings: &SettingsState,
) {
    write_section(ui, "System", |ui| {
        let registration = settings.registration;
        let is_registered_here = registration == Registration::RegisteredToThisNak;
        let registration_note = match registration {
            Registration::RegisteredToThisNak => env::current_exe().map_or_else(
                |_| "This copy of nak opens them now".to_owned(),
                |path| path.display().to_string(),
            ),
            Registration::NotRegistered => "No program opens them now".to_owned(),
            Registration::RegisteredToAnotherPath => {
                "Another copy of nak opens them now".to_owned()
            }
        };
        let registration_label = "Open .nak files and nak:// links with this copy of nak";
        let notes = [registration_note.as_str()];
        write_setting(ui, styles, registration_label, &notes, |ui| {
            let id = if is_registered_here {
                UNREGISTER
            } else {
                REGISTER
            };
            ui.toggle(id, "", is_registered_here);
        });
        if let Some(crashes) = &settings.crashes {
            let noun = if crashes.count == 1 {
                "report"
            } else {
                "reports"
            };
            let summary = format!("{} {noun} in the data folder", crashes.count);
            write_separator(ui);
            write_setting(ui, styles, "nak crash reports", &[&summary], |ui| {
                write_button(ui, OPEN_LATEST_CRASH_REPORT, "Open latest", true);
                write_button(ui, OPEN_CRASH_REPORTS, "Open folder", true);
            });
        }
        write_separator(ui);
        match &settings.data_dir {
            Some(data_dir) => {
                let path = data_dir.path.display().to_string();
                let notes = [path.as_str(), data_dir.source];
                write_setting(ui, styles, "Data folder", &notes, |ui| {
                    write_button(ui, OPEN_DATA_DIR, "Open folder", true);
                });
            }
            None => {
                ui.container(styles.row, |ui| {
                    write_setting_text(ui, styles, "Data folder".into(), &["Unavailable"]);
                });
            }
        }
        write_separator(ui);
        let has_keys = settings.has_known_keys();
        let reset_note = if has_keys {
            "Scroll, zoom, tabs and guest settings go back to the defaults"
        } else {
            "Nothing to reset"
        };
        let kept_note = "File links and the data folder stay as they are";
        let notes = [reset_note, kept_note];
        write_setting(ui, styles, "Reset to defaults", &notes, |ui| {
            write_button(ui, RESET_TO_DEFAULTS, "Reset", has_keys);
        });
    });
}

fn write_section(
    ui: &mut Ui<&mut LayoutSolver>,
    title: &str,
    settings: impl FnOnce(&mut Ui<&mut LayoutSolver>),
) {
    let theme = ui.theme;
    ui.container(Style::new().expand_w().gap(HEADING_GAP), |ui| {
        let heading = Style::new()
            .pad_xy(HEADING_INDENT, 0)
            .font_size(HEADING_FONT_PX)
            .text_color(theme.primary);
        ui.text(heading, title);
        let card = Style::new()
            .expand_w()
            .pad(1)
            .radius(CARD_RADIUS)
            .bg(theme.card)
            .border(theme.surface_hover, 1);
        ui.container(card, settings);
    });
}

fn write_setting<'a>(
    ui: &mut Ui<&mut LayoutSolver>,
    styles: SettingStyles,
    label: impl Into<SettingLabel<'a>>,
    notes: &[&str],
    controls: impl FnOnce(&mut Ui<&mut LayoutSolver>),
) {
    let lines = Style::new()
        .row()
        .wrap()
        .center_cross()
        .expand_w()
        .gap(SETTING_COLUMN_GAP);
    // A wrap row stacks its lines from its top, so the row around it centers one line of text and controls in the least height
    ui.container(styles.row, |ui| {
        ui.container(lines, |ui| {
            write_setting_text(ui, styles, label.into(), notes);
            let controls_style = Style::new().row().wrap().center_cross().gap(CONTROL_GAP);
            ui.container(controls_style, controls);
        });
    });
}

fn write_setting_text(
    ui: &mut Ui<&mut LayoutSolver>,
    styles: SettingStyles,
    label: SettingLabel<'_>,
    notes: &[&str],
) {
    ui.container(styles.text, |ui| {
        let label_style = Style::new().wrap().font_size(LABEL_FONT_PX);
        if label.info.is_none() && label.dot_colors.is_none() {
            ui.text(label_style, label.text);
        } else {
            let title = Style::new().row().center_cross().gap(CONTROL_GAP);
            ui.container(title, |ui| {
                if let Some(colors) = label.dot_colors {
                    write_dot_triangle(ui, colors);
                }
                ui.text(label_style, label.text);
                if let Some((info_id, info)) = label.info {
                    let icon_style = Style::new()
                        .id(info_id)
                        .font_size(LABEL_FONT_PX)
                        .text_color(ui.theme.text_muted);
                    ui.text(icon_style, icon_text(icon::INFO));
                    ui.tooltip(info);
                }
            });
        }
        let note_style = Style::new().wrap().expand_w();
        for note in notes {
            ui.text(note_style, *note);
        }
    });
}

fn write_dot_triangle(ui: &mut Ui<&mut LayoutSolver>, [top, left, right]: [u32; 3]) {
    let dot = |color| {
        Style::new()
            .w(KEY_DOT_SIZE)
            .h(KEY_DOT_SIZE)
            .radius(KEY_DOT_SIZE.div_ceil(2))
            .bg(color)
    };
    let column = Style::new().col().center_cross().gap(KEY_DOT_GAP);
    ui.container(column, |ui| {
        ui.element(dot(top));
        ui.container(Style::new().row().gap(KEY_DOT_GAP), |ui| {
            ui.element(dot(left));
            ui.element(dot(right));
        });
    });
}

fn write_separator(ui: &mut Ui<&mut LayoutSolver>) {
    let line = Style::new().expand_w().h(1).bg(ui.theme.surface_hover);
    ui.element(line);
}

fn write_choices(ui: &mut Ui<&mut LayoutSolver>, choices: &[Choice]) {
    let group = ui.style_choice_group().row_or_col();
    ui.container(group, |ui| {
        for choice in choices {
            let style = ui.style_choice(choice.id, choice.is_selected);
            ui.text(style.expand_w(), choice.label);
        }
    });
}

fn write_zoom_steps(ui: &mut Ui<&mut LayoutSolver>, id_name: &str, current: u16) {
    let group = ui.style_choice_group();
    ui.container(group, |ui| {
        for zoom_pct in ZOOM_STEPS {
            let is_selected = zoom_pct == current;
            let id = item_id(id_name, zoom_pct.into());
            ui.choice(id, format_args!("{zoom_pct}%"), is_selected);
        }
    });
}

fn find_zoom_step_item(id: u64, id_name: &str) -> Option<u16> {
    let zoom_pct = u16::try_from(item_index(id, id_name)?).ok()?;
    ZOOM_STEPS.contains(&zoom_pct).then_some(zoom_pct)
}

fn write_wheel_step(ui: &mut Ui<&mut LayoutSolver>, wheel_step: WheelStep) {
    let theme = ui.theme;
    let stepper = Style::new()
        .row()
        .pad(1)
        .radius(STEPPER_RADIUS)
        .bg(theme.bg)
        .border(theme.surface_active, 1);
    ui.container(stepper, |ui| {
        let can_decrease = !matches!(wheel_step, WheelStep::Lines(0 | 1));
        write_step_button(ui, DECREASE_WHEEL_LINES, icon::MINUS, can_decrease);
        let divider = Style::new()
            .w(1)
            .h(STEP_BUTTON_HEIGHT)
            .bg(theme.surface_active);
        ui.element(divider);
        let value = Style::new()
            .w(STEP_VALUE_WIDTH)
            .h(STEP_BUTTON_HEIGHT)
            .center_main()
            .center_cross();
        match wheel_step {
            WheelStep::Lines(lines) => ui.text(value, lines),
            WheelStep::Page => ui.text(value, "Page"),
        };
        ui.element(divider);
        let can_increase = matches!(wheel_step, WheelStep::Lines(_));
        write_step_button(ui, INCREASE_WHEEL_LINES, icon::PLUS, can_increase);
    });
}

fn write_step_button(ui: &mut Ui<&mut LayoutSolver>, id: u64, icon: char, is_enabled: bool) {
    let id = if is_enabled { id } else { DISABLED_ID };
    let style = ui
        .style_button(id, Variant::Ghost)
        .w(STEP_BUTTON_WIDTH)
        .h(STEP_BUTTON_HEIGHT)
        .pad(0)
        .radius(STEP_BUTTON_RADIUS)
        .font_size(STEP_FONT_PX);
    ui.text(style, icon_text(icon));
}

fn write_button(ui: &mut Ui<&mut LayoutSolver>, id: u64, label: &str, is_enabled: bool) {
    let id = if is_enabled { id } else { DISABLED_ID };
    let style = ui.style_button(id, Variant::Secondary);
    ui.text(style, label);
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use super::*;
    use crate::data_dir::DataDir;
    use crate::data_dir::tests::TempDir;
    use crate::glyphs::HostFonts;
    use crate::layout::tests::{
        DeterministicAtlas, DeterministicFonts, collect_dot_colors, find_element,
    };
    use crate::layout::{ClipRect, NodeRect};
    use crate::settings::tests::read_temp_settings;
    use crate::settings::{CrashReports, Settings};
    use nak_abi::element::{
        CONTAINER_COL, CONTAINER_MODE_MASK, CONTAINER_ROW, CONTAINER_WRAP_GREEDY,
        CURSOR_NOT_ALLOWED, DISABLED_ID, LAYOUT_EXPAND_W, LAYOUT_HOST_SIZED, ROLE_TOOLTIP,
        UiElement,
    };

    const PANE_WIDTHS: [i32; 5] = [320, 480, 640, 900, 1400];
    const NARROW_PANE: i32 = 320;
    const WIDE_PANE: i32 = 1400;
    const PANE_HEIGHT: i32 = 4000;

    // Catches a licenses page that drops the license of a font the binary embeds, which the OFL asks for with every copy
    #[test]
    fn the_licenses_page_shows_the_license_of_inter_and_of_cascadia_mono() {
        let mut solver = LayoutSolver::new();
        let mut ui = solver.begin_host_frame(0);
        HostPage::Licenses.build(
            &mut ui,
            &SettingsState::default(),
            &mut DeterministicAtlas::default(),
        );
        let texts: Vec<&str> = (0..solver.elements().len())
            .map(|index| solver.get_element_text(index))
            .collect();
        for text in ["Inter", INTER_LICENSE, "Cascadia Mono", CASCADIA_LICENSE] {
            assert!(texts.contains(&text), "{text:?} is missing from the page");
        }
    }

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
        for (inner_w, shape) in cases {
            let mut ui = solver.begin_host_frame(0);
            HostPage::Home.build(
                &mut ui,
                &SettingsState::default(),
                &mut DeterministicAtlas::default(),
            );
            let viewport = ClipRect::from_viewport(0, 0, inner_w + 2 * padding, 2000);
            solver.solve(
                viewport,
                &crate::scroll::ScrollStates::default(),
                -1,
                -1,
                0,
                None,
                None,
                &mut DeterministicFonts::default(),
                &mut [],
            );
            let elements = solver.elements();
            let outer = (elements.iter())
                .position(|element| {
                    element.layout_flags & CONTAINER_MODE_MASK == CONTAINER_WRAP_GREEDY
                })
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

    // Catches a column of keys wider than the widest key, which leaves a gap past COLUMN_GAP, and a label that starts at
    // another place in one section than in another.
    #[test]
    fn every_shortcut_label_starts_one_gap_after_the_widest_key_in_every_section() {
        let mut fonts = DeterministicFonts::default();
        let widest_key = (SHORTCUT_GROUPS.iter())
            .flat_map(|group| group.shortcuts)
            .map(|&(key, _)| measure_text_width(&mut fonts.metrics, key, HEADING_FONT_PX))
            .max()
            .unwrap();
        let mut solver = LayoutSolver::new();
        let mut ui = solver.begin_host_frame(0);
        HostPage::Home.build(&mut ui, &SettingsState::default(), &mut fonts.metrics);
        let viewport = ClipRect::from_viewport(0, 0, 4000, 2000);
        let scrolls = crate::scroll::ScrollStates::default();
        solver.solve(
            viewport,
            &scrolls,
            -1,
            -1,
            0,
            None,
            None,
            &mut fonts,
            &mut [],
        );
        let elements = solver.elements();
        let find_children = |parent: usize| -> Vec<usize> {
            (parent + 1..elements.len())
                .filter(|&index| elements[index].parent_idx as usize == parent)
                .collect()
        };
        let group_w = i32::from(GROUP_WIDTH);
        let rows: Vec<[i32; 2]> = (1..elements.len())
            .filter(|&index| solver.get_node_rect(elements[index].parent_idx as usize).w == group_w)
            .filter_map(|index| match find_children(index)[..] {
                [key, label] => {
                    let group = solver.get_node_rect(elements[index].parent_idx as usize);
                    let [key, label] = [key, label].map(|child| solver.get_node_rect(child));
                    Some([label.x - group.x, label.x - (key.x + widest_key)])
                }
                _ => None,
            })
            .collect();
        let count: usize = SHORTCUT_GROUPS
            .iter()
            .map(|group| group.shortcuts.len())
            .sum();
        assert_eq!(rows.len(), count);
        let label_start = rows[0][0];
        for [start, gap] in rows {
            assert_eq!([start, gap], [label_start, i32::from(COLUMN_GAP)]);
        }
    }

    // Catches a settings button that keeps its action while the action can change nothing, a disabled button the page repaints over the disabled look of style_button or gives a record, and a press on a disabled button that lands on an id with an action
    #[test]
    fn a_settings_button_carries_its_action_only_while_the_action_can_change_something() {
        let collect_actions = |settings: &SettingsState| -> Vec<SettingsAction> {
            let mut solver = LayoutSolver::new();
            let mut ui = solver.begin_host_frame(0);
            HostPage::Settings.build(&mut ui, settings, &mut DeterministicAtlas::default());
            (solver.elements().iter())
                .filter_map(|element| find_settings_action(element.id, &settings.values))
                .collect()
        };
        let smooth = IS_SMOOTH_SCROLL_SETTABLE.then_some(SettingsAction::ToggleSmoothScroll);
        let collect_zoom_actions = |default_zoom_pct: u16, ui_zoom_pct: u16| {
            let unselected =
                |current: u16| ZOOM_STEPS.into_iter().filter(move |&zoom| zoom != current);
            let page = unselected(default_zoom_pct).map(SettingsAction::SetDefaultZoom);
            let interface = unselected(ui_zoom_pct).map(SettingsAction::SetUiZoom);
            page.chain(interface)
                .chain([SettingsAction::ToggleWheelZoom])
                .collect::<Vec<_>>()
        };
        let mut settings = SettingsState::default();
        let scroll_at_start = [
            SettingsAction::DecreaseWheelLines,
            SettingsAction::IncreaseWheelLines,
            SettingsAction::ScrollByPage,
        ];
        let at_start = [
            SettingsAction::ShowHomeOnEveryTab,
            SettingsAction::NeverShowHome,
            SettingsAction::AlwaysShowAddressBar,
            SettingsAction::ToggleTabDots,
            SettingsAction::FetchSymbolsOnLoad,
            SettingsAction::Register,
        ];
        let expected: Vec<SettingsAction> = (smooth.into_iter().chain(scroll_at_start))
            .chain(collect_zoom_actions(100, 100))
            .chain(at_start)
            .collect();
        assert_eq!(collect_actions(&settings), expected);
        assert_disabled_buttons(&settings, &[Variant::Secondary]);

        let scroll = &mut settings.values.scroll;
        scroll.wheel_step = WheelStep::Page;
        scroll.track_pages = true;
        settings.values.close_last_view = CloseLastView::Close;
        settings.values.always_shows_address_bar = true;
        settings.values.fetches_symbols_on_load = true;
        settings.values.default_zoom_pct = 150;
        settings.values.ui_zoom_pct = 50;
        settings.values.zooms_with_wheel = false;
        settings.registration = Registration::RegisteredToThisNak;
        settings.data_dir = Some(DataDir {
            path: PathBuf::from("data"),
            source: "default",
        });
        settings.crashes = Some(CrashReports {
            count: 1,
            latest: PathBuf::from("data/crashes/nak-crash-1-1.txt"),
        });
        let scroll_at_page = [
            SettingsAction::DecreaseWheelLines,
            SettingsAction::JumpToClickedSpot,
        ];
        let at_page = [
            SettingsAction::ShowHomeOnLastTab,
            SettingsAction::ShowHomeOnEveryTab,
            SettingsAction::AutoHideAddressBar,
            SettingsAction::ToggleTabDots,
            SettingsAction::FetchSymbolsOnFault,
            SettingsAction::Unregister,
            SettingsAction::OpenLatestCrashReport,
            SettingsAction::OpenCrashReports,
            SettingsAction::OpenDataDir,
        ];
        let expected: Vec<SettingsAction> = (smooth.into_iter().chain(scroll_at_page))
            .chain(collect_zoom_actions(150, 50))
            .chain(at_page)
            .collect();
        assert_eq!(collect_actions(&settings), expected);
        assert_disabled_buttons(&settings, &[Variant::Ghost, Variant::Secondary]);

        settings.registration = Registration::RegisteredToAnotherPath;
        let actions = collect_actions(&settings);
        assert!(actions.contains(&SettingsAction::Register));
        assert!(!actions.contains(&SettingsAction::Unregister));

        let dir = TempDir::create("pages-settings-reset");
        fs::write(dir.path.join("settings.cfg"), "address_bar=always\n").unwrap();
        let with_keys = read_temp_settings(&dir, Settings::default());
        assert!(collect_actions(&with_keys).contains(&SettingsAction::ResetToDefaults));
        assert_disabled_buttons(&with_keys, &[]);
    }

    // Catches a settings column with no cap, a capped column the page does not center, and a column that keeps its cap in a narrower pane and runs past it
    #[test]
    fn the_settings_column_stops_at_its_cap_centered_in_a_wide_pane_and_fills_a_narrow_one() {
        let padding = i32::from(PAGE_PADDING);
        for pane_w in PANE_WIDTHS {
            let solver = solve_settings_page(&SettingsState::default(), pane_w);
            let column = solver.get_node_rect(1);
            let expected_w = (pane_w - 2 * padding).min(i32::from(SETTINGS_MAX_WIDTH));
            assert_eq!(column.w, expected_w, "pane {pane_w}");
            let right = pane_w - (column.x + column.w);
            assert!(column.x.abs_diff(right) <= 1, "pane {pane_w} at {column:?}");
            for setting in collect_settings(&solver) {
                assert_eq!([setting.card.x, setting.card.w], [column.x, column.w]);
            }
        }
    }

    // Catches a setting whose controls or their buttons leave its lines, a row that keeps its controls beside a text squeezed under its least width, a row that stacks while its text and its controls fit side by side, controls off the middle of the text beside them, stacked controls that do not start the second line, a stacked text that does not take the first line whole, a row under its least height, a row with no note among them, and a line of text and controls off the middle of its row
    #[test]
    fn a_setting_keeps_its_controls_beside_its_text_while_they_fit_and_below_it_inside_its_lines() {
        let dir = TempDir::create("pages-settings-width");
        let settings = read_settings_with_long_texts(&dir);
        let wide = solve_settings_page(&settings, WIDE_PANE);
        let wide_settings = collect_settings(&wide);
        let controls_widths: Vec<i32> = wide_settings.iter().map(|s| s.controls.w).collect();
        let symbols = find_setting_index(&wide, &wide_settings, FETCH_SYMBOLS_ON_LOAD);
        let gap = i32::from(SETTING_COLUMN_GAP);
        let text_min_w = i32::from(SETTING_TEXT_MIN_WIDTH);
        for pane_w in PANE_WIDTHS {
            let solver = solve_settings_page(&settings, pane_w);
            let solved = collect_settings(&solver);
            assert_eq!(solved.len(), controls_widths.len(), "pane {pane_w}");
            for (index, (setting, &controls_w)) in solved.iter().zip(&controls_widths).enumerate() {
                let SolvedSetting {
                    row,
                    lines,
                    text,
                    controls,
                    ..
                } = *setting;
                let at = format!("setting {index} in pane {pane_w}");
                assert!(row.h >= i32::from(SETTING_MIN_HEIGHT), "{at} at {row:?}");
                let below = row.y + row.h - (lines.y + lines.h);
                assert!((lines.y - row.y).abs_diff(below) <= 1, "{at} at {lines:?}");
                for &element in &setting.descendants {
                    let rect = solver.get_node_rect(element);
                    assert!(
                        rect.x >= lines.x && rect.x + rect.w <= lines.x + lines.w,
                        "{at}, element {element} at {rect:?} leaves its lines at {lines:?}"
                    );
                }
                let is_side_by_side = text_min_w + gap + controls_w <= lines.w;
                if is_side_by_side {
                    assert_eq!(controls.x + controls.w, lines.x + lines.w, "{at}");
                    let text_w = lines.w - gap - controls.w;
                    assert_eq!([text.x, text.w], [lines.x, text_w], "{at}");
                    let text_middle = 2 * text.y + text.h;
                    let controls_middle = 2 * controls.y + controls.h;
                    assert!(text_middle.abs_diff(controls_middle) <= 1, "{at}");
                } else {
                    assert_eq!([text.x, text.w], [lines.x, lines.w], "{at}");
                    assert_eq!(controls.x, lines.x, "{at}");
                    assert!(controls.y >= text.y + text.h + gap, "{at}");
                }
                if index == symbols && pane_w == WIDE_PANE {
                    assert!(is_side_by_side, "{at}");
                }
                if index == symbols && pane_w == NARROW_PANE {
                    assert!(!is_side_by_side, "{at}");
                }
            }
        }
    }

    // Catches a setting with no controls that still writes their container, which takes the gap beside the text in a wide pane and a second line under it in a narrow one
    #[test]
    fn a_setting_with_no_controls_gives_its_whole_row_to_its_text() {
        let settings = SettingsState::default();
        assert!(settings.data_dir.is_none());
        let row_flags = CONTAINER_MODE_MASK | LAYOUT_HOST_SIZED;
        let text_mask = CONTAINER_MODE_MASK | LAYOUT_EXPAND_W | LAYOUT_HOST_SIZED;
        let text_flags = CONTAINER_COL | LAYOUT_EXPAND_W | LAYOUT_HOST_SIZED;
        let padding = i32::from(SETTING_PADDING_X);
        let mut heights = Vec::new();
        for pane_w in PANE_WIDTHS {
            let solver = solve_settings_page(&settings, pane_w);
            let elements = solver.elements();
            let collect_inside = |row: usize| -> Vec<usize> {
                (row + 1..elements.len())
                    .take_while(|&index| elements[index].parent_idx as usize >= row)
                    .collect()
            };
            let bare: Vec<usize> = (0..elements.len())
                .filter(|&row| {
                    elements[row].layout_flags & row_flags == CONTAINER_ROW | LAYOUT_HOST_SIZED
                })
                .filter(|&row| {
                    collect_inside(row)
                        .iter()
                        .all(|&index| elements[index].id == 0)
                })
                .collect();
            assert_eq!(bare.len(), 1, "pane {pane_w}");
            let text = (collect_inside(bare[0]).into_iter())
                .find(|&index| elements[index].layout_flags & text_mask == text_flags)
                .expect("the setting holds its text");
            let row = solver.get_node_rect(bare[0]);
            let text = solver.get_node_rect(text);
            let expected = [row.x + padding, row.w - 2 * padding];
            assert_eq!([text.x, text.w], expected, "pane {pane_w}");
            heights.push(row.h);
        }
        assert_eq!(heights, [heights[0]; PANE_WIDTHS.len()]);
    }

    // Catches choices that keep their own width when their group stacks them, a line of choices that stops short of the edge of
    // the group, a group that stacks its choices at another width than the sum of theirs, and a group that packs two choices on
    // one line
    #[test]
    fn the_three_choices_of_the_close_setting_fill_one_line_then_one_per_line() {
        let settings = SettingsState::default();
        let wide = find_close_choices(&solve_settings_page(&settings, WIDE_PANE));
        let pad = wide.choices[0].x - wide.group.x;
        let spacing = wide.choices[1].x - (wide.choices[0].x + wide.choices[0].w);
        let [first, second, third] = [0, 1, 2].map(|choice| wide.choices[choice].w);
        let narrow = find_close_choices(&solve_settings_page(&settings, NARROW_PANE));
        let group_to_pane = NARROW_PANE - narrow.group.w;
        let one_line = first + spacing + second + spacing + third;
        let cases: [(i32, &[usize]); 3] = [
            (WIDE_PANE, &[3]),
            (group_to_pane + one_line + 2 * pad, &[3]),
            (group_to_pane + one_line + 2 * pad - 1, &[1, 1, 1]),
        ];
        for (pane_w, shape) in cases {
            let SolvedChoiceGroup { group, choices } =
                find_close_choices(&solve_settings_page(&settings, pane_w));
            let lines: Vec<&[NodeRect]> = choices.chunk_by(|a, b| a.y == b.y).collect();
            let found: Vec<usize> = lines.iter().map(|line| line.len()).collect();
            assert_eq!(found, shape, "pane {pane_w}");
            for line in lines {
                let last = line[line.len() - 1];
                assert_eq!(line[0].x, group.x + pad, "pane {pane_w}");
                assert_eq!(last.x + last.w, group.x + group.w - pad, "pane {pane_w}");
            }
        }
    }

    #[rustfmt::skip]
    struct SolvedSetting {
        card        : NodeRect,
        row         : NodeRect,
        lines       : NodeRect,
        text        : NodeRect,
        controls    : NodeRect,
        descendants : Vec<usize>,
    }

    struct SolvedChoiceGroup {
        group: NodeRect,
        choices: Vec<NodeRect>,
    }

    fn solve_settings_page(settings: &SettingsState, pane_w: i32) -> LayoutSolver {
        let mut solver = LayoutSolver::new();
        let mut ui = solver.begin_host_frame(0);
        HostPage::Settings.build(&mut ui, settings, &mut DeterministicAtlas::default());
        let viewport = ClipRect::from_viewport(0, 0, pane_w, PANE_HEIGHT);
        solver.solve(
            viewport,
            &crate::scroll::ScrollStates::default(),
            -1,
            -1,
            0,
            None,
            None,
            &mut HostFonts::new(),
            &mut [],
        );
        solver
    }

    fn collect_settings(solver: &LayoutSolver) -> Vec<SolvedSetting> {
        let elements = solver.elements();
        let is_inside = |index: usize, ancestor: usize| {
            let mut parent = index;
            while parent > ancestor {
                parent = elements[parent].parent_idx as usize;
            }
            parent == ancestor
        };
        let lines_mask = CONTAINER_MODE_MASK | LAYOUT_EXPAND_W;
        let lines_flags = CONTAINER_WRAP_GREEDY | LAYOUT_EXPAND_W;
        (0..elements.len())
            .filter(|&index| elements[index].layout_flags & lines_mask == lines_flags)
            .map(|lines| {
                let row = elements[lines].parent_idx as usize;
                let card = elements[row].parent_idx as usize;
                let children: Vec<usize> = (lines + 1..elements.len())
                    .filter(|&index| elements[index].parent_idx as usize == lines)
                    .collect();
                SolvedSetting {
                    card: solver.get_node_rect(card),
                    row: solver.get_node_rect(row),
                    lines: solver.get_node_rect(lines),
                    text: solver.get_node_rect(children[0]),
                    controls: solver.get_node_rect(children[1]),
                    descendants: (row + 1..elements.len())
                        .take_while(|&index| is_inside(index, row))
                        .filter(|&index| elements[index].role != ROLE_TOOLTIP)
                        .collect(),
                }
            })
            .collect()
    }

    fn find_setting_index(solver: &LayoutSolver, settings: &[SolvedSetting], id: u64) -> usize {
        let elements = solver.elements();
        (settings.iter())
            .position(|setting| (setting.descendants.iter()).any(|&index| elements[index].id == id))
            .expect("a setting holds the control")
    }

    fn find_close_choices(solver: &LayoutSolver) -> SolvedChoiceGroup {
        let settings = collect_settings(solver);
        let close = &settings[find_setting_index(solver, &settings, NEVER_SHOW_HOME)];
        let elements = solver.elements();
        let choices: Vec<usize> = (close.descendants.iter().copied())
            .filter(|&index| elements[index].id != 0 && elements[index].text_len > 0)
            .collect();
        assert_eq!(choices.len(), 3);
        let group = elements[choices[0]].parent_idx as usize;
        SolvedChoiceGroup {
            group: solver.get_node_rect(group),
            choices: choices
                .iter()
                .map(|&index| solver.get_node_rect(index))
                .collect(),
        }
    }

    fn read_settings_with_long_texts(dir: &TempDir) -> SettingsState {
        let invalid = "wheel_lines=20\nscrollbar_track=left\nclose_last_view=sometimes\naddress_bar=maybe\nsymbol_fetch=never\n";
        fs::write(dir.path.join("settings.cfg"), invalid).unwrap();
        let mut settings = read_temp_settings(dir, Settings::default());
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
            source: "The nak-data folder next to the program",
        });
        settings
    }

    fn assert_disabled_buttons(settings: &SettingsState, variants: &[Variant]) {
        let solver = solve_settings_page(settings, WIDE_PANE);
        let disabled: Vec<usize> = (0..solver.elements().len())
            .filter(|&index| solver.elements()[index].id == DISABLED_ID)
            .collect();
        assert_eq!(disabled.len(), variants.len());
        let read_look =
            |element: UiElement| [element.bg_color, element.border_color, element.text_color];
        for (&index, &variant) in disabled.iter().zip(variants) {
            let mut look_solver = LayoutSolver::new();
            let mut ui = look_solver.begin_host_frame(0);
            let look = ui.style_button(DISABLED_ID, variant);
            ui.element(look);
            let expected = read_look(look_solver.elements()[0]);
            assert_eq!(
                read_look(solver.elements()[index]),
                expected,
                "element {index}"
            );
            let rect = solver.get_node_rect(index);
            let [x, y] = [rect.x + rect.w / 2, rect.y + rect.h / 2];
            assert_eq!(solver.hit_test(x, y), DISABLED_ID, "element {index}");
            assert_eq!(
                solver.find_cursor_at(x, y),
                CURSOR_NOT_ALLOWED,
                "element {index}"
            );
            let pressed = solver.hit_test(x, y);
            assert!(find_settings_action(pressed, &Settings::default()).is_none());
        }
    }

    // Catches a setting of the tab dots without the triangle in its title, or with the colors of one state in the other
    #[test]
    fn the_setting_of_the_tab_dots_draws_its_triangle_in_color_when_on_and_muted_when_off() {
        let mut settings = SettingsState::default();
        for is_on in [true, false] {
            settings.values.shows_tab_dots = is_on;
            let solver = solve_settings_page(&settings, WIDE_PANE);
            let solved = collect_settings(&solver);
            let setting = &solved[find_setting_index(&solver, &solved, TAB_DOTS_TOGGLE)];
            let info = find_element(&solver, TAB_DOTS_INFO);
            assert!(setting.descendants.contains(&info));
            let title = solver.elements()[info].parent_idx as usize;
            let muted = solver.elements()[info].text_color;
            let expected = if is_on {
                TAB_DOTS_ON_COLORS
            } else {
                [muted; 3]
            };
            assert_eq!(collect_dot_colors(&solver, title), expected, "{is_on}");
        }
    }

    // Catches dots read from another half byte or another byte of the key, and a palette where two values share a color
    #[test]
    fn the_three_dots_of_a_key_take_the_low_half_of_its_first_three_bytes() {
        let mut key = [0; 32];
        key[..3].copy_from_slice(&[0x10, 0x2F, 0xA3]);
        let palette = KEY_DOT_COLORS;
        assert_eq!(pick_key_colors(&key), [palette[0], palette[15], palette[3]]);
        let mut colors = palette.to_vec();
        colors.sort_unstable();
        colors.dedup();
        assert_eq!(colors.len(), palette.len());
    }
}
