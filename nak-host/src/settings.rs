//! The sparse `settings.cfg` is shared with other builds, so every write keeps the comments and the keys this build does not know, and every value is recalculated from the OS defaults plus the keys of the file.
#![forbid(unsafe_code)]

use std::fs::{self, File};
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};

use crate::data_dir::{
    CRASH_REPORT_PREFIX, CRASH_REPORT_SUFFIX, CRASHES_DIR_NAME, DataDir, FileStamp,
    create_data_dir, format_file_error, update_atomically,
};
use crate::os_associations::{Registration, read_registration, register, unregister};
use crate::os_startup::{IS_SMOOTH_SCROLL_SETTABLE, open_in_shell};
use crate::scroll::{ScrollPreferences, WheelStep};

const SETTINGS_FILE_NAME: &str = "settings.cfg";
const SMOOTH_SCROLL_KEY: &str = "smooth_scroll";
const WHEEL_LINES_KEY: &str = "wheel_lines";
const SCROLLBAR_TRACK_KEY: &str = "scrollbar_track";
const CLOSE_LAST_VIEW_KEY: &str = "close_last_view";
const ADDRESS_BAR_KEY: &str = "address_bar";
const SYMBOL_FETCH_KEY: &str = "symbol_fetch";
const SCROLL_KEYS: [&str; 3] = [SMOOTH_SCROLL_KEY, WHEEL_LINES_KEY, SCROLLBAR_TRACK_KEY];
const KNOWN_KEYS: [&str; 6] = [
    SMOOTH_SCROLL_KEY,
    WHEEL_LINES_KEY,
    SCROLLBAR_TRACK_KEY,
    CLOSE_LAST_VIEW_KEY,
    ADDRESS_BAR_KEY,
    SYMBOL_FETCH_KEY,
];
const ON: &str = "on";
const OFF: &str = "off";
const PAGE: &str = "page";
const SPOT: &str = "spot";
const HOME_ON_LAST_TAB: &str = "home_on_last_tab";
const HOME_ON_EVERY_TAB: &str = "home_on_every_tab";
const CLOSE: &str = "close";
const AUTO_HIDE: &str = "auto_hide";
const ALWAYS: &str = "always";
const ON_FAULT: &str = "on_fault";
const ON_LOAD: &str = "on_load";
const MAX_WHEEL_LINES: u32 = 10;
const BYTE_ORDER_MARK: char = '\u{feff}';
const COMMENT_START: char = '#';
const KEY_END: char = '=';
const REPORT_SECONDS_END: char = '-';
const NO_DATA_DIR_ERROR: &str = "cannot save the change: nak found no data folder";
const INVALID_VALUE_WARNING: &str = "Invalid value in settings.cfg, default used for";

#[derive(Copy, Clone, Default)]
pub struct Settings {
    pub scroll: ScrollPreferences,
    pub close_last_view: CloseLastView,
    pub always_shows_address_bar: bool,
    pub fetches_symbols_on_load: bool,
}

#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub enum CloseLastView {
    #[default]
    HomeOnLastTab,
    HomeOnEveryTab,
    Close,
}

#[rustfmt::skip]
#[derive(Default)]
pub struct SettingsState {
    pub values                : Settings,
    pub data_dir              : Option<DataDir>,
    pub crashes               : Option<CrashReports>,
    pub registration          : Registration,
    pub reads_os_registration : bool,
    os_defaults               : Settings,
    stamp                     : Option<FileStamp>,
    text                      : String,
    error                     : Option<String>,
    invalid_values            : Option<String>,
}

impl SettingsState {
    pub fn read(os_defaults: Settings, data_dir: Option<DataDir>) -> Self {
        let mut state = Self {
            values: os_defaults,
            os_defaults,
            data_dir,
            ..Self::default()
        };
        state.error = state.read_file().err();
        state
    }

