//! The sparse `settings.cfg` is shared with other builds, so every write keeps the comments and the keys this build
//! does not know, and every value is recalculated from the OS defaults plus the keys of the file.
#![forbid(unsafe_code)]

use std::fmt::Write as _;
use std::fs;
use std::io::ErrorKind;
use std::mem;
use std::path::{Path, PathBuf};
use std::ptr;

use nak_abi::nak_file::is_forbidden_metadata_char;

use crate::data_dir::{
    CRASH_REPORT_PREFIX, CRASH_REPORT_SUFFIX, CRASHES_DIR_NAME, DRAFTS_DIR_NAME, DataDir, DataDirSignals, FileStamp,
    SeenFile, THEMES_DIR_NAME, copy_data_dir, create_data_dir, format_file_error, is_unused_data_dir,
    move_data_dir_aside, read_stamped_file, remove_mark_of_web, update_atomically,
};
use crate::net::RemoteAddress;
use crate::os::associations::{Registration, read_registration, register, unregister};
use crate::os::files::open_in_shell;
use crate::os::install::{InstallChoices, InstallRequest, Installation, read_installation, uninstall};
use crate::scale::{DEFAULT_ZOOM_PCT, ZOOM_STEPS, calculate_nearest_zoom_step};
use crate::scroll::{ScrollPreferences, WheelStep};
use crate::theme::{
    GRAYS, MAX_NAME_BYTES, MAX_THEME_FILE_BYTES, MAX_THEME_FILES, MISNAMED_THEME_SUFFIX, PALETTE_SLOTS,
    THEME_FILE_SUFFIX, THEME_SLOTS, THEMES, Theme, build_theme_id, find_theme_name, format_palette_const,
    format_theme_file, is_theme_name, keep_theme, parse_theme_file, parse_typed_color,
};
use crate::update::UpdateStatus;

const SETTINGS_FILE_NAME: &str = "settings.cfg";
const SMOOTH_SCROLL_KEY: &str = "smooth_scroll";
const WHEEL_LINES_KEY: &str = "wheel_lines";
const SCROLLBAR_TRACK_KEY: &str = "scrollbar_track";
const CLOSE_LAST_VIEW_KEY: &str = "close_last_view";
const ADDRESS_BAR_KEY: &str = "address_bar";
const SYMBOL_FETCH_KEY: &str = "symbol_fetch";
const DEFAULT_ZOOM_KEY: &str = "default_zoom";
const UI_ZOOM_KEY: &str = "ui_zoom";
const CTRL_WHEEL_ZOOM_KEY: &str = "ctrl_wheel_zoom";
const TAB_DOTS_KEY: &str = "tab_dots";
const DEFAULT_SEARCH_URL_KEY: &str = "default_search_url";
const PICTURE_MEMORY_KEY: &str = "picture_memory";
const THEME_KEY: &str = "theme";
const APP_THEME_KEY: &str = "app_theme";
const KNOWN_KEYS: [&str; 14] = [
    SMOOTH_SCROLL_KEY,
    WHEEL_LINES_KEY,
    SCROLLBAR_TRACK_KEY,
    CLOSE_LAST_VIEW_KEY,
    ADDRESS_BAR_KEY,
    SYMBOL_FETCH_KEY,
    DEFAULT_ZOOM_KEY,
    UI_ZOOM_KEY,
    CTRL_WHEEL_ZOOM_KEY,
    TAB_DOTS_KEY,
    DEFAULT_SEARCH_URL_KEY,
    PICTURE_MEMORY_KEY,
    THEME_KEY,
    APP_THEME_KEY,
];
/// Prefix of the key for an app that keeps its colors, followed by its id. The value is its name. Kept outside
/// `KNOWN_KEYS`, so resetting to defaults preserves it.
const KEEP_COLORS_KEY_START: &str = "keep_colors.";
/// Outside `KNOWN_KEYS`, so a reset to the defaults does not bring the question of the first start back.
const FIRST_RUN_KEY: &str = "first_run_answered";
/// Outside `KNOWN_KEYS`, so a reset to the defaults does not turn the daily check of updates back on.
const CHECK_UPDATES_KEY: &str = "check_updates";
const ANSWERED: &str = "true";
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
const SAME_AS_NAK: &str = "same_as_nak";
const MAX_WHEEL_LINES: u32 = 10;
const BYTES_PER_MIB: usize = 1 << 20;
const DEFAULT_PICTURE_MEMORY_BYTES: usize = 512 << 20;
/// The value of `theme` an older nak wrote for the theme of the OS, read as the default theme.
const FORMER_SYSTEM_THEME: &str = "system";
const UNNAMED_THEME_ID: &str = "theme";
const UNNAMED_THEME_IDS: u32 = 1000;
const MAX_DRAFT_ENTRIES: usize = 2 * MAX_THEME_FILES;
const DRAFT_NOT_SAVED: &str = "Draft not saved: ";
const DRAFT_HISTORY_STEPS: usize = 60;
/// The zooms an older nak wrote to settings.cfg that left `ZOOM_STEPS` on 2026-12-02, read as the nearest step.
const FORMER_ZOOM_STEPS: [u16; 5] = [67, 75, 125, 250, 300];
const BYTE_ORDER_MARK: char = '\u{feff}';
const COMMENT_START: char = '#';
const KEY_END: char = '=';
const REPORT_SECONDS_END: char = '-';
const NO_DATA_DIR_ERROR: &str = "cannot save the change: nak found no data folder";
const INVALID_VALUE_WARNING: &str = "Invalid value in settings.cfg, default used for";
pub const PICTURE_MEMORY_STEPS: [usize; 5] = [64 << 20, 128 << 20, 256 << 20, 512 << 20, 1 << 30];
#[cfg(windows)]
pub const SAVES_BESIDE_EXE_LABEL: &str = "Save settings next to nak.exe";
#[cfg(target_os = "linux")]
pub const SAVES_BESIDE_EXE_LABEL: &str = "Save settings next to nak";

#[rustfmt::skip]
#[derive(Clone)]
pub struct Settings {
    pub scroll                   : ScrollPreferences,
    pub close_last_view          : CloseLastView,
    pub always_shows_address_bar : bool,
    pub fetches_symbols_on_load  : bool,
    /// The zoom of a page that the user has not zoomed, one of `ZOOM_STEPS`.
    pub default_zoom_pct         : u16,
    pub ui_zoom_pct              : u16,
    pub zooms_with_wheel         : bool,
    pub shows_tab_dots           : bool,
    pub search_url               : Option<RemoteAddress>,
    /// The limit of the copies of the pictures by path of every View of a window, one of `PICTURE_MEMORY_STEPS`.
    pub picture_memory_bytes     : usize,
    pub checks_updates           : bool,
    /// The picked theme, `None` for the default one.
    pub theme                    : Option<&'static Theme>,
    pub app_theme                : AppTheme,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            scroll: ScrollPreferences::default(),
            close_last_view: CloseLastView::default(),
            always_shows_address_bar: false,
            fetches_symbols_on_load: false,
            default_zoom_pct: DEFAULT_ZOOM_PCT,
            ui_zoom_pct: DEFAULT_ZOOM_PCT,
            zooms_with_wheel: true,
            shows_tab_dots: true,
            search_url: None,
            picture_memory_bytes: DEFAULT_PICTURE_MEMORY_BYTES,
            checks_updates: true,
            theme: None,
            app_theme: AppTheme::Off,
        }
    }
}

/// Theme used to recolor apps.
#[derive(Copy, Clone, Debug, PartialEq)]
pub enum AppTheme {
    Off,
    SameAsNak,
    Picked(&'static Theme),
}

/// An app that keeps its author's colors under every `AppTheme`.
pub struct KeptApp {
    /// App identifier returned by `View::calculate_app_color_id`.
    pub id: String,
    pub name: String,
}

#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub enum CloseLastView {
    #[default]
    HomeOnLastTab,
    HomeOnEveryTab,
    Close,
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
    ShowHomeOnLastTab,
    ShowHomeOnEveryTab,
    NeverShowHome,
    AutoHideAddressBar,
    AlwaysShowAddressBar,
    FetchSymbolsOnFault,
    FetchSymbolsOnLoad,
    SetPictureMemory(usize),
    SetDefaultZoom(u16),
    SetUiZoom(u16),
    ToggleWheelZoom,
    ToggleTabDots,
    /// The id of a theme of nak or of a theme file.
    SetTheme(&'static str),
    SetAppTheme(AppTheme),
    /// Removes the app at this index in `SettingsState::kept_apps`.
    RemoveKeptApp(usize),
    PickDraftColor(usize),
    StartDraft(&'static Theme),
    SetDraftForNak(bool),
    /// The id of the theme the draft started from.
    DeleteDraft(&'static str),
    /// The id of the theme the draft started from.
    OpenDraft(&'static str),
    SaveDraft,
    OverwriteDraft,
    ConfirmReplace,
    CancelReplace,
    /// The Shell puts `SettingsState::format_draft` on the clipboard.
    CopyDraft,
    Register,
    Unregister,
    Install,
    ReplaceInstalled,
    Uninstall,
    MoveDataDir,
    ToggleInstallShortcut,
    ToggleInstallRegisters,
    ToggleSavesBesideExe,
    TogglePortableRegisters,
    ChooseInstall,
    ChoosePortable,
    UseHeldDataDir,
    StartClean,
    OpenLatestCrashReport,
    OpenCrashReports,
    OpenDataDir,
    ResetToDefaults,
    ToggleCheckUpdates,
    CheckForUpdates,
    InstallUpdate,
    Restart,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchDraft {
    pub text: String,
    pub refusal: Option<String>,
}

/// The theme under edit on the Themes page, a copy of the theme of nak made at the first edit.
#[rustfmt::skip]
pub struct ThemeDraft {
    /// The theme under edit with its name, its mode and the theme it started from.
    pub edited     : StoredDraft,
    /// The row the picker edits, an index of `Theme::list_colors`.
    pub picked     : usize,
    /// The text as typed in the field of the picked row while that field has the focus, which may be no color.
    pub typed      : Option<String>,
    /// The result of the last Save or Copy, or the failure of the last write of a draft.
    pub message    : Option<DraftMessage>,
    /// Whether a color changed since the theme was last stored as a draft.
    pub has_change : bool,
    pub replacing  : Option<SaveTarget>,
}

impl ThemeDraft {
    // Puts the editor on `edited`, a theme or a stored draft
    fn open(&mut self, edited: StoredDraft) {
        self.edited = edited;
        self.typed = None;
        self.has_change = false;
        self.follow_mode();
    }

    // The palette of an app has no row for the colors of nak, so they follow the palette and the pick leaves them
    fn follow_mode(&mut self) {
        if !self.edited.is_for_nak {
            self.edited.theme.follow_palette();
            if self.picked >= PALETTE_SLOTS {
                self.picked = 0;
            }
        }
    }
}

/// A theme under edit that differs from the theme it started from, kept as `<start id>.theme` in the drafts folder.
#[derive(Clone, PartialEq)]
pub struct StoredDraft {
    /// The id of the theme whose colors the draft started from.
    pub start_id: &'static str,
    pub name: String,
    pub theme: Theme,
    /// When `false`, the editor shows only the 17 app palette colors and gives the colors of nak the values of
    /// `Theme::new`.
    pub is_for_nak: bool,
}

impl StoredDraft {
    // `start` before a change, with the name of a new theme
    fn from_theme(start: &'static Theme, is_for_nak: bool) -> Self {
        Self {
            start_id: start.id,
            name: start.format_copy_name(),
            theme: Theme {
                id: "",
                name: "",
                ..*start
            },
            is_for_nak,
        }
    }

    // The palette mode has no row for the colors of nak, so a theme opened in it does not differ by them
    fn differs_from(&self, start: &Theme) -> bool {
        let slots = if self.is_for_nak { THEME_SLOTS } else { PALETTE_SLOTS };
        start.list_colors()[..slots] != self.theme.list_colors()[..slots]
    }
}

/// What made a step of the page history, which decides whether it is a step, goes on the step before it or changes a
/// stored draft.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum StepSource {
    /// A card or a mode that shows a theme and leaves the stored drafts as they are.
    Shown,
    /// The release of a drag of the picker or a mode switch that gave other colors, one step each.
    Single,
    /// A letter typed in the hex field of this row. It goes on the step of the letter before it in the same focus.
    Typed(usize),
    /// A press of a key on the part of the picker with this id.
    Key(u64),
    /// A repeat of a held key on that part, which goes on the step of its press.
    KeyRepeat(u64),
    /// The x of the draft of the theme with this id, or a Save that takes its place. A step each time.
    Removed(&'static str),
}

/// The part of the preview or the row of the color list under the pointer on the Themes page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DraftLit {
    /// The number of a part of the preview. The rows of its colors get a fill.
    Part(usize),
    /// A row of `Theme::list_colors`. The parts of the preview that draw with its color get a ring.
    Row(usize),
}

pub struct DraftMessage {
    pub text: String,
    pub is_refusal: bool,
}

pub struct SaveTarget {
    pub name: String,
    pub id: String,
    /// File name in the themes folder, preserving the case of an existing file.
    pub file_name: String,
    pub replaces_file: bool,
}

#[rustfmt::skip]
pub struct FirstRun {
    pub install_dir         : PathBuf,
    pub install_data_dir    : PathBuf,
    pub adds_shortcut       : bool,
    pub registers_installed : bool,
    /// `None` when `--data-dir` or `NAK_DATA_DIR` names the data folder, which then keeps the answer.
    pub saves_beside_exe    : Option<bool>,
    pub registers_portable  : bool,
    pub error               : Option<String>,
}

impl FirstRun {
    pub fn new(install_dir: PathBuf, install_data_dir: PathBuf, is_data_dir_named: bool) -> Self {
        Self {
            install_dir,
            install_data_dir,
            adds_shortcut: false,
            registers_installed: true,
            saves_beside_exe: (!is_data_dir_named).then_some(true),
            registers_portable: false,
            error: None,
        }
    }

    fn flip_switch(&mut self, action: SettingsAction) {
        match action {
            SettingsAction::ToggleInstallShortcut => self.adds_shortcut = !self.adds_shortcut,
            SettingsAction::ToggleInstallRegisters => self.registers_installed = !self.registers_installed,
            SettingsAction::ToggleSavesBesideExe => self.saves_beside_exe = self.saves_beside_exe.map(|saves| !saves),
            SettingsAction::TogglePortableRegisters => self.registers_portable = !self.registers_portable,
            _ => {}
        }
    }
}

pub struct HeldDataDir {
    pub data_dir: DataDir,
    pub signals: DataDirSignals,
    pub move_target: Option<DataDir>,
    pub first_run: Option<FirstRun>,
}

#[rustfmt::skip]
#[derive(Default)]
pub struct SettingsState {
    pub values          : Settings,
    pub kept_apps       : Vec<KeptApp>,
    /// The zoom a drag on a zoom slider of the settings page shows until the release applies it.
    pub dragged_zoom    : Option<SettingsAction>,
    pub search_draft    : Option<SearchDraft>,
    pub theme_draft     : Option<ThemeDraft>,
    /// The drafts of the drafts folder, one per theme a draft started from.
    pub stored_drafts   : Vec<StoredDraft>,
    pub draft_lit       : Option<DraftLit>,

    pub data_dir        : Option<DataDir>,
    pub move_target     : Option<DataDir>,
    pub held_data_dir   : Option<HeldDataDir>,
    pub first_run       : Option<FirstRun>,
    /// The error of the last write of the saved keys, which a later write that passes clears.
    pub pin_store_error : Option<String>,

    pub registration    : Registration,
    pub installation    : Installation,
    /// The error of the last Replace, which the banner of the home page shows beside its button.
    pub replace_error   : Option<String>,
    /// Whether the state reads and changes the registration and the installation of nak on the system.
    pub uses_system     : bool,
    pub update          : UpdateStatus,
    pub crashes         : Option<CrashReports>,
    /// The themes of the files in the themes folder at the last scan, in the order of their cards.
    pub file_themes     : Vec<&'static Theme>,
    pub refused_themes  : Vec<String>,
    /// A line for each theme file of the last scan that draws a color with less than its least contrast.
    pub low_contrasts   : Vec<String>,

    // @INVARIANT One address per distinct value of a theme file. The Shell sees no theme change after rescanning
    // unchanged files, and such a scan leaks no bytes
    kept_themes    : Vec<&'static Theme>,
    /// The kept value of the theme under edit while the whole window shows it, set by `follow_edited_theme`.
    window_draft   : Option<&'static Theme>,
    theme_listing  : Vec<ThemeFile>,
    os_defaults    : Settings,
    seen_file      : SeenFile,
    text           : String,
    error          : Option<String>,
    invalid_values : Option<String>,
    draft_history  : Box<DraftHistory>,
}

impl SettingsState {
    pub fn read(os_defaults: Settings, data_dir: Option<DataDir>) -> Self {
        let mut state = Self {
            values: os_defaults.clone(),
            data_dir,
            os_defaults,
            ..Self::default()
        };
        state.error = state.read_file().err();
        state.read_stored_drafts();
        state
    }

    /// The theme nak draws with, the theme under edit while the window shows it, else the picked one, else Slate.
    pub fn theme(&self) -> &'static Theme {
        self.window_draft.or(self.values.theme).unwrap_or_default()
    }

    /// Returns the theme applied to `app`, or `None` when it keeps its author's colors. `app` is the id from
    /// `View::calculate_app_color_id`.
    pub fn find_app_theme(&self, app: &str) -> Option<&'static Theme> {
        match self.values.app_theme {
            _ if self.keeps_app_colors(app) => None,
            AppTheme::Off => None,
            AppTheme::SameAsNak => Some(self.theme()),
            AppTheme::Picked(theme) => Some(theme),
        }
    }

    pub fn keeps_app_colors(&self, app: &str) -> bool {
        self.kept_apps.iter().any(|kept| kept.id == app)
    }

    /// Toggles whether `app` keeps its author's colors.
    // A file name can contain a line break, which would split the settings.cfg entry
    pub fn toggle_app_colors(&mut self, app: &str, name: &str) {
        let name = name.replace(is_forbidden_metadata_char, "");
        self.write_keys(&[KeyChange {
            key: &format!("{KEEP_COLORS_KEY_START}{app}"),
            value: (!self.keeps_app_colors(app)).then_some(&name),
        }]);
    }

    /// The theme whose card has the ring in Settings.
    pub fn picked_theme(&self) -> &'static Theme {
        self.values.theme.unwrap_or_default()
    }

    /// The id of the theme whose card or whose draft card has the ring in the editor.
    pub fn draft_start_id(&self) -> &'static str {
        (self.theme_draft.as_ref()).map_or(self.picked_theme().id, |draft| draft.edited.start_id)
    }

