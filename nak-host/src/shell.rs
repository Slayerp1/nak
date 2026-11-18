//! Tabbed and split window chrome built on `nak_ui` over its own `LayoutSolver`.
//! Routes window input across tabs, panes, address editing, drags, and guest input capture, schedules guest render jobs across the main thread and workers up to a frame deadline, solves every visible `View` into the shared frame slot, and appends the shell and DevTools primitives into the same draw call.
#![forbid(unsafe_code)]

use std::array;
use std::borrow::Cow;
use std::mem;
use std::path::Path;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use winit::dpi::PhysicalPosition;
use winit::event::{Ime, KeyEvent, MouseButton, MouseScrollDelta};
use winit::event_loop::EventLoopProxy;
use winit::keyboard::{Key, KeyCode, ModifiersState, NamedKey, PhysicalKey};
use winit::window::CursorIcon;

use crate::atlas::{Atlas, BakedAtlas};
use crate::fetch::{LoadPayload, LoadResult, RemoteAddress, WakeProxy};
use crate::layout::{
    ClipRect, FocusedField, FontAtlas, LayoutSolveResult, LayoutSolver, TextPos, TextSelection,
    measure_text_width,
};
use crate::os_startup::{read_clipboard, write_clipboard};
use crate::pages::{DISABLED_ALPHA, HostPage, find_settings_action};
use crate::renderer::FrameSlot;
use crate::scroll::{Glide, WheelStep};
use crate::settings::{CloseLastView, SettingsState};
use crate::text_edit::{TextEdit, TextUnit, extend_unit_selection, find_unit_range};
use crate::view::{BarReveal, FrameTimings, Guest, RenderJob, View, calculate_elapsed_us};
use capture::Capture;
use devtools::{
    DEVTOOLS_TABS, DevTools, DevToolsTab, ENGINE, InspectedElement, PRESENT_MODE, write_devtools,
    write_inspector_boxes,
};
use nak_abi::{
    FRAME_HOVER_IDS, FRAME_INPUT_HAS_CAPTURE, FRAME_INPUT_TEXT_EDITED, FRAME_INPUT_TEXT_SUBMITTED,
    FrameContext, GpuPrimitive, ICON_CLOSE, ICON_DEVTOOLS, ICON_MENU, ICON_NEW_VIEW, ICON_RELOAD,
    ICON_SPLIT,
};
use nak_ui::{
    BADGE_FONT_SIZE, BADGE_PADDING_X, BUTTON_HEIGHT, PILL_FONT_SIZE, PILL_MIN_WIDTH, Style, Theme,
    Tone, Ui, Variant, calculate_pill_label_width, id, id_idx, pick_icon_text, with_alpha,
};
use tab::{MAX_VIEWS, Tab};
use workers::RenderWorkers;

mod capture;
mod devtools;
mod tab;
mod workers;

pub const MIN_RENDER_DEADLINE: Duration = Duration::from_micros(1500);
const BAR_HEIGHT: u16 = 36;
const BAR_PADDING_X: u16 = 4;
const BAR_PADDING_Y: u16 = (BAR_HEIGHT - BUTTON_HEIGHT) / 2;
const BAR_GAP: u16 = 4;
const REVEAL_ZONE_PX: u16 = BAR_HEIGHT / 2;
const BAR_REVEAL_DURATION: Duration = Duration::from_millis(2500);
const TAB_ROW_BUTTONS: u32 = 6;
const TAB_ROW_GAPS: u32 = 7;
const PILL_MAX_WIDTH: u32 = 220;
const NEW_TAB_FONT_PX: u16 = 24;
const BODY_PADDING: u16 = 8;
const BANNER_GAP: u16 = 8;
const DIVIDER_BAND_PX: u16 = 8;
const DIVIDER_LINE_PX: u16 = 2;
const SCROLLBAR_BAND_PX: u16 = 14;
const SCROLLBAR_THUMB_PX: u16 = 6;
const SCROLLBAR_HOT_THUMB_PX: u16 = 10;
const SCROLLBAR_REST_ALPHA: u8 = 0x80;
const ABOUT_WIDTH: u16 = 320;
const ABOUT_PADDING: u16 = 12;
const MENU_WIDTH: u16 = 160;
const MENU_PADDING: u16 = 4;
const MENU_GAP: u16 = 2;
const MENU_FONT_PX: u16 = 16;
const WARNING_DOT_PX: u16 = 8;
const BAR_DOT_INSET: u16 = 4;
const MENU_DOT_INSET: u16 = 12;
const NO_POINTER: i16 = -1;
const MULTI_CLICK_TIME: Duration = Duration::from_millis(500);
const MULTI_CLICK_DISTANCE_PX: u16 = 4;
const RESIZE_REPEAT_INTERVAL: Duration = Duration::from_millis(120);
const EDGE_SCROLL_BELT_PX: u16 = 20;
const EDGE_SCROLL_SPEED_PER_PX: f64 = 20.0;
const MAX_AUTO_SCROLL_STEP: Duration = Duration::from_millis(50);
const AUTOSCROLL_DEADZONE_PX: u16 = 15;
const AUTOSCROLL_EXPONENT: f64 = 2.2;
const AUTOSCROLL_SPEED_FACTOR: f64 = 0.02;
const AUTOSCROLL_RING_PX: u16 = 22;
const AUTOSCROLL_DOT_PX: u16 = 4;
const SCROLL_FONT_PX: u16 = 16;
const SCROLL_LINES_PER_NOTCH: f32 = 3.0;
const SWIPE_WINDOW: Duration = Duration::from_millis(80);
const TRACK_REPEAT_DELAY: Duration = Duration::from_millis(350);
const TRACK_REPEAT_INTERVAL: Duration = Duration::from_millis(80);
const SHELL_PRIMITIVES: usize = 16384;
const RENDER_DEADLINE_MARGIN: Duration = Duration::from_millis(1);
const HELD_REPLACE_RATIO: f64 = 1.5;
const CAPTURE_HINT: &str = "Hold Esc to release the mouse";
const PILL_TITLE_SEPARATOR: &str = " | ";
const PILL_TITLE_CUT: &str = "..";
const TAB_ID_NAME: &str = "tab";
const TAB_CLOSE_ID_NAME: &str = "tab_close";
const RELOAD_VIEW_ID_NAME: &str = "reload_view";
const ADDRESS_ID_NAME: &str = "address";
const BAR_RELOAD_ID_NAME: &str = "bar_reload";
const VIEW_CLOSE_ID_NAME: &str = "view_close";
const SELECT_VIEW_ID_NAME: &str = "select_view";
const RESUME_ID_NAME: &str = "resume";
const SCROLLBAR_ID_NAME: &str = "scrollbar";
const MENU: u64 = id("menu");
const OPEN_ABOUT: u64 = id("open_about");
const OPEN_LICENSES: u64 = id("open_licenses");
const OPEN_SETTINGS: u64 = id("open_settings");
const MENU_DEVTOOLS: u64 = id("menu_devtools");
const NEW_TAB: u64 = id("new_tab");
const NEW_VIEW: u64 = id("new_view");
const SPLIT: u64 = id("split");
const PREVIOUS_SPLIT: u64 = id("previous_split");
const OPEN_IN_NEW_TAB: u64 = id("open_in_new_tab");
const OPEN_IN_NEW_VIEW: u64 = id("open_in_new_view");
const DEVTOOLS: u64 = id("devtools");
const CLOSE: u64 = id("close");
const DIVIDER_X: u64 = id("divider_x");
const DIVIDER_Y: u64 = id("divider_y");
const DIVIDER_X2: u64 = id("divider_x2");
const DIVIDER_CROSS: u64 = id("divider_cross");
// @INVARIANT The order follows the divider slots of the Tab, so the index of a band id here is its slot
const DIVIDERS: [u64; 4] = [DIVIDER_X, DIVIDER_Y, DIVIDER_X2, DIVIDER_CROSS];
const DISMISS_OPEN_ERROR: u64 = id("dismiss_open_error");
const ABOUT_CLOSE: u64 = id("about_close");
// These four ids give the shell hit test a nonzero id over the window bar, the View bars, the menu and the About box, which keeps hover and clicks away from the View underneath, and no code compares them. A banner carries the id the UI builder gives every banner
const BAR: u64 = id("bar");
const VIEW_BAR: u64 = id("view_bar");
const MENU_PANEL: u64 = id("menu_panel");
const ABOUT_PANEL: u64 = id("about_panel");
const BAR_STYLE: Style = Style::new()
    .row()
    .center_cross()
    .expand_w()
    .h(BAR_HEIGHT)
    .pad_xy(BAR_PADDING_X, BAR_PADDING_Y)
    .gap(BAR_GAP);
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

#[rustfmt::skip]
pub struct Shell {
    tabs                  : Vec<Tab>,
    active                : usize,
    next_serial           : u32,
    shell_solver          : LayoutSolver,
    input                 : WindowInput,
    modifiers             : ModifiersState,
    mode                  : Mode,
    revealed_view         : Option<usize>,
    exit_requested        : bool,
    menu_visible          : bool,
    about_visible         : bool,
    devtools              : DevTools,
    started               : Instant,
    shell_hot_id          : u64,
    pointer_view          : Option<usize>,
    body_rect             : ClipRect,
    shell_selection       : Option<TextSelection>,
    clicks                : Option<ClickSeries>,
    auto_scrolled_at      : Option<Instant>,
    has_auto_scrolled     : bool,
    glided_at             : Option<Instant>,
    divider_stepped_at    : Option<Instant>,
    scroll_line_px        : f32,
    settings              : SettingsState,
    fractional_wheel_at   : Option<Instant>,
    load_sender           : Sender<LoadResult>,
    loads                 : Receiver<LoadResult>,
    wake                  : WakeProxy,
    workers               : RenderWorkers,
    held                  : Option<HeldJob>,
    render_deadline       : Option<Duration>,
    awaits_opening_frames : bool,
    has_adopted_job       : bool,
    deadline_wait_us      : f64,
    advanced_us           : u64,
}

impl Shell {
    pub fn new(view: View) -> Self {
        let (load_sender, loads) = mpsc::channel();
        let wake: WakeProxy = Arc::new(Mutex::new(None));
        Self {
            tabs: vec![Tab::new(0, view)],
            active: 0,
            next_serial: 1,
            shell_solver: LayoutSolver::new(),
            input: WindowInput {
                mouse_x: NO_POINTER,
                mouse_y: NO_POINTER,
                clicked_shell_id: 0,
                pressed_shell_id: 0,
                pending_shell_change: false,
                pending_drop: false,
                has_left_window: false,
            },
            modifiers: ModifiersState::default(),
            mode: Mode::Idle,
            revealed_view: None,
            exit_requested: false,
            menu_visible: false,
            about_visible: false,
            devtools: DevTools::new(),
            started: Instant::now(),
            shell_hot_id: 0,
            pointer_view: None,
            body_rect: ClipRect::default(),
            shell_selection: None,
            clicks: None,
            auto_scrolled_at: None,
            has_auto_scrolled: false,
            glided_at: None,
            divider_stepped_at: None,
            scroll_line_px: BakedAtlas.line_height(SCROLL_FONT_PX) as f32,
            settings: SettingsState::default(),
            fractional_wheel_at: None,
            load_sender,
            loads,
            workers: RenderWorkers::new(Arc::clone(&wake)),
            wake,
            held: None,
            render_deadline: None,
            awaits_opening_frames: false,
            has_adopted_job: false,
            deadline_wait_us: 0.0,
            advanced_us: 0,
        }
    }

    pub fn open_remote(remote: RemoteAddress) -> Self {
        let mut shell = Self::new(View::from_page(HostPage::Home));
        let view = View::open_remote(remote, &shell.load_sender, &shell.wake);
        shell.tabs[0].views[0] = view;
        shell
    }

    pub fn install_wake(&self, proxy: EventLoopProxy<()>) {
        *self.wake.lock().unwrap_or_else(PoisonError::into_inner) = Some(proxy);
    }

    pub fn set_render_deadline(&mut self, deadline: Option<Duration>) {
        self.render_deadline = deadline;
    }

    pub fn set_settings(&mut self, settings: SettingsState) {
        self.settings = settings;
    }

    pub fn refresh_settings(&mut self) -> bool {
        let has_settings_page =
            (self.tabs.iter()).any(|tab| tab.views.iter().any(View::is_settings_page));
        let has_read_file = self.settings.read_changed_file();
        let has_new_reports = has_settings_page && self.settings.scan_crash_reports();
        let has_new_registration = has_settings_page && self.settings.refresh_registration();
        let has_changed = has_read_file || has_new_reports || has_new_registration;
        if has_changed {
            self.rebuild_from_settings();
        }
        has_changed
    }

    // @PERF Only a frame that adopted a job sets the deadline, because a frame that drew from the solve cache has almost no rest and would hand a guest with a heavy solve a deadline it misses every second frame
    pub fn update_render_deadline(&mut self, frame_us: f64, gpu_us: f64, refresh_period: Duration) {
        self.devtools.refresh_period = Some(refresh_period);
        if !self.has_adopted_job || self.render_deadline.is_none() {
            return;
        }
        let rest_us = (frame_us - self.deadline_wait_us).max(0.0) + gpu_us;
        let rest_of_frame = Duration::from_secs_f64(rest_us / 1e6);
        let needed = rest_of_frame + RENDER_DEADLINE_MARGIN;
        let period_ns = refresh_period.as_nanos().max(1);
        let refreshes = (needed + MIN_RENDER_DEADLINE)
            .as_nanos()
            .div_ceil(period_ns)
            .max(1) as u32;
        let deadline = (refresh_period * refreshes).saturating_sub(needed);
        self.render_deadline = Some(deadline.max(MIN_RENDER_DEADLINE));
    }

    pub fn apply_loads(&mut self, window_w: u32, window_h: u32) -> bool {
        let mut applied = self.receive_arrivals();
        while let Ok(result) = self.loads.try_recv() {
            for tab_index in 0..self.tabs.len() {
                let views = &mut self.tabs[tab_index].views;
                let Some(view_index) = views
                    .iter()
                    .position(|view| view.holds_load_ticket(result.ticket))
                else {
                    continue;
                };
                match result.payload {
                    LoadPayload::Image(outcome) => {
                        let view = &mut views[view_index];
                        view.finish_load(outcome);
                        if self.settings.values.fetches_symbols_on_load {
                            view.request_symbol_table(&self.load_sender, &self.wake);
                        }
                        if tab_index == self.active {
                            self.send_view_opening_frame(view_index, window_w, window_h);
                        }
                    }
                    LoadPayload::Symbol(table) => views[view_index].finish_symbol_table(table),
                }
                applied = true;
                break;
            }
        }
        applied
    }

    pub fn has_loading_view(&self) -> bool {
        self.tabs.iter().any(|tab| {
            tab.views
                .iter()
                .any(|view| view.is_loading() || view.is_opening())
        })
    }

    pub fn has_redraw_request(&self) -> bool {
        let clock_us = self.calculate_clock_us(Instant::now());
        self.has_auto_scrolled
            || self.has_auto_scroll_room()
            || self.has_active_glide()
            || (0..self.get_tab().views.len()).any(|index| {
                let view = self.get_view(index);
                view.has_returned_job()
                    || (!view.is_in_flight()
                        && (view.is_redraw_due(clock_us) || self.has_unsent_input(index)))
            })
    }

    // @PERF An animating View paces every frame before its redraw time arrives too, so pointer moves between tics still wait for composition and never present at the mouse polling rate
    pub fn paces_redraw(&self) -> bool {
        self.has_auto_scrolled
            || self.has_auto_scroll_room()
            || self.has_active_glide()
            || (0..self.get_tab().views.len())
                .any(|index| self.get_view(index).is_animating() || self.has_unsent_input(index))
    }

    pub fn has_capture(&self) -> bool {
        self.get_capture().is_some()
    }