    pub fn apply_action(&mut self, action: SettingsAction) {
        let scroll = self.values.scroll;
        match action {
            SettingsAction::ToggleSmoothScroll => {
                let value = if scroll.is_smooth { OFF } else { ON };
                self.write_key(SMOOTH_SCROLL_KEY, value);
            }
            SettingsAction::DecreaseWheelLines => {
                let step = decrease_wheel_step(scroll.wheel_step);
                self.write_key(WHEEL_LINES_KEY, &format_wheel_step(step));
            }
            SettingsAction::IncreaseWheelLines => {
                let step = increase_wheel_step(scroll.wheel_step);
                self.write_key(WHEEL_LINES_KEY, &format_wheel_step(step));
            }
            SettingsAction::JumpToClickedSpot => self.write_key(SCROLLBAR_TRACK_KEY, SPOT),
            SettingsAction::ScrollByPage => self.write_key(SCROLLBAR_TRACK_KEY, PAGE),
            SettingsAction::UseSystemScroll => {
                self.write_keys(&SCROLL_KEYS.map(|key| KeyChange { key, value: None }));
            }
            SettingsAction::ShowHomeOnLastTab => {
                self.write_key(CLOSE_LAST_VIEW_KEY, HOME_ON_LAST_TAB);
            }
            SettingsAction::ShowHomeOnEveryTab => {
                self.write_key(CLOSE_LAST_VIEW_KEY, HOME_ON_EVERY_TAB);
            }
            SettingsAction::NeverShowHome => self.write_key(CLOSE_LAST_VIEW_KEY, CLOSE),
            SettingsAction::AutoHideAddressBar => self.write_key(ADDRESS_BAR_KEY, AUTO_HIDE),
            SettingsAction::AlwaysShowAddressBar => self.write_key(ADDRESS_BAR_KEY, ALWAYS),
            SettingsAction::FetchSymbolsOnFault => self.write_key(SYMBOL_FETCH_KEY, ON_FAULT),
            SettingsAction::FetchSymbolsOnLoad => self.write_key(SYMBOL_FETCH_KEY, ON_LOAD),
            SettingsAction::Register => self.change_registration(register),
            SettingsAction::Unregister => self.change_registration(unregister),
            SettingsAction::OpenLatestCrashReport => {
                if let Some(crashes) = &self.crashes {
                    self.error = open_in_shell(&crashes.latest).err();
                }
            }
            SettingsAction::OpenCrashReports => {
                if let Some(dir) = self.find_crashes_dir() {
                    self.error = open_in_shell(&dir).err();
                }
            }
            SettingsAction::OpenDataDir => {
                if let Some(data_dir) = &self.data_dir {
                    let opened = create_data_dir(&data_dir.path)
                        .and_then(|()| open_in_shell(&data_dir.path));
                    self.error = opened.err();
                }
            }
        }
    }

    pub fn read_changed_file(&mut self) -> bool {
        let Some(data_dir) = &self.data_dir else {
            return false;
        };
        let metadata = fs::metadata(data_dir.path.join(SETTINGS_FILE_NAME));
        let stamp = metadata
            .ok()
            .map(|metadata| FileStamp::from_metadata(&metadata));
        if stamp == self.stamp {
            return false;
        }
        self.error = self.read_file().err();
        true
    }

    pub fn scan_crash_reports(&mut self) -> bool {
        let crashes = self
            .find_crashes_dir()
            .and_then(|dir| find_crash_reports(&dir));
        let has_changed = crashes != self.crashes;
        self.crashes = crashes;
        has_changed
    }

    pub fn refresh_registration(&mut self) -> bool {
        if !self.reads_os_registration {
            return false;
        }
        let registration = read_registration();
        let has_changed = registration != self.registration;
        self.registration = registration;
        has_changed
    }

    pub fn has_scroll_keys(&self) -> bool {
        split_lines(&self.text)
            .iter()
            .any(|line| read_key(line).is_some_and(|key| SCROLL_KEYS.contains(&key)))
    }

    pub fn get_banner(&self) -> Option<&str> {
        self.error.as_deref().or(self.invalid_values.as_deref())
    }

