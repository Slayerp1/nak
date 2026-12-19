#![forbid(unsafe_code)]

use std::mem;
use std::path::Path;
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;
use std::time::Instant;

use ash::vk;
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalPosition, PhysicalSize, Size};
use winit::event::{DeviceEvent, DeviceId, ElementState, KeyEvent, MouseButton, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow};
use winit::monitor::MonitorHandle;
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use winit::window::{CursorGrabMode, CursorIcon, Theme, Window, WindowId};

use crate::frame_log::FrameRecord;
use crate::layout::ClipRect;
use crate::os::desktop;
use crate::os::environment::read_environment;
use crate::os::pacer::{PACES_REDRAW, Pacer};
use crate::os::startup::{StartupTimer, print_to_parent_console};
use crate::renderer::{FrameOutcome, FrameStart, GPU_WAIT_TIMEOUT, Renderer, RendererError, VulkanBase};
use crate::scale::{MAX_SCALE_PERMILLE, MIN_SCALE_PERMILLE, to_device_px};
use crate::shell::{AppliedLoads, ImeFocus, Shell, VIEW_BAKE_BUDGET};
use crate::view::calculate_elapsed_us;
use nak_abi::frame::DEFAULT_SCALE_PERMILLE;

const INITIAL_SIZE: LogicalSize<u32> = LogicalSize::new(1280, 800);
const TRANSITION_FRAMES: u64 = 3;
const DEFAULT_PRESENT_MODE: vk::PresentModeKHR = vk::PresentModeKHR::MAILBOX;
const DEFAULT_REFRESH_PERIOD: Duration = Duration::from_nanos(16_666_667);
const MILLIHERTZ_PERIOD: Duration = Duration::from_secs(1000);
const ONE_HZ_IN_MILLIHERTZ: u32 = 1000;
const LARGEST_RESIZE_PAGE: PhysicalSize<u32> = PhysicalSize::new(1280, 800);
const SMALLEST_RESIZE_PAGE: PhysicalSize<u32> = PhysicalSize::new(800, 500);
const RESIZE_STEPS_PER_SWEEP: u32 = 60;
const RESIZE_INTERVAL: Duration = Duration::from_millis(16);
const RESIZE_SETTLE_TIME: Duration = Duration::from_secs(3);
const RESIZE_RUN_TIME: Duration = Duration::from_secs(20);
const RESIZE_ROUNDING_PX: u32 = 2;
const RESIZE_AWAIT_WAKE: Duration = Duration::from_millis(100);
// @PERF Every change of the title redraws the button of the taskbar in explorer.exe, about 0.9 ms of its CPU, so a guest
// with a counter in its title cost explorer 13 % of a core at 144 Hz
const TITLE_INTERVAL: Duration = Duration::from_millis(250);
const STALL_TIME: Duration = GPU_WAIT_TIMEOUT;
const MINIMIZED_POLL_INTERVAL: Duration = Duration::from_millis(250);
const AHEAD_GPU_WAIT: Duration = Duration::from_millis(16);
const UNLOCKED_ANSWER_LIMIT: Duration = Duration::from_millis(100);
const MAX_UNANSWERED_FRAMES: u32 = 2;
const QUARTER_DIVISOR: u32 = 4;

pub struct VulkanStartup {
    pub base: Result<VulkanBase, RendererError>,
    pub timer: StartupTimer,
}

#[rustfmt::skip]
pub struct App {
    shell                     : Shell,

    renderer                  : Option<Renderer>,
    window                    : Option<Arc<Window>>,
    worker                    : Option<JoinHandle<VulkanStartup>>,
    timer                     : StartupTimer,
    present_mode              : vk::PresentModeKHR,
    present_mode_is_automatic : bool,
    pacer                     : Pacer,

    is_x11                    : bool,
    is_minimized              : bool,
    is_cloaked                : bool,
    minimized_poll_at         : Option<Instant>,
    is_stalled                : bool,
    is_gpu_stalled            : bool,
    pending_redraw_since      : Option<Instant>,
    held_redraw               : HeldRedraw,
    failure                   : Option<String>,

    title                     : String,
    next_title                : String,
    title_set_at              : Option<Instant>,
    taskbar_app_id            : Option<String>,

    cursor                    : CursorIcon,
    is_pointer_locked         : bool,
    ime_focus                 : Option<ImeFocus>,
    ime_caret                 : Option<ClipRect>,
    waiting_input             : Option<WaitingInput>,

    fixed_scale_permille      : Option<u16>,
    resize_run                : Option<ResizeRun>,
    resize_frame_size         : Option<PhysicalSize<u32>>,
    size_move_hold            : SizeMoveHold,
    resizes                   : u64,

    measure_startup           : bool,
    measure_resize            : bool,
    frames_presented          : u64,
}

impl App {
    pub fn new(
        shell: Shell,
        worker: JoinHandle<VulkanStartup>,
        timer: StartupTimer,
        present_mode: Option<vk::PresentModeKHR>,
        measure_startup: bool,
        measure_resize: bool,
        fixed_scale_permille: Option<u16>,
    ) -> Self {
        let mut title = String::new();
        shell.write_window_title(&mut title);
        let pacer = Pacer::new(shell.clone_wake());
        Self {
            shell,
            renderer: None,
            window: None,
            worker: Some(worker),
            timer,
            present_mode: present_mode.unwrap_or(DEFAULT_PRESENT_MODE),
            present_mode_is_automatic: present_mode.is_none(),
            pacer,
            is_x11: false,
            is_minimized: false,
            is_cloaked: false,
            minimized_poll_at: None,
            is_stalled: false,
            is_gpu_stalled: false,
            pending_redraw_since: None,
            held_redraw: HeldRedraw::default(),
            failure: None,
            title,
            next_title: String::new(),
            title_set_at: None,
            taskbar_app_id: None,
            cursor: CursorIcon::Default,
            is_pointer_locked: false,
            ime_focus: None,
            ime_caret: None,
            waiting_input: None,
            fixed_scale_permille,
            resize_run: None,
            resize_frame_size: None,
            size_move_hold: SizeMoveHold::default(),
            resizes: 0,
            measure_startup,
            measure_resize,
            frames_presented: 0,
        }
    }

    pub fn take_failure(&mut self) -> Option<String> {
        self.failure.take()
    }

    pub fn take_frame_log(&mut self) -> Option<Vec<FrameRecord>> {
        self.shell.take_frame_log()
    }
}

