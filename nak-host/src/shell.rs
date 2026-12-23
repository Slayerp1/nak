//! Tabbed and split window chrome built on `nak_ui` over its own `LayoutSolver`.
//! Routes window input across tabs, panes, address editing, drags, and guest input capture, schedules guest render
//! jobs across the main thread and workers up to a frame deadline, solves every visible `View` into the shared frame
//! slot, and appends the shell and DevTools primitives into the same draw call.
#![forbid(unsafe_code)]

use std::array;
use std::collections::HashMap;
use std::fmt::Display;
use std::fs;
use std::io;
use std::iter;
use std::mem;
use std::path::Path;
use std::ptr;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use winit::dpi::PhysicalPosition;
use winit::event::{Ime, KeyEvent, MouseButton, MouseScrollDelta};
use winit::event_loop::EventLoopProxy;
use winit::keyboard::{Key, KeyCode, ModifiersState, NamedKey, PhysicalKey};
use winit::window::CursorIcon;

use crate::color_field::{ColorMemory, Hsv, find_place, resolve_hsv, to_hue};
use crate::crash_report::{self, ignore_poison};
use crate::data_dir::{CRASHES_DIR_NAME, DataDir};
use crate::frame_log::{FrameRecord, RESERVED_FRAMES};
use crate::glyphs::HostFonts;
use crate::gpu_primitive::GpuPrimitive;
use crate::input_region::HostEnvironment;
use crate::layout::{
    ClipRect, FocusedField, FontMetrics, GroupStep, LayoutSolveResult, LayoutSolver, MAX_PERMILLE, OpenLayer,
    PressDismissals, SizeMetrics, TargetError, TextPos, TextSelection, TooltipTrigger, measure_text_width,
};
use crate::link::address_preview::AddressParts;
use crate::link::{ResolvedTarget, escape_target, resolve_target};
use crate::local_files::opens_same_app;
use crate::net::{KeySource, LoadError, NetClient, NetEvent, NetEventKind, RemoteAddress, WakeProxy};
use crate::os::clipboard::{read_clipboard, write_clipboard};
use crate::os::environment::read_utc_offset_minutes;
use crate::os::files::open_external_url;
use crate::pages::{
    DRAFT_NAME, HostPage, PinFailureAction, SEARCH_ENGINE_ROW, find_draft_field, find_draft_lit, find_opened_page,
    find_pin_failure_action, find_replace_focus, find_settings_action, find_zoom_at_permille, is_search_url_field,
    is_selected_setting,
};
use crate::pins::{PinStore, PinStoreError, SameKey};
use crate::renderer::{FrameSlot, ImageTable, RING_SLOT_PRIMITIVES};
use crate::scale::{
    calculate_zoom_step, compose_scale, resolve_scale_permille, to_device_font_size, to_device_px, to_logical_size,
    to_logical_subpx,
};
use crate::scroll::{HORIZONTAL, ScrollStates, Scrollbar, VERTICAL, WheelStep};
use crate::settings::{AppTheme, CloseLastView, SearchDraft, SettingsAction, SettingsState, StepSource};
use crate::text_edit::{TextEdit, TextUnit, extend_unit_selection};
use crate::tooltip::TooltipState;
use crate::typed_address::{BarTarget, TypedAddress, make_absolute, parse_bar_text};
use crate::update::{TrustedKeys, UpdatePolicy, Updater, build_release_source, read_unix_secs};
use crate::view::history::{HistoryWrite, Navigation, ViewAddress};
use crate::view::{
    APP_MODE_REFUSAL_LINE, BarReveal, FrameTimings, Guest, GuestAddress, LoadRequest, NO_POINTER, ROOT_ROUTE,
    RenderDeadlines, RenderJob, TaskbarApp, View, calculate_elapsed_us, find_document_path, limit_path_copies,
};
use decode_threads::{DecodeReply, DecodeResult, DecodeThreads, order_decode_requests};
use devtools::{
    DEVTOOLS_CORNER, DEVTOOLS_EDGES, DEVTOOLS_LEFT_EDGE, DEVTOOLS_TABS, DEVTOOLS_TOP_EDGE, DevTools, DevToolsDrag,
    DevToolsTab, ENGINE, InspectedElement, PRESENT_MODE, format_hex, write_devtools, write_inspector_boxes,
};
use edges::write_edge_boxes;
use guest_input::{Capture, calculate_logical_key, calculate_modifiers, calculate_wheel, find_hid_scancode};
use nak_abi::element::{
    COLOR_FIELD_HUE, COLOR_FIELD_SQUARE, CURSOR_AUTO, CURSOR_COL_RESIZE, CURSOR_CROSSHAIR, CURSOR_DEFAULT, CURSOR_GRAB,
    CURSOR_GRABBING, CURSOR_MOVE, CURSOR_NESW_RESIZE, CURSOR_NOT_ALLOWED, CURSOR_NWSE_RESIZE, CURSOR_POINTER,
    CURSOR_ROW_RESIZE, CURSOR_TEXT, DISABLED_ID, ROLE_LINK, ROLE_SLIDER,
};
use nak_abi::event::{
    ENV_DARK, POINTER_ACTION_CANCEL, POINTER_ACTION_DOWN, POINTER_ACTION_MOVE, POINTER_ACTION_UP, POINTER_BUTTON_BACK,
    POINTER_BUTTON_FORWARD, POINTER_BUTTON_MIDDLE, POINTER_BUTTON_PRIMARY, POINTER_BUTTON_SECONDARY,
    POINTER_KIND_MOUSE, PointerEvent, SUBPX_PER_UNIT,
};
use nak_abi::frame::{
    DEFAULT_SCALE_PERMILLE, FRAME_HOVER_IDS, FRAME_INPUT_HAS_CAPTURE, FRAME_INPUT_TEXT_EDITED,
    FRAME_INPUT_TEXT_SUBMITTED, FrameContext,
};
use nak_abi::nak_file::NAK_FILE_SUFFIX;
use nak_ui::{Style, id, item_id, item_index};
use shortcuts::{ShellAction, find_shortcut_action, find_shortcut_label, is_letter_key};
pub(crate) use tab::MAX_VIEWS;
use tab::{OpenError, Tab};
use ui::{
    ADDRESS_ID_NAME, BANNER_UPDATES_ID_NAME, BAR_BACK_ID_NAME, BAR_FORWARD_ID_NAME, BAR_RELOAD_ID_NAME, BarTip,
    BarTips, CONTEXT_MENU_PANEL, COPY_KEY, CORNER_BOX_FONT_PX, CORNER_BOX_PADDING_X, CORNER_BOX_PADDING_Y, CutTip,
    DEVTOOLS, DISMISS_LOAD_ID_NAME, DISMISS_OPEN_ERROR, DIVIDER_CROSS, DIVIDER_X, DIVIDER_X2, DIVIDER_Y, DIVIDERS,
    ITEM_APP_COLORS, ITEM_BACK, ITEM_CLOSE_LEFT, ITEM_CLOSE_OTHERS, ITEM_CLOSE_RIGHT, ITEM_CLOSE_TAB, ITEM_COPY,
    ITEM_COPY_LINK, ITEM_CUT, ITEM_FORWARD, ITEM_NEW_TAB, ITEM_OPEN_LINK_TAB, ITEM_OPEN_LINK_VIEW, ITEM_ORIGIN_KEY,
    ITEM_PASTE, ITEM_PASTE_AND_GO, ITEM_REDO, ITEM_RELOAD, ITEM_RELOAD_TAB, ITEM_SELECT_ALL, ITEM_UNDO, KEY_ID_NAME,
    KEY_PANEL, MENU, MENU_DEVTOOLS, MENU_LINE, MenuEntry, NEW_TAB, NEW_TAB_BESIDE, NEW_VIEW, OPEN_LICENSES,
    OPEN_SEARCH_SETTINGS, OPEN_SETTINGS, OPEN_SHORTCUTS, OPEN_UPDATES, RELOAD_VIEW_ID_NAME, RESUME_ID_NAME,
    RETRY_LOAD_ID_NAME, SEARCH_ID_NAME, SPINNER_DOTS, SPLIT, TAB_CLOSE_ID_NAME, TAB_ID_NAME, VIEW_CLOSE_ID_NAME,
    ZOOM_RESET_ID_NAME, write_active_border, write_address_preview, write_autoscroll_ring, write_capture_pill,
    write_cells, write_context_menu, write_cut_tooltip, write_dividers, write_loading_pill, write_viewport_size,
    write_window_bar,
};
use workers::RenderWorkers;

mod decode_threads;
mod devtools;
mod edges;
mod guest_input;
mod shortcuts;
mod tab;
mod ui;
mod workers;

pub const BAR_HEIGHT: u16 = 32;
// @SECURITY The Views of a frame of the window rasterize new glyphs for at most this long, and the rest wait for the next
// frame, so a guest that asks for tens of thousands of new glyphs in every frame keeps the window answering
pub const VIEW_BAKE_BUDGET: Duration = Duration::from_millis(16);
const REVEAL_ZONE_PX: u16 = BAR_HEIGHT / 2;
const BAR_REVEAL_DURATION: Duration = Duration::from_millis(1500);
const SPINNER_STEP_US: u64 = 100_000;
// A load of a window in app mode that ends sooner shows no spinner, so a fast link does not flash one
const APP_SPINNER_DELAY_US: u64 = 200_000;
const BODY_PADDING: u16 = 8;
const COLOR_STEP: i16 = 10;
const COLOR_PAGE_STEP: i16 = 100;
const MULTI_CLICK_TIME: Duration = Duration::from_millis(500);
const MULTI_CLICK_DISTANCE_PX: u16 = 4;
const RESIZE_REPEAT_INTERVAL: Duration = Duration::from_millis(120);
const EDGE_SCROLL_BELT_PX: u16 = 20;
const EDGE_SCROLL_SPEED_PER_PX: f64 = 20.0;
const MAX_AUTOSCROLL_STEP: Duration = Duration::from_millis(50);
const AUTOSCROLL_DEADZONE_PX: u16 = 15;
const AUTOSCROLL_EXPONENT: f64 = 2.2;
const AUTOSCROLL_SPEED_FACTOR: f64 = 0.02;
const SCROLL_FONT_PX: u16 = 14;
const VIEWPORT_SIZE_DIGITS: usize = 4;
/// A line of the wheel in logical pixels, the 100/3 of Chromium and WebKit on Windows, so the 3 lines of Windows move 100 px.
const WHEEL_LINE_PX: f64 = 100.0 / 3.0;
const ZOOM_WHEEL_STEP_PX: u16 = 50;
const SWIPE_WINDOW: Duration = Duration::from_millis(80);
const WHEEL_LATCH: Duration = Duration::from_millis(150);
const TRACK_REPEAT_DELAY: Duration = Duration::from_millis(350);
const TRACK_REPEAT_INTERVAL: Duration = Duration::from_millis(80);
const SHELL_PRIMITIVES: usize = 16384;
const MIN_RENDER_DEADLINE: Duration = Duration::from_micros(1500);
const RENDER_DEADLINE_MARGIN: Duration = Duration::from_millis(1);
const INLINE_REPLACE_RATIO: f64 = 1.5;
/// Maximum completion writeback bytes of an awaited job on the main thread. Larger answers go to a worker because the
/// guest also processes the bytes it receives (the Markdown viewer takes 5 ms for 300 KB on a Ryzen 5 5600).
const MAX_INLINE_WRITEBACK_BYTES: usize = 256 * 1024;
const HIDDEN_BUDGET_US: i64 = 1_000_000;
const HIDDEN_BUDGET_REFILL_US: u64 = 60_000_000;
const MIN_HIDDEN_WAKE_CHARGE_US: i64 = 250;
const MAX_HIDDEN_DEBT_US: i64 = HIDDEN_BUDGET_US / 2;
const MAX_HIDDEN_REFILL_US: u64 = HIDDEN_BUDGET_REFILL_US * 3 / 2;
const HIDDEN_TITLE_DRAW_INTERVAL: Duration = Duration::from_secs(1);
const UTC_OFFSET_READ_INTERVAL: Duration = Duration::from_secs(1);
const APP_NAME: &str = "NAK";
const SELECT_VIEW_ID_NAME: &str = "select_view";
const PREVIOUS_SPLIT: u64 = id("previous_split");
const OPEN_IN_NEW_TAB: u64 = id("open_in_new_tab");
const OPEN_IN_NEW_VIEW: u64 = id("open_in_new_view");
const ZOOM_IN: u64 = id("zoom_in");
const ZOOM_OUT: u64 = id("zoom_out");
const EXIT_FRAME: ShellFrame = ShellFrame {
    primitive_count: 0,
    exit_requested: true,
    cursor: CursorIcon::Default,
    cycle_present_mode: false,
};
pub struct ShellFrame {
    pub primitive_count: usize,
    pub exit_requested: bool,
    pub cursor: CursorIcon,
    pub cycle_present_mode: bool,
}

#[derive(Copy, Clone, PartialEq)]
pub struct ImeFocus {
    pub tab_serial: u32,
    pub view_index: usize,
    pub field_id: u64,
}

/// Outcome of `Shell::apply_loads`. Call completions request a paced redraw, while page loads draw immediately.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum AppliedLoads {
    Unchanged,
    CallAnswers,
    Change,
}

/// Microsecond CPU budget shared by hidden frames of guests under one publisher key, refilling at one full budget per
/// minute. Charges may drive the balance negative down to `-MAX_HIDDEN_DEBT_US`, delaying the next wake until it
/// refills back to zero.
pub(crate) struct HiddenBudget {
    budget_us: i64,
    updated_at_us: u64,
}

impl HiddenBudget {
    pub(crate) fn new(now_us: u64) -> Self {
        Self {
            budget_us: HIDDEN_BUDGET_US,
            updated_at_us: now_us,
        }
    }

    // @INVARIANT A refill counts the time from the floor of the debt to a full budget at most, so the product stays far
    // inside i64 for any reading of the clock
    // @INVARIANT The debt stops at half a budget, so a wake waits 30 s at most after a charge and an open stream of the
    // guest is read again before nakd resets it for its IDLE_TIMEOUT of 60 s
    pub(crate) fn charge(&mut self, spent_us: f64, now_us: u64) -> i64 {
        let elapsed_us = now_us.saturating_sub(self.updated_at_us).min(MAX_HIDDEN_REFILL_US);
        let refill = elapsed_us as i64 * HIDDEN_BUDGET_US / HIDDEN_BUDGET_REFILL_US as i64;
        let refilled = (self.budget_us + refill).min(HIDDEN_BUDGET_US);
        let spent_us = (spent_us.ceil() as i64).clamp(MIN_HIDDEN_WAKE_CHARGE_US, HIDDEN_BUDGET_US + MAX_HIDDEN_DEBT_US);
        self.budget_us = (refilled - spent_us).max(-MAX_HIDDEN_DEBT_US);
        self.updated_at_us = now_us;
        spent_us
    }

    // The time the budget is back at 0
    pub(crate) fn calculate_refilled_at_us(&self) -> u64 {
        let missing_us = self.budget_us.min(0).unsigned_abs();
        let wait_us = (missing_us * HIDDEN_BUDGET_REFILL_US).div_ceil(HIDDEN_BUDGET_US as u64);
        self.updated_at_us.saturating_add(wait_us)
    }
}

#[rustfmt::skip]
pub struct Shell {
    tabs                   : Vec<Tab>,
    active                 : usize,
    next_serial            : u32,
    revealed_view          : Option<usize>,
    pointer_view           : Option<usize>,
    body_rect              : ClipRect,
    is_app_mode            : bool,
    is_picture             : bool,
    allows_devtools        : bool,
    has_shown_capture_hint : bool,

    display_scale_permille : u16,
    fonts                  : HostFonts,
    environment            : HostEnvironment,
    utc_offset_read_at     : Option<Instant>,
    started                : Instant,
    wake                   : WakeProxy,
    exit_requested         : bool,

    input                  : WindowInput,
    modifiers              : ModifiersState,
    mode                   : Mode,
    clicks                 : Option<ClickSeries>,
    shell_selection        : Option<TextSelection>,
    autoscrolled_at        : Option<Instant>,
    has_autoscrolled       : bool,
    glided_at              : Option<Instant>,
    divider_stepped_at     : Option<Instant>,
    fractional_wheel_at    : Option<Instant>,
    wheel_latch            : Option<WheelLatch>,
    zoom_wheel_remainder   : f64,

    shell_solver           : LayoutSolver,
    shell_hot_id           : u64,
    solved_hot_cursor      : u8,
    shown_cursor           : CursorIcon,
    open_popover           : Option<ShellPopover>,
    shell_tooltips         : TooltipState,
    cut_tooltip_solver     : LayoutSolver,
    shown_cut_tooltip      : Option<ShownCutTooltip>,
    bar_tooltips           : Vec<BarTip>,
    devtools               : DevTools,
    settings               : SettingsState,
    shown_address_preview  : Option<AddressPreview>,

    net                    : NetClient,
    pins                   : PinStore,
    loads                  : Receiver<NetEvent>,
    pending_external       : Option<PendingExternal>,
    held_address           : Option<RemoteAddress>,
    external_sender        : Sender<ExternalFailure>,
    external_failures      : Receiver<ExternalFailure>,

    workers                : RenderWorkers,
    inline_job             : Option<InlineJob>,
    render_deadlines       : Option<RenderDeadlines>,
    awaits_opening_frames  : bool,
    has_adopted_job        : bool,
    frame_started          : Instant,
    deadline_wait_us       : f64,
    advanced_at_us         : u64,
    has_drawn_frame        : bool,
    has_presented          : bool,
    view_bake_budget       : Option<Duration>,
    frame_log              : Option<Vec<FrameRecord>>,
    decoders               : DecodeThreads,
    has_deferred_pictures  : bool,
    /// Whether the last frame changed the lit rows and parts of the Themes page, which the next frame draws.
    has_new_draft_lit      : bool,
    has_stopped_fetches    : bool,

    is_window_hidden       : bool,
    hidden_budgets         : HashMap<[u8; 32], HiddenBudget>,
    hidden_title_drawn_at  : Option<Instant>,
    waits_hidden_title     : bool,

    updater                : Updater,
    pending_install        : Option<SettingsAction>,
}

impl Shell {
    pub fn new(view: View) -> Self {
        let (load_sender, loads) = mpsc::channel();
        let (external_sender, external_failures) = mpsc::channel();
        let wake: WakeProxy = Arc::new(Mutex::new(None));
        Self {
            tabs: vec![Tab::new(0, view)],
            active: 0,
            next_serial: 1,
            revealed_view: None,
            pointer_view: None,
            body_rect: ClipRect::default(),
            is_app_mode: false,
            is_picture: false,
            allows_devtools: true,
            has_shown_capture_hint: false,
            display_scale_permille: DEFAULT_SCALE_PERMILLE,
            fonts: HostFonts::new(),
            environment: HostEnvironment::default(),
            utc_offset_read_at: None,
            started: Instant::now(),
            wake: Arc::clone(&wake),
            exit_requested: false,
            input: WindowInput {
                pointer_x: NO_POINTER,
                pointer_y: NO_POINTER,
                pressed_shell_id: 0,
                pending_shell_change: false,
                pending_drop: false,
                has_left_window: false,
                pointer_buttons: 0,
                pointer_guest_view: None,
                pending_link: None,
            },
            modifiers: ModifiersState::default(),
            mode: Mode::Idle,
            clicks: None,
            shell_selection: None,
            autoscrolled_at: None,
            has_autoscrolled: false,
            glided_at: None,
            divider_stepped_at: None,
            fractional_wheel_at: None,
            wheel_latch: None,
            zoom_wheel_remainder: 0.0,
            shell_solver: LayoutSolver::new(),
            shell_hot_id: 0,
            solved_hot_cursor: CURSOR_AUTO,
            shown_cursor: CursorIcon::Default,
            open_popover: None,
            shell_tooltips: TooltipState::default(),
            cut_tooltip_solver: LayoutSolver::new(),
            shown_cut_tooltip: None,
            bar_tooltips: Vec::new(),
            devtools: DevTools::new(),
            settings: SettingsState::default(),
            shown_address_preview: None,
            net: NetClient::new(load_sender, Arc::clone(&wake)),
            pins: PinStore::new(None, Arc::clone(&wake)),
            loads,
            pending_external: None,
            held_address: None,
            external_sender,
            external_failures,
            workers: RenderWorkers::new(Arc::clone(&wake)),
            inline_job: None,
            render_deadlines: None,
            awaits_opening_frames: false,
            has_adopted_job: false,
            frame_started: Instant::now(),
            deadline_wait_us: 0.0,
            advanced_at_us: 0,
            has_drawn_frame: false,
            has_presented: false,
            view_bake_budget: None,
            frame_log: None,
            decoders: DecodeThreads::new(Arc::clone(&wake)),
            has_deferred_pictures: false,
            has_new_draft_lit: false,
            has_stopped_fetches: false,
            is_window_hidden: false,
            hidden_budgets: HashMap::new(),
            hidden_title_drawn_at: None,
            waits_hidden_title: false,
            updater: Updater::new(Arc::clone(&wake), TrustedKeys::of_this_build(), build_release_source()),
            pending_install: None,
        }
    }

    /// A Shell whose first View `open` makes with the client of the Shell, which the requests of a folder or a one file go
    /// through.
    pub fn open_local(open: impl FnOnce(&NetClient) -> Result<View, String>) -> Result<Self, String> {
        let mut shell = Self::new(View::from_page(HostPage::Home));
        shell.tabs[0].views[0] = open(&shell.net)?;
        Ok(shell)
    }

    pub fn open_remote(remote: RemoteAddress, data_dir: Option<&DataDir>) -> Self {
        let mut shell = Self::new(View::from_page(HostPage::Home));
        shell.pins = PinStore::new(data_dir.cloned(), Arc::clone(&shell.wake));
        let view = View::open_remote(remote, &shell.net, &mut shell.pins);
        shell.tabs[0].views[0] = view;
        shell
    }

    /// Holds the window on the app of its View, without the window bar and the View bar, with the shortcuts of the
    /// shell off apart from Back, Forward, zoom and DevTools.
    pub fn lock_to_app(&mut self) {
        self.is_app_mode = true;
        let index = self.tab().active_view;
        self.view_mut(index).lock_to_app();
    }

    pub fn set_devtools_allowed(&mut self, allows_devtools: bool) {
        self.allows_devtools = allows_devtools;
    }

    /// Holds the wall clock of the apps at 0 and shows the address bar of every View, so a picture of the window has the
    /// same pixels on every run and the pointer that reveals the bar is not needed.
    pub fn hold_for_picture(&mut self) {
        self.is_picture = true;
    }

    /// The taskbar button of a window in app mode, which groups the windows of one app apart from the windows of nak.
    pub fn find_taskbar_app(&self) -> Option<TaskbarApp> {
        self.active_view().find_taskbar_app()
    }

    pub fn taskbar_app_id(&self) -> Option<&str> {
        self.active_view().taskbar_app_id()
    }

    pub(crate) fn active_view_mut(&mut self) -> &mut View {
        let index = self.tab().active_view;
        self.view_mut(index)
    }

    /// The logical height of the window bar, which app mode leaves out.
    pub fn bar_height(&self) -> u16 {
        if self.is_app_mode { 0 } else { BAR_HEIGHT }
    }

    pub fn install_wake(&self, proxy: EventLoopProxy<()>) {
        *ignore_poison(self.wake.lock()) = Some(proxy);
    }

    pub fn clone_wake(&self) -> WakeProxy {
        Arc::clone(&self.wake)
    }

    pub fn set_render_deadlines(&mut self, deadline: Option<Duration>) {
        self.render_deadlines = deadline.map(|deadline| RenderDeadlines {
            frame: deadline,
            refresh: deadline,
        });
    }

    /// Sets the time the Views of a frame may rasterize new glyphs for, which a Shell with no window draws with no limit, and
    /// the time each frame may query the system for, from the opening frame on.
    pub fn set_view_bake_budget(&mut self, budget: Option<Duration>) {
        self.view_bake_budget = budget;
        self.fonts.set_query_budget(budget);
    }

    /// The scale of the chrome, which is the scale of the display at the interface zoom.
    pub fn scale_permille(&self) -> u16 {
        self.shell_solver.scale_permille()
    }

    /// Takes `scale_permille` as the scale of the display, moves the chrome to it at the interface zoom and every View to
    /// it at the zoom of the View, and returns whether a scale changed. Every scroll keeps its place on the page, and the
    /// drag, the clicks of a double click and the glides end with the device pixels they hold.
    pub fn set_scale(&mut self, scale_permille: u16) -> bool {
        self.display_scale_permille = resolve_scale_permille(scale_permille);
        self.apply_scales()
    }

    /// Takes the environment of the user the OS gave at startup, and from then on reads the offset of the local time from
    /// UTC again once a second at most while frames run.
    pub fn start_environment(&mut self, environment: HostEnvironment) {
        self.update_environment(environment);
        self.utc_offset_read_at = Some(Instant::now());
    }

    /// Takes the environment of the user as the OS gives it, which the opening frame of every guest receives, and
    /// returns whether it changed what nak or a guest shows. A change goes to every guest with its next frame.
    pub fn update_environment(&mut self, environment: HostEnvironment) -> bool {
        self.push_environment(environment)
    }

    /// Hides every View while the window is minimized or draws no frame, and shows the Views of the active tab again.
    pub fn set_window_hidden(&mut self, is_hidden: bool) {
        self.is_window_hidden = is_hidden;
        self.update_visibility();
    }

    /// Wakes every guest with a timer after the clock of the computer was set or the computer woke from sleep, and returns
    /// whether a View on screen has one.
    pub fn expire_timers(&mut self) -> bool {
        let mut has_shown_timer = false;
        for view in self.tabs.iter_mut().flat_map(|tab| &mut tab.views) {
            has_shown_timer |= !view.is_hidden() && view.wake_at_us() != 0;
            view.force_wake();
        }
        has_shown_timer
    }

    pub fn set_settings(&mut self, settings: SettingsState) {
        self.settings = settings;
        self.build_pages_in_theme();
        self.push_environment(self.environment.clone());
        self.follow_data_dir();
    }

    /// A Shell without a policy does not check for updates or touch the installed copy.
    pub fn set_update_policy(&mut self, policy: UpdatePolicy) {
        self.updater.set_policy(policy);
    }

    pub fn hold_address(&mut self, remote: RemoteAddress) {
        self.held_address = Some(remote);
    }

    pub fn start_frame_log(&mut self) {
        self.frame_log = Some(Vec::with_capacity(RESERVED_FRAMES));
    }

    pub fn take_frame_log(&mut self) -> Option<Vec<FrameRecord>> {
        self.frame_log.take()
    }

    /// The home page reads the registration from the first present on, so the cold start does not wait on the registry.
    pub fn finish_first_present(&mut self) -> bool {
        self.has_presented = true;
        self.updater.run_startup_tasks();
        self.refresh_settings()
    }

    pub fn refresh_settings(&mut self) -> bool {
        let views = || self.tabs.iter().flat_map(|tab| &tab.views);
        let has_settings_page = views().any(View::is_settings_page);
        let lists_themes = has_settings_page || views().any(View::is_themes_page);
        let shows_registration = has_settings_page || (self.has_presented && views().any(View::is_home_page));
        let has_followed_move = self.settings.follow_moved_data_dir();
        if has_followed_move {
            self.follow_data_dir();
        }
        let has_read_file = self.settings.read_changed_file() || has_followed_move;
        let has_new_reports = has_settings_page && self.settings.scan_crash_reports();
        let has_new_themes = lists_themes && !has_read_file && self.settings.scan_theme_files();
        let has_new_system_state = shows_registration && self.settings.refresh_system();
        let has_started_updates = self.start_updates();
        let has_new_update_state = self.updater.refresh(read_unix_secs());
        let has_changed = has_read_file
            || has_new_reports
            || has_new_themes
            || has_new_system_state
            || has_started_updates
            || has_new_update_state;
        if has_changed {
            self.show_update_status();
        }
        self.refresh_utc_offset() || has_changed
    }

    pub fn check_updates_if_due(&mut self) -> bool {
        let checks_updates = self.settings.values.checks_updates;
        let has_changed = self.updater.check_if_due(checks_updates, read_unix_secs());
        if has_changed {
            self.show_update_status();
        }
        has_changed
    }

    // @PERF Only a frame that adopted a job sets the deadlines, because a frame that drew from the solve cache has
    // almost no rest and would hand a guest with a heavy solve a deadline it misses every second frame
    pub fn update_render_deadlines(&mut self, frame_us: f64, gpu_us: f64, refresh_period: Duration) {
        self.devtools.refresh_period = Some(refresh_period);
        if !self.has_adopted_job || self.render_deadlines.is_none() {
            return;
        }
        let rest_us = (frame_us - self.deadline_wait_us).max(0.0) + gpu_us;
        let rest_of_frame = Duration::from_secs_f64(rest_us / 1e6);
        let needed = rest_of_frame + RENDER_DEADLINE_MARGIN;
        let period_ns = refresh_period.as_nanos().max(1);
        let refreshes = (needed + MIN_RENDER_DEADLINE).as_nanos().div_ceil(period_ns).max(1) as u32;
        let frame = (refresh_period * refreshes).saturating_sub(needed);
        self.render_deadlines = Some(RenderDeadlines {
            frame: frame.max(MIN_RENDER_DEADLINE),
            refresh: refresh_period.saturating_sub(needed),
        });
    }

    pub fn apply_loads(&mut self, window_w: u32, window_h: u32) -> AppliedLoads {
        let mut applied = false;
        let mut has_call_answer = false;
        let mut has_hidden_answer = false;
        while let Ok(result) = self.loads.try_recv() {
            if let NetEventKind::FilesChanged { instance, paths } = result.kind {
                let mut views = self.tabs.iter_mut().flat_map(|tab| &mut tab.views);
                has_call_answer |= views.any(|view| view.refresh_files(instance, &paths));
                continue;
            }
            for tab_index in 0..self.tabs.len() {
                let views = &mut self.tabs[tab_index].views;
                let Some(view_index) = views.iter().position(|view| view.holds_load_ticket(result.ticket)) else {
                    continue;
                };
                match result.kind {
                    // @INVARIANT Only a View the load replaced gets an opening frame, so a plain failure and a route change
                    // of the same instance keep the inspected element and do not send a second environment event
                    NetEventKind::Load(outcome) => {
                        let is_active = tab_index == self.active;
                        let view = &mut views[view_index];
                        let stages = self.has_drawn_frame;
                        let is_replaced = view.complete_load(outcome, &mut self.pins, stages);
                        if is_replaced && self.settings.values.fetches_symbols_on_load {
                            view.request_symbol_table(&self.net, &mut self.pins);
                        }
                        let has_staged = !is_replaced && view.staged().is_some();
                        if is_replaced && is_active {
                            self.release_replaced_view(view_index);
                            self.send_view_opening_frame(view_index, window_w, window_h);
                        }
                        self.send_staged_frame(tab_index, view_index);
                        if has_staged {
                            break;
                        }
                    }
                    NetEventKind::Symbols(table) => views[view_index].finish_symbol_table(table),
                    NetEventKind::Call(call) => {
                        let view = &mut views[view_index];
                        let is_staged = view
                            .staged()
                            .is_some_and(|staged| staged.holds_load_ticket(result.ticket));
                        view.complete_call(result.ticket, call);
                        has_call_answer |= !view.is_hidden() && !is_staged;
                        has_hidden_answer |= view.is_hidden();
                        let is_replaced = view.retry_stale_index(&self.net, &mut self.pins);
                        applied |= is_replaced;
                        if is_replaced && tab_index == self.active {
                            self.release_replaced_view(view_index);
                            self.send_view_opening_frame(view_index, window_w, window_h);
                        }
                        self.send_staged_frame(tab_index, view_index);
                        break;
                    }
                    // A prefix asks for a frame only when it changed the size of a picture
                    NetEventKind::PicturePrefix(prefix) => {
                        let view = &mut views[view_index];
                        let has_new_size = view.complete_picture_prefix(result.ticket, &prefix);
                        has_call_answer |= has_new_size && !view.is_hidden();
                        break;
                    }
                    NetEventKind::FilesChanged { .. } => {}
                }
                applied = true;
                break;
            }
        }
        self.hand_path_headers();
        // Only a frame starts the fetches the limit stopped, and a header or a decode of a hidden View that lets them
        // start again asks for none
        let had_stopped_fetches = self.has_stopped_fetches;
        has_call_answer |= self.limit_path_copies() && had_stopped_fetches && !self.is_window_hidden;
        while let Ok(failure) = self.external_failures.try_recv() {
            applied |= self.push_console_line(failure.view_serial, &failure.line);
        }
        self.pins.take_writer_answers();
        self.move_call_positions();
        if self.pins.write_error() != self.settings.pin_store_error.as_deref() {
            self.settings.pin_store_error = self.pins.write_error().map(str::to_owned);
            self.rebuild_from_settings();
            applied = true;
        }
        self.update_visibility();
        // @WORKAROUND winit 0.30.13 does not send about_to_wait in the modal loop of Windows (App::user_event), so the
        // hidden frame that an answer makes due goes from here. Remove once winit sends it there
        if has_hidden_answer && self.dispatch_hidden_renders() {
            applied |= !self.is_window_hidden;
        }
        if applied {
            AppliedLoads::Change
        } else if has_call_answer {
            AppliedLoads::CallAnswers
        } else {
            AppliedLoads::Unchanged
        }
    }

    /// Takes the jobs the workers finished and the pictures the decode threads finished, and sends the hidden frames that
    /// are due. Returns whether the window shows a change, a job or a picture of a View on screen, a title of a hidden tab
    /// or a new offset of the local time.
    pub fn receive_worker_replies(&mut self) -> bool {
        let mut has_shown_change = false;
        while let Some(job) = self.workers.try_receive_job() {
            has_shown_change |= self.deliver_job(job);
        }
        for tab_index in 0..self.tabs.len() {
            for index in 0..self.tabs[tab_index].views.len() {
                if self.tabs[tab_index].views[index].is_staged_commit_due() {
                    let is_shown = tab_index == self.active && !self.is_window_hidden;
                    has_shown_change |= self.commit_staged_view(tab_index, index) && is_shown;
                }
            }
        }
        while let Some(reply) = self.decoders.try_receive_reply() {
            has_shown_change |= self.deliver_decode(reply);
        }
        has_shown_change |= self.receive_updater_replies() && !self.is_window_hidden;
        let has_new_offset = self.dispatch_hidden_renders();
        has_shown_change || (has_new_offset && !self.is_window_hidden)
    }

    /// Marks every View of the active tab after an input of the user, so the job that answers it draws at once.
    pub fn mark_immediate_input(&mut self) {
        for view in &mut self.tab_mut().views {
            view.mark_immediate_input();
        }
    }

    pub fn has_immediate_arrival(&self) -> bool {
        self.tab().views.iter().any(View::has_immediate_arrival)
    }

    pub fn has_loading_view(&self) -> bool {
        self.tabs
            .iter()
            .any(|tab| tab.views.iter().any(|view| view.is_loading() || view.is_opening()))
    }

    pub fn has_redraw_request(&self) -> bool {
        let clock_us = self.calculate_clock_us(Instant::now());
        self.has_autoscrolled
            || self.has_autoscroll_room()
            || self.has_active_glide()
            || self.fonts.glyphs.has_missing_glyphs()
            || self.fonts.deferred_query_count() != 0
            || self.has_deferred_pictures
            || self.has_new_draft_lit
            || (0..self.tab().views.len()).any(|index| {
                let view = self.view(index);
                view.has_returned_job()
                    || view.is_staged_commit_due()
                    || (!view.is_in_flight() && (view.is_redraw_due(clock_us) || self.has_unsent_input(index)))
            })
    }

    // @PERF An animating View paces every frame before its redraw time arrives too, so pointer moves between tics
    // still wait for composition and never present at the mouse polling rate
    pub fn paces_redraw(&self) -> bool {
        self.has_autoscrolled
            || self.has_autoscroll_room()
            || self.has_active_glide()
            || (0..self.tab().views.len()).any(|index| self.view(index).is_animating() || self.has_unsent_input(index))
    }

    pub fn is_dragging(&self) -> bool {
        matches!(self.mode, Mode::Dragging(_))
    }

    pub fn has_capture(&self) -> bool {
        self.capture().is_some()
    }

    pub fn find_pointer_for_lock(&self) -> Option<PhysicalPosition<i32>> {
        let capture = self.capture()?;
        if capture.hidden_pointer != [NO_POINTER; 2] {
            return None;
        }
        let rect = self.calculate_view_rects()[capture.view_index];
        Some(PhysicalPosition::new(
            (rect.min_x + rect.max_x) / 2,
            (rect.min_y + rect.max_y) / 2,
        ))
    }

    pub fn write_window_title(&self, out: &mut String) {
        let view = self.active_view();
        let title = view.format_title();
        out.clear();
        if self.is_app_mode && !title.is_empty() {
            return out.push_str(&title);
        }
        if !view.is_home_page() && !title.is_empty() {
            out.push_str(&title);
            out.push_str(" - ");
        }
        out.push_str(APP_NAME);
    }

    pub fn render_opening_frame(&mut self, window_w: u32, window_h: u32) {
        let index = self.tab().active_view;
        if let Some(job) = self.dispatch_view_opening_frame(index, window_w, window_h, true) {
            let job = self.view_mut(index).run_inline_job(job);
            self.adopt_view_job(index, job);
        }
    }

    /// Solves the first frame of the window into primitives of the Host that no frame draws, so its glyphs wait in the
    /// glyph cache and the first draw finds them, with the bytes copied into the atlas by the first frame.
    pub fn bake_opening_glyphs(&mut self, window_w: u32, window_h: u32) {
        self.body_rect = calculate_body_rect(window_w, window_h, self.bar_height(), self.scale_permille());
        let mut primitives = vec![GpuPrimitive::default(); RING_SLOT_PRIMITIVES];
        let rects = self.calculate_view_rects();
        for (index, &view_rect) in rects.iter().enumerate().take(self.tab().views.len()) {
            let (view, fonts) = self.view_with_fonts(index);
            view.solve_unseen(view_rect, fonts, &mut primitives);
        }
        self.build_shell_ui(window_w);
        self.solve_shell(window_w, window_h, &mut primitives);
    }