    fn read_file(&mut self) -> Result<(), String> {
        let Some(data_dir) = &self.data_dir else {
            return Ok(());
        };
        let path = data_dir.path.join(SETTINGS_FILE_NAME);
        let mut file = match File::open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == ErrorKind::NotFound => {
                self.stamp = None;
                self.set_text(String::new());
                return Ok(());
            }
            Err(error) => return Err(format_file_error("read", &path, &error)),
        };
        let mut bytes = Vec::new();
        let metadata = file
            .metadata()
            .and_then(|metadata| file.read_to_end(&mut bytes).map(|_| metadata))
            .map_err(|error| format_file_error("read", &path, &error))?;
        let text = decode_text(&bytes, &path)?.to_owned();
        self.stamp = Some(FileStamp::from_metadata(&metadata));
        self.set_text(text);
        Ok(())
    }

    fn write_key(&mut self, key: &str, value: &str) {
        self.write_keys(&[KeyChange {
            key,
            value: Some(value),
        }]);
    }

    fn write_keys(&mut self, changes: &[KeyChange]) {
        let mut written_text = None;
        let written = match &self.data_dir {
            Some(data_dir) => {
                let path = data_dir.path.join(SETTINGS_FILE_NAME);
                update_atomically(&data_dir.path, SETTINGS_FILE_NAME, false, |current| {
                    let text = decode_text(current.unwrap_or_default(), &path)?;
                    let text = format_lines(&split_lines(text), changes);
                    let bytes = text.clone().into_bytes();
                    written_text = Some(text);
                    Ok(bytes)
                })
            }
            None => Err(NO_DATA_DIR_ERROR.to_owned()),
        };
        let text = written_text.unwrap_or_else(|| format_lines(&split_lines(&self.text), changes));
        match written {
            Ok(stamp) => {
                self.stamp = Some(stamp);
                self.error = None;
            }
            Err(error) => self.error = Some(error),
        }
        self.set_text(text);
    }

    fn change_registration(&mut self, change: fn() -> Result<(), String>) {
        if self.reads_os_registration {
            self.error = change().err();
            self.refresh_registration();
        }
    }

    fn set_text(&mut self, text: String) {
        let lines = split_lines(&text);
        self.values = calculate_values(self.os_defaults, &lines);
        self.invalid_values = format_invalid_values(self.os_defaults, &lines);
        self.text = text;
    }

    fn find_crashes_dir(&self) -> Option<PathBuf> {
        let data_dir = self.data_dir.as_ref()?;
        Some(data_dir.path.join(CRASHES_DIR_NAME))
    }
}

#[derive(PartialEq)]
pub struct CrashReports {
    pub count: usize,
    pub latest: PathBuf,
}

#[derive(Copy, Clone, Debug, PartialEq)]
pub enum SettingsAction {
    ToggleSmoothScroll,
    DecreaseWheelLines,
    IncreaseWheelLines,
    JumpToClickedSpot,
    ScrollByPage,
    UseSystemScroll,
    ShowHomeOnLastTab,
    ShowHomeOnEveryTab,
    NeverShowHome,
    AutoHideAddressBar,
    AlwaysShowAddressBar,
    FetchSymbolsOnFault,
    FetchSymbolsOnLoad,
    Register,
    Unregister,
    OpenLatestCrashReport,
    OpenCrashReports,
    OpenDataDir,
}

struct KeyChange<'a> {
    key: &'a str,
    value: Option<&'a str>,
}

fn decode_text<'a>(bytes: &'a [u8], path: &Path) -> Result<&'a str, String> {
    str::from_utf8(bytes)
        .map_err(|_| format!("cannot read {}: the text is not UTF-8", path.display()))
}

fn split_lines(text: &str) -> Vec<&str> {
    let text = text.strip_prefix(BYTE_ORDER_MARK).unwrap_or(text);
    text.lines().collect()
}

