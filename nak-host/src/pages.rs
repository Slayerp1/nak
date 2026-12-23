#![forbid(unsafe_code)]

use std::array;
use std::cmp::Ordering;
use std::path::PathBuf;
use std::ptr;
use std::sync::OnceLock;

use miniz_oxide::inflate::decompress_to_vec_zlib;

use crate::APP_VERSION;
use crate::data_dir::{DataDirSignals, DownloadPlace};
use crate::format_app_version;
use crate::glyphs::{DISCORD_ICON_TEXT, UPDATE_ICON_TEXT};
use crate::layout::LayoutSolver;
use crate::net::{AppAddressEnds, CatalogLink, KeySource, LoadError, RemoteAddress};
use crate::os::associations::Registration;
use crate::os::files::FolderOwner;
use crate::os::install::{Installation, read_exe_path};
use crate::pins::{HostPin, PinStoreError, PublisherKey, format_pinned_date, format_utc_date};
use crate::scale::{ZOOM_STEPS, calculate_nearest_zoom_step};
use crate::scroll::WheelStep;
use crate::settings::{
    AppTheme, CloseLastView, DraftLit, FirstRun, HeldDataDir, PICTURE_MEMORY_STEPS, SAVES_BESIDE_EXE_LABEL, SaveTarget,
    Settings, SettingsAction, SettingsState, StoredDraft,
};
use crate::theme::{
    COLOR_NOTES, GRAYS, LowContrast, MAX_NAME_BYTES, MIN_TEXT_CONTRAST, OPAQUE_KEYS, PALETTE_SLOTS, THEME_SLOTS, Theme,
    format_color, parse_typed_color,
};
use crate::update::{InstallActivity, UpdateCard, UpdateStatus, read_history};
use crate::view::GuestAddress;
use nak_abi::element::DISABLED_ID;
use nak_abi::frame::WatchEntry;
use nak_abi::route::split_route;
use nak_abi::update::{ReleaseVersion, parse_release_heading, update_fence};
use nak_abi::{encode_pubkey_hex, icon};
use nak_markdown::page::Page;
use nak_markdown::show::PageElements;
use nak_markdown::toggles::Toggles;
use nak_ui::{
    Ext, HEX_COLOR_BYTES, Paint, Palette, Style, TOGGLE_HEIGHT, TOGGLE_KNOB_SIZE, TOGGLE_WIDTH, Tone, Ui, Variant,
    VirtualList, VirtualRows, icon_text, id, item_id, item_index, slider_step_from_permille,
};

pub const ABOUT_SCHEME: &str = "about:";
pub const SEARCH_ENGINE_ROW: u64 = id(SEARCH_ENGINE_LABEL);
pub const OPEN_KEYBOARD_SHORTCUTS: u64 = id("open_keyboard_shortcuts");
pub const OPEN_THEME_EDITOR: u64 = id("open_theme_editor");
pub const DRAFT_PANE: u64 = item_id(DRAFT_PART_ID_NAME, DRAFT_PANE_PART as u32);
pub const DRAFT_PICKER_ROOM: u64 = id("themes_picker_room");
pub const DRAFT_NAME: u64 = id("themes_name");
pub const DRAFT_MESSAGE: u64 = id("themes_message");
pub const DRAFT_PANE_TABS: u64 = item_id(DRAFT_PANE_ID_NAME, 4);
pub const DRAFT_PANE_ACTIVE_TAB: u64 = item_id(DRAFT_PANE_ID_NAME, 0);
pub const DRAFT_PANE_OTHER_TAB: u64 = item_id(DRAFT_PANE_ID_NAME, 2);
pub const DRAFT_PANE_LINK: u64 = item_id(DRAFT_PANE_ID_NAME, 11);
pub const DRAFT_SWATCH_ID_NAME: &str = "themes_swatch";
pub const SETTINGS_CARDS: ThemeCardIds = ThemeCardIds {
    card: "settings_theme",
    dot: "settings_theme_dot",
};
pub const APP_THEME_CARDS: ThemeCardIds = ThemeCardIds {
    card: "settings_app_theme",
    dot: "settings_app_theme_dot",
};
pub const DRAFT_STARTS: ThemeCardIds = ThemeCardIds {
    card: "themes_start",
    dot: "themes_start_dot",
};
pub const DRAFT_CARD_ID_NAME: &str = "themes_draft";
pub const DRAFT_PART_ID_NAME: &str = "themes_part";
const HOME_ADDRESS: &str = "about:home";
const LICENSES_ADDRESS: &str = "about:licenses";
const SETTINGS_ADDRESS: &str = "about:settings";
const SHORTCUTS_ADDRESS: &str = "about:shortcuts";
const THEMES_ADDRESS: &str = "about:themes";
const UPDATES_ADDRESS: &str = "about:updates";
const PAGES: [HostPage; 6] = [
    HostPage::Home,
    HostPage::Licenses,
    HostPage::Settings,
    HostPage::Shortcuts,
    HostPage::Themes,
    HostPage::Updates,
];
const THEMES_TITLE: &str = "Themes";
const INTER_LICENSE: &str = include_str!("../fonts/Inter-LICENSE");
const CASCADIA_LICENSE: &str = include_str!("../fonts/CascadiaCode-LICENSE");
const THIRD_PARTY_LICENSES: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/THIRD_PARTY_LICENSES.zlib"));
const SOURCE_URL: &str = "https://github.com/nak-labs/nak";
const PAGE_PADDING: u16 = 24;
const HEADER_GAP: u16 = 8;
const ROW_GAP: u16 = 8;
const COLUMN_GAP: u16 = 16;
const LICENSE_GAP: u16 = 12;
const PAGE_PADDING_Y: u16 = 40;
const PAGE_COLUMN_MAX_WIDTH: u16 = 720;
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
const STEP_VALUE_WIDTH: u16 = 76;
const ZOOM_SLIDER_GAP: u16 = 12;
const TITLE_FONT_PX: u16 = 28;
const HEADING_FONT_PX: u16 = 20;
const LABEL_FONT_PX: u16 = 18;
const STEP_FONT_PX: u16 = 20;
const DETAIL_FONT_PX: u16 = 14;
const PIN_PAGE_MAX_WIDTH: u16 = 720;
const PIN_PAGE_GAP: u16 = 16;
const KEY_LINE_GAP: u16 = 4;
const KEY_GROUP_DIGITS: usize = 8;
const KEY_DOT_SIZE: u16 = 6;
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
const HOME_TRACK_FLOOR: u16 = 720;
const HOME_TRACK_CEIL: u16 = 1920;
const HOME_PAD_X: [u16; 2] = [20, 500];
// The height of the page left over by the column goes to centering, so a padding that grew with the width would push the
// page past a wide and short View
const HOME_PAD_Y: u16 = 28;
const HOME_MAX_WIDTH: u16 = 920;
const HOME_GAP: [u16; 2] = [20, 36];
const HOME_NAME_PX: [u16; 2] = [32, 52];
const HOME_TEXT_PX: [u16; 2] = [16, 20];
const HOME_SMALL_PX: [u16; 2] = [14, 17];
const HOME_CARD_TITLE_PX: [u16; 2] = [16, 22];
const HOME_CARD_PAD: [u16; 2] = [14, 26];
const HOME_CARD_GAP: [u16; 2] = [10, 18];
const HOME_CARD_MIN_WIDTH: u16 = 220;
// Wider than a third of the column, so the two games share a line of two columns
const HOME_GAME_MIN_WIDTH: u16 = 300;
const HOME_TEXT_MAX_WIDTH: u16 = 640;
const HOME_TAG_PADDING_X: u16 = 6;
const HOME_TAG_RADIUS: u16 = 4;
const HOME_PILL_PADDING_X: u16 = 14;
const HOME_PILL_PADDING_Y: u16 = 8;
const HOME_HINT_FONT_PX: u16 = 14;
const HOME_WELCOME: &str = "Welcome to nak. The apps below run on our server, and each one shows a different side of what an app on nak can do.";
const LABS_ORIGIN: &str = "nak://nak-labs.org/";
const LABS_KEY: &str = "06689a309e29da4e78d585921ef19cd0139798014bd520c10b8c324a2aafd9b8";
#[rustfmt::skip]
const CURATED_APPS: [CuratedApp; 3] = [
    CuratedApp { slug: "studio",   title: "Studio",   is_full_stack: true,  description: "A shared control studio for a live stream, edited live by everyone who opens it." },
    CuratedApp { slug: "gallery",  title: "Gallery",  is_full_stack: true,  description: "Photos with tags, live comments and reactions." },
    CuratedApp { slug: "showcase", title: "Showcase", is_full_stack: false, description: "Controls, layout, canvas, text and scrolling, the widgets of nak-ui in one app." },
];
const DOOM_SLUG: &str = "doom";
const DOOM_DESCRIPTION: &str = "The 1993 shooter, inside the nak sandbox.";
const DOOM_SOURCE_URL: &str = "https://github.com/nak-labs/doomgeneric";
const MINES_SLUG: &str = "mines";
const MINES_DESCRIPTION: &str = "Clear the board against the clock and make a high score!";
const DISCORD_URL: &str = "https://discord.gg/dwy5E5ar9N";
#[rustfmt::skip]
const COMMUNITY_LINKS: [(&str, &str, &str); 4] = [
    (DISCORD_ICON_TEXT,         "Discord",       DISCORD_URL),
    (icon_text(icon::LIST),     "awesome-naks",  "https://github.com/nak-labs/awesome-naks"),
    (icon_text(icon::TEMPLATE), "Rust template", "https://github.com/nak-labs/nak-template-rust"),
    (icon_text(icon::TEMPLATE), "C template",    "https://github.com/nak-labs/nak-template-c"),
];
const KEYBOARD_SHORTCUTS_TITLE: &str = "Keyboard shortcuts";
const SHORTCUT_FONT_PX: u16 = 16;
const KEY_CAP_PADDING_X: u16 = 8;
const KEY_CAP_PADDING_Y: u16 = 2;
const KEY_CAP_RADIUS: u16 = 6;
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
const PICTURE_MEMORY_CHOICES: [u64; PICTURE_MEMORY_STEPS.len()] = [
    id("settings_picture_memory_64"),
    id("settings_picture_memory_128"),
    id("settings_picture_memory_256"),
    id("settings_picture_memory_512"),
    id("settings_picture_memory_1024"),
];
const PICTURE_MEMORY_LABELS: [&str; PICTURE_MEMORY_STEPS.len()] = ["64 MiB", "128 MiB", "256 MiB", "512 MiB", "1 GiB"];
const DEFAULT_ZOOM_SLIDER: u64 = id("settings_default_zoom");
const UI_ZOOM_SLIDER: u64 = id("settings_ui_zoom");
const WHEEL_ZOOM_TOGGLE: u64 = id("settings_wheel_zoom");
const TAB_DOTS_TOGGLE: u64 = id("settings_tab_dots");
const TAB_DOTS_INFO: u64 = id("settings_tab_dots_info");
const SEARCH_URL_INFO: u64 = id("settings_default_search_url_info");
const REGISTER: u64 = id("settings_register");
const UNREGISTER: u64 = id("settings_unregister");
const INSTALL: u64 = id("settings_install");
const REPLACE_INSTALLED: u64 = id("settings_replace_installed");
const UNINSTALL: u64 = id("settings_uninstall");
const MOVE_DATA_DIR: u64 = id("settings_move_data_dir");
const OPEN_LATEST_CRASH_REPORT: u64 = id("settings_open_latest_crash_report");
const OPEN_CRASH_REPORTS: u64 = id("settings_open_crash_reports");
const OPEN_DATA_DIR: u64 = id("settings_open_data_dir");
const RESET_TO_DEFAULTS: u64 = id("settings_reset_to_defaults");
const APP_THEME_OFF: u64 = id("settings_app_theme_off");
const APP_THEME_SAME_AS_NAK: u64 = id("settings_app_theme_same_as_nak");
const APP_THEME_ANOTHER: u64 = id("settings_app_theme_another");
const REMOVE_KEPT_APP_ID_NAME: &str = "settings_remove_kept_app";
const THEME_CARD_WIDTH: u16 = 124;
const THEME_CARD_HEIGHT: u16 = 72;
const DRAFT_DELETE_SIZE: u16 = 20;
const GRAY_DOT_SIZE: u16 = 14;
const GRAY_DOT_CELL: u16 = 18;
const GRAY_DOT_GAP: u16 = 2;
const GRAY_DOT_RING_GAP: u16 = 2;
const GRAY_DOT_PICKED_SIZE: u16 = GRAY_DOT_CELL - 2 * (THEME_CARD_BORDER as u16 + GRAY_DOT_RING_GAP);
const GRAY_CARD_HEIGHT: u16 = THEME_CARD_HEIGHT + CONTROL_GAP + GRAY_DOT_CELL;
const THEME_CARD_PADDING: u16 = 10;
const THEME_CARD_BORDER: u8 = 2;
const THEME_SWATCH_SIZE: u16 = 16;
const THEME_SWATCH_GAP: u16 = 4;
const THEME_SWATCH_RADIUS: u16 = 4;
const THEMES_PAGE_MAX_WIDTH: u16 = 1232;
const DRAFT_DELETE_ID_NAME: &str = "themes_draft_delete";
const DRAFT_ROW_ID_NAME: &str = "themes_row";
const DRAFT_FIELD_ID_NAME: &str = "themes_color";
const DRAFT_INFO_ID_NAME: &str = "themes_info";
const DRAFT_PANE_ID_NAME: &str = "themes_pane";
const DRAFT_FOR_NAK: u64 = id("themes_for_nak");
const DRAFT_FOR_APP: u64 = id("themes_for_app");
const DRAFT_SAVE: u64 = id("themes_save");
const DRAFT_COPY: u64 = id("themes_copy");
const DRAFT_OVERWRITE: u64 = id("themes_overwrite");
const DRAFT_REPLACE_BACKDROP: u64 = id("themes_replace_backdrop");
const DRAFT_REPLACE: u64 = id("themes_replace");
const DRAFT_REPLACE_CANCEL: u64 = id("themes_replace_cancel");
const DRAFT_REPLACE_WIDTH: u16 = 420;
const DRAFT_NAME_MIN_WIDTH: u16 = 160;
const DRAFT_MESSAGE_HEIGHT: u16 = 20;
const DRAFT_PICKER_ID_NAME: &str = "themes_picker";
const DRAFT_PICKER_PARTS: u32 = 3;
const DRAFT_COLUMN_WIDTH: u16 = 320;
const DRAFT_COLUMN_MIN_WIDTH: u16 = 240;
const DRAFT_ROW_GAP: u16 = 2;
const DRAFT_ROW_PADDING: u16 = 4;
const DRAFT_ROW_RADIUS: u16 = 8;
const DRAFT_SWATCH_SIZE: u16 = 20;
const DRAFT_FIELD_WIDTH: u16 = 112;
const DRAFT_FIELD_CAPACITY: u32 = HEX_COLOR_BYTES as u32;
// The square with its padding, the two strips and the two gaps of `Ui::host_color_surface`
const DRAFT_PICKER_HEIGHT: u16 = 216 + 2 * (16 + 6);
const DRAFT_TAB_WIDTH: u16 = 140;
const DRAFT_PROGRESS_PERMILLE: u16 = 600;
const DRAFT_STATE_WIDTH: u16 = 150;
const DRAFT_CARD_PADDING: u16 = 12;
const DRAFT_LIST: u64 = id("themes_list");
// The colors each part of the preview draws with, as keys of `Theme::list_colors`. The place of a part here is the
// number of its id, and the last one is the pane under the parts
const DRAFT_PARTS: [&[&str]; 33] = [
    &["bar"],
    &["active_tab", "text", "surface_hover", "surface_active"],
    &["surface_hover", "surface_active", "text_muted", "text"],
    &["bar", "address_field", "text"],
    &["surface", "accent", "text"],
    &["surface", "success", "text"],
    &["surface", "warning", "text"],
    &["surface", "danger", "text"],
    &["accent"],
    &["text"],
    &["text_muted"],
    &["accent", "accent_hover"],
    &["primary", "primary_hover", "primary_active", "on_primary"],
    &["surface", "surface_hover", "surface_active", "border", "text"],
    &["surface_hover", "surface_active", "text"],
    &["primary", "primary_hover", "primary_active", "on_primary", "text"],
    &["bg", "text_muted", "on_primary", "text"],
    &["primary", "primary_hover", "primary_active", "on_primary", "text"],
    &["surface", "border", "text"],
    &["accent"],
    &["success"],
    &["warning"],
    &["danger"],
    &["surface_hover", "accent"],
    &["card", "border"],
    &["text"],
    &["text_muted"],
    &["selection", "text"],
    &["focus_ring", "text"],
    &["primary", "on_primary", "text_muted", "text"],
    &["primary_hover", "on_primary", "surface_hover", "text_muted", "text"],
    &["primary_active", "on_primary", "surface_active", "text_muted", "text"],
    &["bg"],
];
const DRAFT_PANE_PART: usize = DRAFT_PARTS.len() - 1;
const DRAFT_PANE_TONES: [(Tone, &str); 4] = [
    (Tone::Info, "Info"),
    (Tone::Success, "Success"),
    (Tone::Warning, "Warning"),
    (Tone::Danger, "Danger"),
];
const CHECK_UPDATES_TOGGLE: u64 = id("updates_check_daily");
const CHECK_FOR_UPDATES: u64 = id("updates_check_now");
const INSTALL_UPDATE: u64 = id("updates_install");
const RESTART: u64 = id("updates_restart");
const OPEN_RELEASE_PAGE: u64 = id("updates_open_release_page");
const INSTALLED_NOTE: &str = "Starts the next time you open nak. Restart launches it now and closes this window's tabs";
const STATUS_ICON_PX: u16 = 32;
const EMPTY_TOGGLES: Toggles = Toggles::new();
#[cfg(windows)]
const INSTALL_NOTE: &str = "Adds a Start Menu shortcut, and the installed copy opens .nak files and nak:// links";
#[cfg(target_os = "linux")]
const INSTALL_NOTE: &str =
    "Adds nak to the applications menu, and the installed copy opens .nak files and nak:// links";
#[cfg(windows)]
const UNINSTALL_NOTE: &str = "Remove it from Installed apps in the Settings of Windows";
#[cfg(target_os = "linux")]
const UNINSTALL_NOTE: &str = "Remove it with nak --uninstall";
#[cfg(windows)]
const MOVE_BESIDE_PROGRAM_LABEL: &str = "Move next to nak.exe";
#[cfg(target_os = "linux")]
const MOVE_BESIDE_PROGRAM_LABEL: &str = "Move next to nak";
const FIRST_RUN_BACKDROP: u64 = id("first_run");
const FIRST_RUN_INSTALL_SHORTCUT: u64 = id("first_run_install_shortcut");
const FIRST_RUN_INSTALL_REGISTERS: u64 = id("first_run_install_registers");
const FIRST_RUN_SAVES_BESIDE_EXE: u64 = id("first_run_saves_beside_exe");
const FIRST_RUN_PORTABLE_REGISTERS: u64 = id("first_run_portable_registers");
const FIRST_RUN_INSTALL: u64 = id("first_run_install");
const FIRST_RUN_PORTABLE: u64 = id("first_run_portable");
const HELD_DATA_DIR_BACKDROP: u64 = id("held_data_dir");
const HELD_DATA_DIR_USE: u64 = id("held_data_dir_use");
const HELD_DATA_DIR_START_CLEAN: u64 = id("held_data_dir_start_clean");
const QUESTION_WIDTH: u16 = 2 * (MODAL_PADDING + QUESTION_PADDING + QUESTION_CARD_WIDTH) + QUESTION_GAP;
/// The padding `ui.modal` gives its panel.
const MODAL_PADDING: u16 = 16;
const QUESTION_PADDING: u16 = 12;
const QUESTION_CARD_WIDTH: u16 = 460;
const QUESTION_CARD_PADDING: u16 = 20;
const QUESTION_GAP: u16 = 20;
const QUESTION_TEXT_PX: u16 = 16;
const FIRST_RUN_NOTE_INDENT: u16 = TOGGLE_WIDTH + CONTROL_GAP;
#[cfg(windows)]
const PROGRAM_NAME: &str = "nak.exe";
#[cfg(target_os = "linux")]
const PROGRAM_NAME: &str = "nak";
#[cfg(windows)]
const SHORTCUT_LABEL: &str = "Add a Start Menu shortcut";
#[cfg(target_os = "linux")]
const SHORTCUT_LABEL: &str = "Add nak to the applications menu";
const PIN_LEAVE: u64 = id("pin_failure_leave");
const PIN_RELOAD: u64 = id("pin_failure_reload");
const PIN_TRUST_NEW_KEY: u64 = id("pin_failure_trust_new_key");
const PIN_OPEN_WITHOUT_LINK_KEY: u64 = id("pin_failure_open_without_link_key");
const PIN_START_NEW_STORE: u64 = id("pin_failure_start_new_store");
const ZOOM_LABELS: [u16; 4] = [50, 100, 150, 200];
const SEARCH_URL_FIELD: u64 = id("settings_default_search_url");
const SEARCH_URL_CAPACITY: u32 = 4608;
const SEARCH_ENGINE_LABEL: &str = "Search engine";
const SEARCH_URL_NOTES: [&str; 2] = [
    "Runs when you type text in the address bar that is not an address or local path.",
    "When a search engine app is created, you will be able to enter it here. Leave this blank for now.",
];
const SEARCH_URL_INFO_TEXT: &str =
    "nak-labs.org will host a search app that lists the apps of our server and the apps of the servers you host.";