    pub fn advance_autoscroll(&mut self, now: Instant) {
        self.has_autoscrolled = false;
        let Some(velocity) = self.find_autoscroll() else {
            self.autoscrolled_at = None;
            return;
        };
        if let Mode::Dragging(Drag::Text {
            view_index,
            unit,
            origin,
            ..
        }) = self.mode
        {
            self.select_text_to_pointer(view_index, unit, Some(origin));
        }
        let elapsed = self.autoscrolled_at.map_or(Duration::ZERO, |previous| {
            now.duration_since(previous).min(MAX_AUTOSCROLL_STEP)
        });
        self.autoscrolled_at = Some(now);
        let [pointer_x, pointer_y] = [self.input.pointer_x, self.input.pointer_y].map(i32::from);
        let metrics = &mut self.fonts.metrics;
        let Some(view) = self.tabs[self.active].views.get_mut(velocity.view_index) else {
            return;
        };
        if velocity.scrolls_field {
            view.place_field_caret(pointer_x, pointer_y, None, metrics);
        }
        for AxisVelocity { bar, speed } in velocity.axes.into_iter().flatten() {
            let scrolls = &mut view.input.scrolls;
            let delta_px = -scrolls.take_whole_px(bar, speed * elapsed.as_secs_f64());
            self.has_autoscrolled |= if velocity.scrolls_field {
                view.scroll_field_by(delta_px)
            } else {
                view.input.scrolls.finish_glide(bar);
                view.scroll_by(bar, delta_px)
            };
        }
    }

    // @INVARIANT A glide that the scroll of a navigation started inside any solve, a hit test or a second solve after a
    // hover render included, starts a stopped clock at the time of that solve, so this step moves it by the time since then
    pub fn advance_scroll_glides(&mut self, now: Instant) {
        let target_start = (self.tab_mut().views.iter_mut())
            .filter_map(|view| view.input.scrolls.take_target_glide_start())
            .min();
        if !self.has_active_glide() {
            self.glided_at = None;
            return;
        }
        let started = self.glided_at.or(target_start);
        let elapsed = started.map_or(Duration::ZERO, |previous| {
            now.duration_since(previous).min(MAX_AUTOSCROLL_STEP)
        });
        for view in &mut self.tab_mut().views {
            view.advance_glides(elapsed);
        }
        self.glided_at = Some(now);
    }

    /// Judges the draft of the search app wherever the focus is. A valid text is saved and the draft goes, and a refused one
    /// stays in the field with its refusal under it. The window calls it before it closes.
    pub fn commit_search_draft(&mut self) {
        let Some(draft) = &mut self.settings.search_draft else {
            return;
        };
        if draft.refusal.is_some() {
            return;
        }
        let text = draft.text.trim();
        match RemoteAddress::parse_search_engine(text) {
            Err(refusal) if !text.is_empty() => draft.refusal = Some(refusal),
            _ => {
                let text = text.to_owned();
                self.settings.search_draft = None;
                self.settings.write_search_url(&text);
            }
        }
        self.build_pages();
    }

    pub fn render_frame(&mut self, slot: &mut FrameSlot<'_>) -> ShellFrame {
        if self.exit_requested {
            self.commit_search_draft();
            return EXIT_FRAME;
        }
        if self.settings.search_draft.is_some() {
            self.settle_search_draft();
        }
        self.follow_themes_page();
        self.refresh_utc_offset();
        self.frame_started = Instant::now();
        let clock_us = self.calculate_clock_us(self.frame_started);
        if self.input.has_left_window && !matches!(self.mode, Mode::Dragging(_)) {
            self.input.has_left_window = false;
            self.record_pointer_left();
        }
        let window_w = slot.viewport_width;
        let window_h = slot.viewport_height;
        self.input.pending_drop = false;
        self.body_rect = calculate_body_rect(window_w, window_h, self.bar_height(), self.scale_permille());
        self.has_drawn_frame = true;
        self.shell_hot_id = self.find_shell_hot_id();
        let rerun_us = if mem::take(&mut self.input.pending_shell_change) {
            self.solve_shell_hit_test(window_w, window_h)
        } else {
            0.0
        };
        let pointer_view = self.find_pointer_view(self.shell_hot_id);
        self.pointer_view = pointer_view;

        self.fonts.start_frame(slot.frame, self.view_bake_budget);
        let view_capacity = slot.primitives.len() - SHELL_PRIMITIVES;
        let mut view_primitives = 0;
        let mut view_dropped = 0;
        let view_count = self.tab().views.len();
        let active_view = self.tab().active_view;
        slot.images.set_shown_views(view_count);
        self.devtools.timings.solve_us = 0.0;
        self.devtools.timings.views_solve_us = 0.0;
        self.devtools.timings.views = view_count;
        self.workers.start_frame();
        self.has_adopted_job = false;
        self.deadline_wait_us = 0.0;
        self.receive_worker_replies();
        let rects = self.calculate_view_rects();
        let awaits_opening_frames = mem::take(&mut self.awaits_opening_frames);
        let mut awaited = [false; MAX_VIEWS];
        let mut defers_render = [false; MAX_VIEWS];
        for (index, &view_rect) in rects.iter().enumerate().take(view_count) {
            let has_pointer = pointer_view == Some(index);
            let dispatched = self.dispatch_view_render(index, view_rect, has_pointer, clock_us, true);
            awaited[index] = dispatched.is_awaited;
            defers_render[index] = dispatched.defers_render;
            // @INVARIANT Only a frame after a handler that sent an opening frame waits for opening frames, so an
            // init past the deadline holds up no frame that other panes or input cause
            if awaits_opening_frames && self.view(index).is_opening() {
                awaited[index] = true;
                self.workers
                    .arm_deadline(self.render_deadlines.map(|deadlines| deadlines.frame));
            }
        }
        self.wait_for_view_jobs(awaited, true);
        self.end_stopped_drag();
        let mut is_view_hot_pressable = false;
        let mut has_image_work = false;
        let mut view_starts = [0; MAX_VIEWS];
        for (index, &view_rect) in rects.iter().enumerate().take(view_count) {
            let has_pointer = pointer_view == Some(index);
            view_starts[index] = view_primitives;
            let solved = self.update_view(
                index,
                view_rect,
                has_pointer,
                index == active_view,
                defers_render[index],
                slot.images,
                slot.staging,
                &mut slot.primitives[view_primitives..view_capacity],
            );
            view_primitives += solved.emitted_primitives;
            view_dropped += solved.dropped_primitives;
            is_view_hot_pressable |= solved.is_hot_pressable;
            has_image_work |= self.view(index).has_image_work();
        }
        if has_image_work {
            // @INVARIANT The pictures in the decode margin come after the pictures every View draws, so the bytes of the drawn
            // pictures are counted before a margin picture takes room under the limit
            place_margin_turns(view_count, active_view, |index, turn| {
                self.view_mut(index).place_margin_image(slot.images, turn)
            });
            // @INVARIANT The strips of decoded images stage after the raw pictures of every View, so a canvas always uploads in
            // the frame that draws it, and the strips of the margin come last. The first View to stage turns with the frame, so
            // one pane cannot take the strip bytes of every frame
            let first_staged = slot.frame as usize % view_count.max(1);
            for step in 0..view_count {
                let index = (first_staged + step) % view_count;
                let primitives = &mut slot.primitives[view_starts[index]..view_capacity];
                (self.view_mut(index)).stage_decoded_images(slot.images, slot.staging, primitives);
            }
            for step in 0..view_count {
                let index = (first_staged + step) % view_count;
                (self.view_mut(index)).stage_margin_images(slot.images, slot.staging);
            }
        }
        if has_image_work || self.decoders.has_waiting() {
            self.hand_decode_requests();
        }
        // The fetches run outside the test of the image work, so a route without pictures stops those of the one before it
        let now = Instant::now();
        let may_start = self.limit_path_copies();
        for index in 0..view_count {
            self.view_mut(index).start_picture_fetches(now, may_start);
        }
        for (index, &view_rect) in rects.iter().enumerate().take(view_count) {
            // @PERF A guest past the deadline leaves with the box that this solve moved, so the frame after it does not
            // present the old one again
            let view = self.view(index);
            let has_late_watch = view.renders_past_deadline() && view.has_unsent_watch();
            if defers_render[index] || has_late_watch {
                let has_pointer = pointer_view == Some(index);
                self.dispatch_view_render(index, view_rect, has_pointer, clock_us, false);
            }
        }
        let views = || self.tabs.iter().flat_map(|tab| &tab.views);
        (slot.images).retire_ended_views(|view_serial| views().any(|view| view.serial() == view_serial));
        self.release_lost_capture();
        self.end_lost_autoscroll();
        if let Mode::Dragging(Drag::Guest { view_index, .. } | Drag::Value { view_index, .. }) = self.mode
            && view_index >= self.tab().views.len()
        {
            self.end_drag();
        }
        self.update_inspected_element();
        self.has_new_draft_lit = self.follow_draft_highlight(pointer_view);
        let tooltip_solved = self.solve_cut_tooltip(&rects, &mut slot.primitives[view_primitives..view_capacity]);
        view_primitives += tooltip_solved.emitted_primitives;
        view_dropped += tooltip_solved.dropped_primitives;

        // @INVARIANT The Shell solves after every View and rasterizes all its glyphs, so a View that spends the budget in
        // every frame leaves the chrome of the window whole. The clock of the queries starts again for the chrome too
        self.fonts.glyphs.lift_bake_budget();
        self.fonts.restart_query_clock();
        let shell_started = Instant::now();
        self.build_shell_ui(window_w);
        let shell_solved = self.solve_shell(window_w, window_h, &mut slot.primitives[view_primitives..]);
        self.shell_hot_id = shell_solved.hot_id;
        // @INVARIANT The View under the pointer is read again on the boxes its solve drew, so the cursor follows the bar the
        // solve put the pointer on
        self.pointer_view = self.find_pointer_view(shell_solved.hot_id);
        self.solved_hot_cursor = self.find_hot_cursor(shell_solved.hot_id, self.pointer_view);
        self.fonts.glyphs.write_staged(slot.glyph_pages);
        let total_primitives = view_primitives + shell_solved.emitted_primitives;
        let timings = &mut self.devtools.timings;
        timings.shell_us = rerun_us + calculate_elapsed_us(shell_started);
        timings.total_primitives = total_primitives;
        timings.dropped_primitives = view_dropped + shell_solved.dropped_primitives;
        timings.uploaded_bytes = slot.images.staged_bytes();
        timings.staging_slot_bytes = slot.staging.len();
        self.has_deferred_pictures = slot.images.has_deferred_pictures();
        self.shown_cursor = self.pick_cursor_icon(is_view_hot_pressable || shell_solved.is_hot_pressable);
        for view in self.tabs.iter_mut().flat_map(|tab| &mut tab.views) {
            view.clear_immediate_input();
        }
        let [window, image] = [[window_w, window_h], slot.image_extent]
            .map(|[width, height]| ClipRect::from_viewport(0, 0, clamp_to_i32(width), clamp_to_i32(height)));
        let views = (rects.into_iter().zip(&self.tab().views))
            .filter_map(|(rect, view)| view.background_color().map(|color| (rect, color)));
        let window_bar = ClipRect {
            max_y: self.body_rect.min_y,
            ..window
        };
        let panes = self.tab().calculate_pane_rects(self.body_rect);
        let view_bars = (panes.into_iter().zip(rects))
            .take(view_count)
            .map(|(pane, view)| ClipRect {
                max_y: view.min_y,
                ..pane
            });
        let bar_color = self.shell_solver.theme().bar;
        let areas = views.chain(iter::once(window_bar).chain(view_bars).map(|bar| (bar, bar_color)));
        let edge_boxes = write_edge_boxes(&mut slot.primitives[total_primitives..], window, image, areas);
        ShellFrame {
            primitive_count: total_primitives + edge_boxes,
            exit_requested: false,
            cursor: self.shown_cursor,
            cycle_present_mode: mem::take(&mut self.devtools.present_mode_requested),
        }
    }

    pub fn record_renderer_timings(
        &mut self,
        record_submit_us: f64,
        gpu_us: f64,
        frame_us: f64,
        wait_us: f64,
        present_mode: &'static str,
        resizes: u64,
        frames_presented: u64,
        input: Option<&'static str>,
        input_to_present_us: f64,
        frame_started: Instant,
    ) -> bool {
        let timings = &mut self.devtools.timings;
        let has_resized = resizes != timings.resizes;
        timings.record_submit_us = record_submit_us;
        timings.gpu_us = gpu_us;
        timings.frame_us = frame_us;
        timings.wait_us = wait_us;
        timings.present_mode = present_mode;
        timings.resizes = resizes;
        timings.frames_presented = frames_presented;
        self.record_frame(has_resized, input, input_to_present_us, frame_started);
        self.devtools.add_frame(frame_started)
    }

    #[cfg(feature = "e2e-test")]
    pub fn write_status_lines_for_test(&self, window_w: u32, window_h: u32, taskbar_id: &str, relaunch: &str) {
        let mut title = String::new();
        self.write_window_title(&mut title);
        let rect = self.calculate_view_rects()[self.tab().active_view];
        let data_dir = (self.settings.data_dir.as_ref())
            .map(|data_dir| data_dir.path.display().to_string())
            .unwrap_or_default();
        crate::e2e::write_window_line(format!(
            "title={title}|tabs={}|views={}|view={},{},{},{}|client={window_w}x{window_h}|taskbar={taskbar_id}\
             |relaunch={relaunch}|data_dir={data_dir}\n",
            self.tabs.len(),
            self.tab().views.len(),
            rect.min_x,
            rect.min_y,
            rect.max_x,
            rect.max_y,
        ));
        let solver = self.active_view().solver();
        let mut menus = String::new();
        let mut targets = String::new();
        let mut fields = String::new();
        let mut values = String::new();
        for index in 0..solver.count_solved_nodes().min(solver.elements().len()) {
            let element = &solver.elements()[index];
            let clip = solver.node_clip(index);
            if clip.is_empty() {
                continue;
            }
            if solver.is_context_menu_layer(index) {
                let menu = solver.node_rect(index);
                let [x, y, w, h] = [menu.x, menu.y, menu.w, menu.h];
                menus.push_str(&format!("{:x}@{x},{y},{},{};", element.id, x + w, y + h));
            } else if element.a11y_flags & nak_abi::element::A11Y_TAKES_RIGHT_CLICK != 0 {
                let [x, y, end_x, end_y] = [clip.min_x, clip.min_y, clip.max_x, clip.max_y];
                targets.push_str(&format!("{:x}@{x},{y},{end_x},{end_y};", element.id));
            } else if element.id != 0
                && let Some(input) = solver.find_text_input(element.id)
            {
                let [x, y, end_x, end_y] = [clip.min_x, clip.min_y, clip.max_x, clip.max_y];
                fields.push_str(&format!("{:x}@{x},{y},{end_x},{end_y};", element.id));
                // The line holds short plain values such as a color. A masked text and a text with a separator of the
                // line stay out of it
                let text = solver.field_text(&input);
                if !input.is_masked && !text.contains(['|', ';', '\n']) {
                    values.push_str(&format!("{:x}@{text};", element.id));
                }
            }
        }
        let shell = &self.shell_solver;
        let mut items = String::new();
        for index in 0..shell.count_solved_nodes().min(shell.elements().len()) {
            let clip = shell.node_clip(index);
            if shell.elements()[index].id != 0 && !clip.is_empty() && shell.is_context_menu_item(index) {
                let [x, y, end_x, end_y] = [clip.min_x, clip.min_y, clip.max_x, clip.max_y];
                items.push_str(&format!("{:x}@{x},{y},{end_x},{end_y};", shell.elements()[index].id));
            }
        }
        let focus = (self.active_view().input.field_edit.as_ref()).map_or(0, |field| field.id);
        crate::e2e::write_menu_line(format!(
            "menus={menus}|targets={targets}|fields={fields}|items={items}|values={values}|focus={focus:x}\n"
        ));
    }

    #[cfg(feature = "e2e-test")]
    pub fn press_banner_for_test(&mut self, window_w: u32, window_h: u32) -> bool {
        use crate::e2e::{BannerLine, BannerPress, takes_banner_press, write_banner_line};

        let index = self.tab().active_view;
        let view = self.view(index);
        let solver = &self.shell_solver;
        let text = match view.load_banner() {
            Some(failed) => Some(failed.format_text()),
            None => view.build_banner().map(|banner| banner.text),
        };
        let address = view.format_address();
        let updates = item_id(BANNER_UPDATES_ID_NAME, index as u32);
        let line = BannerLine {
            address: &address,
            view_serial: view.serial(),
            banner: (text.as_deref())
                .filter(|text| (0..solver.elements().len()).any(|element| solver.element_text(element) == *text)),
            has_updates: solver.elements().iter().any(|element| element.id == updates),
        };
        write_banner_line(&line);
        match takes_banner_press(&line) {
            Some(BannerPress::Updates) => self.apply_shell_action(updates, window_w, window_h),
            Some(BannerPress::OpenFailedAddress) => {
                let failed = &self.tabs[0];
                let address = failed.views[failed.active_view].format_address().into_owned();
                let Ok(Some(typed)) = self.resolve_bar_text(&address) else {
                    return false;
                };
                self.navigate(index, Navigation::Open(typed), window_w, window_h);
                true
            }
            Some(BannerPress::Reload) => {
                self.select_tab(0);
                let reload = item_id(RELOAD_VIEW_ID_NAME, self.tab().active_view as u32);
                self.apply_shell_action(reload, window_w, window_h)
            }
            None => false,
        }
    }

    pub fn record_gpu(&mut self, name_of_gpu: &str, driver_info: &str) {
        self.devtools.name_of_gpu = name_of_gpu.to_owned();
        self.devtools.driver_info = driver_info.to_owned();
    }

    pub fn apply_pointer_move(&mut self, position: PhysicalPosition<f64>) -> bool {
        // Wayland and X11 send a fraction, and a pointer a fraction left of the window lies on the pixel before it
        let pointer_x = position.x.floor().clamp(i16::MIN.into(), i16::MAX.into()) as i16;
        let pointer_y = position.y.floor().clamp(i16::MIN.into(), i16::MAX.into()) as i16;
        self.input.has_left_window = false;
        if let Mode::Captured(capture) = &mut self.mode {
            capture.hidden_pointer = [pointer_x, pointer_y];
            return false;
        }
        if [pointer_x, pointer_y] == [self.input.pointer_x, self.input.pointer_y] {
            return false;
        }
        self.input.pointer_x = pointer_x;
        self.input.pointer_y = pointer_y;
        self.send_pointer_drag();
        match self.mode {
            Mode::Dragging(Drag::Divider(divider)) => return self.move_divider(divider),
            Mode::Dragging(Drag::DevTools(drag)) => {
                let pointer = [pointer_x, pointer_y].map(i32::from);
                let scale_permille = self.scale_permille();
                return self.devtools.resize(drag, pointer, self.body_rect, scale_permille);
            }
            Mode::Dragging(Drag::Scrollbar {
                view_index,
                bar,
                start_pointer,
                start_offset,
            }) => return self.move_scroll_thumb(view_index, bar, start_pointer, start_offset),
            Mode::Dragging(Drag::Text {
                view_index,
                unit,
                origin,
                ..
            }) => {
                let near_px = self.to_display_px(MULTI_CLICK_DISTANCE_PX);
                let is_past_click = self
                    .clicks
                    .is_none_or(|clicks| !clicks.is_near([pointer_x, pointer_y], near_px));
                if let Mode::Dragging(Drag::Text { has_moved, .. }) = &mut self.mode {
                    *has_moved |= is_past_click;
                }
                let selected = self.select_text_to_pointer(view_index, unit, Some(origin));
                let shell_hot_id = self.find_shell_hot_id();
                return selected || self.has_autoscroll_room() || self.has_hover_changed(shell_hot_id);
            }
            Mode::Dragging(Drag::Autoscroll { origin, .. }) => {
                let deadzone_px = self.to_device(AUTOSCROLL_DEADZONE_PX);
                let is_past_deadzone = (origin.iter().zip([pointer_x, pointer_y]))
                    .any(|(&from, to)| i32::from(from.abs_diff(to)) > deadzone_px);
                if let Mode::Dragging(Drag::Autoscroll {
                    moved_past_deadzone, ..
                }) = &mut self.mode
                {
                    *moved_past_deadzone |= is_past_deadzone;
                }
                return true;
            }
            Mode::Dragging(Drag::Field { view_index }) => {
                let (view, fonts) = self.view_with_fonts(view_index);
                let [pointer_x, pointer_y] = [pointer_x, pointer_y].map(i32::from);
                return view.place_field_caret(pointer_x, pointer_y, None, &mut fonts.metrics);
            }
            Mode::Dragging(Drag::Guest { .. }) => return true,
            Mode::Dragging(Drag::Value { view_index, id }) => return self.move_value(view_index, id),
            Mode::EditingAddress { is_dragging: true, .. } => return self.place_address_caret(None),
            _ => {}
        }
        let reveal_changed = self.update_bar_reveal();
        let shell_hot_id = self.find_shell_hot_id();
        let hover_changed = self.has_hover_changed(shell_hot_id);
        let tooltips_changed = self.track_tooltips(Instant::now(), shell_hot_id);
        self.update_inspected_element() || hover_changed || reveal_changed || tooltips_changed
    }

    pub fn record_pointer_left(&mut self) -> bool {
        match &mut self.mode {
            Mode::Captured(capture) => {
                capture.hidden_pointer = [NO_POINTER, NO_POINTER];
                return false;
            }
            Mode::Dragging(_) => {
                self.input.has_left_window = true;
                return false;
            }
            _ => {}
        }
        self.input.pointer_x = NO_POINTER;
        self.input.pointer_y = NO_POINTER;
        let bar_closed = self.revealed_view.take().is_some();
        let shell_hot_id = self.find_shell_hot_id();
        let tooltips_changed = self.track_tooltips(Instant::now(), shell_hot_id);
        self.has_hover_changed(shell_hot_id) || bar_closed || tooltips_changed
    }

    /// Sends the raw motion of the mouse to the captured guest, and asks for a frame only when its queue was empty.
    pub fn record_mouse_motion(&mut self, delta_x: f64, delta_y: f64) -> bool {
        let Mode::Captured(capture) = &mut self.mode else {
            return false;
        };
        let index = capture.view_index;
        let delta = capture.take_motion(delta_x, delta_y);
        if delta == [0, 0] {
            return false;
        }
        let had_events = self.view(index).has_unsent_events();
        self.send_pointer_event(index, POINTER_ACTION_MOVE, 0, delta);
        !had_events
    }

    pub fn apply_mouse_button(
        &mut self,
        button: MouseButton,
        is_pressed: bool,
        now: Instant,
        window_w: u32,
        window_h: u32,
    ) -> bool {
        let capture_index = self.capture().map(|capture| capture.view_index);
        let pressed_index = capture_index.or_else(|| self.find_input_view(self.find_shell_hot_id()));
        let clears = matches!(button, MouseButton::Left | MouseButton::Middle | MouseButton::Right);
        if let Some(index) = pressed_index.filter(|_| is_pressed && clears) {
            self.view_mut(index).clear_scroll_target();
        }
        // @INVARIANT A right release drops the right pressed id before the capture or an autoscroll takes the release
        let released_right = button == MouseButton::Right && !is_pressed && self.release_right_pressed_ids();
        if let Some(index) = capture_index {
            return self.send_pointer_button(index, button, is_pressed) || released_right;
        }
        let tooltips_hid = is_pressed && self.silence_tooltips();
        if !is_pressed {
            self.release_guest_button(button);
        }
        // @INVARIANT A left release drops every pressed id before a drag can take the release, so an autoscroll
        // that began under a held button leaves no element painted as pressed
        let was_pressed = button == MouseButton::Left && !is_pressed && self.release_pressed_ids();
        if let Mode::Dragging(Drag::Autoscroll {
            moved_past_deadzone, ..
        }) = self.mode
        {
            let ends = is_pressed || (button == MouseButton::Middle && moved_past_deadzone);
            return (ends && self.end_autoscroll()) || was_pressed || released_right;
        }
        if is_pressed && button != MouseButton::Left {
            self.clicks = None;
        }
        if is_pressed {
            self.input.pending_link = None;
        }
        let changed = match (button, is_pressed) {
            (MouseButton::Left, true) => {
                let unit = self.record_click(now);
                self.press_left_button(unit, now, window_w, window_h);
                true
            }
            (MouseButton::Left, false) => {
                let followed = self.release_link(button, window_w, window_h);
                let zoomed = self.apply_dragged_zoom();
                self.end_drag() || was_pressed || followed || zoomed
            }
            (MouseButton::Middle, true) => {
                let dismissed = self.dismiss_on_press(self.find_shell_hot_id());
                let acted = self.close_tab_under_pointer(window_w, window_h)
                    || self.press_link(button)
                    || self.start_autoscroll();
                acted || dismissed
            }
            (MouseButton::Middle, false) => self.release_link(button, window_w, window_h),
            (MouseButton::Right, false) => released_right,
            (MouseButton::Right, true) => {
                let shell_hot_id = self.find_shell_hot_id();
                let dismissed = self.dismiss_on_press(shell_hot_id);
                if let Some(tab) = self.find_tab_by_id(shell_hot_id) {
                    self.open_tab_menu(tab);
                    return true;
                }
                if let Some(index) = self.find_view_index(ADDRESS_ID_NAME, shell_hot_id) {
                    self.open_address_menu(index);
                    return true;
                }
                if let Some(index) = self.find_stopped_view_under_pointer(shell_hot_id) {
                    self.activate_view(index);
                    let pointer = [self.input.pointer_x, self.input.pointer_y].map(i32::from);
                    self.open_nak_menu(index, pointer, MenuOpening::Press);
                    return true;
                }
                let index = self.find_pointer_view(shell_hot_id);
                let acted = index.is_some_and(|index| {
                    // A right press makes its View active as a left press does, so Esc and the keys reach its context menu
                    let is_activated = index != self.tab().active_view;
                    self.activate_view(index);
                    self.input.pending_shell_change |= is_activated;
                    // @INVARIANT A right press solves a View that has a new frame first, so the hover of that frame names
                    // the element under the pointer in that frame
                    self.solve_view_hit_test(index);
                    let had_events = self.view(index).has_unsent_events();
                    let [pointer_x, pointer_y] = [self.input.pointer_x, self.input.pointer_y].map(i32::from);
                    let hot_index = self.view(index).solver().find_hot_index(pointer_x, pointer_y);
                    let delivers = self.dismiss_layers_on_press(index, hot_index);
                    let has_dismissed = !had_events && self.view(index).has_unsent_events();
                    let sent = delivers && self.press_right_button(index);
                    sent || has_dismissed || is_activated
                });
                acted || dismissed
            }
            (MouseButton::Back | MouseButton::Forward, true) => {
                let index = self.tab().active_view;
                self.close_page_menu(index);
                let navigation = if button == MouseButton::Back {
                    Navigation::Back
                } else {
                    Navigation::Forward
                };
                self.navigate(index, navigation, window_w, window_h);
                true
            }
            _ => false,
        };
        changed || tooltips_hid
    }

    pub fn apply_focus_loss(&mut self) -> bool {
        self.clicks = None;
        self.wheel_latch = None;
        let tooltips_hid = self.silence_tooltips();
        let mut closed_menu = false;
        for index in 0..self.tab().views.len() {
            closed_menu |= self.close_context_menu_by_host(index);
        }
        let was_pressed = self.release_pressed_ids() | self.release_right_pressed_ids() || tooltips_hid || closed_menu;
        // Cancel guest pointer buttons before ending Drag::Guest so POINTER_ACTION_CANCEL wakes the guest
        let released_keys = self.release_guest_input();
        let ended_drag = self.end_drag();
        self.release_capture() || ended_drag || was_pressed || released_keys
    }

    pub fn record_modifiers(&mut self, modifiers: ModifiersState) {
        self.modifiers = modifiers;
        if !modifiers.control_key() {
            self.zoom_wheel_remainder = 0.0;
        }
    }

    // A whole LineDelta inside SWIPE_WINDOW of a fractional one belongs to the same touchpad swipe, because a quick
    // swipe on Windows also sends packets of whole lines
    pub fn scroll(&mut self, delta: MouseScrollDelta, now: Instant) -> bool {
        if let Some(index) = self.capture().map(|capture| capture.view_index) {
            return self.send_wheel(index, delta);
        }
        if self.end_autoscroll() {
            return true;
        }
        let tooltips_hid = self.silence_tooltips();
        if tooltips_hid {
            self.input.pending_shell_change = true;
        }
        self.route_wheel(delta, now) || tooltips_hid
    }

    pub fn apply_key_press(&mut self, event: &KeyEvent, window_w: u32, window_h: u32) -> bool {
        let text = event.text.as_deref();
        let mut ends_capture = false;
        if let Mode::Captured(capture) = &self.mode
            && self.keeps_key_in_capture(&event.logical_key)
        {
            let index = capture.view_index;
            let released = self.ready_view_for_key(index, &event.logical_key);
            if released {
                self.release_lost_capture();
                ends_capture = !matches!(self.mode, Mode::Captured(_));
            }
            // @INVARIANT When releasing a hold ends input capture, route the key as uncaptured while skipping window
            // shortcuts so a `Ctrl+W` pressed during gameplay cannot close the tab
            if !ends_capture {
                let now = Instant::now();
                return self.apply_captured_key(event.physical_key, &event.logical_key, text, true, event.repeat, now)
                    || released;
            }
        }
        if event.logical_key == Key::Named(NamedKey::Escape) && self.end_autoscroll() {
            return true;
        }
        // @INVARIANT A key hides a shown tooltip, and Esc that hid one the last solve drew goes no further, as WCAG 1.4.13 asks
        let was_tooltip_drawn = self.is_tooltip_drawn();
        let tooltips_hid = !is_modifier_key(&event.logical_key) && self.silence_tooltips();
        if tooltips_hid {
            self.input.pending_shell_change = true;
            if was_tooltip_drawn && event.logical_key == Key::Named(NamedKey::Escape) {
                return true;
            }
        }
        self.route_key_press(event, [window_w, window_h], ends_capture) || tooltips_hid || ends_capture
    }

    pub fn apply_key_release(&mut self, event: &KeyEvent) -> bool {
        if matches!(self.mode, Mode::Captured(_)) {
            let now = Instant::now();
            return self.apply_captured_key(event.physical_key, &event.logical_key, None, false, event.repeat, now);
        }
        self.send_key_release(self.tab().active_view, event.physical_key)
    }

    // @INVARIANT Non-empty IME commits and preedits release an active hold first so composed text lands in any field focused
    // by the held frame, whereas `Ime::Disabled` on tab switch leaves the hold intact
    pub fn apply_ime(&mut self, ime: &Ime) -> bool {
        let writes_text = matches!(ime, Ime::Commit(_)) || matches!(ime, Ime::Preedit(text, _) if !text.is_empty());
        let index = self.tab().active_view;
        let released = writes_text && self.address_edit().is_none() && self.release_view_hold(index);
        if released {
            self.solve_view_hit_test(index);
        }
        self.edit_focused_text(|edit| edit.apply_ime(ime)) || released
    }

    /// The field the IME writes into. A password field and a read only field do not take the IME, as Chrome and Firefox
    /// close it for a password.
    pub fn find_ime_focus(&self) -> Option<ImeFocus> {
        let tab = self.tab();
        let field_id = match &self.mode {
            Mode::EditingAddress { .. } => item_id(ADDRESS_ID_NAME, tab.active_view as u32),
            Mode::Captured(_) => return None,
            Mode::Idle | Mode::Dragging(_) => {
                let field = tab.active_view().input.field_edit.as_ref()?;
                if field.edit.is_masked() || field.edit.is_read_only() {
                    return None;
                }
                field.id
            }
        };
        Some(ImeFocus {
            tab_serial: tab.serial,
            view_index: tab.active_view,
            field_id,
        })
    }

    pub fn find_ime_caret(&self) -> Option<ClipRect> {
        match &self.mode {
            Mode::EditingAddress { .. } => self.shell_solver.caret_rect(),
            _ => self.active_view().solver().caret_rect(),
        }
    }

    pub fn advance_deadlines(&mut self, now: Instant) -> bool {
        let now_us = self.calculate_clock_us(now);
        let advanced_at_us = mem::replace(&mut self.advanced_at_us, now_us);
        // @INVARIANT A timed redraw fires once when the clock crosses it, because a minimized window draws no frame
        // to clear a due redraw and a level check here would spin the event loop
        let redraw_passed = self
            .collect_redraw_times()
            .any(|redraw_at_us| advanced_at_us < redraw_at_us && redraw_at_us <= now_us);
        let hint_changed = self.collect_capture_hint_changes().any(|time| {
            let changes_at_us = self.calculate_clock_us(time);
            advanced_at_us < changes_at_us && changes_at_us <= now_us
        });
        let escape_deadline = self.capture().and_then(|capture| capture.escape_deadline);
        let released = escape_deadline.is_some_and(|deadline| now >= deadline) && self.release_capture();
        let track_stepped = self.advance_scrollbar_track(now);
        let has_expired_call = self.expire_waiting_calls(now);
        let mut has_commit = false;
        for index in 0..self.tab().views.len() {
            if self
                .view(index)
                .find_commit_at_us()
                .is_some_and(|at_us| at_us <= now_us)
            {
                has_commit |= self.commit_staged_view(self.active, index);
            }
        }
        let has_woken_picture = self.wake_picture_retries(now);
        let spinner_stepped = (self.tab().views.iter())
            .filter_map(View::find_load_started_at)
            .map(|started_at| self.calculate_clock_us(started_at))
            .any(|started_us| {
                advanced_at_us.saturating_sub(started_us) / SPINNER_STEP_US
                    != now_us.saturating_sub(started_us) / SPINNER_STEP_US
            });
        let has_shown_arrival = self.receive_worker_replies();
        let has_hidden_title = self.waits_hidden_title && self.take_hidden_title_draw(now);
        let tooltips_shown = self.advance_tooltips(now);
        let mut bar_closed = false;
        for index in 0..self.tab().views.len() {
            let is_pointer_in_bar = self.is_pointer_in_bar(index);
            let view = self.view_mut(index);
            match view.bar_reveal {
                BarReveal::Pending => view.bar_reveal = BarReveal::Until(now + BAR_REVEAL_DURATION),
                BarReveal::Until(deadline) if now >= deadline => {
                    view.bar_reveal = BarReveal::None;
                    if is_pointer_in_bar {
                        self.revealed_view = Some(index);
                    } else {
                        bar_closed = true;
                    }
                }
                BarReveal::None | BarReveal::Until(_) => {}
            }
        }
        released
            || hint_changed
            || track_stepped
            || bar_closed
            || redraw_passed
            || has_shown_arrival
            || has_hidden_title
            || tooltips_shown
            || has_expired_call
            || has_woken_picture
            || has_commit
            || spinner_stepped
    }

    pub fn find_next_deadline(&self) -> Option<Instant> {
        let escape_deadline = self.capture().and_then(|capture| capture.escape_deadline);
        let hint_changes = self
            .collect_capture_hint_changes()
            .filter(|&time| self.calculate_clock_us(time) > self.advanced_at_us);
        let track_step = match self.mode {
            Mode::Dragging(Drag::ScrollbarTrack { next_step_at, .. }) => next_step_at,
            _ => None,
        };
        let bar_deadlines = self.tab().views.iter().filter_map(|view| match view.bar_reveal {
            BarReveal::Until(deadline) => Some(deadline),
            BarReveal::None | BarReveal::Pending => None,
        });
        // @SECURITY A guest time near the end of the u64 range gives no wake and no overflow panic
        let redraw_wakes = self
            .collect_redraw_times()
            .filter(|&redraw_at_us| redraw_at_us > self.advanced_at_us)
            .filter_map(|redraw_at_us| {
                self.started
                    .checked_add(Duration::from_millis(redraw_at_us.div_ceil(1000)))
            });
        let hidden_wakes = (self.tabs.iter())
            .flat_map(|tab| &tab.views)
            .filter_map(|view| self.calculate_hidden_due_at_us(view))
            .filter_map(|due_at_us| {
                self.started
                    .checked_add(Duration::from_millis(due_at_us.div_ceil(1000)))
            });
        let tooltip_deadlines = (self.tab().views.iter())
            .filter_map(|view| view.input.tooltips.deadline())
            .chain(self.shell_tooltips.deadline());
        let call_deadlines = (self.tabs.iter())
            .flat_map(|tab| &tab.views)
            .filter_map(View::find_waiting_call_deadline);
        let picture_retries = (self.tab().views.iter()).filter_map(View::find_picture_retry);
        let commits = (self.tab().views.iter())
            .filter_map(View::find_commit_at_us)
            .filter_map(|at_us| self.started.checked_add(Duration::from_millis(at_us.div_ceil(1000))));
        let hidden_title_draw = (self.hidden_title_drawn_at)
            .filter(|_| self.waits_hidden_title)
            .map(|drawn_at| drawn_at + HIDDEN_TITLE_DRAW_INTERVAL);
        let spinner_steps = (self.tab().views.iter())
            .filter_map(View::find_load_started_at)
            .map(|started_at| {
                let steps = self.advanced_at_us.saturating_sub(self.calculate_clock_us(started_at)) / SPINNER_STEP_US;
                started_at + Duration::from_micros((steps + 1) * SPINNER_STEP_US)
            });
        escape_deadline
            .into_iter()
            .chain(hint_changes)
            .chain(track_step)
            .chain(bar_deadlines)
            .chain(redraw_wakes)
            .chain(hidden_wakes)
            .chain(tooltip_deadlines)
            .chain(call_deadlines)
            .chain(picture_retries)
            .chain(commits)
            .chain(hidden_title_draw)
            .chain(spinner_steps)
            .min()
    }

    pub fn open_dropped_file(&mut self, path: &Path, window_w: u32, window_h: u32) {
        if self.is_app_mode {
            return;
        }
        let is_first_file = !mem::replace(&mut self.input.pending_drop, true);
        self.input.pending_shell_change = true;
        self.release_capture();
        self.open_popover = None;
        self.revealed_view = None;
        self.body_rect = calculate_body_rect(window_w, window_h, self.bar_height(), self.scale_permille());
        let body_rect = self.body_rect;
        let pointer_x = i32::from(self.input.pointer_x);
        let pointer_y = i32::from(self.input.pointer_y);
        if (0..body_rect.min_y).contains(&pointer_y) {
            self.open_tab(View::open_local(path, ROOT_ROUTE, &self.net), window_w, window_h);
            return;
        }
        if is_first_file {
            self.close_address_edit();
            self.focus_field(self.tab().active_view, 0);
        }
        let tab = self.tab_mut();
        let index = if is_first_file {
            let index = tab
                .find_view_at(body_rect, pointer_x, pointer_y)
                .unwrap_or(tab.active_view);
            tab.active_view = index;
            index
        } else if let Some(index) = tab.views.iter().position(View::is_home_page) {
            index
        } else {
            let Some(index) = self.add_view(window_w, window_h) else {
                return;
            };
            index
        };
        let opened = View::open_local(path, ROOT_ROUTE, &self.net);
        self.load_into_view(index, opened, HistoryWrite::Push, window_w, window_h);
    }