fn format_lines(lines: &[&str], changes: &[KeyChange]) -> String {
    let mut text = String::new();
    for (index, line) in lines.iter().enumerate() {
        let line_key = read_key(line);
        let later = &lines[index + 1..];
        if line_key
            .is_some_and(|line_key| later.iter().any(|next| read_key(next) == Some(line_key)))
        {
            continue;
        }
        match changes.iter().find(|change| line_key == Some(change.key)) {
            Some(KeyChange {
                key,
                value: Some(value),
            }) => text.push_str(&format!("{key}{KEY_END}{value}\n")),
            Some(KeyChange { value: None, .. }) => {}
            None => {
                text.push_str(line);
                text.push('\n');
            }
        }
    }
    for change in changes {
        let is_new = !lines.iter().any(|line| read_key(line) == Some(change.key));
        if let Some(value) = change.value.filter(|_| is_new) {
            text.push_str(&format!("{}{KEY_END}{value}\n", change.key));
        }
    }
    text
}

fn read_key(line: &str) -> Option<&str> {
    if line.trim_start().starts_with(COMMENT_START) {
        return None;
    }
    line.split_once(KEY_END).map(|(key, _)| key.trim())
}

fn find_value<'a>(lines: &[&'a str], key: &str) -> Option<&'a str> {
    let line = lines
        .iter()
        .rev()
        .find(|line| read_key(line) == Some(key))?;
    line.split_once(KEY_END).map(|(_, value)| value.trim())
}

fn calculate_values(os_defaults: Settings, lines: &[&str]) -> Settings {
    let mut values = os_defaults;
    for key in KNOWN_KEYS {
        if let Some(value) = find_value(lines, key) {
            apply_value(&mut values, key, value);
        }
    }
    values
}

fn format_invalid_values(os_defaults: Settings, lines: &[&str]) -> Option<String> {
    let mut checked = os_defaults;
    let invalid: Vec<String> = KNOWN_KEYS
        .into_iter()
        .filter_map(|key| {
            let value = find_value(lines, key)?;
            let is_valid = apply_value(&mut checked, key, value);
            (!is_valid).then(|| format!("{key}{KEY_END}{value}"))
        })
        .collect();
    (!invalid.is_empty()).then(|| format!("{INVALID_VALUE_WARNING} {}", invalid.join(", ")))
}

fn apply_value(values: &mut Settings, key: &str, value: &str) -> bool {
    let scroll = &mut values.scroll;
    match key {
        SMOOTH_SCROLL_KEY if IS_SMOOTH_SCROLL_SETTABLE => {
            let Some(is_smooth) = parse_switch(value) else {
                return false;
            };
            scroll.is_smooth = is_smooth;
        }
        WHEEL_LINES_KEY => {
            let Some(wheel_step) = parse_wheel_step(value) else {
                return false;
            };
            scroll.wheel_step = wheel_step;
        }
        SCROLLBAR_TRACK_KEY => {
            let Some(track_pages) = parse_track(value) else {
                return false;
            };
            scroll.track_pages = track_pages;
        }
        CLOSE_LAST_VIEW_KEY => {
            let Some(close_last_view) = parse_close_last_view(value) else {
                return false;
            };
            values.close_last_view = close_last_view;
        }
        ADDRESS_BAR_KEY => {
            let Some(always_shows_address_bar) = parse_address_bar(value) else {
                return false;
            };
            values.always_shows_address_bar = always_shows_address_bar;
        }
        SYMBOL_FETCH_KEY => {
            let Some(fetches_symbols_on_load) = parse_symbol_fetch(value) else {
                return false;
            };
            values.fetches_symbols_on_load = fetches_symbols_on_load;
        }
        _ => {}
    }
    true
}

fn parse_switch(value: &str) -> Option<bool> {
    match value {
        ON => Some(true),
        OFF => Some(false),
        _ => None,
    }
}

fn parse_wheel_step(value: &str) -> Option<WheelStep> {
    if value == PAGE {
        return Some(WheelStep::Page);
    }
    let lines: u32 = value.parse().ok()?;
    (1..=MAX_WHEEL_LINES)
        .contains(&lines)
        .then_some(WheelStep::Lines(lines))
}

