#![forbid(unsafe_code)]

use std::path::Path;
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;
use std::time::Instant;

use ash::vk;
use winit::application::ApplicationHandler;
use winit::dpi::{PhysicalPosition, PhysicalSize};
use winit::event::{DeviceEvent, DeviceId, ElementState, KeyEvent, MouseButton, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow};
use winit::raw_window_handle::HasWindowHandle;
use winit::window::{CursorGrabMode, CursorIcon, Icon, Window, WindowId};

use crate::layout::ClipRect;
use crate::os::desktop;
use crate::os::startup::StartupTimer;
use crate::renderer::{FrameOutcome, Renderer, RendererError, VulkanBase};
use crate::shell::{ImeFocus, MIN_RENDER_DEADLINE, Shell};
use crate::view::calculate_elapsed_us;

const INITIAL_SIZE: PhysicalSize<u32> = PhysicalSize::new(1280, 800);
const WINDOW_ICON_SIZE: u32 = 48;
const WINDOW_ICON_RGBA: &[u8] = include_bytes!("../assets/nak-48.rgba");
const TRANSITION_FRAMES: u64 = 3;
const DEFAULT_PRESENT_MODE: vk::PresentModeKHR = vk::PresentModeKHR::MAILBOX;
const DEFAULT_REFRESH_PERIOD: Duration = Duration::from_nanos(16_666_667);
const MILLIHERTZ_PERIOD: Duration = Duration::from_secs(1000);
const ONE_HZ_IN_MILLIHERTZ: u32 = 1000;

pub struct VulkanStartup {
    pub base: Result<VulkanBase, RendererError>,
    pub timer: StartupTimer,
}

pub struct App {
    renderer: Option<Renderer>,
    window: Option<Arc<Window>>,
    worker: Option<JoinHandle<VulkanStartup>>,
    shell: Shell,
    title: String,
    timer: StartupTimer,
    present_mode: vk::PresentModeKHR,
    present_mode_is_automatic: bool,
    measure_startup: bool,
    cursor: CursorIcon,
    is_pointer_locked: bool,
    ime_focus: Option<ImeFocus>,
    ime_caret: Option<ClipRect>,
    resizes: u64,
    frames_presented: u64,
    failure: Option<String>,
}

impl App {
    pub fn new(
        shell: Shell,
        worker: JoinHandle<VulkanStartup>,
        timer: StartupTimer,
        present_mode: Option<vk::PresentModeKHR>,
        measure_startup: bool,
    ) -> Self {
        Self {
            renderer: None,
            window: None,
            worker: Some(worker),
            title: shell.get_title().into_owned(),
            shell,
            timer,
            present_mode: present_mode.unwrap_or(DEFAULT_PRESENT_MODE),
            present_mode_is_automatic: present_mode.is_none(),
            measure_startup,
            cursor: CursorIcon::Default,
            is_pointer_locked: false,
            ime_focus: None,
            ime_caret: None,
            resizes: 0,
            frames_presented: 0,
            failure: None,
        }
    }

    pub fn take_failure(&mut self) -> Option<String> {
        self.failure.take()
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

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        _window_id: WindowId,
        event: WindowEvent,
    ) {
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::Resized(_) => {
                self.resizes += 1;
                if let Some(renderer) = self.renderer.as_mut() {
                    renderer.mark_swapchain_stale();
                }
                // @PERF The frame is drawn inside the size message because request_redraw is a WM_PAINT that waits for an empty queue and the DWM stretches the previous frame until then
                self.draw(event_loop, false);
            }
            WindowEvent::RedrawRequested => self.draw(event_loop, true),
            WindowEvent::CursorMoved { position, .. } => {
                if self.shell.record_pointer(position) {
                    self.request_redraw();
                }
            }
            // CursorLeft leaves a drag running, because Windows keeps the capture while the button is down and sends CursorLeft as soon as the pointer crosses the client edge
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
            }
            WindowEvent::Focused(true) | WindowEvent::CursorEntered { .. } => {
                if self.shell.refresh_settings() {
                    self.request_redraw();
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                if self.shell.scroll(delta, Instant::now()) {
                    self.request_redraw();
                }
            }
            WindowEvent::ModifiersChanged(modifiers) => {
                self.shell.record_modifiers(modifiers.state());
            }
            WindowEvent::KeyboardInput { event, .. } => self.apply_key(&event),
            WindowEvent::Ime(ime) => {
                if self.shell.apply_ime(&ime) {
                    self.request_redraw();
                }
            }
            WindowEvent::DroppedFile(path) => self.open_dropped_file(&path),
            _ => {}
        }
    }

    fn device_event(
        &mut self,
        _event_loop: &ActiveEventLoop,
        _device_id: DeviceId,
        event: DeviceEvent,
    ) {
        if let DeviceEvent::MouseMotion {
            delta: (delta_x, delta_y),
        } = event
            && self.shell.record_mouse_motion(delta_x, delta_y)
        {
            self.request_redraw();
        }
    }

    fn user_event(&mut self, _event_loop: &ActiveEventLoop, _event: ()) {
        let Some(size) = self.get_window_size() else {
            return;
        };
        if self.shell.apply_loads(size.width, size.height) {
            self.request_redraw();
        }
    }

    // Windows repeats only the key pressed last, so a held Esc is timed by the event loop
    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if self.shell.advance_deadlines(Instant::now()) {
            self.request_redraw();
        }
        self.update_pointer_lock();
        self.update_ime();
        let control_flow = self
            .shell
            .get_next_deadline()
            .map_or(ControlFlow::Wait, ControlFlow::WaitUntil);
        event_loop.set_control_flow(control_flow);
    }
}