impl ApplicationHandler for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        let Some(worker) = self.worker.take() else {
            return;
        };
        if let Err(message) = self.start(event_loop, worker) {
            self.fail(event_loop, message);
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _window_id: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested => {
                self.shell.commit_search_draft();
                event_loop.exit();
            }
            WindowEvent::Resized(size) => {
                if let Some(run) = &mut self.resize_run {
                    run.record_resized(size);
                }
                let is_minimized = size.width == 0 || size.height == 0;
                if is_minimized {
                    self.minimized_poll_at = None;
                    self.set_window_state(true, self.is_stalled);
                } else if self.minimized_poll_at.is_none() {
                    self.set_window_state(false, self.is_stalled);
                } else {
                    self.update_minimized_property(Instant::now(), false);
                }
                self.apply_resize(event_loop);
            }
            WindowEvent::RedrawRequested => {
                let now = Instant::now();
                let is_early = self.held_redraw.record_answer(now);
                if is_early && self.can_start_ahead() && !self.is_unlocked() {
                    self.pending_redraw_since.get_or_insert(now);
                } else {
                    self.pending_redraw_since = None;
                    let size = self.window_size();
                    if !self.update_minimized_property(now, false) && self.take_paint(size) {
                        self.draw(event_loop, FrameKind::Redraw);
                    }
                }
            }
            WindowEvent::ThemeChanged(theme) => self.apply_environment(theme == Theme::Dark),
            WindowEvent::ScaleFactorChanged {
                scale_factor,
                mut inner_size_writer,
            } => {
                // winit gives the window the size its old logical size takes at the new scale, so a fixed scale asks for
                // the size the window still has in this handler
                if self.fixed_scale_permille.is_some()
                    && let Some(window) = &self.window
                {
                    let _ = inner_size_writer.request_inner_size(window.inner_size());
                }
                self.apply_scale_factor(scale_factor);
            }
            WindowEvent::CursorMoved { position, .. } => {
                let arrived = Instant::now();
                if self.shell.apply_pointer_move(position) {
                    self.request_input_frame("move", arrived);
                }
            }
            // CursorLeft leaves a drag running, because Windows keeps the capture while the button is down and sends
            // CursorLeft as soon as the pointer crosses the client edge
            WindowEvent::CursorLeft { .. } => {
                if self.shell.record_pointer_left() {
                    self.request_redraw();
                }
            }
            WindowEvent::MouseInput { state, button, .. } => self.apply_mouse_button(button, state),
            WindowEvent::Focused(false) => {
                if self.shell.apply_focus_loss() {
                    self.request_redraw();
                }
                self.update_minimized_property(Instant::now(), false);
            }
            // The rules of a due check run on focus only, since the pointer that enters the window reads the settings too
            WindowEvent::Focused(true) => {
                if self.minimized_poll_at.is_some() {
                    self.update_minimized_property(Instant::now(), true);
                }
                let has_new_settings = self.shell.refresh_settings();
                if self.shell.check_updates_if_due() || has_new_settings {
                    self.request_redraw();
                }
            }
            WindowEvent::CursorEntered { .. } => {
                if self.shell.refresh_settings() {
                    self.request_redraw();
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let arrived = Instant::now();
                if self.shell.scroll(delta, arrived) {
                    self.request_input_frame("wheel", arrived);
                }
            }
            WindowEvent::ModifiersChanged(modifiers) => {
                self.shell.record_modifiers(modifiers.state());
            }
            WindowEvent::KeyboardInput { event, .. } => self.apply_key(&event),
            WindowEvent::Ime(ime) => {
                if self.shell.apply_ime(&ime) {
                    self.request_input_redraw();
                }
            }
            WindowEvent::DroppedFile(path) => self.open_dropped_file(&path),
            WindowEvent::ActivationTokenDone { token, .. } => {
                if self.shell.open_pending_external(Some(&token.into_raw())) {
                    self.request_redraw();
                }
            }
            _ => {}
        }
        self.request_external_open();
    }

    fn device_event(&mut self, _event_loop: &ActiveEventLoop, _device_id: DeviceId, event: DeviceEvent) {
        let DeviceEvent::MouseMotion {
            delta: (delta_x, delta_y),
        } = event
        else {
            return;
        };
        let arrived = Instant::now();
        if self.shell.record_mouse_motion(delta_x, delta_y) {
            self.request_input_frame("move", arrived);
        }
    }

    // The tick of the vblank clock arrives here too.
    // @WORKAROUND winit 0.30.13 does not send about_to_wait while Windows runs the modal loop of a move or a resize of
    // the window, so the redraw that waits for the tick goes from here.
    // Remove once winit sends it there.
    // Breaks if winit holds user events back in that loop too, which stops every animation during a move or a resize
    fn user_event(&mut self, _event_loop: &ActiveEventLoop, _event: ()) {
        let Some(size) = self.window_size() else {
            return;
        };
        let has_shown_change = self.shell.receive_worker_replies();
        match self.shell.apply_loads(size.width, size.height) {
            AppliedLoads::Change => self.request_immediate_redraw(),
            _ if has_shown_change => self.request_arrival_redraw(),
            AppliedLoads::CallAnswers => self.request_redraw(),
            AppliedLoads::Unchanged => {}
        }
        let now = Instant::now();
        self.release_paced_redraw(now);
        self.release_size_move_redraw(now);
    }

    // Windows repeats only the key pressed last, so a held Esc is timed by the event loop
    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        let now = Instant::now();
        self.apply_os_changes();
        let stall_wake = self.detect_stall(now);
        let minimized_wake = self.poll_minimized_property(now);
        if self.shell.advance_deadlines(now) {
            self.request_arrival_redraw();
        }
        self.release_paced_redraw(now);
        self.release_size_move_redraw(now);
        let held_wake = self.draw_held_redraw(event_loop, now);
        let pacer_wake = self.pacer.find_wake_time();
        let resize_wake = self.advance_resize_run(event_loop, now);
        let title_wake = self.update_title(now);
        self.update_taskbar_app();
        let resource_wake = self.free_due_resources(event_loop, now);
        self.update_pointer_lock();
        self.update_ime();
        let deadline = self
            .shell
            .find_next_deadline()
            .into_iter()
            .chain(resize_wake)
            .chain(title_wake)
            .chain(stall_wake)
            .chain(minimized_wake)
            .chain(held_wake)
            .chain(pacer_wake)
            .chain(resource_wake)
            .min();
        // @WORKAROUND winit 0.30.13 on Windows waits for the next message after this handler even when the handler asked to
        // exit, so a window that ends its run here stays open until the pointer moves. Remove once that wait checks for
        // the exit first
        event_loop.set_control_flow(if event_loop.exiting() {
            ControlFlow::Poll
        } else {
            deadline.map_or(ControlFlow::Wait, ControlFlow::WaitUntil)
        });
    }
}

impl Drop for App {
    fn drop(&mut self) {
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        // @INVARIANT The window leaves the screen before its swapchain, which would show the background of its picture
        // window for a frame
        if self.window.is_some() {
            self.set_cloaked(true);
            desktop::wait_for_composition();
        }
    }
}

impl App {
    fn start(&mut self, event_loop: &ActiveEventLoop, worker: JoinHandle<VulkanStartup>) -> Result<(), String> {
        let window = self.create_window(event_loop);
        if let Ok(window) = &window {
            let size = window.inner_size();
            let scale_permille = self
                .fixed_scale_permille
                .unwrap_or_else(|| calculate_scale_permille(window.scale_factor()).unwrap_or(DEFAULT_SCALE_PERMILLE));
            self.shell.set_scale(scale_permille);
            let is_dark = window.theme() == Some(Theme::Dark);
            self.shell.start_environment(read_environment(is_dark));
            if let Ok(handle) = window.window_handle() {
                let raw = handle.as_raw();
                self.is_x11 = matches!(raw, RawWindowHandle::Xlib(_) | RawWindowHandle::Xcb(_));
                desktop::watch_window_messages(raw);
            }
            // @SECURITY The queries of the opening frame to the system take the budget of every frame, so a local file that
            // names many fonts defers them to later frames
            self.shell.set_view_bake_budget(Some(VIEW_BAKE_BUDGET));
            self.shell.render_opening_frame(size.width, size.height);
            self.timer.mark("guest_first_frame");
            self.shell.bake_opening_glyphs(size.width, size.height);
            self.timer.mark("opening_glyphs");
            // A large local file reaches its viewer in the second frame and renders on a worker, so the first awaited job
            // gets a whole refresh
            let refresh_period = read_refresh_period(window.current_monitor().as_ref());
            self.shell.set_render_deadlines(Some(refresh_period));

            self.window = Some(Arc::clone(window));
            self.update_taskbar_app();
            // @PERF DWM transitions stay off for the first show so the window appears without the 9 to 10 ms open fade,
            // and come back after TRANSITION_FRAMES so minimize and restore animate again
            self.set_transitions_disabled(true);
            // @INVARIANT On Windows the window shows cloaked and uncloaks at its first present that lands, since the DWM
            // shows a window that has not presented while visible in white for a frame, and a present made while hidden
            // does not count
            // @PERF The window shows before the join, so the show runs while the worker still starts Vulkan
            if desktop::CLOAKS_FIRST_SHOW {
                self.set_cloaked(true);
                window.set_visible(true);
            }
        }
        let startup = worker.join();
        let window = window?;
        let size = window.inner_size();
        self.shell.apply_loads(size.width, size.height);
        let startup = startup.map_err(|_| "the Vulkan worker panicked".to_owned())?;
        self.timer.merge(startup.timer);
        let base = startup.base.map_err(|error| error.to_string())?;
        self.shell.record_gpu(base.name_of_gpu(), base.driver_info());
        let summary_of_gpu = base.format_summary_of_gpu();
        let renderer = Renderer::attach_window(base, window, self.present_mode, &mut self.timer).map_err(|error| {
            RendererError::OnGpu {
                summary_of_gpu,
                error: Box::new(error),
            }
            .to_string()
        })?;
        self.timer.mark("swapchain_created");
        self.renderer = Some(renderer);

        self.draw(event_loop, FrameKind::Opening);
        if event_loop.exiting() {
            return Ok(());
        }
        if !desktop::CLOAKS_FIRST_SHOW
            && let Some(window) = &self.window
        {
            window.set_visible(true);
        }
        self.request_redraw();
        Ok(())
    }