fn parse_track(value: &str) -> Option<bool> {
    match value {
        PAGE => Some(true),
        SPOT => Some(false),
        _ => None,
    }
}

fn parse_close_last_view(value: &str) -> Option<CloseLastView> {
    match value {
        HOME_ON_LAST_TAB => Some(CloseLastView::HomeOnLastTab),
        HOME_ON_EVERY_TAB => Some(CloseLastView::HomeOnEveryTab),
        CLOSE => Some(CloseLastView::Close),
        _ => None,
    }
}

fn parse_address_bar(value: &str) -> Option<bool> {
    match value {
        ALWAYS => Some(true),
        AUTO_HIDE => Some(false),
        _ => None,
    }
}

fn parse_symbol_fetch(value: &str) -> Option<bool> {
    match value {
        ON_LOAD => Some(true),
        ON_FAULT => Some(false),
        _ => None,
    }
}

fn format_wheel_step(step: WheelStep) -> String {
    match step {
        WheelStep::Lines(lines) => lines.to_string(),
        WheelStep::Page => PAGE.to_owned(),
    }
}

fn decrease_wheel_step(step: WheelStep) -> WheelStep {
    match step {
        WheelStep::Lines(lines) => {
            WheelStep::Lines(lines.saturating_sub(1).clamp(1, MAX_WHEEL_LINES))
        }
        WheelStep::Page => WheelStep::Lines(MAX_WHEEL_LINES),
    }
}

fn increase_wheel_step(step: WheelStep) -> WheelStep {
    match step {
        WheelStep::Lines(lines) if lines < MAX_WHEEL_LINES => WheelStep::Lines(lines + 1),
        WheelStep::Lines(_) | WheelStep::Page => WheelStep::Page,
    }
}

fn find_crash_reports(dir: &Path) -> Option<CrashReports> {
    let names: Vec<String> = fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|file_type| file_type.is_file()))
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| name.starts_with(CRASH_REPORT_PREFIX) && name.ends_with(CRASH_REPORT_SUFFIX))
        .collect();
    let latest = names
        .iter()
        .max_by_key(|name| (parse_report_seconds(name), name.as_str()))?;
    Some(CrashReports {
        count: names.len(),
        latest: dir.join(latest),
    })
}