    /// Marks the address a link asked to open as asked and returns whether it waited, so the window asks once for its token
    /// of xdg-activation.
    pub fn mark_pending_external_asked(&mut self) -> bool {
        match &mut self.pending_external {
            Some(pending) if !pending.is_asked => {
                pending.is_asked = true;
                true
            }
            _ => false,
        }
    }

    /// Opens the address a link asked to open in the handler of the system, with the token of xdg-activation on Wayland.
    /// A failure becomes a line of the Console of the View of the link, here for a refused address or a thread that did
    /// not start, and through `apply_loads` for a failure of the handler. Returns whether it wrote a line here.
    pub fn open_pending_external(&mut self, activation_token: Option<&str>) -> bool {
        let Some(pending) = self.pending_external.take() else {
            return false;
        };
        let sender = self.external_sender.clone();
        let wake = Arc::clone(&self.wake);
        let view_serial = pending.view_serial;
        let opened = open_external_url(&pending.url, activation_token, move |result| {
            let Err(line) = result else {
                return;
            };
            if sender.send(ExternalFailure { view_serial, line }).is_ok()
                && let Some(proxy) = &*ignore_poison(wake.lock())
            {
                let _ = proxy.send_event(());
            }
        });
        match opened {
            Ok(()) => false,
            Err(line) => self.push_console_line(view_serial, &line),
        }
    }
}

impl Shell {
    fn push_console_line(&mut self, view_serial: u64, line: &str) -> bool {
        let view = (self.tabs.iter_mut())
            .flat_map(|tab| &mut tab.views)
            .find(|view| view.serial() == view_serial);
        view.map(|view| view.console_mut().push_host(line)).is_some()
    }

    fn keeps_key_in_capture(&self, logical_key: &Key) -> bool {
        *logical_key != Key::Named(NamedKey::F12) || !self.allows_devtools
    }

    // @INVARIANT Keys routed to View `index` release any held frame and clear any pending navigation scroll before acting so
    // typed letters land in a newly focused field and `Enter` targets the updated route. Bare modifiers, address-bar keys,
    // and `Escape` closing a shell popover leave both untouched (`route_key_press` filters window shortcuts ahead of this).
    // Returns whether a held frame was released
    fn ready_view_for_key(&mut self, index: usize, logical_key: &Key) -> bool {
        let closes_popover = *logical_key == Key::Named(NamedKey::Escape) && self.open_popover.is_some();
        if is_modifier_key(logical_key) || self.address_edit().is_some() || closes_popover {
            return false;
        }
        let released = self.release_view_hold(index);
        self.view_mut(index).clear_scroll_target();
        if released {
            self.solve_view_hit_test(index);
        }
        released
    }

    fn route_key_press(&mut self, event: &KeyEvent, [window_w, window_h]: [u32; 2], skips_shortcuts: bool) -> bool {
        let is_shortcut = self.modifiers.control_key() && !self.modifiers.alt_key();
        if !event.repeat && is_shortcut && is_letter_key(event, "c", KeyCode::KeyC) {
            self.copy_selected_text();
            return false;
        }
        if !event.repeat && is_shortcut && is_letter_key(event, "a", KeyCode::KeyA) {
            self.select_all_text();
            return true;
        }
        if let Some(moved) = self.apply_divider_key(event.physical_key, event.repeat, Instant::now()) {
            self.input.pending_shell_change |= moved;
            return moved;
        }
        let shortcut_id = if skips_shortcuts {
            None
        } else {
            self.find_shortcut_id(event, is_shortcut)
        };
        let index = self.tab().active_view;
        let released = shortcut_id.is_none() && self.ready_view_for_key(index, &event.logical_key);
        self.apply_routed_key(event, shortcut_id, is_shortcut, [window_w, window_h]) || released
    }

    fn apply_routed_key(
        &mut self,
        event: &KeyEvent,
        shortcut_id: Option<u64>,
        is_shortcut: bool,
        [window_w, window_h]: [u32; 2],
    ) -> bool {
        let text = event.text.as_deref();
        // @INVARIANT Enter and Ctrl+Enter on a focused link of the Host follow it ahead of the shortcuts, since Ctrl+Enter
        // reads as one
        let is_enter = event.logical_key == Key::Named(NamedKey::Enter);
        if is_enter
            && !event.repeat
            && !self.modifiers.alt_key()
            && self.address_edit().is_none()
            && self.press_focused_link(window_w, window_h)
        {
            return true;
        }
        let changes_shell = if event.repeat {
            false
        } else if let Some(id) = shortcut_id {
            self.apply_shell_action(id, window_w, window_h)
        } else {
            match &event.logical_key {
                Key::Named(NamedKey::Enter) if self.address_edit().is_some() => {
                    self.open_address(window_w, window_h);
                    true
                }
                Key::Named(NamedKey::Escape) => self.apply_escape(),
                _ => false,
            }
        };
        if changes_shell {
            self.input.pending_shell_change = true;
            return true;
        }
        if shortcut_id.is_some() || (self.address_edit().is_none() && self.active_view().is_stopped()) {
            return false;
        }
        if !is_shortcut && self.address_edit().is_none() {
            let has_keyboard_focus = self.active_view().input.keyboard_focus != 0;
            match &event.logical_key {
                Key::Named(NamedKey::Tab) => {
                    return self.move_keyboard_focus(self.modifiers.shift_key());
                }
                // A link takes Enter only, so Space scrolls the page and does not reach the guest
                Key::Named(NamedKey::Space) if self.is_link_focused() => {
                    return self.apply_scroll_key(&event.logical_key, Instant::now());
                }
                // @INVARIANT Enter and Space on a focused control press it ahead of the scroll keys and never reach the
                // guest as keys
                Key::Named(NamedKey::Enter | NamedKey::Space) if has_keyboard_focus => {
                    return !event.repeat && self.press_keyboard_focus(window_w, window_h);
                }
                Key::Named(NamedKey::Enter) if !event.repeat && self.can_capture_by_enter() => {
                    self.clear_text_selections();
                    self.capture_view(self.tab().active_view);
                    return true;
                }
                _ => {}
            }
        }
        if let Some(handled) = self.apply_context_menu_key(&event.logical_key, event.repeat) {
            return handled;
        }
        if let Some(handled) = self.apply_focused_control_key(
            event.physical_key,
            &event.logical_key,
            text,
            event.repeat,
            [window_w, window_h],
        ) {
            return handled;
        }
        if self.apply_field_key(&event.logical_key, is_shortcut) {
            return true;
        }
        let extends_selection = self.modifiers.shift_key();
        let is_redo = match is_shortcut {
            true if is_letter_key(event, "z", KeyCode::KeyZ) => Some(extends_selection),
            true if !extends_selection && is_letter_key(event, "y", KeyCode::KeyY) => Some(true),
            _ => None,
        };
        if is_redo.is_some_and(|is_redo| self.step_history(is_redo)) {
            return true;
        }
        let holds_keys = self.address_edit().is_some() || self.active_view().input.field_edit.is_some();
        if holds_keys {
            return self.edit_focused_text(|edit| Self::apply_text_key(edit, event, is_shortcut, extends_selection));
        }
        // @INVARIANT A key that moved a scroll container never runs the guest, and one that left every container where it was
        // reaches it. `Home` and `End` go to the first container with room and never reach the guest, even when that container
        // sits at that end already
        if self.apply_scroll_key(&event.logical_key, Instant::now()) {
            return true;
        }
        let index = self.tab().active_view;
        self.send_key_press(index, event.physical_key, &event.logical_key, text, event.repeat)
    }

    fn route_wheel(&mut self, delta: MouseScrollDelta, now: Instant) -> bool {
        let shell_hot_id = self.find_shell_hot_id();
        let modifiers = self.modifiers;
        if modifiers.control_key() && !modifiers.alt_key() && self.settings.values.zooms_with_wheel {
            return (self.find_wheel_zoom_view(shell_hot_id)).is_some_and(|index| self.zoom_by_wheel(index, delta));
        }
        let turned = if modifiers.shift_key() {
            turn_wheel_sideways(delta)
        } else {
            delta
        };
        let pointer_bar = self.find_pointer_bar(shell_hot_id);
        let Some(index) = self.find_input_view(shell_hot_id) else {
            return false;
        };
        let [pointer_x, pointer_y] = [self.input.pointer_x, self.input.pointer_y].map(i32::from);
        let parts = read_wheel_parts(turned);
        let axis = if parts[HORIZONTAL].abs() > parts[VERTICAL].abs() {
            HORIZONTAL
        } else {
            VERTICAL
        };
        if parts[axis] == 0.0 {
            return false;
        }
        self.view_mut(index).clear_scroll_target();
        let view = self.view(index);
        // @INVARIANT A target keeps the wheel for `WHEEL_LATCH` after its last event while it stays around the element under
        // the pointer, and takes both axes of every event it holds, so the end of an inner list never moves the page in the
        // same gesture and a map pans on a diagonal. The stray x of a vertical swipe never reaches the guest
        let latched = (self.wheel_latch)
            .filter(|latch| latch.view_index == index && now < latch.until)
            .map(|latch| latch.id)
            .filter(|&id| view.is_wheel_target_at(pointer_x, pointer_y, id));
        if latched.is_none() && pointer_bar.is_none() && view.passes_wheel_to_guest(pointer_x, pointer_y, axis) {
            return self.send_wheel(index, delta);
        }
        let targets = match latched {
            Some(id) => (view.scrolls_on_axis(id, axis))
                .then_some(Scrollbar { id, axis })
                .into_iter()
                .collect(),
            None => view.collect_wheel_targets(pointer_x, pointer_y, pointer_bar, axis),
        };
        let is_notch = match turned {
            MouseScrollDelta::LineDelta(x, y) => {
                // @INVARIANT A precision touchpad on Windows sends a sideways pan as fractions of x, and smooth scroll on X11
                // sends fractions on one axis per event, so either axis marks a swipe
                let is_fractional = x.fract() != 0.0 || y.fract() != 0.0;
                let is_swipe = is_fractional
                    || self
                        .fractional_wheel_at
                        .is_some_and(|at| now.duration_since(at) < SWIPE_WINDOW);
                if is_fractional {
                    self.fractional_wheel_at = Some(now);
                }
                !is_swipe
            }
            MouseScrollDelta::PixelDelta(_) => false,
        };
        let glides = is_notch && self.settings.values.scroll.is_smooth;
        // @INVARIANT A notch goes to the first target that really moves, since a list whose glide already reaches its end
        // refuses a notch that a test of the room before the glide would give it. A swipe goes to the first target with room
        // the way it points from where its glide comes to rest, as a browser latches a gesture, and that target takes the
        // fraction of every packet and the latch while a packet comes to less than a pixel. Each target takes the step of
        // its own box, so a page notch moves a text area by its box and the page by the page when a list at its end refuses
        let view = self.view(index);
        let toward_end = usize::from(parts[axis] < 0.0);
        let swiped = (!is_notch)
            .then(|| (targets.iter()).find(|bar| view.calculate_wheel_room(**bar)[toward_end] > 0))
            .flatten()
            .copied();
        let tried = if is_notch { &targets[..] } else { swiped.as_slice() };
        let mut moved = None;
        for &bar in tried {
            if self.apply_wheel_part(index, bar, turned, is_notch, glides, now) {
                moved = Some(bar.id);
                break;
            }
        }
        // @INVARIANT An event with no target that takes it out of a latch latches the first target with room on its axis, so
        // a swipe that starts with every container at its end keeps its stray x away from the guest
        let view = self.view(index);
        let has_room = |bar: &&Scrollbar| view.calculate_wheel_room(**bar) != [0; 2];
        let taken = moved.or(swiped.map(|bar| bar.id)).or(latched);
        let target = taken.or_else(|| targets.iter().find(has_room).map(|bar| bar.id));
        // The other axis of the event goes to the target its larger axis took, which drops an axis it does not scroll
        let other_axis = 1 - axis;
        if let Some(id) = target
            && parts[other_axis] != 0.0
            && self.view(index).scrolls_on_axis(id, other_axis)
        {
            let bar = Scrollbar { id, axis: other_axis };
            if self.apply_wheel_part(index, bar, turned, is_notch, glides, now) {
                moved = Some(id);
            }
        }
        if let Some(id) = target {
            self.wheel_latch = Some(WheelLatch {
                view_index: index,
                id,
                until: now + WHEEL_LATCH,
            });
        }
        moved.is_some()
    }

    fn record_frame(
        &mut self,
        has_resized: bool,
        input: Option<&'static str>,
        input_to_present_us: f64,
        frame_started: Instant,
    ) {
        let Some(mut frame_log) = self.frame_log.take() else {
            return;
        };
        let view = self.active_view();
        let scroll_epoch = view.input.scrolls.epoch();
        let root_bar = view.find_root_bar(VERTICAL);
        let scroll_y = root_bar.map_or(0, |bar| view.input.scrolls.find_offset(bar.id)[VERTICAL]);
        let has_scrolled = (frame_log.last()).is_some_and(|last| last.scroll_epoch != scroll_epoch);
        let has_rendered_guest = self.has_adopted_job;
        let since_start = frame_started.saturating_duration_since(self.started);
        frame_log.push(FrameRecord {
            at_us: since_start.as_secs_f64() * 1e6,
            cause: pick_frame_cause(has_resized, input, has_rendered_guest, has_scrolled),
            input,
            input_to_present_us,
            has_rendered_guest,
            scroll_y,
            scroll_epoch,
            timings: self.devtools.timings,
        });
        self.frame_log = Some(frame_log);
    }

    fn tab(&self) -> &Tab {
        &self.tabs[self.active]
    }

    fn tab_mut(&mut self) -> &mut Tab {
        &mut self.tabs[self.active]
    }

    fn active_view(&self) -> &View {
        self.tab().active_view()
    }

    fn view(&self, index: usize) -> &View {
        &self.tab().views[index]
    }

    fn view_mut(&mut self, index: usize) -> &mut View {
        &mut self.tab_mut().views[index]
    }

    fn view_with_fonts(&mut self, index: usize) -> (&mut View, &mut HostFonts) {
        (&mut self.tabs[self.active].views[index], &mut self.fonts)
    }

    fn to_device(&self, px: u16) -> i32 {
        to_device_px(px.into(), self.scale_permille()) as i32
    }

    // A distance the hand moves the pointer over a page keeps its length on the screen at every interface zoom
    fn to_display_px(&self, px: u16) -> i32 {
        to_device_px(px.into(), self.display_scale_permille) as i32
    }

    fn measure_scroll_line_px(&mut self) -> i32 {
        let font_size = to_device_font_size(SCROLL_FONT_PX, self.display_scale_permille);
        self.fonts.metrics.find_size(font_size).line_height()
    }

    fn address_edit(&self) -> Option<&TextEdit> {
        match &self.mode {
            Mode::EditingAddress { edit, .. } => Some(edit),
            _ => None,
        }
    }

    fn address_edit_mut(&mut self) -> Option<&mut TextEdit> {
        match &mut self.mode {
            Mode::EditingAddress { edit, .. } => Some(edit),
            _ => None,
        }
    }

    fn capture(&self) -> Option<&Capture> {
        match &self.mode {
            Mode::Captured(capture) => Some(capture),
            _ => None,
        }
    }

    // @INVARIANT A View opened while the window is hidden is hidden before its opening frame, so the frame carries
    // FRAME_INPUT_HIDDEN
    fn send_view_opening_frame(&mut self, index: usize, window_w: u32, window_h: u32) {
        self.update_visibility();
        if let Some(job) = self.dispatch_view_opening_frame(index, window_w, window_h, true) {
            self.workers.send_job(job);
            self.awaits_opening_frames = true;
        }
    }

    fn dispatch_view_opening_frame(
        &mut self,
        index: usize,
        window_w: u32,
        window_h: u32,
        starts_guest: bool,
    ) -> Option<RenderJob> {
        self.devtools.inspected_element = None;
        // @INVARIANT Every View that comes into the window sends its opening frame from here, so it takes the scale of the
        // display at its zoom before its first frame
        let default_zoom_pct = self.settings.values.default_zoom_pct;
        let view = self.view(index);
        let view_scale = calculate_view_scale(view, self.display_scale_permille, default_zoom_pct);
        self.view_mut(index).set_scale(view_scale);
        let view = self.view(index);
        let lists_themes = view.is_settings_page() || view.is_themes_page();
        if view.is_settings_page() {
            self.settings.scan_crash_reports();
            self.settings.refresh_system();
        } else if self.has_presented && view.is_home_page() {
            self.settings.refresh_system();
        }
        if lists_themes && self.settings.scan_theme_files() {
            self.rebuild_from_settings();
        }
        self.body_rect = calculate_body_rect(window_w, window_h, self.bar_height(), self.scale_permille());
        let view_rect = self.calculate_view_rects()[index];
        let has_pointer = self.find_pointer_view(self.shell_hot_id) == Some(index);
        let context = self.build_frame_context(index, view_rect, has_pointer, 0);
        if starts_guest {
            let environment = self.environment.clone();
            self.tabs[self.active].views[index].start_guest_input(&environment, &self.settings);
        }
        self.dispatch_view_job(index, context, true)
    }

    fn send_pending_opening_frames(&mut self, window_w: u32, window_h: u32) {
        for index in 0..self.tab().views.len() {
            let view = self.view(index);
            if view.needs_opening_frame() && !view.is_in_flight() {
                self.send_view_opening_frame(index, window_w, window_h);
            }
        }
    }

    // A picture whose fetch failed for a moment fetches again at its time, also on a page that does not draw for another
    // reason. A hidden tab does not start a fetch, so only the Views of the active tab run
    // A retry starts in the frame after its wait, since `start_fetches` reads the wanted and the kept slots of a solve,
    // which a bind clears until the next solve
    fn wake_picture_retries(&mut self, now: Instant) -> bool {
        let mut has_shown = false;
        for view in &mut self.tab_mut().views {
            has_shown |= view.wake_picture_retries(now);
        }
        has_shown
    }

    // Expire timed-out FIFO calls ahead of `receive_worker_replies` so the View's next frame delivers `Timeout`, and
    // return `true` when a visible View received one
    fn expire_waiting_calls(&mut self, now: Instant) -> bool {
        let mut has_shown = false;
        for view in self.tabs.iter_mut().flat_map(|tab| &mut tab.views) {
            has_shown |= view.expire_waiting_calls(now) && !view.is_hidden();
        }
        for index in 0..self.tab().views.len() {
            self.send_staged_frame(self.active, index);
        }
        has_shown
    }

    // Keeps input.hover_ids as they are because wait_for_job_out ahead of a flush can clear the solve, and
    // update_view sends the new hover before the frame draws
    fn render_view(&mut self, index: usize, view_rect: ClipRect, has_pointer: bool) {
        let context = self.build_frame_context(index, view_rect, has_pointer, 0);
        if let Some(job) = self.dispatch_view_job(index, context, false) {
            let job = self.view_mut(index).run_inline_job(job);
            self.adopt_view_job(index, job);
        }
    }

    fn dispatch_view_job(&mut self, index: usize, context: FrameContext, is_opening: bool) -> Option<RenderJob> {
        let mut timings = FrameTimings::default();
        let view = &mut self.tabs[self.active].views[index];
        let job = view.dispatch_render(context, is_opening, &self.settings, &mut timings);
        if job.is_none() && index == self.tab().active_view {
            self.devtools.record_guest_timings(&timings);
        }
        job
    }

    // @PERF One awaited JIT job of a frame runs on the main thread while the deadline of the frame has
    // not passed, so a lone pane pays no handoff to a worker, and an interpreter job stays on a
    // worker where the deadline can cut its wait
    fn send_awaited_view_render(&mut self, index: usize, context: FrameContext) -> bool {
        let Some(job) = self.dispatch_view_job(index, context, false) else {
            return false;
        };
        let view = self.view(index);
        let is_awaited = !view.renders_past_deadline();
        let runs_inline = is_awaited
            && view.guest().is_some_and(Guest::uses_jit)
            && !self.workers.has_deadline_passed()
            && job.calculate_writeback_len() <= MAX_INLINE_WRITEBACK_BYTES;
        let sent = if runs_inline {
            self.keep_heavier_inline_job(InlineJob { index, job })
        } else {
            Some(job)
        };
        if let Some(job) = sent {
            self.workers.send_job(job);
            if is_awaited {
                self.workers
                    .arm_deadline(self.render_deadlines.map(|deadlines| deadlines.frame));
            }
        }
        is_awaited
    }

    fn keep_heavier_inline_job(&mut self, candidate: InlineJob) -> Option<RenderJob> {
        let Some(inline) = self.inline_job.take() else {
            self.inline_job = Some(candidate);
            return None;
        };
        let read_avg_job_us = |inline: &InlineJob| self.view(inline.index).avg_job_us();
        let replaces = read_avg_job_us(&candidate) > INLINE_REPLACE_RATIO * read_avg_job_us(&inline);
        let (kept, sent) = if replaces {
            (candidate, inline)
        } else {
            (inline, candidate)
        };
        self.inline_job = Some(kept);
        Some(sent.job)
    }

    fn wait_for_view_jobs(&mut self, mut awaited: [bool; MAX_VIEWS], stops_at_deadline: bool) {
        let started = Instant::now();
        if let Some(InlineJob { index, job }) = self.inline_job.take() {
            let job = self.view_mut(index).run_inline_job(job);
            awaited[index] = false;
            self.adopt_view_job(index, job);
        }
        loop {
            // @INVARIANT A View that took its job at the arrival, as a hidden View does, ends its wait, so the wait never
            // blocks on a job no worker holds
            for (index, is_awaited) in awaited.iter_mut().enumerate() {
                if *is_awaited && let Some(job) = self.view_mut(index).take_returned_job() {
                    self.adopt_view_job(index, job);
                }
                *is_awaited = *is_awaited && self.view(index).is_in_flight();
            }
            if !awaited.contains(&true) {
                break;
            }
            let Some(job) = self.workers.receive_job(stops_at_deadline) else {
                break;
            };
            self.deliver_job(job);
        }
        if stops_at_deadline {
            self.deadline_wait_us += calculate_elapsed_us(started);
        }
    }

    fn wait_for_job_out(&mut self, index: usize) {
        if self.view(index).is_in_flight() {
            self.wait_for_view_jobs(array::from_fn(|other| other == index), false);
        }
    }

    fn release_view_hold(&mut self, index: usize) -> bool {
        if self.view(index).find_hold_until_us().is_none() {
            return false;
        }
        self.wait_for_job_out(index);
        if self.view_mut(index).release_hold() {
            let view_rect = self.calculate_view_rects()[index];
            let has_pointer = self.pointer_view == Some(index);
            self.render_view(index, view_rect, has_pointer);
        }
        true
    }

    fn deliver_decode(&mut self, reply: DecodeReply) -> bool {
        let DecodeReply {
            view_serial,
            id,
            result,
        } = reply;
        let active = self.active;
        let found = (self.tabs.iter_mut().enumerate())
            .flat_map(|(tab_index, tab)| tab.views.iter_mut().map(move |view| (tab_index, view)))
            .find(|(_, view)| view.serial() == view_serial);
        let Some((tab_index, view)) = found else {
            return false;
        };
        let has_shown_change = match result {
            DecodeResult::Levels(decoded) => view.accept_decode(id, decoded),
            DecodeResult::Header(header) => view.accept_path_header(id, header),
        };
        has_shown_change && tab_index == active && !view.is_hidden()
    }

    // A header past the room of the queue stays with its View, and the reply of a header or a decode wakes the next call.
    // The Views of the active tab hand theirs first, from its active View, so the headers of the tabs behind it do not
    // keep the pictures on screen waiting
    fn hand_path_headers(&mut self) {
        let Self {
            tabs, active, decoders, ..
        } = self;
        let active = *active;
        let mut room = decoders.drop_closed_headers(|serial| {
            (tabs.iter()).any(|tab| tab.views.iter().any(|view| view.serial() == serial))
        });
        let tab_order = iter::once(active).chain((0..tabs.len()).filter(|&index| index != active));
        for tab_index in tab_order {
            let tab = &mut tabs[tab_index];
            let count = tab.views.len();
            for step in 0..count {
                let view = &mut tab.views[(tab.active_view + step) % count];
                let serial = view.serial();
                for job in view.take_path_headers(room) {
                    decoders.hand_header(serial, job.id, job.copy_serial, job.bytes);
                    room -= 1;
                }
            }
        }
    }

    fn limit_path_copies(&mut self) -> bool {
        let mut views: Vec<&mut View> = (self.tabs.iter_mut()).flat_map(|tab| tab.views.iter_mut()).collect();
        let may_start = limit_path_copies(&mut views, self.settings.values.picture_memory_bytes);
        self.has_stopped_fetches = !may_start;
        may_start
    }

    fn hand_decode_requests(&mut self) {
        let Self {
            tabs, active, decoders, ..
        } = self;
        let tab = &tabs[*active];
        let mut requests: [(u64, &[_]); MAX_VIEWS] = [(0, &[]); MAX_VIEWS];
        let mut margin_requests: [(u64, &[_]); MAX_VIEWS] = [(0, &[]); MAX_VIEWS];
        for ((listed, margin), view) in (requests.iter_mut()).zip(&mut margin_requests).zip(&tab.views) {
            *listed = (view.serial(), view.decode_requests());
            *margin = (view.serial(), view.margin_decode_requests());
        }
        let count = tab.views.len();
        let drawn = &requests[..count];
        let ordered = order_decode_requests(drawn, &margin_requests[..count], tab.active_view);
        decoders.hand_requests(count, ordered, |view_serial, request| {
            let view = tab.views.iter().find(|view| view.serial() == view_serial)?;
            view.find_decode_source(request)
        });
    }

    // @INVARIANT An arrival only stores the job of a View on screen, because a swap at that point clears the solve and the
    // hit test of the pane finds nothing until its next solve. A hidden View takes its job at once, because no frame of the
    // window adopts it and its hidden frame and its timer would wait for the View to show again
    fn deliver_job(&mut self, job: RenderJob) -> bool {
        let ticket = job.ticket();
        let staged = (self.tabs.iter().enumerate()).find_map(|(tab_index, tab)| {
            let index = (tab.views.iter()).position(|view| view.holds_staged_job(ticket))?;
            Some((tab_index, index))
        });
        if let Some((tab_index, index)) = staged {
            let deadlines = self.render_deadlines;
            let now_us = self.calculate_clock_us(Instant::now());
            let view = &mut self.tabs[tab_index].views[index];
            if !view.adopt_staged_render(job, deadlines, now_us) {
                self.send_staged_frame(tab_index, index);
            }
            return false;
        }
        let found = (self.tabs.iter().enumerate()).find_map(|(tab_index, tab)| {
            let index = tab.views.iter().position(|view| view.holds_job(ticket))?;
            Some((tab_index, index))
        });
        let Some((tab_index, index)) = found else {
            return false;
        };
        let view = &mut self.tabs[tab_index].views[index];
        if !view.is_hidden() {
            view.keep_returned_job(job);
            return true;
        }
        self.adopt_hidden_arrival(tab_index, index, job)
            && !self.is_window_hidden
            && self.take_hidden_title_draw(Instant::now())
    }

    // @PERF A hidden tab whose title follows every message of its stream asks for one frame of the window a second at most,
    // the rate it had when hidden Views woke once a second
    fn take_hidden_title_draw(&mut self, now: Instant) -> bool {
        let is_due = (self.hidden_title_drawn_at).is_none_or(|drawn_at| now >= drawn_at + HIDDEN_TITLE_DRAW_INTERVAL);
        if is_due {
            self.hidden_title_drawn_at = Some(now);
        }
        self.waits_hidden_title = !is_due;
        is_due
    }

    // App2 runs its frames at the size and the scale of the pane, without the pointer, the hover, the press and the
    // capture of app1
    fn send_staged_frame(&mut self, tab_index: usize, index: usize) {
        if tab_index != self.active || !self.view(index).needs_staged_frame() {
            return;
        }
        let pane = self.tab().calculate_pane_rects(self.body_rect)[index];
        let Some(staged) = self.view(index).staged() else {
            return;
        };
        let view_rect = self.calculate_view_rect(pane, staged);
        let scale_permille = self.view(index).scale_permille();
        let [viewport_width, viewport_height] = calculate_logical_viewport(view_rect, scale_permille);
        let context = FrameContext {
            viewport_width,
            viewport_height,
            scale_permille,
            pointer_x: NO_POINTER,
            pointer_y: NO_POINTER,
            timestamp_us: self.calculate_clock_us(Instant::now()),
            wall_clock_ms: self.read_wall_clock_ms(),
            ..FrameContext::default()
        };
        let view = &mut self.tabs[self.active].views[index];
        if let Some(job) = view.dispatch_staged_render(context, &self.environment, &self.settings) {
            self.workers.send_job(job);
        }
    }

    fn commit_staged_view(&mut self, tab_index: usize, index: usize) -> bool {
        let view = &mut self.tabs[tab_index].views[index];
        let Some(focus) = view.commit_staged() else {
            return false;
        };
        if self.settings.values.fetches_symbols_on_load {
            view.request_symbol_table(&self.net, &mut self.pins);
        }
        view.request_fault_symbol(&self.net, &mut self.pins);
        if tab_index == self.active {
            self.release_replaced_view(index);
            self.devtools.inspected_element = None;
            self.apply_focus_request(index, focus, false);
        }
        true
    }

    // Returns whether the title of the View changed, which the pill of its tab shows
    fn adopt_hidden_arrival(&mut self, tab_index: usize, index: usize, job: RenderJob) -> bool {
        if job.is_hidden() {
            return self.adopt_hidden_job(tab_index, index, job);
        }
        let deadlines = self.render_deadlines;
        let view = &mut self.tabs[tab_index].views[index];
        let title = view.format_title().into_owned();
        view.adopt_render(job, deadlines, &mut FrameTimings::default());
        view.request_fault_symbol(&self.net, &mut self.pins);
        view.format_title() != title
    }

    // @INVARIANT A hidden frame charges the budget of the key of its guest with the time of its job, the first one after a
    // hide too, so a guest that ignores `FRAME_INPUT_HIDDEN` slows its own wakes and does not slow the frames of the window.
    // The time covers the bodies copied into the heap and the requests copied out, so a hidden upload pays for its copy
    fn adopt_hidden_job(&mut self, tab_index: usize, index: usize, job: RenderJob) -> bool {
        let now_us = self.calculate_clock_us(Instant::now());
        let spent_us = job.cost_us();
        let view = &mut self.tabs[tab_index].views[index];
        let has_new_title = view.adopt_hidden_render(job, now_us);
        view.request_fault_symbol(&self.net, &mut self.pins);
        if let Some(key) = view.publisher_key() {
            (self.hidden_budgets.entry(key.genesis))
                .or_insert_with(|| HiddenBudget::new(now_us))
                .charge(spent_us, now_us);
        }
        has_new_title
    }

    // @INVARIANT A hidden frame goes to a worker behind every job of a View on screen and never waits in a frame of the
    // window, so a timer of a background tab never holds up a frame. Returns whether the offset of the local time changed
    fn dispatch_hidden_renders(&mut self) -> bool {
        let now_us = self.calculate_clock_us(Instant::now());
        let mut wall_clock_ms = None;
        let mut has_new_offset = false;
        for tab_index in 0..self.tabs.len() {
            for index in 0..self.tabs[tab_index].views.len() {
                let due_at_us = self.calculate_hidden_due_at_us(&self.tabs[tab_index].views[index]);
                if due_at_us.is_none_or(|due_at_us| due_at_us > now_us) {
                    continue;
                }
                let wall_clock_ms = *wall_clock_ms.get_or_insert_with(|| {
                    has_new_offset = self.refresh_utc_offset();
                    self.read_wall_clock_ms()
                });
                let view = &mut self.tabs[tab_index].views[index];
                if let Some(job) = view.dispatch_hidden_render(now_us, wall_clock_ms) {
                    self.workers.send_job(job);
                }
            }
        }
        has_new_offset
    }

    fn calculate_hidden_due_at_us(&self, view: &View) -> Option<u64> {
        let budget = (view.publisher_key()).and_then(|key| self.hidden_budgets.get(&key.genesis));
        view.calculate_hidden_due_at_us(budget.map_or(0, HiddenBudget::calculate_refilled_at_us))
    }

    // @INVARIANT A View hides when its tab leaves the screen or the window hides, and the guests let go of their keys and
    // their buttons then, so the hidden frame carries the release
    // A job stored for a View on screen goes to the View the moment it hides, so its hidden frame follows. Only a View of
    // the active tab that hides lets go of the keys and the buttons, because leave_active_tab lets go for a tab that hides
    // and a View loaded into a tab in the background held none
    fn update_visibility(&mut self) {
        let mut has_hidden_view = false;
        for tab_index in 0..self.tabs.len() {
            let is_hidden = self.is_window_hidden || tab_index != self.active;
            for index in 0..self.tabs[tab_index].views.len() {
                if is_hidden {
                    self.commit_staged_view(tab_index, index);
                }
                let view = &mut self.tabs[tab_index].views[index];
                if !view.set_hidden(is_hidden) || !is_hidden {
                    continue;
                }
                has_hidden_view |= tab_index == self.active;
                if let Some(job) = view.take_returned_job() {
                    self.adopt_hidden_arrival(tab_index, index, job);
                }
            }
        }
        if has_hidden_view {
            self.release_guest_input();
        }
    }

    // Reads the offset of the local time from UTC again once a second at most, so a change of the time zone or of the
    // season reaches the guests with the frame that reads it, and returns whether it changed
    fn refresh_utc_offset(&mut self) -> bool {
        let now = Instant::now();
        let Some(read_at) = self.utc_offset_read_at else {
            return false;
        };
        if now.duration_since(read_at) < UTC_OFFSET_READ_INTERVAL {
            return false;
        }
        self.utc_offset_read_at = Some(now);
        let utc_offset_minutes = read_utc_offset_minutes();
        if utc_offset_minutes == self.environment.utc_offset_minutes {
            return false;
        }
        let environment = HostEnvironment {
            utc_offset_minutes,
            ..self.environment.clone()
        };
        self.push_environment(environment)
    }

    fn adopt_view_job(&mut self, index: usize, job: RenderJob) {
        if job.is_hidden() {
            self.adopt_hidden_job(self.active, index, job);
            return;
        }
        let deadlines = self.render_deadlines;
        let view = &mut self.tabs[self.active].views[index];
        let had_unsent_input = view.has_unsent_focus_input();
        let mut timings = FrameTimings::default();
        let requested_focus = view.adopt_render(job, deadlines, &mut timings);
        self.has_adopted_job |= view.has_unsolved_frame();
        view.request_fault_symbol(&self.net, &mut self.pins);
        self.apply_focus_request(index, requested_focus, had_unsent_input);
        if index == self.tab().active_view {
            self.devtools.record_guest_timings(&timings);
        }
    }

    fn apply_focus_request(&mut self, index: usize, requested_focus: u64, had_unsent_input: bool) {
        let is_active = index == self.tab().active_view;
        // @INVARIANT A focus request loses to text typed or a field picked after its job left, read before the
        // adoption because a field the job dropped looks like unsent input after it
        let takes_focus = is_active
            && self.view(index).is_running()
            && !had_unsent_input
            && matches!(self.mode, Mode::Idle | Mode::Dragging(_))
            && self.shell_selection.is_none();
        let solver = self.view(index).solver();
        let requested_index = (requested_focus != 0)
            .then(|| solver.find_focusable_index(requested_focus))
            .flatten();
        // @SECURITY A guest cannot move the focus to a link of the Host and wait for an Enter, so only Tab and a press reach
        // a link
        if requested_index.is_some_and(|element| solver.find_link(element).is_some()) {
            let line =
                format!("a focus request names the link {requested_focus:#x}, which only Tab and a press can focus");
            self.view_mut(index).console_mut().push_host(&line);
        } else if takes_focus && requested_index.is_some() {
            if solver.find_text_input(requested_focus).is_none() {
                self.focus_field(index, 0);
                self.view_mut(index).set_keyboard_focus(requested_focus);
            } else if self.focus_field(index, requested_focus) {
                self.view_mut(index).place_field_caret_at_end();
            }
        }
    }

    fn dispatch_view_render(
        &mut self,
        index: usize,
        view_rect: ClipRect,
        has_pointer: bool,
        clock_us: u64,
        may_defer_render: bool,
    ) -> ViewDispatch {
        let hover_ids = self.find_view_hover_ids(index, has_pointer);
        if let Some(job) = self.view_mut(index).take_returned_job() {
            self.adopt_view_job(index, job);
        }
        let view = self.view(index);
        // @INVARIANT A pane whose adopted job dropped the capture sends nothing more in this frame, because the
        // capture ends at the bottom of the frame and a render before that would still carry it
        // @INVARIANT A hidden View renders only for its hidden frames, so a frame drawn while the
        // window stalls runs no guest
        if view.is_in_flight() || view.is_hidden() || (self.find_view_capture(index).is_some() && !view.wants_capture())
        {
            return ViewDispatch::default();
        }
        let capture = self.find_view_capture(index);
        let input_flags = capture.map_or(0, |_| FRAME_INPUT_HAS_CAPTURE);
        let view = self.view(index);
        // @PERF A View whose last job ran past the deadline sends its next one before its frame is solved, so its
        // render runs beside the solve, the present and the pacing wait
        let wants_redraw = (view.is_redraw_due(clock_us) || self.has_unsent_input(index))
            && (!view.has_unsolved_frame() || view.renders_past_deadline());
        // @PERF A change of the hover renders only a guest whose last frame read a hover, and every other guest
        // keeps its frame while the Host paints the declared states
        let input_changed = (view.wants_hover_wake() && hover_ids != view.input.hover_ids)
            || input_flags != view.input.input_flags
            || view.has_unsent_events();
        let wants_render = (view.input.pending_click.is_some() || input_changed || wants_redraw) && view.is_running();
        // @INVARIANT A View past the deadline whose last placement asked for decodes sends every render, the redraw, the
        // click and the input, after the decodes of the frame are handed, while its instance is still with it
        if may_defer_render && wants_render && view.renders_past_deadline() && view.has_decode_requests() {
            return ViewDispatch {
                is_awaited: false,
                defers_render: true,
            };
        }
        let clicked_id = self.view_mut(index).input.pending_click.take();
        if wants_render {
            let input = &mut self.view_mut(index).input;
            input.hover_ids = hover_ids;
            input.input_flags = input_flags;
            let clicked_id = clicked_id.unwrap_or(0);
            let context = self.build_frame_context(index, view_rect, has_pointer, clicked_id);
            return ViewDispatch {
                is_awaited: self.send_awaited_view_render(index, context),
                defers_render: false,
            };
        }
        ViewDispatch::default()
    }