const SEARCH_URL_PLACEHOLDER: &str = "nak://search.example/find";
const CATALOG_FILTER: u64 = id("catalog.filter");
const CATALOG_ROW_ID_NAME: &str = "catalog.row";
const CATALOG_FILTER_CAPACITY: u32 = 256;
const CATALOG_MAX_WIDTH: u16 = 880;
const CATALOG_GAP: u16 = 20;
const CATALOG_ROW_HEIGHT: u16 = 72;
const CATALOG_ROW_PADDING_X: u16 = 16;
const CATALOG_ROW_RADIUS: u16 = 8;
const CATALOG_TEXT_GAP: u16 = 4;
const CATALOG_FIRST_VIEW_H: u32 = 1440;
const FILTER_PLACEHOLDER: &str = "Filter by title or description";
const BYTES_PER_KB: u32 = 1024;
const TENTHS_PER_KB: u32 = 10;
const SIZE_DECIMAL_BELOW_KB: u32 = 10;
const SETTING_ROW: Style<Ext> = Style::new()
    .row()
    .center_cross()
    .expand_w()
    .pad_xy(SETTING_PADDING_X, SETTING_PADDING_Y)
    .min_h(SETTING_MIN_HEIGHT);
const SETTING_TEXT: Style<Ext> = Style::new().expand_w().gap(LABEL_GAP).min_w(SETTING_TEXT_MIN_WIDTH);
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

/// The id names of the theme cards of a page and of the dots inside its Gray card.
pub struct ThemeCardIds {
    pub card: &'static str,
    pub dot: &'static str,
}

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
    Shortcuts,
    Themes,
    Updates,
}

impl HostPage {
    pub fn find(address: &str) -> Result<Self, String> {
        if let Some(page) = PAGES
            .into_iter()
            .find(|page| page.address().eq_ignore_ascii_case(address))
        {
            return Ok(page);
        }
        let addresses: Vec<&str> = PAGES.iter().map(|page| page.address()).collect();
        Err(format!(
            "there is no page at {address}, nak has {}",
            addresses.join(", ")
        ))
    }

    pub fn address(self) -> &'static str {
        match self {
            Self::Home => HOME_ADDRESS,
            Self::Licenses => LICENSES_ADDRESS,
            Self::Settings => SETTINGS_ADDRESS,
            Self::Shortcuts => SHORTCUTS_ADDRESS,
            Self::Themes => THEMES_ADDRESS,
            Self::Updates => UPDATES_ADDRESS,
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::Home => "Home",
            Self::Licenses => "Licenses",
            Self::Settings => "Settings",
            Self::Shortcuts => KEYBOARD_SHORTCUTS_TITLE,
            Self::Themes => THEMES_TITLE,
            Self::Updates => "Updates",
        }
    }

    pub fn build<'p>(self, ui: &mut Ui<'p, &mut LayoutSolver>, settings: &'p SettingsState) {
        match self {
            Self::Home => build_home(ui, settings),
            Self::Licenses => build_licenses(ui),
            Self::Settings => build_settings(ui, settings),
            Self::Shortcuts => build_shortcuts(ui, settings),
            Self::Themes => build_themes(ui, settings),
            Self::Updates => build_updates(ui, settings),
        }
    }
}

pub struct CopyBanner {
    pub text: String,
    pub offers_replace: bool,
}

/// Lists the apps of a server without a root app, or the apps and top-level documents of a local folder without
/// `index.nak`. Builds only the rows near the viewport.
#[rustfmt::skip]
pub struct CatalogPage {
    pub origin  : CatalogOrigin,
    /// Apps first (`0..app_count`), followed by documents.
    links       : Vec<CatalogLink>,
    app_count   : usize,
    hidden_apps : u32,
    filter      : String,
    /// Rows matching `filter`, rebuilt whenever the filter changes.
    matches     : Vec<CatalogRow>,
    rows        : VirtualRows,
}

/// A virtual-list row in `CatalogPage`, either a section heading or an index into `links`.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum CatalogRow {
    Title(&'static str),
    Link(u32),
}

/// The server or local folder listed by a `CatalogPage`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CatalogOrigin {
    /// A server and the key of its publisher.
    Remote { remote: RemoteAddress, key: PublisherKey },
    /// A folder opened from the disk and the path in it, with its query and fragment.
    Folder { folder: PathBuf, route: String },
}

impl CatalogPage {
    pub fn new(origin: CatalogOrigin, apps: Vec<CatalogLink>, documents: Vec<CatalogLink>, hidden_apps: u32) -> Self {
        let app_count = apps.len();
        let mut links = apps;
        links.extend(documents);
        let mut page = Self {
            origin,
            links,
            app_count,
            hidden_apps,
            filter: String::new(),
            matches: Vec::new(),
            rows: VirtualRows::new(),
        };
        page.set_filter("");
        page.seed_rows_at_fragment();
        page
    }

    pub fn remote(&self) -> Option<&RemoteAddress> {
        match &self.origin {
            CatalogOrigin::Remote { remote, .. } => Some(remote),
            CatalogOrigin::Folder { .. } => None,
        }
    }

    pub fn key(&self) -> Option<&PublisherKey> {
        match &self.origin {
            CatalogOrigin::Remote { key, .. } => Some(key),
            CatalogOrigin::Folder { .. } => None,
        }
    }

    pub fn fragment(&self) -> Option<&str> {
        match &self.origin {
            CatalogOrigin::Remote { remote, .. } => remote.fragment(),
            CatalogOrigin::Folder { route, .. } => split_route(route).fragment,
        }
    }

    /// The address of the page, which the history keeps and Reload opens.
    pub fn to_address(&self) -> GuestAddress {
        match &self.origin {
            CatalogOrigin::Remote { remote, .. } => GuestAddress::Remote(remote.clone()),
            CatalogOrigin::Folder { folder, route } => GuestAddress::Folder {
                folder: folder.clone(),
                route: route.clone(),
            },
        }
    }

    pub fn set_filter(&mut self, text: &str) {
        self.filter.replace_range(.., text);
        let needle = text.to_lowercase();
        self.matches.clear();
        for (title, range) in [
            ("Apps", 0..self.app_count),
            ("Documents", self.app_count..self.links.len()),
        ] {
            let found = range.filter(|&at| self.links[at].search_key.contains(&needle));
            let mut rows = found.map(|at| CatalogRow::Link(at as u32)).peekable();
            if self.has_documents() && rows.peek().is_some() {
                self.matches.push(CatalogRow::Title(title));
            }
            self.matches.extend(rows);
        }
        self.rows = VirtualRows::new();
        self.rows.update(None, &self.list());
    }

    pub fn update_rows(&mut self, entry: &WatchEntry) -> bool {
        let written = self.rows.range();
        self.rows.update(Some(entry), &self.list());
        self.rows.range() != written
    }

    pub fn build(&self, ui: &mut Ui<&mut LayoutSolver>) {
        let palette = ui.palette;
        let page = Style::new()
            .scroll_y()
            .center_cross()
            .pad_xy(PAGE_PADDING, PAGE_PADDING_Y)
            .bg(palette.surface);
        let column = Style::new().expand_w().gap(CATALOG_GAP).max_w(CATALOG_MAX_WIDTH);
        ui.container(page, |ui| {
            ui.container(column, |ui| {
                ui.container(Style::new().gap(HEADER_GAP), |ui| {
                    let title = Style::new().wrap().font_size(TITLE_FONT_PX);
                    let (heading, place) = match &self.origin {
                        CatalogOrigin::Remote { remote, .. } => (remote.format_host_with_port(), "on this server"),
                        CatalogOrigin::Folder { folder, .. } => {
                            (folder.to_string_lossy().into_owned(), "in this folder")
                        }
                    };
                    ui.text(title, heading.as_str());
                    let hidden = self.hidden_apps;
                    if self.links.is_empty() && hidden > 0 {
                        let verb = if hidden == 1 { "requires" } else { "require" };
                        let noun = if hidden == 1 { "app" } else { "apps" };
                        ui.text(
                            Style::new().wrap(),
                            format_args!("{hidden} {noun} {place} {verb} a newer version of nak"),
                        );
                    } else {
                        let format_count = |n: usize, noun| format!("{n} {noun}{}", if n == 1 { "" } else { "s" });
                        let apps = format_count(self.app_count, "app");
                        let documents = format_count(self.links.len() - self.app_count, "document");
                        let listed = match (self.app_count, self.has_documents()) {
                            (_, false) => apps,
                            (0, true) => documents,
                            _ => format!("{apps} and {documents}"),
                        };
                        ui.text(Style::new().wrap(), format_args!("{listed} {place}"));
                        if hidden > 0 {
                            let more = if self.app_count == 0 { "" } else { " more" };
                            let noun = if hidden == 1 { "app requires" } else { "apps require" };
                            let text = format_args!("{hidden}{more} {noun} a newer version of nak");
                            ui.text(Style::new().wrap(), text);
                        }
                    }
                });
                let field = ui.style_text_field(CATALOG_FILTER);
                ui.host_text_field(field, &self.filter, CATALOG_FILTER_CAPACITY, FILTER_PLACEHOLDER);
                if self.links.is_empty() {
                    if self.hidden_apps == 0 && self.remote().is_some() {
                        ui.text(Style::new().wrap(), "This server does not list any apps");
                    } else if self.hidden_apps == 0 {
                        ui.text(
                            Style::new().wrap(),
                            "This folder does not contain index.nak or any .nak apps",
                        );
                    }
                } else if self.matches.is_empty() {
                    let kind = if self.has_documents() { "app or document" } else { "app" };
                    ui.text(
                        Style::new().wrap(),
                        format_args!("\"{}\" does not match any {kind}", self.filter),
                    );
                } else {
                    self.write_rows(ui);
                }
            });
        });
    }

    fn write_rows(&self, ui: &mut Ui<&mut LayoutSolver>) {
        let palette = ui.palette;
        let card = ui.bake(
            Style::new()
                .row()
                .center_cross()
                .expand_w()
                .expand_h()
                .pad_xy(CATALOG_ROW_PADDING_X, 0)
                .gap(SETTING_COLUMN_GAP)
                .radius(CATALOG_ROW_RADIUS)
                .bg(palette.card)
                .border(palette.surface_hover, 1)
                .hover(Paint::new().bg(palette.surface_hover))
                .active(Paint::new().bg(palette.surface_active)),
        );
        // The gap under a card lies inside the row height, so every row of the list takes `CATALOG_ROW_HEIGHT`
        let slot = Style::new().expand_w().h(CATALOG_ROW_HEIGHT).pad_bottom(ROW_GAP);
        let texts = Style::new().expand_w().gap(CATALOG_TEXT_GAP);
        let section = Style::new().bold().font_size(LABEL_FONT_PX);
        let title = (Style::new().font_size(LABEL_FONT_PX).ellipsis()).text_color(palette.accent);
        let chevron = Style::new().font_size(LABEL_FONT_PX).text_color(palette.text_muted);
        let description = Style::new().expand_w().tooltip_when_cut();
        // Folder entries use `nak:/` paths resolved against the folder address.
        let ends = match &self.origin {
            CatalogOrigin::Remote { remote, .. } => remote.format_app_address_ends(),
            CatalogOrigin::Folder { .. } => AppAddressEnds {
                origin: String::from("nak:/"),
                key_query: String::new(),
            },
        };
        let list = Style::new()
            .expand_w()
            .virtual_list(self.rows.above_height, self.rows.below_height);
        ui.container(list, |ui| {
            for &row in &self.matches[self.rows.first as usize..self.rows.end as usize] {
                let link = match row {
                    CatalogRow::Title(text) => {
                        ui.container(slot.end_main(), |ui| ui.heading(section, 2, text));
                        continue;
                    }
                    CatalogRow::Link(at) => &self.links[at as usize],
                };
                let target = (ends.origin.as_str(), link.path.as_str(), ends.key_query.as_str());
                let linked = ui.with_link(id(&link.path), card, target);
                ui.container(slot, |ui| {
                    ui.container(linked, |ui| {
                        ui.container(texts, |ui| {
                            ui.text(title, link.title.as_str());
                            ui.text(description, link.description.as_str());
                        });
                        ui.text(Style::new(), format_size(link.size).as_str());
                        ui.text(chevron, icon_text(icon::CHEVRON_RIGHT));
                    });
                });
            }
        });
    }

    fn list(&self) -> VirtualList {
        VirtualList {
            total: self.matches.len() as u32,
            row_height: u32::from(CATALOG_ROW_HEIGHT),
            view_height: CATALOG_FIRST_VIEW_H,
            row_id_name: CATALOG_ROW_ID_NAME,
        }
    }

    fn has_documents(&self) -> bool {
        self.links.len() > self.app_count
    }

    fn seed_rows_at_fragment(&mut self) {
        let Some(fragment) = self.fragment() else {
            return;
        };
        let is_named =
            |row: &CatalogRow| matches!(row, CatalogRow::Link(at) if self.links[*at as usize].path == fragment);
        let Some(row) = self.matches.iter().position(is_named) else {
            return;
        };
        let entry = WatchEntry {
            scroll_y: (row as u32).saturating_mul(u32::from(CATALOG_ROW_HEIGHT)) as i32,
            height: CATALOG_FIRST_VIEW_H,
            ..WatchEntry::default()
        };
        self.rows.update(Some(&entry), &self.list());
    }
}