fn parse_report_seconds(name: &str) -> u64 {
    name.strip_prefix(CRASH_REPORT_PREFIX)
        .and_then(|rest| rest.split_once(REPORT_SECONDS_END))
        .and_then(|(seconds, _)| seconds.parse().ok())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::data_dir::tests::TempDir;

    const OS_DEFAULTS: Settings = Settings {
        scroll: ScrollPreferences {
            is_smooth: true,
            wheel_step: WheelStep::Lines(3),
            track_pages: false,
        },
        close_last_view: CloseLastView::HomeOnLastTab,
        always_shows_address_bar: false,
        fetches_symbols_on_load: false,
    };

    fn read_settings(dir: &TempDir) -> SettingsState {
        let data_dir = DataDir {
            path: dir.path.clone(),
            source: "--data-dir",
        };
        SettingsState::read(OS_DEFAULTS, Some(data_dir))
    }

    fn read_stamp(dir: &TempDir) -> Option<FileStamp> {
        let metadata = fs::metadata(dir.path.join(SETTINGS_FILE_NAME)).unwrap();
        Some(FileStamp::from_metadata(&metadata))
    }

    fn delete_key(state: &mut SettingsState, key: &str) {
        state.write_keys(&[KeyChange { key, value: None }]);
    }

    #[test]
    fn the_last_line_of_a_key_wins_and_a_value_out_of_range_keeps_the_os_value() {
        let dir = TempDir::create("settings-read");
        let text = "\u{feff}# wheel_lines=7\r\nwheel_lines=2\nwheel_lines=5\r\nsmooth_scroll=maybe\nscrollbar_track = page\n";
        fs::write(dir.path.join(SETTINGS_FILE_NAME), text).unwrap();
        let state = read_settings(&dir);
        assert!(matches!(
            state.values.scroll.wheel_step,
            WheelStep::Lines(5)
        ));
        assert!(state.values.scroll.is_smooth);
        assert!(state.values.scroll.track_pages);
        assert_eq!(state.stamp, read_stamp(&dir));
        let warning = format!("{INVALID_VALUE_WARNING} smooth_scroll=maybe");
        assert_eq!(
            state.get_banner(),
            IS_SMOOTH_SCROLL_SETTABLE.then_some(warning.as_str())
        );
        let read_values = |text: &str| calculate_values(OS_DEFAULTS, &split_lines(text)).scroll;
        assert!(matches!(
            read_values("wheel_lines = 10").wheel_step,
            WheelStep::Lines(10)
        ));
        assert!(matches!(
            read_values("wheel_lines=page").wheel_step,
            WheelStep::Page
        ));
        assert!(matches!(
            read_values("wheel_lines=0").wheel_step,
            WheelStep::Lines(3)
        ));
        assert!(matches!(
            read_values("wheel_lines=11").wheel_step,
            WheelStep::Lines(3)
        ));
        assert!(!read_values("scrollbar_track=left").track_pages);
        assert_eq!(
            read_values("smooth_scroll=off").is_smooth,
            !IS_SMOOTH_SCROLL_SETTABLE
        );
    }

    #[test]
    fn an_empty_file_means_no_changes_and_stays_on_disk_when_its_last_key_goes() {
        let dir = TempDir::create("settings-empty");
        let path = dir.path.join(SETTINGS_FILE_NAME);
        fs::write(&path, "").unwrap();
        let mut state = read_settings(&dir);
        assert!(matches!(
            state.values.scroll.wheel_step,
            WheelStep::Lines(3)
        ));
        assert_eq!(state.stamp, read_stamp(&dir));
        state.write_key(WHEEL_LINES_KEY, "7");
        assert_eq!(fs::read_to_string(&path).unwrap(), "wheel_lines=7\n");
        assert!(matches!(
            state.values.scroll.wheel_step,
            WheelStep::Lines(7)
        ));
        assert_eq!(state.stamp, read_stamp(&dir));
        delete_key(&mut state, WHEEL_LINES_KEY);
        assert_eq!(fs::read(&path).unwrap(), b"");
        assert!(matches!(
            state.values.scroll.wheel_step,
            WheelStep::Lines(3)
        ));
        assert_eq!(state.stamp, read_stamp(&dir));
        assert!(state.get_banner().is_none());
    }

    #[test]
    fn a_written_key_keeps_comments_and_unknown_keys_and_takes_the_changes_of_other_windows() {
        let dir = TempDir::create("settings-write");
        let path = dir.path.join(SETTINGS_FILE_NAME);
        let text = "\u{feff}# mine\r\nfuture_key=1\nwheel_lines=2\nfuture_key=2\nwheel_lines=4\n";
        fs::write(&path, text).unwrap();
        let mut state = read_settings(&dir);
        assert!(matches!(
            state.values.scroll.wheel_step,
            WheelStep::Lines(4)
        ));
        fs::write(&path, format!("{text}smooth_scroll=off\n")).unwrap();
        state.write_key(WHEEL_LINES_KEY, "page");
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "# mine\nfuture_key=2\nwheel_lines=page\nsmooth_scroll=off\n"
        );
        assert!(matches!(state.values.scroll.wheel_step, WheelStep::Page));
        assert_eq!(state.values.scroll.is_smooth, !IS_SMOOTH_SCROLL_SETTABLE);
        assert_eq!(state.stamp, read_stamp(&dir));
        delete_key(&mut state, SMOOTH_SCROLL_KEY);
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "# mine\nfuture_key=2\nwheel_lines=page\n"
        );
        assert!(state.values.scroll.is_smooth);
        assert!(state.get_banner().is_none());
    }

    #[test]
    fn a_change_that_cannot_be_saved_stays_in_memory_with_its_error() {
        let dir = TempDir::create("settings-unsaved");
        let path = dir.path.join(SETTINGS_FILE_NAME);
        let utf16: Vec<u8> = [0xFEFF]
            .into_iter()
            .chain("wheel_lines=5\r\n".encode_utf16())
            .flat_map(u16::to_le_bytes)
            .collect();
        fs::write(&path, &utf16).unwrap();
        let mut state = read_settings(&dir);
        assert!(state.get_banner().is_some());
        assert!(matches!(
            state.values.scroll.wheel_step,
            WheelStep::Lines(3)
        ));
        state.write_key(WHEEL_LINES_KEY, "7");
        assert!(state.get_banner().is_some());
        assert!(matches!(
            state.values.scroll.wheel_step,
            WheelStep::Lines(7)
        ));
        assert_eq!(fs::read(&path).unwrap(), utf16);
        let mut without_folder = SettingsState::read(OS_DEFAULTS, None);
        assert!(without_folder.get_banner().is_none());
        without_folder.write_key(WHEEL_LINES_KEY, "7");
        assert!(without_folder.get_banner().is_some());
        assert!(matches!(
            without_folder.values.scroll.wheel_step,
            WheelStep::Lines(7)
        ));
    }

    #[test]
    fn the_speed_buttons_pass_ten_on_their_way_to_page_and_back() {
        let dir = TempDir::create("settings-speed");
        let path = dir.path.join(SETTINGS_FILE_NAME);
        let os_page_lines = Settings {
            scroll: ScrollPreferences {
                wheel_step: WheelStep::Lines(15),
                ..OS_DEFAULTS.scroll
            },
            ..OS_DEFAULTS
        };
        let data_dir = DataDir {
            path: dir.path.clone(),
            source: "--data-dir",
        };
        let mut state = SettingsState::read(os_page_lines, Some(data_dir));
        let mut press = |action| {
            state.apply_action(action);
            fs::read_to_string(&path).unwrap()
        };
        assert_eq!(
            press(SettingsAction::DecreaseWheelLines),
            "wheel_lines=10\n"
        );
        assert_eq!(press(SettingsAction::DecreaseWheelLines), "wheel_lines=9\n");
        assert_eq!(
            press(SettingsAction::IncreaseWheelLines),
            "wheel_lines=10\n"
        );
        assert_eq!(
            press(SettingsAction::IncreaseWheelLines),
            "wheel_lines=page\n"
        );
        assert_eq!(
            press(SettingsAction::DecreaseWheelLines),
            "wheel_lines=10\n"
        );
        let mut in_memory = SettingsState::read(os_page_lines, None);
        in_memory.apply_action(SettingsAction::IncreaseWheelLines);
        assert!(matches!(
            in_memory.values.scroll.wheel_step,
            WheelStep::Page
        ));
    }

    #[test]
    fn use_system_settings_removes_the_scroll_keys_in_one_write_and_names_an_invalid_value() {
        let dir = TempDir::create("settings-system");
        let path = dir.path.join(SETTINGS_FILE_NAME);
        let text = "# mine\nwheel_lines=20\nfuture_key=1\nscrollbar_track=left\n";
        fs::write(&path, text).unwrap();
        let mut state = read_settings(&dir);
        assert_eq!(
            state.get_banner().unwrap(),
            "Invalid value in settings.cfg, default used for wheel_lines=20, scrollbar_track=left"
        );
        assert!(state.has_scroll_keys());
        state.apply_action(SettingsAction::ScrollByPage);
        assert!(state.values.scroll.track_pages);
        assert_eq!(
            state.get_banner().unwrap(),
            "Invalid value in settings.cfg, default used for wheel_lines=20"
        );
        state.apply_action(SettingsAction::UseSystemScroll);
        assert_eq!(fs::read_to_string(&path).unwrap(), "# mine\nfuture_key=1\n");
        assert!(!state.has_scroll_keys());
        assert!(state.get_banner().is_none());
        assert!(!state.values.scroll.track_pages);
    }

    #[test]
    fn a_file_changed_by_another_window_is_read_once_and_a_removed_file_brings_back_the_os_values()
    {
        let dir = TempDir::create("settings-changed");
        let path = dir.path.join(SETTINGS_FILE_NAME);
        let mut state = read_settings(&dir);
        assert!(!state.read_changed_file());
        fs::write(&path, "wheel_lines=5\n").unwrap();
        assert!(state.read_changed_file());
        assert!(matches!(
            state.values.scroll.wheel_step,
            WheelStep::Lines(5)
        ));
        assert!(!state.read_changed_file());
        fs::write(&path, b"wheel_lines=\xff\xff\n").unwrap();
        assert!(state.read_changed_file());
        assert!(state.get_banner().is_some());
        assert!(matches!(
            state.values.scroll.wheel_step,
            WheelStep::Lines(5)
        ));
        fs::remove_file(&path).unwrap();
        assert!(state.read_changed_file());
        assert!(state.get_banner().is_none());
        assert!(matches!(
            state.values.scroll.wheel_step,
            WheelStep::Lines(3)
        ));
        assert!(!state.read_changed_file());
    }

    #[test]
    fn crash_reports_count_only_report_files_and_name_the_newest_by_its_seconds() {
        let dir = TempDir::create("settings-crashes");
        let mut state = read_settings(&dir);
        assert!(!state.scan_crash_reports());
        assert!(state.crashes.is_none());
        let crashes = dir.path.join(CRASHES_DIR_NAME);
        fs::create_dir_all(crashes.join("nak-crash-900-1.txt")).unwrap();
        fs::write(crashes.join("notes.txt"), "").unwrap();
        fs::write(crashes.join("nak-crash-100-7.txt"), "").unwrap();
        fs::write(crashes.join("nak-crash-20-9.txt"), "").unwrap();
        assert!(state.scan_crash_reports());
        let reports = state.crashes.as_ref().unwrap();
        assert_eq!(reports.count, 2);
        assert_eq!(reports.latest, crashes.join("nak-crash-100-7.txt"));
        assert!(!state.scan_crash_reports());
    }

    #[test]
    fn the_tab_and_guest_keys_live_beside_the_scroll_keys_and_an_invalid_value_is_named() {
        let dir = TempDir::create("settings-tabs");
        let path = dir.path.join(SETTINGS_FILE_NAME);
        let text = "close_last_view=home_on_every_tab\naddress_bar=always\nsymbol_fetch=on_load\n";
        fs::write(&path, text).unwrap();
        let mut state = read_settings(&dir);
        assert_eq!(state.values.close_last_view, CloseLastView::HomeOnEveryTab);
        assert!(state.values.always_shows_address_bar);
        assert!(state.values.fetches_symbols_on_load);
        assert!(!state.has_scroll_keys());

        state.apply_action(SettingsAction::NeverShowHome);
        state.apply_action(SettingsAction::AutoHideAddressBar);
        state.apply_action(SettingsAction::FetchSymbolsOnFault);
        assert_eq!(state.values.close_last_view, CloseLastView::Close);
        assert!(!state.values.always_shows_address_bar);
        assert!(!state.values.fetches_symbols_on_load);
        state.apply_action(SettingsAction::ShowHomeOnLastTab);
        state.apply_action(SettingsAction::ScrollByPage);
        state.apply_action(SettingsAction::UseSystemScroll);
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "close_last_view=home_on_last_tab\naddress_bar=auto_hide\nsymbol_fetch=on_fault\n"
        );
        assert!(state.get_banner().is_none());

        let text = "close_last_view=sometimes\naddress_bar=maybe\nsymbol_fetch=never\n";
        fs::write(&path, text).unwrap();
        assert!(state.read_changed_file());
        assert_eq!(state.values.close_last_view, CloseLastView::HomeOnLastTab);
        assert!(!state.values.always_shows_address_bar);
        assert!(!state.values.fetches_symbols_on_load);
        assert_eq!(
            state.get_banner().unwrap(),
            "Invalid value in settings.cfg, default used for close_last_view=sometimes, address_bar=maybe, symbol_fetch=never"
        );
    }
}