    fn update_view(
        &mut self,
        index: usize,
        view_rect: ClipRect,
        has_pointer: bool,
        is_active: bool,
        defers_render: bool,
        images: &mut ImageTable,
        staging: &mut [u8],
        primitives: &mut [GpuPrimitive],
    ) -> LayoutSolveResult {
        let solve_started = Instant::now();
        let mut solved = self.solve_view(index, view_rect, has_pointer, primitives);
        // The rows of a catalog that a scroll brought near its view are written and drawn in the frame of that scroll
        if self.view_mut(index).update_catalog_rows() {
            solved = self.solve_view(index, view_rect, has_pointer, primitives);
        }
        let mut solve_us = calculate_elapsed_us(solve_started);
        let is_on_bar = self.view(index).input.scrolls.active_bar.is_some();
        let hovers_page = (has_pointer || self.can_hover_bar(index)) && !is_on_bar;
        let hover_ids = self.find_unsent_view_hover(index, hovers_page);
        if !defers_render && (hover_ids.is_some() || self.has_time_for_watch(index, solve_us)) {
            if let Some(hover_ids) = hover_ids {
                self.view_mut(index).input.hover_ids = hover_ids;
            }
            let context = self.build_frame_context(index, view_rect, has_pointer, 0);
            if self.send_awaited_view_render(index, context) {
                self.wait_for_view_jobs(array::from_fn(|other| other == index), true);
            }
            if !self.view(index).is_in_flight() {
                let solve_started = Instant::now();
                solved = self.solve_view(index, view_rect, has_pointer, primitives);
                solve_us += calculate_elapsed_us(solve_started);
            }
        }
        let view = self.view_mut(index);
        // @INVARIANT The pictures of a View are placed once per frame after its last solve, so each uploads at most once per
        // frame and the next View stages its pixels after them
        solved.dropped_primitives += view.place_images(images, staging, primitives);
        let elements = view.element_count();
        let devtools = &mut self.devtools;
        devtools.timings.views_solve_us += solve_us;
        if is_active {
            devtools.timings.solve_us = solve_us;
            devtools.timings.elements = elements;
            devtools.timings.primitives = solved.emitted_primitives;
        }
        solved
    }

    // @PERF A watched box that the solve moved reaches its guest before the present, because a second present of the same
    // refresh waits for the next one on a FIFO swapchain, which halves the rate of a resize. A guest that does not fit in
    // the rest of the refresh gets the box in the next frame
    fn has_time_for_watch(&self, index: usize, solve_us: f64) -> bool {
        let view = self.view(index);
        let has_watch = view.has_unsent_watch()
            && !view.is_in_flight()
            && !view.is_hidden()
            && !view.renders_past_deadline()
            && self.find_view_capture(index).is_none();
        let needed_us = || calculate_elapsed_us(self.frame_started) + view.avg_job_us() + solve_us;
        let fits = |deadlines: RenderDeadlines| needed_us() <= deadlines.refresh.as_secs_f64() * 1e6;
        has_watch && self.render_deadlines.is_none_or(fits)
    }

    fn has_unsent_input(&self, index: usize) -> bool {
        let view = self.view(index);
        // @INVARIANT A running guest that last rendered with the capture and has lost it gets one more frame, so
        // it sees the capture end and its buttons let go
        let needs_capture_exit = view.is_running()
            && view.input.input_flags & FRAME_INPUT_HAS_CAPTURE != 0
            && self.find_view_capture(index).is_none();
        view.has_unsent_focus_input()
            || needs_capture_exit
            || view.has_unsent_route_change()
            || view.has_unsent_events()
            || view.has_unsent_completions()
            || view.has_unsent_file_change()
            || view.has_unsent_watch()
            || view.needs_shown_frame()
            || view.is_outside_valid_range(|| {
                calculate_logical_viewport(self.calculate_view_rects()[index], view.scale_permille())
            })
    }