pub fn build_status_page(ui: &mut Ui<&mut LayoutSolver>, address: &str, status: &str) {
    let palette = ui.palette;
    let page = Style::new()
        .center_main()
        .center_cross()
        .pad(PAGE_PADDING)
        .gap(HEADER_GAP)
        .bg(palette.surface);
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
    unix_secs: u64,
) {
    let palette = ui.palette;
    let page = Style::new()
        .scroll_y()
        .center_main()
        .center_cross()
        .pad(PAGE_PADDING)
        .bg(palette.surface);
    let column = Style::new().expand_w().gap(PIN_PAGE_GAP).max_w(PIN_PAGE_MAX_WIDTH);
    let host = remote.format_host_with_port();
    ui.container(page, |ui| {
        ui.container(column, |ui| match error {
            LoadError::PinMismatch {
                saved,
                shown,
                source: KeySource::Server,
            } => {
                write_line(ui, &format!("{host} answered with a different key from the one saved for it"));
                write_saved_key(ui, saved, unix_secs);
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
                    "A publisher that changes its key proves it with the old one, and {host} did not. Trust this key only if the publisher confirmed the change through another channel"
                ));
            }
            LoadError::KeyPositionConflict {
                saved_signing_key,
                shown,
                is_downgrade: true,
            } => {
                write_line(ui, &format!("{host} answered with a retired signing key from this publisher"));
                write_signing_key(ui, "Saved signing key", saved_signing_key);
                write_signing_key(ui, "Older key from the server", &shown.active);
                write_line(ui, "This publisher moved to a newer signing key, and nak blocks older keys so a server cannot go back to one");
                write_buttons(ui, &[(PIN_LEAVE, "Leave"), (PIN_RELOAD, "Reload")]);
            }
            LoadError::KeyPositionConflict {
                saved_signing_key,
                shown,
                is_downgrade: false,
            } => {
                write_line(ui, &format!("{host} answered with a conflicting signing key for this publisher"));
                write_signing_key(ui, "Saved signing key", saved_signing_key);
                write_signing_key(ui, "New signing key from the server", &shown.active);
                write_buttons(
                    ui,
                    &[
                        (PIN_LEAVE, "Leave"),
                        (PIN_RELOAD, "Reload"),
                        (PIN_TRUST_NEW_KEY, "Trust this key"),
                    ],
                );
                write_line(ui, "Two different signing keys were issued for this publisher. Trust this key only if the publisher confirmed the change through another channel");
            }
            LoadError::PinMismatch {
                saved,
                shown,
                source: KeySource::Link,
            } => {
                write_line(ui, &format!("This link asks for a different key from the one saved for {host}"));
                write_saved_key(ui, saved, unix_secs);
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

// A Replace leaves the colors saved, so Save is disabled and the focus leaves the page controls
pub fn find_replace_focus(settings: &SettingsState) -> u64 {
    if settings.is_replacing() {
        DRAFT_REPLACE_CANCEL
    } else if settings.has_unsaved_colors() {
        DRAFT_SAVE
    } else {
        0
    }
}

pub fn find_settings_action(id: u64, settings: &SettingsState) -> Option<SettingsAction> {
    if let Some(action) = find_draft_action(id, settings) {
        return Some(action);
    }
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
        INSTALL => SettingsAction::Install,
        REPLACE_INSTALLED => SettingsAction::ReplaceInstalled,
        UNINSTALL => SettingsAction::Uninstall,
        MOVE_DATA_DIR => SettingsAction::MoveDataDir,
        FIRST_RUN_INSTALL_SHORTCUT => SettingsAction::ToggleInstallShortcut,
        FIRST_RUN_INSTALL_REGISTERS => SettingsAction::ToggleInstallRegisters,
        FIRST_RUN_SAVES_BESIDE_EXE => SettingsAction::ToggleSavesBesideExe,
        FIRST_RUN_PORTABLE_REGISTERS => SettingsAction::TogglePortableRegisters,
        FIRST_RUN_INSTALL => SettingsAction::ChooseInstall,
        FIRST_RUN_PORTABLE => SettingsAction::ChoosePortable,
        HELD_DATA_DIR_USE => SettingsAction::UseHeldDataDir,
        HELD_DATA_DIR_START_CLEAN => SettingsAction::StartClean,
        OPEN_LATEST_CRASH_REPORT => SettingsAction::OpenLatestCrashReport,
        OPEN_CRASH_REPORTS => SettingsAction::OpenCrashReports,
        OPEN_DATA_DIR => SettingsAction::OpenDataDir,
        RESET_TO_DEFAULTS => SettingsAction::ResetToDefaults,
        CHECK_UPDATES_TOGGLE => SettingsAction::ToggleCheckUpdates,
        CHECK_FOR_UPDATES => SettingsAction::CheckForUpdates,
        INSTALL_UPDATE => SettingsAction::InstallUpdate,
        RESTART => SettingsAction::Restart,
        APP_THEME_OFF => SettingsAction::SetAppTheme(AppTheme::Off),
        APP_THEME_SAME_AS_NAK => SettingsAction::SetAppTheme(AppTheme::SameAsNak),
        // The first pick is the theme of nak, so the apps change color only at a click on another card
        APP_THEME_ANOTHER if !matches!(settings.values.app_theme, AppTheme::Picked(_)) => {
            SettingsAction::SetAppTheme(AppTheme::Picked(settings.picked_theme()))
        }
        _ => {
            let find_theme = |ids, picked_id| find_clicked_theme(id, ids, settings, picked_id);
            if let Some(theme) = find_theme(&SETTINGS_CARDS, settings.picked_theme().id) {
                SettingsAction::SetTheme(theme.id)
            } else if let Some(theme) = find_theme(&APP_THEME_CARDS, find_app_card_id(&settings.values)) {
                SettingsAction::SetAppTheme(AppTheme::Picked(theme))
            } else if let Some(at) = item_index(id, REMOVE_KEPT_APP_ID_NAME) {
                SettingsAction::RemoveKeptApp(at as usize)
            } else {
                let step = PICTURE_MEMORY_CHOICES.iter().position(|&choice| choice == id)?;
                SettingsAction::SetPictureMemory(PICTURE_MEMORY_STEPS[step])
            }
        }
    };
    (!is_selected_setting(action, &settings.values)).then_some(action)
}

pub fn is_selected_setting(action: SettingsAction, values: &Settings) -> bool {
    match action {
        SettingsAction::JumpToClickedSpot => !values.scroll.track_pages,
        SettingsAction::ScrollByPage => values.scroll.track_pages,
        SettingsAction::ShowHomeOnLastTab => values.close_last_view == CloseLastView::HomeOnLastTab,
        SettingsAction::ShowHomeOnEveryTab => values.close_last_view == CloseLastView::HomeOnEveryTab,
        SettingsAction::NeverShowHome => values.close_last_view == CloseLastView::Close,
        SettingsAction::AutoHideAddressBar => !values.always_shows_address_bar,
        SettingsAction::AlwaysShowAddressBar => values.always_shows_address_bar,
        SettingsAction::FetchSymbolsOnFault => !values.fetches_symbols_on_load,
        SettingsAction::FetchSymbolsOnLoad => values.fetches_symbols_on_load,
        SettingsAction::SetPictureMemory(bytes) => bytes == values.picture_memory_bytes,
        SettingsAction::SetDefaultZoom(zoom_pct) => zoom_pct == values.default_zoom_pct,
        SettingsAction::SetUiZoom(zoom_pct) => zoom_pct == values.ui_zoom_pct,
        SettingsAction::SetTheme(id) => id == values.theme.unwrap_or_default().id,
        SettingsAction::SetAppTheme(app_theme) => app_theme == values.app_theme,
        _ => false,
    }
}

pub fn find_opened_page(id: u64) -> Option<HostPage> {
    match id {
        OPEN_KEYBOARD_SHORTCUTS => Some(HostPage::Shortcuts),
        OPEN_THEME_EDITOR => Some(HostPage::Themes),
        _ => None,
    }
}

pub fn find_draft_field(id: u64) -> Option<usize> {
    item_index(id, DRAFT_FIELD_ID_NAME).map(|slot| slot as usize)
}

/// The part of the preview or the row of the color list that the element `id` of the Themes page is. The list between
/// its rows gives `last` when that is a row, so the rings stay on while the pointer crosses from one row to the next.
pub fn find_draft_lit(id: u64, last: Option<DraftLit>) -> Option<DraftLit> {
    if id == DRAFT_LIST {
        return last.filter(|lit| matches!(lit, DraftLit::Row(_)));
    }
    let part = item_index(id, DRAFT_PART_ID_NAME).map(|part| DraftLit::Part(part as usize));
    part.or_else(|| item_index(id, DRAFT_ROW_ID_NAME).map(|slot| DraftLit::Row(slot as usize)))
}

pub fn find_zoom_at_permille(id: u64, permille: u16) -> Option<SettingsAction> {
    build_zoom_action(id, ZOOM_STEPS[slider_step_from_permille(permille, &ZOOM_STEPS, false)])
}

pub fn is_search_url_field(id: u64) -> bool {
    id == SEARCH_URL_FIELD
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
    ui.container(Style::new().gap(KEY_LINE_GAP), |ui| {
        let head = Style::new().row().center_cross().gap(CONTROL_GAP);
        ui.container(head, |ui| {
            write_key_dots(ui, key);
            ui.text(Style::new().wrap(), label);
        });
        ui.text(Style::new().mono().wrap(), format_key_groups(key).as_str());
    });
}

/// The banner of the home page while the installed copy of nak holds another version than this copy. A copy without a
/// version file beside the installed exe gets none, and an older copy offers no Replace there.
pub fn build_copy_banner(installation: &Installation) -> Option<CopyBanner> {
    let Installation::AnotherCopy {
        version: Some(installed),
        ..
    } = installation
    else {
        return None;
    };
    let running = ReleaseVersion::parse(APP_VERSION)?;
    match running.cmp(installed) {
        Ordering::Equal => None,
        Ordering::Greater => Some(CopyBanner {
            text: format!("nak {installed} is installed on this computer, and this copy is nak {running}."),
            offers_replace: true,
        }),
        Ordering::Less => Some(CopyBanner {
            text: format!("This copy is nak {running}, older than the nak {installed} installed on this computer."),
            offers_replace: false,
        }),
    }
}

pub(crate) fn format_licenses_text() -> String {
    format!(
        "{}\n\nInter\n\n{INTER_LICENSE}\nCascadia Mono\n\n{CASCADIA_LICENSE}\nCrates\n\n{}\n",
        format_source_line(),
        read_third_party_licenses()
    )
}

struct ShortcutGroup {
    title: &'static str,
    shortcuts: &'static [(&'static str, &'static str)],
}

struct CuratedApp {
    slug: &'static str,
    title: &'static str,
    description: &'static str,
    is_full_stack: bool,
}

struct Choice {
    id: u64,
    label: &'static str,
    tooltip: Option<&'static str>,
    is_selected: bool,
}

#[derive(Copy, Clone)]
struct QuestionStyles {
    text: Style,
    muted: Style,
}

#[derive(Copy, Clone)]
struct SettingStyles {
    row: Style,
    text: Style,
}

impl SettingStyles {
    fn bake(ui: &mut Ui<&mut LayoutSolver>) -> Self {
        Self {
            row: ui.bake(SETTING_ROW),
            text: ui.bake(SETTING_TEXT),
        }
    }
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

/// The dots name a publisher by its genesis key, so a signing key of the same publisher is written without them.
fn write_signing_key(ui: &mut Ui<&mut LayoutSolver>, label: &str, key: &[u8; 32]) {
    ui.container(Style::new().gap(KEY_LINE_GAP), |ui| {
        ui.text(Style::new().wrap(), label);
        ui.text(Style::new().mono().wrap(), format_key_groups(key).as_str());
    });
}

fn format_key_groups(key: &[u8; 32]) -> String {
    let hex = encode_pubkey_hex(key);
    let groups: Vec<String> = hex
        .chunks(KEY_GROUP_DIGITS)
        .map(|group| group.iter().copied().map(char::from).collect())
        .collect();
    groups.join(" ")
}

/// The license of nak and where to get its source, the notice that MPL 2.0 section 3.2 requires for every executable
/// copy. It is the first line of the licenses page and of `--licenses`.
fn format_source_line() -> String {
    format!(
        "nak {}, Mozilla Public License 2.0, source at {SOURCE_URL}",
        format_app_version()
    )
}

fn write_saved_key(ui: &mut Ui<&mut LayoutSolver>, saved: &HostPin, unix_secs: u64) {
    let label = format_pinned_date(saved.pinned_at, unix_secs)
        .map_or_else(|| "Saved key".to_owned(), |date| format!("Saved key (since {date})"));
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

fn build_home(ui: &mut Ui<&mut LayoutSolver>, settings: &SettingsState) {
    let palette = ui.palette;
    let page = Style::new()
        .scroll_y()
        .center_main()
        .center_cross()
        .bg(palette.surface)
        .cq_track(HOME_TRACK_FLOOR, HOME_TRACK_CEIL);
    let frame = Style::new()
        .expand_w()
        .center_cross()
        .cq_pad_xy(HOME_PAD_X, [HOME_PAD_Y; 2])
        .cq_linear();
    let column = Style::new()
        .expand_w()
        .max_w(HOME_MAX_WIDTH)
        .center_cross()
        .cq_gap(HOME_GAP[0], HOME_GAP[1])
        .cq_linear();
    ui.container(page, |ui| {
        ui.container(frame, |ui| {
            ui.container(column, |ui| {
                if let Registration::RegisteredToMissingFile { exe } = &settings.registration {
                    let warning =
                        format!(".nak files and nak:// links are registered to {exe}, and that file no longer exists.");
                    ui.banner(Tone::Warning, warning.as_str(), |ui| {
                        write_buttons(ui, &[(REGISTER, "Register"), (UNREGISTER, "Unregister")]);
                    });
                }
                if let Some(banner) = build_copy_banner(&settings.installation) {
                    ui.banner(Tone::Info, banner.text.as_str(), |ui| {
                        if banner.offers_replace {
                            write_replace_button(ui, &settings.update);
                        }
                    });
                    if let Some(error) = settings.replace_error.as_deref().filter(|_| banner.offers_replace) {
                        ui.banner(Tone::Danger, error, |_| {});
                    }
                }
                write_home_header(ui);
                write_home_apps(ui);
                let all_apps = Style::new().row().center_cross().gap(CONTROL_GAP);
                let all_apps = ui.with_link(id("home.all_apps"), all_apps, LABS_ORIGIN);
                ui.container(all_apps, |ui| {
                    let link = (Style::new().text_color(ui.palette.accent))
                        .cq_font_size(HOME_TEXT_PX[0], HOME_TEXT_PX[1])
                        .cq_linear();
                    ui.text(link, "See every new app on nak-labs.org");
                    ui.text(link, icon_text(icon::EXTERNAL_LINK));
                });
                write_separator(ui);
                write_home_community(ui);
                write_home_hints(ui);
            });
        });
        if let Some(held) = &settings.held_data_dir {
            write_held_data_dir(ui, held);
        } else if let Some(first_run) = &settings.first_run {
            write_first_run(ui, first_run, &settings.update);
        }
    });
}

// A question closes only with an answer, so a press on the backdrop and Esc leave it open
fn write_question(
    ui: &mut Ui<&mut LayoutSolver>,
    backdrop: u64,
    title: &str,
    write_subtitle: impl FnOnce(&mut Ui<&mut LayoutSolver>, QuestionStyles),
    write_body: impl FnOnce(&mut Ui<&mut LayoutSolver>, QuestionStyles),
) {
    ui.modal(backdrop, QUESTION_WIDTH, |ui| {
        let styles = QuestionStyles {
            text: Style::new().wrap().font_size(QUESTION_TEXT_PX),
            muted: (Style::new().wrap())
                .font_size(DETAIL_FONT_PX)
                .text_color(ui.palette.text_muted),
        };
        let body = Style::new().expand_w().pad(QUESTION_PADDING).gap(QUESTION_GAP);
        ui.container(body, |ui| {
            ui.container(Style::new().gap(HEADER_GAP), |ui| {
                ui.text(Style::new().bold().font_size(TITLE_FONT_PX), title);
                write_subtitle(ui, styles);
            });
            write_body(ui, styles);
        });
    });
}

fn write_question_notes<T: AsRef<str>>(
    ui: &mut Ui<&mut LayoutSolver>,
    muted: Style,
    notes: impl IntoIterator<Item = T>,
) {
    ui.container(Style::new().gap(LABEL_GAP), |ui| {
        for note in notes {
            ui.text(muted, note.as_ref());
        }
    });
}

fn write_first_run(ui: &mut Ui<&mut LayoutSolver>, first_run: &FirstRun, update: &UpdateStatus) {
    let is_busy = update.is_busy();
    let write_intro = |ui: &mut Ui<&mut LayoutSolver>, styles: QuestionStyles| {
        ui.text(styles.text, "Choose how nak runs on this computer.");
    };
    write_question(ui, FIRST_RUN_BACKDROP, "Welcome to nak", write_intro, |ui, styles| {
        if let Some(error) = &first_run.error {
            ui.banner(Tone::Danger, error.as_str(), |_| {});
        }
        ui.container(Style::new().row().gap(QUESTION_GAP), |ui| {
            write_first_run_portable(ui, first_run, styles.muted, is_busy);
            write_first_run_install(ui, first_run, styles.muted, update);
        });
        let footer = Style::new().expand_w().center_cross();
        ui.container(footer, |ui| {
            ui.text(styles.muted, "You can change all of this later in Settings.");
        });
    });
}

fn write_first_run_install(ui: &mut Ui<&mut LayoutSolver>, first_run: &FirstRun, muted: Style, update: &UpdateStatus) {
    let is_busy = update.is_busy();
    let install_dir = first_run.install_dir.display();
    let summary = format!("Copies {PROGRAM_NAME} to {install_dir}.");
    let label = format_install_label(update.is_installing_copy);
    let button = (disable_id_if(FIRST_RUN_INSTALL, is_busy), label, Variant::Primary);
    write_question_card(ui, "Install", &summary, button, |ui| {
        let shortcut = first_run.adds_shortcut;
        let id = disable_id_if(FIRST_RUN_INSTALL_SHORTCUT, is_busy);
        write_first_run_toggle(ui, muted, id, SHORTCUT_LABEL, shortcut, &[]);
        let label = "Open .nak files and nak:// links with nak";
        let registers = first_run.registers_installed;
        let id = disable_id_if(FIRST_RUN_INSTALL_REGISTERS, is_busy);
        write_first_run_toggle(ui, muted, id, label, registers, &[]);
        let data_dir = first_run.install_data_dir.display();
        ui.text(muted, format_args!("Settings are saved in {data_dir}."));
    });
}

fn write_first_run_portable(ui: &mut Ui<&mut LayoutSolver>, first_run: &FirstRun, muted: Style, is_busy: bool) {
    let summary = format!("Runs {PROGRAM_NAME} from its current folder.");
    let button = (
        disable_id_if(FIRST_RUN_PORTABLE, is_busy),
        "Use portable",
        Variant::Secondary,
    );
    write_question_card(ui, "Portable", &summary, button, |ui| {
        if let Some(saves_beside_exe) = first_run.saves_beside_exe {
            let home = first_run.install_data_dir.display();
            let notes = [
                format!("Settings are saved in a nak-data folder beside {PROGRAM_NAME}."),
                format!("Turn it off to save settings on this computer, in {home}."),
            ];
            let id = disable_id_if(FIRST_RUN_SAVES_BESIDE_EXE, is_busy);
            write_first_run_toggle(ui, muted, id, SAVES_BESIDE_EXE_LABEL, saves_beside_exe, &notes);
        }
        let label = format!("Open .nak files and nak:// links with this {PROGRAM_NAME}");
        let notes = [
            format!("If you move or delete {PROGRAM_NAME}, these files and links no longer open."),
            "The home page then shows the old path and a Register button.".to_owned(),
        ];
        let registers = first_run.registers_portable;
        let id = disable_id_if(FIRST_RUN_PORTABLE_REGISTERS, is_busy);
        write_first_run_toggle(ui, muted, id, &label, registers, &notes);
    });
}

fn write_question_card(
    ui: &mut Ui<&mut LayoutSolver>,
    title: &str,
    summary: &str,
    (button_id, button_label, variant): (u64, &str, Variant),
    options: impl FnOnce(&mut Ui<&mut LayoutSolver>),
) {
    let palette = ui.palette;
    let card = Style::new()
        .w(QUESTION_CARD_WIDTH)
        .expand_h()
        .pad(QUESTION_CARD_PADDING)
        .gap(QUESTION_GAP)
        .radius(CARD_RADIUS)
        .bg(palette.card)
        .border(palette.surface_hover, 1);
    ui.container(card, |ui| {
        ui.container(Style::new().gap(HEADER_GAP), |ui| {
            ui.text(Style::new().bold().font_size(HEADING_FONT_PX), title);
            ui.text(Style::new().wrap().font_size(QUESTION_TEXT_PX), summary);
        });
        options(ui);
        ui.element(Style::new().expand_h());
        ui.button(button_id, button_label, variant);
    });
}

fn write_first_run_toggle(
    ui: &mut Ui<&mut LayoutSolver>,
    note_style: Style,
    id: u64,
    label: &str,
    on: bool,
    notes: &[String],
) {
    ui.container(Style::new().gap(LABEL_GAP), |ui| {
        // The label sits outside the switch so it can be bold, and takes the press of the switch
        let row = Style::new()
            .row()
            .w(QUESTION_CARD_WIDTH - 2 * QUESTION_CARD_PADDING)
            .center_cross()
            .gap(CONTROL_GAP)
            .id(id)
            .takes_pointer();
        ui.container(row, |ui| {
            ui.toggle(id, "", on);
            ui.text(Style::new().wrap().expand_w().bold().font_size(QUESTION_TEXT_PX), label);
        });
        let note_style = note_style.pad_left(FIRST_RUN_NOTE_INDENT);
        for note in notes {
            ui.text(note_style, note.as_str());
        }
    });
}

fn write_held_data_dir(ui: &mut Ui<&mut LayoutSolver>, held: &HeldDataDir) {
    let write_path = |ui: &mut Ui<&mut LayoutSolver>, styles: QuestionStyles| {
        let path = held.data_dir.path.display();
        ui.text(styles.text.mono(), format_args!("{path}"));
    };
    let title = "Use this nak-data folder?";
    write_question(ui, HELD_DATA_DIR_BACKDROP, title, write_path, |ui, styles| {
        write_question_notes(ui, styles.text, format_hold_reasons(&held.signals));
        let warning = "A folder that someone else prepared can send your searches to their site, and can bring saved \
                       keys that you did not check.";
        ui.text(styles.text, warning);
        ui.container(Style::new().row().gap(QUESTION_GAP), |ui| {
            let button = (HELD_DATA_DIR_START_CLEAN, "Start clean", Variant::Secondary);
            let summary = "nak runs with the default settings and does not save changes.";
            write_question_card(ui, "Start clean", summary, button, |ui| {
                let notes = ["The folder stays as it is.", "nak asks again at the next start."];
                write_question_notes(ui, styles.muted, notes);
            });
            let button = (HELD_DATA_DIR_USE, "Use this folder", Variant::Primary);
            let summary = "nak uses the settings and the saved keys in this folder.";
            write_question_card(ui, "Use this folder", summary, button, |ui| {
                write_question_notes(ui, styles.muted, format_use_notes(&held.signals));
            });
        });
    });
}

fn format_hold_reasons(signals: &DataDirSignals) -> Vec<String> {
    let mut reasons = Vec::new();
    if let FolderOwner::OtherAccount(name) = &signals.owner {
        reasons.push(format!("It belongs to “{name}”, another account of this computer."));
    }
    if signals.has_mark_of_web {
        reasons.push("Its files came from a download.".to_owned());
    }
    match signals.place {
        Some(DownloadPlace::Downloads) => reasons.push("It is in your Downloads folder.".to_owned()),
        Some(DownloadPlace::Temporary) => reasons.push("It is in a temporary folder.".to_owned()),
        None => {}
    }
    reasons
}

fn format_use_notes(signals: &DataDirSignals) -> Vec<String> {
    if !signals.asks_at_every_start() {
        return vec!["nak removes the download mark from its files and does not ask again.".to_owned()];
    }
    let mut notes = Vec::new();
    if let FolderOwner::OtherAccount(name) = &signals.owner {
        notes.push(format!(
            "nak asks again at every start while the folder belongs to “{name}”."
        ));
    }
    let place = match signals.place {
        Some(DownloadPlace::Downloads) => Some("Downloads"),
        Some(DownloadPlace::Temporary) => Some("the temporary folder"),
        None => None,
    };
    if let Some(place) = place {
        notes.push(format!("nak asks again at every start while the folder is in {place}."));
        notes.push(format!(
            "Move {PROGRAM_NAME} and its nak-data folder out of {place} to end the question."
        ));
    }
    notes
}

fn write_home_header(ui: &mut Ui<&mut LayoutSolver>) {
    ui.container(Style::new().center_cross().gap(HEADER_GAP), |ui| {
        let name = Style::new()
            .bold()
            .cq_font_size(HOME_NAME_PX[0], HOME_NAME_PX[1])
            .cq_linear();
        ui.text(name, "NAK");
        let version = Style::new()
            .cq_font_size(HOME_SMALL_PX[0], HOME_SMALL_PX[1])
            .cq_linear();
        ui.text(version, format_args!("version {}", format_app_version()));
    });
    let welcome = (Style::new().wrap().max_w(HOME_TEXT_MAX_WIDTH))
        .cq_font_size(HOME_TEXT_PX[0], HOME_TEXT_PX[1])
        .cq_linear();
    ui.text(welcome, HOME_WELCOME);
}

// The cards share one column width and a narrow pane wraps them, three apps on the first line and two games on the next
fn write_home_apps(ui: &mut Ui<&mut LayoutSolver>) {
    let palette = ui.palette;
    let card = Style::new()
        .expand_w()
        .radius(CATALOG_ROW_RADIUS)
        .bg(palette.card)
        .border(palette.surface_hover, 1)
        .hover(Paint::new().bg(palette.surface_hover))
        .active(Paint::new().bg(palette.surface_active))
        .cq_pad(HOME_CARD_PAD[0], HOME_CARD_PAD[1])
        .cq_gap(HOME_CARD_GAP[0], HOME_CARD_GAP[1])
        .cq_linear();
    let title = Style::new()
        .bold()
        .text_color(palette.accent)
        .cq_font_size(HOME_CARD_TITLE_PX[0], HOME_CARD_TITLE_PX[1])
        .cq_linear();
    let description = (Style::new().wrap().expand_w())
        .cq_font_size(HOME_SMALL_PX[0], HOME_SMALL_PX[1])
        .cq_linear();
    let tag = Style::new()
        .pad_xy(HOME_TAG_PADDING_X, 0)
        .radius(HOME_TAG_RADIUS)
        .border(palette.border, 1)
        .font_size(DETAIL_FONT_PX);
    let chevron = (Style::new().text_color(palette.text_muted))
        .cq_font_size(HOME_CARD_TITLE_PX[0], HOME_CARD_TITLE_PX[1])
        .cq_linear();
    let head = Style::new().row().expand_w().center_cross().gap(CONTROL_GAP);
    let write_head = |ui: &mut Ui<&mut LayoutSolver>, name: &str, is_full_stack: bool| {
        ui.container(head, |ui| {
            ui.text(title, name);
            if is_full_stack {
                ui.text(tag, "full stack");
            }
            ui.element(Style::new().expand_w());
            ui.text(chevron, icon_text(icon::CHEVRON_RIGHT));
        });
    };
    let build_target = |slug: &'static str| (LABS_ORIGIN, slug, "?nak-key=", LABS_KEY);
    let grid = Style::new()
        .wrap_columns()
        .expand_w()
        .cq_gap(HOME_CARD_GAP[0], HOME_CARD_GAP[1])
        .cq_linear();
    let lines = Style::new()
        .expand_w()
        .cq_gap(HOME_CARD_GAP[0], HOME_CARD_GAP[1])
        .cq_linear();
    ui.container(lines, |ui| {
        ui.container(grid, |ui| {
            for app in &CURATED_APPS {
                let style = card.min_w(HOME_CARD_MIN_WIDTH).expand_h();
                let style = ui.with_link(id(app.slug), style, build_target(app.slug));
                ui.container(style, |ui| {
                    write_head(ui, app.title, app.is_full_stack);
                    ui.text(description, app.description);
                });
            }
        });
        ui.container(grid, |ui| {
            let game = card.min_w(HOME_GAME_MIN_WIDTH).expand_h();
            let doom = ui.with_link(id(DOOM_SLUG), game, build_target(DOOM_SLUG));
            ui.container(doom, |ui| {
                write_head(ui, "DOOM", false);
                ui.text(description, DOOM_DESCRIPTION);
                let license = Style::new().row().wrap().center_cross();
                ui.container(license, |ui| {
                    ui.text(Style::new(), "GPL-2.0 · ");
                    ui.link_to(id("home.doom_source"), Style::new(), "Source code", DOOM_SOURCE_URL);
                });
            });
            let mines = ui.with_link(id(MINES_SLUG), game, build_target(MINES_SLUG));
            ui.container(mines, |ui| {
                write_head(ui, "Mines", true);
                ui.text(description, MINES_DESCRIPTION);
            });
        });
    });
}
fn write_home_community(ui: &mut Ui<&mut LayoutSolver>) {
    let palette = ui.palette;
    let pill = Style::new()
        .row()
        .center_cross()
        .gap(CONTROL_GAP)
        .pad_xy(HOME_PILL_PADDING_X, HOME_PILL_PADDING_Y)
        .radius(CATALOG_ROW_RADIUS)
        .border(palette.surface_hover, 1)
        .hover(Paint::new().bg(palette.surface_hover))
        .active(Paint::new().bg(palette.surface_active));
    let label = (Style::new().text_color(palette.accent))
        .cq_font_size(HOME_SMALL_PX[0], HOME_SMALL_PX[1])
        .cq_linear();
    let line = Style::new().cq_font_size(HOME_TEXT_PX[0], HOME_TEXT_PX[1]).cq_linear();
    let pills = Style::new().row().wrap().center_main().gap(CONTROL_GAP);
    let block = Style::new()
        .center_cross()
        .cq_gap(HOME_CARD_GAP[0], HOME_CARD_GAP[1])
        .cq_linear();
    ui.container(block, |ui| {
        ui.text(line, "We can't wait to see what you build. Join us!");
        ui.container(pills, |ui| {
            for (mark, name, url) in COMMUNITY_LINKS {
                let style = ui.with_link(id(name), pill, url);
                ui.container(style, |ui| {
                    ui.text(label, mark);
                    ui.text(label, name);
                });
            }
        });
    });
}

fn write_home_hints(ui: &mut Ui<&mut LayoutSolver>) {
    let hint = (Style::new().italic().font_size(HOME_HINT_FONT_PX)).text_color(ui.palette.text_muted);
    ui.container(Style::new().center_cross().gap(LABEL_GAP), |ui| {
        ui.container(Style::new().row().wrap().center_main(), |ui| {
            let link = Style::new().italic().font_size(HOME_HINT_FONT_PX);
            ui.link(OPEN_KEYBOARD_SHORTCUTS, link, KEYBOARD_SHORTCUTS_TITLE);
            ui.text(hint, " are also in the menu at the top left");
        });
        ui.text(
            hint,
            "Drop a .nak file here or type its path (nak:// URL or filesystem path)",
        );
    });
}

fn build_shortcuts(ui: &mut Ui<&mut LayoutSolver>, settings: &SettingsState) {
    let palette = ui.palette;
    let track_pages = settings.values.scroll.track_pages;
    let cap = Style::new()
        .pad_xy(KEY_CAP_PADDING_X, KEY_CAP_PADDING_Y)
        .radius(KEY_CAP_RADIUS)
        .bg(palette.surface_hover);
    let key_style = Style::new().mono().bold().font_size(SHORTCUT_FONT_PX);
    let joiner_style = Style::new().mono().font_size(SHORTCUT_FONT_PX);
    let action_style = Style::new().wrap().expand_w().font_size(SHORTCUT_FONT_PX);
    let group_title = Style::new().bold().font_size(LABEL_FONT_PX).text_color(palette.accent);
    let inset = Style::new().expand_w().pad_xy(SETTING_PADDING_X, 0);
    let row = inset.pad_top(ROW_GAP).center_cross().gap(COLUMN_GAP);
    // One table holds every group, so each action starts past the widest key cap of the page.
    let write_groups = |ui: &mut Ui<&mut LayoutSolver>| {
        for (at, group) in SHORTCUT_GROUPS.iter().enumerate() {
            if at > 0 {
                write_separator(ui);
            }
            ui.container(inset.pad_top(SETTING_PADDING_Y), |ui| ui.text(group_title, group.title));
            for &(key, action) in group.shortcuts {
                let action = if key == TRACK_SHORTCUT && track_pages {
                    JUMP_TO_CLICKED_SPOT_LABEL
                } else {
                    action
                };
                ui.row(row, |ui| {
                    ui.container(Style::new(), |ui| {
                        ui.row(cap, |ui| {
                            for (part, is_key) in split_shortcut(key) {
                                ui.text(if is_key { key_style } else { joiner_style }, part);
                            }
                        });
                    });
                    ui.text(action_style, action);
                });
            }
            ui.element(Style::new().h(SETTING_PADDING_Y));
        }
    };
    write_page_column(ui, KEYBOARD_SHORTCUTS_TITLE, PAGE_COLUMN_MAX_WIDTH, |ui| {
        write_card(ui, |ui| ui.aligned_rows(Style::new().expand_w(), write_groups));
    });
}

// A `+` after a key, a `/` and ` or ` join two keys, and a `+` right after a joiner is the key `+` itself, as in `Ctrl++`
fn split_shortcut(shortcut: &str) -> Vec<(&str, bool)> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut at = 0;
    while at < shortcut.len() {
        let joiner = ["+", "/", " or "]
            .into_iter()
            .find(|joiner| shortcut[at..].starts_with(joiner));
        match joiner {
            Some(joiner) if at > start => {
                parts.push((&shortcut[start..at], true));
                parts.push((joiner, false));
                at += joiner.len();
                start = at;
            }
            _ => at += shortcut[at..].chars().next().map_or(1, char::len_utf8),
        }
    }
    if start < shortcut.len() {
        parts.push((&shortcut[start..], true));
    }
    parts
}

fn build_licenses(ui: &mut Ui<&mut LayoutSolver>) {
    let palette = ui.palette;
    let page = Style::new()
        .scroll_y()
        .pad(PAGE_PADDING)
        .gap(LICENSE_GAP)
        .bg(palette.surface);
    ui.container(page, |ui| {
        let heading = Style::new().font_size(HEADING_FONT_PX);
        let text = ui.style_text_muted().font_size(DETAIL_FONT_PX);
        ui.text(Style::new(), &format_source_line());
        ui.text(heading, "Inter");
        ui.text(text, INTER_LICENSE);
        ui.text(heading, "Cascadia Mono");
        ui.text(text, CASCADIA_LICENSE);
        ui.text(heading, "Crates");
        ui.text(text, read_third_party_licenses());
    });
}

fn read_third_party_licenses() -> &'static str {
    static TEXT: OnceLock<String> = OnceLock::new();
    TEXT.get_or_init(|| {
        decompress_to_vec_zlib(THIRD_PARTY_LICENSES)
            .ok()
            .and_then(|bytes| String::from_utf8(bytes).ok())
            .unwrap_or_default()
    })
}

fn build_settings(ui: &mut Ui<&mut LayoutSolver>, settings: &SettingsState) {
    let styles = SettingStyles::bake(ui);
    write_page_column(ui, "Settings", PAGE_COLUMN_MAX_WIDTH, |ui| {
        if let Some(banner) = settings.banner() {
            ui.banner(Tone::Warning, banner, |_| {});
        }
        write_theme_settings(ui, styles, settings);
        write_scroll_settings(ui, styles, settings);
        write_zoom_settings(ui, styles, settings);
        write_tab_settings(ui, styles, settings);
        write_guest_settings(ui, styles, settings);
        write_system_settings(ui, styles, settings);
        write_section(ui, KEYBOARD_SHORTCUTS_TITLE, |ui| {
            write_setting(ui, styles, "Every shortcut of nak, on a separate page", &[], |ui| {
                ui.button(OPEN_KEYBOARD_SHORTCUTS, "Open", Variant::Secondary);
            });
        });
    });
}

fn build_themes<'p>(ui: &mut Ui<'p, &mut LayoutSolver>, settings: &'p SettingsState) {
    let draft = settings.theme_draft.as_ref();
    let edited = settings.find_edited_draft();
    let theme: &'p Theme = edited.map_or(settings.theme(), |edited| &edited.theme);
    let picked = draft.map_or(0, |draft| draft.picked);
    let is_for_nak = edited.is_none_or(|edited| edited.is_for_nak);
    let typed = draft.and_then(|draft| draft.typed.as_deref());
    let colors = theme.list_colors();
    let low_contrasts = theme.find_low_contrasts();
    let lit_keys = match settings.draft_lit {
        Some(DraftLit::Part(part)) => DRAFT_PARTS.get(part).copied().unwrap_or_default(),
        _ => &[],
    };
    let row_count = if is_for_nak { THEME_SLOTS } else { PALETTE_SLOTS };
    let overwritten = settings.find_overwritten_theme();
    let content = |ui: &mut Ui<'p, &mut LayoutSolver>| {
        ui.container(Style::new().expand_w().gap(HEADING_GAP), |ui| {
            ui.text(Style::new().font_size(LABEL_FONT_PX), "Start from");
            ui.row(Style::new().wrap().expand_w().gap(CONTROL_GAP), |ui| {
                write_theme_cards(
                    ui,
                    &DRAFT_STARTS,
                    settings,
                    settings.draft_start_id(),
                    &settings.stored_drafts,
                );
            });
        });
        let modes = [
            (DRAFT_FOR_NAK, "Theme for nak", true),
            (DRAFT_FOR_APP, "Palette for an app", false),
        ];
        write_choices(
            ui,
            &modes.map(|(id, label, for_nak)| Choice {
                id,
                label,
                tooltip: None,
                is_selected: for_nak == is_for_nak,
            }),
        );
        ui.container(Style::new().expand_w().gap(CONTROL_GAP), |ui| {
            ui.row(Style::new().wrap().center_cross().expand_w().gap(CONTROL_GAP), |ui| {
                let copy_name;
                let name = match edited {
                    Some(edited) => edited.name.as_str(),
                    None => {
                        copy_name = settings.picked_theme().format_copy_name();
                        copy_name.as_str()
                    }
                };
                let field = ui.style_text_field(DRAFT_NAME).min_w(DRAFT_NAME_MIN_WIDTH);
                ui.host_text_field(field.max_w(DRAFT_COLUMN_WIDTH), name, MAX_NAME_BYTES as u32, "Name");
                let save = disable_id_if(DRAFT_SAVE, !settings.has_unsaved_colors());
                ui.button(save, "Save", Variant::Primary);
                if let Some(start) = overwritten {
                    ui.button(
                        DRAFT_OVERWRITE,
                        format_args!("Overwrite {}", start.name),
                        Variant::Secondary,
                    );
                }
                let copy = if is_for_nak { "Copy file text" } else { "Copy Rust code" };
                ui.button(DRAFT_COPY, copy, Variant::Secondary);
            });
            // The line keeps its height with no message, so a Save moves no row under it
            let message = draft.and_then(|draft| draft.message.as_ref());
            let is_refusal = message.is_some_and(|message| message.is_refusal);
            let color = if is_refusal {
                ui.palette.danger
            } else {
                ui.palette.text_muted
            };
            let line = Style::new()
                .expand_w()
                .tooltip_when_cut()
                .text_color(color)
                .id(DRAFT_MESSAGE);
            ui.text(
                line.min_h(DRAFT_MESSAGE_HEIGHT),
                message.map_or("", |message| &message.text),
            );
        });
        ui.row(Style::new().wrap().expand_w().gap(SETTING_COLUMN_GAP), |ui| {
            let list = Style::new()
                .expand_w()
                .gap(DRAFT_ROW_GAP)
                .id(DRAFT_LIST)
                .takes_pointer();
            ui.container(list.min_w(DRAFT_COLUMN_MIN_WIDTH).max_w(DRAFT_COLUMN_WIDTH), |ui| {
                for (slot, (key, rgba)) in colors.into_iter().take(row_count).enumerate() {
                    if slot == PALETTE_SLOTS {
                        ui.text(ui.style_text_muted().pad(DRAFT_ROW_PADDING), "Only nak");
                    }
                    let low = low_contrasts.iter().flatten().filter(|low| low.slot == slot);
                    let typed = typed.filter(|_| slot == picked);
                    let has_low_contrast = low.clone().next().is_some();
                    let is_lit = lit_keys.contains(&key);
                    write_draft_row(ui, slot, key, rgba, slot == picked, typed, has_low_contrast, is_lit);
                    low.for_each(|low| write_contrast_line(ui, low));
                }
            });
            let (picked_key, picked_rgba) = colors.get(picked).copied().unwrap_or_default();
            let picker = Style::new().expand_w().gap(CONTROL_GAP).sticky_y();
            ui.container(picker.min_w(DRAFT_COLUMN_MIN_WIDTH).max_w(DRAFT_COLUMN_WIDTH), |ui| {
                ui.text(Style::new().mono().expand_w().ellipsis(), picked_key);
                // The room of the alpha strip stays for an opaque color, so the pane holds its place at every pick
                let room = Style::new().expand_w().h(DRAFT_PICKER_HEIGHT).id(DRAFT_PICKER_ROOM);
                ui.container(room, |ui| {
                    // @INVARIANT A picker id per row, so the hue the Host keeps for a gray or a black belongs to its color.
                    // The surface takes three ids in a row, and `item_id` gives the next index the next id
                    let picker = item_id(DRAFT_PICKER_ID_NAME, picked as u32 * DRAFT_PICKER_PARTS);
                    ui.host_color_surface(picker, picked_rgba, !OPAQUE_KEYS.contains(&picked_key));
                });
            });
            let pane = Style::new().expand_w().gap(CONTROL_GAP).sticky_y();
            ui.container(pane, |ui| {
                let lit_key = match settings.draft_lit {
                    Some(DraftLit::Row(slot)) => colors.get(slot).map(|&(key, _)| key),
                    _ => None,
                };
                write_theme_preview(ui, theme, lit_key);
            });
        });
    };
    let replacing = draft.and_then(|draft| draft.replacing.as_ref());
    write_page_with_layers(ui, THEMES_TITLE, THEMES_PAGE_MAX_WIDTH, content, |ui| {
        if let Some(target) = replacing {
            write_replace_dialog(ui, target, settings);
        }
    });
}

fn write_replace_dialog(ui: &mut Ui<&mut LayoutSolver>, target: &SaveTarget, settings: &SettingsState) {
    let replaced = settings.find_theme(&target.id);
    let name = replaced.map_or(target.file_name.as_str(), |theme| theme.name);
    ui.modal(DRAFT_REPLACE_BACKDROP, DRAFT_REPLACE_WIDTH, |ui| {
        let question = Style::new().wrap().font_size(LABEL_FONT_PX);
        ui.text(question, format_args!("Do you want to overwrite the theme \"{name}\"?"));
        ui.row(Style::new().gap(CONTROL_GAP), |ui| {
            ui.button(DRAFT_REPLACE, "Overwrite", Variant::Primary);
            ui.button(DRAFT_REPLACE_CANCEL, "Cancel", Variant::Secondary);
        });
    });
}

fn build_updates(ui: &mut Ui<&mut LayoutSolver>, settings: &SettingsState) {
    let styles = SettingStyles::bake(ui);
    let update = &settings.update;
    write_page_column(ui, "Updates", PAGE_COLUMN_MAX_WIDTH, |ui| {
        write_update_status(ui, update);
        if let Some(changelog) = &update.changelog {
            write_release_notes(ui, changelog, ReleaseVersion::parse(APP_VERSION));
        }
        write_section(ui, "Settings", |ui| {
            let notes = ["nak contacts GitHub once a day and notifies you when one is available"];
            write_setting(ui, styles, "Check for updates every day", &notes, |ui| {
                ui.toggle(CHECK_UPDATES_TOGGLE, "", settings.values.checks_updates);
            });
        });
        write_titled_block(ui, "History", |ui| match read_history() {
            "" => {
                let line = Style::new().wrap().pad_xy(HEADING_INDENT, 0);
                ui.text(line, "Release history is not included in this build");
            }
            history => write_release_page(ui, history, read_history_page()),
        });
    });
}

// The title says up to date only after a check that passed with no error since, and the line of the running version
// and the last check stays under every card
fn write_update_status(ui: &mut Ui<&mut LayoutSolver>, update: &UpdateStatus) {
    let palette = ui.palette;
    let checked = match update.last_checked_secs.map(format_utc_date) {
        Some(date) => format!("Running nak {APP_VERSION}. Last checked on {date}"),
        None => format!("Running nak {APP_VERSION}. Not checked yet"),
    };
    let is_known_current = update.last_checked_secs.is_some() && update.error.is_none() && !update.is_checking;
    let (title, note, note_color) = match &update.card {
        UpdateCard::Current if is_known_current => (format!("nak {APP_VERSION} is up to date"), None, palette.text),
        UpdateCard::Current => (format!("nak {APP_VERSION}"), None, palette.text),
        UpdateCard::Available { version, .. } => {
            let (install_note, color) = match &update.install {
                InstallActivity::Held => (Some("Another nak window is installing this update"), palette.text),
                InstallActivity::Failed(error) => (Some(error.as_str()), palette.danger),
                InstallActivity::Idle | InstallActivity::Running => (None, palette.text),
            };
            (format!("nak {version} is available"), install_note, color)
        }
        UpdateCard::Installed { version } => (
            format!("nak {version} is installed"),
            Some(INSTALLED_NOTE),
            palette.text,
        ),
        UpdateCard::UnknownSigner => (
            "Cannot verify the latest release".to_owned(),
            Some("Check the releases page on GitHub"),
            palette.text,
        ),
    };
    let line = Style::new().row().center_cross().expand_w().gap(SETTING_COLUMN_GAP);
    ui.container(line, |ui| {
        let icon_color = if update.has_dot() {
            palette.accent
        } else {
            palette.text_muted
        };
        ui.text(
            Style::new().font_size(STATUS_ICON_PX).text_color(icon_color),
            UPDATE_ICON_TEXT,
        );
        ui.container(Style::new().expand_w().gap(LABEL_GAP), |ui| {
            ui.text(Style::new().wrap().font_size(HEADING_FONT_PX), title.as_str());
            ui.text(Style::new().wrap(), checked.as_str());
            if let Some(note) = note {
                ui.text(Style::new().wrap().text_color(note_color), note);
            }
            if let Some(error) = &update.error {
                ui.text(Style::new().wrap().text_color(palette.danger), error.as_str());
            }
        });
        let buttons = Style::new().row().wrap().center_cross().gap(CONTROL_GAP);
        ui.container(buttons, |ui| {
            if update.offers_install() {
                let label = format_install_label(update.install == InstallActivity::Running);
                let id = disable_id_if(INSTALL_UPDATE, !update.can_start_install());
                ui.button(id, label, Variant::Primary);
            }
            if matches!(update.card, UpdateCard::Installed { .. }) {
                ui.button(RESTART, "Restart", Variant::Primary);
            }
            if let Some(release_page) = update.format_release_page() {
                let style = ui.style_button(OPEN_RELEASE_PAGE, Variant::Secondary);
                let style = ui.with_link(OPEN_RELEASE_PAGE, style, &release_page);
                ui.text(style, "Open on GitHub");
            }
            let label = if update.is_checking {
                "Checking..."
            } else {
                "Check for updates"
            };
            write_button(ui, CHECK_FOR_UPDATES, label, update.can_check());
        });
    });
}

// A changelog of the manifest holds every release, so the releases at or below `above` are left out.
fn write_release_notes(ui: &mut Ui<&mut LayoutSolver>, changelog: &str, above: Option<ReleaseVersion>) {
    let shown = slice_releases_above(changelog, above);
    if shown.is_empty() {
        return;
    }
    let page = Page::parse(shown, "/");
    write_release_page(ui, shown, &page);
}

fn write_release_page(ui: &mut Ui<&mut LayoutSolver>, source: &str, page: &Page) {
    let column = Style::new()
        .expand_w()
        .gap(SECTION_GAP / 2)
        .pad_xy(SETTING_PADDING_X, SETTING_PADDING_Y);
    ui.container(column, |ui| {
        PageElements::new(ui, page, source, &EMPTY_TOGGLES)
            .without_pictures()
            .show(ui);
    });
}

fn read_history_page() -> &'static Page {
    static HISTORY_PAGE: OnceLock<Page> = OnceLock::new();
    HISTORY_PAGE.get_or_init(|| Page::parse(read_history(), "/"))
}