    fn create_window(&mut self, event_loop: &ActiveEventLoop) -> Result<Arc<Window>, String> {
        let size: Size = match self.fixed_scale_permille {
            Some(scale_permille) => {
                let factor = f64::from(scale_permille) / f64::from(DEFAULT_SCALE_PERMILLE);
                INITIAL_SIZE.to_physical::<u32>(factor).into()
            }
            None => INITIAL_SIZE.into(),
        };
        let app_id = self.shell.find_taskbar_app().map(|app| app.id);
        let attributes = desktop::add_window_icons(
            Window::default_attributes()
                .with_title(&self.title)
                .with_inner_size(size)
                .with_visible(false),
            app_id.as_deref(),
        )?;
        let window = event_loop
            .create_window(attributes)
            .map_err(|error| format!("cannot create the window: {error}"))?;
        self.timer.mark("window_created");
        Ok(Arc::new(window))
    }

    // @INVARIANT No frame is drawn once the loop exits, because winit still delivers the redraw and resize events
    // queued before the exit
    fn draw(&mut self, event_loop: &ActiveEventLoop, kind: FrameKind) {
        if event_loop.exiting() {
            return;
        }
        if let Err(message) = self.render_frame(event_loop, kind) {
            self.fail(event_loop, message);
        }
    }

    fn apply_resize(&mut self, event_loop: &ActiveEventLoop) {
        self.resizes += 1;
        if let Some(renderer) = self.renderer.as_mut() {
            renderer.mark_resized();
        }
        if desktop::DRAWS_IN_RESIZE {
            self.draw(event_loop, FrameKind::Resize);
            // The size loop moves the border once this handler returns, so a wait after the present moves it once per refresh
            if desktop::is_in_size_move() && self.is_pacing() {
                self.pacer.wait_for_tick(Instant::now());
                self.size_move_hold.restart(Instant::now());
            }
        } else {
            self.request_redraw();
        }
    }

    fn render_frame(&mut self, event_loop: &ActiveEventLoop, kind: FrameKind) -> Result<(), String> {
        let frame_started = Instant::now();
        self.clear_size_move_hold();
        let is_on_tick = self.pacer.take_frame_on_tick();
        self.resize_frame_size = None;
        self.shell.advance_autoscroll(frame_started);
        self.shell.advance_scroll_glides(frame_started);
        // @PERF A window that stalled on the GPU only looks whether the GPU is free again, so a GPU that never frees an image
        // costs no second of the main thread per redraw on X11, where every request brings a RedrawRequested. A window that
        // stalled because the compositor sent no frame waits as long as any frame, since a look of 0 ns may find no image
        // free and leave the window with no frame and no request
        let wait_ns = if self.is_gpu_stalled {
            0
        } else if kind == FrameKind::Ahead {
            AHEAD_GPU_WAIT.as_nanos() as u64
        } else {
            GPU_WAIT_TIMEOUT.as_nanos() as u64
        };
        let is_wayland = self.is_wayland();
        let Some(renderer) = self.renderer.as_mut() else {
            return Ok(());
        };
        let mut slot = match renderer.start_frame(wait_ns).map_err(|error| error.to_string())? {
            FrameStart::Open(slot) => slot,
            FrameStart::NoSwapchain => return Ok(()),
            FrameStart::TimedOut => {
                self.record_gpu_timeout(kind);
                return Ok(());
            }
        };
        let input = self.waiting_input.take();
        let frame_size = PhysicalSize::new(slot.viewport_width, slot.viewport_height);
        let frame = self.shell.render_frame(&mut slot);
        if frame.exit_requested {
            event_loop.exit();
            return Ok(());
        }
        if frame.cursor != self.cursor
            && let Some(window) = &self.window
        {
            window.set_cursor(frame.cursor);
            self.cursor = frame.cursor;
        }
        let hold_us = if is_on_tick && kind == FrameKind::Redraw {
            let hold_started = Instant::now();
            self.pacer.hold_present();
            calculate_elapsed_us(hold_started)
        } else {
            0.0
        };
        let outcome = renderer
            .finish_frame(frame.primitive_count, wait_ns)
            .map_err(|error| error.to_string())?;
        if matches!(outcome, FrameOutcome::TimedOut) {
            self.record_gpu_timeout(kind);
            return Ok(());
        }
        let has_frame_request = renderer.take_frame_request();
        let input_to_present_us = input.map_or(0.0, |input| calculate_elapsed_us(input.arrived));
        let record_submit_us = renderer.record_submit_us();
        let wait_us = renderer.wait_us() + hold_us;
        let gpu_us = renderer.gpu_time_us();
        if frame.cycle_present_mode
            && let Some(window) = &self.window
        {
            // @WORKAROUND GNOME 48 does not offer wp_tearing_control_v1, so its surfaces lack IMMEDIATE. The MAILBOX
            // after FIFO is unlocked, and the next press paces it again. Remove once the oldest GNOME that nak supports
            // offers it
            if is_wayland && !self.present_mode_is_automatic && renderer.is_mailbox_mode() {
                self.present_mode_is_automatic = true;
            } else {
                renderer.cycle_present_mode();
                self.present_mode_is_automatic = PACES_REDRAW && renderer.is_mailbox_mode();
            }
            window.request_redraw();
        }
        if self.present_mode_is_automatic
            && should_pace_with_fifo(
                self.is_x11,
                self.shell.paces_redraw(),
                self.shell.is_dragging(),
                self.shell.has_capture(),
            )
        {
            renderer.set_present_mode(vk::PresentModeKHR::FIFO);
            self.present_mode_is_automatic = false;
        }
        let present_mode =
            renderer.format_present_mode_name((PACES_REDRAW || is_wayland) && self.present_mode_is_automatic);
        let frame_us = calculate_elapsed_us(frame_started) - wait_us;
        match outcome {
            FrameOutcome::Presented => {
                self.is_gpu_stalled = false;
                self.set_window_state(self.is_minimized, false);
                let monitor = (self.window.as_ref()).and_then(|window| window.current_monitor());
                let refresh_period = read_refresh_period(monitor.as_ref());
                self.shell.update_render_deadlines(frame_us, gpu_us, refresh_period);
                let [cpu_time, gpu_time] = [frame_us, gpu_us].map(|us| Duration::from_secs_f64(us.max(0.0) / 1e6));
                let is_ahead = kind == FrameKind::Ahead;
                (self.held_redraw).record_present(frame_started, cpu_time, gpu_time, refresh_period, is_ahead);
                self.record_present(kind, frame_size, monitor.as_ref(), refresh_period);
                self.finish_presented_frame(event_loop, frame_size);
            }
            FrameOutcome::SwapchainOutOfDate => {
                self.request_immediate_redraw();
            }
            #[expect(clippy::unreachable, reason = "a frame that timed out returns before its timings")]
            FrameOutcome::TimedOut => {
                unreachable!("a frame that timed out returns before its timings")
            }
        }
        let needs_timings_frame = self.shell.record_renderer_timings(
            record_submit_us,
            gpu_us,
            frame_us,
            wait_us,
            present_mode,
            self.resizes,
            self.frames_presented,
            input.map(|input| input.kind),
            input_to_present_us,
            frame_started,
        );
        #[cfg(feature = "e2e-test")]
        {
            let handle = (self.window.as_ref()).and_then(|window| window.window_handle().ok());
            let taskbar_id = (handle.as_ref())
                .and_then(|handle| desktop::read_taskbar_app_id(handle.as_raw()))
                .unwrap_or_default();
            let relaunch = (handle.as_ref())
                .and_then(|handle| desktop::read_taskbar_relaunch_command(handle.as_raw()))
                .unwrap_or_default();
            self.shell
                .write_status_lines_for_test(frame_size.width, frame_size.height, &taskbar_id, &relaunch);
        }
        #[cfg(feature = "e2e-test")]
        let has_frame_request =
            has_frame_request || self.shell.press_banner_for_test(frame_size.width, frame_size.height);
        if needs_timings_frame || has_frame_request {
            self.request_redraw();
        }
        Ok(())
    }

    // A hidden window can lack a free image for a frame ahead of the answer, and its RedrawRequested still waits in winit
    fn record_gpu_timeout(&mut self, kind: FrameKind) {
        if kind != FrameKind::Ahead {
            self.is_gpu_stalled = true;
            self.set_window_state(self.is_minimized, true);
        }
    }

    // The opening frame does not count as a present of the pacer, so the second frame of startup draws at once
    fn record_present(
        &mut self,
        kind: FrameKind,
        frame_size: PhysicalSize<u32>,
        monitor: Option<&MonitorHandle>,
        refresh_period: Duration,
    ) {
        if kind != FrameKind::Opening {
            self.pacer.mark_presented(monitor, refresh_period, Instant::now());
        }
        self.resize_frame_size = (kind == FrameKind::Resize).then_some(frame_size);
        if kind == FrameKind::Resize && desktop::is_in_size_move() {
            self.size_move_hold.start(Instant::now(), refresh_period);
        }
    }