    fn collect_redraw_times(&self) -> impl Iterator<Item = u64> + '_ {
        self.tab()
            .views
            .iter()
            .filter(|view| view.is_running() && !view.is_in_flight() && !view.is_hidden())
            .flat_map(|view| {
                let hold_until_us = view.find_hold_until_us().unwrap_or(0);
                [view.redraw_at_us(), view.wake_at_us(), hold_until_us]
            })
    }

    fn has_autoscroll_room(&self) -> bool {
        let Some(velocity) = self.find_autoscroll() else {
            return false;
        };
        let view = self.tab().views.get(velocity.view_index);
        view.is_some_and(|view| {
            (velocity.axes.into_iter().flatten()).any(|AxisVelocity { bar, speed }| {
                if velocity.scrolls_field {
                    view.has_field_scroll_room(speed)
                } else {
                    has_scroll_room(view, bar, speed)
                }
            })
        })
    }

    fn find_autoscroll(&self) -> Option<ScrollVelocity> {
        let velocity = match self.mode {
            Mode::Dragging(Drag::Text {
                view_index: Some(view_index),
                origin,
                has_moved: true,
                ..
            }) => self.find_edge_scroll(view_index, origin[0].element_index)?,
            Mode::Dragging(Drag::Field { view_index }) => {
                let field = self.view(view_index).input.field_edit.as_ref()?;
                let bar = Scrollbar {
                    id: field.id,
                    axis: usize::from(field.edit.is_multiline()),
                };
                let speed = self.calculate_field_scroll_speed(view_index);
                let mut axes = [None; 2];
                axes[bar.axis] = Some(AxisVelocity { bar, speed });
                ScrollVelocity {
                    view_index,
                    axes,
                    scrolls_field: true,
                }
            }
            Mode::Dragging(Drag::Autoscroll {
                view_index,
                bars,
                origin,
                ..
            }) => {
                let speed = self.calculate_middle_scroll_speed(origin);
                ScrollVelocity {
                    view_index,
                    axes: bars.map(|bar| {
                        bar.map(|bar| AxisVelocity {
                            bar,
                            speed: speed[bar.axis],
                        })
                    }),
                    scrolls_field: false,
                }
            }
            _ => return None,
        };
        let is_moving = (velocity.axes.iter().flatten()).any(|axis| axis.speed != 0.0);
        is_moving.then_some(velocity)
    }

    fn calculate_field_scroll_speed(&self, index: usize) -> f64 {
        let [pointer_x, pointer_y] = [self.input.pointer_x, self.input.pointer_y].map(i32::from);
        let view = self.tab().views.get(index);
        let overshoot = view.map_or(0, |view| view.calculate_field_overshoot(pointer_x, pointer_y));
        f64::from(overshoot) * EDGE_SCROLL_SPEED_PER_PX
    }

    // The curve runs on logical pixels of the display, so a drag of the same length on the screen scrolls the page as fast
    // at every scale and every zoom, and the deadzone follows the ring the chrome draws. Each axis takes the distance of the
    // pointer on it
    fn calculate_middle_scroll_speed(&self, origin: [i16; 2]) -> [f64; 2] {
        let scale = f64::from(self.display_scale_permille) / f64::from(DEFAULT_SCALE_PERMILLE);
        let pointer = [self.input.pointer_x, self.input.pointer_y];
        let deadzone_px = self.to_device(AUTOSCROLL_DEADZONE_PX);
        [HORIZONTAL, VERTICAL].map(|axis| {
            let distance = i32::from(pointer[axis]) - i32::from(origin[axis]);
            let past_deadzone = (distance.abs() - deadzone_px).max(0);
            let logical_px = f64::from(past_deadzone) / scale;
            let speed = logical_px.powf(AUTOSCROLL_EXPONENT) * AUTOSCROLL_SPEED_FACTOR * scale;
            f64::from(distance.signum()) * speed
        })
    }

    fn has_active_glide(&self) -> bool {
        self.tab().views.iter().any(View::has_glide)
    }

    // The clock of the glides starts at the input that starts the first of them, so its first frame already moves
    fn start_glide_clock(&mut self, now: Instant) {
        if !self.has_active_glide() {
            self.glided_at = Some(now);
        }
    }

    // Moves the wheel target `bar` by the part of `delta` on the axis of `bar`, and returns whether it moved
    fn apply_wheel_part(
        &mut self,
        index: usize,
        bar: Scrollbar,
        delta: MouseScrollDelta,
        is_notch: bool,
        glides: bool,
        now: Instant,
    ) -> bool {
        let part = read_wheel_parts(delta)[bar.axis];
        let wheel_px = match delta {
            MouseScrollDelta::LineDelta(..) => self.calculate_wheel_px(index, bar, part),
            MouseScrollDelta::PixelDelta(_) => part,
        };
        let delta_px = if is_notch {
            wheel_px as i32
        } else {
            let scrolls = &mut self.view_mut(index).input.scrolls;
            scrolls.take_whole_px(bar, wheel_px)
        };
        if delta_px == 0 {
            return false;
        }
        if glides {
            self.start_glide_clock(now);
        }
        let view = self.view_mut(index);
        view.scroll_target_by_wheel(bar, delta_px, glides)
    }

    fn calculate_wheel_px(&mut self, index: usize, bar: Scrollbar, lines: f64) -> f64 {
        let notch_px = match self.settings.values.scroll.wheel_step {
            WheelStep::Lines(count) => {
                let scale = f64::from(self.display_scale_permille) / f64::from(DEFAULT_SCALE_PERMILLE);
                f64::from(count) * WHEEL_LINE_PX * scale
            }
            WheelStep::Page => f64::from(self.view(index).calculate_page_step_px(bar)),
        };
        lines * notch_px
    }

    // The keys move the first container that really moves on their axis, from the one the last press or Tab reached out to
    // the root, and `Home` and `End` the first with room on the vertical axis
    fn apply_scroll_key(&mut self, key: &Key, now: Instant) -> bool {
        let modifiers = self.modifiers;
        let view = self.active_view();
        if self.address_edit().is_some()
            || view.input.field_edit.is_some()
            || modifiers.control_key()
            || modifiers.alt_key()
        {
            return false;
        }
        // A key steps by `lines` lines and `pages` pages on `axis`, and `Home` and `End` go to an end
        let (axis, [lines, pages], end) = match key {
            Key::Named(NamedKey::ArrowUp) => (VERTICAL, [1, 0], None),
            Key::Named(NamedKey::ArrowDown) => (VERTICAL, [-1, 0], None),
            Key::Named(NamedKey::ArrowLeft) => (HORIZONTAL, [1, 0], None),
            Key::Named(NamedKey::ArrowRight) => (HORIZONTAL, [-1, 0], None),
            Key::Named(NamedKey::PageUp) => (VERTICAL, [0, 1], None),
            Key::Named(NamedKey::Space) if modifiers.shift_key() => (VERTICAL, [0, 1], None),
            Key::Named(NamedKey::PageDown | NamedKey::Space) => (VERTICAL, [0, -1], None),
            Key::Named(NamedKey::Home) => (VERTICAL, [0, 0], Some(0)),
            Key::Named(NamedKey::End) => (VERTICAL, [0, 0], Some(i32::MAX)),
            _ => return false,
        };
        let line_px = self.measure_scroll_line_px();
        let glides = self.settings.values.scroll.is_smooth;
        if glides {
            self.start_glide_clock(now);
        }
        let index = self.tab().active_view;
        let view = self.view_mut(index);
        let chain = view.collect_key_scroll_chain(axis);
        chain.into_iter().any(|bar| {
            if let Some(target) = end {
                if view.calculate_max_scroll(bar) == 0 {
                    return false;
                }
                view.scroll_page_to(bar, target, glides);
                return true;
            }
            let delta_px = lines * line_px + pages * view.calculate_page_step_px(bar);
            if glides {
                view.glide_by(bar, delta_px)
            } else {
                view.scroll_by(bar, delta_px)
            }
        })
    }

    // On each axis the selection scrolls the innermost container around the element it started in that has room on that axis
    // toward the pointer, and that the pointer reached in the belt at its edge or left through its visible box, at a speed
    // from that edge
    fn find_edge_scroll(&self, view_index: usize, start_index: usize) -> Option<ScrollVelocity> {
        let view = self.tab().views.get(view_index)?;
        let solver = view.solver();
        let pointer = [self.input.pointer_x, self.input.pointer_y].map(i32::from);
        let belt = self.to_display_px(EDGE_SCROLL_BELT_PX);
        let start_index = start_index.min(solver.count_solved_nodes().checked_sub(1)?);
        let ids = view.collect_scroll_ids(start_index);
        let axes = [HORIZONTAL, VERTICAL].map(|axis| {
            let pulls: Vec<AxisVelocity> = (ids.iter())
                .filter_map(|&id| {
                    let at = solver.find_scroll_record_by_id(id)?;
                    let index = solver.scroll_containers()[at].index as usize;
                    let [min, max] = solver.node_clip(index).span(axis);
                    let past_end = (pointer[axis] - (max - belt)).max(0);
                    let before_start = (min + belt - pointer[axis]).max(0);
                    let speed = f64::from(past_end - before_start) * EDGE_SCROLL_SPEED_PER_PX;
                    let bar = Scrollbar { id, axis };
                    (speed != 0.0).then_some(AxisVelocity { bar, speed })
                })
                .collect();
            // @INVARIANT A container at its end still drives the selection to the pointer, so the selection reaches the last
            // line of a page that scrolled to its end
            let has_room = |pull: &&AxisVelocity| has_scroll_room(view, pull.bar, pull.speed);
            pulls.iter().find(has_room).or(pulls.first()).copied()
        });
        Some(ScrollVelocity {
            view_index,
            axes,
            scrolls_field: false,
        })
    }

    fn apply_shell_action(&mut self, id: u64, window_w: u32, window_h: u32) -> bool {
        if self.apply_menu_item(id, window_w, window_h) {
            return true;
        }
        let key_view = self.find_view_index(KEY_ID_NAME, id);
        if ![MENU, COPY_KEY, KEY_PANEL].contains(&id) && key_view.is_none() {
            self.close_popover();
        }
        if let Some(devtools_tab) = DEVTOOLS_TABS.into_iter().find(|devtools_tab| devtools_tab.id() == id) {
            self.devtools.tab = devtools_tab;
            return true;
        }
        match id {
            MENU if matches!(self.open_popover, Some(ShellPopover::Menu)) => {
                self.close_popover();
            }
            MENU => self.open_popover = Some(ShellPopover::Menu),
            COPY_KEY => {
                if let Some(text) = self.copy_open_key() {
                    write_clipboard(&text);
                }
            }
            ZOOM_IN | ZOOM_OUT => {
                let index = self.tab().active_view;
                let steps = if id == ZOOM_IN { 1 } else { -1 };
                let zoom_pct = calculate_zoom_step(self.view_zoom_pct(index), steps);
                self.zoom_view(index, zoom_pct);
            }
            OPEN_LICENSES => {
                let licenses = View::from_page(HostPage::Licenses);
                self.open_tab(Ok(licenses), window_w, window_h);
            }
            OPEN_SHORTCUTS => self.open_tab(Ok(View::from_page(HostPage::Shortcuts)), window_w, window_h),
            OPEN_UPDATES => self.open_tab(Ok(View::from_page(HostPage::Updates)), window_w, window_h),
            OPEN_SETTINGS | OPEN_SEARCH_SETTINGS => {
                if self.tab().open_error == Some(OpenError::SearchEngineUnset) {
                    self.tab_mut().open_error = None;
                }
                let settings = if id == OPEN_SEARCH_SETTINGS {
                    View::from_page_at(HostPage::Settings, SEARCH_ENGINE_ROW)
                } else {
                    View::from_page(HostPage::Settings)
                };
                self.open_tab(Ok(settings), window_w, window_h);
            }
            NEW_TAB => self.open_home_tab(self.tabs.len(), window_w, window_h),
            NEW_TAB_BESIDE => self.open_home_tab(self.active + 1, window_w, window_h),
            NEW_VIEW => self.open_new_view(window_w, window_h),
            SPLIT => self.cycle_split(false),
            PREVIOUS_SPLIT => self.cycle_split(true),
            OPEN_IN_NEW_TAB => self.open_view_copy(false, window_w, window_h),
            OPEN_IN_NEW_VIEW => self.open_view_copy(true, window_w, window_h),
            DEVTOOLS | MENU_DEVTOOLS => {
                self.devtools.visible = !self.devtools.visible;
                if !self.devtools.visible && matches!(self.mode, Mode::Dragging(Drag::DevTools(_))) {
                    self.mode = Mode::Idle;
                }
            }
            PRESENT_MODE => self.devtools.present_mode_requested = true,
            ENGINE => {
                let index = self.tab().active_view;
                self.wait_for_job_out(index);
                self.view_mut(index).switch_engine();
                self.devtools.timing_window.clear_last_frame();
                // @INVARIANT The guest goes on in the same memory, so its queue, its held keys and its buttons stay
                if self.view(index).is_running()
                    && let Some(job) = self.dispatch_view_opening_frame(index, window_w, window_h, false)
                {
                    self.workers.send_job(job);
                    self.awaits_opening_frames = true;
                }
            }
            DISMISS_OPEN_ERROR => self.tab_mut().open_error = None,
            _ => {
                if let Some(index) = self.find_tab_index(TAB_CLOSE_ID_NAME, id) {
                    self.close_tab_at(index);
                    self.send_pending_opening_frames(window_w, window_h);
                } else if let Some(index) = self.find_tab_index(TAB_ID_NAME, id) {
                    self.select_tab(index);
                    self.send_pending_opening_frames(window_w, window_h);
                } else if let Some(index) = self.find_view_index(ADDRESS_ID_NAME, id) {
                    self.activate_view(index);
                    self.focus_address();
                } else if let Some(index) = self.find_view_index(BAR_BACK_ID_NAME, id) {
                    self.activate_view(index);
                    self.navigate(index, Navigation::Back, window_w, window_h);
                } else if let Some(index) = self.find_view_index(BAR_FORWARD_ID_NAME, id) {
                    self.activate_view(index);
                    self.navigate(index, Navigation::Forward, window_w, window_h);
                } else if let Some(index) = self.find_view_index(RETRY_LOAD_ID_NAME, id) {
                    if let Some(request) = self.view_mut(index).take_load_request() {
                        self.start_view_load(index, request, window_w, window_h);
                    }
                } else if let Some(index) = self.find_view_index(SEARCH_ID_NAME, id) {
                    let offer = self.view(index).find_search_offer().map(str::to_owned);
                    if let Some(text) = offer {
                        self.activate_view(index);
                        self.open_search(index, &text, window_w, window_h);
                    }
                } else if let Some(index) = self.find_view_index(DISMISS_LOAD_ID_NAME, id) {
                    self.view_mut(index).dismiss_load_banner();
                } else if let Some(index) = self.find_view_index(BAR_RELOAD_ID_NAME, id) {
                    self.activate_view(index);
                    self.reload_view(index, window_w, window_h);
                } else if let Some(index) = self.find_view_index(RELOAD_VIEW_ID_NAME, id) {
                    self.reload_view(index, window_w, window_h);
                } else if self.find_view_index(BANNER_UPDATES_ID_NAME, id).is_some() {
                    self.open_tab(Ok(View::from_page(HostPage::Updates)), window_w, window_h);
                } else if let Some(index) = self.find_view_index(VIEW_CLOSE_ID_NAME, id) {
                    self.close_view(index, window_w, window_h);
                } else if let Some(index) = self.find_view_index(SELECT_VIEW_ID_NAME, id) {
                    self.activate_view(index);
                } else if let Some(index) = self.find_view_index(RESUME_ID_NAME, id) {
                    self.view_mut(index).resume();
                } else if let Some(index) = key_view {
                    if self.find_key_popover_view() == Some(index) {
                        self.close_popover();
                    } else {
                        self.open_key_popover(index);
                    }
                } else if let Some(index) = self.find_view_index(ZOOM_RESET_ID_NAME, id) {
                    self.zoom_view(index, self.settings.values.default_zoom_pct);
                } else {
                    return false;
                }
            }
        }
        true
    }

    // @INVARIANT The solve finds the bar under the pointer on the boxes it draws, so the pointer goes to it on a bar too
    // whenever the bar can take it, and a running drag sends the bar it holds
    fn solve_view(
        &mut self,
        index: usize,
        view_rect: ClipRect,
        has_pointer: bool,
        primitives: &mut [GpuPrimitive],
    ) -> LayoutSolveResult {
        let hovers_bars = self.can_hover_bar(index);
        let has_pointer = has_pointer && !self.view(index).is_stopped();
        let [pointer_x, pointer_y] = if has_pointer || hovers_bars {
            [self.input.pointer_x, self.input.pointer_y]
        } else {
            [NO_POINTER, NO_POINTER]
        };
        let dragged_bar = self.find_dragged_bar(index);
        let chrome_scale_permille = self.scale_permille();
        let is_smooth = self.settings.values.scroll.is_smooth;
        let (view, fonts) = self.view_with_fonts(index);
        view.input.scrolls.dragged_bar = dragged_bar;
        view.input.scrolls.hovers_bars = hovers_bars;
        view.input.scrolls.chrome_scale_permille = chrome_scale_permille;
        view.input.scrolls.is_smooth = is_smooth;
        let [pointer_x, pointer_y] = [pointer_x, pointer_y].map(i32::from);
        view.solve(view_rect, pointer_x, pointer_y, fonts, primitives)
    }

    // @INVARIANT A job adopted outside the frame loop leaves no solved node until the next solve, so a click, a
    // caret or a selection placed before that frame solves the pane first
    fn solve_view_hit_test(&mut self, index: usize) {
        let view = self.view(index);
        if view.solver().count_solved_nodes() < view.element_count() {
            let view_rect = self.calculate_view_rects()[index];
            let has_pointer = self.pointer_view == Some(index);
            self.solve_view(index, view_rect, has_pointer, &mut []);
        }
    }

    fn solve_shell_hit_test(&mut self, window_w: u32, window_h: u32) -> f64 {
        if self.input.pointer_x < 0 || self.input.pointer_y < 0 {
            return 0.0;
        }
        let hit_test_started = Instant::now();
        self.build_shell_ui(window_w);
        self.shell_hot_id = self.solve_shell(window_w, window_h, &mut []).hot_id;
        calculate_elapsed_us(hit_test_started)
    }

    fn solve_shell(&mut self, window_w: u32, window_h: u32, out_primitives: &mut [GpuPrimitive]) -> LayoutSolveResult {
        let focused_address = self.build_focused_address();
        if let Mode::EditingAddress { edit, .. } = &self.mode {
            self.shell_solver.set_preedit(edit.preedit());
        }
        // The shell names a tooltip of a bar by the id of its button, and the solver by the element of this frame
        let bar_tooltip = (self.shell_tooltips.shown())
            .and_then(|shown| self.bar_tooltips.iter().find(|tooltip| tooltip.id == shown.id))
            .map(|tooltip| {
                let id = self.shell_solver.elements()[tooltip.index as usize].id;
                TooltipTrigger::of_anchor(tooltip.index as usize, id)
            });
        self.shell_solver.set_shown_tooltip(bar_tooltip);
        let solved = self.shell_solver.solve(
            ClipRect::from_viewport(0, 0, clamp_to_i32(window_w), clamp_to_i32(window_h)),
            &ScrollStates::default(),
            self.input.pointer_x.into(),
            self.input.pointer_y.into(),
            self.input.pressed_shell_id,
            self.shell_selection,
            focused_address,
            &mut self.fonts,
            out_primitives,
        );
        let scroll = self.shell_solver.field_scroll();
        if let Some(edit) = self.address_edit_mut() {
            edit.set_scroll(scroll);
        }
        solved
    }

    fn build_shell_ui(&mut self, window_w: u32) {
        // @INVARIANT A key popover belongs to the View of its serial in the active tab, so a reload, a load, a closed View and
        // a tab switch close it in the next shell frame
        let key_popover_view = self.find_key_popover_view();
        if key_popover_view.is_none() && matches!(self.open_popover, Some(ShellPopover::Key { .. })) {
            self.open_popover = None;
        }
        let scale_permille = self.scale_permille();
        let view_rects = self.calculate_view_rects();
        let pointer_view = self.find_pointer_view(self.shell_hot_id);
        self.shown_address_preview = self.find_address_preview(&view_rects, pointer_view);
        let viewport_size = self
            .devtools
            .visible
            .then(|| self.find_viewport_size(&view_rects))
            .flatten();
        let address_preview = self.shown_address_preview.as_ref();
        let revealed_view = self.revealed_view;
        let has_settings_warning = self.settings.banner().is_some();
        let has_update_dot = self.settings.update.has_dot();
        let always_shows_address_bar = self.shows_address_bars();
        let shows_tab_dots = self.settings.values.shows_tab_dots;
        let has_search_engine = self.settings.values.search_url.is_some();
        let default_zoom_pct = self.settings.values.default_zoom_pct;
        let tabs = &self.tabs;
        let active = self.active;
        let tab = &tabs[active];
        let body_rect = self.body_rect;
        let pane_rects = tab.calculate_pane_rects(body_rect);
        let highlighted_id = match self.mode {
            Mode::Dragging(Drag::Divider(divider)) => divider,
            Mode::Dragging(Drag::DevTools(drag)) => drag.edge,
            Mode::Dragging(_) | Mode::EditingAddress { is_dragging: true, .. } => 0,
            _ => self.shell_hot_id,
        };
        let devtools_size = self.devtools.calculate_shown_size(body_rect, scale_permille);
        let edited = match &self.mode {
            Mode::EditingAddress { edit, .. } => Some(edit.text()),
            _ => None,
        };
        let has_capture = self.has_capture();
        let is_app_mode = self.is_app_mode;
        let shows_capture_pill = self.shows_capture_pill();
        let spinner_steps: [Option<usize>; 4] =
            array::from_fn(|index| (tab.views.get(index)).and_then(|view| self.find_spinner_step(view, 0)));
        let app_spinner = (is_app_mode && !shows_capture_pill)
            .then(|| self.find_spinner_step(self.active_view(), APP_SPINNER_DELAY_US))
            .flatten();
        let bar_height = self.bar_height();
        let menu_visible = matches!(self.open_popover, Some(ShellPopover::Menu));
        let popover = self.open_popover.as_ref();
        let (tab_menu, context_menu) = match popover {
            Some(ShellPopover::Context(menu)) => match menu.place {
                MenuPlace::Tab(serial) => (Some((serial, menu.items.as_slice())), None),
                MenuPlace::Page { .. } | MenuPlace::Address => (None, Some(menu.items.as_slice())),
            },
            _ => (None, None),
        };
        let mut tooltips = BarTips {
            shown_id: self.shell_tooltips.shown().map(|tooltip| tooltip.id),
            anchors: mem::take(&mut self.bar_tooltips),
        };
        tooltips.anchors.clear();
        let devtools = &self.devtools;
        let inspected = self
            .find_inspected_element()
            .filter(|_| devtools.is_showing(DevToolsTab::Elements));
        let autoscroll_origin = match self.mode {
            Mode::Dragging(Drag::Autoscroll { origin, .. }) => Some(origin),
            _ => None,
        };

        let metrics = &mut self.fonts.metrics;
        let mut ui = self.shell_solver.begin_host_frame(self.shell_hot_id);
        ui.container(Style::new(), |ui| {
            if !is_app_mode {
                write_window_bar(
                    ui,
                    metrics,
                    tabs,
                    active,
                    window_w,
                    has_capture,
                    has_settings_warning,
                    has_update_dot,
                    menu_visible,
                    tab_menu,
                    shows_tab_dots,
                    &mut tooltips,
                    scale_permille,
                );
            }
            write_cells(
                ui,
                tab,
                &pane_rects,
                edited,
                revealed_view,
                always_shows_address_bar,
                has_search_engine,
                is_app_mode,
                &spinner_steps,
                popover.zip(key_popover_view),
                &mut tooltips,
            );
            if shows_capture_pill {
                write_capture_pill(ui);
            }
            if let Some(step) = app_spinner {
                write_loading_pill(ui, step);
            }
            let dividers = tab.calculate_dividers(body_rect);
            write_dividers(ui, dividers, highlighted_id, scale_permille);
            if tab.views.len() > 1 {
                write_active_border(ui, pane_rects[tab.active_view]);
            }
            if let Some(preview) = address_preview {
                write_address_preview(ui, preview, scale_permille);
            }
            if let Some(items) = context_menu {
                write_context_menu(ui, items);
            }
            if let Some(inspected) = inspected
                && pointer_view == Some(inspected.view_index)
            {
                write_inspector_boxes(
                    ui,
                    &tab.views[inspected.view_index],
                    inspected.element_index,
                    view_rects[inspected.view_index],
                );
            }
            if devtools.visible {
                let overlay = Style::new().overlay().expand_w().expand_h().pad_top(bar_height);
                ui.container(overlay, |ui| {
                    let layer = Style::new().expand_w().expand_h().pad(BODY_PADDING);
                    ui.container(layer, |ui| {
                        write_devtools(
                            ui,
                            devtools,
                            tab,
                            inspected,
                            devtools_size,
                            highlighted_id,
                            default_zoom_pct,
                            metrics,
                            scale_permille,
                        );
                    });
                });
            }
            if let Some(size) = &viewport_size {
                write_viewport_size(ui, size, scale_permille);
            }
            if let Some(origin) = autoscroll_origin {
                write_autoscroll_ring(ui, origin, scale_permille);
            }
        });
        let anchors = tooltips.anchors.iter().map(|tooltip| tooltip.index);
        self.shell_solver.add_tooltip_anchors(anchors);
        self.bar_tooltips = tooltips.anchors;
    }

    // @INVARIANT The in-place tooltip of a cut text solves inside the pane of its View, after the Views and before the bake
    // budget lifts, so it does not cover the chrome or another pane, the chrome paints over it and its glyphs bake under the
    // budget of the Views
    fn solve_cut_tooltip(
        &mut self,
        view_rects: &[ClipRect; 4],
        out_primitives: &mut [GpuPrimitive],
    ) -> LayoutSolveResult {
        self.shown_cut_tooltip = None;
        let Some((view_index, tooltip)) = self.find_cut_tooltip(view_rects) else {
            return LayoutSolveResult::default();
        };
        let scale_permille = self.scale_permille();
        let mut anchor = 0;
        let mut ui = self.cut_tooltip_solver.begin_host_frame(0);
        ui.container(Style::new(), |ui| {
            anchor = write_cut_tooltip(ui, &tooltip, scale_permille);
        });
        self.cut_tooltip_solver.set_shown_tooltip(Some(TooltipTrigger {
            index: anchor,
            id: 0,
            is_cut_text: false,
            line: 0,
        }));
        let solved = self.cut_tooltip_solver.solve(
            view_rects[view_index],
            &ScrollStates::default(),
            self.input.pointer_x.into(),
            self.input.pointer_y.into(),
            0,
            None,
            None,
            &mut self.fonts,
            out_primitives,
        );
        self.shown_cut_tooltip = Some(ShownCutTooltip { view_index, anchor });
        solved
    }

    // The whole text of the cut text whose tooltip a View of the active tab shows, checked on the last solve of that View
    fn find_cut_tooltip(&mut self, view_rects: &[ClipRect; 4]) -> Option<(usize, CutTip)> {
        let index = (self.tab().views.iter())
            .position(|view| view.input.tooltips.shown().is_some_and(|tooltip| tooltip.is_cut_text))?;
        let trigger = self.view(index).input.tooltips.shown()?;
        let (view, fonts) = self.view_with_fonts(index);
        let cut = (view.solver()).find_cut_text(trigger, &mut fonts.metrics)?;
        let view_rect = view_rects[index];
        let inner = cut.inner.intersect(view_rect);
        let inner = ClipRect::from_viewport(
            inner.min_x - view_rect.min_x,
            inner.min_y - view_rect.min_y,
            inner.width().into(),
            inner.height().into(),
        );
        (!inner.is_empty()).then(|| {
            let tooltip = CutTip {
                inner,
                font_size: cut.font_size,
                wraps: cut.wraps,
                text_color: cut.text_color,
                bg: cut.bg,
                border: cut.border,
                text: cut.text.to_owned(),
            };
            (index, tooltip)
        })
    }

    // A link behind a modal layer does not show an address preview, since a click does not follow it
    fn find_address_preview(
        &mut self,
        view_rects: &[ClipRect; 4],
        pointer_view: Option<usize>,
    ) -> Option<AddressPreview> {
        // A drag returns from apply_pointer_move before the hover check, so a preview would freeze or flash during it
        let is_dragging = self.is_dragging() || matches!(self.mode, Mode::EditingAddress { is_dragging: true, .. });
        if self.has_capture() || is_dragging {
            return None;
        }
        let pointer_link = pointer_view.and_then(|index| {
            let view = self.view(index);
            let solver = view.solver();
            // A View keeps the hot index of its last solve while a new frame waits for its solve, as after a switch of
            // tabs, so an index past the solved nodes is not read
            let hot = (view.solved_hot_index())
                .map(|hot| hot as usize)
                .filter(|&hot| hot < solver.count_solved_nodes())?;
            let target = solver.find_link(hot)?;
            (solver.find_press_dismissals(Some(hot)).delivers).then_some((index, target))
        });
        let active = self.tab().active_view;
        let (index, target) = pointer_link.or_else(|| {
            let view = self.view(active);
            Some((active, view.solver().find_link(view.focus_ring_index()?)?))
        })?;
        let base = self.view(index).find_link_base();
        let base = base.as_ref().map(|(address, slug)| (&**address, *slug));
        let resolved = match target {
            Err(reason) => Err(reason.to_string()),
            Ok(text) => resolve_target(base, text)
                .map(|target| AddressParts::from_target(&target))
                .map_err(|_| escape_target(text)),
        };
        let scale_permille = self.scale_permille();
        let font_size = to_device_font_size(CORNER_BOX_FONT_PX, scale_permille);
        let [pad_x, pad_y] = [CORNER_BOX_PADDING_X, CORNER_BOX_PADDING_Y].map(|px| self.to_device(px));
        let view_rect = view_rects[index];
        let max_w = i32::from(view_rect.width()) / 2;
        let metrics = &mut self.fonts.metrics;
        let h = metrics.find_size(font_size).line_height() + 2 * pad_y;
        // The box is not clipped, so a View too small for it would see it painted over its bar or the pane above
        if i32::from(view_rect.height()) < h || max_w <= 2 * pad_x {
            return None;
        }
        let (text, is_refused) = match resolved {
            Ok(parts) => {
                let measure = |text: &str| measure_text_width(metrics, text, font_size);
                (parts.format_address_preview(max_w - 2 * pad_x, measure), false)
            }
            Err(text) => (text, true),
        };
        let w = (measure_text_width(metrics, &text, font_size) + 2 * pad_x).min(max_w);
        let left_rect = ClipRect::from_viewport(view_rect.min_x, view_rect.max_y - h, w, h);
        let [pointer_x, pointer_y] = [self.input.pointer_x, self.input.pointer_y].map(i32::from);
        let is_right = left_rect.contains(pointer_x, pointer_y);
        let rect = if is_right {
            ClipRect::from_viewport(view_rect.max_x - w, left_rect.min_y, w, h)
        } else {
            left_rect
        };
        Some(AddressPreview {
            text,
            is_refused,
            left_rect,
            is_right,
            rect,
        })
    }

    // Each digit counts as the widest digit of the font, so a resize keeps the width of the box
    fn find_viewport_size(&mut self, view_rects: &[ClipRect; 4]) -> Option<ViewportSize> {
        let index = self.tab().active_view;
        let view_rect = view_rects[index];
        let [w, h] = calculate_logical_viewport(view_rect, self.view(index).scale_permille());
        let display = self.display_scale_permille;
        let scaling_pct = (display != DEFAULT_SCALE_PERMILLE).then(|| (u32::from(display) + 5) / 10);
        let text = format_viewport_size(w, h, scaling_pct);
        let font_size = to_device_font_size(CORNER_BOX_FONT_PX, self.scale_permille());
        let [pad_x, pad_y] = [CORNER_BOX_PADDING_X, CORNER_BOX_PADDING_Y].map(|px| self.to_device(px));
        let metrics = &mut self.fonts.metrics;
        let widest_digit =
            ('0'..='9').max_by_key(|digit| measure_text_width(metrics, &digit.to_string(), font_size))?;
        let digits = widest_digit.to_string().repeat(VIEWPORT_SIZE_DIGITS);
        let widest = format_viewport_size(&digits, &digits, scaling_pct);
        let text_w = measure_text_width(metrics, &text, font_size).max(measure_text_width(metrics, &widest, font_size));
        let box_w = text_w + 2 * pad_x;
        let box_h = metrics.find_size(font_size).line_height() + 2 * pad_y;
        // The box is not clipped, so a View too small for it would see it painted over its bar or the pane beside it
        if i32::from(view_rect.width()) < box_w || i32::from(view_rect.height()) < box_h {
            return None;
        }
        Some(ViewportSize {
            text,
            rect: ClipRect::from_viewport(view_rect.max_x - box_w, view_rect.min_y, box_w, box_h),
        })
    }

    fn reload_view(&mut self, index: usize, window_w: u32, window_h: u32) {
        self.cancel_pointer_buttons();
        self.view_mut(index).input.tooltips.clear();
        if index == self.tab().active_view {
            self.close_address_edit();
        }
        self.tab_mut().open_error = None;
        if self.tabs[self.active].views[index].reload(&self.net, &mut self.pins) {
            self.release_replaced_view(index);
            self.send_view_opening_frame(index, window_w, window_h);
        }
    }

    fn add_view(&mut self, window_w: u32, window_h: u32) -> Option<usize> {
        let index = self.tab_mut().add_view()?;
        self.send_view_opening_frame(index, window_w, window_h);
        Some(index)
    }

    fn open_new_view(&mut self, window_w: u32, window_h: u32) {
        let Some(index) = self.add_view(window_w, window_h) else {
            return;
        };
        self.activate_view(index);
        self.focus_address();
        self.revealed_view = self.find_reveal_zone_view();
    }

    fn cycle_split(&mut self, is_backward: bool) {
        self.tab_mut().cycle_split(is_backward);
        self.revealed_view = self.find_reveal_zone_view();
    }

    fn close_view(&mut self, index: usize, window_w: u32, window_h: u32) {
        self.cancel_pointer_buttons();
        self.wheel_latch = None;
        if self.tab().views.len() > 1 {
            self.end_drag();
            self.blur_address_edit();
            self.devtools.inspected_element = None;
            self.tab().views[index].cancel_loads(&self.net);
            self.tab_mut().remove_view(index);
            self.revealed_view = self.find_reveal_zone_view();
            return;
        }
        let shows_home_first = match self.settings.values.close_last_view {
            CloseLastView::HomeOnLastTab => self.tabs.len() == 1,
            CloseLastView::HomeOnEveryTab => true,
            CloseLastView::Close => false,
        };
        if shows_home_first && !self.view(index).is_home_page() {
            let home = View::from_page(HostPage::Home);
            self.load_into_view(index, Ok(home), HistoryWrite::Clear, window_w, window_h);
        } else {
            self.close_tab_at(self.active);
            self.send_pending_opening_frames(window_w, window_h);
        }
    }

    fn open_view_copy(&mut self, in_new_view: bool, window_w: u32, window_h: u32) {
        let tab = self.tab();
        if in_new_view && tab.views.len() == MAX_VIEWS {
            return;
        }
        let text = self.address_edit().map(|edit| edit.text().to_owned());
        let opened = match text.map(|text| self.resolve_bar_text(&text)) {
            Some(Ok(None)) => return,
            Some(Ok(Some(typed))) => View::open_address(&typed, &self.net, &mut self.pins).map_err(OpenError::from),
            Some(Err(error)) => Err(error),
            None => (self.tabs[self.active].active_view())
                .clone_fresh(&self.net, &mut self.pins)
                .map_err(OpenError::from),
        };
        match opened {
            Ok(view) if in_new_view => self.show_in_new_view(view, window_w, window_h),
            Ok(view) => {
                self.close_address_edit();
                self.tab_mut().open_error = None;
                self.open_tab(Ok(view), window_w, window_h);
            }
            Err(error) => self.tab_mut().open_error = Some(error),
        }
    }

    fn show_in_new_view(&mut self, view: View, window_w: u32, window_h: u32) {
        if let Some(index) = self.tab_mut().add_view() {
            self.load_into_view(index, Ok(view), HistoryWrite::Clear, window_w, window_h);
            self.activate_view(index);
            self.revealed_view = self.find_reveal_zone_view();
        }
    }

    fn record_click(&mut self, now: Instant) -> TextUnit {
        let position = [self.input.pointer_x, self.input.pointer_y];
        let near_px = self.to_display_px(MULTI_CLICK_DISTANCE_PX);
        let unit = match self.clicks {
            Some(clicks)
                if now.duration_since(clicks.pressed) < MULTI_CLICK_TIME && clicks.is_near(position, near_px) =>
            {
                match clicks.unit {
                    TextUnit::Char => TextUnit::Word,
                    TextUnit::Word | TextUnit::Line => TextUnit::Line,
                }
            }
            _ => TextUnit::Char,
        };
        self.clicks = Some(ClickSeries {
            pressed: now,
            position,
            unit,
        });
        unit
    }

    fn press_left_button(&mut self, unit: TextUnit, now: Instant, window_w: u32, window_h: u32) {
        let shell_hot_id = self.find_shell_hot_id();
        self.dismiss_on_press(shell_hot_id);
        if DIVIDERS.contains(&shell_hot_id) {
            if unit == TextUnit::Char {
                self.mode = Mode::Dragging(Drag::Divider(shell_hot_id));
            } else {
                self.input.pending_shell_change |= self.tab_mut().reset_dividers();
            }
            return;
        }
        if DEVTOOLS_EDGES.contains(&shell_hot_id) {
            self.mode = Mode::Dragging(Drag::DevTools(DevToolsDrag {
                edge: shell_hot_id,
                start_pointer: [self.input.pointer_x, self.input.pointer_y].map(i32::from),
                start_size: self
                    .devtools
                    .calculate_shown_size(self.body_rect, self.scale_permille()),
            }));
            return;
        }
        if shell_hot_id == DISABLED_ID {
            return;
        }
        if shell_hot_id == 0 {
            // @INVARIANT The band of a scrollbar takes a press before the page, so a drag of the thumb presses no control
            // and selects no text under it, while the chrome over a pane keeps every press it gets
            if let Some(bar) = self.find_pointer_bar(0)
                && let Some(view_index) = self.find_view_under_pointer()
            {
                self.start_scrollbar_drag(view_index, bar, now);
                return;
            }
            self.press_view(unit, window_w, window_h);
            return;
        }
        self.input.pressed_shell_id = shell_hot_id;
        if self.is_active_address(shell_hot_id)
            && let Mode::EditingAddress { is_dragging, .. } = &mut self.mode
        {
            *is_dragging = true;
            self.place_address_caret((!self.modifiers.shift_key()).then_some(unit));
            return;
        }
        if matches!(self.mode, Mode::Idle) && self.select_text_to_pointer(None, unit, None) {
            self.blur_view(self.tab().active_view);
        }
        if self.apply_shell_action(shell_hot_id, window_w, window_h) {
            self.input.pending_shell_change = true;
        }
    }

    fn press_view(&mut self, unit: TextUnit, window_w: u32, window_h: u32) {
        if let Some(index) = self.find_stopped_view_under_pointer(0) {
            self.clear_text_selections();
            self.activate_view(index);
            return;
        }
        let view_index = self.find_pointer_view(0);
        if let Some(index) = view_index {
            self.view_mut(index).bar_reveal = BarReveal::None;
            self.clear_text_selections();
            self.activate_view(index);
            if self.view(index).wants_capture() {
                self.capture_view(index);
                return;
            }
            self.solve_view_hit_test(index);
            let [pointer_x, pointer_y] = [self.input.pointer_x, self.input.pointer_y].map(i32::from);
            let view = self.view_mut(index);
            let ids = view.collect_pointer_scroll_ids(pointer_x, pointer_y);
            view.input.key_scroll_id = ids.first().copied();
            let solver = self.view(index).solver();
            let hot_index = solver.find_hot_index(pointer_x, pointer_y);
            let clicked_id = hot_index.map_or(0, |hot| solver.elements()[hot].id);
            // A press on a label acts on its control, and closes the top layers as a press on the control does
            let target = hot_index.and_then(|hot| solver.find_label_target(hot));
            // A disabled control takes the press once the View is active, so no click, no pressed paint, no
            // change of focus and no new selection follow, as for a press that only closes top layers or
            // that a modal layer takes
            if !self.dismiss_layers_on_press(index, target.or(hot_index)) || clicked_id == DISABLED_ID {
                return;
            }
            // A field and a slider take the focus as Tab gives it, since a click would place a caret or move a thumb to the
            // pointer on the label
            let solver = self.view(index).solver();
            let clicked_id = match target.map(|target| solver.elements()[target]) {
                None => clicked_id,
                Some(target) if target.id == DISABLED_ID => return,
                Some(target) if target.role == ROLE_SLIDER || solver.find_text_input(target.id).is_some() => {
                    self.focus_label_target(index, target.id);
                    return;
                }
                Some(target) => target.id,
            };
            if self.view(index).is_host_page()
                && let Some(action) = find_settings_action(clicked_id, &self.settings)
            {
                // A press on another control takes the focus from the field of the search app, which saves its draft
                // first, so settings.cfg holds both. Reset to defaults drops the draft before that.
                if action == SettingsAction::ResetToDefaults {
                    self.settings.search_draft = None;
                }
                self.focus_field(index, 0);
                self.view_mut(index).input.pressed_id = clicked_id;
                let focus_id = self.find_press_focus(index, clicked_id);
                self.view_mut(index).set_keyboard_focus(focus_id);
                self.apply_settings_action(index, action, window_w, window_h);
                return;
            }
            if let Some(page) = find_opened_page(clicked_id).filter(|_| self.view(index).is_host_page()) {
                self.open_tab(Ok(View::from_page(page)), window_w, window_h);
                return;
            }
            if self.view(index).find_pin_failure().is_some()
                && let Some(action) = find_pin_failure_action(clicked_id)
            {
                self.view_mut(index).input.pressed_id = clicked_id;
                let focus_id = self.find_press_focus(index, clicked_id);
                self.view_mut(index).set_keyboard_focus(focus_id);
                self.apply_pin_failure_action(index, action, window_w, window_h);
                return;
            }
            let view = self.view(index);
            let hot_index = view.find_hot_index(pointer_x, pointer_y).map(|hot| hot as usize);
            let presses_menu_item = hot_index.is_some_and(|hot| view.solver().is_context_menu_item(hot));
            // @INVARIANT A link of the Host takes the press ahead of a drag and a selection and does not give the guest a
            // `clicked_id`, and a link of the guest keeps its press without a selection beside it
            if let Some(press) = self.find_link_press(index, MouseButton::Left) {
                if presses_menu_item {
                    self.close_context_menu_by_host(index);
                }
                self.focus_field(index, 0);
                let focus_id = self.find_press_focus(index, press.id);
                let view = self.view_mut(index);
                view.set_keyboard_focus(focus_id);
                view.mark_link_focus();
                view.input.pressed_id = press.id;
                self.input.pending_link = Some(press);
                return;
            }
            let view = self.view(index);
            let presses_link = hot_index.is_some_and(|hot| view.solver().elements()[hot].role == ROLE_LINK);
            let drag_cursor = self
                .view(index)
                .is_drag_capture_at(pointer_x, pointer_y)
                .then(|| self.find_drag_cursor(index, pointer_x, pointer_y));
            let view = self.view_mut(index);
            view.input.pending_click = Some(clicked_id);
            view.input.pressed_id = clicked_id;
            if presses_menu_item {
                view.close_context_menu();
            }
            let focused_id = view.input.field_edit.as_ref().map_or(0, |field| field.id);
            if focused_id != clicked_id {
                self.focus_pressed_field(index, clicked_id);
            }
            // A field with `A11Y_SELECTS_ON_FOCUS` took the focus with its whole text selected, and this press keeps it
            let view = self.view(index);
            let field = view.input.field_edit.as_ref().filter(|_| focused_id != clicked_id);
            let input = field.and_then(|field| view.solver().find_text_input(field.id));
            let keeps_selection = input.is_some_and(|input| {
                view.solver().elements()[input.index].a11y_flags & nak_abi::element::A11Y_SELECTS_ON_FOCUS != 0
            });
            let focus_id = self.find_press_focus(index, clicked_id);
            let view = self.view_mut(index);
            view.set_keyboard_focus(focus_id);
            // Arm push activation after flushing the departed field so the flush frame cannot spend the press's activation
            view.input.has_push_activation |= view.accepts_guest_input();
            // @INVARIANT The pointer press enters the queue after any field flush so POINTER_ACTION_DOWN stays paired with
            // clicked_id on drag handles
            self.send_pointer_button(index, MouseButton::Left, true);
            if self.find_value_control(index, clicked_id).is_some() {
                self.mode = Mode::Dragging(Drag::Value {
                    view_index: index,
                    id: clicked_id,
                });
                self.move_value(index, clicked_id);
                return;
            }
            if let Some(cursor) = drag_cursor {
                self.mode = Mode::Dragging(Drag::Guest {
                    view_index: index,
                    cursor,
                });
                return;
            }
            if presses_link || keeps_selection {
                return;
            }
            let pressed_unit = (!self.modifiers.shift_key()).then_some(unit);
            let (view, fonts) = self.view_with_fonts(index);
            if view.place_field_caret(pointer_x, pointer_y, pressed_unit, &mut fonts.metrics) {
                self.mode = Mode::Dragging(Drag::Field { view_index: index });
                return;
            }
        }
        self.select_text_to_pointer(view_index, unit, None);
    }

    // @INVARIANT Leaving an edited field renders a new frame and clears the solve again, so the pane solves with no field
    // in focus before the pressed field takes the focus and keeps the scroll it was drawn with
    fn focus_pressed_field(&mut self, index: usize, id: u64) {
        self.focus_field(index, 0);
        self.solve_view_hit_test(index);
        // The page that hides the placeholder of the pressed field solves before the caret is placed in it
        if self.move_field_focus(index, id) {
            self.solve_view_hit_test(index);
        }
        if self.view(index).input.field_edit.is_some() {
            self.release_held_keys();
        }
    }

    // A field that has the focus already selects all of its text again, as a focus by Tab does
    fn focus_label_target(&mut self, index: usize, id: u64) {
        let field = self.view_mut(index).input.field_edit.as_mut();
        match field.filter(|field| field.id == id) {
            Some(field) => field.edit.select_all(),
            None => self.focus_pressed_field(index, id),
        }
        let focus_id = self.find_press_focus(index, id);
        self.view_mut(index).set_keyboard_focus(focus_id);
    }

    fn capture_view(&mut self, index: usize) {
        self.blur_view(index);
        let hidden_pointer = [self.input.pointer_x, self.input.pointer_y];
        self.record_pointer_left();
        let opens_hint = !mem::replace(&mut self.has_shown_capture_hint, true);
        self.mode = Mode::Captured(Capture::new(index, hidden_pointer, opens_hint));
    }

    // A field keeps the focus `focus_field` gave it, so Space and Enter keep typing into it
    fn find_press_focus(&self, index: usize, clicked_id: u64) -> u64 {
        let view = self.view(index);
        let takes_focus = clicked_id != 0
            && (view.is_running() || view.find_pin_failure().is_some())
            && view.input.field_edit.is_none()
            && view.solver().find_focusable_index(clicked_id).is_some();
        if takes_focus { clicked_id } else { 0 }
    }

    fn close_tab_under_pointer(&mut self, window_w: u32, window_h: u32) -> bool {
        let Some(index) = self.find_tab_by_id(self.find_shell_hot_id()) else {
            return false;
        };
        let close_id = item_id(TAB_CLOSE_ID_NAME, self.tabs[index].serial);
        self.apply_shell_action(close_id, window_w, window_h);
        self.input.pending_shell_change = true;
        true
    }

    fn start_autoscroll(&mut self) -> bool {
        let Some(index) = self.find_pointer_view(self.find_shell_hot_id()) else {
            return false;
        };
        let is_free = matches!(self.mode, Mode::Idle | Mode::EditingAddress { .. });
        let [pointer_x, pointer_y] = [self.input.pointer_x, self.input.pointer_y].map(i32::from);
        let view = self.view(index);
        // The middle press takes the innermost container with room on either axis, and moves it on every axis it has room on
        let has_room = |bar: &Scrollbar| view.calculate_max_scroll(*bar) > 0;
        let ids = view.collect_pointer_scroll_ids(pointer_x, pointer_y);
        let bars = (ids.into_iter())
            .map(|id| [HORIZONTAL, VERTICAL].map(|axis| Some(Scrollbar { id, axis }).filter(has_room)))
            .find(|bars| bars.iter().any(Option::is_some));
        let Some(bars) = bars.filter(|_| is_free) else {
            return false;
        };
        self.mode = Mode::Dragging(Drag::Autoscroll {
            view_index: index,
            bars,
            origin: [self.input.pointer_x, self.input.pointer_y],
            moved_past_deadzone: false,
        });
        let scrolls = &mut self.view_mut(index).input.scrolls;
        for bar in bars.into_iter().flatten() {
            scrolls.finish_glide(bar);
        }
        true
    }

    fn end_autoscroll(&mut self) -> bool {
        let is_autoscroll = matches!(self.mode, Mode::Dragging(Drag::Autoscroll { .. }));
        if is_autoscroll {
            self.mode = Mode::Idle;
        }
        is_autoscroll
    }

    // The autoscroll ends once its container leaves the frame or has no room left on the axes it moves
    fn end_lost_autoscroll(&mut self) {
        if let Mode::Dragging(Drag::Autoscroll { view_index, bars, .. }) = self.mode
            && !self
                .tab()
                .views
                .get(view_index)
                .is_some_and(|view| (bars.into_iter().flatten()).any(|bar| view.calculate_max_scroll(bar) > 0))
        {
            self.mode = Mode::Idle;
        }
    }

    fn end_stopped_drag(&mut self) {
        let view_index = match self.mode {
            Mode::Dragging(
                Drag::Scrollbar { view_index, .. }
                | Drag::ScrollbarTrack { view_index, .. }
                | Drag::Text {
                    view_index: Some(view_index),
                    ..
                }
                | Drag::Field { view_index }
                | Drag::Guest { view_index, .. }
                | Drag::Value { view_index, .. }
                | Drag::Autoscroll { view_index, .. },
            ) => view_index,
            _ => return,
        };
        if self.tab().views.get(view_index).is_some_and(View::is_stopped) {
            self.mode = Mode::Idle;
        }
    }

    fn end_drag(&mut self) -> bool {
        match &mut self.mode {
            Mode::Dragging(drag) => {
                let is_value_drag = matches!(drag, Drag::Value { .. });
                self.mode = Mode::Idle;
                // A drag on a zoom slider that ends without a release leaves the zoom as it was
                if self.settings.dragged_zoom.take().is_some() {
                    self.build_pages();
                }
                if is_value_drag {
                    self.settle_theme_draft(StepSource::Single);
                }
                true
            }
            Mode::EditingAddress { is_dragging, .. } => mem::take(is_dragging),
            _ => false,
        }
    }

    // @INVARIANT A render between a press and a move can take the slider out of the frame or give its id to another
    // element, so each of the two reads the block again and a box without it gets no value
    fn find_value_control(&self, view_index: usize, id: u64) -> Option<usize> {
        let solver = self.view(view_index).solver();
        let index = solver.find_focusable_index(id)?;
        (solver.find_slider_block(index).is_some() || solver.find_color_block(index).is_some()).then_some(index)
    }

    // The Settings page shows the zoom step of a drag and applies it at the release, since a zoom moves the track
    fn move_value(&mut self, view_index: usize, id: u64) -> bool {
        self.solve_view_hit_test(view_index);
        let solver = self.view(view_index).solver();
        let Some(index) = solver.find_focusable_index(id) else {
            return false;
        };
        if let Some(block) = solver.find_color_block(index) {
            let pointer = [self.input.pointer_x, self.input.pointer_y].map(i32::from);
            let place = solver.calculate_field_permille(index, pointer);
            let picker = self.find_picker_color(view_index, id, block);
            return self.set_color_place(view_index, picker, place);
        }
        if solver.find_slider_block(index).is_none() {
            return false;
        }
        let permille = solver.calculate_slider_permille(index, self.input.pointer_x.into());
        if !self.view(view_index).is_settings_page() {
            return self.send_value(view_index, id, permille.into());
        }
        let dragged = find_zoom_at_permille(id, permille);
        if dragged.is_none() || dragged == self.settings.dragged_zoom {
            return false;
        }
        self.settings.dragged_zoom = dragged;
        self.build_pages();
        true
    }

    // @INVARIANT The block of the last frame is older than a value that waits for the app, so a part starts from the
    // waiting value of its picker when one waits
    fn find_picker_color(&self, view_index: usize, element_id: u64, [block_rgba, part]: [u32; 2]) -> PickerColor {
        let id = element_id.wrapping_sub(part.into());
        let input = &self.view(view_index).input;
        let rgba = input.queue.find_value(id).unwrap_or(block_rgba);
        PickerColor {
            id,
            part,
            rgba,
            shown: resolve_hsv(&input.color_memory, id, rgba),
        }
    }

    // @INVARIANT A place that leaves the bytes of the color, a hue over black, sends no event and still draws the
    // frame again. A place that leaves the hue, the saturation and the value writes no record and sends no event,
    // since the bytes they give can differ by a step from the bytes of a typed color
    fn set_color_place(&mut self, view_index: usize, picker: PickerColor, [across, down]: [u16; 2]) -> bool {
        let PickerColor { id, part, rgba, shown } = picker;
        let mut color = shown;
        let changed = match part {
            COLOR_FIELD_SQUARE | COLOR_FIELD_HUE => {
                if part == COLOR_FIELD_HUE {
                    color.hue = to_hue(across);
                } else {
                    [color.saturation, color.value] = [across, MAX_PERMILLE.saturating_sub(down)];
                }
                if color == shown {
                    return false;
                }
                self.view_mut(view_index).keep_color_memory(ColorMemory {
                    id,
                    hue: color.hue,
                    saturation: color.saturation,
                });
                color.to_rgba() & !0xFF | rgba & 0xFF
            }
            _ => rgba & !0xFF | ((u32::from(across.min(MAX_PERMILLE)) * 255 + 500) / 1000),
        };
        // A page has no event queue, so the color of the picker of the Themes page goes into the theme under edit
        if changed != rgba && self.view(view_index).is_themes_page() {
            self.settings.set_draft_color(changed);
            self.build_pages();
        } else if changed != rgba {
            self.send_value(view_index, id, changed);
        }
        changed != rgba || color != shown
    }

    fn step_color(
        &mut self,
        view_index: usize,
        element_id: u64,
        block: [u32; 2],
        logical_key: &Key,
        is_repeat: bool,
    ) -> Option<bool> {
        let steps = find_color_step(block[1], logical_key)?;
        let picker = self.find_picker_color(view_index, element_id, block);
        let place = find_place(picker.shown, picker.rgba, picker.part);
        let place = [0, 1].map(|axis| place[axis].saturating_add_signed(steps[axis]).min(MAX_PERMILLE));
        let has_moved = self.set_color_place(view_index, picker, place);
        // A held key is one step of the history of the Themes page, as a drag is
        self.settle_theme_draft(match is_repeat {
            true => StepSource::KeyRepeat(element_id),
            false => StepSource::Key(element_id),
        });
        Some(has_moved)
    }

    fn apply_dragged_zoom(&mut self) -> bool {
        let Mode::Dragging(Drag::Value { view_index, .. }) = self.mode else {
            return false;
        };
        let is_settings_page = self.tab().views.get(view_index).is_some_and(View::is_settings_page);
        let Some(action) = self.settings.dragged_zoom.take().filter(|_| is_settings_page) else {
            return false;
        };
        self.mode = Mode::Idle;
        if is_selected_setting(action, &self.settings.values) {
            self.build_pages();
        } else {
            self.settings.apply_action(action);
            self.rebuild_from_settings();
        }
        true
    }

    fn apply_zoom_slider_key(&mut self, id: u64, permille: u16) -> bool {
        let action = find_zoom_at_permille(id, permille);
        let Some(action) = action.filter(|&action| !is_selected_setting(action, &self.settings.values)) else {
            return false;
        };
        self.settings.apply_action(action);
        self.rebuild_from_settings();
        true
    }

    fn release_pressed_ids(&mut self) -> bool {
        let mut was_pressed = mem::take(&mut self.input.pressed_shell_id) != 0;
        for view in self.tabs.iter_mut().flat_map(|tab| &mut tab.views) {
            was_pressed |= mem::take(&mut view.input.pressed_id) != 0;
        }
        was_pressed
    }

    fn release_right_pressed_ids(&mut self) -> bool {
        let mut was_pressed = false;
        for view in self.tabs.iter_mut().flat_map(|tab| &mut tab.views) {
            was_pressed |= mem::take(&mut view.input.queue.right_click.right_pressed_id) != 0;
        }
        was_pressed
    }

    // A close by the Host queues no event, so the frame that tells the guest runs as a click without an id
    fn close_context_menu_by_host(&mut self, index: usize) -> bool {
        let view = self.view_mut(index);
        let was_open = view.close_context_menu();
        if was_open {
            view.input.pending_click.get_or_insert(0);
        }
        was_open
    }

    fn press_right_button(&mut self, index: usize) -> bool {
        let view_rect = self.calculate_view_rects()[index];
        let pointer = [self.input.pointer_x, self.input.pointer_y].map(i32::from);
        self.close_context_menu_by_host(index);
        let is_shifted = self.modifiers.shift_key();
        let view = self.view(index);
        let start = (view.solver().find_right_click_start(pointer[0], pointer[1]))
            .filter(|_| !is_shifted && view.accepts_guest_input());
        let id = start.map_or(0, |start| view.solver().find_right_click_id(start));
        if id == 0 {
            self.open_nak_menu(index, pointer, MenuOpening::Press);
        } else {
            let point = [pointer[0] - view_rect.min_x, pointer[1] - view_rect.min_y];
            self.view_mut(index).open_context_menu(id, point, true);
        }
        if !is_shifted {
            self.send_pointer_button(index, MouseButton::Right, true);
        }
        true
    }

    fn press_context_menu_key(&mut self) -> bool {
        let index = self.tab().active_view;
        self.wait_for_job_out(index);
        self.solve_view_hit_test(index);
        let view_rect = self.calculate_view_rects()[index];
        let view = self.view(index);
        let solver = view.solver();
        let focus_id = view.focused_id();
        let focus = (focus_id != 0).then(|| solver.find_focusable_index(focus_id)).flatten();
        let has_field = view.input.field_edit.is_some();
        let caret = solver.caret_rect().filter(|_| has_field);
        let shown = focus
            .map(|focus| {
                let clip = solver.node_clip(focus);
                let caret = caret
                    .map(|caret| caret.intersect(clip))
                    .filter(|caret| !caret.is_empty());
                (focus, caret.unwrap_or(clip))
            })
            .filter(|(_, clip)| !clip.is_empty());
        let at = shown.map_or([view_rect.min_x, view_rect.min_y], |(_, clip)| [clip.min_x, clip.max_y]);
        let id = shown.map_or(0, |(focus, _)| solver.find_right_click_id(focus));
        self.close_context_menu_by_host(index);
        if id == 0 {
            self.open_nak_menu(index, at, MenuOpening::Key);
        } else {
            let point = [at[0] - view_rect.min_x, at[1] - view_rect.min_y];
            self.view_mut(index).open_context_menu(id, point, false);
        }
        true
    }

    // A press targets the field under it, which takes the focus, or else the page, so a field focused before keeps the
    // focus. The point is in the device pixels of the window.
    fn open_nak_menu(&mut self, index: usize, at: [i32; 2], opening: MenuOpening) {
        let view = self.view(index);
        let (field, link) = match opening {
            _ if view.is_stopped() => (0, None),
            MenuOpening::Press => {
                let solver = view.solver();
                let field = (solver.find_hot_index(at[0], at[1]))
                    .map(|hot| solver.elements()[hot].id)
                    .filter(|&id| id != 0 && solver.find_text_input(id).is_some())
                    .unwrap_or(0);
                let link = self.find_link_press(index, MouseButton::Right);
                (field, link.map(|press| self.resolve_link(index, &press.target)))
            }
            MenuOpening::Key => (view.input.field_edit.as_ref().map_or(0, |field| field.id), None),
        };
        if field != 0 {
            self.focus_field(index, field);
        }
        let items = self.collect_page_items(index, field, link.as_ref());
        let view_serial = self.view(index).serial();
        self.open_context_menu(
            MenuPlace::Page {
                view_serial,
                field,
                link,
            },
            items,
            at,
        );
    }

    fn open_tab_menu(&mut self, tab: usize) {
        let items = self.collect_tab_items(tab);
        let place = MenuPlace::Tab(self.tabs[tab].serial);
        self.open_popover = Some(ShellPopover::Context(ContextMenu { place, items }));
        self.input.pending_shell_change = true;
    }

    // A press on the bar of another View or on a bar out of its edit starts the edit with the whole address selected, as
    // a left press does, and a bar in its edit keeps its selection
    fn open_address_menu(&mut self, index: usize) {
        if index != self.tab().active_view || self.address_edit().is_none() {
            self.activate_view(index);
            self.focus_address();
        }
        let items = self
            .address_edit()
            .map(|edit| collect_edit_items(edit, true))
            .unwrap_or_default();
        let at = [self.input.pointer_x, self.input.pointer_y].map(i32::from);
        self.open_context_menu(MenuPlace::Address, items, at);
    }

    // The point is in the device pixels of the window
    fn open_context_menu(&mut self, place: MenuPlace, items: Vec<MenuEntry>, point: [i32; 2]) {
        self.shell_solver.set_context_menu_point(Some(point));
        self.open_popover = Some(ShellPopover::Context(ContextMenu { place, items }));
        self.input.pending_shell_change = true;
    }

    fn close_nak_menu_if(&mut self, is_target: impl Fn(&MenuPlace) -> bool) {
        if let Some(ShellPopover::Context(menu)) = &self.open_popover
            && is_target(&menu.place)
        {
            self.close_popover();
        }
    }

    fn close_page_menu(&mut self, index: usize) {
        let serial = self.view(index).serial();
        self.close_nak_menu_if(|place| matches!(place, MenuPlace::Page { view_serial, .. } if *view_serial == serial));
    }

    fn collect_tab_items(&self, tab: usize) -> Vec<MenuEntry> {
        let count = self.tabs.len();
        let with_keys = |entry: MenuEntry, action| MenuEntry {
            shortcut: find_shortcut_label(action).unwrap_or_default(),
            ..entry
        };
        vec![
            with_keys(MenuEntry::new(ITEM_NEW_TAB, "New tab", true), ShellAction::NewTab),
            MenuEntry::new(ITEM_RELOAD_TAB, "Reload", true),
            MENU_LINE,
            with_keys(MenuEntry::new(ITEM_CLOSE_TAB, "Close", true), ShellAction::CloseTab),
            MenuEntry::new(ITEM_CLOSE_OTHERS, "Close others", count > 1),
            MenuEntry::new(ITEM_CLOSE_LEFT, "Close left", tab > 0),
            MenuEntry::new(ITEM_CLOSE_RIGHT, "Close right", tab + 1 < count),
        ]
    }

    fn collect_page_items(
        &self,
        index: usize,
        field: u64,
        link: Option<&Result<ResolvedTarget, String>>,
    ) -> Vec<MenuEntry> {
        let view = self.view(index);
        let is_running = !view.is_stopped();
        let edit = (view.input.field_edit.as_ref())
            .filter(|edit| field != 0 && edit.id == field)
            .map(|field| &field.edit);
        let mut items = edit.map(|edit| collect_edit_items(edit, false)).unwrap_or_default();
        if is_running && edit.is_none() && self.collect_page_selection(index).is_some() {
            items.push(MenuEntry::new(ITEM_COPY, "Copy", true));
        }
        if let Some(target) = link.filter(|_| is_running) {
            let resolved = target.as_ref().ok();
            let has_room = self.tab().views.len() < MAX_VIEWS && !self.is_app_mode;
            let opens_tab = matches!(resolved, Some(ResolvedTarget::External(_))) || !self.is_app_mode;
            if !items.is_empty() {
                items.push(MENU_LINE);
            }
            items.extend([
                MenuEntry::new(ITEM_OPEN_LINK_TAB, "Open in new tab", resolved.is_some() && opens_tab),
                MenuEntry::new(ITEM_OPEN_LINK_VIEW, "Open in new view", resolved.is_some() && has_room),
                MenuEntry::new(ITEM_COPY_LINK, "Copy link", resolved.is_some()),
            ]);
        }
        if !items.is_empty() {
            items.push(MENU_LINE);
        }
        items.extend([
            MenuEntry::new(ITEM_BACK, "Back", view.can_step(-1)),
            MenuEntry::new(ITEM_FORWARD, "Forward", view.can_step(1)),
            MenuEntry::new(ITEM_RELOAD, "Reload", true),
        ]);
        let selects_page = is_running && edit.is_none();
        let shows_key = is_running && view.shown_key().is_some();
        let has_app_theme = self.settings.values.app_theme != AppTheme::Off;
        let app = view.calculate_app_color_id().filter(|_| is_running && has_app_theme);
        if selects_page || shows_key || app.is_some() {
            items.push(MENU_LINE);
        }
        if selects_page {
            items.push(MenuEntry::new(ITEM_SELECT_ALL, "Select all", true));
        }
        if shows_key {
            items.push(MenuEntry::new(ITEM_ORIGIN_KEY, "Origin & key...", !self.is_app_mode));
        }
        if let Some(app) = app {
            let label = if self.settings.keeps_app_colors(&app) {
                "Use the theme for apps"
            } else {
                "Keep the colors of this app"
            };
            items.push(MenuEntry::new(ITEM_APP_COLORS, label, true));
        }
        items
    }

    fn collect_page_selection(&self, index: usize) -> Option<String> {
        let view = self.view(index);
        view.solver().collect_selected_text(view.input.selection?)
    }

    fn resolve_link(&self, index: usize, target: &Result<String, TargetError>) -> Result<ResolvedTarget, String> {
        let base = self.view(index).find_link_base();
        let base = base.as_ref().map(|(address, slug)| (&**address, *slug));
        match target {
            Err(reason) => Err(format!("the link was not followed, {reason}")),
            Ok(text) => resolve_target(base, text),
        }
    }

    // The menu closes before its item acts, so the action checks its rule again
    fn apply_menu_item(&mut self, id: u64, window_w: u32, window_h: u32) -> bool {
        let is_item = matches!(&self.open_popover, Some(ShellPopover::Context(menu))
            if menu.items.iter().any(|entry| entry.id == id));
        let Some(ShellPopover::Context(menu)) = self.open_popover.take_if(|_| is_item) else {
            return false;
        };
        self.shell_solver.set_context_menu_point(None);
        self.input.pending_shell_change = true;
        match menu.place {
            MenuPlace::Tab(serial) => {
                if let Some(tab) = self.tabs.iter().position(|tab| tab.serial == serial) {
                    self.apply_tab_item(id, tab, window_w, window_h);
                }
            }
            MenuPlace::Page {
                view_serial,
                field,
                link,
            } => {
                if let Some(index) = self.tab().views.iter().position(|view| view.serial() == view_serial) {
                    self.apply_page_item(id, index, field, link, [window_w, window_h]);
                }
            }
            MenuPlace::Address => self.apply_text_item(id, window_w, window_h),
        }
        true
    }

    fn apply_tab_item(&mut self, id: u64, tab: usize, window_w: u32, window_h: u32) {
        match id {
            ITEM_NEW_TAB => self.open_home_tab(tab + 1, window_w, window_h),
            ITEM_RELOAD_TAB => self.reload_tab(tab, window_w, window_h),
            ITEM_CLOSE_TAB => self.close_tab_at(tab),
            ITEM_CLOSE_OTHERS => self.close_tabs_beside(|at| at != tab),
            ITEM_CLOSE_LEFT => self.close_tabs_beside(|at| at < tab),
            ITEM_CLOSE_RIGHT => self.close_tabs_beside(|at| at > tab),
            _ => {}
        }
        self.send_pending_opening_frames(window_w, window_h);
    }

    // The text items act on the field of the press while it keeps the focus in its View
    fn apply_page_item(
        &mut self,
        id: u64,
        index: usize,
        field: u64,
        link: Option<Result<ResolvedTarget, String>>,
        [window_w, window_h]: [u32; 2],
    ) {
        let view = self.view(index);
        let has_field_focus = index == self.tab().active_view
            && self.address_edit().is_none()
            && (view.input.field_edit.as_ref()).is_some_and(|edit| field != 0 && edit.id == field);
        match id {
            ITEM_OPEN_LINK_TAB | ITEM_OPEN_LINK_VIEW => {
                let opening = if id == ITEM_OPEN_LINK_TAB {
                    LinkOpening::BackgroundTab
                } else {
                    LinkOpening::NewView
                };
                if let Some(resolved) = link {
                    self.follow_resolved_link(index, resolved, opening, window_w, window_h);
                }
            }
            ITEM_COPY_LINK => {
                if let Some(Ok(target)) = link {
                    write_clipboard(&AddressParts::from_target(&target).format_whole());
                }
            }
            ITEM_BACK => self.navigate(index, Navigation::Back, window_w, window_h),
            ITEM_FORWARD => self.navigate(index, Navigation::Forward, window_w, window_h),
            ITEM_RELOAD => self.reload_view(index, window_w, window_h),
            ITEM_ORIGIN_KEY => self.open_key_popover(index),
            ITEM_APP_COLORS => {
                if let Some(app) = view.calculate_app_color_id() {
                    let name = view.format_app_name().into_owned();
                    self.settings.toggle_app_colors(&app, &name);
                    self.rebuild_from_settings();
                }
            }
            ITEM_COPY if field == 0 => {
                if let Some(text) = self.collect_page_selection(index) {
                    write_clipboard(&text);
                }
            }
            ITEM_SELECT_ALL if field == 0 => self.select_page_text(index),
            _ if has_field_focus => self.apply_text_item(id, window_w, window_h),
            _ => {}
        }
    }

    fn apply_text_item(&mut self, id: u64, window_w: u32, window_h: u32) {
        match id {
            ITEM_UNDO => _ = self.edit_focused_text(TextEdit::undo),
            ITEM_REDO => _ = self.edit_focused_text(TextEdit::redo),
            ITEM_CUT => _ = self.edit_focused_text(cut_selection),
            ITEM_COPY => self.copy_selected_text(),
            ITEM_PASTE => _ = self.edit_focused_text(paste_clipboard),
            ITEM_PASTE_AND_GO => {
                if self.edit_focused_text(paste_clipboard) {
                    self.open_address(window_w, window_h);
                }
            }
            ITEM_SELECT_ALL => self.select_all_text(),
            _ => {}
        }
    }

    // Closing from the right end lets `close_tab_at` leave the pressed tab active when the active tab closes
    fn close_tabs_beside(&mut self, closes: impl Fn(usize) -> bool) {
        for at in (0..self.tabs.len()).rev().filter(|&at| closes(at)) {
            self.close_tab_at(at);
        }
    }

    // A background tab reloads its Views without resetting the active tab's pointer, address edit or open error
    fn reload_tab(&mut self, tab: usize, window_w: u32, window_h: u32) {
        if tab == self.active {
            for index in 0..self.tab().views.len() {
                self.reload_view(index, window_w, window_h);
            }
            return;
        }
        let (net, pins) = (&self.net, &mut self.pins);
        let tab = &mut self.tabs[tab];
        tab.open_error = None;
        let mut is_replaced = false;
        for view in &mut tab.views {
            view.input.tooltips.clear();
            is_replaced |= view.reload(net, pins);
        }
        if is_replaced {
            self.update_visibility();
        }
    }

    fn apply_context_menu_key(&mut self, logical_key: &Key, repeat: bool) -> Option<bool> {
        let modifiers = self.modifiers;
        let has_other_modifier = modifiers.control_key() || modifiers.alt_key() || modifiers.super_key();
        let is_key = match logical_key {
            Key::Named(NamedKey::ContextMenu) => true,
            Key::Named(NamedKey::F10) => modifiers.shift_key(),
            _ => false,
        };
        if !is_key || has_other_modifier || self.address_edit().is_some() {
            return None;
        }
        if repeat || self.open_popover.is_some() {
            return Some(false);
        }
        self.active_view()
            .accepts_guest_input()
            .then(|| self.press_context_menu_key())
    }

    fn dismiss_on_press(&mut self, shell_clicked_id: u64) -> bool {
        let is_on_popover = self.is_press_on_popover(shell_clicked_id);
        let closed_popover = !is_on_popover && self.close_popover();
        let is_on_menu = is_on_popover && matches!(self.open_popover, Some(ShellPopover::Context(_)));
        // @INVARIANT A press on a tab, on the new tab button or on Settings of the refusal leaves the typed address open, so
        // the tab switch can keep it in its tab
        let closed_edit = !is_on_menu
            && ![DISMISS_OPEN_ERROR, NEW_TAB, OPEN_SEARCH_SETTINGS].contains(&shell_clicked_id)
            && !self.is_active_address(shell_clicked_id)
            && self.find_tab_by_id(shell_clicked_id).is_none()
            && self.blur_address_edit();
        closed_popover || closed_edit
    }

    fn activate_view(&mut self, index: usize) {
        if index != self.tab().active_view {
            self.blur_address_edit();
            let previous = mem::replace(&mut self.tab_mut().active_view, index);
            self.blur_view(previous);
            self.close_context_menu_by_host(previous);
            self.release_held_keys();
        }
    }

    fn move_divider(&mut self, divider: u64) -> bool {
        let body = self.body_rect;
        let pointer = [self.input.pointer_x, self.input.pointer_y].map(i32::from);
        let scale_permille = self.scale_permille();
        let tab = self.tab_mut();
        if divider == DIVIDER_CROSS {
            let moved_x = tab.move_divider(0, body, pointer, scale_permille);
            return tab.move_divider(1, body, pointer, scale_permille) || moved_x;
        }
        DIVIDERS
            .iter()
            .position(|&id| id == divider)
            .is_some_and(|slot| tab.move_divider(slot, body, pointer, scale_permille))
    }

    fn apply_divider_key(&mut self, key: PhysicalKey, is_repeat: bool, now: Instant) -> Option<bool> {
        let modifiers = self.modifiers;
        if !modifiers.alt_key() || !modifiers.shift_key() || modifiers.control_key() || self.is_app_mode {
            return None;
        }
        let direction = match key {
            PhysicalKey::Code(KeyCode::ArrowLeft | KeyCode::KeyA) => [-1, 0],
            PhysicalKey::Code(KeyCode::ArrowRight | KeyCode::KeyD) => [1, 0],
            PhysicalKey::Code(KeyCode::ArrowUp | KeyCode::KeyW) => [0, -1],
            PhysicalKey::Code(KeyCode::ArrowDown | KeyCode::KeyS) => [0, 1],
            PhysicalKey::Code(KeyCode::Digit0) => return Some(self.tab_mut().reset_dividers()),
            _ => return None,
        };
        let last = self.divider_stepped_at;
        if is_repeat && last.is_some_and(|last| now.duration_since(last) < RESIZE_REPEAT_INTERVAL) {
            return Some(false);
        }
        self.divider_stepped_at = Some(now);
        let body = self.body_rect;
        let scale_permille = self.scale_permille();
        Some(self.tab_mut().step_divider(body, direction, scale_permille))
    }

    fn start_scrollbar_drag(&mut self, view_index: usize, bar: Scrollbar, now: Instant) {
        let view = self.view(view_index);
        let (Some(thumb), Some(band)) = (view.calculate_scroll_thumb(bar), view.calculate_scroll_band(bar)) else {
            return;
        };
        let start_pointer = i32::from([self.input.pointer_x, self.input.pointer_y][bar.axis]);
        let pointer = start_pointer - band.span(bar.axis)[0];
        let is_on_thumb = (thumb.offset..thumb.offset + thumb.length).contains(&pointer);
        let steps_pages = self.settings.values.scroll.track_pages ^ self.modifiers.shift_key();
        self.view_mut(view_index).input.key_scroll_id = Some(bar.id);
        if !is_on_thumb && steps_pages {
            let has_stepped = self.step_scrollbar_track(view_index, bar, now);
            self.mode = Mode::Dragging(Drag::ScrollbarTrack {
                view_index,
                bar,
                next_step_at: has_stepped.then_some(now + TRACK_REPEAT_DELAY),
            });
        } else {
            let view = self.view_mut(view_index);
            view.input.scrolls.finish_glide(bar);
            let offset = view.input.scrolls.find_offset(bar.id)[bar.axis];
            if !is_on_thumb {
                let shift_px = pointer - thumb.offset - thumb.length / 2;
                view.drag_scroll_thumb(bar, offset, shift_px);
            }
            let start_offset = view.input.scrolls.find_offset(bar.id)[bar.axis];
            self.mode = Mode::Dragging(Drag::Scrollbar {
                view_index,
                bar,
                start_pointer,
                start_offset,
            });
        }
        self.activate_view(view_index);
    }

    fn step_scrollbar_track(&mut self, view_index: usize, bar: Scrollbar, now: Instant) -> bool {
        let pointer = i32::from([self.input.pointer_x, self.input.pointer_y][bar.axis]);
        let glides = self.settings.values.scroll.is_smooth;
        if glides {
            self.start_glide_clock(now);
        }
        let view = self.tab_mut().views.get_mut(view_index);
        view.is_some_and(|view| view.step_track_page(bar, pointer, glides))
    }

    fn advance_scrollbar_track(&mut self, now: Instant) -> bool {
        let Mode::Dragging(Drag::ScrollbarTrack {
            view_index,
            bar,
            next_step_at: Some(step_at),
        }) = self.mode
        else {
            return false;
        };
        if now < step_at {
            return false;
        }
        let has_stepped = self.step_scrollbar_track(view_index, bar, now);
        if let Mode::Dragging(Drag::ScrollbarTrack { next_step_at, .. }) = &mut self.mode {
            *next_step_at = has_stepped.then_some(now + TRACK_REPEAT_INTERVAL);
        }
        has_stepped
    }

    fn move_scroll_thumb(&mut self, view_index: usize, bar: Scrollbar, start_pointer: i32, start_offset: i32) -> bool {
        let shift_px = i32::from([self.input.pointer_x, self.input.pointer_y][bar.axis]) - start_pointer;
        let view = self.tab_mut().views.get_mut(view_index);
        view.is_some_and(|view| view.drag_scroll_thumb(bar, start_offset, shift_px))
    }

    fn open_tab(&mut self, opened: Result<View, String>, window_w: u32, window_h: u32) {
        self.open_tab_at(self.tabs.len(), opened, window_w, window_h);
    }

    fn insert_tab(&mut self, position: usize, view: View) {
        if position <= self.active {
            self.active += 1;
        }
        self.tabs.insert(position, Tab::new(self.next_serial, view));
        self.next_serial += 1;
    }

    fn open_home_tab(&mut self, position: usize, window_w: u32, window_h: u32) {
        self.open_tab_at(position, Ok(View::from_page(HostPage::Home)), window_w, window_h);
        self.focus_address();
    }

    fn open_tab_at(&mut self, position: usize, opened: Result<View, String>, window_w: u32, window_h: u32) {
        let view = match opened {
            Ok(view) => view,
            Err(message) => {
                self.tab_mut().open_error = Some(message.into());
                return;
            }
        };
        self.insert_tab(position, view);
        self.select_tab(position);
        let index = self.tab().active_view;
        self.send_view_opening_frame(index, window_w, window_h);
    }

    fn open_address(&mut self, window_w: u32, window_h: u32) {
        let Some(text) = self.address_edit().map(|edit| edit.text().to_owned()) else {
            return;
        };
        let index = self.tab().active_view;
        match self.resolve_bar_text(&text) {
            Ok(Some(typed)) => self.navigate(index, Navigation::Open(typed), window_w, window_h),
            Ok(None) => {}
            Err(error) => self.tab_mut().open_error = Some(error),
        }
    }

    /// The text the bar opened with on a View of a local file opens that file at its root, on a View of a document opens
    /// it again, and on a View of a folder opens the root of the app it runs, so a path the command line took and the
    /// rules of the bar refuse, a share or a name outside UTF-8, restarts its app.
    fn resolve_bar_text(&mut self, text: &str) -> Result<Option<TypedAddress>, OpenError> {
        let view = self.active_view();
        if text.trim() == view.format_address().trim() {
            let entry = view.to_entry();
            let restarted = match entry.address {
                ViewAddress::Guest(GuestAddress::File { path, .. }) => Some(GuestAddress::file(path)),
                ViewAddress::Guest(document @ GuestAddress::Document { .. }) => Some(document),
                ViewAddress::Guest(GuestAddress::Folder { folder, .. }) => {
                    let slug = entry.slug.unwrap_or_default();
                    GuestAddress::folder(folder).with_folder_route(&slug, ROOT_ROUTE)
                }
                _ => None,
            };
            if let Some(address) = restarted {
                return Ok(Some(ViewAddress::Guest(address).into()));
            }
        }
        Ok(match parse_bar_text(text)? {
            None => None,
            Some(BarTarget::Open(typed)) => Some(TypedAddress {
                address: make_absolute(typed.address)?,
                ..typed
            }),
            Some(BarTarget::Search(text)) => Some(self.build_search_address(&text)?),
        })
    }

    fn build_search_address(&mut self, text: &str) -> Result<TypedAddress, OpenError> {
        self.commit_search_draft();
        let engine = (self.settings.values.search_url.as_ref()).ok_or(OpenError::SearchEngineUnset)?;
        let remote = engine.with_search_query(text)?;
        Ok(ViewAddress::Guest(GuestAddress::Remote(remote)).into())
    }

    fn open_search(&mut self, index: usize, text: &str, window_w: u32, window_h: u32) {
        match self.build_search_address(text) {
            Ok(typed) => self.navigate(index, Navigation::Open(typed), window_w, window_h),
            Err(error) => self.tab_mut().open_error = Some(error),
        }
    }

    fn navigate(&mut self, index: usize, navigation: Navigation, window_w: u32, window_h: u32) {
        self.input.pending_shell_change = true;
        let view = self.view(index);
        let (address, write, keeps_same_app) = match navigation {
            Navigation::Open(typed) if names_same_entry(&typed.address, &view.to_entry().address) => {
                if !matches!(typed.address, ViewAddress::Guest(GuestAddress::Remote(_))) {
                    return self.reload_view(index, window_w, window_h);
                }
                (typed, HistoryWrite::Replace, false)
            }
            Navigation::Open(TypedAddress {
                address: ViewAddress::Guest(GuestAddress::Remote(remote)),
                ..
            }) if (view.find_running_guest().and_then(Guest::remote))
                .is_some_and(|running| running.is_same_document(&remote)) =>
            {
                self.tab_mut().open_error = None;
                let address = GuestAddress::Remote(remote);
                return self.change_view_route(index, address, HistoryWrite::Push);
            }
            Navigation::Open(typed) => (typed, HistoryWrite::Push, false),
            Navigation::Follow(address) => {
                return self.follow_link(index, address, window_w, window_h);
            }
            Navigation::Back | Navigation::Forward => {
                let delta = if navigation == Navigation::Back { -1 } else { 1 };
                let Some((step, entry)) = view.find_step(delta) else {
                    return;
                };
                let entry = entry.clone();
                if view.can_change_route(&entry)
                    && let ViewAddress::Guest(address) = entry.address
                {
                    self.change_view_route(index, address, HistoryWrite::Step(step));
                    return;
                }
                if let ViewAddress::Guest(address) = &entry.address
                    && !view.opens_locked_app(address, entry.slug.as_deref())
                {
                    return self.push_locked_line(index);
                }
                (entry.address.into(), HistoryWrite::Step(step), false)
            }
            Navigation::Leave if self.is_app_mode && !self.leaves_inside_locked_app(index) => {
                self.exit_requested = true;
                return;
            }
            Navigation::Leave => {
                let address = (view.history().peek_leave())
                    .map_or(ViewAddress::Page(HostPage::Home), |entry| entry.address.clone());
                (address.into(), HistoryWrite::Leave, false)
            }
            Navigation::ReplaceKeyless => {
                let Some((remote, _)) = view.find_pin_failure() else {
                    return;
                };
                let remote = remote.clone_without_key();
                (
                    ViewAddress::Guest(GuestAddress::Remote(remote)).into(),
                    HistoryWrite::Replace,
                    false,
                )
            }
        };
        self.load_address(index, address, write, keeps_same_app, window_w, window_h);
    }

    fn follow_link(&mut self, index: usize, address: GuestAddress, window_w: u32, window_h: u32) {
        let Some(guest) = self.view(index).find_running_guest() else {
            let address = ViewAddress::Guest(address).into();
            return self.load_address(index, address, HistoryWrite::Push, true, window_w, window_h);
        };
        let write = match (guest.address(), &address) {
            (current, target) if current == target => Some(HistoryWrite::Replace),
            (GuestAddress::Remote(current), GuestAddress::Remote(target)) if current.is_same_document(target) => {
                Some(HistoryWrite::Push)
            }
            (GuestAddress::File { path, .. }, GuestAddress::File { path: target, .. }) if path == target => {
                Some(HistoryWrite::Push)
            }
            (GuestAddress::Bundle { .. }, GuestAddress::Bundle { .. }) => Some(HistoryWrite::Push),
            (GuestAddress::Document { folder, .. }, GuestAddress::Document { folder: target, .. })
                if folder == target =>
            {
                Some(HistoryWrite::Push)
            }
            (GuestAddress::Folder { folder, .. }, GuestAddress::Folder { folder: target, route })
                if folder == target && opens_same_app(target, route, guest.slug()) =>
            {
                Some(HistoryWrite::Push)
            }
            _ => None,
        };
        let Some(write) = write else {
            let address = ViewAddress::Guest(address).into();
            return self.load_address(index, address, HistoryWrite::Push, true, window_w, window_h);
        };
        self.change_view_route(index, address, write);
    }

    fn find_link_press(&self, index: usize, button: MouseButton) -> Option<LinkPress> {
        let [pointer_x, pointer_y] = [self.input.pointer_x, self.input.pointer_y].map(i32::from);
        let solver = self.view(index).solver();
        let (hot, target) = solver.find_link_at(pointer_x, pointer_y)?;
        Some(LinkPress {
            view_index: index,
            id: solver.elements()[hot].id,
            target: target.map(str::to_owned),
            button,
        })
    }

    fn press_link(&mut self, button: MouseButton) -> bool {
        let Some(index) = self.find_pointer_view(self.find_shell_hot_id()) else {
            return false;
        };
        self.solve_view_hit_test(index);
        let [pointer_x, pointer_y] = [self.input.pointer_x, self.input.pointer_y].map(i32::from);
        let solver = self.view(index).solver();
        let hot_index = solver.find_hot_index(pointer_x, pointer_y);
        if !solver.find_press_dismissals(hot_index).delivers {
            return false;
        }
        self.input.pending_link = self.find_link_press(index, button);
        self.input.pending_link.is_some()
    }

    // @INVARIANT Only the release of the button of the press follows, over the same link with the same target, so a button
    // held from elsewhere and let go over a link does not open it
    fn release_link(&mut self, button: MouseButton, window_w: u32, window_h: u32) -> bool {
        let Some(press) = self.input.pending_link.take_if(|press| press.button == button) else {
            return false;
        };
        let index = press.view_index;
        if self.tab().views.get(index).is_none_or(View::is_stopped) {
            return true;
        }
        self.solve_view_hit_test(index);
        let is_over_press = self.find_link_press(index, button).as_ref() == Some(&press);
        if is_over_press {
            let opening = if button == MouseButton::Middle || self.modifiers.control_key() {
                LinkOpening::BackgroundTab
            } else {
                LinkOpening::Here
            };
            self.follow_link_target(index, press.target, opening, window_w, window_h);
        }
        true
    }

    // Ctrl+Enter opens the target in a background tab, as Ctrl+click does
    fn press_focused_link(&mut self, window_w: u32, window_h: u32) -> bool {
        let index = self.tab().active_view;
        if self.view(index).is_stopped() {
            return false;
        }
        self.solve_view_hit_test(index);
        let view = self.view(index);
        let solver = view.solver();
        let focus = view.input.keyboard_focus;
        let Some(target) = (solver.find_focusable_index(focus))
            .filter(|_| focus != 0)
            .and_then(|index| solver.find_link(index))
            .map(|target| target.map(str::to_owned))
        else {
            return false;
        };
        if focus != view.input.link_focus {
            let line = "Enter on a link that the page gave the focus to was not followed";
            self.view_mut(index).console_mut().push_host(line);
            return true;
        }
        let opening = if self.modifiers.control_key() {
            LinkOpening::BackgroundTab
        } else {
            LinkOpening::Here
        };
        self.follow_link_target(index, target, opening, window_w, window_h);
        true
    }

    fn is_link_focused(&self) -> bool {
        let view = self.active_view();
        let solver = view.solver();
        solver.find_focusable_role(view.input.keyboard_focus) == Some(ROLE_LINK)
    }

    fn follow_link_target(
        &mut self,
        index: usize,
        target: Result<String, TargetError>,
        opening: LinkOpening,
        window_w: u32,
        window_h: u32,
    ) {
        let resolved = self.resolve_link(index, &target);
        self.follow_resolved_link(index, resolved, opening, window_w, window_h);
    }

    fn follow_resolved_link(
        &mut self,
        index: usize,
        resolved: Result<ResolvedTarget, String>,
        opening: LinkOpening,
        window_w: u32,
        window_h: u32,
    ) {
        self.input.pending_shell_change = true;
        if self.is_app_mode
            && let Ok(ResolvedTarget::Nak(address)) = &resolved
            && (opening != LinkOpening::Here || !self.view(index).opens_locked_app(address, None))
        {
            return self.push_locked_line(index);
        }
        match resolved {
            Ok(ResolvedTarget::Nak(address)) => match opening {
                LinkOpening::Here => self.navigate(index, Navigation::Follow(address), window_w, window_h),
                LinkOpening::BackgroundTab => self.open_background_tab(address),
                LinkOpening::NewView => self.open_link_in_new_view(address, window_w, window_h),
            },
            // A middle click and Ctrl open an address of the web or of mail in its handler as a plain click does
            Ok(ResolvedTarget::External(url)) => {
                self.pending_external = Some(PendingExternal {
                    url,
                    view_serial: self.view(index).serial(),
                    is_asked: false,
                });
            }
            Err(line) => self.view_mut(index).console_mut().push_host(&line),
        }
    }

    fn open_link_in_new_view(&mut self, address: GuestAddress, window_w: u32, window_h: u32) {
        if self.tab().views.len() == MAX_VIEWS || self.is_app_mode {
            return;
        }
        let address = ViewAddress::Guest(address).into();
        match View::open_address(&address, &self.net, &mut self.pins) {
            Ok(view) => self.show_in_new_view(view, window_w, window_h),
            Err(message) => self.tab_mut().open_error = Some(message.into()),
        }
    }

    fn open_background_tab(&mut self, address: GuestAddress) {
        let address = ViewAddress::Guest(address).into();
        match View::open_address(&address, &self.net, &mut self.pins) {
            Ok(view) => {
                self.insert_tab(self.active + 1, view);
                self.update_visibility();
            }
            Err(message) => self.tab_mut().open_error = Some(message.into()),
        }
    }

    fn change_view_route(&mut self, index: usize, address: GuestAddress, write: HistoryWrite) {
        // Clear push activation before flushing field edits so a synchronous adopt cannot push ahead of a Back/Forward step
        self.view_mut(index).input.has_push_activation = false;
        self.flush_field_input(index);
        let net = &self.net;
        let view = &mut self.tabs[self.active].views[index];
        view.cancel_pending_load(net);
        view.dismiss_load_banner();
        let had_key = match view.guest().map(Guest::address) {
            Some(GuestAddress::Remote(remote)) => remote.key().is_some(),
            _ => false,
        };
        if let GuestAddress::Remote(remote) = &address
            && remote.key().is_some() != had_key
        {
            view.set_key_status(self.pins.read_key_status(remote));
        }
        view.change_route(address, write);
        self.close_address_edit();
        self.close_page_menu(index);
    }

    fn load_address(
        &mut self,
        index: usize,
        address: TypedAddress,
        write: HistoryWrite,
        keeps_same_app: bool,
        window_w: u32,
        window_h: u32,
    ) {
        let TypedAddress { address, typed_host } = address;
        let opened = match (address, write) {
            (ViewAddress::Guest(GuestAddress::Remote(remote)), _) => {
                let request = LoadRequest {
                    remote,
                    write,
                    keeps_same_app,
                    typed_host,
                };
                return self.start_view_load(index, request, window_w, window_h);
            }
            (ViewAddress::Guest(GuestAddress::File { path, route }), HistoryWrite::Step(_)) => {
                Ok(View::open_local_or_failure(&path, &route, &self.net))
            }
            (ViewAddress::Guest(GuestAddress::Document { folder, route }), HistoryWrite::Step(_)) => {
                Ok(View::open_document_or_failure(&folder, &route, &self.net))
            }
            (ViewAddress::Guest(GuestAddress::Folder { folder, route }), HistoryWrite::Step(_)) => {
                Ok(View::open_folder_or_failure(&folder, &route, &self.net))
            }
            (ViewAddress::Guest(GuestAddress::Bundle { route }), HistoryWrite::Step(_)) => {
                Ok(View::open_bundle_or_failure(&route, &self.net))
            }
            (address, _) => View::open_address(&address.into(), &self.net, &mut self.pins),
        };
        self.load_into_view(index, opened, write, window_w, window_h);
    }

    fn start_view_load(&mut self, index: usize, request: LoadRequest, window_w: u32, window_h: u32) {
        self.close_address_edit();
        self.tab_mut().open_error = None;
        let view = &mut self.tabs[self.active].views[index];
        if view.start_load(request, &self.net, &mut self.pins) {
            self.release_replaced_view(index);
            self.send_view_opening_frame(index, window_w, window_h);
        }
    }

    fn load_into_view(
        &mut self,
        index: usize,
        opened: Result<View, String>,
        write: HistoryWrite,
        window_w: u32,
        window_h: u32,
    ) {
        let view = match opened {
            Ok(view) => view,
            Err(message) => return self.tab_mut().open_error = Some(message.into()),
        };
        self.release_replaced_view(index);
        self.close_address_edit();
        let tab = &mut self.tabs[self.active];
        tab.views[index].cancel_loads(&self.net);
        tab.views[index].replace(view, write);
        tab.open_error = None;
        self.send_view_opening_frame(index, window_w, window_h);
    }

    // @SECURITY An open guest keeps the pin of its load for its calls, so a position moved by a later load or a trusted
    // key reaches it before its next call, and a server of the retired key cannot answer it
    fn move_call_positions(&mut self) {
        for position in self.pins.take_moved_positions() {
            for view in self.tabs.iter_mut().flat_map(|tab| tab.views.iter_mut()) {
                view.move_call_position(position);
            }
        }
    }

    fn apply_pin_failure_action(&mut self, index: usize, action: PinFailureAction, window_w: u32, window_h: u32) {
        self.input.pending_shell_change = true;
        let Some((remote, error)) = self.view(index).find_pin_failure() else {
            return;
        };
        let (remote, error) = (remote.clone(), error.clone());
        match action {
            PinFailureAction::Leave => self.navigate(index, Navigation::Leave, window_w, window_h),
            PinFailureAction::Reload => self.reload_view(index, window_w, window_h),
            // @SECURITY A shorter chain is a downgrade, which the page does not offer to trust
            PinFailureAction::TrustNewKey => {
                if let LoadError::PinMismatch {
                    source: KeySource::Server,
                    ..
                }
                | LoadError::KeyPositionConflict {
                    is_downgrade: false, ..
                } = error
                {
                    self.pins.trust_key(&remote, &error);
                    self.reload_view(index, window_w, window_h);
                }
            }
            PinFailureAction::OpenWithoutLinkKey => {
                if let LoadError::PinMismatch {
                    source: KeySource::Link,
                    ..
                } = error
                {
                    self.navigate(index, Navigation::ReplaceKeyless, window_w, window_h);
                }
            }
            PinFailureAction::StartNewStore => {
                if let LoadError::PinStore(PinStoreError::Damaged(_)) = error {
                    match self.pins.move_damaged_file_aside() {
                        Ok(()) => self.reload_view(index, window_w, window_h),
                        Err(message) => self.tab_mut().open_error = Some(message.into()),
                    }
                }
            }
        }
    }

    // The store of saved keys writes what it holds before a move, so a late write does not land in the old folder and
    // make a nak-data folder there again
    fn apply_settings_action(&mut self, index: usize, action: SettingsAction, window_w: u32, window_h: u32) {
        let needs_store_written_first = matches!(
            action,
            SettingsAction::MoveDataDir
                | SettingsAction::Install
                | SettingsAction::ChooseInstall
                | SettingsAction::ChoosePortable
        );
        // A check writes update.state into the folder it started with, and an install reads the choices of the click,
        // so the actions that change them wait for both
        let waits_for_updater = needs_store_written_first
            || matches!(
                action,
                SettingsAction::ToggleInstallShortcut
                    | SettingsAction::ToggleInstallRegisters
                    | SettingsAction::ToggleSavesBesideExe
                    | SettingsAction::TogglePortableRegisters
                    | SettingsAction::ReplaceInstalled
                    | SettingsAction::Uninstall
            );
        if waits_for_updater && self.updater.is_busy() {
            return;
        }
        if action == SettingsAction::CopyDraft {
            write_clipboard(&self.settings.format_draft());
        }
        let was_replacing = self.settings.is_replacing();
        let has_update_change = match action {
            SettingsAction::CheckForUpdates => Some(self.updater.check_now(read_unix_secs())),
            SettingsAction::InstallUpdate => Some(self.updater.install_update()),
            // A second press before the window closes does not start nak again
            SettingsAction::Restart => {
                self.exit_requested = self.exit_requested || self.updater.start_installed();
                Some(!self.exit_requested)
            }
            _ => None,
        };
        if let Some(has_changed) = has_update_change {
            if has_changed {
                self.show_update_status();
            }
            return;
        }
        if needs_store_written_first {
            self.pins = PinStore::new(None, Arc::clone(&self.wake));
        }
        // An install can wait up to 30 s for a scanner that holds the new exe, so it runs on the updater thread
        match self.settings.build_install_request(action) {
            Some(request) => {
                if self.updater.install_copy(request) {
                    self.pending_install = Some(action);
                }
            }
            None => self.settings.apply_action(action),
        }
        // A daily check turned on starts the check that is due at once, before the next focus of the window
        if action == SettingsAction::ToggleCheckUpdates {
            self.check_updates_if_due();
        }
        self.follow_data_dir();
        self.start_updates();
        self.show_update_status();
        if self.settings.is_replacing() != was_replacing {
            let focus_id = find_replace_focus(&self.settings);
            self.view_mut(index).set_keyboard_focus(focus_id);
        }
        if self.settings.held_data_dir.is_none()
            && let Some(remote) = self.held_address.take()
        {
            let address = ViewAddress::Guest(GuestAddress::Remote(remote)).into();
            self.load_address(index, address, HistoryWrite::Replace, false, window_w, window_h);
        }
    }

    // A new data folder gets a new store of saved keys, so the keys of the old folder do not reach it, and the crash
    // reports and update.state go to the new folder
    fn follow_data_dir(&mut self) {
        let data_dir = self.settings.data_dir.as_ref();
        self.updater.set_data_dir(data_dir, read_unix_secs());
        if data_dir.map(|data_dir| data_dir.path.as_path()) == self.pins.dir() {
            return;
        }
        self.pins = PinStore::new(data_dir.cloned(), Arc::clone(&self.wake));
        if let Some(data_dir) = data_dir {
            crash_report::set_crash_dir(data_dir.path.join(CRASHES_DIR_NAME));
        }
    }

    // Before the answers of the first start and of a held folder the window writes into the folder of the computer,
    // which a person who then picks Portable did not choose
    fn start_updates(&mut self) -> bool {
        if !self.has_presented || self.settings.first_run.is_some() || self.settings.held_data_dir.is_some() {
            return false;
        }
        self.updater
            .start(self.settings.values.checks_updates, read_unix_secs())
    }

    fn receive_updater_replies(&mut self) -> bool {
        let replies = self.updater.receive_replies(read_unix_secs());
        let finished = (replies.finished_install).and_then(|installed| Some((installed, self.pending_install.take()?)));
        let Some((installed, action)) = finished else {
            if replies.has_changed {
                self.show_update_status();
            }
            return replies.has_changed;
        };
        self.settings.finish_install(action, installed);
        self.follow_data_dir();
        self.start_updates();
        self.show_update_status();
        true
    }

    fn show_update_status(&mut self) {
        self.settings.update = self.updater.status().clone();
        self.rebuild_from_settings();
    }

    // @INVARIANT A change of the address bar setting moves the views and their bars, so the reveal of an old
    // bar is dropped and the shell solves again before the next frame looks for the view under the pointer
    fn rebuild_from_settings(&mut self) {
        self.apply_scales();
        self.build_pages_in_theme();
        self.push_environment(self.environment.clone());
        self.revealed_view = self.find_reveal_zone_view();
        self.input.pending_shell_change = true;
        #[cfg(feature = "e2e-test")]
        {
            self.press_replace_for_test();
            self.press_restart_for_test();
        }
    }

    // The end-to-end test reads the home page as it was built, so a banner or a button that the page leaves out fails it
    #[cfg(feature = "e2e-test")]
    fn press_replace_for_test(&mut self) {
        let action = SettingsAction::ReplaceInstalled;
        let home_pages = || (self.tabs.iter().flat_map(|tab| &tab.views)).filter(|view| view.is_home_page());
        let is_on_home = |text: &str| {
            home_pages().any(|view| {
                let solver = view.solver();
                (0..solver.elements().len()).any(|index| solver.element_text(index) == text)
            })
        };
        let banner = crate::pages::build_copy_banner(&self.settings.installation);
        let line = crate::update::e2e::CopyLine {
            has_banner: banner.is_some_and(|banner| is_on_home(&banner.text)),
            has_button: home_pages().any(|view| {
                (view.solver().elements().iter())
                    .any(|element| find_settings_action(element.id, &self.settings) == Some(action))
            }),
            is_replacing: self.pending_install == Some(action),
            error: self.settings.replace_error.as_deref().filter(|error| is_on_home(error)),
        };
        crate::update::e2e::write_copy_line(&line);
        // A click goes through apply_settings_action, which shows the page of the running job at once
        if line.has_button
            && !self.updater.is_busy()
            && crate::update::e2e::takes_auto_replace()
            && let Some(request) = self.settings.build_install_request(action)
            && self.updater.install_copy(request)
        {
            self.pending_install = Some(action);
            self.show_update_status();
        }
    }

    #[cfg(feature = "e2e-test")]
    fn press_restart_for_test(&mut self) {
        let mut elements = (self.tabs.iter().flat_map(|tab| &tab.views)).flat_map(|view| view.solver().elements());
        let has_button =
            elements.any(|element| find_settings_action(element.id, &self.settings) == Some(SettingsAction::Restart));
        if has_button && crate::update::e2e::takes_auto_restart() {
            self.apply_settings_action(0, SettingsAction::Restart, 0, 0);
        }
    }

    // Only a page shows the settings, so a catalog and the frame of an address are built again only in a new theme
    fn build_pages_in_theme(&mut self) {
        let theme = self.settings.theme();
        if !ptr::eq(theme, self.shell_solver.theme()) {
            self.shell_solver.set_theme(theme);
            self.cut_tooltip_solver.set_theme(theme);
            let views = self.tabs.iter_mut().flat_map(|tab| &mut tab.views);
            for view in views.filter(|view| !view.is_host_page()) {
                view.build_page(&self.settings);
            }
        }
        self.build_pages();
    }

    // Each guest derives ENV_DARK from its effective theme (app theme or nak theme) so OS dark mode does not override it.
    fn push_environment(&mut self, mut environment: HostEnvironment) -> bool {
        environment.env_flags &= !ENV_DARK;
        let is_new = environment != self.environment;
        self.environment = environment;
        let mut has_changed = is_new;
        for view in self.tabs.iter_mut().flat_map(|tab| &mut tab.views) {
            has_changed |= view.push_environment(&self.environment, &self.settings, is_new);
        }
        has_changed
    }

    fn build_pages(&mut self) {
        let settings = &self.settings;
        let views = self.tabs.iter_mut().flat_map(|tab| tab.views.iter_mut());
        for view in views.filter(|view| view.is_host_page()) {
            view.build_page(settings);
        }
    }

    fn apply_scales(&mut self) -> bool {
        let display = self.display_scale_permille;
        let values = &self.settings.values;
        let mut has_changed = false;
        for view in self.tabs.iter_mut().flat_map(|tab| &mut tab.views) {
            let to = calculate_view_scale(view, display, values.default_zoom_pct);
            has_changed |= view.scale_permille() != to;
            view.set_scale(to);
        }
        let from = self.scale_permille();
        let to = compose_scale(display, values.ui_zoom_pct);
        if to != from {
            let address = match &mut self.mode {
                Mode::EditingAddress { edit, .. } => Some(edit),
                _ => None,
            };
            let views = self.tabs.iter_mut().flat_map(|tab| &mut tab.views);
            let drafts = views.filter_map(|view| view.address_draft.as_mut());
            for edit in drafts.chain(address) {
                edit.rescale(from, to);
            }
            self.shell_solver.set_scale(to);
            self.cut_tooltip_solver.set_scale(to);
            has_changed = true;
        }
        if has_changed {
            self.end_drag();
            self.clicks = None;
            self.input.pending_shell_change = true;
        }
        has_changed
    }

    fn view_zoom_pct(&self, index: usize) -> u16 {
        let zoom_pct = self.view(index).zoom_pct();
        zoom_pct.unwrap_or(self.settings.values.default_zoom_pct)
    }

    fn zoom_view(&mut self, index: usize, zoom_pct: u16) -> bool {
        let shows_bar = !self.is_app_mode;
        let is_default = zoom_pct == self.settings.values.default_zoom_pct;
        let scale_permille = compose_scale(self.display_scale_permille, zoom_pct);
        let view = self.view_mut(index);
        let zoom_pct = (!is_default).then_some(zoom_pct);
        let was_bar_hidden = view.bar_reveal == BarReveal::None;
        let has_changed = view.zoom_pct() != zoom_pct;
        if shows_bar {
            view.bar_reveal = BarReveal::Pending;
        }
        view.set_zoom_pct(zoom_pct);
        view.set_scale(scale_permille);
        self.input.pending_shell_change = true;
        if !has_changed {
            return was_bar_hidden && shows_bar;
        }
        self.end_drag();
        self.clicks = None;
        true
    }

    // A zoom step shows the bar of its pane, which can come up under the pointer, so the wheel over that bar
    // keeps stepping the zoom of the pane
    fn find_wheel_zoom_view(&self, shell_hot_id: u64) -> Option<usize> {
        let over_page =
            (self.find_pointer_view(shell_hot_id)).or_else(|| self.find_stopped_view_under_pointer(shell_hot_id));
        if over_page.is_some() || self.open_popover.is_some() || matches!(self.mode, Mode::Dragging(_)) {
            return over_page;
        }
        let [pointer_x, pointer_y] = [self.input.pointer_x, self.input.pointer_y].map(i32::from);
        let index = (self.tab()).find_view_at(self.body_rect, pointer_x, pointer_y)?;
        self.is_pointer_in_bar(index).then_some(index)
    }

    fn zoom_by_wheel(&mut self, index: usize, delta: MouseScrollDelta) -> bool {
        let steps = match delta {
            MouseScrollDelta::LineDelta(_, lines) => f64::from(lines),
            MouseScrollDelta::PixelDelta(position) => {
                let step_px = to_device_px(ZOOM_WHEEL_STEP_PX.into(), self.display_scale_permille);
                position.y / f64::from(step_px)
            }
        };
        if steps * self.zoom_wheel_remainder < 0.0 {
            self.zoom_wheel_remainder = 0.0;
        }
        self.zoom_wheel_remainder += steps;
        let whole = self.zoom_wheel_remainder.trunc();
        self.zoom_wheel_remainder -= whole;
        if whole == 0.0 {
            return false;
        }
        let zoom_pct = calculate_zoom_step(self.view_zoom_pct(index), whole as i32);
        self.zoom_view(index, zoom_pct)
    }

    fn close_tab_at(&mut self, index: usize) {
        if self.tabs.len() == 1 {
            self.exit_requested = true;
            return;
        }
        self.leave_active_tab();
        for view in &self.tabs[index].views {
            view.cancel_loads(&self.net);
        }
        self.tabs.remove(index);
        if index < self.active {
            self.active -= 1;
        }
        self.active = self.active.min(self.tabs.len() - 1);
        self.enter_active_tab();
        self.devtools.inspected_element = None;
    }

    fn select_tab(&mut self, index: usize) {
        if index != self.active {
            self.leave_active_tab();
            self.active = index;
            self.enter_active_tab();
        }
    }

    // @INVARIANT A tab that hides takes its glides to their destinations, so a page never moves by itself when its tab comes back
    fn leave_active_tab(&mut self) {
        self.end_drag();
        self.apply_ime(&Ime::Disabled);
        self.release_guest_input();
        self.wheel_latch = None;
        // The shell keeps the trigger a press made quiet, as the tab under the pointer that switched the tabs
        self.shell_tooltips.silence();
        // A Themes page of another tab can move the pick, so a color field of this tab does not keep the focus on a row
        // that is no longer the picked one
        for index in 0..self.tab().views.len() {
            if self.view(index).is_themes_page() {
                self.focus_field(index, 0);
            }
        }
        for view in &mut self.tab_mut().views {
            view.finish_glides();
            view.input.tooltips.clear();
            view.close_context_menu();
            view.input.queue.right_click = Default::default();
        }
        if let Mode::EditingAddress { edit, .. } = mem::replace(&mut self.mode, Mode::Idle) {
            let tab = self.tab_mut();
            tab.has_address_focus = true;
            let index = tab.active_view;
            tab.views[index].address_draft = Some(edit);
        }
    }

    fn enter_active_tab(&mut self) {
        let index = self.tab().active_view;
        if mem::take(&mut self.tab_mut().has_address_focus)
            && let Some(edit) = self.view_mut(index).address_draft.take()
        {
            self.mode = Mode::EditingAddress {
                edit,
                is_dragging: false,
            };
        }
        self.revealed_view = self.find_reveal_zone_view();
        self.update_visibility();
    }

    fn find_tab_by_id(&self, shell_id: u64) -> Option<usize> {
        self.find_tab_index(TAB_CLOSE_ID_NAME, shell_id)
            .or_else(|| self.find_tab_index(TAB_ID_NAME, shell_id))
    }

    fn find_tab_index(&self, id_name: &str, clicked_id: u64) -> Option<usize> {
        let serial = item_index(clicked_id, id_name)?;
        self.tabs.iter().position(|tab| tab.serial == serial)
    }

    fn find_view_index(&self, id_name: &str, clicked_id: u64) -> Option<usize> {
        let index = item_index(clicked_id, id_name)? as usize;
        (index < self.tab().views.len()).then_some(index)
    }

    fn find_shortcut_id(&self, event: &KeyEvent, is_shortcut: bool) -> Option<u64> {
        let active_view = self.tab().active_view as u32;
        let Some(action) = find_shortcut_action(event, self.modifiers) else {
            return is_shortcut
                .then(|| find_zoom_shortcut_id(&event.logical_key, event.physical_key, active_view))
                .flatten();
        };
        self.find_action_id(action)
    }

    fn find_action_id(&self, action: ShellAction) -> Option<u64> {
        let active_view = self.tab().active_view as u32;
        if self.is_app_mode && !matches!(action, ShellAction::Back | ShellAction::Forward | ShellAction::DevTools) {
            return None;
        }
        if matches!(action, ShellAction::DevTools) && !self.allows_devtools {
            return None;
        }
        Some(match action {
            ShellAction::Back => item_id(BAR_BACK_ID_NAME, active_view),
            ShellAction::Forward => item_id(BAR_FORWARD_ID_NAME, active_view),
            ShellAction::Reload => item_id(BAR_RELOAD_ID_NAME, active_view),
            ShellAction::DevTools => DEVTOOLS,
            ShellAction::CycleTab { is_backward } => self.pick_cycled_tab_id(is_backward),
            ShellAction::OpenInNewTab => OPEN_IN_NEW_TAB,
            ShellAction::OpenInNewView => OPEN_IN_NEW_VIEW,
            ShellAction::Split => SPLIT,
            ShellAction::PreviousSplit => PREVIOUS_SPLIT,
            ShellAction::SelectView(index) => item_id(SELECT_VIEW_ID_NAME, index),
            ShellAction::NewView => NEW_VIEW,
            ShellAction::CycleView { is_backward } => self.pick_cycled_view_id(is_backward),
            ShellAction::NewTab => NEW_TAB_BESIDE,
            ShellAction::CloseTab => item_id(TAB_CLOSE_ID_NAME, self.tab().serial),
            ShellAction::CloseView => item_id(VIEW_CLOSE_ID_NAME, active_view),
            ShellAction::FocusAddress => item_id(ADDRESS_ID_NAME, active_view),
        })
    }

    fn pick_cycled_tab_id(&self, is_backward: bool) -> u64 {
        let count = self.tabs.len();
        let step = if is_backward { count - 1 } else { 1 };
        item_id(TAB_ID_NAME, self.tabs[(self.active + step) % count].serial)
    }

    fn pick_cycled_view_id(&self, is_backward: bool) -> u64 {
        let index = self.tab().pick_clockwise_view(is_backward);
        item_id(SELECT_VIEW_ID_NAME, index as u32)
    }

    fn focus_address(&mut self) {
        self.end_drag();
        self.blur_view(self.tab().active_view);
        self.release_held_keys();
        if let Some(edit) = self.address_edit_mut() {
            edit.select_all();
            return;
        }
        let index = self.tab().active_view;
        let draft = self.view_mut(index).address_draft.take();
        let mut edit = match &draft {
            Some(draft) => TextEdit::new(draft.text(), usize::MAX, false, false),
            None => TextEdit::new(&self.active_view().format_address(), usize::MAX, false, false),
        };
        if let Some(draft) = draft {
            edit.take_history(draft);
        }
        self.mode = Mode::EditingAddress {
            edit,
            is_dragging: false,
        };
    }

    fn close_address_edit(&mut self) -> bool {
        let is_editing = matches!(self.mode, Mode::EditingAddress { .. });
        if is_editing {
            self.mode = Mode::Idle;
            self.close_nak_menu_if(|place| matches!(place, MenuPlace::Address));
        }
        self.input.pending_shell_change |= is_editing;
        is_editing
    }

    fn blur_address_edit(&mut self) -> bool {
        let mut edit = match mem::replace(&mut self.mode, Mode::Idle) {
            Mode::EditingAddress { edit, .. } => edit,
            mode => {
                self.mode = mode;
                return false;
            }
        };
        edit.apply_ime(&Ime::Disabled);
        self.close_nak_menu_if(|place| matches!(place, MenuPlace::Address));
        let index = self.tab().active_view;
        let view = self.view_mut(index);
        if edit.text() != view.format_address() {
            view.address_draft = Some(edit);
        }
        self.input.pending_shell_change = true;
        true
    }

    // A pane that loses activation, the address bar or a selection of the shell leaves no text field and no control with
    // the focus behind
    fn blur_view(&mut self, index: usize) {
        self.focus_field(index, 0);
        self.view_mut(index).set_keyboard_focus(0);
    }

    fn release_guest_input(&mut self) -> bool {
        let released_keys = self.release_held_keys();
        self.cancel_pointer_buttons();
        released_keys
    }

    fn focus_field(&mut self, index: usize, id: u64) -> bool {
        let field = self.view(index).input.field_edit.as_ref();
        if field.map_or(0, |field| field.id) == id {
            return false;
        }
        self.flush_field_input(index);
        self.move_field_focus(index, id);
        if id != 0 {
            self.release_held_keys();
        }
        self.settle_search_draft();
        true
    }

    // @INVARIANT Every path that gives a field of a View the focus ends here, so the focus of a color field of the Themes
    // page picks its row in every View that shows that page. Returns whether the View holds a page of the Host
    fn move_field_focus(&mut self, index: usize, id: u64) -> bool {
        let has_new_draft_row =
            self.view(index).is_themes_page() && self.settings.focus_draft_field(find_draft_field(id));
        self.view_mut(index).focus_field(id);
        if has_new_draft_row {
            self.build_pages();
        }
        has_new_draft_row || self.rebuild_host_page(index)
    }

    // A page of the Host is built again with the field that has the focus now, so the placeholder of an empty field shows
    // only while the field does not have the focus. Returns whether the View holds such a page.
    fn rebuild_host_page(&mut self, index: usize) -> bool {
        let view = &mut self.tabs[self.active].views[index];
        let holds_host_page = view.holds_host_page();
        if holds_host_page {
            view.build_page(&self.settings);
        }
        holds_host_page
    }

    // @INVARIANT A blur or an Enter never lets a later key mix into input the guest has not seen, so any pending edit or
    // Enter flushes before a later key arrives (taking two renders when an edit and Enter share a turn)
    fn flush_field_input(&mut self, index: usize) {
        let has_pending_flags = |shell: &Self| {
            let field = shell.view(index).input.field_edit.as_ref();
            field.is_some_and(|field| field.pending_flags != 0)
        };
        if has_pending_flags(self) {
            self.wait_for_job_out(index);
        }
        if has_pending_flags(self) {
            let view_rect = self.calculate_view_rects()[index];
            self.render_view(index, view_rect, self.pointer_view == Some(index));
        }
    }

    fn edit_focused_text(&mut self, apply: impl FnOnce(&mut TextEdit) -> bool) -> bool {
        let now = Instant::now();
        if let Some(edit) = self.address_edit_mut() {
            edit.note_input_time(now);
            return apply(edit);
        }
        let index = self.tab().active_view;
        let view = self.view_mut(index);
        let holds_host_page = view.holds_host_page();
        let Some(field) = &mut view.input.field_edit else {
            return false;
        };
        field.edit.note_input_time(now);
        let is_handled = apply(&mut field.edit);
        if !field.edit.take_change() {
            return is_handled;
        }
        // A page of the Host holds its field text, so an edit reaches the page and a guest frame does not carry it
        if holds_host_page {
            let text = field.edit.text().to_owned();
            self.set_host_field(index, text);
        } else {
            field.pending_flags |= FRAME_INPUT_TEXT_EDITED;
        }
        is_handled
    }

    // The filter of a catalog takes every edit, the field of the search app keeps its text as a draft until the field
    // loses the focus or takes Enter, and a color field of the Themes page gives every text to the theme under edit
    fn set_host_field(&mut self, index: usize, text: String) {
        let view = self.view(index);
        if view.is_settings_page() {
            self.settings.search_draft = Some(SearchDraft { text, refusal: None });
            self.build_pages();
        } else if view.is_themes_page() {
            match view.input.field_edit.as_ref().map(|field| field.id) {
                Some(DRAFT_NAME) => self.settings.edit_draft_name(text),
                _ => self.settings.edit_draft_color(text),
            }
            if !self.follow_draft_theme() {
                self.build_pages();
            }
        } else {
            self.view_mut(index).set_catalog_filter(&text);
        }
    }

    // The draft is judged once its field lost the focus, and a refused draft goes once every settings page has closed
    fn settle_search_draft(&mut self) {
        if self.settings.search_draft.is_none() {
            return;
        }
        let view = self.active_view();
        let has_focus = view.is_settings_page()
            && (view.input.field_edit.as_ref()).is_some_and(|field| is_search_url_field(field.id));
        if has_focus {
            return;
        }
        self.commit_search_draft();
        if !(self.tabs.iter().flat_map(|tab| &tab.views)).any(View::is_settings_page) {
            self.settings.search_draft = None;
        }
    }

    // @INVARIANT A row shows a typed text, and the Replace dialog stays, only while a View shows the Themes page, so a
    // closed editor tab leaves neither behind
    fn follow_themes_page(&mut self) {
        if !self.has_themes_page()
            && let Some(draft) = &mut self.settings.theme_draft
        {
            draft.typed = None;
            draft.replacing = None;
        }
        self.follow_draft_theme();
    }

    fn has_themes_page(&self) -> bool {
        (self.tabs.iter().flat_map(|tab| &tab.views)).any(View::is_themes_page)
    }

    // The part of the preview or the row of a color under the pointer of the Themes page lights the rows or the parts
    // that share its colors. It runs once a frame on the solved Views, so a scroll, a key and a change of the tab move
    // the lit set as a pointer move does. Returns whether the lit set changed, the one case that builds the Themes
    // pages again
    fn follow_draft_highlight(&mut self, pointer_view: Option<usize>) -> bool {
        let [pointer_x, pointer_y] = [self.input.pointer_x, self.input.pointer_y].map(i32::from);
        let last = self.settings.draft_lit;
        let page = pointer_view
            .map(|index| self.view(index))
            .filter(|view| view.is_themes_page());
        let lit = page.and_then(|view| {
            let hover_ids = view.collect_hover_ids(pointer_x, pointer_y);
            hover_ids.into_iter().find_map(|id| find_draft_lit(id, last))
        });
        if lit == last {
            return false;
        }
        self.settings.draft_lit = lit;
        let views = self.tabs.iter_mut().flat_map(|tab| &mut tab.views);
        for view in views.filter(|view| view.is_themes_page()) {
            view.build_page(&self.settings);
        }
        // The pages solve again here, so a press before the next frame reads the boxes of the new page
        for index in 0..self.tab().views.len() {
            self.solve_view_hit_test(index);
        }
        true
    }

    // The whole window takes the colors of the theme under edit when an edit ends, a drag at its release
    fn settle_theme_draft(&mut self, source: StepSource) {
        let has_stored = self.settings.settle_draft(source);
        if !self.follow_draft_theme() && has_stored {
            self.build_pages();
        }
    }

    // @INVARIANT The whole window takes the theme under edit in nak mode while the active View of the active tab
    // shows the Themes page, so a press on a card of Settings in another tab or pane shows the picked theme
    fn follow_draft_theme(&mut self) -> bool {
        let is_editor_active = self.view(self.tab().active_view).is_themes_page();
        let has_new_theme = self.settings.follow_edited_theme(is_editor_active);
        if has_new_theme {
            self.rebuild_from_settings();
        }
        has_new_theme
    }

    fn apply_field_key(&mut self, key: &Key, is_shortcut: bool) -> bool {
        let index = self.tab().active_view;
        let holds_host_page = self.view(index).holds_host_page();
        let Some(field) = &mut self.view_mut(index).input.field_edit else {
            return false;
        };
        let is_multiline = field.edit.is_multiline();
        match key {
            Key::Named(NamedKey::Enter) if is_multiline && !is_shortcut => {
                return self.edit_focused_text(|edit| {
                    edit.insert("\n");
                    true
                });
            }
            Key::Named(NamedKey::ArrowUp) if is_multiline => {
                return self.move_field_caret(index, -1, None);
            }
            Key::Named(NamedKey::ArrowDown) if is_multiline => {
                return self.move_field_caret(index, 1, None);
            }
            Key::Named(NamedKey::Home) if is_multiline && !is_shortcut => {
                return self.move_field_caret(index, 0, Some(i32::MIN));
            }
            Key::Named(NamedKey::End) if is_multiline && !is_shortcut => {
                return self.move_field_caret(index, 0, Some(i32::MAX));
            }
            // Enter in the filter of a catalog does not act, and in the field of the search app it saves the text
            Key::Named(NamedKey::Enter) if holds_host_page => {
                self.commit_search_draft();
            }
            Key::Named(NamedKey::Enter) => {
                // Flush any pending TEXT_EDITED before arming push activation so only the TEXT_SUBMITTED frame can push
                self.flush_field_input(index);
                let input = &mut self.view_mut(index).input;
                if let Some(field) = &mut input.field_edit {
                    field.pending_flags |= FRAME_INPUT_TEXT_SUBMITTED;
                    input.has_push_activation = true;
                }
                self.flush_field_input(index);
            }
            Key::Named(NamedKey::Escape) => {
                self.focus_field(index, 0);
            }
            _ => return false,
        }
        true
    }

    // Tab moves over the frame before the job that is out, and with a scope that has nothing to focus it stays where it
    // is and keeps the key
    fn move_keyboard_focus(&mut self, is_backward: bool) -> bool {
        let index = self.tab().active_view;
        let view = self.view(index);
        if !view.is_running() && view.find_pin_failure().is_none() {
            return true;
        }
        self.wait_for_job_out(index);
        self.flush_field_input(index);
        // @INVARIANT A frame adopted before the key is solved first, so an element its compaction hides does not take the focus
        self.solve_view_hit_test(index);
        let view = self.view(index);
        let next = view.solver().find_next_focus(view.focused_id(), is_backward);
        if let Some(id) = next {
            let is_text_input = view.solver().find_text_input(id).is_some();
            self.focus_field(index, if is_text_input { id } else { 0 });
            self.solve_view_hit_test(index);
            self.view_mut(index).show_keyboard_focus(id);
            self.view_mut(index).mark_link_focus();
            self.track_focus_tooltip(index, id);
        }
        true
    }

    // The tooltip of the element the keys moved the focus to starts its delay, as the pointer that comes onto it does
    fn track_focus_tooltip(&mut self, index: usize, id: u64) {
        let view = self.view(index);
        let trigger = view.solver().find_focus_tooltip_trigger(id);
        self.view_mut(index).input.tooltips.track(trigger, Instant::now());
    }

    // Closes the top layers of the View `index` that a press on the element at `hot_index` closes, and returns whether the
    // press reaches that element. A field or a focus inside a closed layer leaves it first, so its edit goes out with the
    // close
    fn dismiss_layers_on_press(&mut self, index: usize, hot_index: Option<usize>) -> bool {
        let PressDismissals { layers, delivers } = self.view(index).solver().find_press_dismissals(hot_index);
        self.dismiss_page_layers(index, &layers);
        // A page of the Host keeps its other layers, since only a guest reads the dismissal
        if !layers.is_empty() && self.view(index).accepts_guest_input() {
            self.leave_closed_layers(index, &layers);
            let ids = layers.iter().map(|layer| layer.id);
            self.view_mut(index).input.queue.push_dismissed(ids);
        }
        delivers
    }

    // Esc closes the innermost top layer of the active View and gives the focus to its anchor when the anchor takes it
    fn dismiss_innermost_layer(&mut self) -> bool {
        let index = self.tab().active_view;
        if self.view(index).is_host_page() {
            self.solve_view_hit_test(index);
            let layer = self.view(index).solver().find_innermost_layer();
            return layer.is_some_and(|layer| self.dismiss_page_layers(index, &[layer]));
        }
        // A page of the Host keeps its other layers, since only a guest reads the dismissal
        if !self.view(index).accepts_guest_input() {
            return false;
        }
        self.wait_for_job_out(index);
        // @INVARIANT A frame adopted before the key is solved first, so a layer it hides stays out of the search
        self.solve_view_hit_test(index);
        let Some(layer) = self.view(index).solver().find_innermost_layer() else {
            return false;
        };
        let gives_link_focus = self.view(index).input.link_anchor_id == layer.anchor_id;
        let had_focus = self.leave_closed_layers(index, &[layer]);
        self.view_mut(index).input.queue.push_dismissed([layer.id]);
        let solver = self.view(index).solver();
        let is_focusable = solver.find_focusable_index(layer.anchor_id).is_some();
        let is_field = solver.find_text_input(layer.anchor_id).is_some();
        if had_focus && is_focusable {
            self.focus_field(index, if is_field { layer.anchor_id } else { 0 });
            self.solve_view_hit_test(index);
            let view = self.view_mut(index);
            view.show_keyboard_focus(layer.anchor_id);
            if gives_link_focus {
                view.mark_link_focus();
            }
        }
        true
    }

    // A page of the Host has no event queue, so a closed layer runs the settings action of its id
    fn dismiss_page_layers(&mut self, index: usize, layers: &[OpenLayer]) -> bool {
        let action = layers
            .iter()
            .find_map(|layer| find_settings_action(layer.id, &self.settings));
        let Some(action) = action.filter(|_| self.view(index).is_host_page()) else {
            return false;
        };
        self.settings.apply_action(action);
        self.rebuild_from_settings();
        let focus_id = find_replace_focus(&self.settings);
        self.view_mut(index).set_keyboard_focus(focus_id);
        true
    }

    // Closes the context menu among `layers`, and returns whether the field with focus or the keyboard focus left them
    fn leave_closed_layers(&mut self, index: usize, layers: &[OpenLayer]) -> bool {
        let view = self.view(index);
        let solver = view.solver();
        let field_id = view.input.field_edit.as_ref().map_or(0, |field| field.id);
        let holds = |id: u64| id != 0 && solver.has_element_in_layers(layers, id);
        let leaves_field = holds(field_id);
        let leaves_focus = holds(view.input.keyboard_focus);
        let closes_menu = layers.iter().any(|layer| solver.is_context_menu_layer(layer.index));
        if leaves_field {
            // @INVARIANT Leaving an edited field renders a new frame and clears the solve, so the press goes on with a solve
            self.focus_field(index, 0);
            self.solve_view_hit_test(index);
        }
        if leaves_focus {
            self.view_mut(index).set_keyboard_focus(0);
        }
        if closes_menu {
            self.view_mut(index).close_context_menu();
        }
        leaves_field || leaves_focus
    }

    // Whether the last solve of the shell or of a View of the active tab drew a tooltip
    fn is_tooltip_drawn(&self) -> bool {
        self.shown_cut_tooltip.is_some()
            || self.shell_solver.has_shown_tooltip()
            || (self.tab().views.iter()).any(|view| view.solver().has_shown_tooltip())
    }

    // Takes the triggers under the pointer for the tooltips of the shell and of the View under it. The in-place tooltip of a
    // cut text lies in the pane of its View and belongs to that View, so only the pointer inside that pane keeps it
    fn track_tooltips(&mut self, now: Instant, shell_hot_id: u64) -> bool {
        let [pointer_x, pointer_y] = [self.input.pointer_x, self.input.pointer_y].map(i32::from);
        let has_pointer =
            pointer_x >= 0 && pointer_y >= 0 && !matches!(self.mode, Mode::Captured(_) | Mode::Dragging(_));
        let found = if has_pointer {
            (self.shell_solver).find_tooltip_trigger(pointer_x, pointer_y, &mut self.fonts.metrics)
        } else {
            None
        };
        let shell_trigger = found.and_then(|trigger| {
            let tooltip = self
                .bar_tooltips
                .iter()
                .find(|tooltip| tooltip.index == trigger.index)?;
            Some(TooltipTrigger {
                index: tooltip.index,
                id: tooltip.id,
                is_cut_text: false,
                line: 0,
            })
        });
        let pointer_view = if has_pointer && shell_trigger.is_none() {
            self.find_pointer_view(shell_hot_id)
        } else {
            None
        };
        // The pointer on the whole text of a cut text keeps its tooltip, the part past the cut text included
        let is_on_cut_tooltip = match self.shown_cut_tooltip {
            Some(shown) if pointer_view == Some(shown.view_index) => (self.cut_tooltip_solver)
                .find_tooltip_trigger(pointer_x, pointer_y, &mut self.fonts.metrics)
                .is_some_and(|trigger| trigger.index == shown.anchor),
            _ => false,
        };
        let mut changed = self.shell_tooltips.track(shell_trigger, now);
        for index in 0..self.tab().views.len() {
            let shown = self.view(index).input.tooltips.shown();
            let trigger = if is_on_cut_tooltip {
                shown.filter(|trigger| trigger.is_cut_text)
            } else if pointer_view == Some(index) {
                let (view, fonts) = self.view_with_fonts(index);
                (view.solver()).find_tooltip_trigger(pointer_x, pointer_y, &mut fonts.metrics)
            } else {
                None
            };
            changed |= self.view_mut(index).input.tooltips.track(trigger, now);
        }
        changed
    }

    fn advance_tooltips(&mut self, now: Instant) -> bool {
        let mut changed = self.shell_tooltips.advance(now);
        for view in &mut self.tab_mut().views {
            changed |= view.input.tooltips.advance(now);
        }
        if changed {
            self.input.pending_shell_change = true;
        }
        changed
    }

    fn silence_tooltips(&mut self) -> bool {
        let mut changed = self.shell_tooltips.silence();
        for view in &mut self.tab_mut().views {
            changed |= view.input.tooltips.silence();
        }
        changed
    }

    // The page of the settings runs the action of the control as a click does, and a guest gets the control as `clicked_id`
    fn press_keyboard_focus(&mut self, window_w: u32, window_h: u32) -> bool {
        let index = self.tab().active_view;
        self.solve_view_hit_test(index);
        let view = self.view(index);
        let id = view.input.keyboard_focus;
        // A focus inside a top layer the last solve hid presses nothing, since the control is out of sight
        let Some(focus) = view.solver().find_focusable_index(id) else {
            return false;
        };
        if view.is_host_page()
            && let Some(action) = find_settings_action(id, &self.settings)
        {
            self.apply_settings_action(index, action, window_w, window_h);
            return true;
        }
        if let Some(page) = find_opened_page(id).filter(|_| view.is_host_page()) {
            self.open_tab(Ok(View::from_page(page)), window_w, window_h);
            return true;
        }
        if view.is_settings_page() {
            return true;
        }
        if view.find_pin_failure().is_some() {
            if let Some(action) = find_pin_failure_action(id) {
                self.apply_pin_failure_action(index, action, window_w, window_h);
            }
            return true;
        }
        if view.accepts_guest_input() {
            let presses_menu_item = view.solver().is_context_menu_item(focus);
            let view = self.view_mut(index);
            view.input.pending_click = Some(id);
            view.input.has_push_activation = true;
            if presses_menu_item {
                view.close_context_menu();
            }
        }
        true
    }

    // Routes the eight navigation keys (arrows, Home, End, PageUp, PageDown) for a focused radio group or slider ahead of
    // page scroll, using the same modifier rule as `apply_scroll_key` (Ctrl and Alt pass through, Shift stays). Because a
    // focused text field keeps `keyboard_focus == 0`, this never intercepts field editing.
    fn apply_focused_control_key(
        &mut self,
        physical_key: PhysicalKey,
        logical_key: &Key,
        text: Option<&str>,
        repeat: bool,
        [window_w, window_h]: [u32; 2],
    ) -> Option<bool> {
        let is_control_key = matches!(
            logical_key,
            Key::Named(
                NamedKey::ArrowLeft
                    | NamedKey::ArrowRight
                    | NamedKey::ArrowUp
                    | NamedKey::ArrowDown
                    | NamedKey::Home
                    | NamedKey::End
                    | NamedKey::PageUp
                    | NamedKey::PageDown
            )
        );
        if !is_control_key || self.modifiers.control_key() || self.modifiers.alt_key() || self.address_edit().is_some()
        {
            return None;
        }
        let index = self.tab().active_view;
        let view = self.view(index);
        if view.input.keyboard_focus == 0 || !view.is_running() {
            return None;
        }
        self.wait_for_job_out(index);
        self.solve_view_hit_test(index);
        let view = self.view(index);
        let focused_id = view.input.keyboard_focus;
        if focused_id == 0 || !view.is_running() {
            return None;
        }
        if let Key::Named(key @ (NamedKey::ArrowLeft | NamedKey::ArrowUp | NamedKey::ArrowRight | NamedKey::ArrowDown)) =
            logical_key
            && let Some((next_id, is_toggled)) = view
                .solver()
                .find_radio_group_step(focused_id, matches!(key, NamedKey::ArrowLeft | NamedKey::ArrowUp))
        {
            let view = self.view_mut(index);
            view.input.keyboard_focus = next_id;
            view.input.link_focus = 0;
            if next_id != focused_id || !is_toggled {
                self.press_keyboard_focus(window_w, window_h);
            }
            if self.view(index).input.keyboard_focus == next_id {
                self.solve_view_hit_test(index);
                self.view_mut(index).show_keyboard_focus(next_id);
                self.track_focus_tooltip(index, next_id);
            }
            return Some(true);
        }
        let step = match logical_key {
            Key::Named(NamedKey::ArrowUp) => Some(GroupStep::Previous),
            Key::Named(NamedKey::ArrowDown) => Some(GroupStep::Next),
            Key::Named(NamedKey::Home) => Some(GroupStep::First),
            Key::Named(NamedKey::End) => Some(GroupStep::Last),
            _ => None,
        };
        if let Some(step) = step
            && let Some(next_id) = view.solver().find_group_step(focused_id, step)
        {
            self.solve_view_hit_test(index);
            self.view_mut(index).show_keyboard_focus(next_id);
            self.track_focus_tooltip(index, next_id);
            return Some(true);
        }
        let solver = view.solver();
        let slider = solver.find_focusable_index(focused_id)?;
        // A key the slider does not take returns `None`, so the page scrolls
        if let Some(block) = solver.find_slider_block(slider) {
            let permille = find_slider_target(block, logical_key)?;
            if view.is_settings_page() {
                return Some(self.apply_zoom_slider_key(focused_id, permille));
            }
            return Some(self.send_value(index, focused_id, permille.into()));
        }
        if let Some(block) = solver.find_color_block(slider) {
            return self.step_color(index, focused_id, block, logical_key, repeat);
        }
        // A slider an app moves by itself gets the key
        (solver.elements()[slider].role == ROLE_SLIDER)
            .then(|| self.send_key_press(index, physical_key, logical_key, text, repeat))
    }

    fn can_capture_by_enter(&self) -> bool {
        let view = self.active_view();
        matches!(self.mode, Mode::Idle)
            && self.open_popover.is_none()
            && view.wants_capture()
            && view.input.keyboard_focus == 0
            && view.input.field_edit.is_none()
    }

    // Ctrl+Z and Ctrl+Y step the text of the field that has the focus first. Once the text of a hex field of the Themes
    // page has no step left, they step the theme under edit, and the field gives up the focus, so its row shows the
    // color. A drag of the picker ends first, so the dragged color is a step
    fn step_history(&mut self, is_redo: bool) -> bool {
        if matches!(self.mode, Mode::Dragging(Drag::Value { .. })) {
            self.end_drag();
        }
        if self.edit_focused_text(|edit| if is_redo { edit.redo() } else { edit.undo() }) {
            return true;
        }
        let index = self.tab().active_view;
        let view = self.view(index);
        let field = view.input.field_edit.as_ref();
        let takes_page_step = self.address_edit().is_none()
            && view.is_themes_page()
            && field.is_none_or(|field| find_draft_field(field.id).is_some());
        if !takes_page_step || !self.settings.step_draft_history(is_redo) {
            return false;
        }
        self.focus_field(index, 0);
        if !self.follow_draft_theme() {
            self.build_pages();
        }
        true
    }

    fn move_field_caret(&mut self, index: usize, step: isize, x: Option<i32>) -> bool {
        let extends_selection = self.modifiers.shift_key();
        let (view, fonts) = self.view_with_fonts(index);
        view.move_field_caret(step, x, extends_selection, &mut fonts.metrics)
    }

    fn apply_text_key(edit: &mut TextEdit, event: &KeyEvent, is_shortcut: bool, extends_selection: bool) -> bool {
        if is_shortcut && is_letter_key(event, "x", KeyCode::KeyX) {
            return cut_selection(edit);
        }
        if is_shortcut && is_letter_key(event, "v", KeyCode::KeyV) {
            return paste_clipboard(edit);
        }
        edit.apply_key(event, is_shortcut, extends_selection)
    }

    fn place_address_caret(&mut self, pressed_unit: Option<TextUnit>) -> bool {
        let address = item_id(ADDRESS_ID_NAME, self.tab().active_view as u32);
        let Mode::EditingAddress { edit, .. } = &mut self.mode else {
            return false;
        };
        let unit = pressed_unit.unwrap_or(edit.selection_unit());
        let Some(byte) = self.shell_solver.find_input_byte_at(
            address,
            self.input.pointer_x.into(),
            self.input.pointer_y.into(),
            unit != TextUnit::Char,
            &mut self.fonts.metrics,
        ) else {
            return false;
        };
        edit.place_caret_by_unit(byte, pressed_unit);
        true
    }

    fn select_text_to_pointer(
        &mut self,
        view_index: Option<usize>,
        unit: TextUnit,
        origin: Option<[TextPos; 2]>,
    ) -> bool {
        let solver = match view_index {
            Some(index) => match self.tabs[self.active].views.get(index) {
                Some(view) => view.solver(),
                None => return false,
            },
            None => &self.shell_solver,
        };
        let pointer_x = i32::from(self.input.pointer_x);
        let pointer_y = i32::from(self.input.pointer_y);
        let extends_selection = origin.is_some();
        let picks_glyph_cell = unit != TextUnit::Char;
        let Some(hit) = solver.find_text_pos_at(
            pointer_x,
            pointer_y,
            extends_selection,
            picks_glyph_cell,
            &mut self.fonts.metrics,
        ) else {
            return false;
        };
        let target = if hit.is_on_line {
            solver.find_unit_positions(hit.pos, unit)
        } else {
            [hit.pos; 2]
        };
        let element_count = solver.elements().len();
        let current = match view_index {
            Some(index) => self.view(index).input.selection,
            None => self.shell_selection,
        };
        let origin = origin.filter(|_| current.is_some_and(|current| current.element_count == element_count));
        let [anchor, focus] = match origin {
            Some(origin) => extend_unit_selection(origin, target),
            None => target,
        };
        let selection = Some(TextSelection {
            anchor,
            focus,
            element_count,
        });
        if origin.is_none() {
            self.clear_text_selections();
            self.mode = Mode::Dragging(Drag::Text {
                view_index,
                unit,
                origin: target,
                has_moved: extends_selection,
            });
        } else if current == selection {
            return false;
        }
        match view_index {
            Some(index) => self.view_mut(index).input.selection = selection,
            None => self.shell_selection = selection,
        }
        true
    }

    fn clear_text_selections(&mut self) {
        self.shell_selection = None;
        for view in &mut self.tab_mut().views {
            view.input.selection = None;
        }
    }

    fn select_all_text(&mut self) {
        let selects_in_edit = self.edit_focused_text(|edit| {
            edit.select_all();
            true
        });
        if !selects_in_edit && !self.active_view().is_stopped() {
            self.select_page_text(self.tab().active_view);
        }
    }

    fn select_page_text(&mut self, index: usize) {
        self.clear_text_selections();
        let view = self.view_mut(index);
        view.input.selection = build_whole_selection(view.element_count());
    }

    fn copy_selected_text(&self) {
        if let Some(text) = self.collect_text_to_copy() {
            write_clipboard(&text);
        }
    }

    fn collect_text_to_copy(&self) -> Option<String> {
        let field = self.active_view().input.field_edit.as_ref();
        match self.address_edit().or(field.map(|field| &field.edit)) {
            Some(edit) => edit.selected_text().map(str::to_owned),
            None => self
                .shell_selection
                .and_then(|selection| self.shell_solver.collect_selected_text(selection))
                .or_else(|| {
                    self.tab()
                        .views
                        .iter()
                        .find_map(|view| view.solver().collect_selected_text(view.input.selection?))
                }),
        }
    }

    fn build_focused_address(&self) -> Option<FocusedField> {
        let edit = self.address_edit()?;
        let address = item_id(ADDRESS_ID_NAME, self.tab().active_view as u32);
        Some(edit.to_focused_field(address))
    }

    fn is_active_address(&self, shell_id: u64) -> bool {
        shell_id == item_id(ADDRESS_ID_NAME, self.tab().active_view as u32)
    }

    fn calculate_view_rects(&self) -> [ClipRect; 4] {
        let tab = self.tab();
        let mut rects = tab.calculate_pane_rects(self.body_rect);
        for (rect, view) in rects.iter_mut().zip(&tab.views) {
            *rect = self.calculate_view_rect(*rect, view);
        }
        rects
    }

    fn calculate_view_rect(&self, mut pane: ClipRect, view: &View) -> ClipRect {
        if !self.is_app_mode && is_bar_always_shown(view, self.shows_address_bars()) {
            pane.min_y = (pane.min_y + self.to_device(BAR_HEIGHT)).min(pane.max_y);
        }
        pane
    }

    // The step of the spinner of the pending load of `view` on the Host clock, once that load ran for `delay_us`. The
    // first load of an address shows its page of status in its place
    fn find_spinner_step(&self, view: &View, delay_us: u64) -> Option<usize> {
        let started_us = self.calculate_clock_us(view.find_load_started_at()?);
        let elapsed_us = self.advanced_at_us.saturating_sub(started_us);
        (elapsed_us >= delay_us && !view.is_status_page())
            .then_some((elapsed_us / SPINNER_STEP_US) as usize % SPINNER_DOTS)
    }

    fn push_locked_line(&mut self, index: usize) {
        self.view_mut(index).console_mut().push_host(APP_MODE_REFUSAL_LINE);
    }

    // Whether `Leave` of View `index` in app mode returns to an entry of its app, and the window stays open
    fn leaves_inside_locked_app(&self, index: usize) -> bool {
        let view = self.view(index);
        view.history().peek_leave().is_some_and(|entry| match &entry.address {
            ViewAddress::Guest(address) => view.opens_locked_app(address, entry.slug.as_deref()),
            ViewAddress::Page(_) => false,
        })
    }

    fn update_bar_reveal(&mut self) -> bool {
        if let Some(view_index) = self.revealed_view
            && self.is_pointer_in_bar(view_index)
        {
            return false;
        }
        let revealed_view = self.find_reveal_zone_view();
        mem::replace(&mut self.revealed_view, revealed_view) != revealed_view
    }

    fn find_reveal_zone_view(&self) -> Option<usize> {
        if self.open_popover.is_some() || self.is_app_mode {
            return None;
        }
        let pointer_x = i32::from(self.input.pointer_x);
        let pointer_y = i32::from(self.input.pointer_y);
        let tab = self.tab();
        let panes = tab.calculate_pane_rects(self.body_rect);
        let index = if (0..self.body_rect.min_y).contains(&pointer_y) {
            panes
                .iter()
                .take(tab.views.len())
                .position(|pane| pane.min_y == self.body_rect.min_y && (pane.min_x..pane.max_x).contains(&pointer_x))?
        } else {
            let index = self.find_pointer_view(self.find_shell_hot_id())?;
            if pointer_y >= panes[index].min_y + self.to_device(REVEAL_ZONE_PX) {
                return None;
            }
            index
        };
        let always_shows_address_bar = self.shows_address_bars();
        (!is_bar_always_shown(&tab.views[index], always_shows_address_bar)).then_some(index)
    }

    fn apply_escape(&mut self) -> bool {
        if self.open_popover.is_none() && self.address_edit().is_none() {
            return self.dismiss_innermost_layer();
        }
        if matches!(self.open_popover, Some(ShellPopover::Context(_))) {
            return self.close_popover();
        }
        self.close_popover();
        self.close_address_edit();
        true
    }

    /// Clears the open popover. A key popover leaves the bar of its View revealed while that bar holds the pointer.
    fn close_popover(&mut self) -> bool {
        if let Some(index) = self.find_key_popover_view()
            && self.is_pointer_in_bar(index)
        {
            self.revealed_view = Some(index);
        }
        self.shell_solver.set_context_menu_point(None);
        let was_open = self.open_popover.take().is_some();
        self.input.pending_shell_change |= was_open;
        was_open
    }

    fn find_key_popover_view(&self) -> Option<usize> {
        let Some(ShellPopover::Key { serial, .. }) = &self.open_popover else {
            return None;
        };
        (self.tab().views.iter()).position(|view| view.serial() == *serial && view.shown_key().is_some())
    }

    fn open_key_popover(&mut self, index: usize) {
        let view = self.view(index);
        let Some(key) = view.shown_key() else {
            return;
        };
        let serial = view.serial();
        let genesis = key.genesis;
        let remote = view.remote().cloned();
        let app_id = view.guest().map(|guest| guest.read_header().app_id);
        let same_key = (self.pins).find_same_key(&genesis, remote.as_ref(), app_id.as_ref());
        self.open_popover = Some(ShellPopover::Key {
            serial,
            same_key,
            is_copied: false,
        });
        self.input.pending_shell_change = true;
    }

    fn copy_open_key(&mut self) -> Option<String> {
        let index = self.find_key_popover_view()?;
        let hex = format_hex(&self.view(index).shown_key()?.genesis);
        if let Some(ShellPopover::Key { is_copied, .. }) = &mut self.open_popover {
            *is_copied = true;
        }
        self.input.pending_shell_change = true;
        Some(hex)
    }

    // A press on the anchor of the open popover or inside its panel keeps it, so the anchor toggles it and its buttons
    // take the press
    fn is_press_on_popover(&self, shell_clicked_id: u64) -> bool {
        let anchor = match &self.open_popover {
            None => return false,
            Some(ShellPopover::Context(_)) => {
                let [pointer_x, pointer_y] = [self.input.pointer_x.into(), self.input.pointer_y.into()];
                return (self.shell_solver.find_hot_index(pointer_x, pointer_y))
                    .is_some_and(|index| self.shell_solver.find_layer_id(index) == CONTEXT_MENU_PANEL);
            }
            Some(ShellPopover::Menu) => MENU,
            Some(ShellPopover::Key { .. }) => match self.find_key_popover_view() {
                Some(index) => item_id(KEY_ID_NAME, index as u32),
                None => return false,
            },
        };
        let [pointer_x, pointer_y] = [self.input.pointer_x.into(), self.input.pointer_y.into()];
        shell_clicked_id == anchor
            || (self.shell_solver.find_hot_index(pointer_x, pointer_y))
                .is_some_and(|index| self.shell_solver.find_layer_anchor_id(index) == anchor)
    }

    fn is_pointer_in_bar(&self, view_index: usize) -> bool {
        if self.is_app_mode {
            return false;
        }
        let pane = self.tab().calculate_pane_rects(self.body_rect)[view_index];
        let is_top_pane = pane.min_y == self.body_rect.min_y;
        let bar = ClipRect {
            min_y: if is_top_pane { 0 } else { pane.min_y },
            max_y: pane.min_y + self.to_device(BAR_HEIGHT),
            ..pane
        };
        bar.contains(self.input.pointer_x.into(), self.input.pointer_y.into())
    }

    fn has_hover_changed(&self, shell_hot_id: u64) -> bool {
        let pointer_view = self.find_pointer_view(shell_hot_id);
        let [pointer_x, pointer_y] = [self.input.pointer_x, self.input.pointer_y].map(i32::from);
        // The address preview moves to the right while the pointer is inside its box at the left, and the pointer
        // can enter that box over the same element, so the frame is asked on that crossing too
        let has_preview_side_changed = (self.shown_address_preview.as_ref())
            .is_some_and(|preview| preview.left_rect.contains(pointer_x, pointer_y) != preview.is_right);
        has_preview_side_changed
            || shell_hot_id != self.shell_hot_id
            || pointer_view != self.pointer_view
            || self.find_hot_cursor(shell_hot_id, pointer_view) != self.solved_hot_cursor
            || (0..self.tab().views.len()).any(|index| {
                let view = self.view(index);
                if self.find_active_bar(index) != view.input.scrolls.active_bar {
                    return true;
                }
                // @INVARIANT A frame is asked when the element under the pointer is no longer the one the
                // pane was painted with, whatever the guest was last told
                let hot_index = (pointer_view == Some(index))
                    .then(|| view.find_hot_index(self.input.pointer_x.into(), self.input.pointer_y.into()))
                    .flatten();
                hot_index != view.solved_hot_index()
            })
    }

    fn find_hot_cursor(&self, shell_hot_id: u64, pointer_view: Option<usize>) -> u8 {
        let [pointer_x, pointer_y] = [self.input.pointer_x, self.input.pointer_y].map(i32::from);
        let shell_cursor = self.shell_solver.find_cursor_at(pointer_x, pointer_y);
        if shell_cursor != CURSOR_AUTO {
            return shell_cursor;
        }
        if shell_hot_id != 0 {
            return CURSOR_AUTO;
        }
        pointer_view.map_or(CURSOR_AUTO, |index| {
            self.view(index).find_cursor_at(pointer_x, pointer_y)
        })
    }

    fn find_drag_cursor(&self, index: usize, pointer_x: i32, pointer_y: i32) -> CursorIcon {
        match self.view(index).find_cursor_at(pointer_x, pointer_y) {
            CURSOR_AUTO => self.shown_cursor,
            cursor => map_cursor_icon(cursor),
        }
    }

    fn find_shell_hot_id(&self) -> u64 {
        self.shell_solver
            .find_hot_id(self.input.pointer_x.into(), self.input.pointer_y.into())
    }

    fn find_pointer_view(&self, shell_hot_id: u64) -> Option<usize> {
        if let Mode::Dragging(Drag::Guest { view_index, .. } | Drag::Value { view_index, .. }) = self.mode {
            return (view_index < self.tab().views.len()).then_some(view_index);
        }
        if shell_hot_id != 0
            || matches!(
                self.mode,
                Mode::Dragging(
                    Drag::Divider(_)
                        | Drag::DevTools(_)
                        | Drag::Scrollbar { .. }
                        | Drag::ScrollbarTrack { .. }
                        | Drag::Autoscroll { .. }
                )
            )
        {
            return None;
        }
        let index = self.find_view_under_pointer()?;
        let [pointer_x, pointer_y] = [self.input.pointer_x, self.input.pointer_y].map(i32::from);
        let view = self.view(index);
        if view.is_stopped() {
            return None;
        }
        // @INVARIANT A View with no solve, after a new frame or a page built again, keeps the bar of its last solve, so the
        // guest never hovers the element under a bar before the solve finds the bar
        let is_on_bar = if view.solver().count_solved_nodes() > 0 {
            view.find_scrollbar_at(pointer_x, pointer_y).is_some()
        } else {
            view.input.scrolls.active_bar.is_some()
        };
        (!is_on_bar).then_some(index)
    }

    fn find_stopped_view_under_pointer(&self, shell_hot_id: u64) -> Option<usize> {
        let index = self.find_view_under_pointer().filter(|_| shell_hot_id == 0)?;
        self.view(index).is_stopped().then_some(index)
    }

    fn find_input_view(&self, shell_hot_id: u64) -> Option<usize> {
        let pointer_bar = self.find_pointer_bar(shell_hot_id);
        (self.find_pointer_view(shell_hot_id)).or_else(|| pointer_bar.and_then(|_| self.find_view_under_pointer()))
    }

    fn find_view_under_pointer(&self) -> Option<usize> {
        self.tab()
            .find_view_at(self.body_rect, self.input.pointer_x.into(), self.input.pointer_y.into())
    }

    // The bar, the banners, the dividers, the DevTools and the menu lie over the page, so a pointer on them reaches no band,
    // and a running drag keeps the bands at rest
    fn find_pointer_bar(&self, shell_hot_id: u64) -> Option<Scrollbar> {
        if shell_hot_id != 0 || matches!(self.mode, Mode::Dragging(_)) {
            return None;
        }
        let index = self.find_view_under_pointer()?;
        let [pointer_x, pointer_y] = [self.input.pointer_x, self.input.pointer_y].map(i32::from);
        let view = self.view(index);
        if view.is_stopped() {
            return None;
        }
        view.find_scrollbar_at(pointer_x, pointer_y)
    }

    // The scrollbar of the View `index` to draw wide on the boxes of its last solve, the one a drag holds or the one under
    // the pointer
    fn find_active_bar(&self, index: usize) -> Option<Scrollbar> {
        self.find_dragged_bar(index).or_else(|| {
            self.find_pointer_bar(self.find_shell_hot_id())
                .filter(|_| self.find_view_under_pointer() == Some(index))
        })
    }

    fn find_dragged_bar(&self, index: usize) -> Option<Scrollbar> {
        match self.mode {
            Mode::Dragging(Drag::Scrollbar { view_index, bar, .. } | Drag::ScrollbarTrack { view_index, bar, .. }) => {
                (view_index == index).then_some(bar)
            }
            _ => None,
        }
    }

    fn can_hover_bar(&self, index: usize) -> bool {
        self.find_shell_hot_id() == 0
            && !matches!(self.mode, Mode::Dragging(_))
            && self.find_view_under_pointer() == Some(index)
            && !self.view(index).is_stopped()
    }

    // @INVARIANT The solve of a frame can put another element under a still pointer, so a guest that reads a
    // hover and has no job out renders once more with the hover of that solve
    // @PERF A guest that read no hover returns before the hit test, so its pane pays nothing here
    fn find_unsent_view_hover(&self, index: usize, has_pointer: bool) -> Option<[u64; FRAME_HOVER_IDS]> {
        let view = self.view(index);
        if !view.wants_hover_wake() || view.is_in_flight() || view.is_hidden() {
            return None;
        }
        let hover_ids = self.find_view_hover_ids(index, has_pointer);
        (hover_ids != view.input.hover_ids).then_some(hover_ids)
    }

    fn find_view_hover_ids(&self, index: usize, has_pointer: bool) -> [u64; FRAME_HOVER_IDS] {
        if !has_pointer {
            return [0; FRAME_HOVER_IDS];
        }
        self.view(index)
            .collect_hover_ids(self.input.pointer_x.into(), self.input.pointer_y.into())
    }

    fn update_inspected_element(&mut self) -> bool {
        if !self.devtools.is_showing(DevToolsTab::Elements) {
            return false;
        }
        let shell_hot_id = self.find_shell_hot_id();
        let view_index = self.find_pointer_view(shell_hot_id);
        let Some(view_index) = view_index.or_else(|| self.find_stopped_view_under_pointer(shell_hot_id)) else {
            return false;
        };
        let element_index = self
            .view(view_index)
            .solver()
            .find_topmost_index_at(self.input.pointer_x.into(), self.input.pointer_y.into());
        let found = element_index.map(|element_index| InspectedElement {
            serial: self.tab().serial,
            view_index,
            element_index,
        });
        if found.is_none() || found == self.devtools.inspected_element {
            return false;
        }
        self.devtools.inspected_element = found;
        true
    }

    fn find_inspected_element(&self) -> Option<InspectedElement> {
        let tab = self.tab();
        self.devtools.inspected_element.filter(|inspected| {
            inspected.serial == tab.serial
                && tab
                    .views
                    .get(inspected.view_index)
                    .is_some_and(|view| inspected.element_index < view.solver().count_solved_nodes())
        })
    }

    fn pick_cursor_icon(&self, is_hot_pressable: bool) -> CursorIcon {
        let hot_id = match self.mode {
            Mode::Dragging(Drag::Divider(divider)) => divider,
            Mode::Dragging(Drag::DevTools(drag)) => drag.edge,
            Mode::Dragging(Drag::Guest { cursor, .. }) => return cursor,
            Mode::Dragging(Drag::Text { .. } | Drag::Field { .. }) | Mode::EditingAddress { is_dragging: true, .. } => {
                return CursorIcon::Text;
            }
            Mode::Dragging(Drag::Scrollbar { .. } | Drag::ScrollbarTrack { .. } | Drag::Value { .. }) => {
                return CursorIcon::Default;
            }
            Mode::Dragging(Drag::Autoscroll { bars, origin, .. }) => {
                let speed = self.calculate_middle_scroll_speed(origin);
                return pick_autoscroll_cursor(bars, speed);
            }
            _ => self.shell_hot_id,
        };
        match hot_id {
            DIVIDER_X | DIVIDER_X2 => CursorIcon::ColResize,
            DIVIDER_Y => CursorIcon::RowResize,
            DIVIDER_CROSS => CursorIcon::Move,
            DEVTOOLS_LEFT_EDGE => CursorIcon::ColResize,
            DEVTOOLS_TOP_EDGE => CursorIcon::RowResize,
            DEVTOOLS_CORNER => CursorIcon::NwseResize,
            _ if self.solved_hot_cursor != CURSOR_AUTO => map_cursor_icon(self.solved_hot_cursor),
            _ if self.is_text_input_under_pointer() => CursorIcon::Text,
            _ if is_hot_pressable => CursorIcon::Pointer,
            _ => CursorIcon::Default,
        }
    }

    fn is_text_input_under_pointer(&self) -> bool {
        let pointer_x = i32::from(self.input.pointer_x);
        let pointer_y = i32::from(self.input.pointer_y);
        self.shell_solver.is_text_input_at(pointer_x, pointer_y)
            || self
                .find_pointer_view(self.shell_hot_id)
                .is_some_and(|index| self.view(index).solver().is_text_input_at(pointer_x, pointer_y))
    }

    fn release_capture(&mut self) -> bool {
        let Some(capture) = self.capture() else {
            return false;
        };
        let [pointer_x, pointer_y] = capture.hidden_pointer.map(f64::from);
        self.release_guest_input();
        self.mode = Mode::Idle;
        self.apply_pointer_move(PhysicalPosition::new(pointer_x, pointer_y));
        true
    }

    fn shows_capture_pill(&self) -> bool {
        let is_ahead = |time: Instant| self.advanced_at_us < self.calculate_clock_us(time);
        self.capture().filter(|_| self.is_app_mode).is_some_and(|capture| {
            capture.hint_until.is_some_and(is_ahead) || capture.find_hint_hold_at().is_some_and(|time| !is_ahead(time))
        })
    }

    fn collect_capture_hint_changes(&self) -> impl Iterator<Item = Instant> {
        let capture = self.capture().filter(|_| self.is_app_mode);
        capture
            .into_iter()
            .flat_map(|capture| capture.hint_until.into_iter().chain(capture.find_hint_hold_at()))
    }

    fn release_lost_capture(&mut self) {
        if let Some(capture) = self.capture()
            && !self
                .tab()
                .views
                .get(capture.view_index)
                .is_some_and(View::wants_capture)
        {
            self.release_capture();
        }
    }

    fn apply_captured_key(
        &mut self,
        key: PhysicalKey,
        logical_key: &Key,
        text: Option<&str>,
        is_pressed: bool,
        is_repeat: bool,
        now: Instant,
    ) -> bool {
        let Mode::Captured(capture) = &mut self.mode else {
            return false;
        };
        capture.apply_escape_key(key, is_pressed, is_repeat, now);
        let index = capture.view_index;
        if is_pressed {
            self.send_key_press(index, key, logical_key, text, is_repeat)
        } else {
            self.send_key_release(index, key)
        }
    }

    // Keys reach a running guest only, and a key with no USB HID usage still sends its text
    fn send_key_press(
        &mut self,
        index: usize,
        key: PhysicalKey,
        logical_key: &Key,
        text: Option<&str>,
        is_repeat: bool,
    ) -> bool {
        let modifiers = calculate_modifiers(self.modifiers);
        let scancode = find_hid_scancode(key);
        let view = self.view_mut(index);
        if !view.accepts_guest_input() {
            return false;
        }
        let queue = &mut view.input.queue;
        if let Some(scancode) = scancode {
            let logical_key = calculate_logical_key(logical_key);
            if !queue.press_key(scancode, logical_key, is_repeat, modifiers) {
                return false;
            }
        }
        let is_typed = queue.push_text(text.unwrap_or_default(), modifiers);
        let is_sent = scancode.is_some() || is_typed;
        view.input.has_push_activation |= is_sent;
        is_sent
    }

    fn send_key_release(&mut self, index: usize, key: PhysicalKey) -> bool {
        let modifiers = calculate_modifiers(self.modifiers);
        let scancode = find_hid_scancode(key);
        let view = self.view_mut(index);
        scancode.is_some_and(|scancode| view.input.queue.release_key(scancode, modifiers))
    }

    // @INVARIANT A guest that loses the keys sees every key it holds let go, so no key stays down in it
    fn release_held_keys(&mut self) -> bool {
        let modifiers = calculate_modifiers(self.modifiers);
        let mut released = false;
        for view in self.tabs.iter_mut().flat_map(|tab| &mut tab.views) {
            released |= view.input.queue.release_all_keys(modifiers);
        }
        released
    }

    fn send_value(&mut self, index: usize, id: u64, value: u32) -> bool {
        let modifiers = calculate_modifiers(self.modifiers);
        let view = self.view_mut(index);
        let accepts = view.accepts_guest_input();
        if accepts {
            view.input.queue.push_value(id, value, modifiers);
        }
        accepts
    }

    // The guest that saw a button go down sees it go up, so a press that began in a View ends there
    fn send_pointer_button(&mut self, index: usize, button: MouseButton, is_pressed: bool) -> bool {
        let Some(bit) = find_pointer_button(button) else {
            return false;
        };
        if is_pressed {
            if !self.view(index).accepts_guest_input()
                || self.input.pointer_guest_view.is_some_and(|view| view != index)
            {
                return false;
            }
            self.input.pointer_guest_view = Some(index);
            self.input.pointer_buttons |= bit;
            self.send_pointer_event(index, POINTER_ACTION_DOWN, bit, [0, 0]);
            self.view_mut(index).input.has_push_activation = true;
            return true;
        }
        self.release_guest_button(button)
    }

    fn release_guest_button(&mut self, button: MouseButton) -> bool {
        let Some(bit) = find_pointer_button(button) else {
            return false;
        };
        let Some(index) = self.input.pointer_guest_view else {
            return false;
        };
        if self.input.pointer_buttons & bit == 0 {
            return false;
        }
        self.input.pointer_buttons &= !bit;
        self.send_pointer_event(index, POINTER_ACTION_UP, bit, [0, 0]);
        if self.input.pointer_buttons == 0 {
            self.input.pointer_guest_view = None;
        }
        true
    }

    fn send_pointer_drag(&mut self) {
        if let Some(index) = self.input.pointer_guest_view
            && !matches!(self.mode, Mode::Captured(_))
        {
            self.send_pointer_event(index, POINTER_ACTION_MOVE, 0, [0, 0]);
        }
    }

    // Ends the held button, the link press, the drag, the capture and the wheel latch of the View `index` of the active
    // tab and the address edit of the active View once a load replaced that View, without an event to the new guest
    fn release_replaced_view(&mut self, index: usize) {
        self.close_page_menu(index);
        if self.input.pointer_guest_view == Some(index) {
            self.input.pointer_guest_view = None;
            self.input.pointer_buttons = 0;
        }
        if (self.input.pending_link.as_ref()).is_some_and(|press| press.view_index == index) {
            self.input.pending_link = None;
        }
        if self.find_view_capture(index).is_some() {
            self.release_capture();
        }
        self.end_drag();
        self.wheel_latch = None;
        if index == self.tab().active_view {
            self.close_address_edit();
        }
    }

    fn cancel_pointer_buttons(&mut self) {
        self.input.pending_link = None;
        self.release_right_pressed_ids();
        if let Some(index) = self.input.pointer_guest_view.take() {
            self.input.pointer_buttons = 0;
            self.send_pointer_event(index, POINTER_ACTION_CANCEL, 0, [0, 0]);
        }
    }

    // @PERF Outside capture, a `draggable` handle, and a slider drag, only a press wakes the guest, so releases and
    // moves reach it on the next render while the Host paints the pressed state
    fn send_pointer_event(&mut self, index: usize, action: u8, button: u8, delta: [i32; 2]) {
        let rect = self.calculate_view_rects()[index];
        let capture = self.find_view_capture(index);
        let is_guest_drag = matches!(
            self.mode,
            Mode::Dragging(Drag::Guest { view_index, .. } | Drag::Value { view_index, .. }) if view_index == index
        );
        let wakes = capture.is_some() || is_guest_drag || action == POINTER_ACTION_DOWN;
        let [x, y] = match capture {
            Some(capture) => capture.hidden_pointer,
            None => [self.input.pointer_x, self.input.pointer_y],
        };
        let scale_permille = self.view(index).scale_permille();
        let [x_subpx, y_subpx] = [(x, rect.min_x), (y, rect.min_y)].map(|(pointer, edge)| {
            let subpx = to_logical_subpx(i64::from(pointer) - i64::from(edge), scale_permille);
            subpx.clamp(i32::MIN.into(), i32::MAX.into()) as i32
        });
        let pointer = PointerEvent {
            x_subpx,
            y_subpx,
            delta_x_subpx: delta[0],
            delta_y_subpx: delta[1],
            pointer_kind: POINTER_KIND_MOUSE,
            buttons: self.input.pointer_buttons,
            action,
            button,
            ..PointerEvent::default()
        };
        let modifiers = calculate_modifiers(self.modifiers);
        let view = self.view_mut(index);
        if view.accepts_guest_input() {
            view.input.queue.push_pointer(pointer, modifiers, wakes);
        }
    }

    fn send_wheel(&mut self, index: usize, delta: MouseScrollDelta) -> bool {
        let modifiers = calculate_modifiers(self.modifiers);
        let view = self.view_mut(index);
        let wheel = calculate_wheel(delta, view.scale_permille());
        if !view.accepts_guest_input() || [wheel.delta_x_subpx, wheel.delta_y_subpx] == [0, 0] {
            return false;
        }
        view.input.queue.push_wheel(wheel, modifiers);
        true
    }

    fn find_view_capture(&self, view_index: usize) -> Option<&Capture> {
        self.capture().filter(|capture| capture.view_index == view_index)
    }

    fn build_frame_context(
        &self,
        index: usize,
        view_rect: ClipRect,
        has_pointer: bool,
        clicked_id: u64,
    ) -> FrameContext {
        let view = self.view(index);
        let scale_permille = view.scale_permille();
        let pointer = match self.find_view_capture(index) {
            Some(capture) => Some(capture.hidden_pointer),
            None => has_pointer.then_some([self.input.pointer_x, self.input.pointer_y]),
        };
        let [pointer_x, pointer_y] = pointer.map_or([NO_POINTER, NO_POINTER], |[x, y]| {
            [(x, view_rect.min_x), (y, view_rect.min_y)].map(|(pointer, edge)| {
                let subpx = to_logical_subpx(i64::from(pointer) - i64::from(edge), scale_permille);
                let px = subpx.div_euclid(SUBPX_PER_UNIT.into());
                px.clamp(i16::MIN.into(), i16::MAX.into()) as i16
            })
        });
        let [viewport_width, viewport_height] = calculate_logical_viewport(view_rect, scale_permille);
        FrameContext {
            viewport_width,
            viewport_height,
            scale_permille,
            pointer_x,
            pointer_y,
            pressed_id: view.input.pressed_id,
            hover_ids: view.input.hover_ids,
            clicked_id,
            timestamp_us: self.calculate_clock_us(Instant::now()),
            input_flags: view.input.input_flags,
            modifiers: calculate_modifiers(self.modifiers),
            wall_clock_ms: self.read_wall_clock_ms(),
            ..FrameContext::default()
        }
    }

    fn calculate_clock_us(&self, instant: Instant) -> u64 {
        instant.saturating_duration_since(self.started).as_millis() as u64 * 1000
    }

    fn read_wall_clock_ms(&self) -> u64 {
        if self.is_picture {
            return 0;
        }
        let since_epoch = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
        since_epoch.map_or(0, |elapsed| elapsed.as_millis() as u64)
    }

    fn shows_address_bars(&self) -> bool {
        self.settings.values.always_shows_address_bar || self.is_picture
    }
}