fn slice_releases_above(changelog: &str, above: Option<ReleaseVersion>) -> &str {
    let Some(above) = above else {
        return changelog;
    };
    let mut fence = None;
    let mut offset = 0;
    for line in changelog.split_inclusive('\n') {
        let stripped = line.trim_end_matches(['\r', '\n']);
        if !update_fence(&mut fence, stripped)
            && fence.is_none()
            && let Some((version, _)) = parse_release_heading(stripped)
            && version <= above
        {
            return changelog[..offset].trim_end();
        }
        offset += line.len();
    }
    changelog
}

fn format_install_label(is_installing: bool) -> &'static str {
    if is_installing { "Installing..." } else { "Install" }
}

fn write_page_column<'p>(
    ui: &mut Ui<'p, &mut LayoutSolver>,
    title: &str,
    max_w: u16,
    content: impl FnOnce(&mut Ui<'p, &mut LayoutSolver>),
) {
    write_page_with_layers(ui, title, max_w, content, |_| {});
}

// `layers` writes the top layers of the page under the page box, so a modal backdrop covers the whole View
fn write_page_with_layers<'p>(
    ui: &mut Ui<'p, &mut LayoutSolver>,
    title: &str,
    max_w: u16,
    content: impl FnOnce(&mut Ui<'p, &mut LayoutSolver>),
    layers: impl FnOnce(&mut Ui<'p, &mut LayoutSolver>),
) {
    let palette = ui.palette;
    let page = Style::new()
        .scroll_y()
        .center_cross()
        .pad_xy(PAGE_PADDING, PAGE_PADDING_Y)
        .bg(palette.surface);
    let column = Style::new().expand_w().gap(SECTION_GAP).max_w(max_w);
    ui.container(page, |ui| {
        ui.container(column, |ui| {
            ui.text(Style::new().font_size(TITLE_FONT_PX), title);
            content(ui);
        });
        layers(ui);
    });
}

fn write_theme_settings(ui: &mut Ui<&mut LayoutSolver>, styles: SettingStyles, settings: &SettingsState) {
    write_section(ui, "Appearance", |ui| {
        write_setting(ui, styles, "Theme", &["Colors for nak and its built-in pages"], |ui| {
            // The cards get a row with no centering, so the taller Gray card keeps its top in line with the others
            ui.row(Style::new().wrap().gap(CONTROL_GAP), |ui| {
                write_theme_cards(ui, &SETTINGS_CARDS, settings, settings.picked_theme().id, &[]);
            });
            let refusal_style = Style::new().wrap().expand_w().text_color(ui.palette.danger);
            for refusal in &settings.refused_themes {
                ui.text(refusal_style, refusal.as_str());
            }
            let warning_style = Style::new().wrap().expand_w().text_color(ui.palette.warning);
            for line in &settings.low_contrasts {
                ui.text(warning_style, line.as_str());
            }
        });
        write_separator(ui);
        write_app_theme_setting(ui, styles, settings);
        write_separator(ui);
        write_setting(
            ui,
            styles,
            "Theme editor",
            &["Colors of a theme or of a palette for an app"],
            |ui| {
                ui.button(OPEN_THEME_EDITOR, "Open", Variant::Secondary);
            },
        );
    });
}

fn write_app_theme_setting(ui: &mut Ui<&mut LayoutSolver>, styles: SettingStyles, settings: &SettingsState) {
    let app_theme = settings.values.app_theme;
    let is_picked = matches!(app_theme, AppTheme::Picked(_));
    let label = "Theme for apps";
    let notes = [
        "Shows apps in the colors of a theme",
        "Right-click an app to keep its colors",
    ];
    let column = Style::new().expand_w().gap(SETTING_COLUMN_GAP);
    ui.container(styles.row.id(id(label)), |ui| {
        ui.container(column, |ui| {
            write_setting_line(ui, styles, label.into(), &notes, |ui| {
                write_choices(
                    ui,
                    &[
                        Choice {
                            id: APP_THEME_OFF,
                            label: "Off",
                            tooltip: Some("Each app uses its author's colors"),
                            is_selected: app_theme == AppTheme::Off,
                        },
                        Choice {
                            id: APP_THEME_SAME_AS_NAK,
                            label: "Same as nak",
                            tooltip: Some("Apps follow the theme of nak"),
                            is_selected: app_theme == AppTheme::SameAsNak,
                        },
                        Choice {
                            id: APP_THEME_ANOTHER,
                            label: "Another theme",
                            tooltip: Some("Apps use the theme you pick"),
                            is_selected: is_picked,
                        },
                    ],
                );
            });
            if is_picked {
                ui.row(Style::new().wrap().gap(CONTROL_GAP), |ui| {
                    write_theme_cards(ui, &APP_THEME_CARDS, settings, find_app_card_id(&settings.values), &[]);
                });
            }
            if settings.kept_apps.is_empty() {
                return;
            }
            ui.container(Style::new().col().expand_w().gap(CONTROL_GAP), |ui| {
                ui.text(Style::new().wrap().expand_w(), "Apps keeping their colors");
                for (at, app) in (0..).zip(&settings.kept_apps) {
                    ui.row(Style::new().expand_w().center_cross().gap(CONTROL_GAP), |ui| {
                        ui.text(Style::new().expand_w().ellipsis(), app.name.as_str());
                        ui.button(item_id(REMOVE_KEPT_APP_ID_NAME, at), "Remove", Variant::Secondary);
                    });
                }
            });
        });
    });
}

// Selected theme card id for the app theme row, or empty when no card is selected.
fn find_app_card_id(values: &Settings) -> &'static str {
    match values.app_theme {
        AppTheme::Picked(theme) => theme.id,
        AppTheme::Off | AppTheme::SameAsNak => "",
    }
}