    fn finish_presented_frame(&mut self, event_loop: &ActiveEventLoop, frame_size: PhysicalSize<u32>) {
        self.frames_presented += 1;
        if self.is_cloaked {
            desktop::wait_for_composition();
            self.set_cloaked(false);
        }
        if self.frames_presented == 1 {
            self.timer.mark("first_present");
            if !self.measure_startup && self.shell.finish_first_present() {
                self.request_redraw();
            }
        }
        if let Some(run) = &mut self.resize_run {
            run.record_presented(frame_size);
        }
        if self.measure_startup && !self.shell.has_loading_view() {
            if self.frames_presented > 1 {
                self.timer.mark("loaded_present");
            }
            self.timer.print();
            event_loop.exit();
        } else {
            if self.measure_resize && self.resize_run.is_none() && !self.shell.has_loading_view() {
                self.resize_run = Some(ResizeRun::new(Instant::now()));
            }
            if (2..TRANSITION_FRAMES).contains(&self.frames_presented) {
                self.request_immediate_redraw();
            } else if self.shell.has_redraw_request() {
                self.request_arrival_redraw();
            }
            if self.frames_presented == TRANSITION_FRAMES {
                self.set_transitions_disabled(false);
            }
        }
    }

    fn advance_resize_run(&mut self, event_loop: &ActiveEventLoop, now: Instant) -> Option<Instant> {
        let scale_permille = self.shell.scale_permille();
        let run = self.resize_run.as_mut().filter(|_| !event_loop.exiting())?;
        if now >= run.ends_at {
            let swapchains = self.renderer.as_ref().map_or(0, Renderer::swapchain_count);
            run.print(self.resizes, swapchains);
            event_loop.exit();
            return None;
        }
        let bar_px = to_device_px(self.shell.bar_height().into(), scale_permille);
        let Some(size) = run.find_next_size(now, bar_px) else {
            return Some(run.calculate_wake_time(now));
        };
        let window = self.window.as_ref()?;
        let before = window.inner_size();
        let applied = window.request_inner_size(size);
        // A compositor that keeps the old size draws no frame for the request, so the run awaits none and goes on. X11
        // applies a size later, and a size that rounds to the old one changes nothing there either
        let keeps_size = applied.map_or(is_rounded_to(size, before), |applied| applied == before);
        let awaited_size = (!keeps_size).then(|| applied.unwrap_or(size));
        run.record_request(awaited_size, now, self.resizes);
        let Some(applied) = applied else {
            // Windows holds back the Resized of a size asked for inside a handler until the loop wakes again
            return Some(now);
        };
        // Wayland applies the size inside the call, rounded to its scale, and sends no Resized for it
        if applied != before {
            self.apply_resize(event_loop);
        }
        (self.resize_run.as_ref()).map(|run| run.calculate_wake_time(now))
    }

    fn apply_key(&mut self, event: &KeyEvent) {
        let Some(size) = self.window_size() else {
            return;
        };
        let changed = match event.state {
            ElementState::Pressed => self.shell.apply_key_press(event, size.width, size.height),
            ElementState::Released => self.shell.apply_key_release(event),
        };
        if changed {
            self.request_input_redraw();
        }
    }

    fn apply_mouse_button(&mut self, button: MouseButton, state: ElementState) {
        let Some(size) = self.window_size() else {
            return;
        };
        let is_pressed = state.is_pressed();
        let now = Instant::now();
        if self
            .shell
            .apply_mouse_button(button, is_pressed, now, size.width, size.height)
        {
            self.record_waiting_input(if is_pressed { "press" } else { "release" }, now);
            self.request_input_redraw();
        }
    }

    // @INVARIANT The lock follows the capture from here, because the capture ends on many paths and render_frame returns
    // early while the window is minimized
    fn update_pointer_lock(&mut self) {
        let has_capture = self.shell.has_capture();
        let Some(window) = &self.window else {
            return;
        };
        if has_capture == self.is_pointer_locked {
            return;
        }
        if !has_capture {
            let _ = window.set_cursor_grab(CursorGrabMode::None);
        } else {
            // @INVARIANT Windows locks the pointer where it is and leaves it shown outside the client area, so a capture
            // that Enter started with the pointer outside the window moves it into the pane first
            if let Some(position) = self.shell.find_pointer_for_lock() {
                let _ = window.set_cursor_position(position);
            }
            if window.set_cursor_grab(CursorGrabMode::Locked).is_err() {
                let _ = window.set_cursor_grab(CursorGrabMode::Confined);
            }
        }
        window.set_cursor_visible(!has_capture);
        self.is_pointer_locked = has_capture;
    }

    // @INVARIANT A new field, address bar or tab closes the IME and opens it again, so a half composition never lands
    // in the next one
    fn update_ime(&mut self) {
        let Some(window) = &self.window else {
            return;
        };
        let focus = self.shell.find_ime_focus();
        if focus != self.ime_focus {
            window.set_ime_allowed(false);
            window.set_ime_allowed(focus.is_some());
            self.ime_focus = focus;
            // Wayland text-input-v3 drops the cursor rectangle on enable, so the caret is sent again even where it did not move
            self.ime_caret = None;
        }
        let caret = focus.and_then(|_| self.shell.find_ime_caret());
        if let Some(rect) = caret.filter(|_| caret != self.ime_caret) {
            let position = PhysicalPosition::new(rect.min_x, rect.min_y);
            let size = PhysicalSize::new(rect.width(), rect.height());
            window.set_ime_cursor_area(position, size);
        }
        self.ime_caret = caret;
    }

    // A handler raises its window on Wayland only with a token of xdg-activation. A Wayland window asks for one, and the
    // address opens in the ActivationTokenDone arm of window_event. Any other window opens the address here at once
    fn request_external_open(&mut self) {
        if !self.shell.mark_pending_external_asked() {
            return;
        }
        let is_asked = (self.window.as_ref()).is_some_and(|window| desktop::request_activation_token(window));
        if !is_asked && self.shell.open_pending_external(None) {
            self.request_redraw();
        }
    }

    fn open_dropped_file(&mut self, path: &Path) {
        let Some(window) = &self.window else {
            return;
        };
        let size = window.inner_size();
        let position = window
            .window_handle()
            .ok()
            .and_then(|handle| desktop::read_cursor_position(handle.as_raw()));
        match position {
            Some(position) => self.shell.apply_pointer_move(position),
            None => self.shell.record_pointer_left(),
        };
        self.shell.open_dropped_file(path, size.width, size.height);
        self.request_input_redraw();
    }

    // Gives the window the taskbar id of its app when that id is new, as when the first app of a remote address lands
    // behind its page and commits
    fn update_taskbar_app(&mut self) {
        if self.shell.taskbar_app_id() == self.taskbar_app_id.as_deref() {
            return;
        }
        let Some(app) = self.shell.find_taskbar_app() else {
            return;
        };
        if let Some(window) = &self.window
            && let Ok(handle) = window.window_handle()
        {
            desktop::set_taskbar_app(handle.as_raw(), &app, &self.title);
            self.taskbar_app_id = Some(app.id);
            #[cfg(feature = "e2e-test")]
            self.request_redraw();
        }
    }

    // Returns when a title that waits for `TITLE_INTERVAL` goes to the window, and the title of the latest frame wins
    fn update_title(&mut self, now: Instant) -> Option<Instant> {
        self.shell.write_window_title(&mut self.next_title);
        if self.next_title == self.title {
            return None;
        }
        let due = (self.title_set_at).map(|set_at| set_at + TITLE_INTERVAL);
        if let Some(due) = due.filter(|&due| now < due) {
            return Some(due);
        }
        if let Some(window) = &self.window {
            window.set_title(&self.next_title);
        }
        mem::swap(&mut self.title, &mut self.next_title);
        self.title_set_at = Some(now);
        None
    }

    fn window_size(&self) -> Option<PhysicalSize<u32>> {
        self.window.as_ref().map(|window| window.inner_size())
    }

    fn set_transitions_disabled(&self, disabled: bool) {
        if let Some(window) = &self.window
            && let Ok(handle) = window.window_handle()
        {
            desktop::set_transitions_disabled(handle.as_raw(), disabled);
        }
    }

    fn set_cloaked(&mut self, cloaked: bool) {
        self.is_cloaked = cloaked;
        if let Some(window) = &self.window
            && let Ok(handle) = window.window_handle()
        {
            desktop::set_cloaked(handle.as_raw(), cloaked);
        }
    }