/// The one panel the shell shows over its bars, the menu or the key of a View, so `Esc`, a press outside and a tab switch
/// close either the same way.
enum ShellPopover {
    Menu,
    Key {
        serial: u64,
        same_key: Option<SameKey>,
        is_copied: bool,
    },
    Context(ContextMenu),
}

struct ContextMenu {
    place: MenuPlace,
    items: Vec<MenuEntry>,
}

enum MenuPlace {
    Tab(u32),
    Page {
        view_serial: u64,
        field: u64,
        link: Option<Result<ResolvedTarget, String>>,
    },
    Address,
}

#[derive(Copy, Clone)]
enum MenuOpening {
    Press,
    Key,
}

#[derive(Copy, Clone, PartialEq, Eq)]
enum LinkOpening {
    Here,
    BackgroundTab,
    NewView,
}

enum Mode {
    Idle,
    Dragging(Drag),
    EditingAddress { edit: TextEdit, is_dragging: bool },
    Captured(Capture),
}

struct PickerColor {
    id: u64,
    part: u32,
    rgba: u32,
    shown: Hsv,
}

#[derive(Copy, Clone)]
enum Drag {
    Divider(u64),
    DevTools(DevToolsDrag),
    Scrollbar {
        view_index: usize,
        bar: Scrollbar,
        start_pointer: i32,
        start_offset: i32,
    },
    ScrollbarTrack {
        view_index: usize,
        bar: Scrollbar,
        next_step_at: Option<Instant>,
    },
    Text {
        view_index: Option<usize>,
        unit: TextUnit,
        origin: [TextPos; 2],
        has_moved: bool,
    },
    Field {
        view_index: usize,
    },
    Guest {
        view_index: usize,
        cursor: CursorIcon,
    },
    Value {
        view_index: usize,
        id: u64,
    },
    Autoscroll {
        view_index: usize,
        bars: [Option<Scrollbar>; 2],
        origin: [i16; 2],
        moved_past_deadzone: bool,
    },
}