// A card shows the page, the panel, the button, the link and the text of its theme, with the ring on the card of
// `picked_id`. The Gray card stands for Gray or the variation `picked_id` names, and has a dot for each of the four.
// A draft of `drafts` has its card after the card of the theme it started from, and takes the ring from that card
fn write_theme_cards(
    ui: &mut Ui<&mut LayoutSolver>,
    ids: &ThemeCardIds,
    settings: &SettingsState,
    picked_id: &str,
    drafts: &[StoredDraft],
) {
    let palette = ui.palette;
    let has_picked_draft = !drafts.is_empty() && settings.shows_stored_draft();
    for (card, theme) in (0..).zip(settings.list_theme_cards()) {
        let has_dots = ptr::eq(theme, &GRAYS[0]);
        let shown = find_card_theme(theme, picked_id);
        let is_picked = shown.id == picked_id && !has_picked_draft;
        let style = (style_theme_card(ui, item_id(ids.card, card), is_picked))
            .w(THEME_CARD_WIDTH)
            .h(if has_dots { GRAY_CARD_HEIGHT } else { THEME_CARD_HEIGHT });
        ui.container(style, |ui| {
            ui.text(Style::new().ellipsis(), shown.name);
            write_theme_swatches(ui, &shown.palette);
            if !has_dots {
                return;
            }
            ui.row(Style::new().gap(GRAY_DOT_GAP), |ui| {
                for (dot, gray) in (0..).zip(&GRAYS) {
                    let is_picked = gray.id == picked_id;
                    // Each dot has a cell of one size, so a pick moves no dot. The cell of the picked dot is a ring with a
                    // gap around a smaller fill, since under a variation the accent of the page is the color of its dot
                    let cell = (ui.style_button(item_id(ids.dot, dot), Variant::Ghost))
                        .w(GRAY_DOT_CELL)
                        .h(GRAY_DOT_CELL)
                        .pad(0)
                        .radius(GRAY_DOT_CELL / 2)
                        .border(palette.accent, if is_picked { THEME_CARD_BORDER } else { 0 })
                        .selected(is_picked);
                    let size = if is_picked { GRAY_DOT_PICKED_SIZE } else { GRAY_DOT_SIZE };
                    ui.container(cell, |ui| {
                        let fill = Style::new().w(size).h(size).radius(size / 2).bg(gray.palette.primary);
                        // The card around the dots has the hover fill of the cell, so the dot under the pointer shows it
                        let hover = Paint::new().border(palette.text, 1);
                        ui.element(fill.border(palette.border, 1).hover(hover));
                    });
                }
            });
        });
        for (place, stored) in (0..).zip(drafts) {
            let start = find_card_theme(theme, stored.start_id);
            if start.id != stored.start_id {
                continue;
            }
            let card = item_id(DRAFT_CARD_ID_NAME, place);
            let is_picked = has_picked_draft && start.id == picked_id;
            let style = style_theme_card(ui, card, is_picked).min_w(THEME_CARD_WIDTH);
            ui.container(style.h(THEME_CARD_HEIGHT), |ui| {
                ui.row(Style::new().center_cross().gap(CONTROL_GAP), |ui| {
                    ui.text(Style::new(), format_args!("{} \u{b7} Draft *", start.name));
                    let delete = (ui.style_button(item_id(DRAFT_DELETE_ID_NAME, place), Variant::Ghost))
                        .w(DRAFT_DELETE_SIZE)
                        .h(DRAFT_DELETE_SIZE)
                        .pad(0)
                        .font_size(STEP_FONT_PX);
                    ui.text(delete, icon_text(icon::CLOSE));
                    ui.tooltip("Delete draft");
                });
                write_theme_swatches(ui, &stored.theme.palette);
            });
        }
    }
}

fn style_theme_card(ui: &mut Ui<&mut LayoutSolver>, id: u64, is_picked: bool) -> Style {
    let palette = ui.palette;
    let border = if is_picked { palette.accent } else { palette.border };
    (ui.style_button(id, Variant::Secondary))
        .col()
        .pad(THEME_CARD_PADDING)
        .gap(CONTROL_GAP)
        .border(border, THEME_CARD_BORDER)
        .selected(is_picked)
}

fn write_theme_swatches(ui: &mut Ui<&mut LayoutSolver>, shown: &Palette) {
    let border = ui.palette.border;
    ui.row(Style::new().gap(THEME_SWATCH_GAP), |ui| {
        for color in [shown.bg, shown.card, shown.primary, shown.accent, shown.text] {
            let swatch = Style::new()
                .w(THEME_SWATCH_SIZE)
                .h(THEME_SWATCH_SIZE)
                .radius(THEME_SWATCH_RADIUS);
            ui.element(swatch.bg(color).border(border, 1));
        }
    });
}

// The theme the card of `theme` stands for
fn find_card_theme(theme: &'static Theme, picked_id: &str) -> &'static Theme {
    let variation = GRAYS.iter().find(|gray| gray.id == picked_id);
    (variation.filter(|_| ptr::eq(theme, &GRAYS[0]))).unwrap_or(theme)
}

// The theme a click on the card or the dot `id` of a page picks
fn find_clicked_theme(
    id: u64,
    ids: &ThemeCardIds,
    settings: &SettingsState,
    picked_id: &str,
) -> Option<&'static Theme> {
    if let Some(dot) = item_index(id, ids.dot) {
        return GRAYS.get(dot as usize);
    }
    let theme = (settings.list_theme_cards()).nth(item_index(id, ids.card)? as usize)?;
    Some(find_card_theme(theme, picked_id))
}

fn find_draft_action(id: u64, settings: &SettingsState) -> Option<SettingsAction> {
    let draft = settings.theme_draft.as_ref();
    let is_for_nak = (settings.find_edited_draft()).is_none_or(|edited| edited.is_for_nak);
    let is_replacing = draft.is_some_and(|draft| draft.replacing.is_some());
    let find_stored_draft = |id_name: &str| settings.stored_drafts.get(item_index(id, id_name)? as usize);
    if let Some(stored) = find_stored_draft(DRAFT_DELETE_ID_NAME) {
        return Some(SettingsAction::DeleteDraft(stored.start_id));
    }
    if let Some(stored) = find_stored_draft(DRAFT_CARD_ID_NAME) {
        return Some(SettingsAction::OpenDraft(stored.start_id));
    }
    if let Some(slot) = item_index(id, DRAFT_ROW_ID_NAME) {
        let slot = slot as usize;
        return (slot != draft.map_or(0, |draft| draft.picked)).then_some(SettingsAction::PickDraftColor(slot));
    }
    if let Some(start) = find_clicked_theme(id, &DRAFT_STARTS, settings, settings.draft_start_id()) {
        return Some(SettingsAction::StartDraft(start));
    }
    match id {
        DRAFT_FOR_NAK => (!is_for_nak).then_some(SettingsAction::SetDraftForNak(true)),
        DRAFT_FOR_APP => is_for_nak.then_some(SettingsAction::SetDraftForNak(false)),
        DRAFT_SAVE => settings.has_unsaved_colors().then_some(SettingsAction::SaveDraft),
        DRAFT_OVERWRITE => settings
            .find_overwritten_theme()
            .map(|_| SettingsAction::OverwriteDraft),
        DRAFT_REPLACE => is_replacing.then_some(SettingsAction::ConfirmReplace),
        DRAFT_REPLACE_BACKDROP | DRAFT_REPLACE_CANCEL => is_replacing.then_some(SettingsAction::CancelReplace),
        DRAFT_COPY => Some(SettingsAction::CopyDraft),
        _ => None,
    }
}

fn write_draft_row(
    ui: &mut Ui<&mut LayoutSolver>,
    slot: usize,
    key: &str,
    rgba: u32,
    is_picked: bool,
    typed: Option<&str>,
    has_low_contrast: bool,
    is_lit: bool,
) {
    let palette = ui.palette;
    let border = match (has_low_contrast, is_picked) {
        (true, _) => palette.warning,
        (false, true) => palette.accent,
        (false, false) => 0,
    };
    let row = Style::new()
        .row()
        .center_cross()
        .expand_w()
        .gap(CONTROL_GAP)
        .pad(DRAFT_ROW_PADDING)
        .radius(DRAFT_ROW_RADIUS)
        .border(border, THEME_CARD_BORDER)
        .bg(if is_lit { palette.surface_hover } else { 0 })
        .id(item_id(DRAFT_ROW_ID_NAME, slot as u32))
        .takes_pointer()
        .selected(is_picked);
    ui.container(row, |ui| {
        ui.text(Style::new().mono().expand_w().ellipsis(), key);
        write_info_icon(ui, item_id(DRAFT_INFO_ID_NAME, slot as u32), COLOR_NOTES[slot]);
        let swatch = Style::new()
            .w(DRAFT_SWATCH_SIZE)
            .h(DRAFT_SWATCH_SIZE)
            .radius(THEME_SWATCH_RADIUS)
            .id(item_id(DRAFT_SWATCH_ID_NAME, slot as u32));
        ui.element(swatch.bg(rgba).border(palette.border, 1));
        let color = format_color(rgba);
        let is_wrong = typed.is_some_and(|text| parse_typed_color(key, text).is_none());
        let field = (ui.style_text_field(item_id(DRAFT_FIELD_ID_NAME, slot as u32)))
            .w(DRAFT_FIELD_WIDTH)
            .mono()
            .selects_on_focus()
            .border(if is_wrong { palette.danger } else { palette.border }, 1);
        ui.host_text_field(
            field.max_w(DRAFT_FIELD_WIDTH),
            typed.unwrap_or(&color),
            DRAFT_FIELD_CAPACITY,
            "",
        );
    });
}

// The line under the row of a color of the editor, for one color under it
fn write_contrast_line(ui: &mut Ui<&mut LayoutSolver>, low: &LowContrast) {
    let style = Style::new()
        .wrap()
        .expand_w()
        .pad_xy(DRAFT_ROW_PADDING, 0)
        .text_color(ui.palette.warning);
    let LowContrast { on, ratio, least, .. } = *low;
    match low.is_refused {
        true => ui.text(
            style,
            format_args!("Contrast on {on} is {ratio:.2}:1. Save requires at least {MIN_TEXT_CONTRAST}:1"),
        ),
        false => ui.text(style, format_args!("Contrast on {on} is {ratio:.2}:1, below {least}:1")),
    }
}