    // A redraw of a pointer move, a wheel step, a timer or an animation waits for the vertical blank while the last present
    // is younger than one period, so a stream of them presents once per refresh
    fn request_redraw(&mut self) {
        let now = Instant::now();
        if let Some(delay) = self.size_move_hold.find_hold_time(now, desktop::is_in_size_move())
            && self.arm_size_move_timer(delay)
        {
            self.size_move_hold.has_redraw = true;
            return;
        }
        if !self.is_pacing() || self.pacer.request_paced(now) {
            self.enqueue_window_redraw();
        }
    }

    fn request_immediate_redraw(&mut self) {
        self.pacer.request_immediate();
        self.enqueue_window_redraw();
    }

    // A press, a release, a key, an IME change or a dropped file draws at once, and so does the job of a guest that
    // answers it
    fn request_input_redraw(&mut self) {
        self.shell.mark_immediate_input();
        self.request_immediate_redraw();
    }

    fn request_arrival_redraw(&mut self) {
        if self.shell.has_immediate_arrival() {
            self.request_immediate_redraw();
        } else {
            self.request_redraw();
        }
    }

    fn release_paced_redraw(&mut self, now: Instant) {
        if self.pacer.release_redraw(now) {
            self.enqueue_window_redraw();
        }
    }

    // A timer that fires early arms again, and a timer that Windows refuses lets the redraw go at once
    fn release_size_move_redraw(&mut self, now: Instant) {
        let is_in_size_move = desktop::is_in_size_move();
        if self.size_move_hold.take_due_redraw(now, is_in_size_move) {
            self.cancel_size_move_timer();
            self.request_redraw();
        } else if self.size_move_hold.has_redraw
            && let Some(delay) = self.size_move_hold.find_hold_time(now, is_in_size_move)
            && !self.arm_size_move_timer(delay)
        {
            self.size_move_hold.clear();
            self.request_redraw();
        }
    }

    fn clear_size_move_hold(&mut self) {
        self.size_move_hold.clear();
        self.cancel_size_move_timer();
    }

    fn arm_size_move_timer(&self, delay: Duration) -> bool {
        (self.window.as_ref())
            .and_then(|window| window.window_handle().ok())
            .is_some_and(|handle| desktop::arm_size_move_timer(handle.as_raw(), delay))
    }

    fn cancel_size_move_timer(&self) {
        if let Some(window) = &self.window
            && let Ok(handle) = window.window_handle()
        {
            desktop::cancel_size_move_timer(handle.as_raw());
        }
    }

    fn is_pacing(&self) -> bool {
        PACES_REDRAW
            && self.present_mode_is_automatic
            && (self.renderer.as_ref()).is_some_and(|renderer| !renderer.uses_fifo())
    }

    // @INVARIANT A redraw asked for and not drawn within STALL_TIME stalls the window, and only a request while the window
    // shows and runs starts that wait, so a run of requests never pushes it back and a hidden window never stalls
    fn enqueue_window_redraw(&mut self) {
        self.resize_frame_size = None;
        if let Some(window) = &self.window {
            window.request_redraw();
            if !self.is_minimized && !self.is_stalled {
                self.pending_redraw_since.get_or_insert_with(Instant::now);
            }
        }
    }

    // Returns the moment to look again at a redraw that winit holds back
    fn draw_held_redraw(&mut self, event_loop: &ActiveEventLoop, now: Instant) -> Option<Instant> {
        let Some(since) = self.pending_redraw_since.filter(|_| self.can_start_ahead()) else {
            self.held_redraw.is_held = false;
            return None;
        };
        let draw_at = self.held_redraw.find_draw_time(self.is_unlocked(), now)?;
        if now < draw_at {
            return Some(draw_at);
        }
        // @WORKAROUND winit 0.30.13 delivers a redraw it does not hold ahead of the next about_to_wait, so the second
        // call finds only a held one. Remove with HeldRedraw. Breaks if the redraw comes later, which can draw one twice
        if !mem::replace(&mut self.held_redraw.is_held, true) {
            return Some(now);
        }
        self.held_redraw.is_held = false;
        let presented_before = self.frames_presented;
        self.pending_redraw_since = None;
        self.draw(event_loop, FrameKind::Ahead);
        if self.frames_presented == presented_before {
            self.pending_redraw_since = Some(since);
            self.held_redraw.unanswered_frames = MAX_UNANSWERED_FRAMES;
            self.held_redraw.answered_at = None;
            if let Some(window) = &self.window {
                window.request_redraw();
            }
        }
        self.pending_redraw_since?;
        self.held_redraw.find_draw_time(self.is_unlocked(), now)
    }

    fn is_wayland(&self) -> bool {
        !PACES_REDRAW && !self.is_x11
    }

    // @WORKAROUND The FIFO present of NVIDIA 550 blocks the main thread while the window is hidden and an earlier frame
    // waits for its answer, so FIFO keeps one frame per answer. A fixed driver does not remove it, since old drivers stay
    // in use. Breaks if a driver blocks MAILBOX the same way, which freezes a minimized window.
    // Could try FIFO without the frame callback on a driver that uses wp_fifo_v1, which GNOME 48 offers
    fn can_start_ahead(&self) -> bool {
        self.is_wayland() && (self.renderer.as_ref()).is_some_and(|renderer| !renderer.uses_fifo())
    }

    fn is_unlocked(&self) -> bool {
        self.can_start_ahead() && !self.present_mode_is_automatic
    }

    // @WORKAROUND The window class of winit 0.30.13 redraws on a new size (CS_HREDRAW), so Windows sends a paint after the
    // frame of a resize presented it. Remove once the class drops that style
    fn take_paint(&mut self, size: Option<PhysicalSize<u32>>) -> bool {
        (self.resize_frame_size.take()).is_none_or(|drawn| Some(drawn) != size)
    }

    // Returns the moment a redraw asked for and still not drawn stalls the window
    fn detect_stall(&mut self, now: Instant) -> Option<Instant> {
        let stalls_at = self.pending_redraw_since? + STALL_TIME;
        if now < stalls_at {
            return Some(stalls_at);
        }
        self.set_window_state(self.is_minimized, true);
        None
    }

    // X11 keeps the size and the RedrawRequested of a minimized window, and a frame there waits up to a second for an image,
    // so the window reads the state the window manager wrote before it draws. Windows gives a minimized window the size 0
    // and Wayland reports no state, so neither takes this path
    fn update_minimized_property(&mut self, now: Instant, requests_redraw: bool) -> bool {
        let has_size = (self.window_size()).is_some_and(|size| size.width > 0 && size.height > 0);
        if !has_size {
            self.minimized_poll_at = None;
            return self.is_minimized;
        }
        let is_minimized = (self.window.as_ref()).and_then(|window| window.is_minimized()) == Some(true);
        let was_minimized = self.is_minimized;
        self.minimized_poll_at = is_minimized.then_some(now + MINIMIZED_POLL_INTERVAL);
        self.set_window_state(is_minimized, self.is_stalled);
        if was_minimized && !is_minimized && requests_redraw {
            self.request_immediate_redraw();
        }
        is_minimized
    }

    // @WORKAROUND winit 0.30.13 reads the state of an X11 window on a call and does not send an event when it changes, so
    // a minimized window reads it again until it shows. Remove once winit sends one.
    // Could try PropertyNotify over a separate x11rb connection, which drops the timer
    fn poll_minimized_property(&mut self, now: Instant) -> Option<Instant> {
        let poll_at = self.minimized_poll_at?;
        if now >= poll_at {
            self.update_minimized_property(now, true);
        }
        self.minimized_poll_at
    }

    // A window that is minimized, or stalled because it draws no frame, hides every View, so the guests run only for
    // their timers. A presented frame ends the stall. On Windows a size of 0 marks a minimized window, on Wayland the
    // stall covers it, and on X11 the minimized property covers it
    fn set_window_state(&mut self, is_minimized: bool, is_stalled: bool) {
        if [is_minimized, is_stalled] == [self.is_minimized, self.is_stalled] {
            return;
        }
        self.is_minimized = is_minimized;
        self.is_stalled = is_stalled;
        self.pending_redraw_since = None;
        let is_hidden = is_minimized || is_stalled;
        self.shell.set_window_hidden(is_hidden);
        if is_hidden && let Some(renderer) = &mut self.renderer {
            renderer.hide_images(Instant::now());
        }
    }