    pub fn get_title(&self) -> Cow<'_, str> {
        self.get_active_view().get_title()
    }

    pub fn render_opening_frame(&mut self, window_w: u32, window_h: u32) {
        let index = self.get_tab().active_view;
        if let Some(job) = self.dispatch_view_opening_frame(index, window_w, window_h) {
            let job = self.get_view_mut(index).run_held_job(job);
            self.adopt_view_job(index, job);
        }
    }

    pub fn step_auto_scroll(&mut self, now: Instant) {
        self.has_auto_scrolled = false;
        let Some(velocity) = self.find_auto_scroll() else {
            self.auto_scrolled_at = None;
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
        let elapsed = self.auto_scrolled_at.map_or(Duration::ZERO, |previous| {
            now.duration_since(previous).min(MAX_AUTO_SCROLL_STEP)
        });
        self.auto_scrolled_at = Some(now);
        let [mouse_x, mouse_y] = [self.input.mouse_x, self.input.mouse_y].map(i32::from);
        let Some(view) = self.get_tab_mut().views.get_mut(velocity.view_index) else {
            return;
        };
        view.input.scroll_remainder += velocity.speed * elapsed.as_secs_f64();
        let whole = view.input.scroll_remainder.trunc();
        view.input.scroll_remainder -= whole;
        let delta_px = -(whole as i32);
        self.has_auto_scrolled = if velocity.scrolls_field {
            view.place_field_caret(mouse_x, mouse_y, None);
            view.scroll_field_by(delta_px)
        } else {
            view.input.glide = Glide::default();
            view.scroll_by(delta_px)
        };
    }

    pub fn step_scroll_glides(&mut self, now: Instant) {
        if !self.has_active_glide() {
            self.glided_at = None;
            return;
        }
        let elapsed = self.glided_at.map_or(Duration::ZERO, |previous| {
            now.duration_since(previous).min(MAX_AUTO_SCROLL_STEP)
        });
        for view in &mut self.get_tab_mut().views {
            view.step_glides(elapsed);
        }
        self.glided_at = Some(now);
    }

    pub fn render_frame(&mut self, slot: &mut FrameSlot<'_>) -> ShellFrame {
        if self.exit_requested {
            return EXIT_FRAME;
        }
        let clock_us = self.calculate_clock_us(Instant::now());
        if self.input.has_left_window && !matches!(self.mode, Mode::Dragging(_)) {
            self.input.has_left_window = false;
            self.record_pointer_left();
        }
        let window_w = slot.viewport_w;
        let window_h = slot.viewport_h;
        self.input.pending_drop = false;
        self.body_rect = calculate_body_rect(window_w, window_h);
        self.shell_hot_id = self.find_shell_hot_id();
        let rerun_us = if mem::take(&mut self.input.pending_shell_change) {
            self.solve_shell_hit_test(window_w, window_h)
        } else {
            0.0
        };
        let clicked_shell_id = mem::take(&mut self.input.clicked_shell_id);
        let pointer_view = self.find_pointer_view(self.shell_hot_id);
        self.pointer_view = pointer_view;

        let rects = self.calculate_view_rects();
        let view_capacity = slot.primitives.len() - SHELL_PRIMITIVES;
        let mut atlas = Atlas::new(&mut *slot.atlas_dynamic, slot.atlas_dynamic_base);
        let mut view_primitives = 0;
        let mut view_dropped = 0;
        let view_count = self.get_tab().views.len();
        let active_view = self.get_tab().active_view;
        self.devtools.timings.solve_us = 0.0;
        self.devtools.timings.views_solve_us = 0.0;
        self.devtools.timings.views = view_count;
        self.workers.start_frame();
        self.has_adopted_job = false;
        self.deadline_wait_us = 0.0;
        self.receive_arrivals();
        let awaits_opening_frames = mem::take(&mut self.awaits_opening_frames);
        let mut awaited = [false; MAX_VIEWS];
        for (index, &view_rect) in rects.iter().enumerate().take(view_count) {
            awaited[index] =
                self.dispatch_view_render(index, view_rect, pointer_view == Some(index), clock_us);
            // @INVARIANT Only a frame after a handler that sent an opening frame waits for opening frames, so an init past the deadline holds up no frame that other panes or input cause
            if awaits_opening_frames && self.get_view(index).is_opening() {
                awaited[index] = true;
                self.workers.arm_deadline(self.render_deadline);
            }
        }
        self.wait_for_view_jobs(awaited, true);
        let mut is_view_hot_pressable = false;
        for (index, &view_rect) in rects.iter().enumerate().take(view_count) {
            let has_pointer = pointer_view == Some(index);
            let solved = self.update_view(
                index,
                view_rect,
                has_pointer,
                index == active_view,
                &mut atlas,
                &mut slot.primitives[view_primitives..view_capacity],
            );
            view_primitives += solved.emitted_primitives;
            view_dropped += solved.dropped_primitives;
            is_view_hot_pressable |= has_pointer && solved.is_hot_pressable;
        }
        self.release_lost_capture();
        self.end_lost_autoscroll();
        self.update_inspected_element();

        let shell_started = Instant::now();
        self.build_shell_ui(window_w, clicked_shell_id);
        let shell_solved =
            self.solve_shell(window_w, window_h, &mut slot.primitives[view_primitives..]);
        self.shell_hot_id = shell_solved.hot_id;
        let total_primitives = view_primitives + shell_solved.emitted_primitives;
        let timings = &mut self.devtools.timings;
        timings.shell_us = rerun_us + calculate_elapsed_us(shell_started);
        timings.total_primitives = total_primitives;
        timings.dropped_primitives = view_dropped + shell_solved.dropped_primitives;
        timings.atlas_used_bytes = atlas.get_used_bytes();
        timings.atlas_slot_bytes = slot.atlas_dynamic.len();
        ShellFrame {
            primitive_count: total_primitives,
            exit_requested: false,
            cursor: self.pick_cursor_icon(is_view_hot_pressable || shell_solved.is_hot_pressable),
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
        frame_started: Instant,
    ) -> bool {
        let timings = &mut self.devtools.timings;
        timings.record_submit_us = record_submit_us;
        timings.gpu_us = gpu_us;
        timings.frame_us = frame_us;
        timings.wait_us = wait_us;
        timings.present_mode = present_mode;
        timings.resizes = resizes;
        timings.frames_presented = frames_presented;
        self.devtools.add_frame(frame_started)
    }

    pub fn record_gpu(&mut self, name_of_gpu: &str, driver_info: &str) {
        self.devtools.name_of_gpu = name_of_gpu.to_owned();
        self.devtools.driver_info = driver_info.to_owned();
    }

    pub fn record_pointer(&mut self, position: PhysicalPosition<f64>) -> bool {
        let mouse_x = position.x.clamp(i16::MIN.into(), i16::MAX.into()) as i16;
        let mouse_y = position.y.clamp(i16::MIN.into(), i16::MAX.into()) as i16;
        self.input.has_left_window = false;
        if let Mode::Captured(capture) = &mut self.mode {
            capture.hidden_pointer = [mouse_x, mouse_y];
            return false;
        }
        if [mouse_x, mouse_y] == [self.input.mouse_x, self.input.mouse_y] {
            return false;
        }
        self.input.mouse_x = mouse_x;
        self.input.mouse_y = mouse_y;
        match self.mode {
            Mode::Dragging(Drag::Divider(divider)) => return self.move_divider(divider),
            Mode::Dragging(Drag::Scrollbar {
                view_index,
                start_y,
                start_scroll_y,
            }) => return self.move_scroll_thumb(view_index, start_y, start_scroll_y),
            Mode::Dragging(Drag::Text {
                view_index,
                unit,
                origin,
                ..
            }) => {
                let is_past_click = self
                    .clicks
                    .is_none_or(|clicks| !clicks.is_near([mouse_x, mouse_y]));
                if let Mode::Dragging(Drag::Text { has_moved, .. }) = &mut self.mode {
                    *has_moved |= is_past_click;
                }
                let selected = self.select_text_to_pointer(view_index, unit, Some(origin));
                return selected || self.has_auto_scroll_room() || self.has_hover_changed();
            }
            Mode::Dragging(Drag::Autoscroll { origin, .. }) => {
                let is_past_deadzone = (origin.iter().zip([mouse_x, mouse_y]))
                    .any(|(&from, to)| from.abs_diff(to) > AUTOSCROLL_DEADZONE_PX);
                if let Mode::Dragging(Drag::Autoscroll {
                    moved_past_deadzone,
                    ..
                }) = &mut self.mode
                {
                    *moved_past_deadzone |= is_past_deadzone;
                }
                return true;
            }
            Mode::Dragging(Drag::Field { view_index }) => {
                let view = self.get_view_mut(view_index);
                return view.place_field_caret(mouse_x.into(), mouse_y.into(), None);
            }
            Mode::EditingAddress {
                is_dragging: true, ..
            } => return self.place_address_caret(None),
            _ => {}
        }
        let reveal_changed = self.update_bar_reveal();
        let hover_changed = self.has_hover_changed();
        self.update_inspected_element() || hover_changed || reveal_changed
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
        self.input.mouse_x = NO_POINTER;
        self.input.mouse_y = NO_POINTER;
        let bar_closed = self.revealed_view.take().is_some();
        self.has_hover_changed() || bar_closed
    }

    pub fn record_mouse_motion(&mut self, delta_x: f64, delta_y: f64) -> bool {
        match &mut self.mode {
            Mode::Captured(capture) => capture.record_motion(delta_x, delta_y),
            _ => false,
        }
    }

    pub fn apply_mouse_button(
        &mut self,
        button: MouseButton,
        is_pressed: bool,
        now: Instant,
        window_w: u32,
        window_h: u32,
    ) -> bool {
        if let Mode::Captured(capture) = &mut self.mode {
            return capture.apply_mouse_button(button, is_pressed);
        }
        // @INVARIANT A left release drops every pressed id before a drag can take the release, so an autoscroll that began under a held button leaves no element painted as pressed
        let was_pressed = button == MouseButton::Left && !is_pressed && self.release_pressed_ids();
        if let Mode::Dragging(Drag::Autoscroll {
            moved_past_deadzone,
            ..
        }) = self.mode
        {
            let ends = is_pressed || (button == MouseButton::Middle && moved_past_deadzone);
            return (ends && self.end_autoscroll()) || was_pressed;
        }
        if is_pressed && button != MouseButton::Left {
            self.clicks = None;
        }
        match (button, is_pressed) {
            (MouseButton::Left, true) => {
                let unit = self.record_click(now);
                self.press_left_button(unit, now, window_w, window_h);
                true
            }
            (MouseButton::Left, false) => self.end_drag() || was_pressed,
            (MouseButton::Middle, true) => {
                self.close_tab_under_pointer(window_w, window_h) || self.start_autoscroll()
            }
            _ => false,
        }
    }

    pub fn apply_focus_loss(&mut self) -> bool {
        self.clicks = None;
        let was_pressed = self.release_pressed_ids();
        let ended_drag = self.end_drag();
        self.release_capture() || ended_drag || was_pressed
    }

    pub fn record_modifiers(&mut self, modifiers: ModifiersState) {
        self.modifiers = modifiers;
    }

    // A whole LineDelta inside SWIPE_WINDOW of a fractional one belongs to the same touchpad swipe, because a quick swipe on Windows also sends packets of whole lines
    pub fn scroll(&mut self, delta: MouseScrollDelta, now: Instant) -> bool {
        if let Mode::Captured(capture) = &mut self.mode {
            return capture.record_wheel(delta, SCROLL_LINES_PER_NOTCH * self.scroll_line_px);
        }
        if self.end_autoscroll() {
            return true;
        }
        let shell_hot_id = self.find_shell_hot_id();
        let Some(index) = self
            .find_pointer_view(shell_hot_id)
            .or_else(|| self.find_view_index(SCROLLBAR_ID_NAME, shell_hot_id))
        else {
            return false;
        };
        let [mouse_x, mouse_y] = [self.input.mouse_x, self.input.mouse_y].map(i32::from);
        let (wheel_px, is_notch) = match delta {
            MouseScrollDelta::LineDelta(_, lines) => {
                let is_fractional = lines.fract() != 0.0;
                let is_swipe = is_fractional
                    || self
                        .fractional_wheel_at
                        .is_some_and(|at| now.duration_since(at) < SWIPE_WINDOW);
                if is_fractional {
                    self.fractional_wheel_at = Some(now);
                }
                (self.calculate_wheel_px(index, lines), !is_swipe)
            }
            MouseScrollDelta::PixelDelta(position) => (position.y, false),
        };
        let delta_px = if is_notch {
            wheel_px as i32
        } else {
            let input = &mut self.get_view_mut(index).input;
            input.scroll_remainder += wheel_px;
            let whole = input.scroll_remainder.trunc();
            input.scroll_remainder -= whole;
            whole as i32
        };
        if delta_px == 0 {
            return false;
        }
        if is_notch && self.settings.values.scroll.is_smooth {
            self.start_glide_clock(now);
            return self
                .get_view_mut(index)
                .glide_by_wheel(delta_px, mouse_x, mouse_y);
        }
        self.get_view_mut(index)
            .scroll_by_wheel(delta_px, mouse_x, mouse_y)
    }

    pub fn apply_key_press(&mut self, event: &KeyEvent, window_w: u32, window_h: u32) -> bool {
        if let Mode::Captured(capture) = &mut self.mode
            && event.logical_key != Key::Named(NamedKey::F12)
        {
            let text = event.text.as_deref().unwrap_or_default();
            let is_typed = !event.repeat && capture.record_text(text);
            return capture.apply_key(event.physical_key, true, event.repeat) || is_typed;
        }
        if event.logical_key == Key::Named(NamedKey::Escape) && self.end_autoscroll() {
            return true;
        }
        let is_shortcut = self.modifiers.control_key() && !self.modifiers.alt_key();
        if !event.repeat && is_shortcut && is_letter_key(event, "c", KeyCode::KeyC) {
            if let Some(text) = self.collect_text_to_copy() {
                write_clipboard(&text);
            }
            return false;
        }
        if !event.repeat && is_shortcut && is_letter_key(event, "a", KeyCode::KeyA) {
            self.select_all_text();
            return true;
        }
        if let Some(moved) =
            self.apply_divider_key(event.physical_key, event.repeat, Instant::now())
        {
            self.input.pending_shell_change |= moved;
            return moved;
        }
        let shortcut_id = self.find_shortcut_id(event, is_shortcut);
        let changes_shell = if event.repeat {
            false
        } else if let Some(id) = shortcut_id {
            self.apply_shell_action(id, window_w, window_h)
        } else {
            match &event.logical_key {
                Key::Named(NamedKey::Enter) if self.get_address_edit().is_some() => {
                    self.open_address(window_w, window_h);
                    true
                }
                Key::Named(NamedKey::Escape)
                    if self.menu_visible || self.get_address_edit().is_some() =>
                {
                    self.menu_visible = false;
                    self.close_address_edit();
                    true
                }
                _ => false,
            }
        };
        if changes_shell {
            self.input.pending_shell_change = true;
            return true;
        }
        if shortcut_id.is_some() {
            return false;
        }
        if self.apply_field_key(&event.logical_key, is_shortcut) {
            return true;
        }
        let extends_selection = self.modifiers.shift_key();
        self.edit_focused_text(|edit| {
            Self::apply_text_key(edit, event, is_shortcut, extends_selection)
        }) || self.apply_scroll_key(&event.logical_key, Instant::now())
    }

    pub fn apply_key_release(&mut self, event: &KeyEvent) -> bool {
        self.apply_captured_key(event.physical_key, false, event.repeat)
    }

    pub fn apply_ime(&mut self, ime: &Ime) -> bool {
        self.edit_focused_text(|edit| edit.apply_ime(ime))
    }

    pub fn find_ime_focus(&self) -> Option<ImeFocus> {
        let tab = self.get_tab();
        let field_id = match &self.mode {
            Mode::EditingAddress { .. } => id_idx(ADDRESS_ID_NAME, tab.active_view as u32),
            Mode::Captured(_) => return None,
            Mode::Idle | Mode::Dragging(_) => tab.get_active_view().input.field_edit.as_ref()?.id,
        };
        Some(ImeFocus {
            tab_serial: tab.serial,
            view_index: tab.active_view,
            field_id,
        })
    }

    pub fn find_ime_caret(&self) -> Option<ClipRect> {
        match &self.mode {
            Mode::EditingAddress { .. } => self.shell_solver.get_caret_rect(),
            _ => self.get_active_view().get_solver().get_caret_rect(),
        }
    }

    pub fn advance_deadlines(&mut self, now: Instant) -> bool {
        let now_us = self.calculate_clock_us(now);
        let advanced_us = mem::replace(&mut self.advanced_us, now_us);
        // @INVARIANT A timed redraw fires once when the clock crosses it, because a minimized window draws no frame to clear a due redraw and a level check here would spin the event loop
        let redraw_passed = self
            .collect_redraw_times()
            .any(|redraw_at_us| advanced_us < redraw_at_us && redraw_at_us <= now_us);
        let escape_deadline = self
            .get_capture()
            .and_then(|capture| capture.escape_deadline);
        let released =
            escape_deadline.is_some_and(|deadline| now >= deadline) && self.release_capture();
        let track_stepped = self.advance_scrollbar_track(now);
        let mut bar_closed = false;
        for index in 0..self.get_tab().views.len() {
            let is_pointer_in_bar = self.is_pointer_in_bar(index);
            let view = self.get_view_mut(index);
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
        released || track_stepped || bar_closed || redraw_passed
    }

    pub fn get_next_deadline(&self) -> Option<Instant> {
        let escape_deadline = self
            .get_capture()
            .and_then(|capture| capture.escape_deadline);
        let track_step = match self.mode {
            Mode::Dragging(Drag::ScrollbarTrack { next_step_at, .. }) => next_step_at,
            _ => None,
        };
        let bar_deadlines = self
            .get_tab()
            .views
            .iter()
            .filter_map(|view| match view.bar_reveal {
                BarReveal::Until(deadline) => Some(deadline),
                BarReveal::None | BarReveal::Pending => None,
            });
        // @SECURITY A guest time near the end of the u64 range gives no wake and no overflow panic
        let redraw_wakes = self
            .collect_redraw_times()
            .filter(|&redraw_at_us| redraw_at_us > self.advanced_us)
            .filter_map(|redraw_at_us| {
                self.started
                    .checked_add(Duration::from_millis(redraw_at_us.div_ceil(1000)))
            });
        escape_deadline
            .into_iter()
            .chain(track_step)
            .chain(bar_deadlines)
            .chain(redraw_wakes)
            .min()
    }

    pub fn open_dropped_file(&mut self, path: &Path, window_w: u32, window_h: u32) {
        let is_first_file = !mem::replace(&mut self.input.pending_drop, true);
        self.input.pending_shell_change = true;
        self.release_capture();
        self.revealed_view = None;
        self.body_rect = calculate_body_rect(window_w, window_h);
        let body_rect = self.body_rect;
        let mouse_x = i32::from(self.input.mouse_x);
        let mouse_y = i32::from(self.input.mouse_y);
        if (0..body_rect.min_y).contains(&mouse_y) {
            self.open_tab(View::open_file(path), window_w, window_h);
            return;
        }
        if is_first_file {
            self.close_address_edit();
            self.focus_field(self.get_tab().active_view, 0);
        }
        let tab = self.get_tab_mut();
        let index = if is_first_file {
            let index = tab
                .find_view_at(body_rect, mouse_x, mouse_y)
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
        self.load_into_view(index, View::open_file(path), window_w, window_h);
    }
}

impl Shell {
    fn get_tab(&self) -> &Tab {
        &self.tabs[self.active]
    }

    fn get_tab_mut(&mut self) -> &mut Tab {
        &mut self.tabs[self.active]
    }

    fn get_active_view(&self) -> &View {
        self.get_tab().get_active_view()
    }

    fn get_view(&self, index: usize) -> &View {
        &self.get_tab().views[index]
    }

    fn get_view_mut(&mut self, index: usize) -> &mut View {
        &mut self.get_tab_mut().views[index]
    }

    fn get_address_edit(&self) -> Option<&TextEdit> {
        match &self.mode {
            Mode::EditingAddress { edit, .. } => Some(edit),
            _ => None,
        }
    }

    fn get_address_edit_mut(&mut self) -> Option<&mut TextEdit> {
        match &mut self.mode {
            Mode::EditingAddress { edit, .. } => Some(edit),
            _ => None,
        }
    }

    fn get_capture(&self) -> Option<&Capture> {
        match &self.mode {
            Mode::Captured(capture) => Some(capture),
            _ => None,
        }
    }

    fn send_view_opening_frame(&mut self, index: usize, window_w: u32, window_h: u32) {
        if let Some(job) = self.dispatch_view_opening_frame(index, window_w, window_h) {
            self.workers.send_job(job);
            self.awaits_opening_frames = true;
        }
    }

    fn dispatch_view_opening_frame(
        &mut self,
        index: usize,
        window_w: u32,
        window_h: u32,
    ) -> Option<RenderJob> {
        self.devtools.inspected_element = None;
        if self.get_view(index).is_settings_page() {
            self.settings.scan_crash_reports();
            self.settings.refresh_registration();
        }
        self.body_rect = calculate_body_rect(window_w, window_h);
        let view_rect = self.calculate_view_rects()[index];
        let has_pointer = self.find_pointer_view(self.shell_hot_id) == Some(index);
        let context = self.build_frame_context(index, view_rect, has_pointer, 0);
        self.dispatch_view_job(index, context, true)
    }

    fn send_pending_opening_frames(&mut self, window_w: u32, window_h: u32) {
        for index in 0..self.get_tab().views.len() {
            let view = self.get_view(index);
            if view.needs_opening_frame() && !view.is_in_flight() {
                self.send_view_opening_frame(index, window_w, window_h);
            }
        }
    }

    // Keeps input.hover_ids as they are because wait_for_job_out ahead of a flush can clear the solve, and update_view sends the new hover before the frame draws
    fn render_view(&mut self, index: usize, view_rect: ClipRect, has_pointer: bool) {
        let context = self.build_frame_context(index, view_rect, has_pointer, 0);
        if let Some(job) = self.dispatch_view_job(index, context, false) {
            let job = self.get_view_mut(index).run_held_job(job);
            self.adopt_view_job(index, job);
        }
    }

    fn dispatch_view_job(
        &mut self,
        index: usize,
        context: FrameContext,
        is_opening: bool,
    ) -> Option<RenderJob> {
        let mut timings = FrameTimings::default();
        let view = &mut self.tabs[self.active].views[index];
        let job = view.dispatch_render(context, is_opening, &self.settings, &mut timings);
        if job.is_none() && index == self.get_tab().active_view {
            self.devtools.record_guest_timings(&timings);
        }
        job
    }

    // @PERF One awaited JIT job of a frame runs on the main thread while the deadline of the frame has not passed, so a lone pane pays no handoff to a worker, and an interpreter job stays on a worker where the deadline can cut its wait
    fn send_awaited_view_render(&mut self, index: usize, context: FrameContext) -> bool {
        let Some(job) = self.dispatch_view_job(index, context, false) else {
            return false;
        };
        let view = self.get_view(index);
        let is_awaited = !view.renders_past_deadline();
        let can_hold = is_awaited
            && view.get_guest().is_some_and(Guest::uses_jit)
            && !self.workers.has_deadline_passed();
        let sent = if can_hold {
            self.hold_heavier_job(HeldJob { index, job })
        } else {
            Some(job)
        };
        if let Some(job) = sent {
            self.workers.send_job(job);
            if is_awaited {
                self.workers.arm_deadline(self.render_deadline);
            }
        }
        is_awaited
    }

    fn hold_heavier_job(&mut self, candidate: HeldJob) -> Option<RenderJob> {
        let Some(held) = self.held.take() else {
            self.held = Some(candidate);
            return None;
        };
        let read_avg_job_us = |held: &HeldJob| self.get_view(held.index).get_avg_job_us();
        let replaces = read_avg_job_us(&candidate) > HELD_REPLACE_RATIO * read_avg_job_us(&held);
        let (kept, sent) = if replaces {
            (candidate, held)
        } else {
            (held, candidate)
        };
        self.held = Some(kept);
        Some(sent.job)
    }

    fn wait_for_view_jobs(&mut self, mut awaited: [bool; MAX_VIEWS], stops_at_deadline: bool) {
        let started = Instant::now();
        if let Some(HeldJob { index, job }) = self.held.take() {
            let job = self.get_view_mut(index).run_held_job(job);
            awaited[index] = false;
            self.adopt_view_job(index, job);
        }
        loop {
            for (index, is_awaited) in awaited.iter_mut().enumerate() {
                if *is_awaited && let Some(job) = self.get_view_mut(index).take_returned_job() {
                    *is_awaited = false;
                    self.adopt_view_job(index, job);
                }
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
        if self.get_view(index).is_in_flight() {
            self.wait_for_view_jobs(array::from_fn(|other| other == index), false);
        }
    }

    fn receive_arrivals(&mut self) -> bool {
        let mut has_active_arrival = false;
        while let Some(job) = self.workers.try_receive_job() {
            has_active_arrival |= self.deliver_job(job);
        }
        has_active_arrival
    }

    // @INVARIANT An arrival only stores the job in its View, because a swap at that point clears the solve and the hit test of the pane finds nothing until its next solve
    fn deliver_job(&mut self, job: RenderJob) -> bool {
        let ticket = job.get_ticket();
        for (tab_index, tab) in self.tabs.iter_mut().enumerate() {
            if let Some(view) = tab.views.iter_mut().find(|view| view.holds_job(ticket)) {
                view.keep_returned_job(job);
                return tab_index == self.active;
            }
        }
        false
    }

    fn adopt_view_job(&mut self, index: usize, job: RenderJob) {
        let deadline = self.render_deadline;
        let view = &mut self.tabs[self.active].views[index];
        let had_unsent_input = view.has_unsent_field_input();
        let mut timings = FrameTimings::default();
        view.adopt_render(job, deadline, &mut timings);
        self.has_adopted_job = true;
        view.request_fault_symbol(&self.load_sender, &self.wake);
        let requested_focus = self.get_view(index).get_solver().get_requested_focus();
        let is_active = index == self.get_tab().active_view;
        // @INVARIANT A focus request loses to text typed or a field picked after its job left, read before the adoption because a field the job dropped looks like unsent input after it
        let takes_focus = is_active
            && !had_unsent_input
            && matches!(self.mode, Mode::Idle | Mode::Dragging(_))
            && self.shell_selection.is_none();
        if requested_focus != 0 && takes_focus {
            self.focus_field(index, requested_focus);
        }
        if is_active {
            self.devtools.record_guest_timings(&timings);
        }
    }

    fn dispatch_view_render(
        &mut self,
        index: usize,
        view_rect: ClipRect,
        has_pointer: bool,
        clock_us: u64,
    ) -> bool {
        let hover_ids = self.find_view_hover_ids(index, has_pointer);
        if let Some(job) = self.get_view_mut(index).take_returned_job() {
            self.adopt_view_job(index, job);
        }
        let view = self.get_view(index);
        // @INVARIANT A pane whose adopted job dropped the capture sends nothing more in this frame, because the capture ends at the bottom of the frame and a render before that would still carry it
        if view.is_in_flight() || (self.find_view_capture(index).is_some() && !view.wants_capture())
        {
            return false;
        }
        let clicked_id = self.get_view_mut(index).input.pending_click.take();
        let capture = self.find_view_capture(index);
        let input_flags = capture.map_or(0, |_| FRAME_INPUT_HAS_CAPTURE);
        let buttons = capture.map_or(0, Capture::calculate_buttons);
        let has_motion = capture.is_some_and(Capture::has_motion);
        let view = self.get_view(index);
        // @PERF A View whose last job ran past the deadline sends its next one before its frame is solved, so its render runs beside the solve, the present and the pacing wait
        let redraws = (view.is_redraw_due(clock_us) || self.has_unsent_input(index))
            && (!view.has_unsolved_frame() || view.renders_past_deadline());
        // @PERF A change of the hover renders only a guest whose last frame read a hover, and every other guest keeps its frame while the Host paints the declared states
        let input_changed = (view.wants_hover_wake() && hover_ids != view.input.hover_ids)
            || input_flags != view.input.input_flags
            || buttons != view.input.buttons
            || has_motion;
        if (clicked_id.is_some() || input_changed || redraws) && view.is_running() {
            let input = &mut self.get_view_mut(index).input;
            input.hover_ids = hover_ids;
            input.input_flags = input_flags;
            input.buttons = buttons;
            let clicked_id = clicked_id.unwrap_or(0);
            let context = self.build_frame_context(index, view_rect, has_pointer, clicked_id);
            if let Mode::Captured(capture) = &mut self.mode
                && capture.view_index == index
            {
                capture.finish_render();
            }
            return self.send_awaited_view_render(index, context);
        }
        false
    }

    fn update_view(
        &mut self,
        index: usize,
        view_rect: ClipRect,
        has_pointer: bool,
        is_active: bool,
        atlas: &mut Atlas,
        primitives: &mut [GpuPrimitive],
    ) -> LayoutSolveResult {
        let solve_started = Instant::now();
        let mut solved = self.solve_view(index, view_rect, has_pointer, primitives);
        let mut solve_us = calculate_elapsed_us(solve_started);
        if let Some(hover_ids) = self.find_unsent_view_hover(index, has_pointer) {
            self.get_view_mut(index).input.hover_ids = hover_ids;
            let context = self.build_frame_context(index, view_rect, has_pointer, 0);
            if self.send_awaited_view_render(index, context) {
                self.wait_for_view_jobs(array::from_fn(|other| other == index), true);
            }
            if !self.get_view(index).is_in_flight() {
                let solve_started = Instant::now();
                solved = self.solve_view(index, view_rect, has_pointer, primitives);
                solve_us += calculate_elapsed_us(solve_started);
            }
        }
        let view = self.get_view_mut(index);
        // @INVARIANT The pictures of a View are placed once per frame after its last solve, so each takes atlas space once and the next View starts after them
        solved.dropped_primitives += view.place_images(atlas, primitives);
        let elements = view.count_elements();
        let devtools = &mut self.devtools;
        devtools.timings.views_solve_us += solve_us;
        if is_active {
            devtools.timings.solve_us = solve_us;
            devtools.timings.elements = elements;
            devtools.timings.primitives = solved.emitted_primitives;
        }
        solved
    }

    fn has_unsent_input(&self, index: usize) -> bool {
        let view = self.get_view(index);
        // @INVARIANT A running guest that last rendered with the capture and has lost it gets one more frame, so it sees the capture end and its buttons let go
        let needs_capture_exit = view.is_running()
            && view.input.input_flags & FRAME_INPUT_HAS_CAPTURE != 0
            && self.find_view_capture(index).is_none();
        view.has_unsent_field_input()
            || needs_capture_exit
            || self
                .find_view_capture(index)
                .is_some_and(|capture| capture.has_pending_wheel() || capture.has_typed_text())
    }

    fn collect_redraw_times(&self) -> impl Iterator<Item = u64> + '_ {
        self.get_tab()
            .views
            .iter()
            .filter(|view| view.is_running() && !view.is_in_flight())
            .map(|view| view.get_solver().get_redraw_at_us())
    }

    fn has_auto_scroll_room(&self) -> bool {
        let Some(velocity) = self.find_auto_scroll() else {
            return false;
        };
        let speed = velocity.speed;
        let view = self.get_tab().views.get(velocity.view_index);
        view.is_some_and(|view| {
            if velocity.scrolls_field {
                return view.has_field_scroll_room(speed);
            }
            let scroll_y = view.input.scroll_y;
            (speed < 0.0 && scroll_y > 0)
                || (speed > 0.0 && scroll_y < view.calculate_max_scroll_y())
        })
    }

    fn find_auto_scroll(&self) -> Option<ScrollVelocity> {
        let velocity = match self.mode {
            Mode::Dragging(Drag::Text {
                view_index: Some(view_index),
                has_moved: true,
                ..
            }) => ScrollVelocity {
                view_index,
                speed: self.calculate_edge_scroll_speed(view_index),
                scrolls_field: false,
            },
            Mode::Dragging(Drag::Field { view_index }) => ScrollVelocity {
                view_index,
                speed: self.calculate_field_scroll_speed(view_index),
                scrolls_field: true,
            },
            Mode::Dragging(Drag::Autoscroll {
                view_index, origin, ..
            }) => ScrollVelocity {
                view_index,
                speed: self.calculate_middle_scroll_speed(origin),
                scrolls_field: false,
            },
            _ => return None,
        };
        (velocity.speed != 0.0).then_some(velocity)
    }

    fn calculate_field_scroll_speed(&self, index: usize) -> f64 {
        let [mouse_x, mouse_y] = [self.input.mouse_x, self.input.mouse_y].map(i32::from);
        let view = self.get_tab().views.get(index);
        let overshoot = view.map_or(0, |view| view.calculate_field_overshoot(mouse_x, mouse_y));
        f64::from(overshoot) * EDGE_SCROLL_SPEED_PER_PX
    }

    fn calculate_middle_scroll_speed(&self, origin: [i16; 2]) -> f64 {
        let distance = i32::from(self.input.mouse_y) - i32::from(origin[1]);
        let past_deadzone = (distance.abs() - i32::from(AUTOSCROLL_DEADZONE_PX)).max(0);
        let speed = f64::from(past_deadzone).powf(AUTOSCROLL_EXPONENT) * AUTOSCROLL_SPEED_FACTOR;
        f64::from(distance.signum()) * speed
    }

    fn has_active_glide(&self) -> bool {
        self.get_tab().views.iter().any(View::has_glide)
    }

    // The clock of the glides starts at the input that starts the first of them, so its first frame already moves
    fn start_glide_clock(&mut self, now: Instant) {
        if !self.has_active_glide() {
            self.glided_at = Some(now);
        }
    }

    fn calculate_wheel_px(&self, index: usize, lines: f32) -> f64 {
        let notch_px = match self.settings.values.scroll.wheel_step {
            WheelStep::Lines(count) => f64::from(count) * f64::from(self.scroll_line_px),
            WheelStep::Page => f64::from(self.get_view(index).calculate_page_step_px()),
        };
        f64::from(lines) * notch_px
    }

    fn apply_scroll_key(&mut self, key: &Key, now: Instant) -> bool {
        let modifiers = self.modifiers;
        let view = self.get_active_view();
        if self.get_address_edit().is_some()
            || view.input.field_edit.is_some()
            || modifiers.control_key()
            || modifiers.alt_key()
        {
            return false;
        }
        let line_px = self.scroll_line_px as i32;
        let page_px = view.calculate_page_step_px();
        let delta_px = match key {
            Key::Named(NamedKey::ArrowUp) => line_px,
            Key::Named(NamedKey::ArrowDown) => -line_px,
            Key::Named(NamedKey::PageUp) => page_px,
            Key::Named(NamedKey::Space) if modifiers.shift_key() => page_px,
            Key::Named(NamedKey::PageDown | NamedKey::Space) => -page_px,
            Key::Named(NamedKey::Home | NamedKey::End) => 0,
            _ => return false,
        };
        let glides = self.settings.values.scroll.is_smooth;
        if glides {
            self.start_glide_clock(now);
        }
        let index = self.get_tab().active_view;
        let view = self.get_view_mut(index);
        match key {
            Key::Named(NamedKey::Home) => view.scroll_page_to(0, glides),
            Key::Named(NamedKey::End) => view.scroll_page_to(i32::MAX, glides),
            _ if glides => view.glide_by(delta_px),
            _ => view.scroll_by(delta_px),
        }
    }

    fn calculate_edge_scroll_speed(&self, index: usize) -> f64 {
        let rect = self.calculate_view_rects()[index];
        let mouse_y = i32::from(self.input.mouse_y);
        let belt = i32::from(EDGE_SCROLL_BELT_PX);
        let below = (mouse_y - (rect.max_y - belt)).max(0);
        let above = (rect.min_y + belt - mouse_y).max(0);
        f64::from(below - above) * EDGE_SCROLL_SPEED_PER_PX
    }

    fn apply_shell_action(&mut self, id: u64, window_w: u32, window_h: u32) -> bool {
        if id != MENU {
            self.menu_visible = false;
        }
        if let Some(devtools_tab) = DEVTOOLS_TABS
            .into_iter()
            .find(|devtools_tab| devtools_tab.get_id() == id)
        {
            self.devtools.tab = devtools_tab;
            return true;
        }
        match id {
            MENU => self.menu_visible = !self.menu_visible,
            OPEN_ABOUT => self.about_visible = true,
            OPEN_LICENSES => {
                let licenses = View::from_page(HostPage::Licenses);
                self.open_tab(Ok(licenses), window_w, window_h);
            }
            OPEN_SETTINGS => {
                let settings = View::from_page(HostPage::Settings);
                self.open_tab(Ok(settings), window_w, window_h);
            }
            NEW_TAB => {
                self.open_tab(Ok(View::from_page(HostPage::Home)), window_w, window_h);
                self.focus_address();
            }
            NEW_VIEW => self.open_new_view(window_w, window_h),
            SPLIT => self.cycle_split(false),
            PREVIOUS_SPLIT => self.cycle_split(true),
            OPEN_IN_NEW_TAB => self.open_view_copy(false, window_w, window_h),
            OPEN_IN_NEW_VIEW => self.open_view_copy(true, window_w, window_h),
            DEVTOOLS | MENU_DEVTOOLS => self.devtools.visible = !self.devtools.visible,
            PRESENT_MODE => self.devtools.present_mode_requested = true,
            ENGINE => {
                let index = self.get_tab().active_view;
                self.wait_for_job_out(index);
                self.get_view_mut(index).switch_engine();
                self.devtools.timing_window.forget_last_frame();
                if self.get_view(index).is_running() {
                    self.send_view_opening_frame(index, window_w, window_h);
                }
            }
            DISMISS_OPEN_ERROR => self.get_tab_mut().open_error = None,
            ABOUT_CLOSE => self.about_visible = false,
            CLOSE => self.exit_requested = true,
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
                } else if let Some(index) = self.find_view_index(BAR_RELOAD_ID_NAME, id) {
                    self.activate_view(index);
                    self.reload_view(index, window_w, window_h);
                } else if let Some(index) = self.find_view_index(RELOAD_VIEW_ID_NAME, id) {
                    self.reload_view(index, window_w, window_h);
                } else if let Some(index) = self.find_view_index(VIEW_CLOSE_ID_NAME, id) {
                    self.close_view(index, window_w, window_h);
                } else if let Some(index) = self.find_view_index(SELECT_VIEW_ID_NAME, id) {
                    self.activate_view(index);
                } else if let Some(index) = self.find_view_index(RESUME_ID_NAME, id) {
                    self.get_view_mut(index).resume();
                } else {
                    return false;
                }
            }
        }
        true
    }

    fn solve_view(
        &mut self,
        index: usize,
        view_rect: ClipRect,
        has_pointer: bool,
        primitives: &mut [GpuPrimitive],
    ) -> LayoutSolveResult {
        let [mouse_x, mouse_y] = if has_pointer {
            [self.input.mouse_x, self.input.mouse_y]
        } else {
            [NO_POINTER, NO_POINTER]
        };
        self.get_view_mut(index)
            .solve(view_rect, mouse_x.into(), mouse_y.into(), primitives)
    }

    // @INVARIANT A job adopted outside the frame loop leaves no solved node until the next solve, so a click, a caret or a selection placed before that frame solves the pane first
    fn solve_view_hit_test(&mut self, index: usize) {
        let view = self.get_view(index);
        if view.get_solver().count_solved_nodes() < view.count_elements() {
            let view_rect = self.calculate_view_rects()[index];
            let has_pointer = self.pointer_view == Some(index);
            self.solve_view(index, view_rect, has_pointer, &mut []);
        }
    }

    fn solve_shell_hit_test(&mut self, window_w: u32, window_h: u32) -> f64 {
        if self.input.mouse_x < 0 || self.input.mouse_y < 0 {
            return 0.0;
        }
        let hit_test_started = Instant::now();
        self.build_shell_ui(window_w, 0);
        self.shell_hot_id = self.solve_shell(window_w, window_h, &mut []).hot_id;
        calculate_elapsed_us(hit_test_started)
    }

    fn solve_shell(
        &mut self,
        window_w: u32,
        window_h: u32,
        out_primitives: &mut [GpuPrimitive],
    ) -> LayoutSolveResult {
        let focused_address = self.build_focused_address();
        if let Mode::EditingAddress { edit, .. } = &self.mode {
            self.shell_solver.set_preedit(edit.get_preedit());
        }
        let solved = self.shell_solver.solve(
            ClipRect::from_viewport(0, 0, clamp_to_i32(window_w), clamp_to_i32(window_h)),
            0,
            self.input.mouse_x.into(),
            self.input.mouse_y.into(),
            self.input.pressed_shell_id,
            self.shell_selection,
            focused_address,
            &BakedAtlas,
            out_primitives,
        );
        let scroll = self.shell_solver.get_field_scroll();
        if let Some(edit) = self.get_address_edit_mut() {
            edit.set_scroll(scroll);
        }
        solved
    }

    fn build_shell_ui(&mut self, window_w: u32, clicked_id: u64) {
        let view_rects = self.calculate_view_rects();
        let revealed_view = self.revealed_view;
        let has_settings_warning = self.settings.get_banner().is_some();
        let always_shows_address_bar = self.settings.values.always_shows_address_bar;
        let tabs = &self.tabs;
        let active = self.active;
        let tab = &tabs[active];
        let body_rect = self.body_rect;
        let pane_rects = tab.calculate_pane_rects(body_rect);
        let highlighted_divider = match self.mode {
            Mode::Dragging(Drag::Divider(divider)) => divider,
            Mode::Dragging(_)
            | Mode::EditingAddress {
                is_dragging: true, ..
            } => 0,
            _ => self.shell_hot_id,
        };
        let scrolled_view = match self.mode {
            Mode::Dragging(
                Drag::Scrollbar { view_index, .. } | Drag::ScrollbarTrack { view_index, .. },
            ) => Some(view_index),
            Mode::Dragging(_)
            | Mode::EditingAddress {
                is_dragging: true, ..
            } => None,
            _ => self.find_view_index(SCROLLBAR_ID_NAME, self.shell_hot_id),
        };
        let edited = match &self.mode {
            Mode::EditingAddress { edit, .. } => Some(edit.get_text()),
            _ => None,
        };
        let capture_hint_w = self.has_capture().then(|| {
            measure_text_width(&BakedAtlas, CAPTURE_HINT, BADGE_FONT_SIZE) as u32
                + 2 * u32::from(BADGE_PADDING_X)
        });
        let strip = calculate_tab_strip(window_w, tabs.len(), capture_hint_w);
        let menu_visible = self.menu_visible;
        let about_visible = self.about_visible;
        let devtools = &self.devtools;
        let inspected = self
            .find_inspected_element()
            .filter(|_| devtools.is_showing(DevToolsTab::Elements));
        let pointer_view = self.find_pointer_view(self.shell_hot_id);
        let autoscroll_origin = match self.mode {
            Mode::Dragging(Drag::Autoscroll { origin, .. }) => Some(origin),
            _ => None,
        };

        let mut ui = self
            .shell_solver
            .begin_host_frame(self.shell_hot_id, clicked_id);
        let theme = ui.theme;
        ui.container(Style::new().col(), |ui| {
            let bar = BAR_STYLE.bg(theme.bg).id(BAR);
            ui.container(bar, |ui| {
                ui.container(Style::new(), |ui| {
                    ui.icon_button(MENU, ICON_MENU);
                    if has_settings_warning {
                        write_warning_dot(
                            ui,
                            Style::new().overlay().anchor_right().pad(BAR_DOT_INSET),
                        );
                    }
                });
                let strip_style = Style::new()
                    .row()
                    .w(strip.width)
                    .h(BUTTON_HEIGHT)
                    .gap(BAR_GAP);
                ui.container(strip_style, |ui| {
                    for (index, tab) in tabs.iter().enumerate() {
                        let width = strip.get_pill_width(index);
                        let is_active = index == active;
                        let dot_color = pick_trust_color(tab, theme);
                        let label_width =
                            calculate_pill_label_width(width, is_active, dot_color.is_some());
                        let title = fit_pill_title(format_tab_title(tab), label_width);
                        ui.tab_pill(
                            id_idx(TAB_ID_NAME, tab.serial),
                            id_idx(TAB_CLOSE_ID_NAME, tab.serial),
                            &title,
                            width,
                            is_active,
                            dot_color,
                        );
                    }
                });
                let new_tab = ui
                    .style_button(NEW_TAB, Variant::Ghost)
                    .w(BUTTON_HEIGHT)
                    .pad(0)
                    .font(NEW_TAB_FONT_PX);
                ui.text(new_tab, "+");
                ui.node(Style::new().expand_w());
                if capture_hint_w.is_some() {
                    ui.badge(CAPTURE_HINT, Tone::Info);
                }
                let view_count = tab.views.len();
                write_bar_button(ui, NEW_VIEW, ICON_NEW_VIEW, view_count < MAX_VIEWS);
                let has_layouts = (2..MAX_VIEWS).contains(&view_count);
                write_bar_button(ui, SPLIT, ICON_SPLIT, has_layouts);
                ui.icon_button(DEVTOOLS, ICON_DEVTOOLS);
                ui.icon_button(CLOSE, ICON_CLOSE);
            });
            write_scrollbars(ui, tab, &view_rects, scrolled_view);
            write_cells(
                ui,
                tab,
                &pane_rects,
                edited,
                revealed_view,
                always_shows_address_bar,
            );
            write_dividers(ui, tab.calculate_dividers(body_rect), highlighted_divider);
            if tab.views.len() > 1 {
                write_active_border(ui, pane_rects[tab.active_view]);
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
            if about_visible || devtools.visible {
                ui.container(Style::new().overlay().col().expand_w().expand_h(), |ui| {
                    ui.node(Style::new().h(BAR_HEIGHT));
                    let layer = Style::new().col().expand_w().expand_h().pad(BODY_PADDING);
                    ui.container(layer, |ui| {
                        if about_visible {
                            write_about(ui);
                        }
                        if devtools.visible {
                            write_devtools(ui, devtools, tab, inspected);
                        }
                    });
                });
            }
            if menu_visible {
                ui.overlay_at(BAR_PADDING_X.into(), BAR_HEIGHT.into(), |ui| {
                    write_menu(ui, has_settings_warning);
                });
            }
            if let Some(origin) = autoscroll_origin {
                write_autoscroll_ring(ui, origin);
            }
        });
    }

    fn reload_view(&mut self, index: usize, window_w: u32, window_h: u32) {
        let load_sender = self.load_sender.clone();
        let wake = Arc::clone(&self.wake);
        if self.get_view_mut(index).reload(&load_sender, &wake) {
            self.send_view_opening_frame(index, window_w, window_h);
        }
    }

    fn add_view(&mut self, window_w: u32, window_h: u32) -> Option<usize> {
        let index = self.get_tab_mut().add_view()?;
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
        self.get_tab_mut().cycle_split(is_backward);
        self.revealed_view = self.find_reveal_zone_view();
    }

    fn close_view(&mut self, index: usize, window_w: u32, window_h: u32) {
        if self.get_tab().views.len() > 1 {
            self.end_drag();
            self.close_address_edit();
            self.devtools.inspected_element = None;
            self.get_tab_mut().remove_view(index);
            self.revealed_view = self.find_reveal_zone_view();
            return;
        }
        let shows_home_first = match self.settings.values.close_last_view {
            CloseLastView::HomeOnLastTab => self.tabs.len() == 1,
            CloseLastView::HomeOnEveryTab => true,
            CloseLastView::Close => false,
        };
        if shows_home_first && !self.get_view(index).is_home_page() {
            let home = View::from_page(HostPage::Home);
            self.load_into_view(index, Ok(home), window_w, window_h);
        } else {
            self.close_tab_at(self.active);
            self.send_pending_opening_frames(window_w, window_h);
        }
    }

    fn open_view_copy(&mut self, in_new_view: bool, window_w: u32, window_h: u32) {
        let tab = self.get_tab();
        if in_new_view && tab.views.len() == MAX_VIEWS {
            return;
        }
        let opened = match self.get_address_edit() {
            Some(edit) => View::open(edit.get_text(), &self.load_sender, &self.wake),
            None => tab
                .get_active_view()
                .clone_fresh(&self.load_sender, &self.wake),
        };
        match opened {
            Ok(view) if in_new_view => {
                if let Some(index) = self.get_tab_mut().add_view() {
                    self.load_into_view(index, Ok(view), window_w, window_h);
                    self.activate_view(index);
                    self.revealed_view = self.find_reveal_zone_view();
                }
            }
            Ok(view) => {
                self.close_address_edit();
                self.open_tab(Ok(view), window_w, window_h);
            }
            Err(message) => self.get_tab_mut().open_error = Some(message),
        }
    }

    fn record_click(&mut self, now: Instant) -> TextUnit {
        let position = [self.input.mouse_x, self.input.mouse_y];
        let unit = match self.clicks {
            Some(clicks)
                if now.duration_since(clicks.pressed) < MULTI_CLICK_TIME
                    && clicks.is_near(position) =>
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
                self.input.pending_shell_change |= self.get_tab_mut().reset_dividers();
            }
            return;
        }
        if let Some(view_index) = self.find_view_index(SCROLLBAR_ID_NAME, shell_hot_id) {
            self.start_scrollbar_drag(view_index, now);
            return;
        }
        if shell_hot_id == 0 {
            self.press_view(unit);
            return;
        }
        self.input.clicked_shell_id = shell_hot_id;
        self.input.pressed_shell_id = shell_hot_id;
        if self.is_active_address(shell_hot_id)
            && let Mode::EditingAddress { is_dragging, .. } = &mut self.mode
        {
            *is_dragging = true;
            self.place_address_caret((!self.modifiers.shift_key()).then_some(unit));
            return;
        }
        if matches!(self.mode, Mode::Idle) && self.select_text_to_pointer(None, unit, None) {
            self.focus_field(self.get_tab().active_view, 0);
        }
        if self.apply_shell_action(shell_hot_id, window_w, window_h) {
            self.input.pending_shell_change = true;
        }
    }

    fn press_view(&mut self, unit: TextUnit) {
        let view_index = self.find_pointer_view(0);
        if let Some(index) = view_index {
            self.get_view_mut(index).bar_reveal = BarReveal::None;
            self.clear_text_selections();
            self.activate_view(index);
            if self.get_view(index).wants_capture() {
                self.focus_field(index, 0);
                let hidden_pointer = [self.input.mouse_x, self.input.mouse_y];
                self.record_pointer_left();
                self.mode = Mode::Captured(Capture::new(index, hidden_pointer));
                return;
            }
            self.solve_view_hit_test(index);
            let [mouse_x, mouse_y] = [self.input.mouse_x, self.input.mouse_y].map(i32::from);
            let clicked_id = self.get_view(index).hit_test(mouse_x, mouse_y);
            if self.get_view(index).is_settings_page()
                && let Some(action) = find_settings_action(clicked_id)
            {
                self.get_view_mut(index).input.pressed_id = clicked_id;
                self.settings.apply_action(action);
                self.rebuild_from_settings();
                return;
            }
            let view = self.get_view_mut(index);
            view.input.pending_click = Some(clicked_id);
            view.input.pressed_id = clicked_id;
            let focused_id = view.input.field_edit.as_ref().map_or(0, |field| field.id);
            if focused_id != clicked_id {
                // @INVARIANT Leaving an edited field renders a new frame and clears the solve again, so the pane solves with no field in focus before the pressed field takes the focus and keeps the scroll it was drawn with
                self.focus_field(index, 0);
                self.solve_view_hit_test(index);
                self.get_view_mut(index).focus_field(clicked_id);
            }
            let pressed_unit = (!self.modifiers.shift_key()).then_some(unit);
            let view = self.get_view_mut(index);
            if view.place_field_caret(mouse_x, mouse_y, pressed_unit) {
                self.mode = Mode::Dragging(Drag::Field { view_index: index });
                return;
            }
        }
        self.select_text_to_pointer(view_index, unit, None);
    }

    fn close_tab_under_pointer(&mut self, window_w: u32, window_h: u32) -> bool {
        let Some(index) = self.find_pill_tab_index(self.find_shell_hot_id()) else {
            return false;
        };
        let close_id = id_idx(TAB_CLOSE_ID_NAME, self.tabs[index].serial);
        self.apply_shell_action(close_id, window_w, window_h);
        self.input.pending_shell_change = true;
        true
    }

    fn start_autoscroll(&mut self) -> bool {
        let Some(index) = self.find_pointer_view(self.find_shell_hot_id()) else {
            return false;
        };
        let is_free = matches!(self.mode, Mode::Idle | Mode::EditingAddress { .. });
        if !is_free || self.get_view(index).calculate_max_scroll_y() == 0 {
            return false;
        }
        self.mode = Mode::Dragging(Drag::Autoscroll {
            view_index: index,
            origin: [self.input.mouse_x, self.input.mouse_y],
            moved_past_deadzone: false,
        });
        self.get_view_mut(index).input.glide = Glide::default();
        true
    }

    fn end_autoscroll(&mut self) -> bool {
        let is_autoscroll = matches!(self.mode, Mode::Dragging(Drag::Autoscroll { .. }));
        if is_autoscroll {
            self.mode = Mode::Idle;
        }
        is_autoscroll
    }

    fn end_lost_autoscroll(&mut self) {
        if let Mode::Dragging(Drag::Autoscroll { view_index, .. }) = self.mode
            && !self
                .get_tab()
                .views
                .get(view_index)
                .is_some_and(|view| view.calculate_max_scroll_y() > 0)
        {
            self.mode = Mode::Idle;
        }
    }

    fn end_drag(&mut self) -> bool {
        match &mut self.mode {
            Mode::Dragging(_) => {
                self.mode = Mode::Idle;
                true
            }
            Mode::EditingAddress { is_dragging, .. } => mem::take(is_dragging),
            _ => false,
        }
    }

    fn release_pressed_ids(&mut self) -> bool {
        let mut was_pressed = mem::take(&mut self.input.pressed_shell_id) != 0;
        for view in self.tabs.iter_mut().flat_map(|tab| &mut tab.views) {
            was_pressed |= mem::take(&mut view.input.pressed_id) != 0;
        }
        was_pressed
    }

    fn dismiss_on_press(&mut self, shell_clicked_id: u64) {
        if shell_clicked_id != MENU && mem::take(&mut self.menu_visible) {
            self.input.pending_shell_change = true;
        }
        // @INVARIANT A press on a tab pill or on the new tab button leaves the typed address open, so the tab switch can keep it in its tab
        if ![DISMISS_OPEN_ERROR, NEW_TAB].contains(&shell_clicked_id)
            && !self.is_active_address(shell_clicked_id)
            && self.find_pill_tab_index(shell_clicked_id).is_none()
        {
            self.close_address_edit();
        }
    }

    fn activate_view(&mut self, index: usize) {
        let tab = self.get_tab_mut();
        if index != tab.active_view {
            let previous = mem::replace(&mut tab.active_view, index);
            self.close_address_edit();
            self.focus_field(previous, 0);
        }
    }

    fn move_divider(&mut self, divider: u64) -> bool {
        let body = self.body_rect;
        let pointer = [self.input.mouse_x, self.input.mouse_y].map(i32::from);
        let tab = self.get_tab_mut();
        if divider == DIVIDER_CROSS {
            let moved_x = tab.move_divider(0, body, pointer);
            return tab.move_divider(1, body, pointer) || moved_x;
        }
        DIVIDERS
            .iter()
            .position(|&id| id == divider)
            .is_some_and(|slot| tab.move_divider(slot, body, pointer))
    }

    fn apply_divider_key(
        &mut self,
        key: PhysicalKey,
        is_repeat: bool,
        now: Instant,
    ) -> Option<bool> {
        let modifiers = self.modifiers;
        if !modifiers.alt_key() || !modifiers.shift_key() || modifiers.control_key() {
            return None;
        }
        let direction = match key {
            PhysicalKey::Code(KeyCode::ArrowLeft | KeyCode::KeyA) => [-1, 0],
            PhysicalKey::Code(KeyCode::ArrowRight | KeyCode::KeyD) => [1, 0],
            PhysicalKey::Code(KeyCode::ArrowUp | KeyCode::KeyW) => [0, -1],
            PhysicalKey::Code(KeyCode::ArrowDown | KeyCode::KeyS) => [0, 1],
            PhysicalKey::Code(KeyCode::Digit0) => return Some(self.get_tab_mut().reset_dividers()),
            _ => return None,
        };
        let last = self.divider_stepped_at;
        if is_repeat && last.is_some_and(|last| now.duration_since(last) < RESIZE_REPEAT_INTERVAL) {
            return Some(false);
        }
        self.divider_stepped_at = Some(now);
        let body = self.body_rect;
        Some(self.get_tab_mut().step_divider(body, direction))
    }

    fn start_scrollbar_drag(&mut self, view_index: usize, now: Instant) {
        let Some(thumb) = self.get_view(view_index).calculate_scroll_thumb() else {
            return;
        };
        let start_y = i32::from(self.input.mouse_y);
        let pointer = start_y - self.calculate_view_rects()[view_index].min_y;
        let is_on_thumb = (thumb.offset..thumb.offset + thumb.length).contains(&pointer);
        let steps_pages = self.settings.values.scroll.track_pages ^ self.modifiers.shift_key();
        if !is_on_thumb && steps_pages {
            let has_stepped = self.step_scrollbar_track(view_index, now);
            self.mode = Mode::Dragging(Drag::ScrollbarTrack {
                view_index,
                next_step_at: has_stepped.then_some(now + TRACK_REPEAT_DELAY),
            });
        } else {
            let view = self.get_view_mut(view_index);
            view.input.glide = Glide::default();
            if !is_on_thumb {
                let scroll_y = view.input.scroll_y;
                view.drag_scroll_thumb(scroll_y, pointer - thumb.offset - thumb.length / 2);
            }
            let start_scroll_y = view.input.scroll_y;
            self.mode = Mode::Dragging(Drag::Scrollbar {
                view_index,
                start_y,
                start_scroll_y,
            });
        }
        self.activate_view(view_index);
    }

    fn step_scrollbar_track(&mut self, view_index: usize, now: Instant) -> bool {
        let pane_y = self.calculate_view_rects()[view_index].min_y;
        let pointer_y = i32::from(self.input.mouse_y) - pane_y;
        let glides = self.settings.values.scroll.is_smooth;
        if glides {
            self.start_glide_clock(now);
        }
        let view = self.get_tab_mut().views.get_mut(view_index);
        view.is_some_and(|view| view.step_track_page(pointer_y, glides))
    }

    fn advance_scrollbar_track(&mut self, now: Instant) -> bool {
        let Mode::Dragging(Drag::ScrollbarTrack {
            view_index,
            next_step_at: Some(step_at),
        }) = self.mode
        else {
            return false;
        };
        if now < step_at {
            return false;
        }
        let has_stepped = self.step_scrollbar_track(view_index, now);
        if let Mode::Dragging(Drag::ScrollbarTrack { next_step_at, .. }) = &mut self.mode {
            *next_step_at = has_stepped.then_some(now + TRACK_REPEAT_INTERVAL);
        }
        has_stepped
    }

    fn move_scroll_thumb(&mut self, view_index: usize, start_y: i32, start_scroll_y: i32) -> bool {
        let shift_px = i32::from(self.input.mouse_y) - start_y;
        self.get_view_mut(view_index)
            .drag_scroll_thumb(start_scroll_y, shift_px)
    }

    fn open_tab(&mut self, opened: Result<View, String>, window_w: u32, window_h: u32) {
        let view = match opened {
            Ok(view) => view,
            Err(message) => {
                self.get_tab_mut().open_error = Some(message);
                return;
            }
        };
        self.tabs.push(Tab::new(self.next_serial, view));
        self.next_serial += 1;
        self.select_tab(self.tabs.len() - 1);
        let index = self.get_tab().active_view;
        self.send_view_opening_frame(index, window_w, window_h);
    }

    fn open_address(&mut self, window_w: u32, window_h: u32) {
        let Some(edit) = self.get_address_edit() else {
            return;
        };
        let opened = View::open(edit.get_text(), &self.load_sender, &self.wake);
        let index = self.get_tab().active_view;
        self.load_into_view(index, opened, window_w, window_h);
    }

    fn load_into_view(
        &mut self,
        index: usize,
        opened: Result<View, String>,
        window_w: u32,
        window_h: u32,
    ) {
        let tab = self.get_tab_mut();
        match opened {
            Ok(view) => {
                tab.views[index] = view;
                tab.open_error = None;
                self.close_address_edit();
                self.send_view_opening_frame(index, window_w, window_h);
            }
            Err(message) => tab.open_error = Some(message),
        }
    }

    // @INVARIANT A change of the address bar setting moves the views and their bars, so the reveal of an old bar is dropped and the shell solves again before the next frame looks for the view under the pointer
    fn rebuild_from_settings(&mut self) {
        let settings = &self.settings;
        for view in self.tabs.iter_mut().flat_map(|tab| tab.views.iter_mut()) {
            view.build_page(settings);
        }
        self.revealed_view = self.find_reveal_zone_view();
        self.input.pending_shell_change = true;
    }

    fn close_tab_at(&mut self, index: usize) {
        if self.tabs.len() == 1 {
            self.exit_requested = true;
            return;
        }
        self.leave_active_tab();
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
        self.apply_ime(&Ime::Disabled);
        for view in &mut self.get_tab_mut().views {
            view.finish_glides();
        }
        if let Mode::EditingAddress { edit, .. } = mem::replace(&mut self.mode, Mode::Idle) {
            self.get_tab_mut().address_draft = Some(edit);
        }
    }

    fn enter_active_tab(&mut self) {
        if let Some(edit) = self.get_tab_mut().address_draft.take() {
            self.mode = Mode::EditingAddress {
                edit,
                is_dragging: false,
            };
        }
        self.revealed_view = self.find_reveal_zone_view();
    }

    fn find_pill_tab_index(&self, shell_id: u64) -> Option<usize> {
        self.find_tab_index(TAB_CLOSE_ID_NAME, shell_id)
            .or_else(|| self.find_tab_index(TAB_ID_NAME, shell_id))
    }

    fn find_tab_index(&self, id_name: &str, clicked_id: u64) -> Option<usize> {
        self.tabs
            .iter()
            .position(|tab| id_idx(id_name, tab.serial) == clicked_id)
    }

    fn find_view_index(&self, id_name: &str, clicked_id: u64) -> Option<usize> {
        (0..self.get_tab().views.len()).find(|&index| id_idx(id_name, index as u32) == clicked_id)
    }

    fn find_shortcut_id(&self, event: &KeyEvent, is_shortcut: bool) -> Option<u64> {
        let active_view = self.get_tab().active_view as u32;
        let is_shifted = self.modifiers.shift_key();
        let is_alt = self.modifiers.alt_key() && !self.modifiers.control_key();
        let is_key = |code| event.physical_key == PhysicalKey::Code(code);
        match &event.logical_key {
            Key::Named(NamedKey::F5) => Some(id_idx(BAR_RELOAD_ID_NAME, active_view)),
            Key::Named(NamedKey::F12) => Some(DEVTOOLS),
            Key::Named(NamedKey::Tab) if is_shortcut => Some(self.pick_cycled_tab_id(is_shifted)),
            Key::Named(NamedKey::Enter) if is_alt && is_shifted => Some(OPEN_IN_NEW_VIEW),
            Key::Named(NamedKey::Enter) if is_alt => Some(OPEN_IN_NEW_TAB),
            _ if is_alt => match event.physical_key {
                PhysicalKey::Code(KeyCode::Backslash) if is_shifted => Some(PREVIOUS_SPLIT),
                PhysicalKey::Code(KeyCode::Backslash) => Some(SPLIT),
                PhysicalKey::Code(KeyCode::Digit1) => Some(id_idx(SELECT_VIEW_ID_NAME, 0)),
                PhysicalKey::Code(KeyCode::Digit2) => Some(id_idx(SELECT_VIEW_ID_NAME, 1)),
                PhysicalKey::Code(KeyCode::Digit3) => Some(id_idx(SELECT_VIEW_ID_NAME, 2)),
                PhysicalKey::Code(KeyCode::Digit4) => Some(id_idx(SELECT_VIEW_ID_NAME, 3)),
                _ => None,
            },
            _ if !is_shortcut => None,
            _ if is_key(KeyCode::Backslash) => Some(NEW_VIEW),
            _ if is_key(KeyCode::Comma) => Some(self.pick_cycled_view_id(true)),
            _ if is_key(KeyCode::Period) => Some(self.pick_cycled_view_id(false)),
            _ if is_letter_key(event, "t", KeyCode::KeyT) => Some(NEW_TAB),
            _ if is_letter_key(event, "w", KeyCode::KeyW) && is_shifted => {
                Some(id_idx(TAB_CLOSE_ID_NAME, self.get_tab().serial))
            }
            _ if is_letter_key(event, "w", KeyCode::KeyW) => {
                Some(id_idx(VIEW_CLOSE_ID_NAME, active_view))
            }
            _ if is_letter_key(event, "l", KeyCode::KeyL) => {
                Some(id_idx(ADDRESS_ID_NAME, active_view))
            }
            _ if is_letter_key(event, "r", KeyCode::KeyR) => {
                Some(id_idx(BAR_RELOAD_ID_NAME, active_view))
            }
            _ => None,
        }
    }

    fn pick_cycled_tab_id(&self, is_backward: bool) -> u64 {
        let count = self.tabs.len();
        let step = if is_backward { count - 1 } else { 1 };
        id_idx(TAB_ID_NAME, self.tabs[(self.active + step) % count].serial)
    }

    fn pick_cycled_view_id(&self, is_backward: bool) -> u64 {
        let tab = self.get_tab();
        let count = tab.views.len();
        let step = if is_backward { count - 1 } else { 1 };
        let index = (tab.active_view + step) % count;
        id_idx(SELECT_VIEW_ID_NAME, index as u32)
    }

    fn focus_address(&mut self) {
        self.focus_field(self.get_tab().active_view, 0);
        if let Some(edit) = self.get_address_edit_mut() {
            edit.select_all();
            return;
        }
        let edit = TextEdit::new(&self.get_active_view().get_address(), usize::MAX, false);
        self.mode = Mode::EditingAddress {
            edit,
            is_dragging: false,
        };
    }

    fn close_address_edit(&mut self) {
        if matches!(self.mode, Mode::EditingAddress { .. }) {
            self.mode = Mode::Idle;
        }
    }

    fn focus_field(&mut self, index: usize, id: u64) {
        let field = self.get_view(index).input.field_edit.as_ref();
        if field.map_or(0, |field| field.id) == id {
            return;
        }
        self.flush_field_input(index);
        self.get_view_mut(index).focus_field(id);
    }

    // @INVARIANT A blur or an Enter never lets a later key mix into input the guest has not seen, so the pending edit or Enter reaches the guest in one render first
    fn flush_field_input(&mut self, index: usize) {
        let has_pending_flags = |shell: &Self| {
            let field = shell.get_view(index).input.field_edit.as_ref();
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
        if let Some(edit) = self.get_address_edit_mut() {
            return apply(edit);
        }
        let index = self.get_tab().active_view;
        let Some(field) = &mut self.get_view_mut(index).input.field_edit else {
            return false;
        };
        let is_handled = apply(&mut field.edit);
        if field.edit.take_change() {
            field.pending_flags |= FRAME_INPUT_TEXT_EDITED;
        }
        is_handled
    }

    fn apply_field_key(&mut self, key: &Key, is_shortcut: bool) -> bool {
        let index = self.get_tab().active_view;
        let Some(field) = &mut self.get_view_mut(index).input.field_edit else {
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
            Key::Named(NamedKey::Enter) => {
                field.pending_flags |= FRAME_INPUT_TEXT_SUBMITTED;
                self.flush_field_input(index);
            }
            Key::Named(NamedKey::Escape) => self.focus_field(index, 0),
            Key::Named(NamedKey::Tab) if !is_shortcut => {
                let id = field.id;
                self.wait_for_job_out(index);
                self.flush_field_input(index);
                let solver = self.get_view(index).get_solver();
                if let Some(next) = solver.find_next_text_input(id, self.modifiers.shift_key()) {
                    self.focus_field(index, next);
                }
            }
            _ => return false,
        }
        true
    }

    fn move_field_caret(&mut self, index: usize, step: isize, x: Option<i32>) -> bool {
        let extends_selection = self.modifiers.shift_key();
        self.get_view_mut(index)
            .move_field_caret(step, x, extends_selection)
    }

    fn apply_text_key(
        edit: &mut TextEdit,
        event: &KeyEvent,
        is_shortcut: bool,
        extends_selection: bool,
    ) -> bool {
        if is_shortcut && is_letter_key(event, "x", KeyCode::KeyX) {
            let Some(text) = edit.get_selected_text() else {
                return false;
            };
            write_clipboard(text);
            edit.insert("");
            return true;
        }
        if is_shortcut && is_letter_key(event, "v", KeyCode::KeyV) {
            let Some(text) = read_clipboard() else {
                return false;
            };
            edit.paste(&text);
            return true;
        }
        edit.apply_key(event, is_shortcut, extends_selection)
    }

    fn place_address_caret(&mut self, pressed_unit: Option<TextUnit>) -> bool {
        let address = id_idx(ADDRESS_ID_NAME, self.get_tab().active_view as u32);
        let Mode::EditingAddress { edit, .. } = &mut self.mode else {
            return false;
        };
        let unit = pressed_unit.unwrap_or(edit.get_selection_unit());
        let Some(byte) = self.shell_solver.hit_test_input_byte(
            address,
            self.input.mouse_x.into(),
            self.input.mouse_y.into(),
            unit != TextUnit::Char,
            &BakedAtlas,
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
            Some(index) => match self.get_tab().views.get(index) {
                Some(view) => view.get_solver(),
                None => return false,
            },
            None => &self.shell_solver,
        };
        let mouse_x = i32::from(self.input.mouse_x);
        let mouse_y = i32::from(self.input.mouse_y);
        let extends_selection = origin.is_some();
        let picks_glyph_cell = unit != TextUnit::Char;
        let Some(hit) = solver.hit_test_text_pos(
            mouse_x,
            mouse_y,
            extends_selection,
            picks_glyph_cell,
            &BakedAtlas,
        ) else {
            return false;
        };
        let target = if hit.is_on_line {
            let text = solver.get_element_text(hit.pos.element_index);
            let range = find_unit_range(text, hit.pos.byte_offset, unit);
            [range.start, range.end].map(|byte_offset| TextPos {
                byte_offset,
                ..hit.pos
            })
        } else {
            [hit.pos; 2]
        };
        let element_count = solver.elements().len();
        let current = match view_index {
            Some(index) => self.get_view(index).input.selection,
            None => self.shell_selection,
        };
        let origin = origin
            .filter(|_| current.is_some_and(|current| current.element_count == element_count));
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
            Some(index) => self.get_view_mut(index).input.selection = selection,
            None => self.shell_selection = selection,
        }
        true
    }

    fn clear_text_selections(&mut self) {
        self.shell_selection = None;
        for view in &mut self.get_tab_mut().views {
            view.input.selection = None;
        }
    }

    fn select_all_text(&mut self) {
        let selects_in_edit = self.edit_focused_text(|edit| {
            edit.select_all();
            true
        });
        if !selects_in_edit {
            self.clear_text_selections();
            let index = self.get_tab().active_view;
            let view = self.get_view_mut(index);
            view.input.selection = build_whole_selection(view.count_elements());
        }
    }

    fn collect_text_to_copy(&self) -> Option<String> {
        let field = self.get_active_view().input.field_edit.as_ref();
        match self.get_address_edit().or(field.map(|field| &field.edit)) {
            Some(edit) => edit.get_selected_text().map(str::to_owned),
            None => self
                .shell_selection
                .and_then(|selection| self.shell_solver.collect_selected_text(selection))
                .or_else(|| {
                    self.get_tab().views.iter().find_map(|view| {
                        view.get_solver()
                            .collect_selected_text(view.input.selection?)
                    })
                }),
        }
    }

    fn build_focused_address(&self) -> Option<FocusedField> {
        let edit = self.get_address_edit()?;
        let address = id_idx(ADDRESS_ID_NAME, self.get_tab().active_view as u32);
        Some(edit.to_focused_field(address))
    }

    fn is_active_address(&self, shell_id: u64) -> bool {
        shell_id == id_idx(ADDRESS_ID_NAME, self.get_tab().active_view as u32)
    }

    fn calculate_view_rects(&self) -> [ClipRect; 4] {
        let tab = self.get_tab();
        let always_shows_address_bar = self.settings.values.always_shows_address_bar;
        let mut rects = tab.calculate_pane_rects(self.body_rect);
        for (rect, view) in rects.iter_mut().zip(&tab.views) {
            if is_bar_always_shown(view, always_shows_address_bar) {
                rect.min_y = (rect.min_y + i32::from(BAR_HEIGHT)).min(rect.max_y);
            }
        }
        rects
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
        if self.menu_visible {
            return None;
        }
        let mouse_x = i32::from(self.input.mouse_x);
        let mouse_y = i32::from(self.input.mouse_y);
        let tab = self.get_tab();
        let panes = tab.calculate_pane_rects(self.body_rect);
        let index = if (0..self.body_rect.min_y).contains(&mouse_y) {
            panes.iter().take(tab.views.len()).position(|pane| {
                pane.min_y == self.body_rect.min_y && (pane.min_x..pane.max_x).contains(&mouse_x)
            })?
        } else {
            let index = self.find_pointer_view(self.find_shell_hot_id())?;
            if mouse_y >= panes[index].min_y + i32::from(REVEAL_ZONE_PX) {
                return None;
            }
            index
        };
        let always_shows_address_bar = self.settings.values.always_shows_address_bar;
        (!is_bar_always_shown(&tab.views[index], always_shows_address_bar)).then_some(index)
    }

    fn is_pointer_in_bar(&self, view_index: usize) -> bool {
        let pane = self.get_tab().calculate_pane_rects(self.body_rect)[view_index];
        let is_top_pane = pane.min_y == self.body_rect.min_y;
        let bar = ClipRect {
            min_y: if is_top_pane { 0 } else { pane.min_y },
            max_y: pane.min_y + i32::from(BAR_HEIGHT),
            ..pane
        };
        bar.contains(self.input.mouse_x.into(), self.input.mouse_y.into())
    }

    fn has_hover_changed(&self) -> bool {
        let shell_hot_id = self.find_shell_hot_id();
        let pointer_view = self.find_pointer_view(shell_hot_id);
        shell_hot_id != self.shell_hot_id
            || pointer_view != self.pointer_view
            || (0..self.get_tab().views.len()).any(|index| {
                let view = self.get_view(index);
                // @INVARIANT A frame is asked when the element under the pointer is no longer the one the pane was painted with, whatever the guest was last told
                let hot_index = (pointer_view == Some(index))
                    .then(|| {
                        view.find_hot_index(self.input.mouse_x.into(), self.input.mouse_y.into())
                    })
                    .flatten();
                hot_index != view.get_solved_hot_index()
            })
    }

    fn find_shell_hot_id(&self) -> u64 {
        self.shell_solver
            .hit_test(self.input.mouse_x.into(), self.input.mouse_y.into())
    }

    fn find_pointer_view(&self, shell_hot_id: u64) -> Option<usize> {
        if shell_hot_id != 0
            || matches!(
                self.mode,
                Mode::Dragging(
                    Drag::Divider(_)
                        | Drag::Scrollbar { .. }
                        | Drag::ScrollbarTrack { .. }
                        | Drag::Autoscroll { .. }
                )
            )
        {
            return None;
        }
        self.get_tab().find_view_at(
            self.body_rect,
            self.input.mouse_x.into(),
            self.input.mouse_y.into(),
        )
    }

    // @INVARIANT The solve of a frame can put another element under a still pointer, so a guest that reads a hover and has no job out renders once more with the hover of that solve
    // @PERF A guest that read no hover returns before the hit test, so its pane pays nothing here
    fn find_unsent_view_hover(
        &self,
        index: usize,
        has_pointer: bool,
    ) -> Option<[u64; FRAME_HOVER_IDS]> {
        let view = self.get_view(index);
        if !view.wants_hover_wake() || view.is_in_flight() {
            return None;
        }
        let hover_ids = self.find_view_hover_ids(index, has_pointer);
        (hover_ids != view.input.hover_ids).then_some(hover_ids)
    }

    fn find_view_hover_ids(&self, index: usize, has_pointer: bool) -> [u64; FRAME_HOVER_IDS] {
        if !has_pointer {
            return [0; FRAME_HOVER_IDS];
        }
        self.get_view(index)
            .find_hover_ids(self.input.mouse_x.into(), self.input.mouse_y.into())
    }

    fn update_inspected_element(&mut self) -> bool {
        if !self.devtools.is_showing(DevToolsTab::Elements) {
            return false;
        }
        let Some(view_index) = self.find_pointer_view(self.find_shell_hot_id()) else {
            return false;
        };
        let element_index = self
            .get_view(view_index)
            .get_solver()
            .hit_test_index(self.input.mouse_x.into(), self.input.mouse_y.into());
        let found = element_index.map(|element_index| InspectedElement {
            serial: self.get_tab().serial,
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
        let tab = self.get_tab();
        self.devtools.inspected_element.filter(|inspected| {
            inspected.serial == tab.serial
                && tab.views.get(inspected.view_index).is_some_and(|view| {
                    inspected.element_index < view.get_solver().count_solved_nodes()
                })
        })
    }

    fn pick_cursor_icon(&self, is_hot_pressable: bool) -> CursorIcon {
        let hot_id = match self.mode {
            Mode::Dragging(Drag::Divider(divider)) => divider,
            Mode::Dragging(Drag::Text { .. } | Drag::Field { .. })
            | Mode::EditingAddress {
                is_dragging: true, ..
            } => return CursorIcon::Text,
            Mode::Dragging(Drag::Scrollbar { .. } | Drag::ScrollbarTrack { .. }) => {
                return CursorIcon::Default;
            }
            Mode::Dragging(Drag::Autoscroll { origin, .. }) => {
                let speed = self.calculate_middle_scroll_speed(origin);
                return if speed < 0.0 {
                    CursorIcon::NResize
                } else if speed > 0.0 {
                    CursorIcon::SResize
                } else {
                    CursorIcon::NsResize
                };
            }
            _ => self.shell_hot_id,
        };
        match hot_id {
            DIVIDER_X | DIVIDER_X2 => CursorIcon::ColResize,
            DIVIDER_Y => CursorIcon::RowResize,
            DIVIDER_CROSS => CursorIcon::Move,
            _ if self.is_text_input_under_pointer() => CursorIcon::Text,
            _ if is_hot_pressable => CursorIcon::Pointer,
            _ => CursorIcon::Default,
        }
    }

    fn is_text_input_under_pointer(&self) -> bool {
        let mouse_x = i32::from(self.input.mouse_x);
        let mouse_y = i32::from(self.input.mouse_y);
        self.shell_solver.is_text_input_at(mouse_x, mouse_y)
            || self
                .find_pointer_view(self.shell_hot_id)
                .is_some_and(|index| {
                    self.get_view(index)
                        .get_solver()
                        .is_text_input_at(mouse_x, mouse_y)
                })
    }

    fn release_capture(&mut self) -> bool {
        let Some(capture) = self.get_capture() else {
            return false;
        };
        let [mouse_x, mouse_y] = capture.hidden_pointer.map(f64::from);
        self.mode = Mode::Idle;
        self.record_pointer(PhysicalPosition::new(mouse_x, mouse_y));
        true
    }

    fn release_lost_capture(&mut self) {
        if let Some(capture) = self.get_capture()
            && !self
                .get_tab()
                .views
                .get(capture.view_index)
                .is_some_and(View::wants_capture)
        {
            self.release_capture();
        }
    }

    fn apply_captured_key(&mut self, key: PhysicalKey, is_pressed: bool, is_repeat: bool) -> bool {
        match &mut self.mode {
            Mode::Captured(capture) => capture.apply_key(key, is_pressed, is_repeat),
            _ => false,
        }
    }

    fn find_view_capture(&self, view_index: usize) -> Option<&Capture> {
        self.get_capture()
            .filter(|capture| capture.view_index == view_index)
    }

    fn build_frame_context(
        &self,
        index: usize,
        view_rect: ClipRect,
        has_pointer: bool,
        clicked_id: u64,
    ) -> FrameContext {
        let [mouse_x, mouse_y] = if let Some(capture) = self.find_view_capture(index) {
            capture.calculate_frame_motion()
        } else if has_pointer {
            [
                (i32::from(self.input.mouse_x) - view_rect.min_x) as i16,
                (i32::from(self.input.mouse_y) - view_rect.min_y) as i16,
            ]
        } else {
            [NO_POINTER, NO_POINTER]
        };
        let view = self.get_view(index);
        let mut context = FrameContext {
            viewport_w: view_rect.get_width(),
            viewport_h: view_rect.get_height(),
            mouse_x,
            mouse_y,
            hot_id: view.input.hover_ids[0],
            hover_ids: view.input.hover_ids,
            clicked_id,
            timestamp_us: self.calculate_clock_us(Instant::now()),
            scroll_y: view.input.scroll_y,
            input_flags: view.input.input_flags,
            buttons: view.input.buttons,
            ..FrameContext::default()
        };
        if let Some(capture) = self.find_view_capture(index) {
            context.typed_len = capture.copy_typed_text(&mut context.typed);
        }
        context
    }

    fn calculate_clock_us(&self, instant: Instant) -> u64 {
        instant.saturating_duration_since(self.started).as_millis() as u64 * 1000
    }
}

enum Mode {
    Idle,
    Dragging(Drag),
    EditingAddress { edit: TextEdit, is_dragging: bool },
    Captured(Capture),
}

#[derive(Copy, Clone)]
enum Drag {
    Divider(u64),
    Scrollbar {
        view_index: usize,
        start_y: i32,
        start_scroll_y: i32,
    },
    ScrollbarTrack {
        view_index: usize,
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
    Autoscroll {
        view_index: usize,
        origin: [i16; 2],
        moved_past_deadzone: bool,
    },
}

#[derive(Copy, Clone)]
struct ClickSeries {
    pressed: Instant,
    position: [i16; 2],
    unit: TextUnit,
}

impl ClickSeries {
    fn is_near(&self, position: [i16; 2]) -> bool {
        (self.position.iter().zip(position))
            .all(|(&from, to)| from.abs_diff(to) <= MULTI_CLICK_DISTANCE_PX)
    }
}

struct ScrollVelocity {
    view_index: usize,
    speed: f64,
    scrolls_field: bool,
}

struct WindowInput {
    mouse_x: i16,
    mouse_y: i16,
    clicked_shell_id: u64,
    pressed_shell_id: u64,
    pending_shell_change: bool,
    pending_drop: bool,
    has_left_window: bool,
}

struct HeldJob {
    index: usize,
    job: RenderJob,
}

struct TabStrip {
    width: u16,
    pill_width: u16,
    wider_pills: usize,
}

impl TabStrip {
    fn get_pill_width(&self, index: usize) -> u16 {
        self.pill_width + u16::from(index < self.wider_pills)
    }
}

fn calculate_tab_strip(window_w: u32, tab_count: usize, capture_hint_w: Option<u32>) -> TabStrip {
    let tab_count = tab_count as u32;
    let gap = u32::from(BAR_GAP);
    let fixed = 2 * u32::from(BAR_PADDING_X)
        + TAB_ROW_BUTTONS * u32::from(BUTTON_HEIGHT)
        + TAB_ROW_GAPS * gap
        + capture_hint_w.map_or(0, |width| width + gap);
    let space = window_w.saturating_sub(fixed);
    let pills_space = space.saturating_sub((tab_count - 1) * gap);
    let share = pills_space / tab_count;
    let pill_width = share.clamp(u32::from(PILL_MIN_WIDTH), PILL_MAX_WIDTH);
    let wider_pills = if pill_width == share && pill_width < PILL_MAX_WIDTH {
        pills_space % tab_count
    } else {
        0
    };
    let width = (tab_count * pill_width + wider_pills + (tab_count - 1) * gap)
        .min(space)
        .max(1);
    TabStrip {
        width: clamp_to_u16(width),
        pill_width: clamp_to_u16(pill_width),
        wider_pills: wider_pills as usize,
    }
}

fn format_tab_title(tab: &Tab) -> Cow<'_, str> {
    if let [view] = tab.views.as_slice() {
        return view.get_title();
    }
    let titles: Vec<_> = tab.views.iter().map(View::get_title).collect();
    Cow::Owned(format!(
        "({}) {}",
        titles.len(),
        titles.join(PILL_TITLE_SEPARATOR)
    ))
}

fn fit_pill_title<'a>(title: Cow<'a, str>, width: u16) -> Cow<'a, str> {
    let width = i32::from(width);
    if measure_text_width(&BakedAtlas, &title, PILL_FONT_SIZE) <= width {
        return title;
    }
    let room = width - measure_text_width(&BakedAtlas, PILL_TITLE_CUT, PILL_FONT_SIZE);
    let end = title
        .char_indices()
        .map(|(index, _)| index)
        .take_while(|&index| {
            measure_text_width(&BakedAtlas, &title[..index], PILL_FONT_SIZE) <= room
        })
        .last()
        .unwrap_or(0);
    Cow::Owned(format!("{}{PILL_TITLE_CUT}", title[..end].trim_end()))
}

fn pick_trust_color(tab: &Tab, theme: &Theme) -> Option<u32> {
    let all_verified = tab
        .views
        .iter()
        .filter_map(View::get_guest)
        .filter(|guest| guest.is_remote())
        .map(Guest::is_verified_by_link)
        .reduce(|all, verified| all && verified)?;
    Some(if all_verified {
        theme.success
    } else {
        theme.text_muted
    })
}

// A shortcut letter matches the logical key while the layout types ASCII and the physical key only on a layout such as Greek, because KeyCode KeyW sits on the Z of AZERTY
fn is_letter_key(event: &KeyEvent, letter: &str, code: KeyCode) -> bool {
    match &event.logical_key {
        Key::Character(text) if text.is_ascii() => text.eq_ignore_ascii_case(letter),
        _ => event.physical_key == PhysicalKey::Code(code),
    }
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

fn write_cells(
    ui: &mut Ui<&mut LayoutSolver>,
    tab: &Tab,
    rects: &[ClipRect; 4],
    edited: Option<&str>,
    revealed_view: Option<usize>,
    always_shows_address_bar: bool,
) {
    ui.node(Style::new().expand_w().expand_h());
    for (index, &rect) in rects.iter().enumerate().take(tab.views.len()) {
        let edited = edited.filter(|_| index == tab.active_view);
        let is_revealed = revealed_view == Some(index);
        ui.overlay_at(rect.min_x, rect.min_y, |ui| {
            write_cell(
                ui,
                tab,
                index,
                rect,
                edited,
                is_revealed,
                always_shows_address_bar,
            );
        });
    }
}

fn write_cell(
    ui: &mut Ui<&mut LayoutSolver>,
    tab: &Tab,
    index: usize,
    rect: ClipRect,
    edited: Option<&str>,
    is_revealed: bool,
    always_shows_address_bar: bool,
) {
    let view = &tab.views[index];
    let banner = view.get_banner();
    let open_error = tab
        .open_error
        .as_deref()
        .filter(|_| index == tab.active_view);
    let has_banners = open_error.is_some() || banner.is_some();
    let shows_bar = is_bar_always_shown(view, always_shows_address_bar)
        || edited.is_some()
        || is_revealed
        || has_banners
        || view.bar_reveal != BarReveal::None;
    let cell = Style::new().col().w(rect.get_width()).h(rect.get_height());
    ui.container(cell, |ui| {
        if shows_bar {
            write_view_bar(ui, index, view, edited, tab.views.len() > 1);
        }
        if !has_banners {
            return;
        }
        let banners = Style::new()
            .col()
            .expand_w()
            .pad(BODY_PADDING)
            .gap(BANNER_GAP);
        ui.container(banners, |ui| {
            if let Some(text) = open_error {
                ui.banner(Tone::Danger, text, |ui| {
                    ui.icon_button(DISMISS_OPEN_ERROR, ICON_CLOSE);
                });
            }
            if let Some(banner) = &banner {
                ui.banner(banner.tone, &banner.text, |ui| {
                    let reload = id_idx(RELOAD_VIEW_ID_NAME, index as u32);
                    ui.button(reload, "Reload", Variant::Secondary);
                    if banner.tone == Tone::Warning {
                        let resume = id_idx(RESUME_ID_NAME, index as u32);
                        ui.button(resume, "Resume", Variant::Secondary);
                    }
                });
            }
        });
    });
}

fn write_view_bar(
    ui: &mut Ui<&mut LayoutSolver>,
    index: usize,
    view: &View,
    edited: Option<&str>,
    is_closable: bool,
) {
    let theme = ui.theme;
    let bar = BAR_STYLE.bg(theme.bg).id(VIEW_BAR);
    let address = view.get_address();
    ui.container(bar, |ui| {
        ui.icon_button(id_idx(BAR_RELOAD_ID_NAME, index as u32), ICON_RELOAD);
        let field = ui.style_text_field(id_idx(ADDRESS_ID_NAME, index as u32));
        let field = if edited.is_some() {
            field.border(theme.primary, 1)
        } else {
            field
        };
        ui.text_field_copy(field, edited.unwrap_or(&address));
        if let Some(guest) = view.get_guest()
            && let Some(status) = guest.format_key_status()
        {
            ui.badge(&status, guest.pick_key_tone());
        }
        if is_closable {
            ui.icon_button(id_idx(VIEW_CLOSE_ID_NAME, index as u32), ICON_CLOSE);
        }
    });
}

fn write_bar_button(ui: &mut Ui<&mut LayoutSolver>, id: u64, icon: char, is_enabled: bool) {
    if is_enabled {
        ui.icon_button(id, icon);
        return;
    }
    let color = with_alpha(ui.theme.text_muted, DISABLED_ALPHA);
    let disabled = ui.style_icon_button(0).text_color(color);
    ui.text(disabled, pick_icon_text(icon));
}

fn write_dividers(ui: &mut Ui<&mut LayoutSolver>, lines: [Option<ClipRect>; 4], highlighted: u64) {
    let theme = ui.theme;
    let band_offset = i32::from(DIVIDER_BAND_PX / 2);
    for (divider, line) in DIVIDERS.into_iter().zip(lines) {
        let Some(line) = line else {
            continue;
        };
        let line_color = if highlighted == divider || highlighted == DIVIDER_CROSS {
            theme.primary
        } else {
            theme.border
        };
        let band = Style::new().center_main().id(divider);
        if divider == DIVIDER_CROSS {
            let cross = band.w(DIVIDER_BAND_PX).h(DIVIDER_BAND_PX);
            ui.overlay_at(line.min_x - band_offset, line.min_y - band_offset, |ui| {
                ui.node(cross);
            });
        } else if line.min_x == line.max_x {
            let band = band.row().w(DIVIDER_BAND_PX).h(line.get_height());
            ui.overlay_at(line.min_x - band_offset, line.min_y, |ui| {
                ui.container(band, |ui| {
                    let line = Style::new().w(DIVIDER_LINE_PX).expand_h().bg(line_color);
                    ui.node(line);
                });
            });
        } else {
            let band = band.col().w(line.get_width()).h(DIVIDER_BAND_PX);
            ui.overlay_at(line.min_x, line.min_y - band_offset, |ui| {
                ui.container(band, |ui| {
                    let line = Style::new().h(DIVIDER_LINE_PX).expand_w().bg(line_color);
                    ui.node(line);
                });
            });
        }
    }
}

fn write_scrollbars(
    ui: &mut Ui<&mut LayoutSolver>,
    tab: &Tab,
    rects: &[ClipRect; 4],
    highlighted: Option<usize>,
) {
    let theme = ui.theme;
    for (index, (view, &rect)) in tab.views.iter().zip(rects).enumerate() {
        let Some(thumb) = view.calculate_scroll_thumb() else {
            continue;
        };
        let is_highlighted = highlighted == Some(index);
        let width = if is_highlighted {
            SCROLLBAR_HOT_THUMB_PX
        } else {
            SCROLLBAR_THUMB_PX
        };
        let color = if is_highlighted {
            theme.text_muted
        } else {
            with_alpha(theme.text_muted, SCROLLBAR_REST_ALPHA)
        };
        let band_x = rect.max_x - i32::from(SCROLLBAR_BAND_PX);
        ui.overlay_at(band_x, rect.min_y, |ui| {
            let band = Style::new()
                .col()
                .center_cross()
                .w(SCROLLBAR_BAND_PX)
                .h(rect.get_height())
                .id(id_idx(SCROLLBAR_ID_NAME, index as u32));
            ui.container(band, |ui| {
                ui.node(Style::new().h(clamp_to_u16(thumb.offset as u32)));
                let bar = Style::new()
                    .w(width)
                    .h(clamp_to_u16(thumb.length as u32))
                    .radius(width / 2)
                    .bg(color);
                ui.node(bar);
            });
        });
    }
}

fn write_active_border(ui: &mut Ui<&mut LayoutSolver>, rect: ClipRect) {
    let border = Style::new()
        .w(rect.get_width())
        .h(rect.get_height())
        .border(ui.theme.primary, 1);
    ui.overlay_at(rect.min_x, rect.min_y, |ui| {
        ui.node(border);
    });
}

fn write_autoscroll_ring(ui: &mut Ui<&mut LayoutSolver>, origin: [i16; 2]) {
    let color = ui.theme.text;
    let ring = Style::new()
        .center_main()
        .center_cross()
        .w(AUTOSCROLL_RING_PX)
        .h(AUTOSCROLL_RING_PX)
        .radius(AUTOSCROLL_RING_PX / 2)
        .border(color, 2);
    let dot = Style::new()
        .w(AUTOSCROLL_DOT_PX)
        .h(AUTOSCROLL_DOT_PX)
        .radius(AUTOSCROLL_DOT_PX / 2)
        .bg(color);
    let [x, y] = origin.map(|value| i32::from(value) - i32::from(AUTOSCROLL_RING_PX / 2));
    ui.overlay_at(x, y, |ui| {
        ui.container(ring, |ui| {
            ui.node(dot);
        });
    });
}

fn write_menu(ui: &mut Ui<&mut LayoutSolver>, has_settings_warning: bool) {
    let panel = ui
        .style_panel()
        .col()
        .w(MENU_WIDTH)
        .pad(MENU_PADDING)
        .gap(MENU_GAP)
        .id(MENU_PANEL);
    ui.container(panel, |ui| {
        ui.container(Style::new().col().expand_w(), |ui| {
            let settings = style_menu_item(ui, OPEN_SETTINGS);
            ui.text(settings, "Settings");
            if has_settings_warning {
                let place = Style::new().overlay().anchor_right().anchor_center_y();
                write_warning_dot(ui, place.pad_xy(MENU_DOT_INSET, 0));
            }
        });
        let about = style_menu_item(ui, OPEN_ABOUT);
        ui.text(about, "About");
        let licenses = style_menu_item(ui, OPEN_LICENSES);
        ui.text(licenses, "Licenses");
        let devtools = style_menu_item(ui, MENU_DEVTOOLS);
        ui.text(devtools, "DevTools");
    });
}

fn style_menu_item(ui: &mut Ui<&mut LayoutSolver>, id: u64) -> Style {
    ui.style_button(id, Variant::Ghost)
        .expand_w()
        .font(MENU_FONT_PX)
}

fn write_warning_dot(ui: &mut Ui<&mut LayoutSolver>, place: Style) {
    let dot = Style::new()
        .w(WARNING_DOT_PX)
        .h(WARNING_DOT_PX)
        .radius(WARNING_DOT_PX / 2)
        .bg(ui.theme.pick_tone_color(Tone::Warning));
    ui.container(place, |ui| {
        ui.node(dot);
    });
}

fn write_about(ui: &mut Ui<&mut LayoutSolver>) {
    let theme = ui.theme;
    let panel = ui
        .style_panel()
        .row()
        .center_cross()
        .overlay()
        .anchor_center()
        .w(ABOUT_WIDTH)
        .pad(ABOUT_PADDING)
        .id(ABOUT_PANEL);
    ui.container(panel, |ui| {
        let heading = Style::new().expand_w().font(16).text_color(theme.text);
        ui.text(heading, format_args!("nak {}", env!("CARGO_PKG_VERSION")));
        ui.icon_button(ABOUT_CLOSE, ICON_CLOSE);
    });
}

fn calculate_body_rect(window_w: u32, window_h: u32) -> ClipRect {
    let body_h = window_h.saturating_sub(BAR_HEIGHT.into());
    ClipRect::from_viewport(
        0,
        BAR_HEIGHT.into(),
        clamp_to_i32(window_w),
        clamp_to_i32(body_h),
    )
}

fn clamp_to_i32(value: u32) -> i32 {
    i32::try_from(value).unwrap_or(i32::MAX)
}

fn clamp_to_u16(value: u32) -> u16 {
    u16::try_from(value).unwrap_or(u16::MAX)
}

#[cfg(test)]
mod tests {
    use std::env;
    use std::fs;
    use std::path::PathBuf;
    use std::process;
    use std::thread;

    use super::*;
    use crate::atlas::PIXELS;
    use crate::data_dir::tests::TempDir;
    use crate::fetch::{FetchedBody, LoadError, LoadTimings};
    use crate::layout::NodeRect;
    use crate::pipeline::{build_guests, filter_primitives, read_guest_elf};
    use crate::renderer::RING_SLOT_BYTES;
    use crate::sandbox::test_support::{
        TEST_KEY, build_field_steps_image, build_panic_image, build_timed_redraw_image,
        counted_loop_image, counted_output_loop_image, signed_image, test_header,
    };
    use crate::sandbox::{MAX_FRAME_INSTRUCTIONS, NakInstance, verify_nak};
    use crate::scroll::{DEFAULT_WHEEL_LINES, ScrollPreferences};
    use crate::settings::tests::read_temp_settings;
    use crate::settings::{Settings, SettingsAction};
    use crate::view::{GuestAddress, SLOW_REDRAW_JOBS, calculate_hot_frame_instructions};
    use nak_abi::{
        FRAME_BUTTON_BACKWARD, FRAME_BUTTON_FIRE, FRAME_BUTTON_FORWARD, FRAME_BUTTON_MENU,
        FRAME_BUTTON_NEXT_WEAPON, FRAME_BUTTON_PREVIOUS_WEAPON, FRAME_BUTTON_USE,
        FRAME_OUTPUT_HOVER_WAKE, FRAME_OUTPUT_REQUEST_REDRAW, FRAME_OUTPUT_WANTS_CAPTURE,
        LAYOUT_WIDTH_PERMILLE, PRIM_KIND_BOX, PRIM_KIND_ICON_RGBA,
    };
    use winit::event::MouseButton;
    use winit::keyboard::NamedKey::{ArrowDown, ArrowUp, End, Home, PageDown, Space};

    const ANIMATE: u64 = id("animate");
    const INPUT_LINE: u64 = id("input_line");
    const FIELD_ID_NAME: &str = "field";
    const FOCUS_FIELD: u64 = id("focus_field");
    const SENT: u64 = id("sent");
    const NOTES: u64 = id("notes");
    const ANIMATION_WAIT: Duration = Duration::from_millis(20);
    const REDRAW_AT_US: u64 = 2_500;
    const REDRAW_WAKE: Duration = Duration::from_millis(3);
    const LATER_REDRAW_AT_US: u64 = 5_500;
    const LATER_REDRAW_WAKE: Duration = Duration::from_millis(6);
    const CLOCK_MARGIN: Duration = Duration::from_secs(3 * 60 * 60);
    // The counted loop runs two instructions per iteration, so this count lands each frame halfway between the hot threshold and the limit
    const HOT_LOOP_ITERATIONS: u32 =
        (calculate_hot_frame_instructions(MAX_FRAME_INSTRUCTIONS) + MAX_FRAME_INSTRUCTIONS) / 4;
    const THUMB_DRAG_PX: i32 = 100;
    const OFF_GRID_SCROLL_Y: i32 = 151;
    const HOVER_SCROLL_PX: i32 = 60;
    const DIVIDER_PAST_EDGE_X: f64 = 1273.0;
    const LOAD_WAIT: Duration = Duration::from_secs(10);
    const CACHE_IDLE_FRAMES: usize = 5;
    const TELEMETRY_SECTION: u64 = id_idx("section", 2);
    const STEP_FIELD: u64 = id("step_field");
    const NEXT_STEP_FIELD: u64 = id("next_step_field");
    const SMOOTH_SCROLL: ScrollPreferences = ScrollPreferences {
        is_smooth: true,
        wheel_step: WheelStep::Lines(DEFAULT_WHEEL_LINES),
        track_pages: false,
    };
    const GLIDE_FRAME: Duration = Duration::from_micros(16_667);
    const GLIDE_REFRESH_RATES: [u32; 3] = [60, 144, 240];

    // Catches a tab id built from the index, which sends a click or Ctrl+Shift+W to the wrong tab after a close, an active index that stays put when a tab to its left closes, and a close of the last tab that leaves a window with no tab or keeps the window open.
    #[test]
    fn closing_a_tab_keeps_the_active_one_by_serial_and_closing_the_last_requests_the_exit() {
        let mut shell = Shell::new(View::from_page(HostPage::Home));
        for _ in 0..2 {
            shell.apply_shell_action(NEW_TAB, 1280, 800);
        }
        shell.apply_shell_action(id_idx(TAB_ID_NAME, 1), 1280, 800);

        shell.apply_shell_action(id_idx(TAB_CLOSE_ID_NAME, 0), 1280, 800);
        assert_eq!(shell.tabs[shell.active].serial, 1);
        shell.apply_shell_action(id_idx(TAB_CLOSE_ID_NAME, 1), 1280, 800);
        assert_eq!(shell.tabs[shell.active].serial, 2);
        assert!(!shell.exit_requested);
        shell.apply_shell_action(id_idx(TAB_CLOSE_ID_NAME, 2), 1280, 800);
        assert!(shell.exit_requested);
        assert_eq!(shell.tabs.len(), 1);
    }

    // Catches a frame after a pause that leaves the F12 numbers from before the pause on screen, and a host that keeps asking for frames or asks while the Performance rows are hidden.
    #[test]
    fn a_frame_after_a_pause_asks_for_one_more_frame_only_while_the_performance_rows_show() {
        let mut shell = Shell::new(View::from_page(HostPage::Home));
        let start = Instant::now();
        let record = |shell: &mut Shell, ms: u64| {
            shell.record_renderer_timings(
                0.0,
                0.0,
                0.0,
                0.0,
                "Mailbox",
                0,
                0,
                start + Duration::from_millis(ms),
            )
        };
        assert!(!record(&mut shell, 0));
        shell.devtools.visible = true;
        shell.devtools.tab = DevToolsTab::Elements;
        assert!(!record(&mut shell, 1000));
        shell.devtools.tab = DevToolsTab::Performance;
        assert!(record(&mut shell, 2000));
        assert!(!record(&mut shell, 2010));
        shell.devtools.visible = false;
        assert!(!record(&mut shell, 3000));
    }

    // Catches a View cursor that advances by the count of the first solve of a View when its second solve wrote a different count, or a View slice that runs into the shell reserve, which overlaps or drops primitives between panes.
    #[test]
    fn four_panes_and_the_shell_share_the_ring_slot_and_every_pane_draws_inside_its_rect() {
        let mut shell = Shell::new(View::from_page(HostPage::Home));
        shell.render_opening_frame(1280, 800);
        let ring_primitives = RING_SLOT_BYTES / size_of::<GpuPrimitive>();
        let mut primitives = vec![GpuPrimitive::default(); ring_primitives];
        let mut atlas = vec![0u8; 4096];
        let atlas_dynamic_base = PIXELS.len().next_multiple_of(4) as u32;
        for _ in 0..3 {
            shell.apply_shell_action(NEW_VIEW, 1280, 800);
        }
        let mut draw = |shell: &mut Shell| {
            let mut slot = FrameSlot {
                primitives: &mut primitives,
                atlas_dynamic: &mut atlas,
                atlas_dynamic_base,
                viewport_w: 1280,
                viewport_h: 800,
            };
            shell.render_frame(&mut slot)
        };
        draw(&mut shell);
        shell.record_pointer(PhysicalPosition::new(900.0, 600.0));
        let frame = draw(&mut shell);

        let rects = shell.calculate_view_rects();
        let mut view_primitives = 0;
        for (index, rect) in rects.iter().enumerate() {
            let mut scratch = vec![GpuPrimitive::default(); 1024];
            let solved = shell.get_view_mut(index).solve(*rect, -1, -1, &mut scratch);
            assert!(solved.emitted_primitives > 0);
            let pane = &primitives[view_primitives..view_primitives + solved.emitted_primitives];
            assert!(pane.iter().all(|primitive| {
                rect.contains(primitive.pos[0] as i32, primitive.pos[1] as i32)
            }));
            view_primitives += solved.emitted_primitives;
        }
        assert!(view_primitives <= ring_primitives - SHELL_PRIMITIVES);
        let mut shell_scratch = vec![GpuPrimitive::default(); SHELL_PRIMITIVES];
        let shell_primitives = shell
            .solve_shell(1280, 800, &mut shell_scratch)
            .emitted_primitives;
        assert_eq!(frame.primitive_count, view_primitives + shell_primitives);
    }

    // Catches a full dynamic atlas that fails the pane whose picture no longer fits, a copy frame that stops counting the dropped picture, a picture primitive drawn with no pixels behind it, and a kept solve that never places the picture again once the atlas has room.
    #[test]
    fn a_picture_past_a_full_dynamic_atlas_is_dropped_and_drawn_once_the_atlas_has_room() {
        let files = GuestFiles::write("full_atlas", 1);
        let mut shell = open_workspace_guest(&files, "showcase");
        shell.apply_shell_action(NEW_VIEW, 1280, 800);
        let showcase = View::open_file(&files.paths[0]).unwrap();
        shell.load_into_view(1, Ok(showcase), 1280, 800);
        let mut buffers = FrameBuffers::new();
        buffers.draw(&mut shell);
        for index in 0..2 {
            shell.get_view_mut(index).scroll_by(-1_000_000);
        }
        let mut draw_pictures = |shell: &mut Shell| {
            let frame = buffers.draw(shell);
            let drawn = &buffers.primitives[..frame.primitive_count];
            filter_primitives(drawn, PRIM_KIND_ICON_RGBA).len()
        };
        for _ in 0..CACHE_IDLE_FRAMES {
            assert_eq!(draw_pictures(&mut shell), 1);
            assert_eq!(shell.devtools.timings.dropped_primitives, 1);
        }
        let view = shell.get_view(1);
        assert!(view.is_running() && view.is_copying_kept_solve());

        shell.load_into_view(0, Ok(View::from_page(HostPage::Home)), 1280, 800);
        assert_eq!(draw_pictures(&mut shell), 1);
        assert!(shell.get_view(1).is_copying_kept_solve());
        assert_eq!(shell.devtools.timings.dropped_primitives, 0);
    }

    // Catches a job adopted by a View other than the one that sent it, a frame that hands both panes to workers, a pane that the frame leaves out, and a held job and a worker job that draw different frames of the same guest.
    #[test]
    fn two_panes_that_run_in_one_frame_take_one_worker_and_draw_what_they_draw_one_at_a_time() {
        let files = GuestFiles::write("two_panes", 2);
        let showcase = nak_pack::pack(&read_guest_elf("showcase"), &TEST_KEY).unwrap();
        let open_panes = |files: &GuestFiles| {
            let mut shell = open_workspace_guest(files, "hello");
            fs::write(&files.paths[1], &showcase.image).unwrap();
            shell.apply_shell_action(NEW_VIEW, 1280, 800);
            shell.load_into_view(1, View::open_file(&files.paths[1]), 1280, 800);
            shell
        };
        let mut buffers = FrameBuffers::new();
        let mut parallel = open_panes(&files);
        buffers.draw(&mut parallel);
        for index in 0..2 {
            parallel.get_view_mut(index).input.pending_click = Some(0);
        }
        let frame = buffers.draw(&mut parallel);
        let workers = if cfg!(target_arch = "x86_64") { 1 } else { 2 };
        assert_eq!(parallel.workers.count_workers(), workers);
        assert!((0..2).all(|index| !parallel.get_view(index).is_in_flight()));
        let drawn = buffers.primitives[..frame.primitive_count].to_vec();

        let mut serial = open_panes(&files);
        buffers.draw(&mut serial);
        let rects = serial.calculate_view_rects();
        for (index, &rect) in rects.iter().enumerate().take(2) {
            serial.render_view(index, rect, false);
        }
        let frame = buffers.draw(&mut serial);
        assert_eq!(
            bytemuck::cast_slice::<GpuPrimitive, u8>(&buffers.primitives[..frame.primitive_count]),
            bytemuck::cast_slice::<GpuPrimitive, u8>(&drawn)
        );
    }

    // Catches a held job picked by the order of the panes, which leaves the heaviest job of the frame on a worker, and a held job that a pane of a close average takes over.
    #[test]
    #[cfg(target_arch = "x86_64")]
    fn the_heavier_pane_holds_its_job_whichever_pane_sends_first_and_only_past_half_again_the_held_one()
     {
        let files = GuestFiles::write("heavier_held", 2);
        let mut shell = open_two_guests(&files);
        FrameBuffers::new().draw(&mut shell);
        let mut find_held_index = |order: [usize; 2], avg_job_us: [f64; 2]| {
            let mut awaited = [false; MAX_VIEWS];
            for index in order {
                shell.get_view_mut(index).set_avg_job_us(avg_job_us[index]);
                let rect = shell.calculate_view_rects()[index];
                let context = shell.build_frame_context(index, rect, false, 0);
                awaited[index] = shell.send_awaited_view_render(index, context);
            }
            let held_index = shell.held.as_ref().map(|held| held.index);
            shell.wait_for_view_jobs(awaited, false);
            held_index
        };
        assert_eq!(find_held_index([0, 1], [100.0, 200.0]), Some(1));
        assert_eq!(find_held_index([1, 0], [100.0, 200.0]), Some(1));
        assert_eq!(find_held_index([0, 1], [100.0, 130.0]), Some(0));
    }

    // Catches a lone JIT pane whose awaited job goes to a worker, which pays the handoff in every frame, an interpreter job held on the main thread where the deadline cannot cut its wait, an opening frame at startup that goes to a worker or leaves the next frame waiting for opening frames, and a job of either engine that the frame leaves out.
    #[test]
    #[cfg(target_arch = "x86_64")]
    fn a_lone_pane_runs_its_startup_frame_and_jit_jobs_on_the_main_thread_and_interpreter_jobs_on_a_worker()
     {
        let files = GuestFiles::write("held_by_engine", 1);
        for uses_interpreter in [false, true] {
            let mut view = View::open_file(&files.paths[0]).unwrap();
            if uses_interpreter {
                view.switch_engine();
            }
            assert_eq!(view.get_guest().unwrap().uses_jit(), !uses_interpreter);
            let mut shell = Shell::new(view);
            let mut buffers = FrameBuffers::new();
            shell.render_opening_frame(1280, 800);
            assert_eq!(shell.workers.count_workers(), 0);
            assert!(!shell.awaits_opening_frames && !shell.get_view(0).is_in_flight());
            shell.get_view_mut(0).input.pending_click = Some(0);
            shell.devtools.timings.guest_fuel.instructions = 0;
            buffers.draw(&mut shell);
            assert_eq!(shell.workers.count_workers(), usize::from(uses_interpreter));
            assert!(!shell.get_view(0).is_in_flight());
            assert!(shell.devtools.timings.guest_fuel.instructions > 0);
        }
    }

    // Catches a pointer that leaves the window from an element without id while the Elements tab shows its pane, which left the inspector boxes painted with no frame to clear them.
    #[test]
    fn leaving_the_window_from_an_inspected_pane_draws_a_frame() {
        let mut shell = Shell::new(View::from_page(HostPage::Home));
        shell.render_opening_frame(1280, 800);
        shell.apply_shell_action(DEVTOOLS, 1280, 800);
        shell.apply_shell_action(DevToolsTab::Elements.get_id(), 1280, 800);
        let ring_primitives = RING_SLOT_BYTES / size_of::<GpuPrimitive>();
        let mut primitives = vec![GpuPrimitive::default(); ring_primitives];
        let mut atlas = vec![0u8; 4096];
        let mut slot = FrameSlot {
            primitives: &mut primitives,
            atlas_dynamic: &mut atlas,
            atlas_dynamic_base: PIXELS.len().next_multiple_of(4) as u32,
            viewport_w: 1280,
            viewport_h: 800,
        };
        shell.render_frame(&mut slot);
        shell.record_pointer(PhysicalPosition::new(200.0, 700.0));
        shell.render_frame(&mut slot);
        assert_eq!(shell.get_view(0).hit_test(200, 700), 0);
        assert!(shell.devtools.inspected_element.is_some());
        assert!(shell.record_pointer_left());
    }

    // Catches a Reload that keeps the inspected element or the text selection of the frame before it, so the Elements tab reads that index into the fresh opening frame and Ctrl+C copies text the guest no longer draws.
    #[test]
    fn a_reload_forgets_the_inspected_element_and_the_selection() {
        let files = GuestFiles::write("reload", 1);
        let mut shell = Shell::new(View::open_file(&files.paths[0]).unwrap());
        shell.render_opening_frame(1280, 800);
        shell.devtools.inspected_element = Some(InspectedElement {
            serial: 0,
            view_index: 0,
            element_index: 0,
        });
        let start = TextPos {
            element_index: 0,
            byte_offset: 0,
        };
        shell.get_view_mut(0).input.selection = Some(TextSelection {
            anchor: start,
            focus: TextPos {
                byte_offset: 4,
                ..start
            },
            element_count: 1,
        });
        shell.reload_view(0, 1280, 800);
        assert!(shell.get_view(0).is_running());
        assert!(shell.devtools.inspected_element.is_none());
        assert!(shell.get_view(0).input.selection.is_none());
    }

    #[test]
    fn a_long_load_error_wraps_inside_its_pane_and_keeps_the_reload_button_inside() {
        let remote = RemoteAddress::parse("nak://127.0.0.1:1/hello.nak").unwrap();
        let (load_sender, _) = mpsc::channel();
        let mut view = View::open_remote(remote, &load_sender, &Arc::new(Mutex::new(None)));
        let message = "word ".repeat(40);
        view.finish_load(Err(LoadError::Connect(message.trim_end().to_owned())));
        let mut shell = Shell::new(view);
        shell.render_opening_frame(400, 300);
        shell.body_rect = calculate_body_rect(400, 300);
        shell.build_shell_ui(400, 0);
        shell.solve_shell(400, 300, &mut []);
        let pane = shell.get_tab().calculate_pane_rects(shell.body_rect)[0];
        let reload = find_shell_rect(&shell, id_idx(RELOAD_VIEW_ID_NAME, 0)).unwrap();
        assert!(
            reload.x >= pane.min_x && reload.x + reload.w <= pane.max_x,
            "the Reload button at x {} w {} leaves the pane from {} to {}",
            reload.x,
            reload.w,
            pane.min_x,
            pane.max_x
        );
    }

    #[test]
    fn a_failed_guest_does_not_run_again_when_its_tab_comes_back() {
        let files = GuestFiles::write("failed_guest", 1);
        fs::write(&files.paths[0], signed_image(test_header(4, 0, 0), &[0; 4])).unwrap();
        let mut shell = Shell::new(View::open_file(&files.paths[0]).unwrap());
        shell.render_opening_frame(1280, 800);
        assert!(shell.get_view(0).get_banner().is_some());
        shell.apply_shell_action(NEW_TAB, 1280, 800);
        shell.devtools.timings.guest_fuel.instructions = u32::MAX;
        let first_tab = id_idx(TAB_ID_NAME, shell.tabs[0].serial);
        shell.apply_shell_action(first_tab, 1280, 800);
        assert_eq!(shell.active, 0);
        assert_eq!(shell.devtools.timings.guest_fuel.instructions, u32::MAX);

        let files = GuestFiles::write("failed_reload", 1);
        let mut shell = Shell::new(View::open_file(&files.paths[0]).unwrap());
        fs::remove_file(&files.paths[0]).unwrap();
        shell.reload_view(0, 1280, 800);
        assert!(shell.get_view(0).get_banner().is_some());
        shell.apply_shell_action(NEW_TAB, 1280, 800);
        shell.devtools.timings.guest_fuel.instructions = u32::MAX;
        let first_tab = id_idx(TAB_ID_NAME, shell.tabs[0].serial);
        shell.apply_shell_action(first_tab, 1280, 800);
        assert_eq!(shell.devtools.timings.guest_fuel.instructions, u32::MAX);
        assert!(shell.get_view(0).get_banner().is_some());
    }

    // Catches a symbol reply that apply_loads drops or hands to no View, so a served crash never names its function.
    #[test]
    fn the_symbol_table_of_a_served_crash_reaches_the_banner_through_the_load_channel() {
        build_guests();
        let packed = nak_pack::pack(&read_guest_elf("hang"), &TEST_KEY).unwrap();
        let dir = env::temp_dir().join(format!("nak-shell-symbols-{}", process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("hang.nak"), &packed.image).unwrap();
        fs::write(dir.join("hang.sym"), packed.format_symbols()).unwrap();
        let bind = "127.0.0.1:0".parse().unwrap();
        let server =
            nakd::Server::bind(&dir, bind, nakd::MAX_ACTIVE_CONNECTIONS, nakd::IO_TIMEOUT).unwrap();
        let addr = server.read_local_addr().unwrap();
        thread::spawn(move || server.serve());

        let remote = RemoteAddress::parse(&format!("nak://{addr}/hang")).unwrap();
        let mut shell = Shell::open_remote(remote);
        let mut buffers = FrameBuffers::new();
        let read_banner = |shell: &Shell| shell.get_view(0).get_banner().map(|banner| banner.text);
        let give_up = Instant::now() + LOAD_WAIT;
        while !read_banner(&shell).is_some_and(|text| text.contains("(nak_render+0x")) {
            assert!(Instant::now() < give_up, "{:?}", read_banner(&shell));
            shell.apply_loads(1280, 800);
            buffers.draw(&mut shell);
            thread::sleep(ANIMATION_WAIT);
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_symbol_table_comes_with_the_load_under_on_load_and_with_the_fault_under_on_fault() {
        build_guests();
        let packed = nak_pack::pack(&read_guest_elf("hang"), &TEST_KEY).unwrap();
        let dir = TempDir::create("shell-symbol-fetch");
        let table_path = dir.path.join("hang.sym");
        let table = packed.format_symbols();
        fs::write(dir.path.join("hang.nak"), &packed.image).unwrap();
        fs::write(&table_path, &table).unwrap();
        let bind = "127.0.0.1:0".parse().unwrap();
        let server = nakd::Server::bind(
            &dir.path,
            bind,
            nakd::MAX_ACTIVE_CONNECTIONS,
            nakd::IO_TIMEOUT,
        )
        .unwrap();
        let addr = server.read_local_addr().unwrap();
        thread::spawn(move || server.serve());

        let open = |fetches_symbols_on_load: bool| {
            let remote = RemoteAddress::parse(&format!("nak://{addr}/hang")).unwrap();
            let mut shell = Shell::open_remote(remote);
            shell.settings.values.fetches_symbols_on_load = fetches_symbols_on_load;
            shell
        };
        let apply_next_load = |shell: &mut Shell| {
            let result = shell.loads.recv_timeout(LOAD_WAIT).unwrap();
            let is_table = matches!(result.payload, LoadPayload::Symbol(_));
            shell.load_sender.send(result).unwrap();
            assert!(shell.apply_loads(1280, 800));
            is_table
        };
        let read_banner = |shell: &Shell| shell.get_view(0).get_banner().unwrap().text;
        let mut buffers = FrameBuffers::new();

        let mut before_fault = open(true);
        assert!(!apply_next_load(&mut before_fault));
        assert!(apply_next_load(&mut before_fault));
        fs::remove_file(&table_path).unwrap();
        buffers.draw(&mut before_fault);
        let banner = read_banner(&before_fault);
        assert!(banner.contains("(nak_render+0x"), "{banner}");

        fs::write(&table_path, &table).unwrap();
        let mut after_fault = open(true);
        assert!(!apply_next_load(&mut after_fault));
        buffers.draw(&mut after_fault);
        let banner = read_banner(&after_fault);
        assert!(
            banner.contains("pc 0x") && !banner.contains("+0x"),
            "{banner}"
        );
        assert!(apply_next_load(&mut after_fault));
        let banner = read_banner(&after_fault);
        assert!(banner.contains("(nak_render+0x"), "{banner}");

        let mut on_fault = open(false);
        assert!(!apply_next_load(&mut on_fault));
        assert!(!on_fault.get_view(0).is_fetching_symbol_table());
        buffers.draw(&mut on_fault);
        assert!(on_fault.get_view(0).is_fetching_symbol_table());
    }

    // Catches a press on page text or on a DevTools row that starts no selection, a drag that keeps the arrow cursor, a press on one surface that leaves the selection of the other in place, a press on a shell button that clears the page selection, a press that closes the address edit and so leaves its drag with a selection counted on the old shell elements, and a drag that outlives a change of tab.
    #[test]
    fn a_drag_selects_page_text_or_a_devtools_row_and_each_press_clears_the_other() {
        let mut shell = Shell::new(View::from_page(HostPage::Home));
        shell.render_opening_frame(1280, 800);
        shell.apply_shell_action(DEVTOOLS, 1280, 800);
        let ring_primitives = RING_SLOT_BYTES / size_of::<GpuPrimitive>();
        let mut primitives = vec![GpuPrimitive::default(); ring_primitives];
        let mut atlas = vec![0u8; 4096];
        let mut slot = FrameSlot {
            primitives: &mut primitives,
            atlas_dynamic: &mut atlas,
            atlas_dynamic_base: PIXELS.len().next_multiple_of(4) as u32,
            viewport_w: 1280,
            viewport_h: 800,
        };
        shell.render_frame(&mut slot);
        let find_text_rect = |solver: &LayoutSolver, after: usize| {
            let elements = solver.elements();
            let index = (after..elements.len())
                .find(|&index| elements[index].text_len > 0 && elements[index].id == 0)
                .unwrap();
            solver.get_node_rect(index)
        };
        let page_text = find_text_rect(shell.get_view(0).get_solver(), 0);
        let network_tab = DevToolsTab::Network.get_id();
        let elements = shell.shell_solver.elements();
        let after_tabs = elements
            .iter()
            .position(|element| element.id == network_tab);
        let devtools_row = find_text_rect(&shell.shell_solver, after_tabs.unwrap());
        let drag_across = |shell: &mut Shell, slot: &mut FrameSlot<'_>, rect: NodeRect| {
            let move_to = |shell: &mut Shell, x: i32| {
                let position = PhysicalPosition::new(f64::from(x), f64::from(rect.y + 4));
                shell.record_pointer(position)
            };
            move_to(shell, rect.x);
            press_left(shell);
            shell.render_frame(slot);
            move_to(shell, rect.x + 1);
            move_to(shell, rect.x + rect.w);
            assert_eq!(shell.render_frame(slot).cursor, CursorIcon::Text);
            assert!(release_left(shell));
        };

        drag_across(&mut shell, &mut slot, page_text);
        let view = shell.get_view(0);
        let page_selection = view.input.selection.unwrap();
        let selected_page_text = view.get_solver().collect_selected_text(page_selection);
        assert_eq!(selected_page_text.as_deref(), Some("nak"));
        let performance_tab = DevToolsTab::Performance.get_id();
        let elements = shell.shell_solver.elements();
        let tab_button = elements
            .iter()
            .position(|element| element.id == performance_tab);
        let tab_button = shell.shell_solver.get_node_rect(tab_button.unwrap());
        let on_tab_button =
            PhysicalPosition::new(f64::from(tab_button.x + 4), f64::from(tab_button.y + 4));
        shell.record_pointer(on_tab_button);
        press_left(&mut shell);
        shell.render_frame(&mut slot);
        assert!(!matches!(shell.mode, Mode::Dragging(_)));
        assert!(release_left(&mut shell));
        assert!(shell.get_view(0).input.selection.is_some());

        shell.apply_shell_action(id_idx(ADDRESS_ID_NAME, 0), 1280, 800);
        shell.render_frame(&mut slot);
        drag_across(&mut shell, &mut slot, devtools_row);
        assert!(shell.get_view(0).input.selection.is_none());
        let shell_selection = shell.shell_selection.unwrap();
        let selected_row_text = shell.shell_solver.collect_selected_text(shell_selection);
        assert_eq!(selected_row_text.as_deref(), Some("engine"));

        let on_row =
            PhysicalPosition::new(f64::from(devtools_row.x), f64::from(devtools_row.y + 4));
        shell.record_pointer(on_row);
        press_left(&mut shell);
        shell.apply_shell_action(NEW_TAB, 1280, 800);
        assert!(!matches!(shell.mode, Mode::Dragging(_)));
        assert!(release_left(&mut shell));
    }

    // Catches a Ctrl+A that leaves a DevTools selection for Ctrl+C to copy first, a select all that takes the button labels or misses the first or the last text of the page, and a Ctrl+A that skips the address in edit and selects the page.
    #[test]
    fn ctrl_a_selects_the_whole_page_without_its_button_labels_and_stays_inside_an_edit() {
        let files = GuestFiles::write("select_all", 1);
        let mut shell = open_workspace_guest(&files, "showcase");
        shell.apply_shell_action(DEVTOOLS, 1280, 800);
        FrameBuffers::new().draw(&mut shell);
        shell.shell_selection = build_whole_selection(shell.shell_solver.elements().len());
        shell.select_all_text();
        assert!(shell.shell_selection.is_none());
        let copied = shell.collect_text_to_copy().unwrap();
        assert!(
            copied.starts_with("Showcase") && copied.ends_with("Picture"),
            "{copied}"
        );
        assert!(!copied.contains("Open Modal"), "{copied}");

        shell.apply_shell_action(id_idx(ADDRESS_ID_NAME, 0), 1280, 800);
        shell.get_address_edit_mut().unwrap().place_caret(0, false);
        shell.select_all_text();
        assert_eq!(
            shell.collect_text_to_copy().as_deref(),
            Some(files.get_address(0))
        );

        let mut licenses = open_licenses_panes(0);
        FrameBuffers::new().draw(&mut licenses);
        let solver = licenses.get_view(0).get_solver();
        let text = solver.get_element_text(solver.elements().len() - 1);
        let last_line = text.trim_end().lines().last().unwrap().to_owned();
        licenses.select_all_text();
        let copied = licenses.collect_text_to_copy().unwrap();
        assert!(copied.trim_end().ends_with(&last_line), "{copied}");
    }

    // Catches a second press that selects no word, a double click on the right half of a period between letters that selects the word after it, a triple click whose line takes its line break, a drag after a double click that drops the first word or extends by characters, and a press 500 ms after the last that still counts as a double click.
    #[test]
    fn double_and_triple_clicks_select_a_word_and_a_line_and_a_drag_extends_by_words() {
        let mut shell = open_licenses_panes(0);
        FrameBuffers::new().draw(&mut shell);
        let solver = shell.get_view(0).get_solver();
        let index = (0..solver.elements().len())
            .find(|&index| solver.get_element_text(index).starts_with("Copyright"))
            .unwrap();
        let text = solver.get_element_text(index);
        let rect = solver.get_node_rect(index);
        let font_size = solver.elements()[index].font_size;
        let x_before = |pattern: &str| {
            let byte = text.find(pattern).unwrap();
            rect.x + measure_text_width(&BakedAtlas, &text[..byte], font_size)
        };
        let on_period = x_before("com/") - 1;
        let on_project = x_before("roject") + 1;
        let on_inter = x_before("nter") + 1;
        let first_line = text.lines().next().unwrap().to_owned();
        let y = rect.y + 4;
        let start = Instant::now();
        let press_at = |shell: &mut Shell, x: i32, ms: u64| {
            shell.record_pointer(PhysicalPosition::new(f64::from(x), f64::from(y)));
            let now = start + Duration::from_millis(ms);
            shell.apply_mouse_button(MouseButton::Left, true, now, 1280, 800);
            shell.collect_text_to_copy()
        };

        press_at(&mut shell, on_period, 0);
        release_left(&mut shell);
        assert_eq!(press_at(&mut shell, on_period, 100).as_deref(), Some("."));
        release_left(&mut shell);
        assert_eq!(press_at(&mut shell, on_period, 200), Some(first_line));
        release_left(&mut shell);
        assert_eq!(press_at(&mut shell, on_period, 700), None);
        release_left(&mut shell);

        press_at(&mut shell, on_project, 800);
        release_left(&mut shell);
        let word = press_at(&mut shell, on_project, 900);
        assert_eq!(word.as_deref(), Some("Project"));
        shell.record_pointer(PhysicalPosition::new(f64::from(on_inter), f64::from(y)));
        let words = shell.collect_text_to_copy();
        assert_eq!(words.as_deref(), Some("Inter Project"));
    }

    // Catches an address that takes no word on a double click or misses its whole text on a triple click, a double click on the right half of the last letter of a word that selects the colon after it, a drag after a double click that drops the first word or extends by characters, and a Shift press after a double click that extends by characters.
    #[test]
    fn the_address_selects_by_word_and_line_and_a_drag_or_a_shift_press_extends_by_words() {
        let mut shell = open_licenses_panes(0);
        let address = id_idx(ADDRESS_ID_NAME, 0);
        shell.apply_shell_action(address, 1280, 800);
        FrameBuffers::new().draw(&mut shell);
        let solver = &shell.shell_solver;
        let elements = solver.elements();
        let index = elements.iter().position(|element| element.id == address);
        let element = elements[index.unwrap()];
        let text = solver.get_element_text(index.unwrap());
        let rect = solver.get_node_rect(index.unwrap());
        let x_before = |pattern: &str| {
            let before = &text[..text.find(pattern).unwrap()];
            let width = measure_text_width(&BakedAtlas, before, element.font_size);
            rect.x + i32::from(element.padding[3]) + width
        };
        let on_about = x_before(":") - 1;
        let in_about = x_before("bout") + 1;
        let on_licenses = x_before("censes") + 1;
        let y = rect.y + rect.h / 2;
        let start = Instant::now();
        let press_at = |shell: &mut Shell, x: i32, ms: u64| {
            shell.record_pointer(PhysicalPosition::new(f64::from(x), f64::from(y)));
            let now = start + Duration::from_millis(ms);
            shell.apply_mouse_button(MouseButton::Left, true, now, 1280, 800);
            let edit = shell.get_address_edit().unwrap();
            edit.get_selected_text().map(str::to_owned)
        };

        for (ms, selected) in [
            (0, None),
            (100, Some("licenses")),
            (200, Some("about:licenses")),
        ] {
            assert_eq!(press_at(&mut shell, on_licenses, ms).as_deref(), selected);
            release_left(&mut shell);
        }
        press_at(&mut shell, on_about, 800);
        release_left(&mut shell);
        assert_eq!(
            press_at(&mut shell, on_about, 900).as_deref(),
            Some("about")
        );
        shell.record_pointer(PhysicalPosition::new(f64::from(on_licenses), f64::from(y)));
        let edit = shell.get_address_edit().unwrap();
        assert_eq!(edit.get_selected_text(), Some("about:licenses"));
        release_left(&mut shell);
        shell.record_modifiers(ModifiersState::SHIFT);
        assert_eq!(
            press_at(&mut shell, in_about, 1600).as_deref(),
            Some("about")
        );
    }

    // Catches a press in the belt that scrolls before the pointer moves, and an edge scroll that fails to start, runs on past the end, or stops one frame early and leaves the last lines out of the selection.
    #[test]
    fn a_text_drag_into_the_bottom_belt_scrolls_to_the_end_and_selects_the_last_line() {
        let mut shell = open_licenses_panes(0);
        let mut buffers = FrameBuffers::new();
        buffers.draw(&mut shell);
        let pane = shell.calculate_view_rects()[0];
        let solver = shell.get_view(0).get_solver();
        let index = (0..solver.elements().len())
            .find(|&index| solver.get_element_text(index).starts_with("Copyright"))
            .unwrap();
        let rect = solver.get_node_rect(index);
        let text = solver.get_element_text(index).trim_end();
        let last_line = text.lines().last().unwrap().to_owned();
        let move_to = |shell: &mut Shell, y: i32| {
            shell.record_pointer(PhysicalPosition::new(f64::from(rect.x + 10), f64::from(y)));
        };
        let mut at = Instant::now();

        move_to(&mut shell, pane.max_y - 10);
        press_left(&mut shell);
        for _ in 0..2 {
            at += MAX_AUTO_SCROLL_STEP;
            shell.step_auto_scroll(at);
        }
        assert!(!shell.has_redraw_request());
        assert_eq!(shell.get_view(0).input.scroll_y, 0);
        release_left(&mut shell);

        move_to(&mut shell, rect.y + 4);
        press_left(&mut shell);
        move_to(&mut shell, pane.max_y + 4000);
        let mut steps = 0;
        while shell.has_redraw_request() {
            assert!(steps < 100, "the edge scroll never stops");
            steps += 1;
            at += MAX_AUTO_SCROLL_STEP;
            shell.step_auto_scroll(at);
            buffers.draw(&mut shell);
        }
        let view = shell.get_view(0);
        assert_eq!(view.input.scroll_y, view.calculate_max_scroll_y());
        let copied = shell.collect_text_to_copy().unwrap();
        assert!(copied.trim_end().ends_with(&last_line), "{copied}");
    }

    // Catches a middle press that starts no autoscroll on a scrollable pane, a release inside the dead zone that ends it, a pointer past the dead zone that scrolls nothing or keeps the cursor of the dead zone, a left press that ends it and still clicks the page or starts a selection, and a pointer that left the window during a sticky autoscroll and still hovers the page once it ends.
    #[test]
    fn a_middle_press_scrolls_its_pane_past_the_dead_zone_until_the_next_press() {
        let mut shell = open_licenses_panes(0);
        let mut buffers = FrameBuffers::new();
        buffers.draw(&mut shell);
        let press_middle = |shell: &mut Shell, is_pressed| {
            shell.apply_mouse_button(MouseButton::Middle, is_pressed, Instant::now(), 1280, 800)
        };
        shell.record_pointer(PhysicalPosition::new(640.0, 400.0));
        assert!(press_middle(&mut shell, true));
        assert!(!press_middle(&mut shell, false));
        shell.record_pointer(PhysicalPosition::new(640.0, 500.0));
        let mut at = Instant::now();
        for _ in 0..3 {
            at += MAX_AUTO_SCROLL_STEP;
            shell.step_auto_scroll(at);
            assert_eq!(buffers.draw(&mut shell).cursor, CursorIcon::SResize);
        }
        let scroll_y = shell.get_view(0).input.scroll_y;
        assert!(scroll_y > 0);

        press_left(&mut shell);
        at += MAX_AUTO_SCROLL_STEP;
        shell.step_auto_scroll(at);
        assert_eq!(shell.get_view(0).input.scroll_y, scroll_y);
        assert!(shell.get_view(0).input.pending_click.is_none());
        assert!(shell.get_view(0).input.selection.is_none());

        assert!(press_middle(&mut shell, true));
        shell.record_pointer_left();
        shell.apply_focus_loss();
        buffers.draw(&mut shell);
        assert_eq!([shell.input.mouse_x, shell.input.mouse_y], [NO_POINTER; 2]);
    }

    // Catches a glide that loses or adds pixels against the same notches with no glide, one that jumps a whole notch in its first frame, and one that never comes to rest, at three refresh rates.
    #[test]
    fn wheel_notches_glide_to_the_pixel_the_same_notches_reach_at_once_and_stop() {
        let notches = [(0, -1.0), (20, -1.0), (40, -1.0), (120, 1.0)];
        for hz in GLIDE_REFRESH_RATES {
            let frame = Duration::from_secs(1) / hz;
            let mut buffers = FrameBuffers::new();
            let [mut gliding, mut stepped] = [0, 1].map(|_| open_scrolled_licenses(&mut buffers));
            gliding.settings.values.scroll = SMOOTH_SCROLL;
            let notch_px = gliding.calculate_wheel_px(0, 1.0) as i32;
            let start = Instant::now();
            let notch_at = |ms: u64| start + Duration::from_millis(ms);
            for (ms, lines) in notches {
                stepped.scroll(MouseScrollDelta::LineDelta(0.0, lines), notch_at(ms));
            }
            let mut at = start;
            let mut sent = 0;
            let mut frames = 0;
            while sent < notches.len() || gliding.has_active_glide() {
                while let Some(&(ms, lines)) =
                    notches.get(sent).filter(|&&(ms, _)| notch_at(ms) <= at)
                {
                    gliding.scroll(MouseScrollDelta::LineDelta(0.0, lines), notch_at(ms));
                    sent += 1;
                }
                step_glide_frame(&mut gliding, &mut buffers, &mut at, frame);
                frames += 1;
                assert!(frames < 1000, "the glide never stops at {hz} Hz");
                if frames == 1 {
                    assert!(gliding.get_view(0).input.scroll_y < notch_px, "{hz} Hz");
                }
            }
            assert_eq!(
                gliding.get_view(0).input.scroll_y,
                stepped.get_view(0).input.scroll_y,
                "{hz} Hz"
            );
        }
    }

    // Catches a glide that keeps pushing into the end of the page once it lands there, so a notch back from the end moves less than a notch or nothing, at any distance from the end and any refresh rate, and a notch past the end that piles up behind it.
    #[test]
    fn a_notch_back_from_the_end_glides_one_whole_notch_from_any_distance() {
        let mut buffers = FrameBuffers::new();
        let mut shell = open_scrolled_licenses(&mut buffers);
        shell.settings.values.scroll = SMOOTH_SCROLL;
        let max_scroll_y = shell.get_view(0).calculate_max_scroll_y();
        let notch_px = shell.calculate_wheel_px(0, 1.0) as i32;
        let read_scroll_y = |shell: &Shell| shell.get_view(0).input.scroll_y;
        let notch = |shell: &mut Shell, lines, at| {
            shell.scroll(MouseScrollDelta::LineDelta(0.0, lines), at)
        };
        for hz in GLIDE_REFRESH_RATES {
            let frame = Duration::from_secs(1) / hz;
            for offset in 1..=notch_px {
                shell.get_view_mut(0).input.scroll_y = max_scroll_y - offset;
                let mut at = Instant::now();
                let mut frames = 0;
                let mut step = |shell: &mut Shell, at: &mut Instant| {
                    assert!(frames < 200, "the glide never stops at {hz} Hz");
                    frames += 1;
                    *at += frame;
                    shell.step_scroll_glides(*at);
                };
                assert!(notch(&mut shell, -1.0, at));
                assert!(!notch(&mut shell, -1.0, at));
                while read_scroll_y(&shell) < max_scroll_y {
                    step(&mut shell, &mut at);
                }
                assert!(notch(&mut shell, 1.0, at));
                while shell.has_active_glide() {
                    step(&mut shell, &mut at);
                }
                assert_eq!(
                    read_scroll_y(&shell),
                    max_scroll_y - notch_px,
                    "{hz} Hz, {offset} px from the end"
                );
            }
        }
    }

    // Catches touchpad packets under a pixel that are each cut to nothing, a whole packet of a touchpad swipe that waits for a glide, and a wheel notch past the swipe that moves at once.
    #[test]
    fn a_whole_line_delta_inside_the_swipe_window_scrolls_at_once_and_one_past_it_glides() {
        let mut buffers = FrameBuffers::new();
        let mut shell = open_scrolled_licenses(&mut buffers);
        shell.settings.values.scroll = SMOOTH_SCROLL;
        let notch_px = shell.calculate_wheel_px(0, 1.0) as i32;
        let read_scroll_y = |shell: &Shell| shell.get_view(0).input.scroll_y;
        let at = Instant::now();
        for _ in 0..10 {
            shell.scroll(MouseScrollDelta::LineDelta(0.0, -0.01), at);
        }
        assert_eq!(read_scroll_y(&shell), 5);
        assert!(shell.scroll(MouseScrollDelta::LineDelta(0.0, -0.5), at));
        let after_swipe = read_scroll_y(&shell);
        assert!(after_swipe > 0);
        let inside_swipe = at + SWIPE_WINDOW / 2;
        assert!(shell.scroll(MouseScrollDelta::LineDelta(0.0, -1.0), inside_swipe));
        assert_eq!(read_scroll_y(&shell), after_swipe + notch_px);
        assert!(!shell.has_active_glide());
        let past_swipe = at + SWIPE_WINDOW * 2;
        assert!(shell.scroll(MouseScrollDelta::LineDelta(0.0, -1.0), past_swipe));
        assert_eq!(read_scroll_y(&shell), after_swipe + notch_px);
        assert!(shell.has_active_glide());
    }

    // Catches a notch over a focused text area that glides the page, and a glide of the area that keeps pulling its lines once a typed character moves the caret.
    #[test]
    fn a_notch_glides_a_focused_text_area_until_a_typed_character_moves_the_caret() {
        let files = GuestFiles::write("text_area_glide", 1);
        let mut shell = open_workspace_guest(&files, "showcase");
        let mut buffers = FrameBuffers::new();
        buffers.draw(&mut shell);
        click_view_element(&mut shell, &mut buffers, NOTES);
        shell.apply_ime(&Ime::Commit(
            "a\nb\nc\nd\ne\nf\ng\nh\ni\nj\nk\nl".to_owned(),
        ));
        buffers.draw(&mut shell);
        shell.settings.values.scroll = SMOOTH_SCROLL;
        let read_scroll_y = |shell: &Shell| read_field_edit(shell).to_focused_field(NOTES).scroll_y;
        let max_scroll_y = shell.get_view(0).get_solver().get_field_max_scroll()[1];
        assert!(max_scroll_y > 0);
        assert_eq!(read_scroll_y(&shell), max_scroll_y);

        let mut at = Instant::now();
        assert!(shell.scroll(MouseScrollDelta::LineDelta(0.0, 1.0), at));
        step_glide_frame(&mut shell, &mut buffers, &mut at, GLIDE_FRAME);
        step_glide_frame(&mut shell, &mut buffers, &mut at, GLIDE_FRAME);
        assert!(read_scroll_y(&shell) < max_scroll_y);
        assert!(shell.has_active_glide());
        assert_eq!(shell.get_view(0).input.scroll_y, 0);

        shell.apply_ime(&Ime::Commit("x".to_owned()));
        assert!(!shell.has_active_glide());
        step_glide_frame(&mut shell, &mut buffers, &mut at, GLIDE_FRAME);
        let max_scroll_y = shell.get_view(0).get_solver().get_field_max_scroll()[1];
        assert_eq!(read_scroll_y(&shell), max_scroll_y);
    }

    // Catches a Shift press on the track that jumps or steps more than a page, a repeat that starts before its delay, runs past the pointer or never stops, and a release that leaves the repeat running.
    #[test]
    fn a_shift_press_below_the_thumb_steps_by_pages_until_the_thumb_covers_the_pointer() {
        let mut buffers = FrameBuffers::new();
        let mut shell = open_scrolled_licenses(&mut buffers);
        shell.settings.values.scroll = SMOOTH_SCROLL;
        let rect = shell.calculate_view_rects()[0];
        let pointer_y = rect.max_y - 40;
        let band_x = f64::from(rect.max_x - i32::from(SCROLLBAR_BAND_PX / 2));
        shell.record_pointer(PhysicalPosition::new(band_x, f64::from(pointer_y)));
        buffers.draw(&mut shell);
        let view = shell.get_view(0);
        let page_px = view.calculate_page_step_px();
        assert!(view.calculate_max_scroll_y() > page_px);
        let read_destination = |shell: &Shell| {
            let input = &shell.get_view(0).input;
            input.glide.calculate_destination(input.scroll_y)
        };

        shell.record_modifiers(ModifiersState::SHIFT);
        let pressed_at = Instant::now();
        shell.apply_mouse_button(MouseButton::Left, true, pressed_at, 1280, 800);
        assert_eq!(shell.get_view(0).input.scroll_y, 0);
        assert_eq!(read_destination(&shell), page_px);
        assert_eq!(
            shell.get_next_deadline(),
            Some(pressed_at + TRACK_REPEAT_DELAY)
        );

        let mut at = pressed_at;
        let mut first_repeat_at = None;
        let mut frames = 0;
        while shell.get_next_deadline().is_some() || shell.has_active_glide() {
            assert!(frames < 200, "the track repeat never stops");
            frames += 1;
            at += GLIDE_FRAME;
            if shell.advance_deadlines(at) && first_repeat_at.is_none() {
                first_repeat_at = Some(at);
                assert!(read_destination(&shell) > page_px);
            }
            shell.step_scroll_glides(at);
            buffers.draw(&mut shell);
        }
        assert!(
            first_repeat_at.is_some_and(|repeat_at| repeat_at >= pressed_at + TRACK_REPEAT_DELAY)
        );
        let thumb = shell.get_view(0).calculate_scroll_thumb().unwrap();
        let pointer_in_pane = pointer_y - rect.min_y;
        assert!((thumb.offset..thumb.offset + thumb.length).contains(&pointer_in_pane));
        assert!(release_left(&mut shell));
        assert_eq!(shell.get_next_deadline(), None);
    }

    #[test]
    fn with_track_pages_a_plain_press_steps_a_page_and_a_shift_press_jumps() {
        let mut buffers = FrameBuffers::new();
        let mut shell = open_scrolled_licenses(&mut buffers);
        shell.settings.values.scroll.track_pages = true;
        let rect = shell.calculate_view_rects()[0];
        let pointer_y = rect.max_y - 40;
        let pointer_in_pane = pointer_y - rect.min_y;
        let band_x = f64::from(rect.max_x - i32::from(SCROLLBAR_BAND_PX / 2));
        shell.record_pointer(PhysicalPosition::new(band_x, f64::from(pointer_y)));
        buffers.draw(&mut shell);
        let page_px = shell.get_view(0).calculate_page_step_px();

        press_left(&mut shell);
        assert!(matches!(
            shell.mode,
            Mode::Dragging(Drag::ScrollbarTrack { .. })
        ));
        assert_eq!(shell.get_view(0).input.scroll_y, page_px);
        release_left(&mut shell);
        buffers.draw(&mut shell);
        let thumb = shell.get_view(0).calculate_scroll_thumb().unwrap();
        assert!(pointer_in_pane >= thumb.offset + thumb.length);

        shell.record_modifiers(ModifiersState::SHIFT);
        press_left(&mut shell);
        assert!(matches!(shell.mode, Mode::Dragging(Drag::Scrollbar { .. })));
        assert!(shell.get_view(0).input.scroll_y > page_px);
    }

    #[test]
    fn a_settings_button_writes_the_file_and_rebuilds_the_pages_of_every_tab() {
        let dir = TempDir::create("shell-settings-click");
        let mut shell = Shell::new(View::from_page(HostPage::Home));
        shell.set_settings(read_temp_settings(&dir, Settings::default()));
        shell.render_opening_frame(1280, 800);
        shell.apply_shell_action(OPEN_SETTINGS, 1280, 800);
        let mut buffers = FrameBuffers::new();
        buffers.draw(&mut shell);
        let scroll_by_page = find_settings_button(shell.get_view(0), SettingsAction::ScrollByPage);

        press_view_element(&mut shell, scroll_by_page.unwrap());
        let written = fs::read_to_string(dir.path.join("settings.cfg")).unwrap();
        assert_eq!(written, "scrollbar_track=page\n");
        assert!(shell.settings.values.scroll.track_pages);
        let settings_page = shell.get_view(0);
        assert!(find_settings_button(settings_page, SettingsAction::ScrollByPage).is_none());
        assert!(find_settings_button(settings_page, SettingsAction::JumpToClickedSpot).is_some());
        let home = shell.tabs[0].views[0].get_solver();
        assert!(
            (0..home.elements().len())
                .any(|index| home.get_element_text(index) == "Jump to clicked spot")
        );
    }

    #[test]
    fn a_focus_reads_a_changed_settings_file_and_new_crash_reports_while_the_page_is_open() {
        let dir = TempDir::create("shell-settings-refresh");
        let mut shell = Shell::new(View::from_page(HostPage::Home));
        shell.set_settings(read_temp_settings(&dir, Settings::default()));
        assert!(!shell.refresh_settings());
        fs::write(dir.path.join("settings.cfg"), "wheel_lines=7\n").unwrap();
        assert!(shell.refresh_settings());
        assert!(matches!(
            shell.settings.values.scroll.wheel_step,
            WheelStep::Lines(7)
        ));
        let crashes = dir.path.join("crashes");
        fs::create_dir(&crashes).unwrap();
        fs::write(crashes.join("nak-crash-5-1.txt"), "").unwrap();
        assert!(!shell.refresh_settings());
        assert!(shell.settings.crashes.is_none());

        shell.apply_shell_action(OPEN_SETTINGS, 1280, 800);
        assert_eq!(shell.settings.crashes.as_ref().unwrap().count, 1);
        fs::write(crashes.join("nak-crash-9-1.txt"), "").unwrap();
        assert!(shell.refresh_settings());
        let reports = shell.settings.crashes.as_ref().unwrap();
        assert_eq!(reports.latest, crashes.join("nak-crash-9-1.txt"));
        assert!(!shell.refresh_settings());
    }

    #[test]
    fn a_settings_message_puts_a_warning_dot_on_the_menu_button_and_on_the_settings_item() {
        let mut shell = Shell::new(View::from_page(HostPage::Home));
        let mut buffers = FrameBuffers::new();
        shell.apply_shell_action(MENU, 1280, 800);
        let find_dots = |shell: &Shell| -> Vec<NodeRect> {
            let solver = &shell.shell_solver;
            (0..solver.elements().len())
                .filter(|&index| solver.elements()[index].bg_color == Theme::MOCHA.warning)
                .map(|index| solver.get_node_rect(index))
                .collect()
        };
        buffers.draw(&mut shell);
        assert!(find_dots(&shell).is_empty());

        shell.settings.apply_action(SettingsAction::ScrollByPage);
        assert!(shell.settings.get_banner().is_some());
        buffers.draw(&mut shell);
        let dots = find_dots(&shell);
        assert_eq!(dots.len(), 2);
        let holders = [MENU, OPEN_SETTINGS].map(|id| find_shell_rect(&shell, id).unwrap());
        for (dot, holder) in dots.iter().zip(holders) {
            assert!(holder.x <= dot.x && dot.x + dot.w <= holder.x + holder.w);
            assert!(holder.y <= dot.y && dot.y + dot.h <= holder.y + holder.h);
        }
    }

    #[test]
    fn each_close_last_view_choice_shows_home_first_or_closes_the_tab_and_the_last_tab_exits() {
        let close_until_exit = |close_last_view: CloseLastView, tab_count: usize| -> Vec<String> {
            let mut shell = Shell::new(View::from_page(HostPage::Licenses));
            shell.settings.values.close_last_view = close_last_view;
            for _ in 1..tab_count {
                shell.apply_shell_action(OPEN_LICENSES, 1280, 800);
            }
            let mut steps = Vec::new();
            while !shell.exit_requested && steps.len() < 5 {
                let close = id_idx(VIEW_CLOSE_ID_NAME, shell.get_tab().active_view as u32);
                shell.apply_shell_action(close, 1280, 800);
                let address = shell.get_active_view().get_address();
                steps.push(if shell.exit_requested {
                    "exit".to_owned()
                } else {
                    format!("{} {address}", shell.tabs.len())
                });
            }
            steps
        };
        let on_last_tab = CloseLastView::HomeOnLastTab;
        let on_every_tab = CloseLastView::HomeOnEveryTab;
        let home = "1 about:home";
        let licenses = "1 about:licenses";
        assert_eq!(close_until_exit(on_last_tab, 1), [home, "exit"]);
        assert_eq!(close_until_exit(on_last_tab, 2), [licenses, home, "exit"]);
        assert_eq!(close_until_exit(on_every_tab, 1), [home, "exit"]);
        let every_tab_steps = ["2 about:home", licenses, home, "exit"];
        assert_eq!(close_until_exit(on_every_tab, 2), every_tab_steps);
        let close = CloseLastView::Close;
        assert_eq!(close_until_exit(close, 1), ["exit"]);
        assert_eq!(close_until_exit(close, 2), [licenses, "exit"]);

        let mut shell = Shell::new(View::from_page(HostPage::Licenses));
        shell.settings.values.close_last_view = close;
        shell.apply_shell_action(NEW_VIEW, 1280, 800);
        shell.apply_shell_action(id_idx(VIEW_CLOSE_ID_NAME, 1), 1280, 800);
        assert_eq!(collect_addresses(&shell), ["about:licenses"]);
        assert!(!shell.exit_requested);
    }

    #[test]
    fn an_always_visible_address_bar_moves_every_view_below_it_and_reveals_nothing() {
        let mut shell = Shell::new(View::from_page(HostPage::Licenses));
        let mut frame = FrameBuffers::new();
        shell.render_opening_frame(1280, 800);
        shell.settings.values.always_shows_address_bar = true;
        frame.draw(&mut shell);
        let pane = shell.get_tab().calculate_pane_rects(shell.body_rect)[0];
        let view_top = shell.get_view(0).get_solver().get_node_rect(0).y;
        assert_eq!(view_top, pane.min_y + i32::from(BAR_HEIGHT));
        let address = find_shell_rect(&shell, id_idx(ADDRESS_ID_NAME, 0)).unwrap();
        assert!(address.y >= pane.min_y && address.y < pane.min_y + i32::from(BAR_HEIGHT));

        shell.record_pointer(PhysicalPosition::new(300.0, 10.0));
        assert_eq!(shell.revealed_view, None);
        shell.settings.values.always_shows_address_bar = false;
        shell.record_pointer(PhysicalPosition::new(300.0, 12.0));
        assert_eq!(shell.revealed_view, Some(0));
    }

    #[test]
    fn a_click_on_always_visible_moves_the_settings_view_below_its_bar_in_the_same_press() {
        let dir = TempDir::create("shell-settings-address-bar");
        let mut shell = Shell::new(View::from_page(HostPage::Settings));
        shell.set_settings(read_temp_settings(&dir, Settings::default()));
        shell.render_opening_frame(1280, 800);
        let mut buffers = FrameBuffers::new();
        buffers.draw(&mut shell);
        let pane = shell.get_tab().calculate_pane_rects(shell.body_rect)[0];
        assert_eq!(shell.calculate_view_rects()[0].min_y, pane.min_y);
        let settings_page = shell.get_view(0);
        let always = find_settings_button(settings_page, SettingsAction::AlwaysShowAddressBar);

        press_view_element(&mut shell, always.unwrap());
        let below_bar = pane.min_y + i32::from(BAR_HEIGHT);
        assert_eq!(shell.calculate_view_rects()[0].min_y, below_bar);
        let written = fs::read_to_string(dir.path.join("settings.cfg")).unwrap();
        assert_eq!(written, "address_bar=always\n");
    }

    #[test]
    fn a_settings_file_that_turns_on_the_address_bar_takes_the_pointer_off_the_view() {
        let dir = TempDir::create("shell-settings-bar-pointer");
        let mut shell = Shell::new(View::from_page(HostPage::Licenses));
        shell.set_settings(read_temp_settings(&dir, Settings::default()));
        shell.render_opening_frame(1280, 800);
        let mut buffers = FrameBuffers::new();
        buffers.draw(&mut shell);
        let pane = shell.get_tab().calculate_pane_rects(shell.body_rect)[0];
        let pointer_y = pane.min_y + i32::from(REVEAL_ZONE_PX) + 4;
        shell.record_pointer(PhysicalPosition::new(300.0, f64::from(pointer_y)));
        buffers.draw(&mut shell);
        assert_eq!(shell.pointer_view, Some(0));

        fs::write(dir.path.join("settings.cfg"), "address_bar=always\n").unwrap();
        assert!(shell.refresh_settings());
        buffers.draw(&mut shell);
        assert_eq!(shell.pointer_view, None);
    }

    // Catches a page key that a focused field loses to the page, and a PageDown, Space or End that leaves the active pane where it was.
    #[test]
    fn page_keys_move_the_active_pane_and_leave_a_focused_field_alone() {
        let files = GuestFiles::write("scroll_keys", 1);
        let mut shell = open_workspace_guest(&files, "showcase");
        shell.settings.values.scroll = SMOOTH_SCROLL;
        let mut buffers = FrameBuffers::new();
        buffers.draw(&mut shell);
        click_view_element(&mut shell, &mut buffers, NOTES);
        let at = Instant::now();
        for key in [PageDown, Space, End] {
            assert!(!shell.apply_scroll_key(&Key::Named(key), at));
        }
        assert!(!shell.has_active_glide());
        assert_eq!(shell.get_view(0).input.scroll_y, 0);

        let mut shell = open_scrolled_licenses(&mut buffers);
        shell.settings.values.scroll = SMOOTH_SCROLL;
        let view = shell.get_view(0);
        let [page_px, max_scroll_y] =
            [view.calculate_page_step_px(), view.calculate_max_scroll_y()];
        let mut at = Instant::now();
        let mut press = |shell: &mut Shell, key| {
            assert!(shell.apply_scroll_key(&Key::Named(key), at));
            glide_to_rest(shell, &mut buffers, &mut at);
            shell.get_view(0).input.scroll_y
        };
        assert_eq!(press(&mut shell, PageDown), page_px);
        assert_eq!(press(&mut shell, Space), (2 * page_px).min(max_scroll_y));
        assert_eq!(press(&mut shell, Home), 0);
        assert_eq!(press(&mut shell, End), max_scroll_y);
    }

    // Catches a tab switch that leaves a glide halfway, so the page moves by itself when its tab comes back.
    #[test]
    fn a_tab_switch_in_the_middle_of_a_glide_brings_the_page_to_its_destination() {
        let mut buffers = FrameBuffers::new();
        let mut shell = open_scrolled_licenses(&mut buffers);
        shell.settings.values.scroll = SMOOTH_SCROLL;
        let notch_px = shell.calculate_wheel_px(0, 1.0) as i32;
        let mut at = Instant::now();
        assert!(shell.scroll(MouseScrollDelta::LineDelta(0.0, -1.0), at));
        step_glide_frame(&mut shell, &mut buffers, &mut at, GLIDE_FRAME);
        step_glide_frame(&mut shell, &mut buffers, &mut at, GLIDE_FRAME);
        assert!((1..notch_px).contains(&shell.get_view(0).input.scroll_y));
        shell.apply_shell_action(NEW_TAB, 1280, 800);
        shell.apply_shell_action(id_idx(TAB_ID_NAME, shell.tabs[0].serial), 1280, 800);
        assert!(!shell.has_active_glide());
        assert_eq!(shell.get_view(0).input.scroll_y, notch_px);
    }

    // Catches a drop inside the body that opens a new tab where the pane under the pointer shows the home page.
    #[test]
    fn a_file_dropped_on_a_home_pane_loads_into_it() {
        let files = GuestFiles::write("home_pane", 1);
        let mut shell = Shell::new(View::from_page(HostPage::Home));
        drop_files(&mut shell, 640.0, 400.0, &files.paths);
        assert_eq!(shell.tabs.len(), 1);
        assert_eq!(collect_addresses(&shell), [files.get_address(0)]);
    }

    // Catches a drop on a pane that holds a guest which opens a second tab or a second pane and keeps the old guest.
    #[test]
    fn a_file_dropped_on_a_guest_replaces_it() {
        let files = GuestFiles::write("guest_pane", 2);
        let mut shell = Shell::new(View::open_file(&files.paths[0]).unwrap());
        drop_files(&mut shell, 640.0, 400.0, &files.paths[1..]);
        assert_eq!(shell.tabs.len(), 1);
        assert_eq!(collect_addresses(&shell), [files.get_address(1)]);
    }

    // Catches a further file of a drop that replaces the guest the first one loaded, and a drop that opens a home pane no file fills.
    #[test]
    fn three_files_dropped_on_a_single_guest_open_one_view_each() {
        let files = GuestFiles::write("single_guest", 4);
        let mut shell = Shell::new(View::open_file(&files.paths[0]).unwrap());
        drop_files(&mut shell, 640.0, 400.0, &files.paths[1..3]);
        assert_eq!(
            collect_addresses(&shell),
            [files.get_address(1), files.get_address(2)]
        );
        shell.open_dropped_file(&files.paths[3], 1280, 800);
        assert_eq!(
            collect_addresses(&shell),
            [
                files.get_address(1),
                files.get_address(2),
                files.get_address(3),
            ]
        );
        assert_eq!(shell.get_tab().active_view, 0);
    }

    // Catches a drop that goes into the active pane or the first home pane where the pointer is over the other pane.
    #[test]
    fn one_file_dropped_on_a_columns_pane_goes_into_the_pane_under_the_pointer() {
        let files = GuestFiles::write("columns_one", 2);
        for (mouse_x, expected, active_view) in [
            (
                300.0,
                [files.get_address(1), HostPage::Home.get_address()],
                0,
            ),
            (900.0, [files.get_address(0), files.get_address(1)], 1),
        ] {
            let mut shell = open_guest_beside_home(&files);
            drop_files(&mut shell, mouse_x, 400.0, &files.paths[1..]);
            assert_eq!(collect_addresses(&shell), expected);
            assert_eq!(shell.get_tab().active_view, active_view);
        }
    }

    // Catches a second file that adds a View while a home pane is still free, and a third that replaces a guest.
    #[test]
    fn three_files_dropped_on_the_guest_of_columns_fill_the_home_pane_before_a_view_is_added() {
        let files = GuestFiles::write("columns_guest", 4);
        let mut shell = open_guest_beside_home(&files);
        drop_files(&mut shell, 300.0, 400.0, &files.paths[1..]);
        assert_eq!(
            collect_addresses(&shell),
            [
                files.get_address(1),
                files.get_address(2),
                files.get_address(3),
            ]
        );
    }

    // Catches a further file of a drop that replaces the guest beside the pane the drop landed on.
    #[test]
    fn three_files_dropped_on_the_home_pane_of_columns_keep_the_guest() {
        let files = GuestFiles::write("columns_home", 4);
        let mut shell = open_guest_beside_home(&files);
        drop_files(&mut shell, 900.0, 400.0, &files.paths[1..]);
        assert_eq!(
            collect_addresses(&shell),
            [
                files.get_address(0),
                files.get_address(1),
                files.get_address(2),
                files.get_address(3),
            ]
        );
        assert_eq!(shell.get_tab().active_view, 1);
    }

    // Catches a file past four full panes that replaces a guest, opens a tab or shows an error banner.
    #[test]
    fn a_fourth_file_past_four_full_panes_is_ignored() {
        let files = GuestFiles::write("overflow", 5);
        let mut shell = open_guest_beside_home(&files);
        drop_files(&mut shell, 900.0, 400.0, &files.paths[1..]);
        assert_eq!(shell.tabs.len(), 1);
        assert!(shell.get_tab().open_error.is_none());
        assert_eq!(
            collect_addresses(&shell),
            [
                files.get_address(0),
                files.get_address(1),
                files.get_address(2),
                files.get_address(3),
            ]
        );
    }

    // Catches a drop on the tab row that loads into a pane of the active tab where every file should open a tab.
    #[test]
    fn files_dropped_on_the_tab_row_open_one_tab_each() {
        let files = GuestFiles::write("tab_row", 3);
        let mut shell = Shell::new(View::from_page(HostPage::Home));
        drop_files(&mut shell, 300.0, 10.0, &files.paths);
        let addresses: Vec<String> = shell
            .tabs
            .iter()
            .map(|tab| tab.get_active_view().get_address().into_owned())
            .collect();
        assert_eq!(
            addresses,
            [
                HostPage::Home.get_address(),
                files.get_address(0),
                files.get_address(1),
                files.get_address(2),
            ]
        );
        assert_eq!(shell.active, 3);
    }

    // Catches a new View that leaves its pane with no address field on screen, an edit that stays on the first pane, and an Enter that loads into a pane other than the one the address was typed in.
    #[test]
    fn a_new_view_opens_with_its_address_in_edit_and_enter_loads_into_it() {
        let files = GuestFiles::write("split_address", 2);
        let mut shell = Shell::new(View::open_file(&files.paths[0]).unwrap());
        let mut frame = FrameBuffers::new();
        shell.render_opening_frame(1280, 800);
        shell.apply_shell_action(NEW_VIEW, 1280, 800);
        frame.draw(&mut shell);
        assert_eq!(shell.get_tab().active_view, 1);
        assert!(shell.get_address_edit().is_some());
        assert!(find_shell_rect(&shell, id_idx(ADDRESS_ID_NAME, 1)).is_some());
        assert!(find_shell_rect(&shell, id_idx(ADDRESS_ID_NAME, 0)).is_none());

        shell
            .get_address_edit_mut()
            .unwrap()
            .insert(files.get_address(1));
        shell.open_address(1280, 800);
        assert_eq!(
            collect_addresses(&shell),
            [files.get_address(0), files.get_address(1)]
        );
        assert!(shell.get_address_edit().is_none());
    }

    // Catches a move into the zone that opens no bar or draws no frame, and a revealed bar that closes while the pointer is still inside it or stays once the pointer leaves it.
    #[test]
    fn the_top_of_a_loaded_view_reveals_its_bar_on_entering_the_zone() {
        let mut shell = Shell::new(View::from_page(HostPage::Licenses));
        let mut frame = FrameBuffers::new();
        shell.render_opening_frame(1280, 800);
        shell.apply_shell_action(NEW_VIEW, 1280, 800);
        frame.draw(&mut shell);
        let top = f64::from(shell.body_rect.min_y);
        let address = id_idx(ADDRESS_ID_NAME, 0);

        shell.record_pointer(PhysicalPosition::new(300.0, top + 30.0));
        assert_eq!(shell.revealed_view, None);
        assert!(shell.record_pointer(PhysicalPosition::new(300.0, top + 10.0)));
        assert_eq!(shell.revealed_view, Some(0));
        frame.draw(&mut shell);
        assert!(find_shell_rect(&shell, address).is_some());

        shell.record_pointer(PhysicalPosition::new(300.0, top + 35.0));
        frame.draw(&mut shell);
        assert!(find_shell_rect(&shell, address).is_some());
        assert!(shell.record_pointer(PhysicalPosition::new(300.0, top + 40.0)));
        frame.draw(&mut shell);
        assert!(find_shell_rect(&shell, address).is_none());
    }

    // Catches a press on the address of another pane that edits the active pane, keeps the text typed there, or leaves the active pane where it was.
    #[test]
    fn a_press_on_the_address_of_another_pane_makes_it_active_and_edits_its_address() {
        let mut shell = Shell::new(View::from_page(HostPage::Home));
        let mut frame = FrameBuffers::new();
        shell.render_opening_frame(1280, 800);
        shell.apply_shell_action(NEW_VIEW, 1280, 800);
        shell.get_address_edit_mut().unwrap().insert("typed");
        frame.draw(&mut shell);
        let rect = find_shell_rect(&shell, id_idx(ADDRESS_ID_NAME, 0)).unwrap();
        let on_address = PhysicalPosition::new(f64::from(rect.x + 20), f64::from(rect.y + 4));
        shell.record_pointer(on_address);
        press_left(&mut shell);
        frame.draw(&mut shell);
        assert_eq!(shell.get_tab().active_view, 0);
        let edit = shell.get_address_edit().unwrap();
        assert_eq!(edit.get_text(), HostPage::Home.get_address());
    }

    // Catches a press that waits for the next frame to decide what it hit, so a move before that frame collapses the selection started in the address field or fires the shell button the pointer reached.
    #[test]
    fn a_press_acts_where_it_lands_when_the_pointer_moves_before_the_next_frame() {
        let mut buffers = FrameBuffers::new();
        let mut shell = Shell::new(View::from_page(HostPage::Home));
        shell.render_opening_frame(1280, 800);
        shell.apply_shell_action(id_idx(ADDRESS_ID_NAME, 0), 1280, 800);
        let edit = shell.get_address_edit_mut().unwrap();
        edit.insert("nak://example.test/an/address/long/enough/to/drag/across");
        buffers.draw(&mut shell);
        let field = find_shell_rect(&shell, id_idx(ADDRESS_ID_NAME, 0)).unwrap();
        let field_y = f64::from(field.y + field.h / 2);
        shell.record_pointer(PhysicalPosition::new(f64::from(field.x + 40), field_y));
        press_left(&mut shell);
        shell.record_pointer(PhysicalPosition::new(f64::from(field.x + 120), field_y));
        buffers.draw(&mut shell);
        release_left(&mut shell);
        let edit = shell.get_address_edit().unwrap();
        assert!(
            edit.get_selected_text()
                .is_some_and(|text| !text.is_empty())
        );

        let new_tab = find_shell_rect(&shell, NEW_TAB).unwrap();
        let on_new_tab = PhysicalPosition::new(
            f64::from(new_tab.x + new_tab.w / 2),
            f64::from(new_tab.y + new_tab.h / 2),
        );
        shell.record_pointer(PhysicalPosition::new(640.0, 400.0));
        press_left(&mut shell);
        shell.record_pointer(on_new_tab);
        buffers.draw(&mut shell);
        release_left(&mut shell);
        assert_eq!(shell.tabs.len(), 1);
    }

    // Catches a shell that drops the scroll the solver gave the address, so the field jumps toward its start when the caret moves left inside it, and an arrow over the address field or a text cursor away from it.
    #[test]
    fn the_address_keeps_its_scroll_when_the_caret_moves_inside_it_and_shows_the_text_cursor() {
        let mut buffers = FrameBuffers::new();
        let mut shell = Shell::new(View::from_page(HostPage::Home));
        shell.render_opening_frame(1280, 800);
        shell.apply_shell_action(id_idx(ADDRESS_ID_NAME, 0), 1280, 800);
        let segment = "segment/";
        let address = format!("nak://example.test/{}", segment.repeat(40));
        shell.get_address_edit_mut().unwrap().insert(&address);
        buffers.draw(&mut shell);
        let at_end = shell.build_focused_address().unwrap();
        assert!(at_end.scroll_x > 0);
        let edit = shell.get_address_edit_mut().unwrap();
        edit.place_caret(at_end.caret - segment.len(), false);
        buffers.draw(&mut shell);
        assert_eq!(
            shell.build_focused_address().unwrap().scroll_x,
            at_end.scroll_x
        );

        let field = find_shell_rect(&shell, id_idx(ADDRESS_ID_NAME, 0)).unwrap();
        let on_field = [field.x + field.w / 2, field.y + field.h / 2].map(f64::from);
        shell.record_pointer(PhysicalPosition::new(on_field[0], on_field[1]));
        assert_eq!(buffers.draw(&mut shell).cursor, CursorIcon::Text);
        shell.record_pointer(PhysicalPosition::new(640.0, 400.0));
        assert_eq!(buffers.draw(&mut shell).cursor, CursorIcon::Default);
    }

    // Catches a composition that misses the field, reaches the guest before its commit or leaves the IME window at the old caret, committed text that misses the guest buffer or FRAME_INPUT_TEXT_EDITED, a host copy that keeps the text a guest cleared on submit, a key right after Enter that joins the submitted text, a Tab or a blur that drops an edit the guest has not seen, a Tab to the wrong field, and a focus request the shell ignores.
    #[test]
    fn showcase_fields_hand_every_edit_and_enter_to_the_guest_before_the_focus_moves() {
        let files = GuestFiles::write("text_field", 1);
        let mut shell = open_workspace_guest(&files, "showcase");
        let mut buffers = FrameBuffers::new();
        buffers.draw(&mut shell);
        let [first, second] = [0, 1].map(|index| id_idx(FIELD_ID_NAME, index));
        click_view_element(&mut shell, &mut buffers, first);
        let empty_caret = shell.find_ime_caret().unwrap();
        shell.apply_ime(&Ime::Preedit("ά".to_owned(), None));
        buffers.draw(&mut shell);
        assert_eq!(read_view_text(&shell, first), "ά");
        assert!(!shell.get_view(0).has_unsent_field_input());
        assert!(shell.find_ime_caret().unwrap().min_x > empty_caret.min_x);
        shell.apply_ime(&Ime::Commit("hé".to_owned()));
        buffers.draw(&mut shell);
        assert_eq!(read_view_text(&shell, first), "hé");
        let context = shell.get_view(0).read_guest_frame_context();
        assert_eq!(
            (context.focused_field, context.input_flags),
            (first, FRAME_INPUT_TEXT_EDITED)
        );

        shell.apply_field_key(&Key::Named(NamedKey::Enter), false);
        shell.apply_ime(&Ime::Commit("x".to_owned()));
        buffers.draw(&mut shell);
        assert!(shell.has_redraw_request());
        buffers.draw(&mut shell);
        assert_eq!(
            [read_view_text(&shell, SENT), read_view_text(&shell, first)],
            ["hé", "x"]
        );

        shell.apply_ime(&Ime::Commit("y".to_owned()));
        shell.apply_field_key(&Key::Named(NamedKey::Tab), false);
        shell.apply_ime(&Ime::Commit("z".to_owned()));
        shell.apply_field_key(&Key::Named(NamedKey::Escape), false);
        let texts = [first, second].map(|field| read_view_text(&shell, field));
        assert_eq!(texts, ["xy", "z"]);
        assert!(shell.get_view(0).input.field_edit.is_none());

        buffers.draw(&mut shell);
        click_view_element(&mut shell, &mut buffers, FOCUS_FIELD);
        let focused = shell.get_view(0).input.field_edit.as_ref();
        assert_eq!(focused.map(|field| field.id), Some(first));
    }

    // Catches line breaks that miss the guest buffer of a text area, an Enter that submits in place of a new line, moves up and down that drift left over a short line, Home and End that leave the line, and a wheel over an overflowing area that scrolls the page.
    #[test]
    fn a_showcase_text_area_keeps_its_lines_moves_its_caret_by_lines_and_takes_the_wheel() {
        let files = GuestFiles::write("text_area", 1);
        let mut shell = open_workspace_guest(&files, "showcase");
        let mut buffers = FrameBuffers::new();
        buffers.draw(&mut shell);
        click_view_element(&mut shell, &mut buffers, NOTES);
        shell.apply_ime(&Ime::Commit("abcdef\r\nab".to_owned()));
        shell.apply_field_key(&Key::Named(NamedKey::Enter), false);
        shell.apply_ime(&Ime::Commit("abcdef".to_owned()));
        buffers.draw(&mut shell);
        assert_eq!(read_view_text(&shell, NOTES), "abcdef\nab\nabcdef");
        let mut press = |shell: &mut Shell, key| {
            shell.apply_field_key(&Key::Named(key), false);
            buffers.draw(shell);
            read_field_edit(shell).get_caret()
        };
        let keys = [ArrowUp, ArrowUp, ArrowDown, Home, End, ArrowDown];
        assert_eq!(keys.map(|key| press(&mut shell, key)), [9, 6, 9, 7, 9, 12]);

        shell.apply_ime(&Ime::Commit("\n1\n2\n3\n4".to_owned()));
        buffers.draw(&mut shell);
        let read_scroll_y = |shell: &Shell| read_field_edit(shell).to_focused_field(NOTES).scroll_y;
        assert!(read_scroll_y(&shell) > 0);
        assert!(shell.scroll(MouseScrollDelta::LineDelta(0.0, 1.0), Instant::now()));
        buffers.draw(&mut shell);
        assert_eq!(read_scroll_y(&shell), 0);
        assert!(!shell.scroll(MouseScrollDelta::LineDelta(0.0, 1.0), Instant::now()));
    }

    // Catches a drag past an edge of a field that scrolls nothing once the pointer rests, jumps to the caret on a pointer move, keeps asking for frames once the text reaches its end, or stops before the first or last byte is selected, for a text area that scrolls its lines and for a field of one line that scrolls sideways.
    #[test]
    fn a_field_drag_past_an_edge_scrolls_a_text_area_and_a_field_of_one_line_to_both_ends() {
        let lines = "a
b
c
d
e
f
g
h
i
j
k
l";
        let wide_line = "W".repeat(64);
        let one_line_field = id_idx(FIELD_ID_NAME, 0);
        for (field, typed, axis) in [(NOTES, lines, 1), (one_line_field, wide_line.as_str(), 0)] {
            let files = GuestFiles::write("field_drag_scroll", 1);
            let mut shell = open_workspace_guest(&files, "showcase");
            let mut buffers = FrameBuffers::new();
            buffers.draw(&mut shell);
            click_view_element(&mut shell, &mut buffers, field);
            shell.apply_ime(&Ime::Commit(typed.to_owned()));
            buffers.draw(&mut shell);
            let text = read_view_text(&shell, field).to_owned();
            let view = shell.get_view(0);
            let solver = view.get_solver();
            let rect = solver.get_node_rect(find_view_element(view, field));
            let max_scroll = solver.get_field_max_scroll()[axis];
            let read_scroll = |shell: &Shell| {
                let focus = read_field_edit(shell).to_focused_field(field);
                [focus.scroll_x, focus.scroll_y][axis]
            };
            let move_to = |shell: &mut Shell, [x, y]: [i32; 2]| {
                shell.record_pointer(PhysicalPosition::new(f64::from(x), f64::from(y)));
            };
            let mut at = Instant::now();
            let step = |shell: &mut Shell, buffers: &mut FrameBuffers, at: &mut Instant| {
                *at += MAX_AUTO_SCROLL_STEP;
                shell.step_auto_scroll(*at);
                buffers.draw(shell);
            };
            let scroll_to_rest =
                |shell: &mut Shell, buffers: &mut FrameBuffers, at: &mut Instant| {
                    let mut steps = 0;
                    while shell.has_auto_scrolled || shell.has_auto_scroll_room() {
                        assert!(steps < 100, "the field scroll never stops");
                        steps += 1;
                        step(shell, buffers, at);
                    }
                };
            assert!(max_scroll > 0);
            assert_eq!(read_scroll(&shell), max_scroll);

            let past_first_click = 2 * i32::from(MULTI_CLICK_DISTANCE_PX);
            let middle = [rect.x + rect.w / 2 + past_first_click, rect.y + rect.h / 2];
            let mut before_start = middle;
            before_start[axis] = [rect.x, rect.y][axis] - 1;
            move_to(&mut shell, middle);
            press_left(&mut shell);
            move_to(&mut shell, before_start);
            assert!(shell.has_auto_scroll_room());
            step(&mut shell, &mut buffers, &mut at);
            step(&mut shell, &mut buffers, &mut at);
            let step_px = (EDGE_SCROLL_SPEED_PER_PX * MAX_AUTO_SCROLL_STEP.as_secs_f64()) as i32;
            assert_eq!(read_scroll(&shell), max_scroll - step_px);
            before_start[1 - axis] += 1;
            move_to(&mut shell, before_start);
            buffers.draw(&mut shell);
            assert_eq!(read_scroll(&shell), max_scroll - step_px);

            move_to(&mut shell, [rect.x - 4000, rect.y - 4000]);
            scroll_to_rest(&mut shell, &mut buffers, &mut at);
            let caret = read_field_edit(&shell).get_caret();
            assert_eq!((read_scroll(&shell), caret), (0, 0));

            move_to(&mut shell, [rect.x + rect.w + 4000, rect.y + rect.h + 4000]);
            scroll_to_rest(&mut shell, &mut buffers, &mut at);
            let edit = read_field_edit(&shell);
            assert_eq!(
                (read_scroll(&shell), edit.get_caret()),
                (max_scroll, text.len())
            );
            let selected = edit.get_selected_text().unwrap();
            assert!(text.ends_with(selected));
        }
    }

    // Catches a press on a field while another field holds text the guest has not seen, which hands the text over in a render that clears the solve, so the pressed field keeps all of its text selected with no caret, or scrolls to the end of its text before the caret lands under the pointer.
    #[test]
    fn a_press_on_a_field_while_another_holds_unsent_text_places_the_caret_under_the_pointer() {
        let files = GuestFiles::write("press_past_unsent", 1);
        let mut shell = open_workspace_guest(&files, "showcase");
        let mut buffers = FrameBuffers::new();
        buffers.draw(&mut shell);
        let first = id_idx(FIELD_ID_NAME, 0);
        click_view_element(&mut shell, &mut buffers, NOTES);
        shell.apply_ime(&Ime::Commit(
            "a\nb\nc\nd\ne\nf\ng\nh\ni\nj\nk\nl".to_owned(),
        ));
        click_view_element(&mut shell, &mut buffers, first);
        shell.apply_ime(&Ime::Commit("x".to_owned()));
        let view = shell.get_view(0);
        let notes = view
            .get_solver()
            .get_node_rect(find_view_element(view, NOTES));
        let [x, y] = [notes.x + notes.w / 2, notes.y + 1];
        assert_eq!(view.hit_test(x, y), NOTES);
        shell.record_pointer(PhysicalPosition::new(f64::from(x), f64::from(y)));
        press_left(&mut shell);
        release_left(&mut shell);
        let edit = read_field_edit(&shell);
        assert_eq!((edit.get_caret(), edit.get_selected_text()), (1, None));
        assert_eq!(edit.to_focused_field(NOTES).scroll_y, 0);
        assert_eq!(read_view_text(&shell, first), "x");
    }

    // Catches a press right after an Enter handed the text over in a render outside the frame, which hits nothing in the frame that render left unsolved, so the guest gets a click on nothing and the pressed field gets no focus.
    #[test]
    fn a_press_before_the_frame_that_follows_an_enter_reaches_the_field_under_the_pointer() {
        let files = GuestFiles::write("press_after_enter", 1);
        let mut shell = open_workspace_guest(&files, "showcase");
        let mut buffers = FrameBuffers::new();
        buffers.draw(&mut shell);
        let [first, second] = [0, 1].map(|index| id_idx(FIELD_ID_NAME, index));
        click_view_element(&mut shell, &mut buffers, first);
        shell.apply_ime(&Ime::Commit("x".to_owned()));
        shell.apply_field_key(&Key::Named(NamedKey::Enter), false);
        buffers.draw(&mut shell);
        let view = shell.get_view(0);
        let rect = view
            .get_solver()
            .get_node_rect(find_view_element(view, second));
        let [x, y] = [rect.x + rect.w / 2, rect.y + rect.h / 2].map(f64::from);
        shell.apply_ime(&Ime::Commit("y".to_owned()));
        shell.apply_field_key(&Key::Named(NamedKey::Enter), false);
        shell.record_pointer(PhysicalPosition::new(x, y));
        press_left(&mut shell);
        release_left(&mut shell);
        let focused = shell.get_view(0).input.field_edit.as_ref();
        assert_eq!(focused.map(|field| field.id), Some(second));
        buffers.draw(&mut shell);
        assert_eq!(read_frame_clicked_id(&shell), second);
    }

    // Catches a failed drop on another pane that carries the text typed for the active pane into the bar of the pane under the pointer.
    #[test]
    fn a_failed_drop_on_another_pane_leaves_no_typed_text_in_its_bar() {
        let mut shell = Shell::new(View::from_page(HostPage::Home));
        shell.render_opening_frame(1280, 800);
        shell.apply_shell_action(NEW_VIEW, 1280, 800);
        shell.get_address_edit_mut().unwrap().insert("typed");
        let missing = env::temp_dir().join(format!("nak-drop-{}-missing.nak", process::id()));
        drop_files(&mut shell, 300.0, 400.0, &[missing]);
        assert_eq!(shell.get_tab().active_view, 0);
        assert!(shell.get_tab().open_error.is_some());
        assert!(shell.get_address_edit().is_none());
    }

    // Catches a home page laid out under its bar, and an opened bar that moves the loaded View it covers and so hands the guest a new viewport.
    #[test]
    fn a_home_view_starts_below_its_bar_and_a_loaded_view_keeps_its_rect_when_the_bar_opens() {
        let mut shell = Shell::new(View::from_page(HostPage::Licenses));
        let mut frame = FrameBuffers::new();
        shell.render_opening_frame(1280, 800);
        shell.apply_shell_action(NEW_VIEW, 1280, 800);
        frame.draw(&mut shell);
        let panes = shell.get_tab().calculate_pane_rects(shell.body_rect);
        let bar_h = i32::from(BAR_HEIGHT);
        let find_view_top =
            |shell: &Shell, index| shell.get_view(index).get_solver().get_node_rect(0).y;
        assert_eq!(find_view_top(&shell, 1), panes[1].min_y + bar_h);
        assert_eq!(find_view_top(&shell, 0), panes[0].min_y);

        shell.apply_shell_action(id_idx(ADDRESS_ID_NAME, 0), 1280, 800);
        frame.draw(&mut shell);
        let address = find_shell_rect(&shell, id_idx(ADDRESS_ID_NAME, 0)).unwrap();
        assert!(address.y >= panes[0].min_y && address.y < panes[0].min_y + bar_h);
        assert_eq!(find_view_top(&shell, 0), panes[0].min_y);
    }

    // Catches a View with a banner whose bar stays hidden, because the banners cover the reveal zone and so the hover never opens it.
    #[test]
    fn a_view_with_a_banner_shows_its_bar() {
        let mut shell = Shell::new(View::from_page(HostPage::Licenses));
        let mut frame = FrameBuffers::new();
        shell.render_opening_frame(1280, 800);
        let missing = env::temp_dir().join(format!("nak-drop-{}-banner.nak", process::id()));
        drop_files(&mut shell, 640.0, 400.0, &[missing]);
        frame.draw(&mut shell);
        assert!(shell.get_tab().open_error.is_some());
        assert!(shell.get_address_edit().is_none() && shell.revealed_view.is_none());
        assert!(find_shell_rect(&shell, id_idx(ADDRESS_ID_NAME, 0)).is_some());
    }

    // Catches a banner whose 8 px margin takes the hits, so a press beside the banner never reaches the View.
    #[test]
    fn the_margin_beside_a_banner_belongs_to_the_view() {
        let mut shell = Shell::new(View::from_page(HostPage::Licenses));
        let mut frame = FrameBuffers::new();
        shell.render_opening_frame(1280, 800);
        let missing = env::temp_dir().join(format!("nak-drop-{}-margin.nak", process::id()));
        drop_files(&mut shell, 640.0, 400.0, &[missing]);
        frame.draw(&mut shell);
        let dismiss = find_shell_rect(&shell, DISMISS_OPEN_ERROR).unwrap();
        let beside_banner = PhysicalPosition::new(4.0, f64::from(dismiss.y + 4));
        shell.record_pointer(beside_banner);
        assert_eq!(shell.find_pointer_view(shell.find_shell_hot_id()), Some(0));
    }

    // Catches a window bar that opens no pane bar, opens the bar of the pane beside the pointer, or keeps the first bar open once the pointer moves over the other pane.
    #[test]
    fn the_window_bar_reveals_the_bar_of_the_top_pane_under_the_pointer() {
        let mut shell = open_licenses_panes(1);
        let mut frame = FrameBuffers::new();
        frame.draw(&mut shell);

        shell.record_pointer(PhysicalPosition::new(900.0, 10.0));
        assert_eq!(shell.revealed_view, Some(1));
        frame.draw(&mut shell);
        assert!(find_shell_rect(&shell, id_idx(ADDRESS_ID_NAME, 1)).is_some());

        assert!(shell.record_pointer(PhysicalPosition::new(300.0, 10.0)));
        assert_eq!(shell.revealed_view, Some(0));
        frame.draw(&mut shell);
        assert!(find_shell_rect(&shell, id_idx(ADDRESS_ID_NAME, 0)).is_some());
        assert!(find_shell_rect(&shell, id_idx(ADDRESS_ID_NAME, 1)).is_none());
    }

    // Catches a bar opened from the window bar that closes as the pointer moves down into it, or stays open once the pointer is below its 36 px.
    #[test]
    fn a_bar_opened_from_the_window_bar_stays_while_the_pointer_moves_down_into_it() {
        let mut shell = open_licenses_panes(1);
        let mut frame = FrameBuffers::new();
        frame.draw(&mut shell);
        let top = f64::from(shell.body_rect.min_y);
        shell.record_pointer(PhysicalPosition::new(300.0, 10.0));
        frame.draw(&mut shell);

        shell.record_pointer(PhysicalPosition::new(300.0, top + 30.0));
        assert_eq!(shell.revealed_view, Some(0));
        shell.record_pointer(PhysicalPosition::new(300.0, top + 40.0));
        assert_eq!(shell.revealed_view, None);
    }

    // Catches a window bar that reveals the bar of a lower pane of the grid, which sits a whole pane away from the pointer.
    #[test]
    fn the_window_bar_reveals_only_the_top_row_of_a_grid() {
        let mut shell = open_licenses_panes(3);
        let mut frame = FrameBuffers::new();
        frame.draw(&mut shell);
        for (mouse_x, top_pane) in [(300.0, 0), (900.0, 1)] {
            shell.record_pointer(PhysicalPosition::new(mouse_x, 10.0));
            assert_eq!(shell.revealed_view, Some(top_pane));
        }
    }

    // Catches a reveal that starts under the open menu dropdown.
    #[test]
    fn the_window_bar_reveals_nothing_while_the_menu_is_open() {
        let mut shell = open_licenses_panes(1);
        let mut frame = FrameBuffers::new();
        shell.apply_shell_action(MENU, 1280, 800);
        frame.draw(&mut shell);
        shell.record_pointer(PhysicalPosition::new(900.0, 10.0));
        assert_eq!(shell.revealed_view, None);
    }

    // Catches a middle click that closes the active tab where the pointer is on another pill, moves the active tab off the one in use, or closes a tab from a press on a View.
    #[test]
    fn a_middle_click_on_a_pill_closes_that_tab_and_on_a_view_closes_nothing() {
        let mut shell = Shell::new(View::from_page(HostPage::Home));
        let mut frame = FrameBuffers::new();
        for _ in 0..2 {
            shell.apply_shell_action(NEW_TAB, 1280, 800);
        }
        frame.draw(&mut shell);
        let pill = find_shell_rect(&shell, id_idx(TAB_ID_NAME, 0)).unwrap();
        let on_pill = PhysicalPosition::new(f64::from(pill.x + 10), f64::from(pill.y + 10));
        shell.record_pointer(on_pill);
        assert!(shell.apply_mouse_button(MouseButton::Middle, true, Instant::now(), 1280, 800));
        let serials: Vec<u32> = shell.tabs.iter().map(|tab| tab.serial).collect();
        assert_eq!(serials, [1, 2]);
        assert_eq!(shell.get_tab().serial, 2);

        frame.draw(&mut shell);
        shell.record_pointer(PhysicalPosition::new(640.0, 400.0));
        assert!(!shell.apply_mouse_button(MouseButton::Middle, true, Instant::now(), 1280, 800));
        assert_eq!(shell.tabs.len(), 2);
    }

    // Catches a previous-tab shortcut that steps forward, or stops at the first tab where it should wrap to the last.
    #[test]
    fn the_previous_tab_shortcut_steps_back_and_wraps_to_the_last_tab() {
        let mut shell = Shell::new(View::from_page(HostPage::Home));
        for _ in 0..2 {
            shell.apply_shell_action(NEW_TAB, 1280, 800);
        }
        shell.apply_shell_action(id_idx(TAB_ID_NAME, 1), 1280, 800);
        let previous = shell.pick_cycled_tab_id(true);
        shell.apply_shell_action(previous, 1280, 800);
        assert_eq!(shell.active, 0);
        let previous = shell.pick_cycled_tab_id(true);
        shell.apply_shell_action(previous, 1280, 800);
        assert_eq!(shell.active, 2);
    }

    // Catches a new View, a layout change or a switch that replaces the running guest, a previous layout or View that steps forward, a copy that opens a fifth View, changes the View it copies or ignores the typed address, and a Ctrl+W that closes a View other than the active one, takes two presses for a tab of one View, or exits from a guest before it goes home.
    #[test]
    fn the_view_keys_leave_the_guest_running_and_ctrl_w_closes_views_then_tabs_then_goes_home() {
        let files = GuestFiles::write("view_keys", 2);
        let [guest, typed] = [files.get_address(0), files.get_address(1)];
        let home = HostPage::Home.get_address();
        let apply = |shell: &mut Shell, id: u64| shell.apply_shell_action(id, 1280, 800);
        let close_active_view = |shell: &mut Shell| {
            let close = id_idx(VIEW_CLOSE_ID_NAME, shell.get_tab().active_view as u32);
            shell.apply_shell_action(close, 1280, 800)
        };
        let read_rects = |shell: &Shell| shell.get_tab().calculate_pane_rects(shell.body_rect);
        let read_guest_frame = |shell: &Shell| shell.get_view(0).read_guest_frame_context();
        let mut shell = Shell::new(View::open_file(&files.paths[0]).unwrap());
        shell.render_opening_frame(1280, 800);
        let guest_frame = read_guest_frame(&shell);

        apply(&mut shell, NEW_VIEW);
        apply(&mut shell, NEW_VIEW);
        let left_main = read_rects(&shell);
        apply(&mut shell, SPLIT);
        let right_main = read_rects(&shell);
        apply(&mut shell, PREVIOUS_SPLIT);
        assert_eq!(read_rects(&shell), left_main);
        apply(&mut shell, PREVIOUS_SPLIT);
        assert_ne!(read_rects(&shell), right_main);
        apply(&mut shell, id_idx(SELECT_VIEW_ID_NAME, 0));
        let previous = shell.pick_cycled_view_id(true);
        apply(&mut shell, previous);
        assert_eq!(shell.get_tab().active_view, 2);
        let next = shell.pick_cycled_view_id(false);
        apply(&mut shell, next);
        assert_eq!(shell.get_tab().active_view, 0);

        apply(&mut shell, OPEN_IN_NEW_VIEW);
        apply(&mut shell, OPEN_IN_NEW_VIEW);
        assert_eq!(collect_addresses(&shell), [guest, home, home, guest]);
        assert_eq!(read_guest_frame(&shell), guest_frame);
        apply(&mut shell, id_idx(ADDRESS_ID_NAME, 1));
        shell.get_address_edit_mut().unwrap().insert(typed);
        apply(&mut shell, OPEN_IN_NEW_TAB);
        assert_eq!(collect_addresses(&shell), [typed]);
        assert_eq!(shell.tabs[0].views[1].get_address(), home);
        assert!(shell.tabs[0].address_draft.is_none());
        apply(&mut shell, id_idx(ADDRESS_ID_NAME, 0));
        shell.get_address_edit_mut().unwrap().insert(guest);
        apply(&mut shell, OPEN_IN_NEW_VIEW);
        assert_eq!(collect_addresses(&shell), [typed, guest]);
        apply(&mut shell, OPEN_IN_NEW_TAB);
        assert_eq!(collect_addresses(&shell), [guest]);

        close_active_view(&mut shell);
        assert_eq!(collect_addresses(&shell), [typed, guest]);
        close_active_view(&mut shell);
        assert_eq!(collect_addresses(&shell), [typed]);
        close_active_view(&mut shell);
        assert_eq!(shell.tabs.len(), 1);
        for _ in 0..3 {
            close_active_view(&mut shell);
        }
        assert_eq!(collect_addresses(&shell), [guest]);
        close_active_view(&mut shell);
        assert_eq!(collect_addresses(&shell), [home]);
        assert!(!shell.exit_requested);
        close_active_view(&mut shell);
        assert!(shell.exit_requested);
    }

    // Catches a redraw request that the shell ignores while no input arrives, and a guest that keeps running after it stops asking.
    #[test]
    fn an_animating_guest_runs_every_frame_without_input_and_sleeps_once_it_stops_asking() {
        let files = GuestFiles::write("animate", 1);
        let mut shell = open_workspace_guest(&files, "showcase");
        let mut buffers = FrameBuffers::new();
        buffers.draw(&mut shell);
        assert!(!shell.has_redraw_request());

        click_view_element(&mut shell, &mut buffers, ANIMATE);
        assert!(shell.has_redraw_request());
        let mut permilles = Vec::new();
        for _ in 0..2 {
            thread::sleep(ANIMATION_WAIT);
            shell.devtools.timings.guest_fuel.instructions = 0;
            buffers.draw(&mut shell);
            assert!(shell.devtools.timings.guest_fuel.instructions > 0);
            assert!(shell.has_redraw_request());
            permilles.push(read_progress_permille(shell.get_view(0)));
        }
        assert_ne!(permilles[0], permilles[1]);

        click_view_element(&mut shell, &mut buffers, ANIMATE);
        assert!(!shell.has_redraw_request());
        thread::sleep(ANIMATION_WAIT);
        shell.devtools.timings.guest_fuel.instructions = 0;
        buffers.draw(&mut shell);
        assert_eq!(shell.devtools.timings.guest_fuel.instructions, 0);
    }

    // Catches a redraw request that runs a guest behind another tab, and a guest that stays asleep when its tab comes back.
    #[test]
    fn an_animating_guest_sleeps_behind_another_tab_and_runs_again_when_its_tab_comes_back() {
        let files = GuestFiles::write("animate_tab", 1);
        let mut shell = open_workspace_guest(&files, "showcase");
        let mut buffers = FrameBuffers::new();
        buffers.draw(&mut shell);
        click_view_element(&mut shell, &mut buffers, ANIMATE);
        assert!(shell.has_redraw_request());

        shell.apply_shell_action(NEW_TAB, 1280, 800);
        assert!(!shell.has_redraw_request());
        let permille = read_progress_permille(&shell.tabs[0].views[0]);
        for _ in 0..2 {
            thread::sleep(ANIMATION_WAIT);
            buffers.draw(&mut shell);
            assert_eq!(read_progress_permille(&shell.tabs[0].views[0]), permille);
        }

        let first_tab = id_idx(TAB_ID_NAME, shell.tabs[0].serial);
        shell.apply_shell_action(first_tab, 1280, 800);
        assert!(shell.has_redraw_request());
        thread::sleep(ANIMATION_WAIT);
        buffers.draw(&mut shell);
        assert_ne!(read_progress_permille(shell.get_view(0)), permille);
    }

    // Catches a redraw request from the opening frame that runs the guest again before that frame was ever solved, which throws the opening render away and counts it toward the throttle, at startup and on Reload.
    #[test]
    fn a_guest_that_asks_for_redraw_from_its_first_frame_runs_once_before_its_opening_frame_is_drawn()
     {
        let files = GuestFiles::write("redraw_opening", 1);
        fs::write(
            &files.paths[0],
            counted_output_loop_image(HOT_LOOP_ITERATIONS, FRAME_OUTPUT_REQUEST_REDRAW),
        )
        .unwrap();
        let mut shell = Shell::new(View::open_file(&files.paths[0]).unwrap());
        let mut buffers = FrameBuffers::new();
        shell.render_opening_frame(1280, 800);
        for reload in [false, true] {
            if reload {
                shell.reload_view(0, 1280, 800);
                shell.wait_for_job_out(0);
            }
            shell.devtools.timings.guest_fuel.instructions = 0;
            buffers.draw(&mut shell);
            assert_eq!(shell.devtools.timings.guest_fuel.instructions, 0);
            for _ in 0..2 {
                buffers.draw(&mut shell);
                assert!(shell.get_view(0).is_running());
            }
            buffers.draw(&mut shell);
            assert!(!shell.get_view(0).is_running());
            assert!(!shell.has_redraw_request());
        }
    }

    // Catches a redraw time that runs the guest before the clock reaches it or never after, a flag that waits for the time written beside it, a pane waiting for its time that stops pacing the present or asks for a frame, and a guest woken for its time that sees a clock below it.
    #[test]
    fn a_guest_runs_once_the_clock_reaches_its_redraw_time_or_in_the_next_frame_with_the_flag_beside_it()
     {
        let files = GuestFiles::write("redraw_time", 1);
        for output_flags in [0, FRAME_OUTPUT_REQUEST_REDRAW] {
            let mut buffers = FrameBuffers::new();
            let mut shell = open_timed_redraw_guest(&files, output_flags, &mut buffers);
            let has_flag = output_flags != 0;
            assert!(shell.paces_redraw());
            assert_eq!(shell.has_redraw_request(), has_flag);
            assert_eq!(buffers.draw_and_detect_render(&mut shell), has_flag);

            shell.started = Instant::now() - REDRAW_WAKE;
            assert!(shell.has_redraw_request());
            assert!(buffers.draw_and_detect_render(&mut shell));
            let context = shell.get_view(0).read_guest_frame_context();
            assert!(context.timestamp_us >= REDRAW_AT_US);
        }
    }

    // Catches a redraw time that outlives the frame a guest wrote after an input, so a guest that dropped its time still runs at the old one and keeps pacing the present.
    #[test]
    fn an_input_before_the_redraw_time_runs_the_guest_and_the_time_of_its_new_frame_counts() {
        let files = GuestFiles::write("redraw_input", 1);
        let mut buffers = FrameBuffers::new();
        let mut shell = open_timed_redraw_guest(&files, 0, &mut buffers);
        shell
            .get_view_mut(0)
            .replace_guest_instance(&counted_loop_image(1));
        shell.get_view_mut(0).input.pending_click = Some(0);
        assert!(buffers.draw_and_detect_render(&mut shell));

        shell.started = Instant::now() - REDRAW_WAKE;
        assert!(!shell.paces_redraw() && !shell.has_redraw_request());
        assert!(!buffers.draw_and_detect_render(&mut shell));
    }

    // Catches a redraw time that wakes the loop on every turn once it has passed, so a minimized window spins, a time that never wakes it or wakes it a millisecond before the guest would see its time, and a wake while the job of the pane is out.
    #[test]
    fn a_redraw_time_wakes_the_loop_once_at_its_first_millisecond_and_never_while_the_job_is_out() {
        let files = GuestFiles::write("redraw_wake", 1);
        let mut buffers = FrameBuffers::new();
        let mut shell = open_timed_redraw_guest(&files, 0, &mut buffers);
        let wake = shell.started + REDRAW_WAKE;
        assert_eq!(shell.get_next_deadline(), Some(wake));
        assert!(!shell.advance_deadlines(wake - Duration::from_millis(1)));
        assert!(shell.advance_deadlines(wake));
        assert!(!shell.advance_deadlines(wake));
        assert_eq!(shell.get_next_deadline(), None);

        let later = build_timed_redraw_image(0, LATER_REDRAW_AT_US);
        shell.get_view_mut(0).replace_guest_instance(&later);
        shell.get_view_mut(0).input.pending_click = Some(0);
        buffers.draw(&mut shell);
        let later_wake = shell.started + LATER_REDRAW_WAKE;
        assert_eq!(shell.get_next_deadline(), Some(later_wake));
        shell.get_view_mut(0).input.pending_click = Some(0);
        buffers.draw_past_deadline(&mut shell);
        assert!(shell.get_view(0).is_in_flight());
        assert_eq!(shell.get_next_deadline(), None);
        assert!(!shell.advance_deadlines(later_wake));
    }

    // Catches a click that gives the keys to a guest that never asked for them, an entering click that reaches the guest as clicked_id or starts a text selection, a click inside the capture that reaches the guest as clicked_id, buttons that reach the pane beside the captured one, buttons that miss a key or a mouse button, drop a button another key or click still holds or take a key repeat for a press, and an entry that leaves the guest without the capture bit until a key goes down.
    #[test]
    fn a_click_gives_the_keys_only_to_a_guest_that_asks_and_every_change_of_its_buttons_runs_it() {
        let files = GuestFiles::write("capture_entry", 1);
        let mut buffers = FrameBuffers::new();
        let mut shell = Shell::new(View::open_file(&files.paths[0]).unwrap());
        shell.render_opening_frame(1280, 800);
        click_at(&mut shell, &mut buffers, 640, 400);
        assert!(shell.get_capture().is_none());

        let mut shell = open_workspace_guest(&files, "keys");
        shell.apply_shell_action(NEW_VIEW, 1280, 800);
        shell.load_into_view(1, View::open_file(&files.paths[0]), 1280, 800);
        buffers.draw(&mut shell);
        click_view_element(&mut shell, &mut buffers, INPUT_LINE);
        assert!(shell.get_capture().is_some());
        assert!(shell.get_view(0).input.selection.is_none());
        assert_eq!(read_frame_clicked_id(&shell), 0);
        assert_eq!(
            read_shown_input(shell.get_view(0)),
            ShownInput::new_captured(0)
        );

        press_left(&mut shell);
        apply_key(&mut shell, KeyCode::KeyW, true);
        buffers.draw(&mut shell);
        let forward_fire = FRAME_BUTTON_FORWARD | FRAME_BUTTON_FIRE;
        assert_eq!(
            read_shown_input(shell.get_view(0)),
            ShownInput::new_captured(forward_fire)
        );
        assert_eq!(read_frame_clicked_id(&shell), 0);
        assert_eq!(read_shown_input(shell.get_view(1)), ShownInput::default());
        apply_key(&mut shell, KeyCode::Space, true);
        assert!(release_left(&mut shell));
        apply_key(&mut shell, KeyCode::ArrowUp, true);
        apply_key(&mut shell, KeyCode::KeyW, false);
        assert!(shell.apply_mouse_button(MouseButton::Right, true, Instant::now(), 1280, 800));
        buffers.draw(&mut shell);
        assert_eq!(
            read_shown_input(shell.get_view(0)),
            ShownInput::new_captured(forward_fire | FRAME_BUTTON_USE)
        );
        shell.apply_mouse_button(MouseButton::Right, false, Instant::now(), 1280, 800);
        apply_key(&mut shell, KeyCode::ArrowUp, false);
        assert!(!shell.apply_captured_key(PhysicalKey::Code(KeyCode::KeyS), true, true));
        buffers.draw(&mut shell);
        assert_eq!(
            read_shown_input(shell.get_view(0)),
            ShownInput::new_captured(FRAME_BUTTON_FIRE)
        );
    }

    // Catches a way out of the capture that leaves the keys with the guest or leaves its last buttons held in the guest, a file drop that keeps the capture or lands away from its drop point, a short Esc that ends the capture or never reaches the guest, and a press right after the Esc that finds no pointer.
    #[test]
    fn every_way_out_of_the_capture_runs_the_guest_once_more_with_no_button_held() {
        let files = GuestFiles::write("capture_exits", 1);
        let mut buffers = FrameBuffers::new();

        let mut shell = open_captured_keys(&files, &mut buffers);
        apply_key(&mut shell, KeyCode::Escape, true);
        let deadline = shell.get_next_deadline().unwrap();
        assert!(!shell.advance_deadlines(deadline - Duration::from_millis(1)));
        buffers.draw(&mut shell);
        assert_eq!(
            read_shown_input(shell.get_view(0)),
            ShownInput::new_captured(FRAME_BUTTON_FORWARD | FRAME_BUTTON_MENU)
        );
        apply_key(&mut shell, KeyCode::Escape, false);
        assert!(!shell.advance_deadlines(deadline));
        assert!(shell.get_capture().is_some());
        apply_key(&mut shell, KeyCode::Escape, true);
        let deadline = shell.get_next_deadline().unwrap();
        assert!(shell.advance_deadlines(deadline));
        assert_keys_released(&mut shell, &mut buffers);

        press_left(&mut shell);
        assert!(shell.get_capture().is_some());

        let mut shell = open_captured_keys(&files, &mut buffers);
        assert!(shell.apply_focus_loss());
        assert_keys_released(&mut shell, &mut buffers);

        let mut shell = open_captured_keys(&files, &mut buffers);
        drop_files(
            &mut shell,
            640.0,
            f64::from(BAR_HEIGHT / 2),
            &files.paths[..1],
        );
        assert!(shell.get_capture().is_none());
        assert_eq!(shell.tabs.len(), 3);
        let first_tab = id_idx(TAB_ID_NAME, shell.tabs[0].serial);
        shell.apply_shell_action(first_tab, 1280, 800);
        assert_keys_released(&mut shell, &mut buffers);

        let mut shell = open_captured_keys(&files, &mut buffers);
        drop_files(
            &mut shell,
            960.0,
            400.0,
            &[files.directory.join("missing.nak")],
        );
        assert_keys_released(&mut shell, &mut buffers);
    }

    // Catches a key pressed after the guest dropped the capture that still reaches it as a captured button, because the frame that adopts its late job renders it again before the capture ends, and a guest that drops the capture and asks for no frame, which never sees the capture end or its buttons let go.
    #[test]
    fn a_guest_that_drops_the_capture_sees_no_later_key_and_gets_one_frame_that_ends_it() {
        let files = GuestFiles::write("capture_dropped", 1);
        let mut buffers = FrameBuffers::new();
        let mut shell = open_captured_keys(&files, &mut buffers);
        let drops_capture = counted_output_loop_image(1, 0);
        shell.get_view_mut(0).replace_guest_instance(&drops_capture);
        shell.get_view_mut(0).input.pending_click = Some(0);
        buffers.draw_past_deadline(&mut shell);
        assert!(wait_for_arrivals(&mut shell));
        apply_key(&mut shell, KeyCode::KeyS, true);
        buffers.draw(&mut shell);
        assert!(!shell.get_view(0).is_in_flight());
        let context = shell.get_view(0).read_guest_frame_context();
        assert_eq!(context.buttons, FRAME_BUTTON_FORWARD);
        assert!(shell.get_capture().is_none() && shell.has_redraw_request());
        buffers.draw(&mut shell);
        let context = shell.get_view(0).read_guest_frame_context();
        assert_eq!([context.input_flags, context.buttons], [0, 0]);
        assert!(!shell.has_redraw_request());
    }

    // Catches a press on another pane, on the bar or on a tab pill that ends the capture or reaches the shell, and a hover that the shell lights under the hidden pointer when F12 opens the DevTools over the point of entry.
    #[test]
    fn presses_and_moves_anywhere_in_the_window_stay_with_the_captured_guest() {
        let files = GuestFiles::write("capture_presses", 1);
        let mut buffers = FrameBuffers::new();
        let mut shell = open_captured_keys(&files, &mut buffers);
        let pill = find_shell_rect(&shell, id_idx(TAB_ID_NAME, shell.tabs[1].serial)).unwrap();
        let [x, y] = [pill.x + pill.w / 2, pill.y + pill.h / 2];
        assert!(!shell.record_pointer(PhysicalPosition::new(f64::from(x), f64::from(y))));
        assert!(!shell.apply_mouse_button(MouseButton::Middle, true, Instant::now(), 1280, 800));
        click_at(&mut shell, &mut buffers, 960, 400);
        click_at(&mut shell, &mut buffers, 640, i32::from(BAR_HEIGHT / 2));
        buffers.draw(&mut shell);
        assert!(shell.get_capture().is_some());
        assert_eq!(shell.tabs.len(), 2);
        assert_eq!(
            read_shown_input(shell.get_view(0)),
            ShownInput::new_captured(FRAME_BUTTON_FORWARD)
        );

        let mut shell = open_workspace_guest(&files, "keys");
        buffers.draw(&mut shell);
        click_at(&mut shell, &mut buffers, 1000, 600);
        assert!(shell.get_capture().is_some());
        shell.apply_shell_action(DEVTOOLS, 1280, 800);
        buffers.draw(&mut shell);
        assert_eq!(shell.shell_hot_id, 0);
    }

    // Catches motion that reaches the guest twice or never, a pointer position or -1 handed to a captured guest as motion, a fraction of a count that is lost, a frame requested for every raw event, motion past the i16 range that wraps, motion that reaches a guest without the capture, and an exit that gives back no pointer or one that left the window.
    #[test]
    fn the_mouse_motion_reaches_the_captured_guest_once_in_whole_counts() {
        let files = GuestFiles::write("capture_motion", 1);
        let mut buffers = FrameBuffers::new();
        let mut shell = open_captured_keys(&files, &mut buffers);
        assert_eq!(read_frame_motion(&shell), [0, 0]);
        assert!(shell.record_mouse_motion(3.5, -2.0));
        assert!(!shell.record_mouse_motion(1.0, 0.0));
        buffers.draw(&mut shell);
        assert_eq!(read_frame_motion(&shell), [4, -2]);
        apply_key(&mut shell, KeyCode::KeyS, true);
        buffers.draw(&mut shell);
        assert_eq!(
            read_shown_input(shell.get_view(0)),
            ShownInput::new_captured(FRAME_BUTTON_FORWARD | FRAME_BUTTON_BACKWARD)
        );
        assert_eq!(read_frame_motion(&shell), [0, 0]);
        assert!(shell.record_mouse_motion(0.5, 0.0));
        assert!(!shell.record_mouse_motion(40_000.0, 0.0));
        buffers.draw(&mut shell);
        assert_eq!(read_frame_motion(&shell), [i16::MAX, 0]);

        assert!(shell.apply_focus_loss());
        assert!(!shell.record_mouse_motion(5.0, 5.0));
        buffers.draw(&mut shell);
        let rect = shell.calculate_view_rects()[0];
        let entry = [320 - rect.min_x, 400 - rect.min_y].map(|axis| axis as i16);
        assert_eq!(read_frame_motion(&shell), entry);

        let mut shell = open_captured_keys(&files, &mut buffers);
        assert!(!shell.record_pointer_left());
        assert!(shell.apply_focus_loss());
        buffers.draw(&mut shell);
        assert_eq!(read_frame_motion(&shell), [NO_POINTER, NO_POINTER]);
    }

    // Catches a second notch lost to a guest that reads the edges of the mask, a lit wheel button that stays on screen in a guest that asks for no redraw, a fraction of a notch that is lost, a touchpad scroll that changes no weapon, and a notch under a held R that keeps the frames coming forever.
    #[test]
    fn each_wheel_notch_reaches_the_captured_guest_as_one_press_and_release() {
        let files = GuestFiles::write("capture_wheel", 1);
        let mut buffers = FrameBuffers::new();
        let mut shell = open_captured_keys(&files, &mut buffers);
        let held = FRAME_BUTTON_FORWARD;
        assert!(shell.scroll(MouseScrollDelta::LineDelta(0.0, -2.0), Instant::now()));
        for shown in [FRAME_BUTTON_NEXT_WEAPON, 0, FRAME_BUTTON_NEXT_WEAPON, 0] {
            assert!(shell.has_redraw_request());
            buffers.draw(&mut shell);
            assert_eq!(
                read_shown_input(shell.get_view(0)),
                ShownInput::new_captured(held | shown)
            );
        }
        assert!(!shell.has_redraw_request());

        assert!(!shell.scroll(MouseScrollDelta::LineDelta(0.0, 0.5), Instant::now()));
        assert!(shell.scroll(MouseScrollDelta::LineDelta(0.0, 0.5), Instant::now()));
        buffers.draw(&mut shell);
        assert_eq!(
            read_shown_input(shell.get_view(0)),
            ShownInput::new_captured(held | FRAME_BUTTON_PREVIOUS_WEAPON)
        );
        buffers.draw(&mut shell);
        let notch_px = f64::from(SCROLL_LINES_PER_NOTCH * shell.scroll_line_px);
        let swipe = PhysicalPosition::new(0.0, notch_px);
        assert!(shell.scroll(MouseScrollDelta::PixelDelta(swipe), Instant::now()));
        buffers.draw(&mut shell);
        assert_eq!(
            read_shown_input(shell.get_view(0)),
            ShownInput::new_captured(held | FRAME_BUTTON_PREVIOUS_WEAPON)
        );
        buffers.draw(&mut shell);

        apply_key(&mut shell, KeyCode::KeyR, true);
        buffers.draw(&mut shell);
        assert!(shell.scroll(MouseScrollDelta::LineDelta(0.0, -1.0), Instant::now()));
        for _ in 0..2 {
            assert!(shell.has_redraw_request());
            buffers.draw(&mut shell);
        }
        assert!(!shell.has_redraw_request());
        apply_key(&mut shell, KeyCode::KeyR, false);
        buffers.draw(&mut shell);
        assert_eq!(
            read_shown_input(shell.get_view(0)),
            ShownInput::new_captured(held)
        );
    }

    // Catches typed text cut inside a character at the 32-byte limit of one render, text lost when it waits past one render, and a queue that keeps waking the guest once it is empty.
    #[test]
    fn typed_text_reaches_a_captured_guest_in_whole_characters_over_as_many_renders_as_it_needs() {
        let files = GuestFiles::write("capture_typed", 1);
        let mut buffers = FrameBuffers::new();
        let mut shell = open_captured_keys(&files, &mut buffers);
        let typed = format!("a{}", "αβγδεζηθικλμνξοπρστυ");
        let Mode::Captured(capture) = &mut shell.mode else {
            unreachable!("the keys guest holds the capture");
        };
        assert!(capture.record_text(&typed));
        let chunks = [0, 1].map(|_| {
            assert!(shell.has_redraw_request());
            buffers.draw(&mut shell);
            let context = shell.get_view(0).read_guest_frame_context();
            String::from_utf8(context.typed[..context.typed_len as usize].to_vec()).unwrap()
        });
        assert_eq!(chunks.concat(), typed);
        assert!(!shell.has_redraw_request());
    }

    // Catches a capture that outlives its guest once the guest stops running, which keeps the hint on the bar and the keys away from the shell.
    #[test]
    fn the_capture_ends_once_its_guest_is_throttled() {
        let files = GuestFiles::write("capture_throttle", 1);
        let output_flags = FRAME_OUTPUT_WANTS_CAPTURE | FRAME_OUTPUT_REQUEST_REDRAW;
        fs::write(
            &files.paths[0],
            counted_output_loop_image(HOT_LOOP_ITERATIONS, output_flags),
        )
        .unwrap();
        let mut shell = Shell::new(View::open_file(&files.paths[0]).unwrap());
        let mut buffers = FrameBuffers::new();
        shell.render_opening_frame(1280, 800);
        click_at(&mut shell, &mut buffers, 640, 400);
        assert!(shell.get_capture().is_some());
        for _ in 0..2 {
            buffers.draw(&mut shell);
        }
        assert!(!shell.get_view(0).is_running());
        assert!(shell.get_capture().is_none());
    }

    // Catches a click on a View that has stopped which stays on the View and reaches the guest once Resume lets it run again.
    #[test]
    fn a_click_on_a_throttled_view_does_not_reach_its_guest_after_resume() {
        let files = GuestFiles::write("throttled_click", 1);
        fs::write(&files.paths[0], counted_loop_image(HOT_LOOP_ITERATIONS)).unwrap();
        let mut shell = Shell::new(View::open_file(&files.paths[0]).unwrap());
        let mut buffers = FrameBuffers::new();
        shell.render_opening_frame(1280, 800);
        for _ in 0..3 {
            click_at(&mut shell, &mut buffers, 640, 400);
        }
        assert!(!shell.get_view(0).is_running());
        click_at(&mut shell, &mut buffers, 640, 400);
        shell.get_view_mut(0).resume();
        shell.devtools.timings.guest_fuel.instructions = 0;
        buffers.draw(&mut shell);
        assert!(shell.get_view(0).is_running());
        assert_eq!(shell.devtools.timings.guest_fuel.instructions, 0);
    }

    // Catches a stopped View whose hot_id stays where it was when the guest stopped, or that a copy of its kept solve takes from an earlier pointer, so every pointer move over another element of its last frame asks for a frame.
    #[test]
    fn a_pointer_that_moves_inside_an_element_of_a_stopped_pane_asks_for_no_frame() {
        let files = GuestFiles::write("stopped_hover", 1);
        let mut shell = open_workspace_guest(&files, "showcase");
        let mut buffers = FrameBuffers::new();
        buffers.draw(&mut shell);
        let view = shell.get_view(0);
        let solver = view.get_solver();
        let [x, y] = (0..solver.elements().len())
            .map(|index| solver.get_node_rect(index))
            .map(|rect| [rect.x + rect.w / 2, rect.y + rect.h / 2])
            .find(|&[x, y]| y > 400 && view.hit_test(x, y) != 0)
            .expect("the showcase shows an element with an id below its banner");
        let view = shell.get_view_mut(0);
        view.replace_guest_instance(&build_panic_image());
        view.input.pending_click = Some(0);
        for _ in 0..CACHE_IDLE_FRAMES {
            buffers.draw(&mut shell);
        }
        assert!(!shell.get_view(0).is_running());
        let [x, y] = [x, y].map(f64::from);
        assert!(shell.record_pointer(PhysicalPosition::new(x, y)));
        for _ in 0..CACHE_IDLE_FRAMES {
            buffers.draw(&mut shell);
        }
        assert!(shell.get_view(0).is_copying_kept_solve());
        assert!(!shell.record_pointer(PhysicalPosition::new(x + 1.0, y)));
    }

    // Catches a press that paints no active state, an active paint kept after a drag off the pressed button, a release or a focus loss that keeps the pressed id or asks for no frame, a release that renders the guest again, the same on a button of the chrome, a release with nothing pressed that asks for a frame, and a left release under a middle autoscroll that keeps the pressed id.
    #[test]
    fn a_press_paints_its_button_until_the_release_which_repaints_it_with_no_render_of_the_guest() {
        let files = GuestFiles::write("pressed_paint", 1);
        let mut shell = open_workspace_guest(&files, "showcase");
        let mut buffers = FrameBuffers::new();
        buffers.draw(&mut shell);
        let view = shell.get_view(0);
        let button = view
            .get_solver()
            .get_node_rect(find_view_element(view, id("primary")));
        let elements = shell.shell_solver.elements();
        let menu = elements
            .iter()
            .position(|element| element.id == MENU)
            .unwrap();
        let menu = shell.shell_solver.get_node_rect(menu);
        let off = PhysicalPosition::new(1200.0, 700.0);
        for rect in [button, menu] {
            let on = [rect.x + rect.w / 2, rect.y + rect.h / 2].map(f64::from);
            let on = PhysicalPosition::new(on[0], on[1]);
            let mut draw_box = |shell: &mut Shell| {
                let frame = buffers.draw(shell);
                buffers.primitives[..frame.primitive_count]
                    .iter()
                    .copied()
                    .find(|prim| {
                        prim.kind_and_offset >> 24 == PRIM_KIND_BOX
                            && prim.pos == [rect.x as f32, rect.y as f32]
                            && prim.size == [rect.w as f32, rect.h as f32]
                    })
            };
            shell.record_pointer(off);
            let rest = draw_box(&mut shell);
            shell.record_pointer(on);
            let hovered = draw_box(&mut shell);
            press_left(&mut shell);
            let pressed = draw_box(&mut shell);
            assert!(pressed.is_some() && pressed != hovered && hovered != rest);
            assert!(shell.record_pointer(off));
            assert_eq!(draw_box(&mut shell), rest);
            assert!(shell.record_pointer(on));
            assert_eq!(draw_box(&mut shell), pressed);
            assert!(release_left(&mut shell));
            shell.devtools.timings.guest_fuel.instructions = 0;
            assert_eq!(draw_box(&mut shell), hovered);
            assert_eq!(shell.devtools.timings.guest_fuel.instructions, 0);
            assert!(!release_left(&mut shell));
            press_left(&mut shell);
            draw_box(&mut shell);
            assert!(shell.apply_focus_loss());
            assert_eq!(draw_box(&mut shell), hovered);
        }
        let on_button = [button.x + button.w / 2, button.y + button.h / 2].map(f64::from);
        shell.record_pointer(PhysicalPosition::new(on_button[0], on_button[1]));
        press_left(&mut shell);
        assert!(shell.apply_mouse_button(MouseButton::Middle, true, Instant::now(), 1280, 800));
        assert!(release_left(&mut shell));
        assert_eq!(shell.get_view(0).input.pressed_id, 0);
    }

    // Catches a text drag that leaves a painted element past the end of its text, where the selection stays the same, and keeps the element painted with no frame until the release.
    #[test]
    fn a_text_drag_that_leaves_the_hover_card_past_its_text_repaints_the_card_at_rest() {
        let files = GuestFiles::write("drag_hover", 1);
        let mut shell = open_workspace_guest(&files, "showcase");
        let mut buffers = FrameBuffers::new();
        buffers.draw(&mut shell);
        let view = shell.get_view(0);
        let card = find_view_element(view, id("hover_card"));
        let [card, line] = [card, card + 1].map(|index| view.get_solver().get_node_rect(index));
        let y = f64::from(line.y + line.h / 2);
        let mut draw_card = |shell: &mut Shell| {
            let frame = buffers.draw(shell);
            buffers.primitives[..frame.primitive_count]
                .iter()
                .copied()
                .find(|prim| {
                    prim.kind_and_offset >> 24 == PRIM_KIND_BOX
                        && prim.pos == [card.x as f32, card.y as f32]
                        && prim.size == [card.w as f32, card.h as f32]
                })
        };
        shell.record_pointer(PhysicalPosition::new(1200.0, 700.0));
        let rest = draw_card(&mut shell);
        shell.record_pointer(PhysicalPosition::new(f64::from(line.x + line.w - 1), y));
        press_left(&mut shell);
        assert!(rest.is_some() && draw_card(&mut shell) != rest);
        let past_card = f64::from(card.x + card.w + 40);
        assert!(shell.record_pointer(PhysicalPosition::new(past_card, y)));
        assert!(matches!(shell.mode, Mode::Dragging(Drag::Text { .. })));
        assert_eq!(draw_card(&mut shell), rest);
    }

    // Catches a hover that runs a guest whose last frame read no hover, a pointer on another element of such a guest that asks for no frame or leaves the old paint, a guest that read a hover and is not rendered when the element under the pointer changes, and a frame that hands it another id than the one under the pointer.
    #[test]
    fn a_hover_renders_only_a_guest_whose_last_frame_read_one() {
        let files = GuestFiles::write("hover_wake", 1);
        let mut shell = open_workspace_guest(&files, "showcase");
        let mut buffers = FrameBuffers::new();
        for _ in 0..CACHE_IDLE_FRAMES {
            buffers.draw(&mut shell);
        }
        let view = shell.get_view(0);
        assert!(view.is_running() && view.is_copying_kept_solve() && !view.wants_hover_wake());
        let sent = view.read_guest_frame_context();
        let solver = view.get_solver();
        let mut hot_points = (0..solver.elements().len())
            .map(|index| solver.get_node_rect(index))
            .map(|rect| [rect.x + rect.w / 2, rect.y + rect.h / 2])
            .filter(|&[_, y]| y > 400)
            .map(|[x, y]| (view.find_hot_index(x, y), [x, y]))
            .filter(|&(hot_index, _)| hot_index.is_some());
        let first = hot_points
            .next()
            .expect("the showcase shows an element with an id below its banner");
        let second = hot_points
            .find(|&(hot_index, _)| hot_index != first.0)
            .expect("the showcase shows two elements with an id below its banner");
        for (hot_index, [x, y]) in [first, second] {
            assert!(shell.record_pointer(PhysicalPosition::new(f64::from(x), f64::from(y))));
            assert!(!buffers.draw_and_detect_render(&mut shell));
            let view = shell.get_view(0);
            assert_eq!(view.get_solved_hot_index(), hot_index);
            assert_eq!(view.read_guest_frame_context(), sent);
        }

        let mut shell = open_workspace_guest(&files, "keys");
        buffers.draw(&mut shell);
        let view = shell.get_view(0);
        assert!(view.wants_hover_wake());
        let input_line = id("input_line");
        let line = view
            .get_solver()
            .get_node_rect(find_view_element(view, input_line));
        let on_line = [line.x + line.w / 2, line.y + line.h / 2].map(f64::from);
        let off_line = [on_line[0], f64::from(line.y + line.h + 200)];
        let mut expected = [0; FRAME_HOVER_IDS];
        for (point, hot_id) in [(on_line, input_line), (off_line, 0)] {
            assert!(shell.record_pointer(PhysicalPosition::new(point[0], point[1])));
            assert!(buffers.draw_and_detect_render(&mut shell));
            expected[0] = hot_id;
            let context = shell.get_view(0).read_guest_frame_context();
            assert_eq!((context.hot_id, context.hover_ids), (hot_id, expected));
        }
    }

    // Catches a pane that goes blank or keeps its old scroll while its job is out past the deadline, and a job that comes back and is never adopted.
    #[test]
    fn a_pane_whose_job_misses_the_deadline_draws_its_last_frame_at_the_new_scroll() {
        let files = GuestFiles::write("missed_deadline", 1);
        let mut late = open_workspace_guest(&files, "showcase");
        let mut reference = Shell::new(View::open_file(&files.paths[0]).unwrap());
        reference.render_opening_frame(1280, 800);
        let [mut late_buffers, mut reference_buffers] = [FrameBuffers::new(), FrameBuffers::new()];
        late_buffers.draw(&mut late);
        reference_buffers.draw(&mut reference);
        let view = late.get_view_mut(0);
        view.replace_guest_instance(&counted_loop_image(1));
        view.input.pending_click = Some(0);
        late.workers.expire_next_deadline();
        let frames = [
            (&mut late, &mut late_buffers),
            (&mut reference, &mut reference_buffers),
        ]
        .map(|(shell, buffers)| {
            shell.get_view_mut(0).scroll_by(-200);
            let frame = buffers.draw(shell);
            buffers.primitives[..frame.primitive_count].to_vec()
        });
        assert!(late.get_view(0).is_in_flight());
        assert_eq!(
            bytemuck::cast_slice::<GpuPrimitive, u8>(&frames[0]),
            bytemuck::cast_slice::<GpuPrimitive, u8>(&frames[1])
        );
        assert!(wait_for_arrivals(&mut late));
        late_buffers.draw(&mut late);
        assert_eq!(late.get_view(0).count_elements(), 0);
    }

    // Catches a frame that waits for every View whose job is out, which stalls the shell behind a slow pane and keeps a fast pane beside it out of the frame, and a click on the slow pane that a frame takes and drops while its job is out.
    #[test]
    fn a_job_out_since_an_earlier_frame_holds_up_no_frame_and_a_fast_pane_lands_beside_it() {
        let files = GuestFiles::write("stuck_job", 2);
        let mut shell = open_two_guests(&files);
        let mut buffers = FrameBuffers::new();
        buffers.draw(&mut shell);
        let rect = shell.calculate_view_rects()[0];
        let context = shell.build_frame_context(0, rect, false, 0);
        let mut timings = FrameTimings::default();
        let _held_job = shell.get_view_mut(0).dispatch_render(
            context,
            false,
            &SettingsState::default(),
            &mut timings,
        );
        for index in 0..2 {
            shell.get_view_mut(index).input.pending_click = Some(0);
        }
        buffers.draw(&mut shell);
        let view = shell.get_view(0);
        assert!(view.is_in_flight());
        assert_eq!(view.input.pending_click, Some(0));
        let view = shell.get_view(1);
        assert!(!view.is_in_flight() && view.input.pending_click.is_none());
    }

    // Catches a frame that sends a job to a worker with no deadline armed, which makes every frame of the app wait for all of its guests.
    #[test]
    fn a_frame_that_sends_a_job_arms_its_deadline() {
        let files = GuestFiles::write("armed_deadline", 1);
        let mut shell = Shell::new(View::open_file(&files.paths[0]).unwrap());
        let mut buffers = FrameBuffers::new();
        shell.render_opening_frame(1280, 800);
        shell.get_view_mut(0).switch_engine();
        shell.set_render_deadline(Some(Duration::ZERO));
        shell.get_view_mut(0).input.pending_click = Some(0);
        buffers.draw(&mut shell);
        assert!(shell.workers.receive_job(true).is_none());
    }

    // Catches an arrival that swaps the frame in, so a click before the next frame hits nothing and drops the field focus, a click or a hover on a View whose job is out that never reaches the guest or reaches it twice, and a background click there that never wakes the guest.
    #[test]
    fn a_click_and_a_hover_on_a_view_whose_job_is_out_reach_its_next_job_once() {
        let files = GuestFiles::write("input_in_flight", 1);
        let mut shell = open_workspace_guest(&files, "showcase");
        let mut buffers = FrameBuffers::new();
        buffers.draw(&mut shell);
        let field = id_idx(FIELD_ID_NAME, 0);
        click_view_element(&mut shell, &mut buffers, field);
        buffers.draw(&mut shell);
        shell.record_pointer_left();
        let view = shell.get_view_mut(0);
        view.replace_guest_instance(&counted_output_loop_image(1, FRAME_OUTPUT_HOVER_WAKE));
        view.input.pending_click = Some(0);
        buffers.draw_past_deadline(&mut shell);
        assert!(wait_for_arrivals(&mut shell));

        press_view_element(&mut shell, field);
        let input = &shell.get_view(0).input;
        assert_eq!(input.pending_click, Some(field));
        assert_eq!(input.field_edit.as_ref().map(|field| field.id), Some(field));
        for sent_id in [field, 0] {
            buffers.draw_past_deadline(&mut shell);
            assert!(wait_for_arrivals(&mut shell));
            let context = shell.get_view(0).read_guest_frame_context();
            assert_eq!([context.clicked_id, context.hot_id], [sent_id, sent_id]);
        }
        press_left(&mut shell);
        release_left(&mut shell);
        buffers.draw_past_deadline(&mut shell);
        assert!(shell.get_view(0).is_in_flight());
    }

    // Catches a job that a wait for another pane adopts on the spot, after its frame decided what to send, which leaves the click that waited for it without a frame until the next event.
    #[test]
    fn a_job_that_comes_back_inside_the_wait_of_another_pane_sends_its_waiting_click_next_frame() {
        let files = GuestFiles::write("arrival_in_wait", 2);
        let mut shell = open_two_guests(&files);
        let mut buffers = FrameBuffers::new();
        buffers.draw(&mut shell);
        let rect = shell.calculate_view_rects()[0];
        let context = shell.build_frame_context(0, rect, false, 0);
        let mut timings = FrameTimings::default();
        let held_job = shell.get_view_mut(0).dispatch_render(
            context,
            false,
            &SettingsState::default(),
            &mut timings,
        );
        let mut held_job = held_job.expect("a guest View hands out a job");
        shell.get_view_mut(0).input.pending_click = Some(0);
        held_job.run();
        shell.workers.return_job(held_job);
        shell.reload_view(1, 1280, 800);
        shell.wait_for_job_out(1);
        let view = shell.get_view(0);
        assert!(view.has_returned_job());
        assert_eq!(view.input.pending_click, Some(0));
        assert!(shell.has_redraw_request());

        buffers.draw_past_deadline(&mut shell);
        let view = shell.get_view(0);
        assert!(view.is_in_flight());
        assert_eq!(view.input.pending_click, None);
    }

    // Catches a View whose job is out that asks for a redraw of its old frame on every vsync or stops pacing the present, a job of a hidden tab that asks for a frame or is adopted behind its tab, a job that the tab never adopts once it shows again, and a View with no elements whose job is out that the return to its tab hands an opening frame.
    #[test]
    fn an_animating_view_whose_job_is_out_paces_the_present_and_its_job_waits_for_its_tab() {
        let files = GuestFiles::write("redraw_in_flight", 1);
        let mut shell = open_workspace_guest(&files, "showcase");
        let mut buffers = FrameBuffers::new();
        buffers.draw(&mut shell);
        click_view_element(&mut shell, &mut buffers, ANIMATE);
        let redraw = counted_output_loop_image(1, FRAME_OUTPUT_REQUEST_REDRAW);
        shell.get_view_mut(0).replace_guest_instance(&redraw);
        buffers.draw(&mut shell);
        assert_eq!(shell.get_view(0).count_elements(), 0);
        buffers.draw_past_deadline(&mut shell);
        assert!(shell.paces_redraw() && !shell.has_redraw_request());

        shell.apply_shell_action(NEW_TAB, 1280, 800);
        assert!(!wait_for_arrivals(&mut shell));
        buffers.draw(&mut shell);
        assert!(shell.tabs[0].views[0].has_returned_job());
        let first_tab = id_idx(TAB_ID_NAME, shell.tabs[0].serial);
        shell.apply_shell_action(first_tab, 1280, 800);
        assert!(shell.has_redraw_request());
        buffers.draw(&mut shell);
        assert!(!shell.get_view(0).is_in_flight());
    }

    // Catches captured motion and typed text that the adoption of the job that was out consumes before any job carries them to the guest.
    #[test]
    fn the_input_of_a_captured_pane_while_its_job_is_out_reaches_its_next_job() {
        let files = GuestFiles::write("capture_in_flight", 1);
        let wants_capture = counted_output_loop_image(1, FRAME_OUTPUT_WANTS_CAPTURE);
        fs::write(&files.paths[0], wants_capture).unwrap();
        let mut shell = Shell::new(View::open_file(&files.paths[0]).unwrap());
        let mut buffers = FrameBuffers::new();
        shell.render_opening_frame(1280, 800);
        click_at(&mut shell, &mut buffers, 640, 400);
        buffers.draw(&mut shell);
        shell.record_mouse_motion(1.0, 0.0);
        buffers.draw_past_deadline(&mut shell);
        shell.record_mouse_motion(5.0, 3.0);
        let Mode::Captured(capture) = &mut shell.mode else {
            unreachable!("the guest holds the capture");
        };
        capture.record_text("ab");
        assert!(wait_for_arrivals(&mut shell));
        buffers.draw(&mut shell);
        let context = shell.get_view(0).read_guest_frame_context();
        assert_eq!([context.mouse_x, context.mouse_y], [5, 3]);
        assert_eq!(&context.typed[..context.typed_len as usize], b"ab");
    }

    // Catches a job that comes back to a closed or reloaded View and panics the shell, asks for a frame, or lands in the View that replaced its own and hands it the frame and the instance of the old guest, and a failed reload that keeps the job of the old guest out and adopts it behind the load error.
    #[test]
    fn a_job_out_during_a_close_or_a_reload_is_dropped_when_it_comes_back() {
        let files = GuestFiles::write("close_reload", 2);
        let wants_capture = counted_output_loop_image(1, FRAME_OUTPUT_WANTS_CAPTURE);
        for path in &files.paths {
            fs::write(path, &wants_capture).unwrap();
        }
        let mut shell = open_two_guests(&files);
        let mut buffers = FrameBuffers::new();
        buffers.draw(&mut shell);
        for index in 0..2 {
            shell.get_view_mut(index).input.pending_click = Some(0);
        }
        buffers.draw_past_deadline(&mut shell);
        shell.close_view(1, 1280, 800);
        fs::write(&files.paths[0], counted_loop_image(u32::MAX)).unwrap();
        shell.reload_view(0, 1280, 800);
        buffers.draw(&mut shell);
        assert!(!wait_for_arrivals(&mut shell));
        let view = shell.get_view(0);
        assert!(!view.is_in_flight() && !view.wants_capture());

        let mut shell = open_workspace_guest(&files, "hello");
        buffers.draw(&mut shell);
        shell.get_view_mut(0).input.pending_click = Some(0);
        buffers.draw_past_deadline(&mut shell);
        assert!(shell.get_view(0).is_in_flight());
        fs::remove_file(&files.paths[0]).unwrap();
        shell.reload_view(0, 1280, 800);
        assert!(!shell.get_view(0).is_in_flight());
        let load_error = shell.get_view(0).get_banner().map(|banner| banner.text);
        assert!(load_error.is_some());
        assert!(!wait_for_arrivals(&mut shell));
        buffers.draw(&mut shell);
        let banner = shell.get_view(0).get_banner().map(|banner| banner.text);
        assert_eq!(banner, load_error);
    }

    // Catches text typed while a job is out that the adoption of that job replaces with the text the job saw, and an Enter on a View whose job is out that panics the shell or submits without that text.
    #[test]
    fn text_typed_and_an_enter_while_a_job_is_out_reach_the_guest_together() {
        let files = GuestFiles::write("typing_in_flight", 1);
        let mut shell = open_workspace_guest(&files, "showcase");
        let mut buffers = FrameBuffers::new();
        buffers.draw(&mut shell);
        click_view_element(&mut shell, &mut buffers, id_idx(FIELD_ID_NAME, 0));
        shell.apply_ime(&Ime::Commit("a".to_owned()));
        buffers.draw_past_deadline(&mut shell);
        shell.apply_ime(&Ime::Commit("bc".to_owned()));
        shell.apply_field_key(&Key::Named(NamedKey::Enter), false);
        let submitted = FRAME_INPUT_TEXT_EDITED | FRAME_INPUT_TEXT_SUBMITTED;
        let context = shell.get_view(0).read_guest_frame_context();
        assert_eq!(context.input_flags & submitted, submitted);
        assert_eq!(read_view_text(&shell, SENT), "abc");
    }

    // Catches text typed while a job is out that keeps its length when that job moves the field to a smaller buffer, so the next dispatch writes past the buffer and the guest fails.
    #[test]
    fn text_typed_while_a_job_shrinks_its_field_is_cut_to_the_new_capacity() {
        let files = GuestFiles::write("shrinking_field", 1);
        let image = build_field_steps_image([[STEP_FIELD, 8, 0], [STEP_FIELD, 4, 0]]);
        fs::write(&files.paths[0], image).unwrap();
        let mut shell = Shell::new(View::open_file(&files.paths[0]).unwrap());
        let mut buffers = FrameBuffers::new();
        shell.render_opening_frame(1280, 800);
        buffers.draw(&mut shell);
        shell.focus_field(0, STEP_FIELD);
        shell.apply_ime(&Ime::Commit("ab".to_owned()));
        buffers.draw_past_deadline(&mut shell);
        shell.apply_ime(&Ime::Commit("cdefg".to_owned()));
        assert!(wait_for_arrivals(&mut shell));
        buffers.draw(&mut shell);
        assert_eq!(read_field_edit(&shell).get_text(), "abcd");
        buffers.draw(&mut shell);
        assert!(shell.get_view(0).is_running());
        assert_eq!(read_view_text(&shell, STEP_FIELD), "abcd");
    }

    // Catches a Tab on a View whose job is out that looks for the next field in the frame before that job, so the focus lands on a field the job took off the screen.
    #[test]
    fn a_tab_on_a_view_whose_job_is_out_looks_for_the_next_field_in_the_frame_of_that_job() {
        let files = GuestFiles::write("tab_in_flight", 1);
        let mut shell = open_workspace_guest(&files, "showcase");
        let mut buffers = FrameBuffers::new();
        buffers.draw(&mut shell);
        press_view_element(&mut shell, TELEMETRY_SECTION);
        buffers.draw_past_deadline(&mut shell);
        press_view_element(&mut shell, id_idx(FIELD_ID_NAME, 0));
        assert!(shell.apply_field_key(&Key::Named(NamedKey::Tab), false));
        assert!(shell.get_view(0).input.field_edit.is_none());
    }

    // Catches a focus request of a job that drops the field with focus, which the shell refuses because the dropped field looks like unsent input, and a request that takes the focus from a user who typed or left the field while that job was out.
    #[test]
    fn a_guest_that_drops_the_field_with_focus_hands_the_focus_to_the_field_it_requests() {
        let files = GuestFiles::write("form_steps", 1);
        let rows = [[STEP_FIELD, 8, 0], [NEXT_STEP_FIELD, 8, NEXT_STEP_FIELD]];
        fs::write(&files.paths[0], build_field_steps_image(rows)).unwrap();
        let type_text: fn(&mut Shell) = |shell| {
            shell.apply_ime(&Ime::Commit("x".to_owned()));
        };
        let leave_field: fn(&mut Shell) = |shell| {
            shell.apply_field_key(&Key::Named(NamedKey::Escape), false);
        };
        for meanwhile in [None, Some(type_text), Some(leave_field)] {
            let mut shell = Shell::new(View::open_file(&files.paths[0]).unwrap());
            let mut buffers = FrameBuffers::new();
            shell.render_opening_frame(1280, 800);
            buffers.draw(&mut shell);
            shell.focus_field(0, STEP_FIELD);
            buffers.draw_past_deadline(&mut shell);
            if let Some(act) = meanwhile {
                act(&mut shell);
            }
            assert!(wait_for_arrivals(&mut shell));
            buffers.draw(&mut shell);
            let focused = shell
                .get_view(0)
                .input
                .field_edit
                .as_ref()
                .map(|field| field.id);
            assert_eq!(focused, meanwhile.is_none().then_some(NEXT_STEP_FIELD));
        }
    }

    // Catches an engine switch on a View whose job is out that panics the shell or leaves the guest on the engine it ran on.
    #[test]
    #[cfg(target_arch = "x86_64")]
    fn an_engine_switch_on_a_view_whose_job_is_out_runs_the_next_frame_on_the_other_engine() {
        let files = GuestFiles::write("engine_in_flight", 1);
        let mut shell = open_workspace_guest(&files, "showcase");
        let mut buffers = FrameBuffers::new();
        buffers.draw(&mut shell);
        let read_uses_jit = |shell: &Shell| shell.get_view(0).get_guest().unwrap().uses_jit();
        let used_jit = read_uses_jit(&shell);
        shell.get_view_mut(0).input.pending_click = Some(0);
        buffers.draw_past_deadline(&mut shell);
        shell.apply_shell_action(ENGINE, 1280, 800);
        buffers.draw(&mut shell);
        let view = shell.get_view(0);
        assert!(!view.is_in_flight() && view.is_running());
        assert_ne!(read_uses_jit(&shell), used_jit);
    }

    // Catches a View whose last job ran past the deadline that a frame still waits for or whose redraw still waits for its frame to be solved, so a slow animating guest costs the shell a deadline in every frame or runs every second frame, and a View that stays on that path after its count of fast jobs.
    #[test]
    fn a_redraw_guest_past_the_deadline_sends_a_job_each_frame_with_no_wait_until_its_jobs_turn_fast()
     {
        let files = GuestFiles::write("pipelining", 1);
        let redraw = counted_output_loop_image(1, FRAME_OUTPUT_REQUEST_REDRAW);
        fs::write(&files.paths[0], redraw).unwrap();
        let mut shell = Shell::new(View::open_file(&files.paths[0]).unwrap());
        let mut buffers = FrameBuffers::new();
        shell.render_opening_frame(1280, 800);
        buffers.draw(&mut shell);
        shell.set_render_deadline(Some(Duration::ZERO));
        buffers.draw_past_deadline(&mut shell);
        assert!(wait_for_arrivals(&mut shell));
        for _ in 0..3 {
            buffers.draw(&mut shell);
            let view = shell.get_view(0);
            assert!(
                view.renders_past_deadline() && view.is_in_flight() && !view.has_returned_job()
            );
            let job = shell.workers.receive_job(true);
            assert!(
                shell.deliver_job(job.expect("a frame that waits for no job arms no deadline"))
            );
        }
        shell.set_render_deadline(Some(Duration::MAX));
        for _ in 0..SLOW_REDRAW_JOBS {
            assert!(shell.get_view(0).renders_past_deadline());
            shell.wait_for_job_out(0);
            buffers.draw(&mut shell);
        }
        shell.set_render_deadline(None);
        assert!(!shell.get_view(0).renders_past_deadline());
        buffers.draw(&mut shell);
        assert!(!shell.get_view(0).is_in_flight());
    }

    // Catches a hover on a View whose last job ran past the deadline that the frame waits for after the solve, so a scroll of a slow guest under a still pointer costs the shell a deadline in every frame.
    #[test]
    fn a_hover_that_a_scroll_brings_to_a_view_past_the_deadline_leaves_with_no_wait() {
        let files = GuestFiles::write("hover_past_deadline", 1);
        let mut shell = open_workspace_guest(&files, "showcase");
        let mut buffers = FrameBuffers::new();
        buffers.draw(&mut shell);
        let view = shell.get_view(0);
        assert!(view.calculate_max_scroll_y() >= HOVER_SCROLL_PX);
        let ([x, y], _) = find_point_a_scroll_moves_onto_another_element(view);
        shell.record_pointer(PhysicalPosition::new(f64::from(x), f64::from(y)));
        buffers.draw(&mut shell);
        shell.get_view_mut(0).input.pending_click = Some(0);
        shell.set_render_deadline(Some(Duration::ZERO));
        buffers.draw_past_deadline(&mut shell);
        assert!(wait_for_arrivals(&mut shell));
        buffers.draw(&mut shell);
        shell.set_render_deadline(None);
        assert!(shell.get_view(0).renders_past_deadline());
        let view = shell.get_view_mut(0);
        view.raise_hover_wake();
        assert!(view.scroll_by(-HOVER_SCROLL_PX));
        buffers.draw(&mut shell);
        assert!(shell.get_view(0).is_in_flight());
    }

    // Catches pictures placed before the second solve of a frame, which that solve then overwrites with primitives that draw nothing, so every picture of the pane blinks off for one frame.
    #[test]
    fn a_hover_that_a_scroll_brings_solves_the_pane_twice_and_draws_its_picture_in_that_frame() {
        let files = GuestFiles::write("hover_picture", 1);
        let mut shell = open_workspace_guest(&files, "showcase");
        let mut buffers = FrameBuffers::new();
        buffers.draw(&mut shell);
        let view = shell.get_view_mut(0);
        view.scroll_by(-1_000_000);
        assert!(view.scroll_by(HOVER_SCROLL_PX));
        buffers.draw(&mut shell);
        let ([x, y], below) = find_point_a_scroll_moves_onto_another_element(shell.get_view(0));
        shell.record_pointer(PhysicalPosition::new(f64::from(x), f64::from(y)));
        shell.get_view_mut(0).raise_hover_wake();
        buffers.draw(&mut shell);
        let view = shell.get_view_mut(0);
        view.raise_hover_wake();
        assert!(view.scroll_by(-HOVER_SCROLL_PX));
        let frame = buffers.draw(&mut shell);
        let drawn = &buffers.primitives[..frame.primitive_count];
        assert_eq!(filter_primitives(drawn, PRIM_KIND_ICON_RGBA).len(), 1);
        assert_eq!(shell.get_view(0).read_guest_frame_context().hot_id, below);
    }

    // Catches an opening frame whose time marks the View slow, so a guest with a heavy init skips the wait of the frame on its first input, and an engine switch that keeps the mark the guest earned on the other engine.
    #[test]
    fn an_opening_frame_never_marks_a_view_slow_and_an_engine_switch_clears_the_mark() {
        let files = GuestFiles::write("opening_mark", 1);
        let mut shell = Shell::new(View::open_file(&files.paths[0]).unwrap());
        let mut buffers = FrameBuffers::new();
        shell.set_render_deadline(Some(Duration::ZERO));
        shell.render_opening_frame(1280, 800);
        assert!(!shell.get_view(0).renders_past_deadline());
        shell.get_view_mut(0).input.pending_click = Some(0);
        buffers.draw_past_deadline(&mut shell);
        shell.wait_for_job_out(0);
        assert!(shell.get_view(0).renders_past_deadline());
        shell.apply_shell_action(ENGINE, 1280, 800);
        shell.wait_for_job_out(0);
        assert!(!shell.get_view(0).renders_past_deadline());
    }

    // Catches an engine switch whose opening frame counts toward the throttle, so a guest that runs near its instruction limit is throttled by the switch itself.
    #[test]
    fn an_engine_switch_never_counts_its_opening_frame_toward_the_throttle() {
        let files = GuestFiles::write("engine_throttle", 1);
        fs::write(&files.paths[0], counted_loop_image(HOT_LOOP_ITERATIONS)).unwrap();
        let mut shell = Shell::new(View::open_file(&files.paths[0]).unwrap());
        let mut buffers = FrameBuffers::new();
        shell.render_opening_frame(1280, 800);
        shell.get_view_mut(0).switch_engine();
        shell.get_view_mut(0).input.pending_click = Some(0);
        buffers.draw(&mut shell);
        shell.apply_shell_action(ENGINE, 1280, 800);
        buffers.draw(&mut shell);
        shell.get_view_mut(0).input.pending_click = Some(0);
        buffers.draw(&mut shell);
        assert!(shell.get_view(0).is_running());
    }

    // Catches a Reload that waits for its opening frame inside the handler, which freezes the shell for the whole init of a heavy guest.
    #[test]
    fn a_reload_leaves_its_handler_at_once_and_the_next_frame_draws_the_new_content() {
        let files = GuestFiles::write("fast_reload", 1);
        let mut shell = open_workspace_guest(&files, "showcase");
        shell.reload_view(0, 1280, 800);
        assert!(shell.get_view(0).is_opening());
        FrameBuffers::new().draw(&mut shell);
        let view = shell.get_view(0);
        assert!(!view.is_in_flight() && view.count_elements() > 0);
    }

    // Catches a frame after a handler that neither waits for the opening frame the handler sent nor arms the deadline for it, which leaves even a fast guest blank for a frame, and a frame with no such handler before it that waits for it again, so an init past the deadline costs the shell a deadline in every frame until it ends.
    #[test]
    fn an_opening_frame_out_past_the_deadline_holds_up_one_frame_after_its_handler() {
        let files = GuestFiles::write("opening_once", 1);
        let mut shell = Shell::new(View::open_file(&files.paths[0]).unwrap());
        let mut buffers = FrameBuffers::new();
        let rect = shell.calculate_view_rects()[0];
        let context = shell.build_frame_context(0, rect, false, 0);
        let mut timings = FrameTimings::default();
        let _held_job = shell.get_view_mut(0).dispatch_render(
            context,
            true,
            &SettingsState::default(),
            &mut timings,
        );
        shell.awaits_opening_frames = true;
        shell.set_render_deadline(Some(Duration::ZERO));
        buffers.draw(&mut shell);
        assert!(shell.workers.receive_job(true).is_none());
        shell.set_render_deadline(None);
        buffers.draw(&mut shell);
        assert!(shell.get_view(0).is_opening());
    }

    // Catches a startup measure that stops before the frame of a remote guest is drawn, because the View left Loading while its opening frame is still out, and one that never stops for a guest whose frame has no elements.
    #[test]
    fn a_remote_guest_counts_as_loading_until_its_opening_frame_is_adopted_even_with_no_elements() {
        let files = GuestFiles::write("remote_opening", 1);
        let bind = "127.0.0.1:0".parse().unwrap();
        let server = nakd::Server::bind(
            &files.directory,
            bind,
            nakd::MAX_ACTIVE_CONNECTIONS,
            nakd::IO_TIMEOUT,
        )
        .unwrap();
        let addr = server.read_local_addr().unwrap();
        thread::spawn(move || server.serve());
        let mut shell =
            Shell::open_remote(RemoteAddress::parse(&format!("nak://{addr}/0")).unwrap());
        let give_up = Instant::now() + LOAD_WAIT;
        while !shell.apply_loads(1280, 800) {
            assert!(Instant::now() < give_up);
            thread::sleep(ANIMATION_WAIT);
        }
        assert!(shell.has_loading_view());
        FrameBuffers::new().draw(&mut shell);
        assert!(!shell.has_loading_view());
        assert_eq!(shell.get_view(0).count_elements(), 0);
    }

    // Catches a deadline taken from a frame that adopted no job, which hands a guest with a heavy solve the long deadline of the cheap frame between its adoptions so that it runs every second frame, a rest of the frame that leaves out the time of the GPU, a rest that fits the period with a deadline short of the end of the period, and a rest that leaves the guest less than the floor before the next refresh or runs past a whole period with a deadline that ends before a refresh the guest can reach.
    #[test]
    fn the_deadline_comes_from_the_last_frame_that_adopted_a_job_and_ends_at_the_first_refresh_past_the_floor()
     {
        let files = GuestFiles::write("deadline_rule", 1);
        let mut shell = Shell::new(View::open_file(&files.paths[0]).unwrap());
        let mut buffers = FrameBuffers::new();
        shell.render_opening_frame(1280, 800);
        shell.set_render_deadline(Some(MIN_RENDER_DEADLINE));
        let mut finish_frame =
            |shell: &mut Shell, adopts: bool, frame_us: f64, gpu_us: f64, period_us: u64| {
                if adopts {
                    shell.get_view_mut(0).input.pending_click = Some(0);
                    buffers.draw_past_deadline(shell);
                    assert!(wait_for_arrivals(shell));
                }
                buffers.draw(shell);
                shell.deadline_wait_us = 0.0;
                let refresh_period = Duration::from_micros(period_us);
                shell.update_render_deadline(frame_us, gpu_us, refresh_period);
                shell.render_deadline
            };
        let micros = |us| Some(Duration::from_micros(us));
        let with_gpu_time = finish_frame(&mut shell, true, 1_000.0, 2_000.0, 16_667);
        assert_eq!(with_gpu_time, micros(16_667 - 3_000 - 1_000));
        let adopted = finish_frame(&mut shell, true, 1_000.0, 0.0, 16_667);
        assert_eq!(adopted, micros(16_667 - 1_000 - 1_000));
        assert_eq!(finish_frame(&mut shell, false, 100.0, 0.0, 16_667), adopted);
        let next_refresh = finish_frame(&mut shell, true, 5_000.0, 0.0, 6_944);
        assert_eq!(next_refresh, micros(2 * 6_944 - 5_000 - 1_000));
        let past_period = finish_frame(&mut shell, true, 20_000.0, 0.0, 6_944);
        assert_eq!(past_period, micros(4 * 6_944 - 20_000 - 1_000));
    }

    // Catches a rest of the frame that keeps the time the frame waited for jobs, so a frame that waited to its deadline hands the next frame a deadline shortened by that wait.
    #[test]
    fn a_frame_that_waits_to_its_deadline_leaves_the_wait_out_of_the_next_deadline() {
        let files = GuestFiles::write("deadline_wait", 2);
        let mut shell = open_two_guests(&files);
        let mut buffers = FrameBuffers::new();
        buffers.draw(&mut shell);
        shell.get_view_mut(0).input.pending_click = Some(0);
        buffers.draw_past_deadline(&mut shell);
        assert!(wait_for_arrivals(&mut shell));
        let rect = shell.calculate_view_rects()[1];
        let context = shell.build_frame_context(1, rect, false, 0);
        let mut timings = FrameTimings::default();
        let _held_job = shell.get_view_mut(1).dispatch_render(
            context,
            true,
            &SettingsState::default(),
            &mut timings,
        );
        shell.awaits_opening_frames = true;
        let [waited, frame, period] = [5_000, 6_000, 16_667].map(Duration::from_micros);
        shell.set_render_deadline(Some(waited));
        buffers.draw(&mut shell);
        shell.update_render_deadline(frame.as_secs_f64() * 1e6, 0.0, period);
        let whole_frame_deadline = period - frame - RENDER_DEADLINE_MARGIN;
        assert!(shell.render_deadline > Some(whole_frame_deadline));
    }

    // Catches a capture hint that the tab strip makes no room for, which pushes the window buttons past the right edge once the pills fill the bar.
    #[test]
    fn the_capture_hint_takes_its_room_from_the_tab_pills() {
        let files = GuestFiles::write("capture_hint", 1);
        let mut shell = open_workspace_guest(&files, "keys");
        for _ in 0..7 {
            shell.apply_shell_action(NEW_TAB, 1280, 800);
        }
        shell.apply_shell_action(id_idx(TAB_ID_NAME, 0), 1280, 800);
        let mut buffers = FrameBuffers::new();
        buffers.draw(&mut shell);
        let pill = id_idx(TAB_ID_NAME, 0);
        let pill_w = find_shell_rect(&shell, pill).unwrap().w;
        click_at(&mut shell, &mut buffers, 640, 400);
        assert!(shell.get_capture().is_some());
        assert!(find_shell_rect(&shell, pill).unwrap().w < pill_w);
        let close = find_shell_rect(&shell, CLOSE).unwrap();
        assert!(close.x + close.w <= 1280 - i32::from(BAR_PADDING_X));
    }

    // Catches a split tab whose pill names only the active View, a title that runs past the label of the pill, and a green dot while one nak link of the tab has no key.
    #[test]
    fn a_split_tab_pill_lists_every_view_inside_its_label_with_the_dot_of_the_least_trusted_link() {
        let open_remote_guest = |link: &str| {
            let image = counted_loop_image(1);
            let instance = NakInstance::new(&verify_nak(&image).unwrap()).unwrap();
            let address = GuestAddress::Remote(RemoteAddress::parse(link).unwrap());
            View::new(address, image, instance, 0.0, None)
        };
        let find_pill = |shell: &Shell| {
            let pill = id_idx(TAB_ID_NAME, shell.tabs[0].serial);
            let elements = shell.shell_solver.elements();
            elements
                .iter()
                .position(|element| element.id == pill)
                .unwrap()
        };
        let key = "8f".repeat(32);
        let verified = format!("nak://127.0.0.1:65535/verified_guest_with_a_long_name.nak#{key}");
        let unverified = "nak://127.0.0.1:65535/unverified_guest_with_a_long_name.nak";
        let mut shell = Shell::new(open_remote_guest(&verified));
        shell.render_opening_frame(1280, 800);
        shell.apply_shell_action(NEW_VIEW, 1280, 800);
        shell.load_into_view(1, Ok(open_remote_guest(unverified)), 1280, 800);
        let mut buffers = FrameBuffers::new();
        buffers.draw(&mut shell);
        let pill = find_pill(&shell);
        let elements = shell.shell_solver.elements();
        let title = shell.shell_solver.get_element_text(pill + 2);
        assert!(
            title.starts_with("(2) verified_") && title.ends_with(".."),
            "{title}"
        );
        let title_w = measure_text_width(&BakedAtlas, title, PILL_FONT_SIZE);
        assert!(title_w <= i32::from(elements[pill + 2].width), "{title_w}");
        assert_eq!(elements[pill + 1].bg_color, Theme::MOCHA.text_muted);

        let tab = shell.get_tab_mut();
        tab.views.truncate(1);
        tab.active_view = 0;
        buffers.draw(&mut shell);
        let pill = find_pill(&shell);
        let dot_color = shell.shell_solver.elements()[pill + 1].bg_color;
        assert_eq!(dot_color, Theme::MOCHA.success);
    }

    // Catches a nak load that opens no bar, a bar that stays past its deadline or after a click in its pane, a bar that closes under the pointer, and a Reload with the same key that opens the bar again.
    #[test]
    fn the_bar_of_a_nak_load_closes_at_its_deadline_or_on_a_click_in_its_pane_and_stays_under_the_pointer()
     {
        let t0 = Instant::now();
        let t1 = t0 + BAR_REVEAL_DURATION;
        let fetch_body = || FetchedBody {
            body: counted_loop_image(1),
            timings: LoadTimings {
                connect_us: 0.0,
                first_byte_us: 0.0,
                total_us: 0.0,
            },
        };
        let open_loaded_remote = || {
            let remote = RemoteAddress::parse("nak://127.0.0.1:1/bar.nak").unwrap();
            let (load_sender, _) = mpsc::channel();
            let mut view = View::open_remote(remote, &load_sender, &Arc::new(Mutex::new(None)));
            view.finish_load(Ok(fetch_body()));
            view
        };
        let mut buffers = FrameBuffers::new();
        let mut shell = Shell::new(open_loaded_remote());
        shell.render_opening_frame(1280, 800);
        buffers.draw(&mut shell);
        assert!(find_shell_rect(&shell, VIEW_BAR).is_some());
        assert!(!shell.advance_deadlines(t0));
        assert_eq!(shell.get_next_deadline(), Some(t1));
        assert!(shell.advance_deadlines(t1));
        buffers.draw(&mut shell);
        assert!(find_shell_rect(&shell, VIEW_BAR).is_none());

        shell.load_into_view(0, Ok(open_loaded_remote()), 1280, 800);
        shell.advance_deadlines(t1);
        click_at(&mut shell, &mut buffers, 640, 400);
        assert_eq!(shell.get_next_deadline(), None);
        buffers.draw(&mut shell);
        assert!(find_shell_rect(&shell, VIEW_BAR).is_none());

        shell.load_into_view(0, Ok(open_loaded_remote()), 1280, 800);
        shell.advance_deadlines(t1);
        shell.record_pointer(PhysicalPosition::new(640.0, 60.0));
        assert!(!shell.advance_deadlines(t1 + BAR_REVEAL_DURATION));
        buffers.draw(&mut shell);
        assert!(find_shell_rect(&shell, VIEW_BAR).is_some());

        shell.record_pointer(PhysicalPosition::new(640.0, 400.0));
        shell.reload_view(0, 1280, 800);
        shell.get_view_mut(0).finish_load(Ok(fetch_body()));
        shell.advance_deadlines(t1);
        assert_eq!(shell.get_next_deadline(), None);
    }

    #[test]
    fn dragging_the_scroll_thumb_scrolls_its_pane_a_press_below_it_centers_it_and_the_wheel_scrolls_over_it()
     {
        let mut buffers = FrameBuffers::new();
        let mut home = Shell::new(View::from_page(HostPage::Home));
        home.render_opening_frame(1280, 800);
        buffers.draw(&mut home);
        let home_rect = home.calculate_view_rects()[0];
        let home_hot = home
            .shell_solver
            .hit_test(home_rect.max_x - 2, home_rect.min_y + 200);
        assert_eq!(home.find_view_index(SCROLLBAR_ID_NAME, home_hot), None);

        let mut shell = open_licenses_panes(0);
        buffers.draw(&mut shell);
        shell.get_view_mut(0).scroll_by(-1_000_000);
        let range = shell.get_view(0).input.scroll_y;
        shell.get_view_mut(0).input.scroll_y = OFF_GRID_SCROLL_Y;
        buffers.draw(&mut shell);
        let rect = shell.calculate_view_rects()[0];
        let band_x = f64::from(rect.max_x - i32::from(SCROLLBAR_BAND_PX / 2));
        let thumb = shell.get_view(0).calculate_scroll_thumb().unwrap();
        let track = i32::from(rect.get_height()) - thumb.length;
        let grab_y = f64::from(rect.min_y + thumb.offset + thumb.length / 2);
        shell.record_pointer(PhysicalPosition::new(band_x, grab_y));
        buffers.draw(&mut shell);
        press_left(&mut shell);
        assert_eq!(shell.get_view(0).input.scroll_y, OFF_GRID_SCROLL_Y);
        shell.record_pointer(PhysicalPosition::new(band_x - 1.0, grab_y));
        assert_eq!(shell.get_view(0).input.scroll_y, OFF_GRID_SCROLL_Y);
        let off_band_x = band_x - f64::from(THUMB_DRAG_PX);
        let dragged_y = grab_y + f64::from(THUMB_DRAG_PX);
        assert!(shell.record_pointer(PhysicalPosition::new(off_band_x, dragged_y)));
        assert_eq!(
            shell.get_view(0).input.scroll_y,
            OFF_GRID_SCROLL_Y + THUMB_DRAG_PX * range / track
        );
        buffers.draw(&mut shell);
        assert_eq!(shell.pointer_view, None);
        assert!(release_left(&mut shell));

        shell.get_view_mut(0).input.scroll_y = 0;
        buffers.draw(&mut shell);
        let press_y = rect.min_y + i32::from(rect.get_height()) / 2;
        shell.record_pointer(PhysicalPosition::new(band_x, f64::from(press_y)));
        buffers.draw(&mut shell);
        press_left(&mut shell);
        let centered = shell.get_view(0).calculate_scroll_thumb().unwrap();
        let center_y = rect.min_y + centered.offset + centered.length / 2;
        assert!(
            (center_y - press_y).abs() <= 1,
            "{center_y} against {press_y}"
        );
        assert!(release_left(&mut shell));

        let scroll_y = shell.get_view(0).input.scroll_y;
        assert!(shell.scroll(MouseScrollDelta::LineDelta(0.0, -1.0), Instant::now()));
        assert!(shell.get_view(0).input.scroll_y > scroll_y);
    }

    #[test]
    fn the_divider_wins_where_it_meets_a_scrollbar_and_each_scrollbar_scrolls_its_own_pane() {
        let mut buffers = FrameBuffers::new();
        let mut shell = open_licenses_panes(1);
        buffers.draw(&mut shell);
        let left = shell.calculate_view_rects()[0];
        assert_eq!(
            shell
                .shell_solver
                .hit_test(left.max_x - 2, left.min_y + 200),
            DIVIDER_X
        );

        let band_x = f64::from(left.max_x - i32::from(SCROLLBAR_BAND_PX) + 2);
        let thumb = shell.get_view(0).calculate_scroll_thumb().unwrap();
        let grab_y = left.min_y + thumb.offset + thumb.length / 2;
        shell.record_pointer(PhysicalPosition::new(band_x, f64::from(grab_y)));
        buffers.draw(&mut shell);
        press_left(&mut shell);
        shell.record_pointer(PhysicalPosition::new(
            band_x,
            f64::from(grab_y + THUMB_DRAG_PX),
        ));
        assert!(shell.get_view(0).input.scroll_y > 0);
        assert_eq!(shell.get_view(1).input.scroll_y, 0);
    }

    #[test]
    fn a_running_drag_leaves_the_divider_and_the_scroll_thumbs_it_crosses_at_rest() {
        let read_divider_color = |shell: &Shell| {
            let elements = shell.shell_solver.elements();
            let band = elements
                .iter()
                .position(|element| element.id == DIVIDER_X)
                .unwrap();
            elements[band + 1].bg_color
        };
        let read_thumb_width = |shell: &Shell, index: usize| {
            let band_id = id_idx(SCROLLBAR_ID_NAME, index as u32);
            let elements = shell.shell_solver.elements();
            let band = elements
                .iter()
                .position(|element| element.id == band_id)
                .unwrap();
            elements[band + 2].width
        };
        let mut buffers = FrameBuffers::new();
        let mut shell = open_licenses_panes(1);
        buffers.draw(&mut shell);
        let left = shell.calculate_view_rects()[0];
        let thumb = shell.get_view(0).calculate_scroll_thumb().unwrap();
        let grab_y = f64::from(left.min_y + thumb.offset + thumb.length / 2);
        shell.record_pointer(PhysicalPosition::new(f64::from(left.max_x - 10), grab_y));
        buffers.draw(&mut shell);
        press_left(&mut shell);
        shell.record_pointer(PhysicalPosition::new(f64::from(left.max_x - 2), grab_y));
        buffers.draw(&mut shell);
        buffers.draw(&mut shell);
        assert_eq!(shell.shell_hot_id, DIVIDER_X);
        assert_eq!(read_divider_color(&shell), Theme::MOCHA.border);
        assert_eq!(read_thumb_width(&shell, 0), SCROLLBAR_HOT_THUMB_PX);
        assert!(release_left(&mut shell));

        shell.record_pointer(PhysicalPosition::new(f64::from(left.max_x), grab_y));
        buffers.draw(&mut shell);
        press_left(&mut shell);
        shell.record_pointer(PhysicalPosition::new(DIVIDER_PAST_EDGE_X, grab_y));
        buffers.draw(&mut shell);
        buffers.draw(&mut shell);
        let hot_view = shell.find_view_index(SCROLLBAR_ID_NAME, shell.shell_hot_id);
        assert_eq!(hot_view, Some(1));
        assert_eq!(read_thumb_width(&shell, 1), SCROLLBAR_THUMB_PX);
    }

    // Catches a cross that loses the hit test to a band, a cross that highlights one line, a drag that moves one cut, and a clamped axis that stops the other.
    #[test]
    fn the_cross_where_the_dividers_meet_moves_both_cuts() {
        let read_line_colors = |shell: &Shell| {
            let elements = shell.shell_solver.elements();
            [DIVIDER_X, DIVIDER_Y].map(|band_id| {
                let band = elements
                    .iter()
                    .position(|element| element.id == band_id)
                    .unwrap();
                elements[band + 1].bg_color
            })
        };
        let read_cut = |shell: &Shell| {
            let pane = shell.get_tab().calculate_pane_rects(shell.body_rect)[0];
            [pane.max_x, pane.max_y]
        };
        let move_pointer = |shell: &mut Shell, buffers: &mut FrameBuffers, [x, y]: [i32; 2]| {
            shell.record_pointer(PhysicalPosition::new(f64::from(x), f64::from(y)));
            buffers.draw(shell);
            buffers.draw(shell);
        };
        let mut buffers = FrameBuffers::new();
        let mut shell = open_licenses_panes(3);
        buffers.draw(&mut shell);
        let [cut_x, cut_y] = read_cut(&shell);
        let hit = |shell: &Shell, x, y| shell.shell_solver.hit_test(x, y);
        assert_eq!(hit(&shell, cut_x, cut_y), DIVIDER_CROSS);
        assert_eq!(hit(&shell, cut_x, cut_y + 40), DIVIDER_X);
        assert_eq!(hit(&shell, cut_x + 40, cut_y), DIVIDER_Y);

        move_pointer(&mut shell, &mut buffers, [cut_x, cut_y]);
        assert_eq!(shell.pick_cursor_icon(false), CursorIcon::Move);
        assert_eq!(read_line_colors(&shell), [Theme::MOCHA.primary; 2]);

        press_left(&mut shell);
        let pointer = [cut_x + 100, cut_y + 50];
        shell.record_pointer(PhysicalPosition::new(
            f64::from(pointer[0]),
            f64::from(pointer[1]),
        ));
        assert_eq!(read_cut(&shell), pointer);
        let body = shell.body_rect;
        shell.record_pointer(PhysicalPosition::new(
            f64::from(body.max_x),
            f64::from(cut_y + 60),
        ));
        let [clamped_x, moved_y] = read_cut(&shell);
        assert!(clamped_x < body.max_x, "{clamped_x}");
        assert_eq!(moved_y, cut_y + 60);
        assert!(release_left(&mut shell));

        let inside_last_pane = [(clamped_x + body.max_x) / 2, moved_y + 100];
        move_pointer(&mut shell, &mut buffers, inside_last_pane);
        assert_eq!(read_line_colors(&shell), [Theme::MOCHA.border; 2]);
    }

    // Catches a held resize key that walks the divider at the 30 Hz of the OS repeat, a filter that drops a quick second press, a letter key that steps against its arrow, and an Alt+Shift+0 or a double click on the band that leaves the cut where the keys moved it.
    #[test]
    fn a_held_resize_key_steps_once_per_120_ms_every_press_steps_and_a_reset_centers_the_cut() {
        let start = Instant::now();
        let apply_keys = |shell: &mut Shell, keys: &[(KeyCode, bool, u64)]| -> Vec<Option<bool>> {
            keys.iter()
                .map(|&(code, is_repeat, ms)| {
                    let now = start + Duration::from_millis(ms);
                    shell.apply_divider_key(PhysicalKey::Code(code), is_repeat, now)
                })
                .collect()
        };
        let read_cut =
            |shell: &Shell| shell.get_tab().calculate_pane_rects(shell.body_rect)[0].max_x;
        let mut buffers = FrameBuffers::new();
        let mut shell = open_licenses_panes(1);
        buffers.draw(&mut shell);
        let centered = read_cut(&shell);
        shell.modifiers = ModifiersState::ALT | ModifiersState::SHIFT;

        let moved = apply_keys(
            &mut shell,
            &[
                (KeyCode::ArrowRight, false, 0),
                (KeyCode::KeyD, false, 10),
                (KeyCode::KeyD, true, 40),
                (KeyCode::KeyD, true, 70),
                (KeyCode::KeyD, true, 100),
                (KeyCode::KeyD, true, 210),
                (KeyCode::KeyD, true, 240),
            ],
        );
        assert_eq!(
            moved,
            [true, true, false, false, false, true, false].map(Some)
        );
        let stepped = read_cut(&shell);
        assert!(stepped > centered);
        apply_keys(&mut shell, &[(KeyCode::KeyA, false, 300)]);
        assert!((centered..stepped).contains(&read_cut(&shell)));
        assert_eq!(
            apply_keys(&mut shell, &[(KeyCode::Digit0, false, 400)]),
            [Some(true)]
        );
        assert_eq!(read_cut(&shell), centered);

        apply_keys(&mut shell, &[(KeyCode::ArrowRight, false, 500)]);
        shell.modifiers = ModifiersState::empty();
        buffers.draw(&mut shell);
        shell.record_pointer(PhysicalPosition::new(f64::from(read_cut(&shell)), 400.0));
        for _ in 0..2 {
            press_left(&mut shell);
            release_left(&mut shell);
        }
        assert_eq!(read_cut(&shell), centered);
    }

    struct GuestFiles {
        directory: PathBuf,
        paths: Vec<PathBuf>,
    }

    impl GuestFiles {
        fn write(test_name: &str, count: usize) -> Self {
            let directory = env::temp_dir().join(format!("nak-drop-{}-{test_name}", process::id()));
            fs::create_dir_all(&directory).unwrap();
            let paths = (0..count)
                .map(|index| {
                    let path = directory.join(format!("{index}.nak"));
                    fs::write(&path, counted_loop_image(1)).unwrap();
                    path
                })
                .collect();
            Self { directory, paths }
        }

        fn get_address(&self, index: usize) -> &str {
            self.paths[index].to_str().unwrap()
        }
    }

    impl Drop for GuestFiles {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.directory);
        }
    }

    struct FrameBuffers {
        primitives: Vec<GpuPrimitive>,
        atlas: Vec<u8>,
    }

    impl FrameBuffers {
        fn new() -> Self {
            let ring_primitives = RING_SLOT_BYTES / size_of::<GpuPrimitive>();
            Self {
                primitives: vec![GpuPrimitive::default(); ring_primitives],
                atlas: vec![0u8; 4096],
            }
        }

        fn draw(&mut self, shell: &mut Shell) -> ShellFrame {
            let mut slot = FrameSlot {
                primitives: &mut self.primitives,
                atlas_dynamic: &mut self.atlas,
                atlas_dynamic_base: PIXELS.len().next_multiple_of(4) as u32,
                viewport_w: 1280,
                viewport_h: 800,
            };
            shell.render_frame(&mut slot)
        }

        fn draw_past_deadline(&mut self, shell: &mut Shell) -> ShellFrame {
            shell.workers.expire_next_deadline();
            self.draw(shell)
        }

        fn draw_and_detect_render(&mut self, shell: &mut Shell) -> bool {
            shell.devtools.timings.guest_fuel.instructions = 0;
            self.draw(shell);
            shell.devtools.timings.guest_fuel.instructions > 0
        }
    }

    #[derive(Debug, Default, PartialEq)]
    struct ShownInput {
        input_flags: u32,
        buttons: u32,
    }

    impl ShownInput {
        fn new_captured(buttons: u32) -> Self {
            Self {
                input_flags: FRAME_INPUT_HAS_CAPTURE,
                buttons,
            }
        }
    }

    fn open_guest_beside_home(files: &GuestFiles) -> Shell {
        let mut shell = Shell::new(View::open_file(&files.paths[0]).unwrap());
        shell.apply_shell_action(NEW_VIEW, 1280, 800);
        shell
    }

    fn open_two_guests(files: &GuestFiles) -> Shell {
        let mut shell = Shell::new(View::open_file(&files.paths[0]).unwrap());
        shell.render_opening_frame(1280, 800);
        shell.apply_shell_action(NEW_VIEW, 1280, 800);
        shell.load_into_view(1, View::open_file(&files.paths[1]), 1280, 800);
        shell
    }

    fn open_licenses_panes(added_views: usize) -> Shell {
        let mut shell = Shell::new(View::from_page(HostPage::Licenses));
        shell.render_opening_frame(1280, 800);
        for _ in 0..added_views {
            shell.apply_shell_action(NEW_VIEW, 1280, 800);
        }
        for index in 0..shell.get_tab().views.len() {
            let licenses = View::from_page(HostPage::Licenses);
            shell.load_into_view(index, Ok(licenses), 1280, 800);
        }
        shell.close_address_edit();
        shell
    }

    fn open_scrolled_licenses(buffers: &mut FrameBuffers) -> Shell {
        let mut shell = open_licenses_panes(0);
        buffers.draw(&mut shell);
        shell.record_pointer(PhysicalPosition::new(640.0, 400.0));
        buffers.draw(&mut shell);
        shell
    }

    fn step_glide_frame(
        shell: &mut Shell,
        buffers: &mut FrameBuffers,
        at: &mut Instant,
        frame: Duration,
    ) {
        *at += frame;
        shell.step_scroll_glides(*at);
        buffers.draw(shell);
    }

    fn glide_to_rest(shell: &mut Shell, buffers: &mut FrameBuffers, at: &mut Instant) {
        let mut frames = 0;
        while shell.has_active_glide() {
            assert!(frames < 100, "the glide never stops");
            frames += 1;
            step_glide_frame(shell, buffers, at, GLIDE_FRAME);
        }
    }

    fn drop_files(shell: &mut Shell, mouse_x: f64, mouse_y: f64, paths: &[PathBuf]) {
        shell.record_pointer(PhysicalPosition::new(mouse_x, mouse_y));
        for path in paths {
            shell.open_dropped_file(path, 1280, 800);
        }
    }

    fn collect_addresses(shell: &Shell) -> Vec<String> {
        shell
            .get_tab()
            .views
            .iter()
            .map(|view| view.get_address().into_owned())
            .collect()
    }

    fn open_workspace_guest(files: &GuestFiles, name: &str) -> Shell {
        build_guests();
        let packed = nak_pack::pack(&read_guest_elf(name), &TEST_KEY).unwrap();
        fs::write(&files.paths[0], packed.image).unwrap();
        let mut shell = Shell::new(View::open_file(&files.paths[0]).unwrap());
        shell.render_opening_frame(1280, 800);
        shell
    }

    fn open_timed_redraw_guest(
        files: &GuestFiles,
        output_flags: u32,
        buffers: &mut FrameBuffers,
    ) -> Shell {
        let image = build_timed_redraw_image(output_flags, REDRAW_AT_US);
        fs::write(&files.paths[0], image).unwrap();
        let mut shell = Shell::new(View::open_file(&files.paths[0]).unwrap());
        shell.started = Instant::now() + CLOCK_MARGIN;
        shell.render_opening_frame(1280, 800);
        buffers.draw(&mut shell);
        shell
    }

    fn open_captured_keys(files: &GuestFiles, buffers: &mut FrameBuffers) -> Shell {
        let mut shell = open_workspace_guest(files, "keys");
        shell.apply_shell_action(NEW_TAB, 1280, 800);
        let first_tab = id_idx(TAB_ID_NAME, shell.tabs[0].serial);
        shell.apply_shell_action(first_tab, 1280, 800);
        shell.apply_shell_action(NEW_VIEW, 1280, 800);
        buffers.draw(&mut shell);
        click_at(&mut shell, buffers, 320, 400);
        apply_key(&mut shell, KeyCode::KeyW, true);
        buffers.draw(&mut shell);
        assert_eq!(
            read_shown_input(shell.get_view(0)),
            ShownInput::new_captured(FRAME_BUTTON_FORWARD)
        );
        shell
    }

    fn click_at(shell: &mut Shell, buffers: &mut FrameBuffers, x: i32, y: i32) {
        shell.record_pointer(PhysicalPosition::new(f64::from(x), f64::from(y)));
        buffers.draw(shell);
        press_left(shell);
        buffers.draw(shell);
        release_left(shell);
    }

    fn wait_for_arrivals(shell: &mut Shell) -> bool {
        while shell.workers.has_jobs_in_flight() {
            if shell.apply_loads(1280, 800) {
                return true;
            }
            thread::yield_now();
        }
        false
    }

    fn find_point_a_scroll_moves_onto_another_element(view: &View) -> ([i32; 2], u64) {
        let solver = view.get_solver();
        let below_bar_y = solver.get_node_rect(0).y + i32::from(BAR_HEIGHT);
        (0..solver.elements().len())
            .map(|index| solver.get_node_rect(index))
            .map(|rect| [rect.x + rect.w / 2, rect.y + rect.h / 2])
            .filter(|&[_, y]| y >= below_bar_y)
            .find_map(|[x, y]| {
                let [here, below] = [y, y + HOVER_SCROLL_PX].map(|y| view.hit_test(x, y));
                (here != 0 && below != 0 && here != below).then_some(([x, y], below))
            })
            .expect("the showcase shows two elements with an id one scroll apart below its bar")
    }

    fn press_view_element(shell: &mut Shell, id: u64) {
        let view = shell.get_view(0);
        let rect = view.get_solver().get_node_rect(find_view_element(view, id));
        let [x, y] = [rect.x + rect.w / 2, rect.y + rect.h / 2];
        assert_eq!(view.hit_test(x, y), id);
        shell.record_pointer(PhysicalPosition::new(f64::from(x), f64::from(y)));
        press_left(shell);
        release_left(shell);
    }

    fn press_left(shell: &mut Shell) {
        shell.apply_mouse_button(MouseButton::Left, true, Instant::now(), 1280, 800);
    }

    fn release_left(shell: &mut Shell) -> bool {
        shell.apply_mouse_button(MouseButton::Left, false, Instant::now(), 1280, 800)
    }

    fn click_view_element(shell: &mut Shell, buffers: &mut FrameBuffers, id: u64) {
        let view = shell.get_view(0);
        let rect = view.get_solver().get_node_rect(find_view_element(view, id));
        let [x, y] = [rect.x + rect.w / 2, rect.y + rect.h / 2];
        assert_eq!(view.hit_test(x, y), id);
        click_at(shell, buffers, x, y);
    }

    fn apply_key(shell: &mut Shell, code: KeyCode, is_pressed: bool) -> bool {
        shell.apply_captured_key(PhysicalKey::Code(code), is_pressed, false)
    }

    fn assert_keys_released(shell: &mut Shell, buffers: &mut FrameBuffers) {
        buffers.draw(shell);
        assert!(shell.get_capture().is_none());
        assert_eq!(read_shown_input(shell.get_view(0)), ShownInput::default());
    }

    fn read_frame_clicked_id(shell: &Shell) -> u64 {
        shell.get_view(0).read_guest_frame_context().clicked_id
    }

    fn read_field_edit(shell: &Shell) -> &TextEdit {
        &shell.get_view(0).input.field_edit.as_ref().unwrap().edit
    }

    fn read_view_text(shell: &Shell, id: u64) -> &str {
        let view = shell.get_view(0);
        view.get_solver()
            .get_element_text(find_view_element(view, id))
    }

    fn read_frame_motion(shell: &Shell) -> [i16; 2] {
        let context = shell.get_view(0).read_guest_frame_context();
        [context.mouse_x, context.mouse_y]
    }

    fn read_shown_input(view: &View) -> ShownInput {
        let solver = view.get_solver();
        let element_index = find_view_element(view, INPUT_LINE);
        let selection = TextSelection {
            anchor: TextPos {
                element_index,
                byte_offset: 0,
            },
            focus: TextPos {
                element_index,
                byte_offset: usize::MAX,
            },
            element_count: solver.elements().len(),
        };
        let text = solver.collect_selected_text(selection).unwrap();
        let (input_flags, buttons) = text
            .strip_prefix("input_flags 0x")
            .and_then(|rest| rest.split_once(" buttons 0x"))
            .unwrap();
        ShownInput {
            input_flags: u32::from_str_radix(input_flags, 16).unwrap(),
            buttons: u32::from_str_radix(buttons, 16).unwrap(),
        }
    }

    fn find_view_element(view: &View, id: u64) -> usize {
        view.get_solver()
            .elements()
            .iter()
            .position(|element| element.id == id)
            .expect("the view shows the element")
    }

    fn read_progress_permille(view: &View) -> u16 {
        view.get_solver()
            .elements()
            .iter()
            .find(|element| (element.layout_flags & LAYOUT_WIDTH_PERMILLE) != 0)
            .expect("the showcase shows its progress bar")
            .width
    }

    fn find_settings_button(view: &View, action: SettingsAction) -> Option<u64> {
        (view.get_solver().elements().iter())
            .map(|element| element.id)
            .find(|&id| find_settings_action(id) == Some(action))
    }

    fn find_shell_rect(shell: &Shell, id: u64) -> Option<NodeRect> {
        let elements = shell.shell_solver.elements();
        let index = elements.iter().position(|element| element.id == id)?;
        Some(shell.shell_solver.get_node_rect(index))
    }
}