// @INVARIANT The pane draws with the palette of the theme under edit and gives the page its palette back, so the rest
// of the page keeps the theme of nak. Its ids have no action, so a click in it changes no state. `lit_key` is the color
// of the row under the pointer, and each part that draws with it gets a ring
fn write_theme_preview<'p>(ui: &mut Ui<'p, &mut LayoutSolver>, theme: &'p Theme, lit_key: Option<&str>) {
    let page_palette = ui.palette;
    let palette = &theme.palette;
    ui.palette = palette;
    let pick_ring = |part: usize| {
        let is_lit = lit_key.is_some_and(|key| DRAFT_PARTS[part].contains(&key));
        if is_lit { page_palette.accent } else { 0 }
    };
    // The ring has its width while it is off too, so a part under it keeps its place
    let style_item = |part: usize| {
        Style::new()
            .gap(ROW_GAP)
            .pad(DRAFT_ROW_PADDING)
            .radius(DRAFT_ROW_RADIUS)
            .border(pick_ring(part), THEME_CARD_BORDER)
            .id(item_id(DRAFT_PART_ID_NAME, part as u32))
            .takes_pointer()
    };
    let style_part = |part: usize| style_item(part).expand_w();
    let pane_ring = match pick_ring(DRAFT_PANE_PART) {
        0 => page_palette.surface_hover,
        ring => ring,
    };
    let pane = Style::new()
        .expand_w()
        .pad(ROW_GAP)
        .radius(CARD_RADIUS)
        .bg(palette.bg)
        .border(pane_ring, THEME_CARD_BORDER)
        .id(DRAFT_PANE)
        .takes_pointer();
    ui.container(pane, |ui| {
        let bar = Style::new()
            .row()
            .expand_w()
            .gap(KEY_LINE_GAP)
            .pad(KEY_LINE_GAP)
            .bg(theme.bar);
        ui.container(style_part(0), |ui| {
            ui.container(bar.wrap().id(DRAFT_PANE_TABS), |ui| {
                ui.container(style_item(1), |ui| {
                    let close = item_id(DRAFT_PANE_ID_NAME, 1);
                    ui.tab(
                        DRAFT_PANE_ACTIVE_TAB,
                        close,
                        "Active tab",
                        DRAFT_TAB_WIDTH,
                        Some(theme.active_tab),
                        None,
                    );
                });
                ui.container(style_item(2), |ui| {
                    let close = item_id(DRAFT_PANE_ID_NAME, 3);
                    ui.tab(DRAFT_PANE_OTHER_TAB, close, "Other tab", DRAFT_TAB_WIDTH, None, None);
                });
            });
        });
        ui.container(style_part(3), |ui| {
            ui.container(bar, |ui| {
                let address = Style::new()
                    .expand_w()
                    .pad_xy(ROW_GAP, KEY_LINE_GAP)
                    .radius(DRAFT_ROW_RADIUS)
                    .bg(theme.address_field);
                ui.text(address, "nak://example.org");
            });
        });
        for (part, (tone, label)) in (4..).zip(DRAFT_PANE_TONES) {
            ui.container(style_part(part), |ui| ui.banner(tone, label, |_| {}));
        }
        let title = Style::new().font_size(HEADING_FONT_PX).text_color(palette.accent);
        ui.container(style_part(8), |ui| ui.text(title, "Title"));
        ui.container(style_part(9), |ui| ui.text(Style::new(), "Text of a page"));
        ui.container(style_part(10), |ui| ui.text(ui.style_text_muted(), "Muted text"));
        ui.container(style_part(11), |ui| ui.link(DRAFT_PANE_LINK, Style::new(), "Link"));
        ui.row(Style::new().wrap().center_cross(), |ui| {
            let buttons = [
                ("Primary", Variant::Primary),
                ("Secondary", Variant::Secondary),
                ("Ghost", Variant::Ghost),
            ];
            for (part, (label, variant)) in (12..).zip(buttons) {
                let id = item_id(DRAFT_PANE_ID_NAME, part as u32 - 7);
                ui.container(style_item(part), |ui| ui.button(id, label, variant));
            }
        });
        ui.row(Style::new().wrap().center_cross(), |ui| {
            ui.container(style_item(15), |ui| {
                ui.toggle(item_id(DRAFT_PANE_ID_NAME, 8), "On", true)
            });
            ui.container(style_item(16), |ui| {
                ui.toggle(item_id(DRAFT_PANE_ID_NAME, 9), "Off", false)
            });
            ui.container(style_item(17), |ui| {
                ui.checkbox(item_id(DRAFT_PANE_ID_NAME, 10), "Checked", true)
            });
        });
        ui.container(style_part(18), |ui| {
            ui.text(ui.style_text_field(0).max_w(DRAFT_COLUMN_WIDTH), "Text field");
        });
        ui.row(Style::new().wrap().center_cross(), |ui| {
            for (part, (tone, label)) in (19..).zip(DRAFT_PANE_TONES) {
                ui.container(style_item(part), |ui| ui.badge(label, tone));
            }
        });
        ui.container(style_part(23), |ui| {
            ui.progress_bar(DRAFT_PROGRESS_PERMILLE, Tone::Info)
        });
        ui.container(style_part(24), |ui| {
            let card = ui.style_panel().expand_w().pad(DRAFT_CARD_PADDING).gap(ROW_GAP);
            ui.container(card, |ui| {
                ui.container(style_part(25), |ui| ui.text(Style::new(), "Card"));
                ui.separator();
                ui.container(style_part(26), |ui| {
                    ui.text(ui.style_text_muted(), "A line under a separator")
                });
            });
        });
        ui.row(Style::new().wrap().center_cross(), |ui| {
            let selected = Style::new().pad_xy(KEY_LINE_GAP, KEY_DOT_GAP).bg(theme.selection);
            ui.container(style_item(27), |ui| ui.text(selected, "Selected text"));
            let ring = Style::new()
                .pad_xy(DRAFT_CARD_PADDING, KEY_LINE_GAP)
                .radius(CARD_RADIUS)
                .border(theme.focus_ring, THEME_CARD_BORDER);
            ui.container(style_item(28), |ui| {
                ui.container(ring, |ui| ui.text(Style::new(), "Focus ring"));
            });
        });
        ui.row(Style::new().wrap(), |ui| {
            let states = [
                ("Rest", palette.primary, 0),
                ("Hovered", palette.primary_hover, palette.surface_hover),
                ("Pressed", palette.primary_active, palette.surface_active),
            ];
            for (part, (label, primary, row)) in (29..).zip(states) {
                ui.container(style_item(part).w(DRAFT_STATE_WIDTH).gap(CONTROL_GAP), |ui| {
                    ui.text(ui.style_text_muted(), label);
                    let button = ui.style_button(0, Variant::Primary).bg(primary);
                    ui.text(button, "Button");
                    let track = Style::new()
                        .w(TOGGLE_WIDTH)
                        .h(TOGGLE_HEIGHT)
                        .pad((TOGGLE_HEIGHT - TOGGLE_KNOB_SIZE) / 2)
                        .radius(TOGGLE_HEIGHT / 2)
                        .bg(primary);
                    ui.container(track, |ui| {
                        let knob = Style::new()
                            .overlay()
                            .anchor_center_y()
                            .anchor_right()
                            .w(TOGGLE_KNOB_SIZE)
                            .h(TOGGLE_KNOB_SIZE)
                            .radius(TOGGLE_KNOB_SIZE / 2);
                        ui.element(knob.bg(palette.on_primary));
                    });
                    let list_row = Style::new()
                        .expand_w()
                        .pad_xy(ROW_GAP, KEY_LINE_GAP)
                        .radius(DRAFT_ROW_RADIUS);
                    ui.text(list_row.bg(row), "List row");
                });
            }
        });
    });
    ui.palette = page_palette;
}

fn write_scroll_settings(ui: &mut Ui<&mut LayoutSolver>, styles: SettingStyles, settings: &SettingsState) {
    let scroll = settings.values.scroll;
    write_section(ui, "Scroll", |ui| {
        write_setting(ui, styles, "Smooth scrolling", &[], |ui| {
            ui.toggle(SMOOTH_SCROLL_TOGGLE, "", scroll.is_smooth);
        });
        write_separator(ui);
        let speed_note = "How far a page moves with each step of the mouse wheel";
        write_setting(ui, styles, "Scroll speed", &[speed_note], |ui| {
            write_wheel_step(ui, scroll.wheel_step);
        });
        write_separator(ui);
        let page = scroll.track_pages;
        let track_notes = ["For clicks above or below the handle", "Shift+click does the opposite"];
        write_setting(ui, styles, "Click on the scrollbar", &track_notes, |ui| {
            write_choices(
                ui,
                &[
                    Choice {
                        id: JUMP_TO_CLICKED_SPOT,
                        label: "Jump to the spot",
                        tooltip: Some("The page goes straight to where you clicked"),
                        is_selected: !page,
                    },
                    Choice {
                        id: SCROLL_BY_PAGE,
                        label: "Move one page",
                        tooltip: Some("The page moves one screen toward your click"),
                        is_selected: page,
                    },
                ],
            );
        });
    });
}

fn write_zoom_settings(ui: &mut Ui<&mut LayoutSolver>, styles: SettingStyles, settings: &SettingsState) {
    let values = &settings.values;
    let [page_zoom_pct, ui_zoom_pct] = match settings.dragged_zoom {
        Some(SettingsAction::SetDefaultZoom(zoom_pct)) => [zoom_pct, values.ui_zoom_pct],
        Some(SettingsAction::SetUiZoom(zoom_pct)) => [values.default_zoom_pct, zoom_pct],
        _ => [values.default_zoom_pct, values.ui_zoom_pct],
    };
    write_section(ui, "Zoom", |ui| {
        let page_notes = ["Pages open at this zoom", "A page zoomed with Ctrl keeps its zoom"];
        write_zoom_setting(ui, styles, "Page zoom", &page_notes, DEFAULT_ZOOM_SLIDER, page_zoom_pct);
        write_separator(ui);
        let interface_note = "Scales the bar, the tabs, the menus and DevTools";
        write_zoom_setting(
            ui,
            styles,
            "Interface zoom",
            &[interface_note],
            UI_ZOOM_SLIDER,
            ui_zoom_pct,
        );
        write_separator(ui);
        let wheel_label = "Zoom with Ctrl and the mouse wheel";
        let wheel_note = "Ctrl with + and - always zooms the page";
        write_setting(ui, styles, wheel_label, &[wheel_note], |ui| {
            ui.toggle(WHEEL_ZOOM_TOGGLE, "", values.zooms_with_wheel);
        });
    });
}