impl Drop for App {
    fn drop(&mut self) {
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl App {
    fn start(
        &mut self,
        event_loop: &ActiveEventLoop,
        worker: JoinHandle<VulkanStartup>,
    ) -> Result<(), String> {
        let window = self.create_window(event_loop);
        if let Ok(window) = &window {
            let size = window.inner_size();
            self.shell.render_opening_frame(size.width, size.height);
            self.timer.mark("guest_first_frame");
            self.shell.set_render_deadline(Some(MIN_RENDER_DEADLINE));
        }
        let startup = worker.join();
        let window = window?;
        let size = window.inner_size();
        self.shell.apply_loads(size.width, size.height);
        let startup = startup.map_err(|_| "the Vulkan worker panicked".to_owned())?;
        self.timer.merge(startup.timer);
        let base = startup.base.map_err(|error| error.to_string())?;
        self.shell
            .record_gpu(base.get_name_of_gpu(), base.get_driver_info());
        let summary_of_gpu = base.format_summary_of_gpu();
        let renderer = Renderer::attach_window(
            base,
            Arc::clone(&window),
            self.present_mode,
            &mut self.timer,
        )
        .map_err(|error| {
            RendererError::OnGpu {
                summary_of_gpu,
                error: Box::new(error),
            }
            .to_string()
        })?;
        self.timer.mark("swapchain_created");
        self.window = Some(window);
        self.renderer = Some(renderer);

        self.draw(event_loop, false);
        if event_loop.exiting() {
            return Ok(());
        }
        // @PERF DWM transitions stay off for the first show so the window appears without the 9 to 10 ms open fade, and come back after TRANSITION_FRAMES so minimize and restore animate again
        self.set_transitions_disabled(true);
        if let Some(window) = &self.window {
            window.set_visible(true);
        }
        self.request_redraw();
        Ok(())
    }

    fn create_window(&mut self, event_loop: &ActiveEventLoop) -> Result<Arc<Window>, String> {
        let icon = Icon::from_rgba(
            WINDOW_ICON_RGBA.to_vec(),
            WINDOW_ICON_SIZE,
            WINDOW_ICON_SIZE,
        )
        .map_err(|error| format!("invalid window icon: {error}"))?;
        let attributes = Window::default_attributes()
            .with_title(&self.title)
            .with_window_icon(Some(icon))
            .with_inner_size(INITIAL_SIZE)
            .with_visible(false);
        let window = event_loop
            .create_window(attributes)
            .map_err(|error| format!("cannot create the window: {error}"))?;
        self.timer.mark("window_created");
        Ok(Arc::new(window))
    }

    // @INVARIANT No frame is drawn once the loop exits, because winit still delivers the redraw and resize events queued before the exit
    fn draw(&mut self, event_loop: &ActiveEventLoop, is_redraw: bool) {
        if event_loop.exiting() {
            return;
        }
        if let Err(message) = self.render_frame(event_loop, is_redraw) {
            self.fail(event_loop, message);
        }
    }

    fn render_frame(
        &mut self,
        event_loop: &ActiveEventLoop,
        #[cfg_attr(target_os = "linux", expect(unused_variables))] is_redraw: bool,
    ) -> Result<(), String> {
        let frame_started = Instant::now();
        self.shell.step_auto_scroll(frame_started);
        self.shell.step_scroll_glides(frame_started);
        let Some(renderer) = self.renderer.as_mut() else {
            return Ok(());
        };
        let Some(mut slot) = renderer.begin_frame().map_err(|error| error.to_string())? else {
            return Ok(());
        };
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
        let outcome = renderer
            .end_frame(frame.primitive_count)
            .map_err(|error| error.to_string())?;
        let record_submit_us = renderer.get_record_submit_us();
        let wait_us = renderer.get_wait_us();
        let gpu_us = renderer.get_gpu_time_us();
        if frame.cycle_present_mode
            && let Some(window) = &self.window
        {
            self.present_mode_is_automatic = false;
            renderer.cycle_present_mode();
            window.request_redraw();
        }
        #[cfg(target_os = "linux")]
        if self.present_mode_is_automatic && self.shell.paces_redraw() {
            renderer.set_present_mode(vk::PresentModeKHR::FIFO);
            self.present_mode_is_automatic = false;
        }
        let present_mode = renderer.get_present_mode_name();
        let frame_us = calculate_elapsed_us(frame_started) - wait_us;
        // On Windows the host paces redraws on MAILBOX with DwmFlush and asks for no FIFO swapchain even when DwmFlush fails, because one FIFO swapchain moves the window to the DXGI present path for every later mode and the picture freezes there after resizes
        #[cfg(windows)]
        let wait_us = if is_redraw
            && self.present_mode_is_automatic
            && self.shell.paces_redraw()
            && matches!(outcome, FrameOutcome::Presented)
            && !renderer.has_fifo_swapchain()
        {
            let composition_started = Instant::now();
            desktop::wait_for_composition(frame_started, self.calculate_refresh_period());
            wait_us + calculate_elapsed_us(composition_started)
        } else {
            wait_us
        };
        match outcome {
            FrameOutcome::Presented => {
                let refresh_period = self.calculate_refresh_period();
                self.shell
                    .update_render_deadline(frame_us, gpu_us, refresh_period);
                self.finish_presented_frame(event_loop);
            }
            FrameOutcome::SwapchainOutOfDate => self.request_redraw(),
        }
        let needs_timings_frame = self.shell.record_renderer_timings(
            record_submit_us,
            gpu_us,
            frame_us,
            wait_us,
            present_mode,
            self.resizes,
            self.frames_presented,
            frame_started,
        );
        if needs_timings_frame {
            self.request_redraw();
        }
        self.update_title();
        Ok(())
    }

    fn finish_presented_frame(&mut self, event_loop: &ActiveEventLoop) {
        self.frames_presented += 1;
        if self.frames_presented == 1 {
            self.timer.mark("first_present");
        }
        if self.measure_startup && !self.shell.has_loading_view() {
            if self.frames_presented > 1 {
                self.timer.mark("loaded_present");
            }
            self.timer.print();
            event_loop.exit();
        } else {
            if (2..TRANSITION_FRAMES).contains(&self.frames_presented)
                || self.shell.has_redraw_request()
            {
                self.request_redraw();
            }
            if self.frames_presented == TRANSITION_FRAMES {
                self.set_transitions_disabled(false);
            }
        }
    }

    fn apply_key(&mut self, event: &KeyEvent) {
        let Some(size) = self.get_window_size() else {
            return;
        };
        let changed = match event.state {
            ElementState::Pressed => self.shell.apply_key_press(event, size.width, size.height),
            ElementState::Released => self.shell.apply_key_release(event),
        };
        if changed {
            self.request_redraw();
        }
    }

    fn apply_mouse_button(&mut self, button: MouseButton, state: ElementState) {
        let Some(size) = self.get_window_size() else {
            return;
        };
        let is_pressed = state.is_pressed();
        let now = Instant::now();
        if self
            .shell
            .apply_mouse_button(button, is_pressed, now, size.width, size.height)
        {
            self.request_redraw();
        }
    }

    // @INVARIANT The lock follows the capture from here, because the capture ends on many paths and render_frame returns early while the window is minimized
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
        } else if window.set_cursor_grab(CursorGrabMode::Locked).is_err() {
            let _ = window.set_cursor_grab(CursorGrabMode::Confined);
        }
        window.set_cursor_visible(!has_capture);
        self.is_pointer_locked = has_capture;
    }