// The lines or the pixels of a wheel event on each axis
fn read_wheel_parts(delta: MouseScrollDelta) -> [f64; 2] {
    match delta {
        MouseScrollDelta::LineDelta(x, y) => [x, y].map(f64::from),
        MouseScrollDelta::PixelDelta(position) => [position.x, position.y],
    }
}

// Shift turns a wheel with no horizontal part sideways, as a browser does
fn turn_wheel_sideways(delta: MouseScrollDelta) -> MouseScrollDelta {
    match delta {
        MouseScrollDelta::LineDelta(0.0, y) => MouseScrollDelta::LineDelta(y, 0.0),
        MouseScrollDelta::PixelDelta(position) if position.x == 0.0 => {
            MouseScrollDelta::PixelDelta(PhysicalPosition::new(position.y, 0.0))
        }
        _ => delta,
    }
}

// The cursor of an autoscroll points where the container moves on the axes of `bars`, and at rest shows those axes
fn pick_autoscroll_cursor(bars: [Option<Scrollbar>; 2], speed: [f64; 2]) -> CursorIcon {
    let sign = |axis: usize| match bars[axis] {
        Some(_) if speed[axis] < 0.0 => -1,
        Some(_) if speed[axis] > 0.0 => 1,
        _ => 0,
    };
    match [sign(HORIZONTAL), sign(VERTICAL)] {
        [0, -1] => CursorIcon::NResize,
        [1, -1] => CursorIcon::NeResize,
        [1, 0] => CursorIcon::EResize,
        [1, 1] => CursorIcon::SeResize,
        [0, 1] => CursorIcon::SResize,
        [-1, 1] => CursorIcon::SwResize,
        [-1, 0] => CursorIcon::WResize,
        [-1, -1] => CursorIcon::NwResize,
        _ => match bars {
            [Some(_), Some(_)] => CursorIcon::AllScroll,
            [Some(_), None] => CursorIcon::EwResize,
            _ => CursorIcon::NsResize,
        },
    }
}