    /// The theme the editor shows with its name and its mode. `None` stands for the picked theme with no change.
    pub fn find_edited_draft(&self) -> Option<&StoredDraft> {
        let draft = self.theme_draft.as_ref().map(|draft| &draft.edited);
        draft.or_else(|| self.find_opening_draft())
    }

    /// Whether the editor shows the stored draft of its theme, so the card of the draft has the ring.
    pub fn shows_stored_draft(&self) -> bool {
        match &self.theme_draft {
            Some(draft) => {
                self.is_draft_changed() && find_stored_draft(&self.stored_drafts, draft.edited.start_id).is_some()
            }
            None => self.find_opening_draft().is_some(),
        }
    }

    // A palette writes 17 colors, so «Overwrite» stays with the mode for nak and keeps the colors of nak of the file
    pub fn find_overwritten_theme(&self) -> Option<&'static Theme> {
        let edited = self.find_edited_draft().filter(|edited| edited.is_for_nak)?;
        let start = self.file_themes.iter().find(|theme| theme.id == edited.start_id)?;
        edited.differs_from(start).then_some(*start)
    }

    /// Whether the theme under edit differs from the theme it started from, enabling Save.
    pub fn has_unsaved_colors(&self) -> bool {
        let edited = self.find_edited_draft();
        edited.is_some_and(|edited| {
            self.find_theme(edited.start_id)
                .is_none_or(|start| edited.differs_from(start))
        })
    }

    pub fn is_replacing(&self) -> bool {
        (self.theme_draft.as_ref()).is_some_and(|draft| draft.replacing.is_some())
    }

    /// The themes with a card in Settings and in the editor, in the order of their cards.
    pub fn list_theme_cards(&self) -> impl Iterator<Item = &'static Theme> {
        list_theme_cards(&self.file_themes)
    }

    pub fn list_themes(&self) -> impl Iterator<Item = &'static Theme> {
        list_themes(&self.file_themes)
    }

    pub fn find_theme(&self, id: &str) -> Option<&'static Theme> {
        find_theme(&self.file_themes, id)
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
            SettingsAction::ShowHomeOnLastTab => {
                self.write_key(CLOSE_LAST_VIEW_KEY, HOME_ON_LAST_TAB);
            }
            SettingsAction::ShowHomeOnEveryTab => {
                self.write_key(CLOSE_LAST_VIEW_KEY, HOME_ON_EVERY_TAB);
            }
            SettingsAction::NeverShowHome => self.write_key(CLOSE_LAST_VIEW_KEY, CLOSE),
            SettingsAction::SetTheme(id) => self.write_key(THEME_KEY, id),
            SettingsAction::SetAppTheme(app_theme) => {
                let value = match app_theme {
                    AppTheme::Off => OFF,
                    AppTheme::SameAsNak => SAME_AS_NAK,
                    AppTheme::Picked(theme) => theme.id,
                };
                self.write_key(APP_THEME_KEY, value);
            }
            SettingsAction::RemoveKeptApp(at) => {
                if let Some(id) = self.kept_apps.get(at).map(|kept| kept.id.clone()) {
                    self.toggle_app_colors(&id, "");
                }
            }
            SettingsAction::PickDraftColor(slot) => {
                let draft = self.start_draft();
                draft.picked = slot;
                draft.typed = None;
            }
            SettingsAction::StartDraft(start) => self.open_theme(start),
            SettingsAction::OpenDraft(start_id) => {
                if let Some(stored) = find_stored_draft(&self.stored_drafts, start_id).cloned() {
                    self.open_draft(stored);
                }
            }
            SettingsAction::DeleteDraft(start_id) => {
                let is_shown = self.draft_start_id() == start_id && self.shows_stored_draft();
                let is_for_nak = self.start_draft().edited.is_for_nak;
                if let Some(start) = self.find_theme(start_id).filter(|_| is_shown) {
                    self.start_draft().open(StoredDraft::from_theme(start, is_for_nak));
                }
                self.record_draft_step(StepSource::Removed(start_id));
            }
            SettingsAction::SetDraftForNak(is_for_nak) => {
                let is_shown = self.shows_stored_draft();
                let draft = self.start_draft();
                draft.edited.is_for_nak = is_for_nak;
                draft.typed = None;
                draft.follow_mode();
                // A theme shown as it is keeps its stored draft, unless the mode gave it other colors
                let source = match is_shown || self.is_draft_changed() {
                    true => StepSource::Single,
                    false => StepSource::Shown,
                };
                self.record_draft_step(source);
            }
            SettingsAction::SaveDraft => {
                let target = self.find_save_target();
                self.save_or_ask(target);
            }
            SettingsAction::OverwriteDraft => {
                if let Some(start) = self.find_overwritten_theme() {
                    let target = self.find_file_target(start.name.to_owned(), start.id.to_owned());
                    self.save_or_ask(Ok(target));
                }
            }
            SettingsAction::ConfirmReplace => {
                if let Some(target) = self.start_draft().replacing.take() {
                    let saved = self.save_draft(&target);
                    self.show_save_result(saved);
                }
            }
            SettingsAction::CancelReplace => self.start_draft().replacing = None,
            SettingsAction::CopyDraft => {
                let draft = self.start_draft();
                let copied = if draft.edited.is_for_nak {
                    "the theme file text"
                } else {
                    "the palette as Rust code"
                };
                draft.message = Some(DraftMessage {
                    text: format!("Copied {copied}"),
                    is_refusal: false,
                });
            }
            SettingsAction::AutoHideAddressBar => self.write_key(ADDRESS_BAR_KEY, AUTO_HIDE),
            SettingsAction::AlwaysShowAddressBar => self.write_key(ADDRESS_BAR_KEY, ALWAYS),
            SettingsAction::FetchSymbolsOnFault => self.write_key(SYMBOL_FETCH_KEY, ON_FAULT),
            SettingsAction::FetchSymbolsOnLoad => self.write_key(SYMBOL_FETCH_KEY, ON_LOAD),
            SettingsAction::SetPictureMemory(bytes) => {
                self.write_key(PICTURE_MEMORY_KEY, &(bytes / BYTES_PER_MIB).to_string());
            }
            SettingsAction::SetDefaultZoom(zoom_pct) => {
                self.write_key(DEFAULT_ZOOM_KEY, &zoom_pct.to_string());
            }
            SettingsAction::SetUiZoom(zoom_pct) => {
                self.write_key(UI_ZOOM_KEY, &zoom_pct.to_string());
            }
            SettingsAction::ToggleWheelZoom => {
                let value = if self.values.zooms_with_wheel { OFF } else { ON };
                self.write_key(CTRL_WHEEL_ZOOM_KEY, value);
            }
            SettingsAction::ToggleTabDots => {
                let value = if self.values.shows_tab_dots { OFF } else { ON };
                self.write_key(TAB_DOTS_KEY, value);
            }
            SettingsAction::Register => self.change_system(register),
            SettingsAction::Unregister => self.change_system(unregister),
            // The Shell sends an install of the system to the updater thread, so only the answer is left here
            SettingsAction::Install | SettingsAction::ReplaceInstalled => self.finish_install(action, Ok(())),
            SettingsAction::ChooseInstall => {
                let answered = self
                    .find_first_run_answer_dir()
                    .map_or(Ok(()), |dir| write_first_run_answer(&dir));
                self.finish_install(action, answered);
            }
            SettingsAction::Uninstall => self.change_system(uninstall),
            SettingsAction::MoveDataDir => self.move_data_dir(),
            SettingsAction::ToggleInstallShortcut
            | SettingsAction::ToggleInstallRegisters
            | SettingsAction::ToggleSavesBesideExe
            | SettingsAction::TogglePortableRegisters => {
                if let Some(first_run) = &mut self.first_run {
                    first_run.flip_switch(action);
                }
            }
            SettingsAction::ChoosePortable => self.choose_portable(),
            SettingsAction::UseHeldDataDir => self.use_held_data_dir(),
            SettingsAction::StartClean => self.held_data_dir = None,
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
                    let opened = create_data_dir(&data_dir.path).and_then(|()| open_in_shell(&data_dir.path));
                    self.error = opened.err();
                }
            }
            SettingsAction::ResetToDefaults => {
                self.search_draft = None;
                self.write_keys(&KNOWN_KEYS.map(|key| KeyChange { key, value: None }));
            }
            SettingsAction::ToggleCheckUpdates => {
                let value = if self.values.checks_updates { OFF } else { ON };
                self.write_key(CHECK_UPDATES_KEY, value);
            }
            // The Shell hands these to the updater
            SettingsAction::CheckForUpdates | SettingsAction::InstallUpdate | SettingsAction::Restart => {}
        }
    }

    pub fn build_install_request(&self, action: SettingsAction) -> Option<InstallRequest> {
        if !self.uses_system {
            return None;
        }
        let (choices, answer_dir) = match (action, &self.first_run) {
            (SettingsAction::Install, _) => {
                let choices = InstallChoices {
                    adds_shortcut: true,
                    registers: true,
                };
                (choices, None)
            }
            (SettingsAction::ChooseInstall, Some(first_run)) => {
                let choices = InstallChoices {
                    adds_shortcut: first_run.adds_shortcut,
                    registers: first_run.registers_installed,
                };
                (choices, self.find_first_run_answer_dir())
            }
            (SettingsAction::ReplaceInstalled, _) => return Some(InstallRequest::Replace),
            _ => return None,
        };
        let after_install = answer_dir.map(|dir| {
            Box::new(move || write_first_run_answer(&dir)) as Box<dyn FnOnce() -> Result<(), String> + Send>
        });
        Some(InstallRequest::Install {
            choices,
            portable: self.find_portable_path().map(Path::to_path_buf),
            after_install,
        })
    }

    /// The answer of the first start goes after the copy of the `nak-data` folder, which skips a folder that holds
    /// settings.cfg.
    pub fn finish_install(&mut self, action: SettingsAction, installed: Result<(), String>) {
        match action {
            SettingsAction::Install | SettingsAction::ReplaceInstalled if self.uses_system => {
                self.error = installed.err();
                if action == SettingsAction::ReplaceInstalled {
                    self.replace_error.clone_from(&self.error);
                }
                self.refresh_system();
            }
            SettingsAction::ChooseInstall => {
                let Some(dir) = self.find_first_run_answer_dir() else {
                    return;
                };
                self.refresh_system();
                match installed {
                    Ok(()) => self.finish_first_run(&dir),
                    Err(error) => self.fail_first_run(error),
                }
            }
            _ => {}
        }
    }

    /// Updates the picked color in the draft. The whole window takes the color when `settle_draft` runs.
    pub fn set_draft_color(&mut self, rgba: u32) {
        let draft = self.start_draft();
        draft.typed = None;
        draft.has_change = true;
        draft.edited.theme.set_color(draft.picked, rgba);
        draft.follow_mode();
    }

    pub fn edit_draft_color(&mut self, text: String) {
        let draft = self.start_draft();
        let picked = draft.picked;
        let key = (draft.edited.theme.list_colors().get(picked)).map_or("", |&(key, _)| key);
        if let Some(rgba) = parse_typed_color(key, &text) {
            draft.has_change = true;
            draft.edited.theme.set_color(picked, rgba);
            draft.follow_mode();
        }
        draft.typed = Some(text);
        self.settle_draft(StepSource::Typed(picked));
    }

    /// `slot` is the row of the field that took the focus, `None` for no field. Returns whether the Themes page changed.
    pub fn focus_draft_field(&mut self, slot: Option<usize>) -> bool {
        if slot.is_none() && self.theme_draft.is_none() {
            return false;
        }
        self.draft_history.open_source = None;
        let draft = self.start_draft();
        let had_text = draft.typed.take().is_some();
        let picked = slot.unwrap_or(draft.picked);
        let has_new_pick = picked != draft.picked;
        draft.picked = picked;
        had_text || has_new_pick
    }

    /// Makes a changed theme under edit a step of the history. Returns whether a change was there, which the draft cards
    /// of the page show.
    pub fn settle_draft(&mut self, source: StepSource) -> bool {
        let has_change = (self.theme_draft.as_mut()).is_some_and(|draft| mem::take(&mut draft.has_change));
        if has_change {
            self.record_draft_step(source);
        }
        has_change
    }

    /// A name is no step of the history. The step the editor shows takes it, and the stored draft the editor shows.
    pub fn edit_draft_name(&mut self, text: String) {
        let draft = self.start_draft();
        draft.edited.name.clone_from(&text);
        let edited = draft.edited.clone();
        self.draft_history.rename(text.as_bytes());
        if self.shows_stored_draft() {
            self.put_stored_draft(edited.start_id, Some(edited));
        }
    }

    /// Puts the theme under edit one step back or forward in the page history. Returns whether a step was there.
    pub fn step_draft_history(&mut self, is_redo: bool) -> bool {
        if self.is_replacing() {
            return false;
        }
        let Some(crossed) = self.draft_history.move_by_one(is_redo) else {
            return false;
        };
        let shown = self.draft_history.find_step(self.draft_history.at);
        let shown = shown.map(|step| step.edited.to_stored());
        if let (Some(draft), Some(shown)) = (&mut self.theme_draft, shown) {
            draft.open(shown);
        }
        self.put_step_draft(&crossed, is_redo);
        true
    }

    /// The text Copy puts on the clipboard, the theme file of the draft or the Rust constant of its palette.
    pub fn format_draft(&mut self) -> String {
        let edited = &self.start_draft().edited;
        match edited.is_for_nak {
            true => format_theme_file(edited.name.trim(), &edited.theme, THEME_SLOTS),
            false => format_palette_const(&edited.name, &edited.theme),
        }
    }

    /// Puts the theme the editor shows on the whole window while the active View of the active tab shows the Themes page
    /// (`is_editor_active`) and the editor is in the mode «Theme for nak». Otherwise the window has the picked theme. A drag of the picker reaches the window at its release, when `settle_draft` runs. Returns
    /// whether the theme of the window changed.
    pub fn follow_edited_theme(&mut self, is_editor_active: bool) -> bool {
        let is_in_drag = self.theme_draft.as_ref().is_some_and(|draft| draft.has_change);
        // A drag that starts in a pane the press made active puts the draft on the window at once
        if is_editor_active && is_in_drag && self.window_draft.is_some() {
            return false;
        }
        let edited = is_editor_active.then(|| self.find_edited_draft()).flatten();
        let shown = edited.filter(|edited| edited.is_for_nak).map(|edited| Theme {
            id: "",
            name: "",
            ..edited.theme
        });
        // @PERF A frame of an open editor finds the theme of the window unchanged here, with no search of the kept list
        let shown = shown.map(|theme| match self.window_draft {
            Some(kept) if *kept == theme => kept,
            _ => keep_theme("", "", theme, &mut self.kept_themes),
        });
        let has_changed = shown.map(ptr::from_ref) != self.window_draft.map(ptr::from_ref);
        self.window_draft = shown;
        has_changed
    }

    /// An empty text removes the key.
    pub fn write_search_url(&mut self, text: &str) {
        let value = (!text.is_empty()).then_some(text);
        self.write_keys(&[KeyChange {
            key: DEFAULT_SEARCH_URL_KEY,
            value,
        }]);
    }

    pub fn read_changed_file(&mut self) -> bool {
        let Some(data_dir) = &self.data_dir else {
            return false;
        };
        if SeenFile::read(&data_dir.path.join(SETTINGS_FILE_NAME)) == self.seen_file {
            return false;
        }
        self.error = self.read_file().err();
        // A draft that was refused gives way to the value the file holds now, and a draft that waits for its verdict stays
        self.search_draft.take_if(|draft| draft.refusal.is_some());
        if self.is_first_run_answered() {
            self.first_run = None;
        }
        true
    }

    /// A move of the data folder in another window leaves this window on a folder the next start does not take, the
    /// `nak-data` folder it removed or the folder of the computer it left, so the window takes the folder of the move.
    pub fn follow_moved_data_dir(&mut self) -> bool {
        let (Some(data_dir), Some(move_target)) = (&self.data_dir, &self.move_target) else {
            return false;
        };
        let portable = if data_dir.is_portable() { data_dir } else { move_target };
        if !portable.is_portable() || data_dir.is_portable() == portable.path.is_dir() {
            return false;
        }
        self.move_target = mem::replace(&mut self.data_dir, self.move_target.take());
        self.seen_file = SeenFile::Unread;
        self.read_changed_file();
        self.scan_crash_reports();
        true
    }

    pub fn scan_crash_reports(&mut self) -> bool {
        let crashes = self.find_crashes_dir().and_then(|dir| find_crash_reports(&dir));
        let has_changed = crashes != self.crashes;
        self.crashes = crashes;
        has_changed
    }

    /// Reads the themes folder again when its listing changed, and returns whether its themes or its refused files changed.
    // @SECURITY A theme file is foreign input. The scan lists at most `MAX_THEME_FILES + 1` entries, opens only an entry
    // the listing gives as a regular file, which leaves out a link to a file outside the folder, and reads
    // `MAX_THEME_FILE_BYTES` at most. An entry swapped between the listing and the open is still read to that limit and
    // reaches the screen only as a fixed reason. A pipe swapped in on Linux blocks the open, as the open of
    // `settings.cfg` does
    pub fn scan_theme_files(&mut self) -> bool {
        let Some(data_dir) = &self.data_dir else {
            return false;
        };
        let dir = data_dir.path.join(THEMES_DIR_NAME);
        let listing: Vec<ThemeFile> = (fs::read_dir(&dir).into_iter().flatten().flatten())
            .take(MAX_THEME_FILES + 1)
            .map(|entry| {
                let metadata = entry.metadata().ok().filter(|metadata| metadata.is_file());
                ThemeFile {
                    name: entry.file_name().to_string_lossy().into_owned(),
                    stamp: metadata.map(|metadata| FileStamp::from_metadata(&metadata)),
                }
            })
            .collect();
        if listing == self.theme_listing {
            return false;
        }
        let mut files: Vec<&ThemeFile> = listing.iter().take(MAX_THEME_FILES).collect();
        files.sort_by_cached_key(|&file| (file.name.to_ascii_lowercase(), &file.name));
        let mut themes: Vec<&'static Theme> = Vec::new();
        let mut refused = Vec::new();
        let mut low_contrasts = Vec::new();
        for file in files {
            let mut read_theme = |stem: &str| {
                let id = stem.to_ascii_lowercase();
                let is_id_byte = |byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_');
                if id.is_empty() || !id.bytes().all(is_id_byte) {
                    return Err("file name accepts only letters, digits, - and _".to_owned());
                }
                if is_builtin_id(&id) {
                    return Err("id matches a built-in theme".to_owned());
                }
                if themes.iter().any(|theme| theme.id == id) {
                    return Err("another file uses the same id".to_owned());
                }
                if file.stamp.is_none() {
                    return Err("not a regular file".to_owned());
                }
                let read = read_stamped_file(&dir.join(&file.name), MAX_THEME_FILE_BYTES as u64 + 1);
                // A file that left the folder after the listing gets no line, as a file that left before it
                let Some((bytes, _)) = read.map_err(|error| format!("could not read file ({error})"))? else {
                    return Ok(None);
                };
                if bytes.len() > MAX_THEME_FILE_BYTES {
                    return Err(format!("larger than {MAX_THEME_FILE_BYTES} bytes"));
                }
                let text = str::from_utf8(&bytes).map_err(|_| "text is not UTF-8".to_owned())?;
                parse_theme_file(&id, text, &mut self.kept_themes).map(Some)
            };
            let read = match file.name.strip_suffix(THEME_FILE_SUFFIX) {
                Some(stem) => read_theme(stem),
                None if file.name.ends_with(MISNAMED_THEME_SUFFIX) => Err("rename to end with .theme".to_owned()),
                None => continue,
            };
            match read {
                Ok(theme) => {
                    low_contrasts.extend(theme.and_then(|theme| format_low_contrasts(&file.name, theme)));
                    themes.extend(theme);
                }
                Err(reason) => {
                    let shown = file.name.replace(is_forbidden_metadata_char, "");
                    refused.push(format!("Skipped {shown} ({reason})"));
                }
            }
        }
        if listing.len() > MAX_THEME_FILES {
            refused.push(format!("Skipped remaining files past the {MAX_THEME_FILES}-file limit"));
        }
        self.theme_listing = listing;
        let has_changed =
            themes != self.file_themes || refused != self.refused_themes || low_contrasts != self.low_contrasts;
        self.file_themes = themes;
        self.refused_themes = refused;
        self.low_contrasts = low_contrasts;
        if has_changed {
            self.apply_text();
        }
        has_changed
    }

    pub fn refresh_system(&mut self) -> bool {
        if !self.uses_system {
            return false;
        }
        let registration = read_registration();
        let installation = read_installation();
        let has_changed = registration != self.registration || installation != self.installation;
        if installation != self.installation {
            self.replace_error = None;
        }
        self.registration = registration;
        self.installation = installation;
        has_changed
    }

    pub fn is_first_run_answered(&self) -> bool {
        find_value(&split_lines(&self.text), FIRST_RUN_KEY) == Some(ANSWERED)
    }

    pub fn has_known_keys(&self) -> bool {
        split_lines(&self.text)
            .iter()
            .any(|line| parse_key(line).is_some_and(|key| KNOWN_KEYS.contains(&key)))
    }

    pub fn banner(&self) -> Option<&str> {
        (self.error.as_deref())
            .or(self.invalid_values.as_deref())
            .or(self.pin_store_error.as_deref())
    }

    fn read_file(&mut self) -> Result<(), String> {
        // A theme that another window picked may come from a file this window has not seen
        self.scan_theme_files();
        let Some(data_dir) = &self.data_dir else {
            return Ok(());
        };
        let path = data_dir.path.join(SETTINGS_FILE_NAME);
        self.seen_file = SeenFile::Unread;
        let read = read_stamped_file(&path, u64::MAX).map_err(|error| format_file_error("read", &path, &error))?;
        let Some((bytes, stamp)) = read else {
            self.seen_file = SeenFile::Missing;
            self.set_text(String::new());
            return Ok(());
        };
        let text = decode_text(&bytes, &path)?.to_owned();
        self.seen_file = SeenFile::Present(stamp);
        self.set_text(text);
        Ok(())
    }

    fn save_or_ask(&mut self, target: Result<SaveTarget, String>) {
        let checked = target.and_then(|target| self.format_saved_text(&target).map(|_| target));
        match checked {
            Ok(target) if target.replaces_file => self.start_draft().replacing = Some(target),
            Ok(target) => {
                let saved = self.save_draft(&target);
                self.show_save_result(saved);
            }
            Err(reason) => self.show_save_result(Err(reason)),
        }
    }

    fn show_save_result(&mut self, saved: Result<String, String>) {
        let message = match saved {
            Ok(file_name) => DraftMessage {
                text: format!("Saved as {file_name} in the themes folder"),
                is_refusal: false,
            },
            Err(reason) => DraftMessage {
                text: format!("Not saved: {reason}"),
                is_refusal: true,
            },
        };
        self.start_draft().message = Some(message);
    }

    fn find_save_target(&mut self) -> Result<SaveTarget, String> {
        let name = self.start_draft().edited.name.trim().to_owned();
        if name.is_empty() {
            return Err("the name is empty".to_owned());
        }
        let data_dir = self.data_dir.as_ref().ok_or("nak found no data folder")?;
        let dir = data_dir.path.join(THEMES_DIR_NAME);
        let mut id = build_theme_id(&name)?;
        // A name with no ASCII letter, digit, or `_` takes `theme`, `theme-2`, and on, using the first id whose file
        // holds this name already or does not exist, so a second Save of the name asks to write over its file
        if id.is_empty() {
            let mut ids = (1..=UNNAMED_THEME_IDS).map(|number| match number {
                1 => UNNAMED_THEME_ID.to_owned(),
                _ => format!("{UNNAMED_THEME_ID}-{number}"),
            });
            // @INVARIANT The name is read from the file, since the themes of the last scan lack a file another window
            // wrote after it and every file past the 64 a scan reads
            let is_free = |id: &String| {
                let path = dir.join(format!("{id}{THEME_FILE_SUFFIX}"));
                match read_stamped_file(&path, MAX_THEME_FILE_BYTES as u64) {
                    Ok(Some((bytes, _))) => {
                        str::from_utf8(&bytes).is_ok_and(|held| find_theme_name(held) == Some(&name))
                    }
                    Ok(None) => true,
                    Err(_) => false,
                }
            };
            id = ids
                .find(is_free)
                .ok_or("the themes folder has no free file name for this name")?;
        }
        if is_builtin_id(&id) {
            return Err(format!("{id} is the id of a built-in theme"));
        }
        Ok(self.find_file_target(name, id))
    }

    fn find_file_target(&mut self, name: String, id: String) -> SaveTarget {
        self.scan_theme_files();
        // Of two files whose names differ only in case, the scan reads the first by name, so the Save writes that one
        let held = (self.theme_listing.iter())
            .filter(|file| {
                let stem = file.name.strip_suffix(THEME_FILE_SUFFIX);
                file.stamp.is_some() && stem.is_some_and(|stem| stem.eq_ignore_ascii_case(&id))
            })
            .min_by(|first, second| first.name.cmp(&second.name));
        SaveTarget {
            file_name: held.map_or_else(|| format!("{id}{THEME_FILE_SUFFIX}"), |file| file.name.clone()),
            replaces_file: held.is_some(),
            name,
            id,
        }
    }

    // @INVARIANT `parse_theme_file` reads the text before the write, so Save refuses what the scan of the folder would
    // skip and every saved file passes the rules of the scan
    fn format_saved_text(&mut self, target: &SaveTarget) -> Result<String, String> {
        let edited = &self.start_draft().edited;
        let slots = if edited.is_for_nak { THEME_SLOTS } else { PALETTE_SLOTS };
        let text = format_theme_file(&target.name, &edited.theme, slots);
        parse_theme_file(&target.id, &text, &mut self.kept_themes)?;
        Ok(text)
    }

    fn save_draft(&mut self, target: &SaveTarget) -> Result<String, String> {
        let is_shown = self.shows_stored_draft();
        let text = self.format_saved_text(target)?;
        self.write_data_file(THEMES_DIR_NAME, &target.file_name, text)?;
        self.scan_theme_files();
        // The saved theme is the one under edit now, so a stored draft the editor showed leaves, and the next Save makes a
        // copy of it
        let saved = find_theme(&self.file_themes, &target.id);
        if let (Some(saved), Some(draft)) = (saved, &mut self.theme_draft) {
            let left = mem::replace(&mut draft.edited.start_id, saved.id);
            draft.edited.name = saved.format_copy_name();
            self.record_draft_step(if is_shown {
                StepSource::Removed(left)
            } else {
                StepSource::Shown
            });
        }
        Ok(target.file_name.clone())
    }

    // Writes `text` as `file_name` into the folder `dir_name` of the data folder
    fn write_data_file(&self, dir_name: &str, file_name: &str, text: String) -> Result<(), String> {
        let data_dir = self.data_dir.as_ref().ok_or("nak found no data folder")?;
        data_dir.create_unless_portable()?;
        let dir = data_dir.path.join(dir_name);
        // The folder is made without its parents, so a `nak-data` folder that was moved away stays away
        match fs::create_dir(&dir) {
            Err(error) if error.kind() != ErrorKind::AlreadyExists => {
                return Err(format_file_error("create", &dir, &error));
            }
            _ => {}
        }
        update_atomically(&dir, file_name, false, |_| Ok(text.into_bytes()))?;
        Ok(())
    }

    // @SECURITY A draft file is foreign input, as a theme file is. The read lists a bounded count of entries, opens
    // a regular file named after a theme this window knows, and reads `MAX_THEME_FILE_BYTES` at most
    fn read_stored_drafts(&mut self) {
        self.stored_drafts.clear();
        let Some(data_dir) = &self.data_dir else {
            return;
        };
        let dir = data_dir.path.join(DRAFTS_DIR_NAME);
        let entries = fs::read_dir(&dir).into_iter().flatten().flatten();
        for entry in entries.take(MAX_DRAFT_ENTRIES) {
            let name = entry.file_name();
            let start_id = name.to_str().and_then(|name| name.strip_suffix(THEME_FILE_SUFFIX));
            let Some(start) = start_id.and_then(|id| self.find_theme(id)) else {
                continue;
            };
            if !entry.metadata().is_ok_and(|metadata| metadata.is_file()) {
                continue;
            }
            let read = read_stamped_file(&entry.path(), MAX_THEME_FILE_BYTES as u64);
            if let Ok(Some((bytes, _))) = read
                && let Ok(text) = str::from_utf8(&bytes)
            {
                self.stored_drafts.push(parse_stored_draft(text, start));
            }
        }
    }

    // The stored draft the editor shows before its first edit, the one of the picked theme
    fn find_opening_draft(&self) -> Option<&StoredDraft> {
        let stored = find_stored_draft(&self.stored_drafts, self.picked_theme().id);
        stored.filter(|_| self.theme_draft.is_none())
    }

    // Puts the editor on `start` in the mode it is in, with the name of a new theme
    fn open_theme(&mut self, start: &'static Theme) {
        let is_for_nak = self.start_draft().edited.is_for_nak;
        self.open_draft(StoredDraft::from_theme(start, is_for_nak));
    }

    fn open_draft(&mut self, edited: StoredDraft) {
        self.start_draft().open(edited);
        self.record_draft_step(StepSource::Shown);
    }

    // @INVARIANT A change makes the theme under edit the stored draft of the theme it started from while its colors
    // differ from that theme, and removes that draft once they are the same. A step that only shows a theme leaves its
    // draft as it is. Each step keeps the stored draft it replaced, so an undo puts that one back
    fn record_draft_step(&mut self, source: StepSource) {
        let Some(draft) = &self.theme_draft else {
            return;
        };
        let edited = &draft.edited;
        let (start_id, stores_edited) = match source {
            StepSource::Shown => (edited.start_id, false),
            StepSource::Removed(start_id) => (start_id, false),
            _ => (edited.start_id, self.is_draft_changed()),
        };
        let before = find_stored_draft(&self.stored_drafts, start_id);
        let has_new_draft = source != StepSource::Shown && before != stores_edited.then_some(edited);
        let step = DraftStep {
            edited: StepDraft::from_stored(edited),
            stored_id: has_new_draft.then_some(start_id),
            stored_before: before.map(StepDraft::from_stored),
            stores_edited,
        };
        if let Some(undone) = self.draft_history.undo_change(&step.edited, source) {
            self.put_step_draft(&undone, false);
        } else if self.draft_history.record(step, source) {
            self.put_step_draft(&step, true);
        }
    }

    // Puts the stored draft that `step` changed as it was before the step, or with `is_redo` as the step left it
    fn put_step_draft(&mut self, step: &DraftStep, is_redo: bool) {
        let Some(start_id) = step.stored_id else {
            return;
        };
        let draft = match is_redo {
            true => step.stores_edited.then_some(step.edited),
            false => step.stored_before,
        };
        self.put_stored_draft(start_id, draft.map(StepDraft::to_stored));
    }

    fn is_draft_changed(&self) -> bool {
        self.theme_draft.is_some() && self.has_unsaved_colors()
    }

    // Writes or removes the stored draft of one theme, in `stored_drafts` and in the drafts folder alike
    fn put_stored_draft(&mut self, start_id: &'static str, draft: Option<StoredDraft>) {
        let at = (self.stored_drafts.iter()).position(|stored| stored.start_id == start_id);
        let file_name = format!("{start_id}{THEME_FILE_SUFFIX}");
        let Some(draft) = draft else {
            if let Some(at) = at {
                self.stored_drafts.remove(at);
            }
            if let Some(data_dir) = self.data_dir.as_ref().filter(|_| at.is_some()) {
                // A file that stays gives its draft back at the next start
                let _ = fs::remove_file(data_dir.path.join(DRAFTS_DIR_NAME).join(file_name));
            }
            return;
        };
        if at.is_some_and(|at| self.stored_drafts[at] == draft) {
            return;
        }
        let slots = if draft.is_for_nak { THEME_SLOTS } else { PALETTE_SLOTS };
        let text = format_theme_file(&draft.name, &draft.theme, slots);
        // A window with no data folder keeps its drafts until it closes, and the banner of Settings names the folder
        let written = match self.data_dir {
            Some(_) => self.write_data_file(DRAFTS_DIR_NAME, &file_name, text),
            None => Ok(()),
        };
        match at {
            Some(at) => self.stored_drafts[at] = draft,
            None => self.stored_drafts.push(draft),
        }
        if let Some(draft) = &mut self.theme_draft {
            draft.message = match written {
                Err(reason) => Some(DraftMessage {
                    text: format!("{DRAFT_NOT_SAVED}{reason}"),
                    is_refusal: true,
                }),
                // A write that passes takes back the line of a write that failed, and the line of a Save or a Copy stays
                Ok(()) => (draft.message.take()).filter(|message| !message.text.starts_with(DRAFT_NOT_SAVED)),
            };
        }
    }

    fn start_draft(&mut self) -> &mut ThemeDraft {
        let picked_theme = self.picked_theme();
        let stored = find_stored_draft(&self.stored_drafts, picked_theme.id);
        let history = &mut self.draft_history;
        self.theme_draft.get_or_insert_with(|| {
            let edited = stored
                .cloned()
                .unwrap_or_else(|| StoredDraft::from_theme(picked_theme, true));
            let step = DraftStep {
                edited: StepDraft::from_stored(&edited),
                stored_id: None,
                stored_before: None,
                stores_edited: false,
            };
            history.record(step, StepSource::Shown);
            ThemeDraft {
                edited,
                picked: 0,
                typed: None,
                message: None,
                has_change: false,
                replacing: None,
            }
        })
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
                data_dir.create_unless_portable().and_then(|()| {
                    update_atomically(&data_dir.path, SETTINGS_FILE_NAME, false, |current| {
                        let text = decode_text(current.unwrap_or_default(), &path)
                            .inspect_err(|_| self.seen_file = SeenFile::Unread)?;
                        let text = format_lines(&split_lines(text), changes);
                        let bytes = text.clone().into_bytes();
                        written_text = Some(text);
                        Ok(bytes)
                    })
                })
            }
            None => Err(NO_DATA_DIR_ERROR.to_owned()),
        };
        let text = written_text.unwrap_or_else(|| format_lines(&split_lines(&self.text), changes));
        match written {
            Ok(stamp) => {
                self.seen_file = SeenFile::Present(stamp);
                self.error = None;
                // The written text can name a theme file another window saved
                self.scan_theme_files();
            }
            Err(error) => self.error = Some(error),
        }
        self.set_text(text);
    }

    fn change_system(&mut self, change: fn() -> Result<(), String>) {
        if self.uses_system {
            self.error = change().err();
            self.refresh_system();
        }
    }

    // The nak-data folder beside the program goes once its data is on the computer, since nak would find it first at the
    // next start. A copy into a nak-data folder leaves the folder of the computer to the other copies of nak.
    fn move_data_dir(&mut self) {
        let (Some(from), Some(to)) = (self.data_dir.take(), self.move_target.take()) else {
            return;
        };
        // A copy that stops halfway into a new nak-data folder would be the folder the next start finds first
        let is_new_target = !to.path.exists();
        let moved = if from.path.exists() {
            copy_data_dir(&from.path, &to.path).and_then(|()| {
                if from.is_portable() {
                    move_data_dir_aside(&from.path).map(Some)
                } else {
                    Ok(None)
                }
            })
        } else {
            create_data_dir(&to.path).map(|()| None)
        };
        let old = match moved {
            Ok(old) => old,
            Err(error) => {
                if is_new_target {
                    let _ = fs::remove_dir_all(&to.path);
                }
                self.data_dir = Some(from);
                self.move_target = Some(to);
                self.error = Some(error);
                return;
            }
        };
        self.data_dir = Some(to);
        self.move_target = Some(from);
        self.error = self.read_file().err();
        self.scan_crash_reports();
        if let Some(old) = old
            && let Err(error) = fs::remove_dir_all(&old)
        {
            self.error.get_or_insert(format_file_error("remove", &old, &error));
        }
    }

    fn choose_portable(&mut self) {
        let Some(first_run) = &self.first_run else {
            return;
        };
        let saves_beside_exe = first_run.saves_beside_exe;
        if first_run.registers_portable && self.uses_system {
            let registered = register();
            self.refresh_system();
            if let Err(error) = registered {
                return self.fail_first_run(error);
            }
        }
        let is_portable = self.data_dir.as_ref().is_some_and(DataDir::is_portable);
        if saves_beside_exe == Some(false) && is_portable {
            // A folder of the computer that holds data keeps its files, as on Install
            let is_home_used = (self.move_target.as_ref()).is_some_and(|home| !is_unused_data_dir(&home.path));
            if is_home_used {
                let set_aside =
                    (self.data_dir.as_ref()).map_or(Ok(()), |dir| move_data_dir_aside(&dir.path).map(|_| ()));
                if let Err(error) = set_aside {
                    return self.fail_first_run(error);
                }
                self.move_target = mem::replace(&mut self.data_dir, self.move_target.take());
                self.scan_crash_reports();
                self.read_stored_drafts();
            } else {
                self.move_data_dir();
            }
            if self.data_dir.as_ref().is_some_and(DataDir::is_portable) {
                let error = self.error.take().unwrap_or_default();
                return self.fail_first_run(error);
            }
        }
        let takes_portable_dir = saves_beside_exe == Some(true) && !is_portable;
        let dir = if takes_portable_dir {
            self.move_target.as_ref()
        } else {
            self.data_dir.as_ref()
        };
        let Some(dir) = dir.map(|dir| dir.path.clone()) else {
            return;
        };
        // A nak-data folder left without the answer would be the folder the next start finds first
        let is_new_dir = !dir.exists();
        if let Err(error) = write_first_run_answer(&dir) {
            if takes_portable_dir && is_new_dir {
                let _ = fs::remove_dir_all(&dir);
            }
            let error = if takes_portable_dir {
                format!("{error}. Turn off “{SAVES_BESIDE_EXE_LABEL}” to save settings on this computer.")
            } else {
                error
            };
            return self.fail_first_run(error);
        }
        if takes_portable_dir {
            self.move_target = mem::replace(&mut self.data_dir, self.move_target.take());
            self.scan_crash_reports();
        }
        self.finish_first_run(&dir);
    }

    fn finish_first_run(&mut self, answered_dir: &Path) {
        if self
            .data_dir
            .as_ref()
            .is_some_and(|data_dir| data_dir.path == answered_dir)
        {
            self.error = self.read_file().err().or(self.error.take());
        }
        self.first_run = None;
    }

    fn fail_first_run(&mut self, error: String) {
        if let Some(first_run) = &mut self.first_run {
            first_run.error = Some(error);
        }
    }

    // A mark that stays, on a volume that refuses the removal, asks again at the next start and keeps the folder in use now
    fn use_held_data_dir(&mut self) {
        let Some(held) = self.held_data_dir.take() else {
            return;
        };
        let removed = remove_mark_of_web(&held.data_dir.path);
        self.data_dir = Some(held.data_dir);
        self.move_target = held.move_target;
        self.error = self.read_file().err().or(removed.err());
        self.scan_crash_reports();
        self.read_stored_drafts();
        if !self.is_first_run_answered() {
            self.first_run = held.first_run;
        }
    }

    fn set_text(&mut self, text: String) {
        self.text = text;
        self.apply_text();
    }

    fn apply_text(&mut self) {
        self.values = self.os_defaults.clone();
        let lines = split_lines(&self.text);
        self.invalid_values = apply_known_keys(&mut self.values, &lines, &self.file_themes);
        self.kept_apps = lines.into_iter().filter_map(parse_kept_app).collect();
    }

    fn find_crashes_dir(&self) -> Option<PathBuf> {
        let data_dir = self.data_dir.as_ref()?;
        Some(data_dir.path.join(CRASHES_DIR_NAME))
    }

    // A folder named by --data-dir or NAK_DATA_DIR keeps the answer of the first start
    fn find_first_run_answer_dir(&self) -> Option<PathBuf> {
        let first_run = self.first_run.as_ref()?;
        Some(match &self.data_dir {
            Some(data_dir) if data_dir.is_named() => data_dir.path.clone(),
            _ => first_run.install_data_dir.clone(),
        })
    }

    // A held nak-data folder and one left after Start clean are not the folder of this window, so Install leaves them
    fn find_portable_path(&self) -> Option<&Path> {
        let data_dir = self.data_dir.as_ref().filter(|data_dir| data_dir.is_portable())?;
        Some(&data_dir.path)
    }
}