    // A frame frees the images and resizes the staging buffer too, so the wake matters while the window does not draw
    fn free_due_resources(&mut self, event_loop: &ActiveEventLoop, now: Instant) -> Option<Instant> {
        let renderer = self.renderer.as_mut()?;
        let wake = renderer.find_image_wake();
        if !wake.is_some_and(|wake| wake <= now) {
            return wake;
        }
        match renderer.free_due_resources(now) {
            Ok(true) => self.request_redraw(),
            Ok(false) => {}
            Err(error) => {
                self.fail(event_loop, error.to_string());
                return None;
            }
        }
        self.renderer.as_ref()?.find_image_wake()
    }

    fn apply_os_changes(&mut self) {
        let changes = desktop::take_os_changes();
        if changes.has_environment {
            let is_dark = (self.window.as_ref()).is_some_and(|window| window.theme() == Some(Theme::Dark));
            self.apply_environment(is_dark);
        }
        if changes.has_clock && self.shell.expire_timers() {
            self.request_redraw();
        }
    }

    // The scale comes from the event, because Windows writes the new scale of a window before the window takes its
    // new size, so a scale read from the window in this handler meets the old size
    fn apply_scale_factor(&mut self, scale_factor: f64) {
        if self.fixed_scale_permille.is_some() {
            return;
        }
        if let Some(scale_permille) = calculate_scale_permille(scale_factor)
            && self.shell.set_scale(scale_permille)
        {
            self.request_redraw();
        }
    }

    fn apply_environment(&mut self, is_dark: bool) {
        if self.shell.update_environment(read_environment(is_dark)) {
            self.request_redraw();
        }
    }

    fn request_input_frame(&mut self, kind: &'static str, arrived: Instant) {
        self.record_waiting_input(kind, arrived);
        self.request_redraw();
    }

    fn record_waiting_input(&mut self, kind: &'static str, arrived: Instant) {
        self.waiting_input.get_or_insert(WaitingInput { kind, arrived });
    }

    fn fail(&mut self, event_loop: &ActiveEventLoop, message: String) {
        self.failure = Some(message);
        event_loop.exit();
    }
}

#[derive(Clone, Copy)]
struct WaitingInput {
    kind: &'static str,
    arrived: Instant,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FrameKind {
    Opening,
    Resize,
    Redraw,
    Ahead,
}

// @WORKAROUND winit 0.30.13 holds the RedrawRequested of a Wayland window back until the compositor answers the last
// present with a frame callback. The frame of nak and that answer can take longer than a refresh together, so one frame
// starts ahead of the answer and the two overlap. From the first such frame on, the frames start one refresh apart until
// an answer comes in time. The answers keep light frames in step with the compositor, so those wait for them.
// Remove once winit lets a window draw ahead of its callback at the rate of the screen.
// Breaks if winit sends a RedrawRequested ahead of the callback, since each one counts as an answer. The window then
// draws faster than the screen, and a hidden one goes on drawing.
// Could try the times of wp_presentation, which tell the phase of the screen and need a Wayland binding beside winit
#[rustfmt::skip]
#[derive(Default)]
struct HeldRedraw {
    next_frame_at     : Option<Instant>,
    refresh_period    : Duration,
    answered_at       : Option<Instant>,
    unanswered_frames : u32,
    can_overlap       : bool,
    is_late           : bool,
    is_held           : bool,
}

impl HeldRedraw {
    // Returns whether the redraw waits until the next frame is due. An input or a reply of a worker brings a redraw too,
    // and only the early answer of a lone frame ends the frames ahead
    fn record_answer(&mut self, now: Instant) -> bool {
        let answered_frames = mem::take(&mut self.unanswered_frames);
        let is_early = self.next_frame_at.is_some_and(|due| now < due);
        self.answered_at = Some(now);
        self.is_held = false;
        self.is_late &= answered_frames != 1 || !is_early;
        is_early && self.is_late
    }

    fn record_present(
        &mut self,
        started: Instant,
        cpu_time: Duration,
        gpu_time: Duration,
        refresh_period: Duration,
        is_ahead: bool,
    ) {
        let quarter = refresh_period / QUARTER_DIVISOR;
        // A frame that starts a little after its due time keeps the next one due a whole refresh after that time
        let due = (self.next_frame_at).filter(|&due| is_ahead && started.saturating_duration_since(due) < quarter);
        self.next_frame_at = Some(due.unwrap_or(started) + refresh_period);
        self.refresh_period = refresh_period;
        self.unanswered_frames = self.unanswered_frames.saturating_add(1);
        // A GPU that needs a whole refresh for a frame limits the rate, and a frame ahead adds its wait to the delay
        self.can_overlap = cpu_time + gpu_time >= quarter && gpu_time < refresh_period;
        self.is_late = self.can_overlap && (self.is_late || is_ahead);
    }

    // An unlocked window draws without a pause while the compositor answers, and the answers stop once it is hidden
    fn find_draw_time(&self, is_unlocked: bool, now: Instant) -> Option<Instant> {
        if is_unlocked {
            let answered_at = self.answered_at?;
            return (now.saturating_duration_since(answered_at) < UNLOCKED_ANSWER_LIMIT).then_some(now);
        }
        let can_start = self.can_overlap && self.unanswered_frames < MAX_UNANSWERED_FRAMES;
        let due = self.next_frame_at.filter(|_| can_start)?;
        Some(if self.is_late {
            due
        } else {
            due + self.refresh_period / QUARTER_DIVISOR
        })
    }
}

// The size loop of Windows moves the border to the next size once the frame of the last one returns, and a present
// between the two holds that size back for a refresh on FIFO, which halves the rate of a resize. A redraw that a size did
// not ask for waits for the frame of the next size, or for one refresh after the last one when the hand rests
#[derive(Default)]
struct SizeMoveHold {
    until: Option<Instant>,
    refresh_period: Duration,
    has_redraw: bool,
}

impl SizeMoveHold {
    fn start(&mut self, now: Instant, refresh_period: Duration) {
        self.until = Some(now + refresh_period);
        self.refresh_period = refresh_period;
    }

    // MAILBOX waits for its tick after the present, so its refresh counts from the end of that wait
    fn restart(&mut self, now: Instant) {
        if self.until.is_some() {
            self.until = Some(now + self.refresh_period);
        }
    }

    // Returns how long a redraw asked at `now` waits, and none for a redraw that goes at once
    fn find_hold_time(&self, now: Instant, is_in_size_move: bool) -> Option<Duration> {
        let until = self.until.filter(|_| is_in_size_move)?;
        (now < until).then(|| until - now)
    }

    // A due redraw ends the hold, so the frames after it go at the rate of the screen until the next size
    fn take_due_redraw(&mut self, now: Instant, is_in_size_move: bool) -> bool {
        let is_due = self.has_redraw && self.find_hold_time(now, is_in_size_move).is_none();
        if is_due {
            self.clear();
        }
        is_due
    }

    fn clear(&mut self) {
        self.until = None;
        self.has_redraw = false;
    }
}

#[rustfmt::skip]
struct ResizeRun {
    sweep_starts_at : Instant,
    ends_at         : Instant,
    requested_at    : Instant,
    requested_sizes : u32,
    awaited_size    : Option<PhysicalSize<u32>>,
    resizes_before  : Option<u64>,
}

impl ResizeRun {
    fn new(started: Instant) -> Self {
        let sweep_starts_at = started + RESIZE_SETTLE_TIME;
        Self {
            sweep_starts_at,
            ends_at: sweep_starts_at + RESIZE_RUN_TIME,
            requested_at: started,
            requested_sizes: 0,
            awaited_size: None,
            resizes_before: None,
        }
    }

    // @INVARIANT Request 0 is the largest size, asked for at once and held for the settle time, so a script can click
    // the page before the sweep, and request n after it is step n of the sweep
    fn find_next_size(&self, now: Instant, bar_px: u32) -> Option<PhysicalSize<u32>> {
        let is_due = self.awaited_size.is_none() && now < self.ends_at && now >= self.calculate_due_time();
        is_due.then(|| calculate_resize_size(self.requested_sizes, bar_px))
    }

    // winit can read the ConfigureNotify of X11 into its queue and sleep on the socket, so a wait for a size wakes the loop
    // that drains the queue
    fn calculate_wake_time(&self, now: Instant) -> Instant {
        let awaited_wakes =
            (now.saturating_duration_since(self.requested_at)).as_millis() / RESIZE_AWAIT_WAKE.as_millis() + 1;
        match self.awaited_size {
            Some(_) => self
                .ends_at
                .min(self.requested_at + RESIZE_AWAIT_WAKE * awaited_wakes as u32),
            None => self.ends_at.min(self.calculate_due_time()),
        }
    }

