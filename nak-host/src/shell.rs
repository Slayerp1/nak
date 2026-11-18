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
mod tests;