// A theme under edit as a step of the history keeps it, with the name in a fixed buffer, so a step holds no pointer
// to memory of the heap
#[rustfmt::skip]
#[derive(Clone, Copy)]
struct StepDraft {
    start_id   : &'static str,
    theme      : Theme,
    is_for_nak : bool,
    name       : [u8; MAX_NAME_BYTES],
    name_len   : usize,
}

impl StepDraft {
    fn from_stored(stored: &StoredDraft) -> Self {
        let mut draft = Self {
            start_id: stored.start_id,
            theme: stored.theme,
            is_for_nak: stored.is_for_nak,
            name: [0; MAX_NAME_BYTES],
            name_len: 0,
        };
        draft.rename(stored.name.as_bytes());
        draft
    }

    fn to_stored(self) -> StoredDraft {
        StoredDraft {
            start_id: self.start_id,
            name: String::from_utf8_lossy(&self.name[..self.name_len]).into_owned(),
            theme: self.theme,
            is_for_nak: self.is_for_nak,
        }
    }

    // A name has `MAX_NAME_BYTES` at most, the capacity of its field and the limit of a theme file
    fn rename(&mut self, name: &[u8]) {
        self.name_len = name.len().min(MAX_NAME_BYTES);
        self.name[..self.name_len].copy_from_slice(&name[..self.name_len]);
    }