    // @INVARIANT A new field, address bar or tab closes the IME and opens it again, so a half composition never lands in the next one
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
        let caret = self.shell.find_ime_caret();
        if let Some(rect) = caret.filter(|_| caret != self.ime_caret) {
            let position = PhysicalPosition::new(rect.min_x, rect.min_y);
            let size = PhysicalSize::new(rect.get_width(), rect.get_height());
            window.set_ime_cursor_area(position, size);
        }
        self.ime_caret = caret;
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
            Some(position) => self.shell.record_pointer(position),
            None => self.shell.record_pointer_left(),
        };
        self.shell.open_dropped_file(path, size.width, size.height);
        self.request_redraw();
    }

    fn update_title(&mut self) {
        let title = self.shell.get_title();
        if title == self.title {
            return;
        }
        if let Some(window) = &self.window {
            window.set_title(&title);
        }
        self.title = title.into_owned();
    }

    fn get_window_size(&self) -> Option<PhysicalSize<u32>> {
        self.window.as_ref().map(|window| window.inner_size())
    }

    fn calculate_refresh_period(&self) -> Duration {
        self.window
            .as_ref()
            .and_then(|window| window.current_monitor())
            .and_then(|monitor| monitor.refresh_rate_millihertz())
            // Windows reports 0 or 1 Hz for the default rate of the hardware, so both take the default period
            .filter(|&millihertz| millihertz > ONE_HZ_IN_MILLIHERTZ)
            .map_or(DEFAULT_REFRESH_PERIOD, |millihertz| {
                MILLIHERTZ_PERIOD / millihertz
            })
    }

    fn set_transitions_disabled(&self, disabled: bool) {
        if let Some(window) = &self.window
            && let Ok(handle) = window.window_handle()
        {
            desktop::set_transitions_disabled(handle.as_raw(), disabled);
        }
    }

    fn request_redraw(&self) {
        if let Some(window) = &self.window {
            window.request_redraw();
        }
    }

    fn fail(&mut self, event_loop: &ActiveEventLoop, message: String) {
        self.failure = Some(message);
        event_loop.exit();
    }
}