fn write_tab_settings(ui: &mut Ui<&mut LayoutSolver>, styles: SettingStyles, settings: &SettingsState) {
    let values = &settings.values;
    write_section(ui, "Tabs and views", |ui| {
        let close = values.close_last_view;
        let close_notes = ["The first Ctrl+W shows Home", "The second closes the tab"];
        let close_label = "Show Home before Ctrl+W closes a tab";
        write_setting(ui, styles, close_label, &close_notes, |ui| {
            write_choices(
                ui,
                &[
                    Choice {
                        id: SHOW_HOME_ON_LAST_TAB,
                        label: "Last tab",
                        tooltip: Some("Only on the last tab, so nak stays open"),
                        is_selected: close == CloseLastView::HomeOnLastTab,
                    },
                    Choice {
                        id: SHOW_HOME_ON_EVERY_TAB,
                        label: "Every tab",
                        tooltip: Some("On every tab"),
                        is_selected: close == CloseLastView::HomeOnEveryTab,
                    },
                    Choice {
                        id: NEVER_SHOW_HOME,
                        label: "Never",
                        tooltip: Some("Ctrl+W closes the tab at once, and the last tab closes nak"),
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
                        tooltip: None,
                        is_selected: !always,
                    },
                    Choice {
                        id: ALWAYS_SHOW_ADDRESS_BAR,
                        label: "Always shown",
                        tooltip: None,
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
            [ui.palette.text_muted; 3]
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

fn write_guest_settings(ui: &mut Ui<&mut LayoutSolver>, styles: SettingStyles, settings: &SettingsState) {
    let on_load = settings.values.fetches_symbols_on_load;
    write_section(ui, "Guests", |ui| {
        let symbols_note = "Shows the name of the function where an app crashed";
        let symbols_label = "Download debug symbols of apps";
        write_setting(ui, styles, symbols_label, &[symbols_note], |ui| {
            write_choices(
                ui,
                &[
                    Choice {
                        id: FETCH_SYMBOLS_ON_FAULT,
                        label: "After a crash",
                        tooltip: Some("Downloads them only when an app crashes"),
                        is_selected: !on_load,
                    },
                    Choice {
                        id: FETCH_SYMBOLS_ON_LOAD,
                        label: "With every load",
                        tooltip: Some("Downloads them each time an app opens"),
                        is_selected: on_load,
                    },
                ],
            );
        });
        write_separator(ui);
        let memory_label = "Memory for pictures";
        let memory_notes = [
            "Shared by all tabs",
            "Above this limit, older pictures are removed and downloaded again when needed",
        ];
        write_setting(ui, styles, memory_label, &memory_notes, |ui| {
            let choices = array::from_fn::<_, { PICTURE_MEMORY_STEPS.len() }, _>(|step| Choice {
                id: PICTURE_MEMORY_CHOICES[step],
                label: PICTURE_MEMORY_LABELS[step],
                tooltip: None,
                is_selected: PICTURE_MEMORY_STEPS[step] == settings.values.picture_memory_bytes,
            });
            write_choices(ui, &choices);
        });
        write_separator(ui);
        write_search_url_setting(ui, styles, settings);
    });
}

fn write_search_url_setting(ui: &mut Ui<&mut LayoutSolver>, styles: SettingStyles, settings: &SettingsState) {
    let saved = (settings.values.search_url.as_ref()).map(ToString::to_string);
    let draft = settings.search_draft.as_ref();
    let text = draft.map_or(saved.as_deref().unwrap_or_default(), |draft| draft.text.as_str());
    let lines = Style::new().expand_w().gap(ZOOM_SLIDER_GAP);
    ui.container(styles.row.id(SEARCH_ENGINE_ROW), |ui| {
        ui.container(lines, |ui| {
            let label = SettingLabel {
                text: SEARCH_ENGINE_LABEL,
                info: Some((SEARCH_URL_INFO, SEARCH_URL_INFO_TEXT)),
                dot_colors: None,
            };
            write_setting_text(ui, styles, label, &SEARCH_URL_NOTES);
            let field = ui.style_text_field(SEARCH_URL_FIELD);
            ui.host_text_field(field, text, SEARCH_URL_CAPACITY, SEARCH_URL_PLACEHOLDER);
            if let Some(refusal) = draft.and_then(|draft| draft.refusal.as_deref()) {
                let refusal_style = Style::new().wrap().text_color(ui.palette.danger);
                ui.text(refusal_style, refusal);
            }
        });
    });
}

fn write_system_settings(ui: &mut Ui<&mut LayoutSolver>, styles: SettingStyles, settings: &SettingsState) {
    write_section(ui, "System", |ui| {
        if write_install_setting(ui, styles, &settings.installation, &settings.update) {
            write_separator(ui);
        }
        let registration = &settings.registration;
        let is_registered_here = *registration == Registration::RegisteredToThisNak;
        let registration_note = match registration {
            Registration::RegisteredToThisNak => read_exe_path().map_or_else(
                |_| "This copy of nak opens them now".to_owned(),
                |path| path.display().to_string(),
            ),
            Registration::NotRegistered => "No program opens them now".to_owned(),
            Registration::RegisteredToAnotherPath => "Another copy of nak opens them now".to_owned(),
            Registration::RegisteredToMissingFile { exe } => format!("Registered to {exe}, which no longer exists"),
        };
        let registration_label = "Open .nak files and nak:// links with this copy of nak";
        let notes = [registration_note.as_str()];
        write_setting(ui, styles, registration_label, &notes, |ui| {
            let id = if is_registered_here { UNREGISTER } else { REGISTER };
            ui.toggle(id, "", is_registered_here);
        });
        if let Some(crashes) = &settings.crashes {
            let noun = if crashes.count == 1 { "report" } else { "reports" };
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
                    if settings.move_target.is_some() {
                        let label = if data_dir.is_portable() {
                            "Move to this computer"
                        } else {
                            MOVE_BESIDE_PROGRAM_LABEL
                        };
                        write_button(ui, MOVE_DATA_DIR, label, !settings.update.is_busy());
                    }
                });
            }
            None => {
                ui.container(styles.row.id(id("Data folder")), |ui| {
                    write_setting_text(ui, styles, "Data folder".into(), &["Unavailable"]);
                });
            }
        }
        write_separator(ui);
        let has_draft = (settings.search_draft.as_ref()).is_some_and(|draft| !draft.text.trim().is_empty());
        let has_keys = settings.has_known_keys() || has_draft;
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

// Returns whether the row is on the page, which a system without the folder of the installed copy leaves out
fn write_install_setting(
    ui: &mut Ui<&mut LayoutSolver>,
    styles: SettingStyles,
    installation: &Installation,
    update: &UpdateStatus,
) -> bool {
    let Some(exe) = installation.installed_exe() else {
        return false;
    };
    let dir = exe.parent().unwrap_or(exe).display().to_string();
    let notes = match installation {
        Installation::ThisCopy { .. } => [format!("This copy runs from {dir}"), UNINSTALL_NOTE.to_owned()],
        Installation::AnotherCopy { version, .. } => [
            match version {
                Some(version) => format!("nak {version} is installed in {dir}"),
                None => format!("A copy is installed in {dir}"),
            },
            "Uninstall removes that copy, and the settings stay".to_owned(),
        ],
        _ => [format!("Copies nak to {dir}"), INSTALL_NOTE.to_owned()],
    };
    let notes = notes.each_ref().map(String::as_str);
    write_setting(ui, styles, "Install nak on this computer", &notes, |ui| {
        // The installed copy leaves its own removal to the system, since a window whose exe moved away would register or
        // install a path that is gone
        match installation {
            Installation::NotInstalled { .. } => {
                let label = format_install_label(update.is_installing_copy);
                write_button(ui, INSTALL, label, !update.is_busy());
            }
            Installation::AnotherCopy { .. } => {
                write_replace_button(ui, update);
                write_button(ui, UNINSTALL, "Uninstall", !update.is_busy());
            }
            _ => {}
        }
    });
    true
}

fn write_replace_button(ui: &mut Ui<&mut LayoutSolver>, update: &UpdateStatus) {
    let label = if update.is_installing_copy {
        "Replacing..."
    } else {
        "Replace with this copy"
    };
    write_button(ui, REPLACE_INSTALLED, label, !update.is_busy());
}

// A section and each of its rows take the id of their title, the place a button that sends the person to one setting
// opens the page at
fn write_section(ui: &mut Ui<&mut LayoutSolver>, title: &str, settings: impl FnOnce(&mut Ui<&mut LayoutSolver>)) {
    write_titled_block(ui, title, |ui| write_card(ui, settings));
}

fn write_titled_block(ui: &mut Ui<&mut LayoutSolver>, title: &str, content: impl FnOnce(&mut Ui<&mut LayoutSolver>)) {
    let palette = ui.palette;
    ui.container(Style::new().id(id(title)).expand_w().gap(HEADING_GAP), |ui| {
        let heading = Style::new()
            .pad_xy(HEADING_INDENT, 0)
            .font_size(HEADING_FONT_PX)
            .text_color(palette.accent);
        ui.text(heading, title);
        content(ui);
    });
}

fn write_card(ui: &mut Ui<&mut LayoutSolver>, content: impl FnOnce(&mut Ui<&mut LayoutSolver>)) {
    let palette = ui.palette;
    let card = Style::new()
        .expand_w()
        .pad(1)
        .radius(CARD_RADIUS)
        .bg(palette.card)
        .border(palette.surface_hover, 1);
    ui.container(card, content);
}

fn write_setting<'a>(
    ui: &mut Ui<&mut LayoutSolver>,
    styles: SettingStyles,
    label: impl Into<SettingLabel<'a>>,
    notes: &[&str],
    controls: impl FnOnce(&mut Ui<&mut LayoutSolver>),
) {
    let label = label.into();
    // A wrap row stacks its lines from its top, so the row around it centers one line of text and controls in the least height
    ui.container(styles.row.id(id(label.text)), |ui| {
        write_setting_line(ui, styles, label, notes, controls);
    });
}

fn write_setting_line(
    ui: &mut Ui<&mut LayoutSolver>,
    styles: SettingStyles,
    label: SettingLabel<'_>,
    notes: &[&str],
    controls: impl FnOnce(&mut Ui<&mut LayoutSolver>),
) {
    let line = Style::new()
        .row()
        .wrap()
        .center_cross()
        .expand_w()
        .gap(SETTING_COLUMN_GAP);
    ui.container(line, |ui| {
        write_setting_text(ui, styles, label, notes);
        let controls_style = Style::new().row().wrap().center_cross().gap(CONTROL_GAP);
        ui.container(controls_style, controls);
    });
}

// The slider takes a line under the text as wide as the card, so its labels fit in a narrow pane, and the zoom it shows
// sits at the end of the title
fn write_zoom_setting(
    ui: &mut Ui<&mut LayoutSolver>,
    styles: SettingStyles,
    label: &str,
    notes: &[&str],
    id: u64,
    zoom_pct: u16,
) {
    let lines = Style::new().expand_w().gap(ZOOM_SLIDER_GAP);
    ui.container(styles.row.id(nak_ui::id(label)), |ui| {
        ui.container(lines, |ui| {
            ui.container(styles.text, |ui| {
                let title = Style::new().row().expand_w().gap(SETTING_COLUMN_GAP);
                ui.container(title, |ui| {
                    let label_style = Style::new().wrap().expand_w().font_size(LABEL_FONT_PX);
                    ui.text(label_style, label);
                    ui.text(Style::new().font_size(LABEL_FONT_PX), (zoom_pct, "%"));
                });
                let note_style = Style::new().wrap().expand_w();
                for note in notes {
                    ui.text(note_style, *note);
                }
            });
            let mut index = calculate_zoom_step_index(zoom_pct);
            (ui.slider_steps(id, &mut index, &ZOOM_STEPS))
                .suffix("%")
                .labels(&ZOOM_LABELS)
                .no_label();
        });
    });
}

fn write_setting_text(ui: &mut Ui<&mut LayoutSolver>, styles: SettingStyles, label: SettingLabel<'_>, notes: &[&str]) {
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
                    write_info_icon(ui, info_id, info);
                }
            });
        }
        let note_style = Style::new().wrap().expand_w();
        for note in notes {
            ui.text(note_style, *note);
        }
    });
}

fn write_info_icon(ui: &mut Ui<&mut LayoutSolver>, id: u64, info: &str) {
    let icon_style = Style::new()
        .id(id)
        .font_size(LABEL_FONT_PX)
        .text_color(ui.palette.text_muted);
    ui.text(icon_style, icon_text(icon::INFO));
    ui.tooltip(info);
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
    let line = Style::new().expand_w().h(1).bg(ui.palette.surface_hover);
    ui.element(line);
}

fn write_choices(ui: &mut Ui<&mut LayoutSolver>, choices: &[Choice]) {
    let group = ui.style_choice_group().row_or_col();
    ui.container(group, |ui| {
        for choice in choices {
            let style = ui.style_choice(choice.id, choice.is_selected);
            ui.text(style.expand_w(), choice.label);
            if let Some(tooltip) = choice.tooltip {
                ui.tooltip(tooltip);
            }
        }
    });
}

fn calculate_zoom_step_index(zoom_pct: u16) -> usize {
    let zoom_pct = calculate_nearest_zoom_step(zoom_pct);
    (ZOOM_STEPS.iter())
        .position(|&step| step == zoom_pct)
        .unwrap_or_default()
}

fn build_zoom_action(id: u64, zoom_pct: u16) -> Option<SettingsAction> {
    match id {
        DEFAULT_ZOOM_SLIDER => Some(SettingsAction::SetDefaultZoom(zoom_pct)),
        UI_ZOOM_SLIDER => Some(SettingsAction::SetUiZoom(zoom_pct)),
        _ => None,
    }
}

fn write_wheel_step(ui: &mut Ui<&mut LayoutSolver>, wheel_step: WheelStep) {
    let palette = ui.palette;
    let stepper = Style::new()
        .row()
        .pad(1)
        .radius(STEPPER_RADIUS)
        .bg(palette.bg)
        .border(palette.border, 1);
    ui.container(stepper, |ui| {
        let can_decrease = !matches!(wheel_step, WheelStep::Lines(0 | 1));
        write_step_button(ui, DECREASE_WHEEL_LINES, icon::MINUS, can_decrease);
        let divider = Style::new().w(1).h(STEP_BUTTON_HEIGHT).bg(palette.border);
        ui.element(divider);
        let value = Style::new()
            .w(STEP_VALUE_WIDTH)
            .h(STEP_BUTTON_HEIGHT)
            .center_main()
            .center_cross();
        match wheel_step {
            WheelStep::Lines(1) => ui.text(value, "1 line"),
            WheelStep::Lines(lines) => ui.text(value, (lines, " lines")),
            WheelStep::Page => ui.text(value, "1 page"),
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

fn disable_id_if(id: u64, is_disabled: bool) -> u64 {
    if is_disabled { DISABLED_ID } else { id }
}

// The size rounds up, with one decimal under 10 KB, so a small app does not read as 0 KB
fn format_size(size: u32) -> String {
    let tenths = (size.saturating_mul(TENTHS_PER_KB)).div_ceil(BYTES_PER_KB);
    if tenths < SIZE_DECIMAL_BELOW_KB * TENTHS_PER_KB {
        format!("{}.{} KB", tenths / TENTHS_PER_KB, tenths % TENTHS_PER_KB)
    } else {
        format!("{} KB", tenths.div_ceil(TENTHS_PER_KB))
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};

    use super::*;
    use crate::data_dir::tests::TempDir;
    use crate::data_dir::{DataDir, find_data_dir, find_move_target};
    use crate::glyphs::HostFonts;
    use crate::layout::DeterministicFonts;
    use crate::layout::tests::find_element;
    use crate::layout::{ClipRect, NodeRect};
    use crate::settings::tests::read_temp_settings;
    use crate::settings::{CrashReports, Settings};
    use crate::theme::{LIGHT, MOCHA};
    use crate::update::{InstallActivity, UpdateStatus};
    use nak_abi::element::{CURSOR_NOT_ALLOWED, DISABLED_ID, UiElement};

    const PANE_WIDTHS: [i32; 5] = [320, 480, 640, 900, 1400];
    const WIDE_PANE: i32 = 1400;
    const PANE_HEIGHT: i32 = 4000;

    impl CatalogPage {
        pub(crate) fn matches(&self) -> &[CatalogRow] {
            &self.matches
        }

        pub(crate) fn rows(&self) -> &VirtualRows {
            &self.rows
        }
    }

    // Catches a licenses page that drops the license of a font or of a crate the binary embeds, which the OFL, MIT and BSD
    // ask for with every copy, and a build that embeds an empty list of crates
    #[test]
    fn the_licenses_page_shows_the_licenses_of_the_fonts_and_of_the_crates() {
        let mut solver = LayoutSolver::new();
        let mut ui = solver.begin_host_frame(0);
        HostPage::Licenses.build(&mut ui, &SettingsState::default());
        let texts: Vec<&str> = (0..solver.elements().len())
            .map(|index| solver.element_text(index))
            .collect();
        let crates = read_third_party_licenses();
        assert!(!crates.is_empty(), "the build embedded no THIRD_PARTY_LICENSES");
        let source_line = format_source_line();
        for text in [
            &source_line,
            "Inter",
            INTER_LICENSE,
            "Cascadia Mono",
            CASCADIA_LICENSE,
            "Crates",
            crates,
        ] {
            assert!(texts.contains(&text), "{text:?} is missing from the page");
        }
    }

    // Catches a column of key caps wider or narrower than the widest cap, which moves the action off one gap after it,
    // a cap wider than its column, an action that starts at another place in one group than in another, and a key split
    // so that a joiner stays bold or the key `+` of `Ctrl++` turns into a joiner.
    #[test]
    fn every_shortcut_action_starts_one_gap_after_the_widest_key_cap_in_every_group() {
        assert_eq!(
            split_shortcut("Ctrl++ or Ctrl+-"),
            [
                ("Ctrl", true),
                ("+", false),
                ("+", true),
                (" or ", false),
                ("Ctrl", true),
                ("+", false),
                ("-", true)
            ]
        );
        assert_eq!(
            split_shortcut("PgUp/PgDn"),
            [("PgUp", true), ("/", false), ("PgDn", true)]
        );
        let mut fonts = DeterministicFonts::default();
        let mut solver = LayoutSolver::new();
        let mut ui = solver.begin_host_frame(0);
        HostPage::Shortcuts.build(&mut ui, &SettingsState::default());
        let viewport = ClipRect::from_viewport(0, 0, 1280, 8000);
        let scrolls = crate::scroll::ScrollStates::default();
        solver.solve(viewport, &scrolls, -1, -1, 0, None, None, &mut fonts, &mut []);
        let elements = solver.elements();
        let rows: Vec<[i32; 4]> = (SHORTCUT_GROUPS.iter())
            .flat_map(|group| group.shortcuts)
            .map(|&(_, action)| {
                let at = (0..elements.len())
                    .find(|&index| solver.element_text(index) == action)
                    .unwrap();
                let cell = elements[at].parent_index as usize + 1;
                let [cap, cell, action] = [cell + 1, cell, at].map(|index| solver.node_rect(index));
                [cap.w, action.x, cell.w, action.x - (cell.x + cell.w)]
            })
            .collect();
        let widest_cap = rows.iter().map(|row| row[0]).max().unwrap();
        for row in &rows {
            assert_eq!(row[1..], [rows[0][1], widest_cap, i32::from(COLUMN_GAP)]);
        }
    }

    // Catches an Install, Replace or Uninstall button on the installed copy, an Install button once a copy is installed,
    // a row that does not name that folder, a move button for a folder named by --data-dir, and a move button that names
    // the other direction
    #[test]
    fn the_install_row_and_the_move_button_show_only_where_they_can_act() {
        let collect = |settings: &SettingsState| {
            let mut solver = LayoutSolver::new();
            let mut ui = solver.begin_host_frame(0);
            HostPage::Settings.build(&mut ui, settings);
            let actions: Vec<SettingsAction> = (solver.elements().iter())
                .filter_map(|element| find_settings_action(element.id, settings))
                .filter(|action| {
                    matches!(
                        action,
                        SettingsAction::Install
                            | SettingsAction::ReplaceInstalled
                            | SettingsAction::Uninstall
                            | SettingsAction::MoveDataDir
                    )
                })
                .collect();
            let texts: Vec<String> = (0..solver.elements().len())
                .map(|index| solver.element_text(index).to_owned())
                .collect();
            (actions, texts)
        };
        let exe = PathBuf::from("programs").join("nak").join("nak.exe");
        let dir = exe.parent().unwrap().display().to_string();
        let mut settings = SettingsState::default();
        assert_eq!(collect(&settings).0, []);
        for (installation, buttons) in [
            (
                Installation::NotInstalled { exe: exe.clone() },
                &[SettingsAction::Install][..],
            ),
            (
                Installation::AnotherCopy {
                    exe: exe.clone(),
                    version: None,
                },
                &[SettingsAction::ReplaceInstalled, SettingsAction::Uninstall],
            ),
            (Installation::ThisCopy { exe: exe.clone() }, &[]),
        ] {
            settings.installation = installation;
            let (actions, texts) = collect(&settings);
            assert_eq!(actions, buttons);
            assert!(texts.iter().any(|text| text.contains(&dir)));
        }

        let default_dir = || find_data_dir(None, None, None, Some(Path::new("home"))).unwrap();
        let portable_dir = || find_move_target(&default_dir(), Some(Path::new("program")), None).unwrap();
        for (data_dir, move_target, label) in [
            (default_dir(), portable_dir(), MOVE_BESIDE_PROGRAM_LABEL),
            (portable_dir(), default_dir(), "Move to this computer"),
        ] {
            settings.data_dir = Some(data_dir);
            settings.move_target = Some(move_target);
            let (actions, texts) = collect(&settings);
            assert!(actions.contains(&SettingsAction::MoveDataDir));
            assert!(texts.iter().any(|text| text == label));
        }
        settings.data_dir = find_data_dir(Some(Path::new("profile")), None, None, None);
        settings.move_target = None;
        assert!(!collect(&settings).0.contains(&SettingsAction::MoveDataDir));
    }

    // Catches a home page without the warning when the registered exe is gone, a warning shown for another copy of nak
    // or for no registration, and a warning whose buttons do not register or unregister
    #[test]
    fn the_home_page_warns_with_register_and_unregister_only_while_the_registered_exe_is_gone() {
        let collect_registered = |registration: Registration| {
            let mut settings = SettingsState::default();
            settings.registration = registration;
            collect_home(&settings)
        };
        let exe = "D:\\old\\nak.exe";
        let (actions, texts) = collect_registered(Registration::RegisteredToMissingFile { exe: exe.to_owned() });
        assert_eq!(actions, [SettingsAction::Register, SettingsAction::Unregister]);
        assert_eq!(texts.iter().filter(|text| text.contains(exe)).count(), 1);
        for registration in [
            Registration::NotRegistered,
            Registration::RegisteredToThisNak,
            Registration::RegisteredToAnotherPath,
        ] {
            let (actions, texts) = collect_registered(registration);
            assert!(actions.is_empty());
            assert!(!texts.iter().any(|text| text.contains("no longer exists")));
        }
    }

    // Catches a missing answer or switch, the nak-data switch beside a named folder, and a hidden error
    #[test]
    fn the_first_start_asks_on_the_home_page_with_the_switches_of_each_answer() {
        let install_dir = PathBuf::from("programs").join("nak");
        let install_data_dir = PathBuf::from("home").join("nak");
        let mut settings = SettingsState::default();
        settings.first_run = Some(FirstRun::new(install_dir.clone(), install_data_dir.clone(), false));
        let (actions, texts) = collect_home(&settings);
        assert_eq!(
            actions,
            [
                SettingsAction::ToggleSavesBesideExe,
                SettingsAction::TogglePortableRegisters,
                SettingsAction::ChoosePortable,
                SettingsAction::ToggleInstallShortcut,
                SettingsAction::ToggleInstallRegisters,
                SettingsAction::ChooseInstall,
            ]
        );
        for dir in [&install_dir, &install_data_dir] {
            let dir = dir.display().to_string();
            assert!(texts.iter().any(|text| text.contains(&dir)), "{dir}");
        }

        let mut named = FirstRun::new(install_dir, install_data_dir, true);
        named.error = Some("cannot create the folder".to_owned());
        settings.first_run = Some(named);
        let (actions, texts) = collect_home(&settings);
        assert!(!actions.contains(&SettingsAction::ToggleSavesBesideExe));
        assert!(actions.contains(&SettingsAction::ChoosePortable));
        assert!(texts.iter().any(|text| text == "cannot create the folder"));
    }

    // Catches a Move, a Portable answer or a switch of the first start clicked while a check writes update.state into the
    // folder it started with or an install reads the choices of its click
    #[test]
    fn a_check_or_an_install_disables_the_buttons_that_change_the_folder_or_the_choices() {
        let collect_settings = |settings: &SettingsState| {
            let mut solver = LayoutSolver::new();
            let mut ui = solver.begin_host_frame(0);
            HostPage::Settings.build(&mut ui, settings);
            (solver.elements().iter())
                .filter_map(|element| find_settings_action(element.id, settings))
                .filter(|action| matches!(action, SettingsAction::Install | SettingsAction::MoveDataDir))
                .collect::<Vec<_>>()
        };
        let install_dir = PathBuf::from("programs").join("nak");
        let mut settings = SettingsState::default();
        settings.installation = Installation::NotInstalled {
            exe: install_dir.join("nak.exe"),
        };
        let default_dir = find_data_dir(None, None, None, Some(Path::new("home"))).unwrap();
        settings.move_target = find_move_target(&default_dir, Some(Path::new("program")), None);
        settings.data_dir = Some(default_dir);
        settings.first_run = Some(FirstRun::new(install_dir, PathBuf::from("home").join("nak"), false));
        assert_eq!(collect_home(&settings).0.len(), 6);
        assert_eq!(collect_settings(&settings).len(), 2);
        for busy in [
            UpdateStatus {
                is_checking: true,
                ..UpdateStatus::default()
            },
            UpdateStatus {
                is_installing_copy: true,
                ..UpdateStatus::default()
            },
            UpdateStatus {
                install: InstallActivity::Running,
                ..UpdateStatus::default()
            },
        ] {
            settings.update = busy;
            assert_eq!(collect_home(&settings).0, []);
            assert_eq!(collect_settings(&settings), []);
        }
    }

    // Catches an Install button of the settings page or of the first start that reads Install while the copy installs
    // on the updater thread, where a scanner can hold the new exe for up to 30 s
    #[test]
    fn a_copy_install_reads_installing_on_the_install_buttons_of_settings_and_of_the_first_start() {
        let find_buttons = |page: HostPage, settings: &SettingsState, id: u64| {
            let mut solver = LayoutSolver::new();
            let mut ui = solver.begin_host_frame(0);
            page.build(&mut ui, settings);
            (0..solver.elements().len())
                .filter(|&index| [id, DISABLED_ID].contains(&solver.elements()[index].id))
                .map(|index| solver.element_text(index).to_owned())
                .filter(|text| text.starts_with("Install"))
                .collect::<Vec<_>>()
        };
        let install_dir = PathBuf::from("programs").join("nak");
        let mut settings = SettingsState::default();
        settings.installation = Installation::NotInstalled {
            exe: install_dir.join("nak.exe"),
        };
        settings.first_run = Some(FirstRun::new(install_dir, PathBuf::from("home").join("nak"), false));
        for is_installing_copy in [false, true] {
            settings.update = UpdateStatus {
                is_installing_copy,
                ..UpdateStatus::default()
            };
            let label = format_install_label(is_installing_copy);
            assert_eq!(find_buttons(HostPage::Settings, &settings, INSTALL), [label]);
            assert_eq!(find_buttons(HostPage::Home, &settings, FIRST_RUN_INSTALL), [label]);
        }
    }

    // Catches a title that says up to date without a check that passed, during a check or after a failed one, a line of
    // an install of another window that stays under a card it does not belong to, a note of another card drawn in the
    // danger color after a failed install, and a card that drops the line of the running version and the last check
    #[test]
    fn the_status_of_about_updates_says_up_to_date_only_after_a_check_that_passed() {
        let collect = |update: UpdateStatus| {
            let mut settings = SettingsState::default();
            settings.update = update;
            let mut solver = LayoutSolver::new();
            let mut ui = solver.begin_host_frame(0);
            let [text_color, danger_color] = [ui.palette.text, ui.palette.danger];
            HostPage::Updates.build(&mut ui, &settings);
            let viewport = ClipRect::from_viewport(0, 0, 1280, 8000);
            let scrolls = crate::scroll::ScrollStates::default();
            let mut fonts = DeterministicFonts::default();
            solver.solve(viewport, &scrolls, -1, -1, 0, None, None, &mut fonts, &mut []);
            let texts: Vec<String> = (0..solver.elements().len())
                .map(|index| solver.element_text(index).to_owned())
                .collect();
            let ids: Vec<u64> = solver.elements().iter().map(|element| element.id).collect();
            let colors: Vec<u32> = solver.elements().iter().map(|element| element.text_color).collect();
            (texts, ids, colors, [text_color, danger_color])
        };
        let checked = UpdateStatus {
            is_started: true,
            last_checked_secs: Some(1_765_200_000),
            ..UpdateStatus::default()
        };
        let newer = ReleaseVersion {
            major: u16::MAX,
            minor: 0,
            patch: 0,
        };
        let held = InstallActivity::Held;
        let failed = InstallActivity::Failed("the download failed".to_owned());
        let held_text = "Another nak window is installing this update";
        let up_to_date = format!("nak {APP_VERSION} is up to date");
        let version_line = format!("Running nak {APP_VERSION}. Last checked on 2025-12-08");
        let current_rows = [
            (UpdateStatus::default(), false),
            (checked.clone(), true),
            (
                UpdateStatus {
                    error: Some("server returned HTTP 503".to_owned()),
                    ..checked.clone()
                },
                false,
            ),
            (
                UpdateStatus {
                    is_checking: true,
                    ..checked.clone()
                },
                false,
            ),
        ];
        for (update, is_up_to_date) in current_rows {
            let (texts, ..) = collect(update.clone());
            assert_eq!(texts.contains(&up_to_date), is_up_to_date, "{update:?} {texts:?}");
        }
        for (card, card_note) in [
            (UpdateCard::Installed { version: newer }, Some(INSTALLED_NOTE)),
            (UpdateCard::UnknownSigner, Some("Check the releases page on GitHub")),
            (
                UpdateCard::Available {
                    version: newer,
                    can_install: true,
                },
                None,
            ),
        ] {
            let is_available = matches!(card, UpdateCard::Available { .. });
            for (install, note) in [(held.clone(), held_text), (failed.clone(), "the download failed")] {
                let is_failure = matches!(install, InstallActivity::Failed(_));
                let update = UpdateStatus {
                    card: card.clone(),
                    install,
                    ..checked.clone()
                };
                let (texts, ids, colors, [text_color, danger_color]) = collect(update);
                assert_eq!(
                    texts.iter().any(|text| text == note),
                    is_available,
                    "{card:?} {texts:?}"
                );
                let shown_note = card_note.unwrap_or(note);
                let at = texts.iter().position(|text| text == shown_note).unwrap();
                let note_color = if is_available && is_failure {
                    danger_color
                } else {
                    text_color
                };
                assert_eq!(colors[at], note_color, "{card:?} {shown_note}");
                assert!(texts.contains(&version_line), "{card:?} {texts:?}");
                assert_eq!(ids.contains(&INSTALL_UPDATE), is_available, "{card:?}");
                let is_installed = matches!(card, UpdateCard::Installed { .. });
                assert_eq!(ids.contains(&RESTART), is_installed, "{card:?}");
                assert_eq!(
                    ids.contains(&OPEN_RELEASE_PAGE),
                    card == UpdateCard::UnknownSigner,
                    "{card:?}"
                );
            }
        }
    }

    // Catches release notes that drop Markdown formatting, load pictures from a changelog, or show releases at or below `above`
    #[test]
    fn release_notes_render_markdown_without_pictures_and_slice_at_above() {
        let changelog = "\
## v0.2.0 (2026-12-20)

### Major Features

- **Viewer** with `code` and [link](https://example.com)
  - Nested bullet
  - ![ignored](local.png)

## v0.1.0 (2026-12-15)

- Old release
";
        let mut solver = LayoutSolver::new();
        let mut ui = solver.begin_host_frame(0);
        write_release_notes(
            &mut ui,
            changelog,
            Some(ReleaseVersion {
                major: 0,
                minor: 1,
                patch: 0,
            }),
        );
        let texts: Vec<String> = (0..solver.elements().len())
            .map(|index| solver.element_text(index).to_owned())
            .collect();
        let has_bold = (0..solver.elements().len()).any(|index| {
            solver.element_text(index) == "Viewer"
                && solver.elements()[index].font_size & nak_abi::element::FONT_BOLD != 0
        });
        let has_mono = (0..solver.elements().len()).any(|index| {
            solver.element_text(index) == "code"
                && solver.elements()[index].font_size & nak_abi::element::FONT_MONO != 0
        });
        let has_image = solver.elements().iter().any(|element| {
            (element.layout_flags & nak_abi::element::LEAF_KIND_MASK) >> nak_abi::element::LEAF_KIND_SHIFT
                == nak_abi::element::LEAF_PIXELS
        });
        assert!(has_bold, "{texts:?}");
        assert!(has_mono, "{texts:?}");
        assert!(texts.iter().any(|text| text == "Nested bullet"), "{texts:?}");
        assert!(!texts.iter().any(|text| text == "Old release"), "{texts:?}");
        assert!(!has_image);
    }

    // Catches a padding of the home page that grows with the width and scrolls a wide View that holds the column
    #[test]
    fn a_view_as_tall_as_the_home_column_and_its_padding_does_not_scroll_at_any_width() {
        let solve = |w: i32, h: i32| {
            let mut solver = LayoutSolver::new();
            let mut ui = solver.begin_host_frame(0);
            HostPage::Home.build(&mut ui, &SettingsState::default());
            let viewport = ClipRect::from_viewport(0, 0, w, h);
            let scrolls = crate::scroll::ScrollStates::default();
            let mut fonts = DeterministicFonts::default();
            solver.solve(viewport, &scrolls, -1, -1, 0, None, None, &mut fonts, &mut []);
            solver
        };
        for w in [720, 1280, 1920] {
            let column = solve(w, 8000).node_rect(2);
            let h = column.h + 2 * i32::from(HOME_PAD_Y);
            let solver = solve(w, h);
            let [page, frame] = [0, 1].map(|index| solver.node_rect(index));
            assert!(
                frame.h <= page.h,
                "width {w}: the frame of {} px scrolls a page of {} px",
                frame.h,
                page.h
            );
        }
    }

    // Catches a first-run question drawn over it, and a reason or a note of the signals that the page leaves out
    #[test]
    fn a_held_nak_data_folder_asks_before_the_first_start_with_its_path_and_its_reasons() {
        let path = std::path::absolute(PathBuf::from("Downloads").join("nak").join("nak-data")).unwrap();
        let mut settings = SettingsState::default();
        let install_dir = PathBuf::from("programs").join("nak");
        settings.first_run = Some(FirstRun::new(install_dir, PathBuf::from("home"), false));
        let owners = [FolderOwner::Person, FolderOwner::OtherAccount("PC\\maria".to_owned())];
        for owner in owners {
            for place in [None, Some(DownloadPlace::Downloads), Some(DownloadPlace::Temporary)] {
                let signals = DataDirSignals {
                    owner: owner.clone(),
                    has_mark_of_web: true,
                    place,
                };
                let lines = [format_hold_reasons(&signals), format_use_notes(&signals)].concat();
                settings.held_data_dir = Some(HeldDataDir {
                    data_dir: crate::data_dir::find_data_dir(Some(&path), None, None, None).unwrap(),
                    signals,
                    move_target: None,
                    first_run: None,
                });
                let (mut actions, texts) = collect_home(&settings);
                actions.sort_by_key(|action| format!("{action:?}"));
                assert_eq!(actions, [SettingsAction::StartClean, SettingsAction::UseHeldDataDir]);
                assert!(texts.contains(&path.display().to_string()));
                for line in lines {
                    assert!(texts.contains(&line), "{line}");
                }
            }
        }
    }

    // Catches a settings button that keeps its action while the action can change nothing, a disabled button the
    // page repaints over the disabled look of style_button or gives a record, and a press on a disabled button
    // that lands on an id with an action
    #[test]
    fn a_settings_button_carries_its_action_only_while_the_action_can_change_something() {
        // The cards of the themes are compared apart, so a new card or dot leaves the list of the other buttons as it is
        let collect_split = |settings: &SettingsState| -> [Vec<SettingsAction>; 2] {
            let mut solver = LayoutSolver::new();
            let mut ui = solver.begin_host_frame(0);
            HostPage::Settings.build(&mut ui, settings);
            let actions = (solver.elements().iter()).filter_map(|element| find_settings_action(element.id, settings));
            let (themes, others) = actions
                .partition(|action| matches!(action, SettingsAction::SetTheme(_) | SettingsAction::SetAppTheme(_)));
            [themes, others]
        };
        let collect_actions = |settings: &SettingsState| {
            let [_, others] = collect_split(settings);
            others
        };
        let collect_memory_choices = |selected: usize| -> Vec<SettingsAction> {
            (PICTURE_MEMORY_STEPS.into_iter())
                .filter(|&bytes| bytes != selected)
                .map(SettingsAction::SetPictureMemory)
                .collect()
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
        ];
        let [themes, _] = collect_split(&settings);
        assert!(themes.contains(&SettingsAction::SetTheme(LIGHT.id)));
        assert!(!themes.contains(&SettingsAction::SetTheme(settings.theme().id)));
        for app_theme in [AppTheme::Off, AppTheme::SameAsNak, AppTheme::Picked(&LIGHT)] {
            settings.values.app_theme = app_theme;
            let [themes, _] = collect_split(&settings);
            let offers = |other| themes.contains(&SettingsAction::SetAppTheme(other));
            for other in [AppTheme::Off, AppTheme::SameAsNak] {
                assert_eq!(offers(other), other != app_theme);
            }
            assert!(offers(AppTheme::Picked(settings.picked_theme())));
            assert_eq!(offers(AppTheme::Picked(&MOCHA)), app_theme == AppTheme::Picked(&LIGHT));
            assert!(!offers(AppTheme::Picked(&LIGHT)));
        }
        settings.values.app_theme = AppTheme::Off;
        let expected: Vec<SettingsAction> = [SettingsAction::ToggleSmoothScroll]
            .into_iter()
            .chain(scroll_at_start)
            .chain([SettingsAction::ToggleWheelZoom])
            .chain(at_start)
            .chain(collect_memory_choices(512 << 20))
            .chain([SettingsAction::Register])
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
        settings.values.picture_memory_bytes = 64 << 20;
        settings.registration = Registration::RegisteredToThisNak;
        settings.data_dir = Some(DataDir {
            path: PathBuf::from("data"),
            source: "default",
        });
        settings.crashes = Some(CrashReports {
            count: 1,
            latest: PathBuf::from("data/crashes/nak-crash-1-1.txt"),
        });
        let scroll_at_page = [SettingsAction::DecreaseWheelLines, SettingsAction::JumpToClickedSpot];
        let at_page = [
            SettingsAction::ShowHomeOnLastTab,
            SettingsAction::ShowHomeOnEveryTab,
            SettingsAction::AutoHideAddressBar,
            SettingsAction::ToggleTabDots,
            SettingsAction::FetchSymbolsOnFault,
        ];
        let system_at_page = [
            SettingsAction::Unregister,
            SettingsAction::OpenLatestCrashReport,
            SettingsAction::OpenCrashReports,
            SettingsAction::OpenDataDir,
        ];
        let expected: Vec<SettingsAction> = [SettingsAction::ToggleSmoothScroll]
            .into_iter()
            .chain(scroll_at_page)
            .chain([SettingsAction::ToggleWheelZoom])
            .chain(at_page)
            .chain(collect_memory_choices(64 << 20))
            .chain(system_at_page)
            .collect();
        assert_eq!(collect_actions(&settings), expected);
        assert_disabled_buttons(&settings, &[Variant::Ghost, Variant::Secondary]);

        for registration in [
            Registration::RegisteredToAnotherPath,
            Registration::RegisteredToMissingFile {
                exe: "D:\\old\\nak.exe".to_owned(),
            },
        ] {
            settings.registration = registration;
            let actions = collect_actions(&settings);
            assert!(actions.contains(&SettingsAction::Register));
            assert!(!actions.contains(&SettingsAction::Unregister));
        }

        let dir = TempDir::create("pages-settings-reset");
        fs::write(dir.path.join("settings.cfg"), "address_bar=always\n").unwrap();
        let with_keys = read_temp_settings(&dir, Settings::default());
        assert!(collect_actions(&with_keys).contains(&SettingsAction::ResetToDefaults));
        assert_disabled_buttons(&with_keys, &[]);
    }

    // Catches a zoom slider whose track, labels or zoom in the title move with the zoom it shows, a title that writes
    // another zoom, a mark or a label away from the place of its value, a label cut at an end of the track, a slider or
    // a label that leaves its card or meets the next label in a narrow pane, a drag that shows the zoom of the settings,
    // a pointer that picks a step other than the nearest, and a key that steps from a zoom other than its own
    #[test]
    fn a_zoom_slider_puts_its_steps_and_labels_at_their_values_and_keeps_them_in_place_at_every_zoom() {
        let last = ZOOM_STEPS.len() - 1;
        let mut settings = SettingsState::default();
        let rects = ZOOM_STEPS.map(|zoom_pct| {
            settings.values.default_zoom_pct = zoom_pct;
            solve_zoom_slider(&settings, WIDE_PANE)
        });
        let first = &rects[0];
        assert!(first.chosen.w < rects[last].chosen.w);
        for step_rects in &rects {
            assert_eq!(step_rects.track, first.track);
            assert_eq!(step_rects.labels, first.labels);
            let chosen_end = step_rects.chosen.x + step_rects.chosen.w;
            assert_eq!(chosen_end, first.chosen.x + first.chosen.w);
        }
        settings.values.default_zoom_pct = ZOOM_STEPS[0];
        settings.dragged_zoom = Some(SettingsAction::SetDefaultZoom(ZOOM_STEPS[last]));
        assert_eq!(solve_zoom_slider(&settings, WIDE_PANE), rects[last]);

        for pane_w in PANE_WIDTHS {
            let solved = solve_zoom_slider(&SettingsState::default(), pane_w);
            let track = solved.track;
            let find_value_x = |zoom_pct: u16| {
                let span = ZOOM_STEPS[last] - ZOOM_STEPS[0];
                let offset = i32::from(zoom_pct - ZOOM_STEPS[0]);
                track.min_x + (track.max_x - track.min_x) * offset / i32::from(span)
            };
            let at = format!("pane {pane_w}");
            let find_middle = |rect: &NodeRect| rect.x + rect.w / 2;
            // A share of the inner box is rounded to thousandths and then to a pixel, so a mark lies within 2 pixels
            for (mark, zoom_pct) in solved.marks.iter().zip(ZOOM_STEPS) {
                let distance = find_middle(mark).abs_diff(find_value_x(zoom_pct));
                assert!(distance <= 2, "{at}, {zoom_pct}");
            }
            assert_eq!(solved.labels.len(), ZOOM_LABELS.len(), "{at}");
            let [first_label, .., last_label] = solved.labels[..] else {
                panic!("{at}");
            };
            assert_eq!(first_label.x, track.min_x, "{at}");
            assert_eq!(last_label.x + last_label.w, track.max_x, "{at}");
            let inner = 1..ZOOM_LABELS.len() - 1;
            for (label, zoom_pct) in solved.labels[inner.clone()].iter().zip(&ZOOM_LABELS[inner]) {
                let step = ZOOM_STEPS.iter().position(|step| step == zoom_pct).unwrap();
                let distance = find_middle(label).abs_diff(find_middle(&solved.marks[step]));
                assert!(distance <= 1, "{at}, {zoom_pct}");
            }
            for pair in solved.labels.windows(2) {
                assert!(pair[0].x + pair[0].w < pair[1].x, "{at}, {pair:?}");
            }
            let row_end = solved.row.x + solved.row.w;
            assert!(
                solved.row.x >= solved.card.min_x && row_end <= solved.card.max_x,
                "{at}"
            );
            for part in solved.labels.iter().chain([&solved.chosen]) {
                assert!(part.x >= solved.row.x && part.x + part.w <= row_end, "{at}, {part:?}");
            }
        }

        let span = u32::from(ZOOM_STEPS[last] - ZOOM_STEPS[0]);
        let find_place = |step: usize| (u32::from(ZOOM_STEPS[step] - ZOOM_STEPS[0]) * 1000 / span) as u16;
        assert_eq!(
            find_zoom_at_permille(DEFAULT_ZOOM_SLIDER, find_place(7) + 2),
            Some(SettingsAction::SetDefaultZoom(ZOOM_STEPS[7]))
        );
        assert_eq!(
            find_zoom_at_permille(UI_ZOOM_SLIDER, 1000),
            Some(SettingsAction::SetUiZoom(ZOOM_STEPS[last]))
        );
        assert_eq!(
            find_zoom_at_permille(UI_ZOOM_SLIDER, 0),
            Some(SettingsAction::SetUiZoom(ZOOM_STEPS[0]))
        );
        assert_eq!(find_zoom_at_permille(WHEEL_ZOOM_TOGGLE, find_place(7)), None);
    }

    #[rustfmt::skip]
    #[derive(Debug, PartialEq)]
    struct SolvedZoomSlider {
        track  : ClipRect,
        card   : ClipRect,
        row    : NodeRect,
        chosen : NodeRect,
        marks  : Vec<NodeRect>,
        labels : Vec<NodeRect>,
    }

    fn collect_home(settings: &SettingsState) -> (Vec<SettingsAction>, Vec<String>) {
        let mut solver = LayoutSolver::new();
        let mut ui = solver.begin_host_frame(0);
        HostPage::Home.build(&mut ui, settings);
        let mut actions: Vec<SettingsAction> = (solver.elements().iter())
            .filter_map(|element| find_settings_action(element.id, settings))
            .collect();
        actions.dedup();
        let texts: Vec<String> = (0..solver.elements().len())
            .map(|index| solver.element_text(index).to_owned())
            .collect();
        (actions, texts)
    }

    // The Page zoom slider sits in a row under the text of its setting, whose title ends with the zoom it shows
    fn solve_zoom_slider(settings: &SettingsState, pane_w: i32) -> SolvedZoomSlider {
        let solver = solve_settings_page(settings, pane_w);
        let elements = solver.elements();
        let find_parent = |index: usize| elements[index].parent_index as usize;
        let collect_children = |parent: usize| -> Vec<usize> {
            (parent + 1..elements.len())
                .filter(|&index| find_parent(index) == parent)
                .collect()
        };
        let slider = find_element(&solver, DEFAULT_ZOOM_SLIDER);
        let column = find_parent(slider);
        let row = find_parent(column);
        let lines = find_parent(row);
        let card = find_parent(lines);
        let title = collect_children(collect_children(lines)[0])[0];
        let scale = *collect_children(column).last().unwrap();
        let chosen = *collect_children(title).last().unwrap();
        let slider_parts = collect_children(slider);
        let collect_rects =
            |indices: &[usize]| -> Vec<NodeRect> { indices.iter().map(|&index| solver.node_rect(index)).collect() };
        SolvedZoomSlider {
            track: solver.calculate_content_rect(slider),
            card: solver.calculate_content_rect(card),
            row: solver.node_rect(row),
            chosen: solver.node_rect(chosen),
            marks: collect_rects(&slider_parts[1..slider_parts.len() - 1]),
            labels: collect_rects(&collect_children(scale)[1..]),
        }
    }

    // Catches a home page whose two games leave the line under the three apps, or differ in width or height
    #[test]
    fn the_home_page_puts_three_apps_on_a_line_and_the_two_games_under_them_at_one_size() {
        let mut solver = LayoutSolver::new();
        let mut ui = solver.begin_host_frame(0);
        HostPage::Home.build(&mut ui, &SettingsState::default());
        let viewport = ClipRect::from_viewport(0, 0, WIDE_PANE, PANE_HEIGHT);
        let scrolls = crate::scroll::ScrollStates::default();
        solver.solve(
            viewport,
            &scrolls,
            -1,
            -1,
            0,
            None,
            None,
            &mut HostFonts::new(),
            &mut [],
        );
        let rect_of = |slug: &str| solver.node_rect(find_element(&solver, id(slug)));
        let apps = CURATED_APPS.map(|app| rect_of(app.slug));
        let [doom, mines] = [DOOM_SLUG, MINES_SLUG].map(rect_of);
        assert!(
            apps.iter().all(|app| app.y == apps[0].y && app.h == apps[0].h),
            "{apps:?}"
        );
        assert!(
            doom.y > apps[0].y + apps[0].h && doom.y == mines.y,
            "{doom:?} {mines:?}"
        );
        assert_eq!([doom.w, doom.h], [mines.w, mines.h]);
    }

    fn solve_settings_page(settings: &SettingsState, pane_w: i32) -> LayoutSolver {
        let mut solver = LayoutSolver::new();
        let mut ui = solver.begin_host_frame(0);
        HostPage::Settings.build(&mut ui, settings);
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

    fn assert_disabled_buttons(settings: &SettingsState, variants: &[Variant]) {
        let solver = solve_settings_page(settings, WIDE_PANE);
        let disabled: Vec<usize> = (0..solver.elements().len())
            .filter(|&index| solver.elements()[index].id == DISABLED_ID)
            .collect();
        assert_eq!(disabled.len(), variants.len());
        let read_look = |element: UiElement| [element.bg_color, element.border_color, element.text_color];
        for (&index, &variant) in disabled.iter().zip(variants) {
            let mut look_solver = LayoutSolver::new();
            let mut ui = look_solver.begin_host_frame(0);
            let look = ui.style_button(DISABLED_ID, variant);
            ui.element(look);
            let expected = read_look(look_solver.elements()[0]);
            assert_eq!(read_look(solver.elements()[index]), expected, "element {index}");
            let rect = solver.node_rect(index);
            let [x, y] = [rect.x + rect.w / 2, rect.y + rect.h / 2];
            assert_eq!(solver.find_hot_id(x, y), DISABLED_ID, "element {index}");
            assert_eq!(solver.find_cursor_at(x, y), CURSOR_NOT_ALLOWED, "element {index}");
            let pressed = solver.find_hot_id(x, y);
            assert!(find_settings_action(pressed, &SettingsState::default()).is_none());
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

    // Catches a color of a part of the preview that the color list has no row for, which would light no row
    #[test]
    fn every_color_of_a_part_of_the_preview_has_a_row_in_the_color_list() {
        let keys = crate::theme::SLATE.list_colors().map(|(key, _)| key);
        for (part, colors) in DRAFT_PARTS.iter().enumerate() {
            assert!(colors.iter().all(|key| keys.contains(key)), "{part} {colors:?}");
        }
    }
}