    fn calculate_due_time(&self) -> Instant {
        match self.requested_sizes {
            0 => self.requested_at,
            1 => self.sweep_starts_at,
            _ => self.requested_at + RESIZE_INTERVAL,
        }
    }

    fn record_request(&mut self, awaited_size: Option<PhysicalSize<u32>>, now: Instant, resizes: u64) {
        if self.requested_sizes == 1 {
            self.resizes_before = Some(resizes);
        }
        self.requested_sizes += 1;
        self.requested_at = now;
        self.awaited_size = awaited_size;
    }

    fn record_presented(&mut self, frame_size: PhysicalSize<u32>) {
        if self.awaited_size == Some(frame_size) {
            self.awaited_size = None;
        }
    }

    // A window manager rounds a size to its scale, which answers the request, and a size far from it replaced the
    // request, as the first configure of GNOME does, so the run asks for the same size again
    fn record_resized(&mut self, size: PhysicalSize<u32>) {
        let Some(awaited) = self.awaited_size.filter(|&awaited| awaited != size) else {
            return;
        };
        if is_rounded_to(awaited, size) {
            self.awaited_size = Some(size);
        } else {
            self.awaited_size = None;
            self.requested_sizes -= 1;
        }
    }

    fn print(&self, resizes: u64, swapchains: u64) {
        let sizes_requested = self.requested_sizes.saturating_sub(1);
        let resizes_drawn = self.resizes_before.map_or(0, |before| resizes - before);
        print_to_parent_console(|_| {
            eprintln!("sizes_requested\t{sizes_requested}");
            eprintln!("resizes_drawn\t{resizes_drawn}");
            eprintln!("swapchains_built\t{swapchains}");
        });
    }
}

// The pages of the sweep keep their device sizes at every scale, under a window bar of `bar_px` device pixels
fn calculate_resize_size(step: u32, bar_px: u32) -> PhysicalSize<u32> {
    let phase = step % (2 * RESIZE_STEPS_PER_SWEEP);
    let position = phase.min(2 * RESIZE_STEPS_PER_SWEEP - phase);
    let shrink = |largest: u32, smallest: u32| largest - (largest - smallest) * position / RESIZE_STEPS_PER_SWEEP;
    PhysicalSize::new(
        shrink(LARGEST_RESIZE_PAGE.width, SMALLEST_RESIZE_PAGE.width),
        shrink(LARGEST_RESIZE_PAGE.height, SMALLEST_RESIZE_PAGE.height) + bar_px,
    )
}

// X11 has no Wayland frame callbacks, so animations, drags and pointer capture switch to FIFO there, while the frame
// callbacks of Wayland pace its frames and keep it on MAILBOX
fn should_pace_with_fifo(is_x11: bool, paces_redraw: bool, is_dragging: bool, has_capture: bool) -> bool {
    !PACES_REDRAW && is_x11 && (paces_redraw || is_dragging || has_capture)
}

fn is_rounded_to(asked: PhysicalSize<u32>, size: PhysicalSize<u32>) -> bool {
    asked.width.abs_diff(size.width) <= RESIZE_ROUNDING_PX && asked.height.abs_diff(size.height) <= RESIZE_ROUNDING_PX
}

fn read_refresh_period(monitor: Option<&MonitorHandle>) -> Duration {
    monitor
        .and_then(MonitorHandle::refresh_rate_millihertz)
        // Windows reports 0 or 1 Hz for the default rate of the hardware, so both take the default period
        .filter(|&millihertz| millihertz > ONE_HZ_IN_MILLIHERTZ)
        .map_or(DEFAULT_REFRESH_PERIOD, |millihertz| MILLIHERTZ_PERIOD / millihertz)
}

fn calculate_scale_permille(scale_factor: f64) -> Option<u16> {
    let [least, most] = [MIN_SCALE_PERMILLE, MAX_SCALE_PERMILLE].map(f64::from);
    (scale_factor.is_finite() && scale_factor > 0.0).then(|| {
        let permille = (scale_factor * f64::from(DEFAULT_SCALE_PERMILLE)).round();
        permille.clamp(least, most) as u16
    })
}

#[cfg(test)]
mod tests {
    use std::thread;

    use super::*;
    use crate::pages::HostPage;
    use crate::shell::BAR_HEIGHT;
    use crate::view::View;

    fn build_app() -> App {
        let worker = thread::spawn(|| VulkanStartup {
            base: Err(RendererError::NoSuitableGpu {
                summaries_of_gpus: Vec::new(),
            }),
            timer: StartupTimer::start(),
        });
        let shell = Shell::new(View::from_page(HostPage::Home));
        App::new(shell, worker, StartupTimer::start(), None, false, false, None)
    }

    // Catches a run with --scale that a change of the scale of the OS moves to another scale, and a change of the OS that a
    // run without the flag leaves at the old scale.
    #[test]
    fn a_scale_given_on_the_command_line_holds_against_a_change_of_the_scale_of_the_os() {
        let mut app = build_app();
        app.fixed_scale_permille = Some(DEFAULT_SCALE_PERMILLE);
        app.apply_scale_factor(1.25);
        assert_eq!(app.shell.scale_permille(), DEFAULT_SCALE_PERMILLE);
        app.fixed_scale_permille = None;
        app.apply_scale_factor(1.25);
        assert_eq!(app.shell.scale_permille(), 1250);
        app.apply_scale_factor(f64::NAN);
        assert_eq!(app.shell.scale_permille(), 1250);
    }

    // Catches a later event that replaces the one waiting, which hides the wait of the first, and a frame that leaves
    // the input waiting, which charges it to the next frame again.
    #[test]
    fn the_first_input_waits_until_a_frame_takes_it() {
        let mut app = build_app();
        let arrived = Instant::now();
        app.record_waiting_input("move", arrived);
        app.record_waiting_input("press", arrived + Duration::from_millis(3));
        let taken = app.waiting_input.take().expect("an input waits");
        assert_eq!((taken.kind, taken.arrived), ("move", arrived));
        assert!(app.waiting_input.take().is_none());
        app.record_waiting_input("wheel", arrived + Duration::from_millis(5));
        assert_eq!(app.waiting_input.map(|input| input.kind), Some("wheel"));
    }

    // Catches the paint that Windows sends after the frame of a resize presenting that size a second time, and a redraw asked
    // for after that frame, a paint at another size, a later paint or a paint after a frame of a redraw left without a frame.
    #[test]
    fn the_paint_after_a_resize_frame_draws_only_after_a_redraw_asked_for_after_it() {
        let mut app = build_app();
        let size = PhysicalSize::new(1280, 836);
        let period = Duration::from_nanos(6_944_444);

        app.record_present(FrameKind::Resize, size, None, period);
        assert!(!app.take_paint(Some(size)));
        assert!(app.take_paint(Some(size)));

        app.record_present(FrameKind::Resize, size, None, period);
        app.request_redraw();
        assert!(app.take_paint(Some(size)));

        app.record_present(FrameKind::Resize, size, None, period);
        assert!(app.take_paint(Some(PhysicalSize::new(1281, 836))));

        app.record_present(FrameKind::Resize, size, None, period);
        app.record_present(FrameKind::Redraw, size, None, period);
        assert!(app.take_paint(Some(size)));
    }

    // Catches a path that starts, turns or comes back at another size than the sweep of the resize benchmark, a turn that
    // repeats the smallest size, a step that leaves the sizes of the sweep, and a page cut short by a window bar of the logical
    // height at a scale.
    #[test]
    fn the_resize_path_turns_at_step_60_and_is_back_at_its_first_size_at_step_120() {
        let bar = u32::from(BAR_HEIGHT);
        let sweep_size = |step| calculate_resize_size(step, bar);
        assert_eq!(sweep_size(0), PhysicalSize::new(1280, 800 + bar));
        assert_eq!(sweep_size(1), PhysicalSize::new(1272, 795 + bar));
        assert_eq!(sweep_size(60), PhysicalSize::new(800, 500 + bar));
        assert_eq!(sweep_size(61), sweep_size(59));
        assert_eq!(sweep_size(120), sweep_size(0));
        for step in 0..=240 {
            let size = sweep_size(step);
            assert!(
                (800..=1280).contains(&size.width) && (500 + bar..=800 + bar).contains(&size.height),
                "step {step} gives {size:?}"
            );
        }
        assert_eq!(
            calculate_resize_size(0, to_device_px(bar, 1250)),
            PhysicalSize::new(1280, 840)
        );
    }