// Whether `bar` can still move the way `speed` points
fn has_scroll_room(view: &View, bar: Scrollbar, speed: f64) -> bool {
    let offset = view.input.scrolls.find_offset(bar.id)[bar.axis];
    (speed < 0.0 && offset > 0) || (speed > 0.0 && offset < view.calculate_max_scroll(bar))
}

fn map_cursor_icon(cursor: u8) -> CursorIcon {
    match cursor {
        CURSOR_DEFAULT => CursorIcon::Default,
        CURSOR_POINTER => CursorIcon::Pointer,
        CURSOR_TEXT => CursorIcon::Text,
        CURSOR_COL_RESIZE => CursorIcon::ColResize,
        CURSOR_ROW_RESIZE => CursorIcon::RowResize,
        CURSOR_NWSE_RESIZE => CursorIcon::NwseResize,
        CURSOR_NESW_RESIZE => CursorIcon::NeswResize,
        CURSOR_MOVE => CursorIcon::Move,
        CURSOR_GRAB => CursorIcon::Grab,
        CURSOR_GRABBING => CursorIcon::Grabbing,
        CURSOR_CROSSHAIR => CursorIcon::Crosshair,
        CURSOR_NOT_ALLOWED => CursorIcon::NotAllowed,
        _ => CursorIcon::Default,
    }
}

// A View that takes another index before the next frame keeps only its own cut text trigger on the old anchor, so the next
// frame draws the tooltip of that View or none
#[derive(Copy, Clone)]
struct ShownCutTooltip {
    view_index: usize,
    anchor: u32,
}

#[derive(Copy, Clone)]
struct ClickSeries {
    pressed: Instant,
    position: [i16; 2],
    unit: TextUnit,
}

impl ClickSeries {
    fn is_near(&self, position: [i16; 2], near_px: i32) -> bool {
        (self.position.iter().zip(position)).all(|(&from, to)| i32::from(from.abs_diff(to)) <= near_px)
    }
}

// The speed of an autoscroll on each axis it moves, with the container it moves there, or the text input with focus
#[derive(Copy, Clone)]
struct ScrollVelocity {
    view_index: usize,
    axes: [Option<AxisVelocity>; 2],
    scrolls_field: bool,
}

// The bar an autoscroll moves on one axis, and its speed there in device pixels a second
#[derive(Copy, Clone)]
struct AxisVelocity {
    bar: Scrollbar,
    speed: f64,
}

/// The wheel target, a scroll container or the text area with focus, that keeps the wheel on both axes until `until`.
#[derive(Copy, Clone)]
struct WheelLatch {
    view_index: usize,
    id: u64,
    until: Instant,
}

#[rustfmt::skip]
struct WindowInput {
    pointer_x            : i16,
    pointer_y            : i16,
    pressed_shell_id     : u64,
    pending_shell_change : bool,
    pending_drop         : bool,
    has_left_window      : bool,
    pointer_buttons      : u8,
    /// The guest View that saw the buttons of `pointer_buttons` go down.
    pointer_guest_view   : Option<usize>,
    /// The press of a link of the Host, which its release over the same link with the same button follows.
    pending_link         : Option<LinkPress>,
}

#[derive(Clone, PartialEq, Eq)]
struct LinkPress {
    view_index: usize,
    id: u64,
    target: Result<String, TargetError>,
    button: MouseButton,
}

/// An address of the web or of mail that a link asked to open, which waits for the token of xdg-activation on Wayland.
struct PendingExternal {
    url: String,
    view_serial: u64,
    /// Whether the window asked for its token, so a pointer move while the token is on its way does not ask again.
    is_asked: bool,
}

struct ExternalFailure {
    view_serial: u64,
    line: String,
}

#[rustfmt::skip]
struct AddressPreview {
    text       : String,
    is_refused : bool,
    /// The box at the bottom left of the View, which moves the address preview to the right while the pointer is inside it.
    left_rect  : ClipRect,
    is_right   : bool,
    rect       : ClipRect,
}

struct ViewportSize {
    text: String,
    rect: ClipRect,
}

struct InlineJob {
    index: usize,
    job: RenderJob,
}

// Outcome of dispatching a View during frame assembly, tracking whether the frame awaits the dispatched job and whether
// rendering is deferred until image decodes are handed out
#[derive(Clone, Copy, Default)]
struct ViewDispatch {
    is_awaited: bool,
    defers_render: bool,
}

// A place past the end of the track, which the block of a hostile app can hold, reads as a key left to the page
fn find_slider_target([arrows, pages]: [u32; 2], logical_key: &Key) -> Option<u16> {
    let permille = match logical_key {
        Key::Named(NamedKey::ArrowLeft | NamedKey::ArrowDown) => arrows as u16,
        Key::Named(NamedKey::ArrowRight | NamedKey::ArrowUp) => (arrows >> 16) as u16,
        Key::Named(NamedKey::PageDown) => pages as u16,
        Key::Named(NamedKey::PageUp) => (pages >> 16) as u16,
        Key::Named(NamedKey::Home) => 0,
        Key::Named(NamedKey::End) => MAX_PERMILLE,
        _ => return None,
    };
    (permille <= MAX_PERMILLE).then_some(permille)
}

fn find_color_step(part: u32, logical_key: &Key) -> Option<[i16; 2]> {
    let Key::Named(key) = logical_key else {
        return None;
    };
    let end = MAX_PERMILLE as i16;
    let (step, is_vertical) = match key {
        NamedKey::ArrowLeft => (-COLOR_STEP, false),
        NamedKey::ArrowRight => (COLOR_STEP, false),
        NamedKey::Home => (-end, false),
        NamedKey::End => (end, false),
        NamedKey::ArrowUp => (COLOR_STEP, true),
        NamedKey::ArrowDown => (-COLOR_STEP, true),
        NamedKey::PageUp => (COLOR_PAGE_STEP, true),
        NamedKey::PageDown => (-COLOR_PAGE_STEP, true),
        _ => return None,
    };
    Some(if is_vertical && part == COLOR_FIELD_SQUARE {
        [0, -step]
    } else {
        [step, 0]
    })
}

fn find_pointer_button(button: MouseButton) -> Option<u8> {
    match button {
        MouseButton::Left => Some(POINTER_BUTTON_PRIMARY),
        MouseButton::Right => Some(POINTER_BUTTON_SECONDARY),
        MouseButton::Middle => Some(POINTER_BUTTON_MIDDLE),
        MouseButton::Back => Some(POINTER_BUTTON_BACK),
        MouseButton::Forward => Some(POINTER_BUTTON_FORWARD),
        MouseButton::Other(_) => None,
    }
}

// The margin pictures of the Views enter one of each View in turn from `first`, nearest first inside a View, so the
// nearest margin picture of every View comes before the far ones of the first
fn place_margin_turns(view_count: usize, first: usize, mut place: impl FnMut(usize, usize) -> bool) {
    for turn in 0.. {
        let mut has_placed = false;
        for step in 0..view_count {
            has_placed |= place((first + step) % view_count, turn);
        }
        if !has_placed {
            return;
        }
    }
}

fn is_modifier_key(key: &Key) -> bool {
    matches!(
        key,
        Key::Named(NamedKey::Shift | NamedKey::Control | NamedKey::Alt | NamedKey::Super)
    )
}

// A zoom key matches the character it types while the layout types ASCII there, as the = of a Czech layout on KeyCode
// Minus, and the physical key only under a character outside ASCII or a dead key
fn find_zoom_shortcut_id(logical_key: &Key, physical_key: PhysicalKey, active_view: u32) -> Option<u64> {
    let reset = item_id(ZOOM_RESET_ID_NAME, active_view);
    match logical_key {
        Key::Character(text) if text.is_ascii() => match text.as_str() {
            "+" | "=" => Some(ZOOM_IN),
            "-" => Some(ZOOM_OUT),
            "0" => Some(reset),
            _ => None,
        },
        Key::Named(_) => None,
        _ => match physical_key {
            PhysicalKey::Code(KeyCode::Equal | KeyCode::NumpadAdd) => Some(ZOOM_IN),
            PhysicalKey::Code(KeyCode::Minus | KeyCode::NumpadSubtract) => Some(ZOOM_OUT),
            PhysicalKey::Code(KeyCode::Digit0) => Some(reset),
            _ => None,
        },
    }
}

fn calculate_view_scale(view: &View, display_scale_permille: u16, default_zoom_pct: u16) -> u16 {
    let zoom_pct = view.zoom_pct().unwrap_or(default_zoom_pct);
    compose_scale(display_scale_permille, zoom_pct)
}

// A password field gives no selected text, so its Cut and Copy stay off
fn collect_edit_items(edit: &TextEdit, pastes_and_goes: bool) -> Vec<MenuEntry> {
    let can_change = !edit.is_read_only();
    let has_selection = edit.selected_text().is_some();
    let has_clipboard = read_clipboard().is_some_and(|text| !text.is_empty());
    let mut items = vec![
        MenuEntry::new(ITEM_UNDO, "Undo", edit.can_undo()),
        MenuEntry::new(ITEM_REDO, "Redo", edit.can_redo()),
        MENU_LINE,
        MenuEntry::new(ITEM_CUT, "Cut", can_change && has_selection),
        MenuEntry::new(ITEM_COPY, "Copy", has_selection),
        MenuEntry::new(ITEM_PASTE, "Paste", can_change && has_clipboard),
    ];
    if pastes_and_goes {
        items.push(MenuEntry::new(ITEM_PASTE_AND_GO, "Paste and go", has_clipboard));
    }
    items.push(MenuEntry::new(ITEM_SELECT_ALL, "Select all", !edit.text().is_empty()));
    items
}

// A cut writes the clipboard, so a read only field refuses it here, and `TextEdit` refuses the other changes
fn cut_selection(edit: &mut TextEdit) -> bool {
    let Some(text) = edit.selected_text().filter(|_| !edit.is_read_only()) else {
        return false;
    };
    write_clipboard(text);
    edit.delete_selection();
    true
}

fn paste_clipboard(edit: &mut TextEdit) -> bool {
    let Some(text) = read_clipboard().filter(|text| !text.is_empty()) else {
        return false;
    };
    edit.paste(&text);
    true
}

fn build_whole_selection(element_count: usize) -> Option<TextSelection> {
    let last = element_count.checked_sub(1)?;
    Some(TextSelection {
        anchor: TextPos {
            element_index: 0,
            byte_offset: 0,
        },
        focus: TextPos {
            element_index: last,
            byte_offset: usize::MAX,
        },
        element_count,
    })
}

fn is_bar_always_shown(view: &View, always_shows_address_bar: bool) -> bool {
    always_shows_address_bar || view.is_home_page()
}

fn format_viewport_size(w: impl Display, h: impl Display, scaling_pct: Option<u32>) -> String {
    match scaling_pct {
        Some(pct) => format!("{w} × {h} ({pct}% screen scaling)"),
        None => format!("{w} × {h}"),
    }
}

fn calculate_logical_viewport(view_rect: ClipRect, scale_permille: u16) -> [u16; 2] {
    [view_rect.width(), view_rect.height()]
        .map(|size| to_logical_size(size.into(), scale_permille).min(u16::MAX.into()) as u16)
}

fn calculate_body_rect(window_w: u32, window_h: u32, bar_height: u16, scale_permille: u16) -> ClipRect {
    let bar_h = to_device_px(bar_height.into(), scale_permille);
    let body_h = window_h.saturating_sub(bar_h);
    ClipRect::from_viewport(0, clamp_to_i32(bar_h), clamp_to_i32(window_w), clamp_to_i32(body_h))
}

fn clamp_to_i32(value: u32) -> i32 {
    i32::try_from(value).unwrap_or(i32::MAX)
}

fn pick_frame_cause(
    has_resized: bool,
    input: Option<&'static str>,
    has_rendered_guest: bool,
    has_scrolled: bool,
) -> &'static str {
    match input {
        _ if has_resized => "resize",
        Some(kind) => kind,
        None if has_rendered_guest => "guest",
        None if has_scrolled => "scroll",
        None => "other",
    }
}

fn names_same_entry(typed: &ViewAddress, current: &ViewAddress) -> bool {
    match (typed, current) {
        (
            ViewAddress::Guest(GuestAddress::File { path, route }),
            ViewAddress::Guest(GuestAddress::File {
                path: current_path,
                route: current_route,
            }),
        ) => {
            let mut with_suffix = path.as_os_str().to_os_string();
            with_suffix.push(NAK_FILE_SUFFIX);
            let is_missing = fs::metadata(path).is_err_and(|error| error.kind() == io::ErrorKind::NotFound);
            let opens_with_suffix = Path::new(&with_suffix) == current_path && is_missing;
            route == current_route && (path == current_path || opens_with_suffix)
        }
        (
            ViewAddress::Guest(GuestAddress::File { path, route }),
            ViewAddress::Guest(GuestAddress::Folder {
                folder,
                route: current_route,
            }),
        ) => path == folder && route == current_route,
        (
            ViewAddress::Guest(GuestAddress::File { path, .. }),
            ViewAddress::Guest(GuestAddress::Document { folder, route }),
        ) => *path == find_document_path(folder, route),
        _ => typed == current,
    }
}

#[cfg(test)]
mod tests;