    // Whether the editor shows the same theme for both, whatever their names
    fn shows_same(&self, other: &Self) -> bool {
        self.start_id == other.start_id && self.theme == other.theme && self.is_for_nak == other.is_for_nak
    }
}

// A state of the theme under edit in the page history, with the change the step made to a stored draft
#[derive(Clone, Copy)]
struct DraftStep {
    edited: StepDraft,
    /// The theme whose stored draft the step changed, `None` for a step that left the stored drafts as they were.
    stored_id: Option<&'static str>,
    /// The stored draft of that theme from before the step, where `None` is no draft.
    stored_before: Option<StepDraft>,
    /// Whether the step stored the theme under edit. A step that did not removed the draft.
    stores_edited: bool,
}

// The last `DRAFT_HISTORY_STEPS` states of the theme under edit of a window, in one array of 28 KB that a step
// allocates no memory for. `SettingsState` holds it in a `Box`, since the debug build moves a `SettingsState` over the
// stack several times at startup and overflowed it with the array inside
struct DraftHistory {
    /// The steps from the oldest on, and `None` after the last one.
    steps: [Option<DraftStep>; DRAFT_HISTORY_STEPS],
    /// The step the editor shows, where an undo leaves the later steps for a redo.
    at: usize,
    /// The source of the last step, while a change of the same source goes on it.
    open_source: Option<StepSource>,
}