    // Catches a sweep that starts before the settle time is over, a size asked for before 16 ms have passed or before
    // a frame of the size asked for last was presented, a frame of another size taken for that frame, a refused size
    // that stalls the run, the resizes of the settle time counted as drawn, a wake time that spins, and a size asked
    // for after the run ended.
    #[test]
    fn the_run_settles_at_the_largest_size_then_asks_for_a_size_every_16_ms_once_the_last_was_presented() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let sweep_size = |step| calculate_resize_size(step, u32::from(BAR_HEIGHT));
        let find_next_size = |run: &ResizeRun, now| run.find_next_size(now, u32::from(BAR_HEIGHT));
        let mut run = ResizeRun::new(start);
        let settle = find_next_size(&run, start);
        assert_eq!(settle, Some(sweep_size(0)));
        run.record_request(settle, start, 1);
        assert_eq!(find_next_size(&run, at(40)), None);
        assert_eq!(run.calculate_wake_time(at(40)), at(100));
        assert_eq!(run.calculate_wake_time(at(150)), at(200));
        run.record_presented(sweep_size(5));
        assert_eq!(find_next_size(&run, at(40)), None);
        run.record_presented(sweep_size(0));
        assert_eq!(find_next_size(&run, at(2_999)), None);
        assert_eq!(run.calculate_wake_time(at(2_999)), at(3_000));
        let first = find_next_size(&run, at(3_000));
        assert_eq!(first, Some(sweep_size(1)));
        run.record_request(first, at(3_000), 4);
        run.record_presented(sweep_size(1));
        assert_eq!(find_next_size(&run, at(3_015)), None);
        assert_eq!(run.calculate_wake_time(at(3_015)), at(3_016));
        assert_eq!(find_next_size(&run, at(3_016)), Some(sweep_size(2)));
        run.record_request(None, at(3_016), 5);
        assert_eq!(find_next_size(&run, at(3_032)), Some(sweep_size(3)));
        assert_eq!(run.resizes_before, Some(4));
        run.record_request(Some(sweep_size(3)), at(22_990), 5);
        run.record_presented(sweep_size(3));
        assert_eq!(run.calculate_wake_time(at(22_995)), at(23_000));
        assert_eq!(find_next_size(&run, at(23_000)), None);
    }

    // Catches a run that waits to its end for a size the window manager rounded to its scale, or for a size that the first
    // configure of the compositor replaced.
    #[test]
    fn a_rounded_size_answers_the_request_and_a_size_far_from_it_asks_again() {
        let start = Instant::now();
        let size = calculate_resize_size(0, u32::from(BAR_HEIGHT));
        let mut run = ResizeRun::new(start);
        run.record_request(Some(size), start, 0);
        run.record_resized(PhysicalSize::new(1600, 956));
        assert_eq!(run.find_next_size(start, u32::from(BAR_HEIGHT)), Some(size));
        run.record_request(Some(size), start, 0);
        let rounded = PhysicalSize::new(size.width, size.height + 1);
        run.record_resized(rounded);
        run.record_presented(rounded);
        assert_eq!(run.awaited_size, None);
    }

    // Catches a heavy animation on Wayland that waits for each answer of the compositor and misses refreshes, a second frame
    // ahead of one answer, which draws on in a hidden window, a frame less than a refresh after one that went ahead, an
    // input that ends the frames ahead, a light animation that goes ahead of answers that come in time, and a frame that
    // waits behind another one on a GPU without time for both.
    #[test]
    fn one_frame_goes_ahead_of_a_late_answer_and_the_next_waits_for_its_refresh() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let period = Duration::from_millis(8);
        let [heavy, light] = [4, 1].map(Duration::from_millis);
        let mut held = HeldRedraw::default();
        assert_eq!(held.find_draw_time(false, start), None);

        held.record_present(start, heavy, Duration::ZERO, period, false);
        assert_eq!(held.find_draw_time(false, start), Some(at(10)));
        held.record_present(at(10), heavy, Duration::ZERO, period, true);
        assert_eq!(held.find_draw_time(false, at(10)), None);

        assert!(held.record_answer(at(12)));
        assert_eq!(held.find_draw_time(false, at(12)), Some(at(18)));
        held.record_present(at(19), heavy, Duration::ZERO, period, true);
        assert_eq!(held.find_draw_time(false, at(19)), Some(at(26)));
        held.record_present(at(26), heavy, Duration::ZERO, period, true);
        assert_eq!(held.find_draw_time(false, at(26)), None);

        assert!(held.record_answer(at(27)));
        assert!(held.record_answer(at(28)));
        assert_eq!(held.find_draw_time(false, at(28)), Some(at(34)));
        held.record_present(at(34), heavy, Duration::ZERO, period, true);
        assert!(!held.record_answer(at(40)));
        held.record_present(at(40), heavy, Duration::ZERO, period, false);
        assert_eq!(held.find_draw_time(false, at(40)), Some(at(50)));
        assert!(!held.record_answer(at(90)));

        held.record_present(at(90), heavy, Duration::ZERO, period, false);
        held.record_present(at(100), light, Duration::ZERO, period, true);
        assert!(!held.record_answer(at(101)));
        held.record_present(at(101), light, Duration::ZERO, period, false);
        assert_eq!(held.find_draw_time(false, at(101)), None);

        assert!(!held.record_answer(at(110)));
        held.record_present(at(110), light, heavy, period, false);
        assert_eq!(held.find_draw_time(false, at(110)), Some(at(120)));
        assert!(!held.record_answer(at(120)));
        held.record_present(at(120), light, period, period, false);
        assert_eq!(held.find_draw_time(false, at(120)), None);
    }

    // Catches an unlocked window that waits for the compositor, and a hidden one that draws on without an answer.
    #[test]
    fn an_unlocked_window_draws_at_once_while_the_compositor_answers() {
        let start = Instant::now();
        let mut held = HeldRedraw::default();
        assert_eq!(held.find_draw_time(true, start), None);
        held.record_answer(start);
        for _ in 0..5 {
            held.record_present(
                start,
                Duration::from_millis(1),
                Duration::ZERO,
                Duration::from_millis(8),
                true,
            );
        }
        let shown = start + UNLOCKED_ANSWER_LIMIT / 2;
        assert_eq!(held.find_draw_time(true, shown), Some(shown));
        assert_eq!(held.find_draw_time(true, start + UNLOCKED_ANSWER_LIMIT), None);
    }

    // Catches a redraw that draws between two sizes of a drag, one held past a refresh while the hand rests or past the end
    // of the size loop, a move of the window by its title bar that holds a redraw, frames after a rest that wait for a
    // size, and a refresh of MAILBOX counted from the present that ends before its tick.
    #[test]
    fn a_redraw_in_the_size_loop_waits_for_the_next_size_or_one_refresh() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let period = Duration::from_millis(8);
        let mut hold = SizeMoveHold::default();
        assert_eq!(hold.find_hold_time(start, true), None);

        hold.start(start, period);
        assert_eq!(hold.find_hold_time(at(1), true), Some(Duration::from_millis(7)));
        assert_eq!(hold.find_hold_time(at(1), false), None);
        hold.has_redraw = true;
        hold.clear();
        assert!(!hold.take_due_redraw(at(9), true));

        hold.start(at(10), period);
        hold.has_redraw = true;
        assert!(!hold.take_due_redraw(at(17), true));
        assert!(hold.take_due_redraw(at(18), true));
        assert_eq!(hold.find_hold_time(at(19), true), None);

        hold.start(at(20), period);
        hold.has_redraw = true;
        assert!(hold.take_due_redraw(at(21), false));

        hold.start(at(30), period);
        hold.restart(at(36));
        assert_eq!(hold.find_hold_time(at(40), true), Some(Duration::from_millis(4)));
        hold.clear();
        hold.restart(at(50));
        assert_eq!(hold.find_hold_time(at(50), true), None);
    }

    // Catches an X11 animation, drag or pointer capture left unpaced in MAILBOX, and a Wayland window that switches to
    // FIFO although frame callbacks already pace it.
    #[test]
    fn x11_animations_drags_and_capture_switch_to_fifo_while_wayland_stays_on_mailbox() {
        assert_eq!(should_pace_with_fifo(true, true, false, false), !PACES_REDRAW);
        assert_eq!(should_pace_with_fifo(true, false, true, false), !PACES_REDRAW);
        assert_eq!(should_pace_with_fifo(true, false, false, true), !PACES_REDRAW);
        assert!(!should_pace_with_fifo(true, false, false, false));
        assert!(!should_pace_with_fifo(false, true, true, true));
    }
}