impl Default for DraftHistory {
    fn default() -> Self {
        Self {
            steps: [None; DRAFT_HISTORY_STEPS],
            at: 0,
            open_source: None,
        }
    }
}

impl DraftHistory {
    // A change that gives the theme of the step before the shown one is an undo of the shown step, so a color typed
    // back leaves no step. Returns the step it undid, and the step the editor shows then takes the name of `edited`
    fn undo_change(&mut self, edited: &StepDraft, source: StepSource) -> Option<DraftStep> {
        let is_change = !matches!(source, StepSource::Shown | StepSource::Removed(_));
        if !is_change || self.shows(0, edited) || !self.shows(1, edited) {
            return None;
        }
        let undone = self.move_by_one(false)?;
        self.rename(&edited.name[..edited.name_len]);
        Some(undone)
    }

    // Adds `step` after the shown one, in place of the steps an undo left for a redo. A typed letter and a repeat of a
    // key go on the step of the same source before them. A step that shows the theme the editor has already is no
    // step, unless it removed a draft. Returns whether the history took the step
    fn record(&mut self, step: DraftStep, source: StepSource) -> bool {
        let open_source = self.open_source.take();
        if !matches!(source, StepSource::Removed(_)) && self.shows(0, &step.edited) {
            return false;
        }
        let goes_on = match (source, open_source) {
            (StepSource::Typed(slot), Some(StepSource::Typed(open))) => slot == open,
            (StepSource::KeyRepeat(part), Some(StepSource::Key(open))) => part == open,
            _ => false,
        };
        let is_last = self.find_step(self.at + 1).is_none();
        match self.steps[self.at].as_mut().filter(|_| goes_on && is_last) {
            Some(last) => {
                // The step keeps the stored draft from before its first letter
                let stored_before = last.stored_id.map_or(step.stored_before, |_| last.stored_before);
                *last = match step.stored_id {
                    Some(_) => DraftStep { stored_before, ..step },
                    None => DraftStep {
                        edited: step.edited,
                        ..*last
                    },
                };
            }
            None => {
                let kept = (self.steps.iter())
                    .position(Option::is_none)
                    .map_or(self.at + 1, |len| len.min(self.at + 1));
                self.steps[kept..].fill(None);
                if kept == DRAFT_HISTORY_STEPS {
                    self.steps.copy_within(1.., 0);
                }
                self.at = kept.min(DRAFT_HISTORY_STEPS - 1);
                self.steps[self.at] = Some(step);
            }
        }
        self.open_source = match source {
            StepSource::Shown | StepSource::Removed(_) => None,
            StepSource::KeyRepeat(part) => Some(StepSource::Key(part)),
            source => Some(source),
        };
        true
    }

    // Moves one step back or forward and returns the step the move crossed, the one an undo leaves or a redo reaches
    fn move_by_one(&mut self, is_redo: bool) -> Option<DraftStep> {
        let to = if is_redo { self.at + 1 } else { self.at.checked_sub(1)? };
        let crossed = *self.find_step(self.at.max(to))?;
        self.at = to;
        self.open_source = None;
        Some(crossed)
    }

    // Whether the step `back` steps before the shown one shows the theme of `edited`
    fn shows(&self, back: usize, edited: &StepDraft) -> bool {
        let step = self.at.checked_sub(back).and_then(|at| self.find_step(at));
        step.is_some_and(|step| step.edited.shows_same(edited))
    }

    fn rename(&mut self, name: &[u8]) {
        if let Some(step) = &mut self.steps[self.at] {
            step.edited.rename(name);
        }
    }

    fn find_step(&self, at: usize) -> Option<&DraftStep> {
        self.steps.get(at)?.as_ref()
    }
}

// Words `settings.cfg` accepts as a built-in theme or app-theme option, including the legacy system-theme value
fn is_builtin_id(id: &str) -> bool {
    [FORMER_SYSTEM_THEME, OFF, SAME_AS_NAK].contains(&id) || find_theme(&[], id).is_some()
}

pub fn write_first_run_answer(dir: &Path) -> Result<(), String> {
    let path = dir.join(SETTINGS_FILE_NAME);
    let change = KeyChange {
        key: FIRST_RUN_KEY,
        value: Some(ANSWERED),
    };
    create_data_dir(dir)?;
    update_atomically(dir, SETTINGS_FILE_NAME, false, |current| {
        let text = decode_text(current.unwrap_or_default(), &path)?;
        Ok(format_lines(&split_lines(text), &[change]).into_bytes())
    })
    .map(|_| ())
}

pub(crate) fn split_lines(text: &str) -> Vec<&str> {
    let text = text.strip_prefix(BYTE_ORDER_MARK).unwrap_or(text);
    text.lines().collect()
}

pub(crate) fn find_value<'a>(lines: &[&'a str], key: &str) -> Option<&'a str> {
    let line = lines.iter().rev().find(|line| parse_key(line) == Some(key))?;
    line.split_once(KEY_END).map(|(_, value)| value.trim())
}

struct KeyChange<'a> {
    key: &'a str,
    value: Option<&'a str>,
}

#[derive(PartialEq)]
struct ThemeFile {
    name: String,
    // `None` for an entry that is not a regular file
    stamp: Option<FileStamp>,
}

fn decode_text<'a>(bytes: &'a [u8], path: &Path) -> Result<&'a str, String> {
    str::from_utf8(bytes).map_err(|_| format!("cannot read {}: the text is not UTF-8", path.display()))
}

fn format_lines(lines: &[&str], changes: &[KeyChange]) -> String {
    let mut text = String::new();
    for (index, line) in lines.iter().enumerate() {
        let line_key = parse_key(line);
        let later = &lines[index + 1..];
        if line_key.is_some_and(|line_key| later.iter().any(|next| parse_key(next) == Some(line_key))) {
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
        let is_new = !lines.iter().any(|line| parse_key(line) == Some(change.key));
        if let Some(value) = change.value.filter(|_| is_new) {
            text.push_str(&format!("{}{KEY_END}{value}\n", change.key));
        }
    }
    text
}

fn parse_key(line: &str) -> Option<&str> {
    if line.trim_start().starts_with(COMMENT_START) {
        return None;
    }
    line.split_once(KEY_END).map(|(key, _)| key.trim())
}

fn apply_known_keys(values: &mut Settings, lines: &[&str], file_themes: &[&'static Theme]) -> Option<String> {
    let invalid: Vec<String> = KNOWN_KEYS
        .into_iter()
        .chain([CHECK_UPDATES_KEY])
        .filter_map(|key| {
            let value = find_value(lines, key)?;
            let applied = apply_value(values, key, value, file_themes);
            applied.is_none().then(|| format!("{key}{KEY_END}{value}"))
        })
        .collect();
    (!invalid.is_empty()).then(|| format!("{INVALID_VALUE_WARNING} {}", invalid.join(", ")))
}

fn apply_value(values: &mut Settings, key: &str, value: &str, file_themes: &[&'static Theme]) -> Option<()> {
    let scroll = &mut values.scroll;
    match key {
        SMOOTH_SCROLL_KEY => {
            scroll.is_smooth = parse_choice(value, OFF, ON)?;
        }
        WHEEL_LINES_KEY => scroll.wheel_step = parse_wheel_step(value)?,
        SCROLLBAR_TRACK_KEY => scroll.track_pages = parse_choice(value, SPOT, PAGE)?,
        CLOSE_LAST_VIEW_KEY => values.close_last_view = parse_close_last_view(value)?,
        ADDRESS_BAR_KEY => {
            values.always_shows_address_bar = parse_choice(value, AUTO_HIDE, ALWAYS)?;
        }
        SYMBOL_FETCH_KEY => {
            values.fetches_symbols_on_load = parse_choice(value, ON_FAULT, ON_LOAD)?;
        }
        DEFAULT_ZOOM_KEY => values.default_zoom_pct = parse_zoom(value)?,
        UI_ZOOM_KEY => values.ui_zoom_pct = parse_zoom(value)?,
        CTRL_WHEEL_ZOOM_KEY => values.zooms_with_wheel = parse_choice(value, OFF, ON)?,
        TAB_DOTS_KEY => values.shows_tab_dots = parse_choice(value, OFF, ON)?,
        DEFAULT_SEARCH_URL_KEY if value.is_empty() => values.search_url = None,
        DEFAULT_SEARCH_URL_KEY => {
            values.search_url = Some(RemoteAddress::parse_search_engine(value).ok()?);
        }
        PICTURE_MEMORY_KEY => values.picture_memory_bytes = parse_picture_memory(value)?,
        THEME_KEY if value == FORMER_SYSTEM_THEME => values.theme = None,
        THEME_KEY => values.theme = Some(find_theme(file_themes, value)?),
        APP_THEME_KEY => {
            values.app_theme = match value {
                OFF => AppTheme::Off,
                SAME_AS_NAK => AppTheme::SameAsNak,
                id => AppTheme::Picked(find_theme(file_themes, id)?),
            };
        }
        CHECK_UPDATES_KEY => values.checks_updates = parse_choice(value, OFF, ON)?,
        _ => {}
    }
    Some(())
}

fn parse_kept_app(line: &str) -> Option<KeptApp> {
    let id = parse_key(line)?.strip_prefix(KEEP_COLORS_KEY_START)?.to_owned();
    let (_, name) = line.split_once(KEY_END)?;
    Some(KeptApp {
        id,
        name: name.trim().to_owned(),
    })
}

fn find_theme(file_themes: &[&'static Theme], id: &str) -> Option<&'static Theme> {
    list_themes(file_themes).find(|theme| theme.id == id)
}

// The line of Settings for the theme file `file_name`, when it draws a color with less than its least contrast
fn format_low_contrasts(file_name: &str, theme: &Theme) -> Option<String> {
    let mut pairs = String::new();
    for low in theme.find_low_contrasts().into_iter().flatten() {
        let comma = if pairs.is_empty() { "" } else { ", " };
        let _ = write!(pairs, "{comma}{} on {} {:.2}:1", low.key, low.on, low.ratio);
    }
    (!pairs.is_empty()).then(|| format!("Low contrast in {file_name} ({pairs})"))
}

fn find_stored_draft<'a>(stored_drafts: &'a [StoredDraft], start_id: &str) -> Option<&'a StoredDraft> {
    stored_drafts.iter().find(|stored| stored.start_id == start_id)
}

// The draft of `start` in `text`, read without the rules of a theme file, so a half-made draft comes back. A color
// the text lacks, or holds in a form the hex field of its row refuses, stays the color of `start`
fn parse_stored_draft(text: &str, start: &'static Theme) -> StoredDraft {
    let lines = split_lines(text);
    let mut stored = StoredDraft::from_theme(start, false);
    for (slot, (key, _)) in start.list_colors().into_iter().enumerate() {
        if let Some(rgba) = find_value(&lines, key).and_then(|value| parse_typed_color(key, value)) {
            stored.theme.set_color(slot, rgba);
            stored.is_for_nak |= slot >= PALETTE_SLOTS;
        }
    }
    // Save and the drafts write the palette mode as a file without the colors of nak
    if !stored.is_for_nak {
        stored.theme.follow_palette();
    }
    if let Some(name) = find_theme_name(text).filter(|name| is_theme_name(name)) {
        name.clone_into(&mut stored.name);
    }
    stored
}

// Every theme `settings.cfg` and `--theme` can name
fn list_themes(file_themes: &[&'static Theme]) -> impl Iterator<Item = &'static Theme> {
    list_theme_cards(file_themes).chain(&GRAYS[1..])
}

fn list_theme_cards(file_themes: &[&'static Theme]) -> impl Iterator<Item = &'static Theme> {
    THEMES.iter().chain(file_themes).copied()
}

fn parse_choice(value: &str, word_of_false: &str, word_of_true: &str) -> Option<bool> {
    (value == word_of_false || value == word_of_true).then_some(value == word_of_true)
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

fn parse_zoom(value: &str) -> Option<u16> {
    let zoom_pct = value.parse().ok()?;
    if FORMER_ZOOM_STEPS.contains(&zoom_pct) {
        return Some(calculate_nearest_zoom_step(zoom_pct));
    }
    ZOOM_STEPS.contains(&zoom_pct).then_some(zoom_pct)
}

fn parse_picture_memory(value: &str) -> Option<usize> {
    let mib: usize = value.parse().ok()?;
    let bytes = mib.checked_mul(BYTES_PER_MIB)?;
    PICTURE_MEMORY_STEPS.contains(&bytes).then_some(bytes)
}

fn parse_close_last_view(value: &str) -> Option<CloseLastView> {
    match value {
        HOME_ON_LAST_TAB => Some(CloseLastView::HomeOnLastTab),
        HOME_ON_EVERY_TAB => Some(CloseLastView::HomeOnEveryTab),
        CLOSE => Some(CloseLastView::Close),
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
        WheelStep::Lines(lines) => WheelStep::Lines(lines.saturating_sub(1).clamp(1, MAX_WHEEL_LINES)),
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
pub(crate) mod tests {
    use std::fs;

    use super::*;
    use crate::data_dir::tests::TempDir;
    use crate::data_dir::{build_home_data_dir, build_portable_dir, find_data_dir, find_move_target};
    use crate::os::files::FolderOwner;
    use crate::theme::tests::DUSK_FILE;

    const OS_DEFAULTS: Settings = Settings {
        scroll: ScrollPreferences {
            is_smooth: true,
            wheel_step: WheelStep::Lines(3),
            track_pages: false,
        },
        close_last_view: CloseLastView::HomeOnLastTab,
        always_shows_address_bar: false,
        fetches_symbols_on_load: false,
        default_zoom_pct: DEFAULT_ZOOM_PCT,
        ui_zoom_pct: DEFAULT_ZOOM_PCT,
        zooms_with_wheel: true,
        shows_tab_dots: true,
        search_url: None,
        picture_memory_bytes: DEFAULT_PICTURE_MEMORY_BYTES,
        checks_updates: true,
        theme: None,
        app_theme: AppTheme::Off,
    };

    pub(crate) fn read_temp_settings(dir: &TempDir, os_defaults: Settings) -> SettingsState {
        let data_dir = DataDir {
            path: dir.path.clone(),
            source: "--data-dir",
        };
        SettingsState::read(os_defaults, Some(data_dir))
    }

    fn read_settings(dir: &TempDir) -> SettingsState {
        read_temp_settings(dir, OS_DEFAULTS)
    }

    fn read_seen_file(dir: &TempDir) -> SeenFile {
        SeenFile::read(&dir.path.join(SETTINGS_FILE_NAME))
    }

    fn delete_key(state: &mut SettingsState, key: &str) {
        state.write_keys(&[KeyChange { key, value: None }]);
    }

    #[test]
    fn the_last_line_of_a_key_wins_and_a_value_out_of_range_keeps_the_os_value() {
        let dir = TempDir::create("settings-read");
        let text =
            "\u{feff}# wheel_lines=7\r\nwheel_lines=2\nwheel_lines=5\r\nsmooth_scroll=maybe\nscrollbar_track = page\n";
        fs::write(dir.path.join(SETTINGS_FILE_NAME), text).unwrap();
        let state = read_settings(&dir);
        assert!(matches!(state.values.scroll.wheel_step, WheelStep::Lines(5)));
        assert!(state.values.scroll.is_smooth);
        assert!(state.values.scroll.track_pages);
        assert_eq!(state.seen_file, read_seen_file(&dir));
        let warning = format!("{INVALID_VALUE_WARNING} smooth_scroll=maybe");
        assert_eq!(state.banner(), Some(warning.as_str()));
        let read_values = |text: &str| {
            let mut values = OS_DEFAULTS;
            apply_known_keys(&mut values, &split_lines(text), &[]);
            values.scroll
        };
        assert!(matches!(
            read_values("wheel_lines = 10").wheel_step,
            WheelStep::Lines(10)
        ));
        assert!(matches!(read_values("wheel_lines=page").wheel_step, WheelStep::Page));
        assert!(matches!(read_values("wheel_lines=0").wheel_step, WheelStep::Lines(3)));
        assert!(matches!(read_values("wheel_lines=11").wheel_step, WheelStep::Lines(3)));
        assert!(!read_values("scrollbar_track=left").track_pages);
        assert!(!read_values("smooth_scroll=off").is_smooth);
    }

    #[test]
    fn an_empty_file_means_no_changes_and_stays_on_disk_when_its_last_key_goes() {
        let dir = TempDir::create("settings-empty");
        let path = dir.path.join(SETTINGS_FILE_NAME);
        fs::write(&path, "").unwrap();
        let mut state = read_settings(&dir);
        assert!(matches!(state.values.scroll.wheel_step, WheelStep::Lines(3)));
        assert_eq!(state.seen_file, read_seen_file(&dir));
        state.write_key(WHEEL_LINES_KEY, "7");
        assert_eq!(fs::read_to_string(&path).unwrap(), "wheel_lines=7\n");
        assert!(matches!(state.values.scroll.wheel_step, WheelStep::Lines(7)));
        assert_eq!(state.seen_file, read_seen_file(&dir));
        delete_key(&mut state, WHEEL_LINES_KEY);
        assert_eq!(fs::read(&path).unwrap(), b"");
        assert!(matches!(state.values.scroll.wheel_step, WheelStep::Lines(3)));
        assert_eq!(state.seen_file, read_seen_file(&dir));
        assert!(state.banner().is_none());
    }

    #[test]
    fn a_written_key_keeps_comments_and_unknown_keys_and_takes_the_changes_of_other_windows() {
        let dir = TempDir::create("settings-write");
        let path = dir.path.join(SETTINGS_FILE_NAME);
        let text = "\u{feff}# mine\r\nfuture_key=1\nwheel_lines=2\nfuture_key=2\nwheel_lines=4\n";
        fs::write(&path, text).unwrap();
        let mut state = read_settings(&dir);
        assert!(matches!(state.values.scroll.wheel_step, WheelStep::Lines(4)));
        fs::write(&path, format!("{text}smooth_scroll=off\n")).unwrap();
        state.write_key(WHEEL_LINES_KEY, "page");
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "# mine\nfuture_key=2\nwheel_lines=page\nsmooth_scroll=off\n"
        );
        assert!(matches!(state.values.scroll.wheel_step, WheelStep::Page));
        assert!(!state.values.scroll.is_smooth);
        assert_eq!(state.seen_file, read_seen_file(&dir));
        delete_key(&mut state, SMOOTH_SCROLL_KEY);
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "# mine\nfuture_key=2\nwheel_lines=page\n"
        );
        assert!(state.values.scroll.is_smooth);
        assert!(state.banner().is_none());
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
        assert!(state.banner().is_some());
        assert!(matches!(state.values.scroll.wheel_step, WheelStep::Lines(3)));
        state.write_key(WHEEL_LINES_KEY, "7");
        assert!(state.banner().is_some());
        assert!(matches!(state.values.scroll.wheel_step, WheelStep::Lines(7)));
        assert_eq!(fs::read(&path).unwrap(), utf16);
        let mut without_folder = SettingsState::read(OS_DEFAULTS, None);
        assert!(without_folder.banner().is_none());
        without_folder.write_key(WHEEL_LINES_KEY, "7");
        assert!(without_folder.banner().is_some());
        assert!(matches!(without_folder.values.scroll.wheel_step, WheelStep::Lines(7)));
    }

    #[test]
    fn reset_to_defaults_removes_the_known_keys_in_one_write_and_keeps_comments_and_unknown_keys() {
        let dir = TempDir::create("settings-reset");
        let path = dir.path.join(SETTINGS_FILE_NAME);
        let text = "# mine\nwheel_lines=20\nfuture_key=1\nscrollbar_track=left\naddress_bar=always\n";
        fs::write(&path, text).unwrap();
        let mut state = read_settings(&dir);
        assert_eq!(
            state.banner().unwrap(),
            "Invalid value in settings.cfg, default used for wheel_lines=20, scrollbar_track=left"
        );
        assert!(state.has_known_keys());
        state.apply_action(SettingsAction::ScrollByPage);
        assert!(state.values.scroll.track_pages);
        assert!(state.values.always_shows_address_bar);
        assert_eq!(
            state.banner().unwrap(),
            "Invalid value in settings.cfg, default used for wheel_lines=20"
        );
        state.apply_action(SettingsAction::ResetToDefaults);
        assert_eq!(fs::read_to_string(&path).unwrap(), "# mine\nfuture_key=1\n");
        assert!(!state.has_known_keys());
        assert!(state.banner().is_none());
        assert!(!state.values.scroll.track_pages);
        assert!(!state.values.always_shows_address_bar);
    }

    // Catches a reset to the defaults that turns the daily check of updates back on, and an invalid value that turns
    // it off without a warning
    #[test]
    fn check_updates_outlives_a_reset_and_warns_on_an_invalid_value() {
        let dir = TempDir::create("settings-check-updates");
        let path = dir.path.join(SETTINGS_FILE_NAME);
        fs::write(&path, "check_updates=off\nwheel_lines=5\n").unwrap();
        let mut state = read_settings(&dir);
        assert!(!state.values.checks_updates);
        state.apply_action(SettingsAction::ResetToDefaults);
        assert_eq!(fs::read_to_string(&path).unwrap(), "check_updates=off\n");
        assert!(!state.values.checks_updates);
        fs::write(&path, "check_updates=maybe\n").unwrap();
        assert!(state.read_changed_file());
        assert!(state.values.checks_updates);
        assert_eq!(
            state.banner().unwrap(),
            "Invalid value in settings.cfg, default used for check_updates=maybe"
        );
    }

    #[test]
    fn a_file_changed_by_another_window_is_read_once_and_a_removed_file_brings_back_the_os_values() {
        let dir = TempDir::create("settings-changed");
        let path = dir.path.join(SETTINGS_FILE_NAME);
        let mut state = read_settings(&dir);
        assert!(!state.read_changed_file());
        fs::write(&path, "wheel_lines=5\n").unwrap();
        assert!(state.read_changed_file());
        assert!(matches!(state.values.scroll.wheel_step, WheelStep::Lines(5)));
        assert!(!state.read_changed_file());
        fs::write(&path, b"wheel_lines=\xff\xff\n").unwrap();
        assert!(state.read_changed_file());
        assert!(state.banner().is_some());
        assert!(matches!(state.values.scroll.wheel_step, WheelStep::Lines(5)));
        fs::remove_file(&path).unwrap();
        assert!(state.read_changed_file());
        assert!(state.banner().is_none());
        assert!(matches!(state.values.scroll.wheel_step, WheelStep::Lines(3)));
        assert!(!state.read_changed_file());
    }

    #[test]
    fn a_file_that_could_not_be_read_is_read_again_once_it_is_removed() {
        let dir = TempDir::create("settings-unread");
        let path = dir.path.join(SETTINGS_FILE_NAME);
        fs::write(&path, b"wheel_lines=\xff\xff\n").unwrap();
        let mut state = read_settings(&dir);
        assert!(state.banner().is_some());
        fs::remove_file(&path).unwrap();
        assert!(state.read_changed_file());
        assert!(state.banner().is_none());
        assert!(!state.read_changed_file());

        fs::write(&path, b"wheel_lines=\xff\xff\n").unwrap();
        state.apply_action(SettingsAction::ScrollByPage);
        assert!(state.banner().is_some());
        fs::remove_file(&path).unwrap();
        assert!(state.read_changed_file());
        assert!(state.banner().is_none());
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

    // Catches a zoom key that a write or a read loses, a zoom off the steps that the page could not mark as selected, and a
    // reset that leaves a zoom key in the file.
    #[test]
    fn the_zoom_keys_round_trip_take_only_a_step_and_leave_with_a_reset() {
        let dir = TempDir::create("settings-zoom");
        let path = dir.path.join(SETTINGS_FILE_NAME);
        let read_zoom = |values: &Settings| (values.default_zoom_pct, values.ui_zoom_pct, values.zooms_with_wheel);
        let [smallest, small, largest] = [0, 1, ZOOM_STEPS.len() - 1].map(|index| ZOOM_STEPS[index]);
        let mut state = read_settings(&dir);
        assert_eq!(read_zoom(&state.values), (100, 100, true));
        state.apply_action(SettingsAction::SetDefaultZoom(largest));
        state.apply_action(SettingsAction::SetUiZoom(small));
        state.apply_action(SettingsAction::ToggleWheelZoom);
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            format!("default_zoom={largest}\nui_zoom={small}\nctrl_wheel_zoom=off\n")
        );
        assert_eq!(read_zoom(&state.values), (largest, small, false));
        assert_eq!(read_zoom(&read_settings(&dir).values), (largest, small, false));

        fs::write(&path, "default_zoom=105\nui_zoom=0\nctrl_wheel_zoom=maybe\n").unwrap();
        assert!(state.read_changed_file());
        assert_eq!(read_zoom(&state.values), (100, 100, true));
        assert_eq!(
            state.banner().unwrap(),
            "Invalid value in settings.cfg, default used for default_zoom=105, ui_zoom=0, ctrl_wheel_zoom=maybe"
        );

        let text = format!("default_zoom={smallest}\nui_zoom={largest}\nctrl_wheel_zoom=off\n");
        fs::write(&path, text).unwrap();
        assert!(state.read_changed_file());
        assert_eq!(read_zoom(&state.values), (smallest, largest, false));
        state.apply_action(SettingsAction::ResetToDefaults);
        assert_eq!(fs::read_to_string(&path).unwrap(), "");
        assert_eq!(read_zoom(&state.values), (100, 100, true));
    }

    // Catches an empty search address that warns, a search address the file loses, an invalid one kept without a word, and
    // a reset that leaves it in the file
    #[test]
    fn the_search_address_reads_from_the_file_warns_when_invalid_and_leaves_with_a_reset() {
        let dir = TempDir::create("settings-search");
        let path = dir.path.join(SETTINGS_FILE_NAME);
        fs::write(&path, "default_search_url=\n").unwrap();
        let mut state = read_settings(&dir);
        assert!(state.values.search_url.is_none());
        assert!(state.banner().is_none());

        fs::write(&path, "default_search_url=nak://find.example/s?lang=en\n").unwrap();
        assert!(state.read_changed_file());
        let engine = state.values.search_url.as_ref().map(RemoteAddress::to_string);
        assert_eq!(engine.as_deref(), Some("nak://find.example/s?lang=en"));

        fs::write(&path, "default_search_url=https://find.example\n").unwrap();
        assert!(state.read_changed_file());
        assert!(state.values.search_url.is_none());
        assert_eq!(
            state.banner().unwrap(),
            "Invalid value in settings.cfg, default used for default_search_url=https://find.example"
        );

        fs::write(&path, "default_search_url=nak://find.example\n").unwrap();
        assert!(state.read_changed_file());
        state.apply_action(SettingsAction::ResetToDefaults);
        assert_eq!(fs::read_to_string(&path).unwrap(), "");
        assert!(state.values.search_url.is_none());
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

        state.apply_action(SettingsAction::NeverShowHome);
        state.apply_action(SettingsAction::AutoHideAddressBar);
        state.apply_action(SettingsAction::FetchSymbolsOnFault);
        assert_eq!(state.values.close_last_view, CloseLastView::Close);
        assert!(!state.values.always_shows_address_bar);
        assert!(!state.values.fetches_symbols_on_load);
        state.apply_action(SettingsAction::ShowHomeOnLastTab);
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "close_last_view=home_on_last_tab\naddress_bar=auto_hide\nsymbol_fetch=on_fault\n"
        );
        assert!(state.banner().is_none());

        let text = "close_last_view=sometimes\naddress_bar=maybe\nsymbol_fetch=never\ntheme=sepia\napp_theme=sepia\n";
        fs::write(&path, text).unwrap();
        assert!(state.read_changed_file());
        assert_eq!(state.values.close_last_view, CloseLastView::HomeOnLastTab);
        assert!(!state.values.always_shows_address_bar);
        assert!(!state.values.fetches_symbols_on_load);
        assert!(state.values.theme.is_none());
        assert_eq!(state.values.app_theme, AppTheme::Off);
        assert_eq!(
            state.banner().unwrap(),
            "Invalid value in settings.cfg, default used for close_last_view=sometimes, address_bar=maybe, symbol_fetch=never, theme=sepia, app_theme=sepia"
        );

        fs::write(&path, "theme=system\n").unwrap();
        assert!(state.read_changed_file());
        assert!(state.theme().id == "slate" && state.banner().is_none());
    }

    // Catches a move that leaves the nak-data folder beside the program, where the next start would find it first, a
    // move back that takes the data from the computer, a window that keeps writing to the old folder, and a failed copy
    // that changes the folder of the window
    #[test]
    fn a_move_of_the_data_folder_carries_the_settings_and_the_window_writes_where_they_went() {
        let root = TempDir::create("settings-move");
        let program = root.path.join("program");
        let home = root.path.join("home");
        let portable = build_portable_dir(&program);
        let home_data = build_home_data_dir(&home);
        fs::create_dir_all(&portable).unwrap();
        fs::write(portable.join(SETTINGS_FILE_NAME), "address_bar=always\n").unwrap();
        let find = || find_data_dir(None, None, Some(&program), Some(&home)).unwrap();
        let mut state = SettingsState::read(OS_DEFAULTS, Some(find()));
        state.move_target = find_move_target(&find(), Some(&program), Some(&home));
        fs::create_dir_all(&home).unwrap();
        fs::write(&home_data, "a file where the folder goes").unwrap();
        state.apply_action(SettingsAction::MoveDataDir);
        assert!(state.banner().is_some());
        assert_eq!(state.data_dir.as_ref().unwrap().path, portable);
        assert!(portable.join(SETTINGS_FILE_NAME).is_file());

        fs::remove_file(&home_data).unwrap();
        state.apply_action(SettingsAction::MoveDataDir);
        assert!(state.banner().is_none());
        assert!(!portable.exists());
        assert_eq!(find().path, home_data);
        assert_eq!(state.data_dir.as_ref().unwrap().path, home_data);
        assert!(state.values.always_shows_address_bar);
        state.apply_action(SettingsAction::ToggleTabDots);
        let written = "address_bar=always\ntab_dots=off\n";
        assert_eq!(fs::read_to_string(home_data.join(SETTINGS_FILE_NAME)).unwrap(), written);

        state.apply_action(SettingsAction::MoveDataDir);
        assert_eq!(find().path, portable);
        assert_eq!(fs::read_to_string(portable.join(SETTINGS_FILE_NAME)).unwrap(), written);
        assert!(home_data.join(SETTINGS_FILE_NAME).is_file());
        assert_eq!(state.move_target.as_ref().unwrap().path, home_data);
    }

    #[test]
    fn a_move_from_a_folder_of_the_computer_that_is_not_there_yet_makes_the_nak_data_folder() {
        let root = TempDir::create("settings-move-unwritten");
        let program = root.path.join("program");
        let home = root.path.join("home");
        let find = || find_data_dir(None, None, Some(&program), Some(&home)).unwrap();
        let mut state = SettingsState::read(OS_DEFAULTS, Some(find()));
        state.move_target = find_move_target(&find(), Some(&program), Some(&home));
        state.apply_action(SettingsAction::MoveDataDir);
        assert!(state.banner().is_none());
        let portable = build_portable_dir(&program);
        assert!(portable.is_dir());
        assert_eq!(state.data_dir.as_ref().unwrap().path, portable);
        assert_eq!(find().path, portable);
    }

    // Catches a click that reads the pick of another window before the theme file it names, which leaves the default theme
    // and a message on an invalid value
    #[test]
    fn a_setting_written_after_another_window_saved_and_picked_a_theme_finds_its_file() {
        let dir = TempDir::create("settings-new-theme");
        let mut state = read_temp_settings(&dir, OS_DEFAULTS);
        let themes = dir.path.join(THEMES_DIR_NAME);
        fs::create_dir(&themes).unwrap();
        fs::write(themes.join("dusk.theme"), DUSK_FILE).unwrap();
        fs::write(dir.path.join(SETTINGS_FILE_NAME), "theme=dusk\napp_theme=dusk\n").unwrap();

        state.apply_action(SettingsAction::ScrollByPage);
        assert!(state.banner().is_none());
        assert_eq!(state.theme().id, "dusk");
        assert_eq!(state.find_app_theme("app").map(|theme| theme.id), Some("dusk"));
    }

    // Catches a setting written in a window whose nak-data folder another window moved to the computer, which made the
    // folder again beside the program, where the next start finds it first
    #[test]
    fn a_setting_written_after_another_window_moved_the_nak_data_folder_does_not_make_it_again() {
        let root = TempDir::create("settings-moved-portable");
        let program = root.path.join("program");
        let portable = build_portable_dir(&program);
        fs::create_dir_all(&portable).unwrap();
        let data_dir = find_data_dir(None, None, Some(&program), Some(&root.path.join("home"))).unwrap();
        let mut state = SettingsState::read(OS_DEFAULTS, Some(data_dir));
        fs::remove_dir_all(&portable).unwrap();
        state.apply_action(SettingsAction::ToggleTabDots);
        assert!(!portable.exists());
        assert!(state.banner().is_some());
    }

    fn ask_first_run(state: &mut SettingsState, home: &Path) {
        let is_named = state.data_dir.as_ref().unwrap().is_named();
        let install_dir = PathBuf::from("programs").join("nak");
        state.first_run = Some(FirstRun::new(install_dir, build_home_data_dir(home), is_named));
    }

    // Catches a portable answer saved on the computer and a reset that brings the question back
    #[test]
    fn use_portable_makes_the_nak_data_folder_and_its_answer_stays_through_a_reset() {
        let root = TempDir::create("first-run-portable");
        let program = root.path.join("program");
        let home = root.path.join("home");
        let find = || find_data_dir(None, None, Some(&program), Some(&home)).unwrap();
        let mut state = SettingsState::read(OS_DEFAULTS, Some(find()));
        state.move_target = find_move_target(&find(), Some(&program), Some(&home));
        assert!(!state.is_first_run_answered());
        ask_first_run(&mut state, &home);
        state.apply_action(SettingsAction::ChoosePortable);
        let portable = build_portable_dir(&program);
        assert!(state.first_run.is_none());
        assert!(state.banner().is_none());
        let settings_file = portable.join(SETTINGS_FILE_NAME);
        assert_eq!(fs::read_to_string(&settings_file).unwrap(), "first_run_answered=true\n");
        assert_eq!(state.data_dir.as_ref().unwrap().path, portable);
        assert_eq!(state.move_target.as_ref().unwrap().path, build_home_data_dir(&home));
        assert!(!home.exists());
        assert_eq!(find().path, portable);
        state.apply_action(SettingsAction::ToggleTabDots);
        state.apply_action(SettingsAction::ResetToDefaults);
        assert_eq!(fs::read_to_string(&settings_file).unwrap(), "first_run_answered=true\n");
        assert!(SettingsState::read(OS_DEFAULTS, Some(find())).is_first_run_answered());
    }

    // Catches a nak-data folder left beside the program and an answer the copy overwrites
    #[test]
    fn a_portable_answer_with_the_settings_on_the_computer_moves_the_nak_data_folder_there() {
        let root = TempDir::create("first-run-to-computer");
        let program = root.path.join("program");
        let home = root.path.join("home");
        let portable = build_portable_dir(&program);
        fs::create_dir_all(&portable).unwrap();
        fs::write(portable.join(SETTINGS_FILE_NAME), "address_bar=always\n").unwrap();
        let find = || find_data_dir(None, None, Some(&program), Some(&home)).unwrap();
        let mut state = SettingsState::read(OS_DEFAULTS, Some(find()));
        state.move_target = find_move_target(&find(), Some(&program), Some(&home));
        ask_first_run(&mut state, &home);
        state.apply_action(SettingsAction::ToggleSavesBesideExe);
        state.apply_action(SettingsAction::ChoosePortable);
        let home_data = build_home_data_dir(&home);
        assert!(state.first_run.is_none());
        assert!(!portable.exists());
        assert_eq!(
            fs::read_to_string(home_data.join(SETTINGS_FILE_NAME)).unwrap(),
            "address_bar=always\nfirst_run_answered=true\n"
        );
        assert_eq!(state.data_dir.as_ref().unwrap().path, home_data);
        assert!(state.values.always_shows_address_bar);
        assert!(SettingsState::read(OS_DEFAULTS, Some(find())).is_first_run_answered());
    }

    // Catches a question that closes without a saved answer and an error without the way out
    #[test]
    fn a_nak_data_folder_that_cannot_be_made_keeps_the_question_open_with_the_way_out() {
        let root = TempDir::create("first-run-unwritable");
        let program = root.path.join("program");
        let home = root.path.join("home");
        fs::create_dir_all(&program).unwrap();
        fs::write(build_portable_dir(&program), "a file where the folder goes").unwrap();
        let find = || find_data_dir(None, None, Some(&program), Some(&home)).unwrap();
        let mut state = SettingsState::read(OS_DEFAULTS, Some(find()));
        state.move_target = find_move_target(&find(), Some(&program), Some(&home));
        ask_first_run(&mut state, &home);
        state.apply_action(SettingsAction::ChoosePortable);
        let error = state
            .first_run
            .as_ref()
            .and_then(|first_run| first_run.error.as_deref());
        assert!(
            error.is_some_and(|error| error.contains(SAVES_BESIDE_EXE_LABEL)),
            "{error:?}"
        );
        assert_eq!(state.data_dir.as_ref().unwrap().path, build_home_data_dir(&home));
        assert!(!home.exists());
        state.apply_action(SettingsAction::ToggleSavesBesideExe);
        state.apply_action(SettingsAction::ChoosePortable);
        assert!(state.first_run.is_none());
        assert!(state.is_first_run_answered());
        assert!(SettingsState::read(OS_DEFAULTS, Some(find())).is_first_run_answered());

        let portable = build_portable_dir(&program);
        fs::remove_file(&portable).unwrap();
        fs::create_dir_all(portable.join(SETTINGS_FILE_NAME)).unwrap();
        let mut state = SettingsState::read(OS_DEFAULTS, Some(find()));
        ask_first_run(&mut state, &home);
        state.apply_action(SettingsAction::ChoosePortable);
        let error = (state.first_run.as_ref()).and_then(|first_run| first_run.error.as_deref());
        assert!(
            error.is_some_and(|error| !error.contains(SAVES_BESIDE_EXE_LABEL)),
            "{error:?}"
        );
    }

    // Catches a nak-data folder that replaces the data of the computer, and one that is lost
    #[test]
    fn a_portable_answer_on_the_computer_keeps_the_data_there_and_sets_the_nak_data_folder_aside() {
        let root = TempDir::create("first-run-used-home");
        let program = root.path.join("program");
        let home = root.path.join("home");
        let portable = build_portable_dir(&program);
        let home_data = build_home_data_dir(&home);
        for (dir, text) in [(&portable, "address_bar=always\n"), (&home_data, "tab_dots=off\n")] {
            fs::create_dir_all(dir).unwrap();
            fs::write(dir.join(SETTINGS_FILE_NAME), text).unwrap();
        }
        let find = || find_data_dir(None, None, Some(&program), Some(&home)).unwrap();
        let mut state = SettingsState::read(OS_DEFAULTS, Some(find()));
        state.move_target = find_move_target(&find(), Some(&program), Some(&home));
        ask_first_run(&mut state, &home);
        state.apply_action(SettingsAction::ToggleSavesBesideExe);
        state.apply_action(SettingsAction::ChoosePortable);
        assert!(state.first_run.is_none());
        assert_eq!(
            fs::read_to_string(home_data.join(SETTINGS_FILE_NAME)).unwrap(),
            "tab_dots=off\nfirst_run_answered=true\n"
        );
        assert!(!portable.exists());
        let set_aside = program.join("nak-data.old").join(SETTINGS_FILE_NAME);
        assert_eq!(fs::read_to_string(set_aside).unwrap(), "address_bar=always\n");
        assert_eq!(state.data_dir.as_ref().unwrap().path, home_data);
        assert!(!state.values.shows_tab_dots);
    }

    // Catches an Install answer saved in a nak-data folder that travels to other computers
    #[test]
    fn install_saves_its_answer_in_the_folder_of_the_installed_copy() {
        let root = TempDir::create("first-run-install");
        let program = root.path.join("program");
        let home = root.path.join("home");
        let portable = build_portable_dir(&program);
        fs::create_dir_all(&portable).unwrap();
        let find = || find_data_dir(None, None, Some(&program), Some(&home)).unwrap();
        let mut state = SettingsState::read(OS_DEFAULTS, Some(find()));
        ask_first_run(&mut state, &home);
        state.apply_action(SettingsAction::ChooseInstall);
        assert!(state.first_run.is_none());
        assert!(!portable.join(SETTINGS_FILE_NAME).exists());
        assert_eq!(state.data_dir.as_ref().unwrap().path, portable);
        let installed = find_data_dir(None, None, None, Some(&home)).unwrap();
        assert!(SettingsState::read(OS_DEFAULTS, Some(installed)).is_first_run_answered());
    }

    // Catches an install request of the first start whose answer waits for the event loop, which a window that closes
    // after the install loses
    #[test]
    fn the_install_request_of_the_first_start_writes_its_answer_itself() {
        let root = TempDir::create("first-run-request");
        let home = root.path.join("home");
        let find = || find_data_dir(None, None, None, Some(&home)).unwrap();
        let mut state = SettingsState::read(OS_DEFAULTS, Some(find()));
        ask_first_run(&mut state, &home);
        state.uses_system = true;
        let install = state.build_install_request(SettingsAction::Install);
        assert!(matches!(
            install,
            Some(InstallRequest::Install {
                after_install: None,
                ..
            })
        ));
        let request = state.build_install_request(SettingsAction::ChooseInstall);
        let Some(InstallRequest::Install {
            after_install: Some(after_install),
            ..
        }) = request
        else {
            panic!("the install of the first start has no answer to write");
        };
        assert!(!SettingsState::read(OS_DEFAULTS, Some(find())).is_first_run_answered());
        after_install().unwrap();
        assert!(SettingsState::read(OS_DEFAULTS, Some(find())).is_first_run_answered());
    }

    // Catches an answer outside a folder named by --data-dir and a second window that keeps asking
    #[test]
    fn a_named_folder_keeps_the_answer_and_a_second_window_stops_asking() {
        let root = TempDir::create("first-run-named");
        let program = root.path.join("program");
        let home = root.path.join("home");
        let profile = root.path.join("profile");
        let find = || find_data_dir(Some(&profile), None, Some(&program), Some(&home)).unwrap();
        let [mut first, mut second] = [(); 2].map(|()| {
            let mut state = SettingsState::read(OS_DEFAULTS, Some(find()));
            ask_first_run(&mut state, &home);
            state
        });
        first.apply_action(SettingsAction::ToggleSavesBesideExe);
        assert!(
            first
                .first_run
                .as_ref()
                .is_some_and(|first_run| first_run.saves_beside_exe.is_none())
        );
        first.apply_action(SettingsAction::ChooseInstall);
        assert!(first.first_run.is_none());
        assert!(!program.exists() && !home.exists());
        assert!(second.first_run.is_some());
        assert!(second.read_changed_file());
        assert!(second.first_run.is_none());
    }

    fn hold_data_dir(program: &Path, home: &Path, has_mark_of_web: bool) -> SettingsState {
        let data_dir = find_data_dir(None, None, Some(program), Some(home)).unwrap();
        assert!(data_dir.is_portable());
        let mut state = SettingsState::read(OS_DEFAULTS, None);
        let install_dir = PathBuf::from("programs").join("nak");
        state.held_data_dir = Some(HeldDataDir {
            move_target: find_move_target(&data_dir, Some(program), Some(home)),
            data_dir,
            signals: DataDirSignals {
                owner: FolderOwner::Person,
                has_mark_of_web,
                place: None,
            },
            first_run: Some(FirstRun::new(install_dir, build_home_data_dir(home), false)),
        });
        state
    }

    fn write_planted_folder(program: &Path) -> PathBuf {
        let portable = build_portable_dir(program);
        fs::create_dir_all(portable.join("crashes")).unwrap();
        fs::write(
            portable.join(SETTINGS_FILE_NAME),
            "tab_dots=off\ndefault_search_url=nak://find.example/s\n",
        )
        .unwrap();
        fs::write(portable.join("crashes").join("nak-crash-1-1.txt"), "report").unwrap();
        portable
    }

    // Catches an answer that leaves the folder out, a first start not asked after it, and a mark left in a subfolder
    #[test]
    fn use_this_folder_gives_the_held_folder_to_the_window_and_asks_the_first_start_after() {
        let root = TempDir::create("held-use");
        let program = root.path.join("program");
        let home = root.path.join("home");
        let portable = write_planted_folder(&program);
        let marked = [
            portable.join(SETTINGS_FILE_NAME),
            portable.join("crashes").join("nak-crash-1-1.txt"),
        ]
        .map(|file| PathBuf::from(format!("{}:Zone.Identifier", file.display())));
        if cfg!(windows) {
            for stream in &marked {
                fs::write(stream, "[ZoneTransfer]").unwrap();
            }
        }
        let mut state = hold_data_dir(&program, &home, cfg!(windows));
        state.apply_action(SettingsAction::UseHeldDataDir);
        assert!(state.held_data_dir.is_none());
        assert_eq!(state.data_dir.as_ref().unwrap().path, portable);
        assert_eq!(state.move_target.as_ref().unwrap().path, build_home_data_dir(&home));
        assert!(!state.values.shows_tab_dots);
        assert!(state.values.search_url.is_some());
        assert!(state.first_run.is_some());
        assert_eq!(state.find_portable_path(), Some(portable.as_path()));
        assert!(state.banner().is_none());
        if cfg!(windows) {
            assert!(marked.iter().all(|stream| !stream.exists()));
        }
    }

    // Catches a planted search address after Start clean, a change written into the folder, and an Install that takes it
    #[test]
    fn start_clean_keeps_the_defaults_in_memory_and_leaves_the_held_folder_as_it_is() {
        let root = TempDir::create("held-clean");
        let program = root.path.join("program");
        let home = root.path.join("home");
        let portable = write_planted_folder(&program);
        let before = fs::read(portable.join(SETTINGS_FILE_NAME)).unwrap();
        let mut state = hold_data_dir(&program, &home, false);
        state.apply_action(SettingsAction::StartClean);
        assert!(state.find_portable_path().is_none());
        assert!(state.held_data_dir.is_none());
        assert!(state.data_dir.is_none());
        assert!(state.first_run.is_none());
        state.apply_action(SettingsAction::ToggleTabDots);
        assert!(!state.values.shows_tab_dots);
        assert!(state.values.search_url.is_none());
        assert_eq!(state.banner(), Some(NO_DATA_DIR_ERROR));
        assert_eq!(fs::read(portable.join(SETTINGS_FILE_NAME)).unwrap(), before);
        assert!(!home.exists());
    }
}
