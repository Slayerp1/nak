#![forbid(unsafe_code)]

use std::mem;
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Instant;

use ash::vk;
use winit::application::ApplicationHandler;
use winit::dpi::{PhysicalPosition, PhysicalSize};
use winit::event::{ElementState, KeyEvent, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::ActiveEventLoop;
use winit::keyboard::{Key, NamedKey};
use winit::raw_window_handle::HasWindowHandle;
use winit::window::{Window, WindowId};

use crate::atlas::Atlas;
use crate::layout::{ClipRect, FontAtlas, LayoutSolveResult};
use crate::os_startup::{self, StartupTimer};
use crate::renderer::{FrameOutcome, FrameSlot, Renderer, RendererError, VulkanBase};
use crate::view::{FrameTimings, View, ViewState};
use nak_abi::FrameContext;

const WINDOW_TITLE: &str = "nak";
const THROTTLED_TITLE: &str = "nak (unresponsive)";
const FAILED_TITLE: &str = "nak (failed)";
const INITIAL_SIZE: PhysicalSize<u32> = PhysicalSize::new(1280, 800);
const TRANSITION_FRAMES: u64 = 3;
const NO_POINTER: i16 = -1;
const SCROLL_FONT_PX: u16 = 16;
const SCROLL_LINES_PER_NOTCH: f32 = 3.0;

pub struct VulkanStartup {
    pub base: Result<VulkanBase, RendererError>,
    pub timer: StartupTimer,
}

pub struct App {
    renderer: Option<Renderer>,
    window: Option<Arc<Window>>,
    worker: Option<JoinHandle<VulkanStartup>>,
    view: View,
    input: InputState,
    timer: StartupTimer,
    started: Instant,
    present_mode: vk::PresentModeKHR,
    measure_startup: bool,
    hud_visible: bool,
    frames_presented: u64,
    shown_status: Option<String>,
    failure: Option<String>,
}

impl App {
    pub fn new(
        view: View,
        worker: JoinHandle<VulkanStartup>,
        timer: StartupTimer,
        present_mode: vk::PresentModeKHR,
        measure_startup: bool,
    ) -> Self {
        Self {
            renderer: None,
            window: None,
            worker: Some(worker),
            view,
            input: InputState {
                mouse_x: NO_POINTER,
                mouse_y: NO_POINTER,
                scroll_y: 0,
                scroll_remainder: 0.0,
                pending_click: false,
                hot_id: 0,
            },
            timer,
            started: Instant::now(),
            present_mode,
            measure_startup,
            hud_visible: false,
            frames_presented: 0,
            shown_status: None,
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
                if let Some(renderer) = self.renderer.as_mut() {
                    renderer.mark_swapchain_stale();
                }
                self.request_redraw();
            }
            WindowEvent::RedrawRequested => self.draw(event_loop),
            WindowEvent::CursorMoved { position, .. } => self.record_pointer(position),
            WindowEvent::CursorLeft { .. } => {
                self.record_pointer(PhysicalPosition::new(NO_POINTER.into(), NO_POINTER.into()))
            }
            WindowEvent::MouseInput {
                state: ElementState::Pressed,
                button: MouseButton::Left,
                ..
            } => {
                self.input.pending_click = true;
                self.request_redraw();
            }
            WindowEvent::MouseWheel { delta, .. } => self.scroll(delta),
            WindowEvent::KeyboardInput { event, .. } => self.apply_key_press(event_loop, &event),
            _ => {}
        }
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
            self.render_first_guest_frame(window);
        }
        let startup = worker.join();
        let window = window?;
        let startup = startup.map_err(|_| "the Vulkan worker panicked".to_owned())?;
        self.timer.merge(startup.timer);
        let base = startup.base.map_err(|error| error.to_string())?;
        let renderer = Renderer::attach_window(base, Arc::clone(&window), self.present_mode)
            .map_err(|error| error.to_string())?;
        self.timer.mark("swapchain_created");
        self.window = Some(window);
        self.renderer = Some(renderer);

        self.draw(event_loop);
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
        let attributes = Window::default_attributes()
            .with_title(WINDOW_TITLE)
            .with_inner_size(INITIAL_SIZE)
            .with_visible(false);
        let window = event_loop
            .create_window(attributes)
            .map_err(|error| format!("cannot create the window: {error}"))?;
        self.timer.mark("window_created");
        Ok(Arc::new(window))
    }

    fn render_first_guest_frame(&mut self, window: &Window) {
        let size = window.inner_size();
        let context = build_frame_context(&self.input, size.width, size.height, self.started, 0);
        self.view
            .render_opening_frame(context, &mut FrameTimings::default());
        self.timer.mark("guest_first_frame");
    }

    fn draw(&mut self, event_loop: &ActiveEventLoop) {
        match self.render_frame() {
            Ok(FrameOutcome::Presented) => self.finish_presented_frame(event_loop),
            Ok(FrameOutcome::SwapchainOutOfDate) => self.request_redraw(),
            Ok(FrameOutcome::Minimized) => {}
            Err(message) => self.fail(event_loop, message),
        }
        self.show_status();
    }

    fn render_frame(&mut self) -> Result<FrameOutcome, String> {
        let frame_started = Instant::now();
        let Some(renderer) = self.renderer.as_mut() else {
            return Ok(FrameOutcome::Minimized);
        };
        let Some(mut slot) = renderer.begin_frame().map_err(|error| error.to_string())? else {
            return Ok(FrameOutcome::Minimized);
        };
        let mut timings = FrameTimings::default();
        let view_rect = ClipRect::from_viewport(
            0,
            0,
            i32::try_from(slot.viewport_w).unwrap_or(i32::MAX),
            i32::try_from(slot.viewport_h).unwrap_or(i32::MAX),
        );

        let clicked = mem::take(&mut self.input.pending_click);
        let mut solved = solve_view(
            &mut self.view,
            &self.input,
            view_rect,
            &mut slot,
            &mut timings,
        );
        if (clicked || solved.hot_id != self.input.hot_id) && self.view.is_running() {
            self.input.hot_id = solved.hot_id;
            let clicked_id = if clicked { self.input.hot_id } else { 0 };
            let context = build_frame_context(
                &self.input,
                slot.viewport_w,
                slot.viewport_h,
                self.started,
                clicked_id,
            );
            self.view.render(context, &mut timings);
            solved = solve_view(
                &mut self.view,
                &self.input,
                view_rect,
                &mut slot,
                &mut timings,
            );
        }
        self.input.hot_id = solved.hot_id;
        timings.elements = self.view.count_elements();
        timings.primitives = solved.emitted_primitives;

        let outcome = renderer
            .end_frame(solved.emitted_primitives)
            .map_err(|error| error.to_string());
        timings.record_submit_us = renderer.get_record_submit_us();
        timings.gpu_us = renderer.get_gpu_time_us();
        timings.frame_us = frame_started.elapsed().as_secs_f64() * 1e6;
        if self.hud_visible {
            print_frame_timings(&timings);
        }
        outcome
    }

    fn finish_presented_frame(&mut self, event_loop: &ActiveEventLoop) {
        self.frames_presented += 1;
        if self.frames_presented == 1 {
            self.timer.mark("first_present");
            if self.measure_startup {
                self.timer.print();
                event_loop.exit();
            }
        } else if self.frames_presented < TRANSITION_FRAMES {
            self.request_redraw();
        } else if self.frames_presented == TRANSITION_FRAMES {
            self.set_transitions_disabled(false);
        }
    }

    fn record_pointer(&mut self, position: PhysicalPosition<f64>) {
        let mouse_x = position.x.clamp(i16::MIN.into(), i16::MAX.into()) as i16;
        let mouse_y = position.y.clamp(i16::MIN.into(), i16::MAX.into()) as i16;
        if mouse_x != self.input.mouse_x || mouse_y != self.input.mouse_y {
            self.input.mouse_x = mouse_x;
            self.input.mouse_y = mouse_y;
            self.request_redraw();
        }
    }

    fn scroll(&mut self, delta: MouseScrollDelta) {
        let delta_px = match delta {
            MouseScrollDelta::LineDelta(_, lines) => {
                let line_height = Atlas::new_empty().line_height(SCROLL_FONT_PX) as f32;
                (lines * SCROLL_LINES_PER_NOTCH * line_height) as i32
            }
            MouseScrollDelta::PixelDelta(position) => {
                self.input.scroll_remainder += position.y;
                let whole = self.input.scroll_remainder.trunc();
                self.input.scroll_remainder -= whole;
                whole as i32
            }
        };
        let scroll_y = self.input.scroll_y.saturating_sub(delta_px).max(0);
        if scroll_y != self.input.scroll_y {
            self.input.scroll_y = scroll_y;
            self.request_redraw();
        }
    }

    fn apply_key_press(&mut self, event_loop: &ActiveEventLoop, event: &KeyEvent) {
        if event.state != ElementState::Pressed || event.repeat {
            return;
        }
        match event.logical_key {
            Key::Named(NamedKey::F5) => self.reload(event_loop),
            Key::Named(NamedKey::F12) => self.hud_visible = !self.hud_visible,
            _ => {}
        }
    }

    fn reload(&mut self, event_loop: &ActiveEventLoop) {
        let Some(window) = &self.window else {
            return;
        };
        let size = window.inner_size();
        self.input.hot_id = 0;
        self.input.scroll_y = 0;
        self.input.scroll_remainder = 0.0;
        let context = build_frame_context(&self.input, size.width, size.height, self.started, 0);
        if let Err(message) = self.view.reload(context, &mut FrameTimings::default()) {
            self.fail(event_loop, message);
            return;
        }
        self.show_status();
        self.request_redraw();
    }

    fn show_status(&mut self) {
        let status = self.view.format_status();
        if status == self.shown_status {
            return;
        }
        if let Some(window) = &self.window {
            window.set_title(match self.view.get_state() {
                ViewState::Running { .. } => WINDOW_TITLE,
                ViewState::Throttled => THROTTLED_TITLE,
                ViewState::Failed(_) => FAILED_TITLE,
            });
        }
        if let Some(text) = &status {
            eprintln!("nak: {text}");
        }
        self.shown_status = status;
    }

    fn set_transitions_disabled(&self, disabled: bool) {
        if let Some(window) = &self.window
            && let Ok(handle) = window.window_handle()
        {
            os_startup::set_transitions_disabled(handle.as_raw(), disabled);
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

struct InputState {
    mouse_x: i16,
    mouse_y: i16,
    scroll_y: i32,
    scroll_remainder: f64,
    pending_click: bool,
    hot_id: u64,
}

fn solve_view(
    view: &mut View,
    input: &InputState,
    view_rect: ClipRect,
    slot: &mut FrameSlot<'_>,
    timings: &mut FrameTimings,
) -> LayoutSolveResult {
    let solve_started = Instant::now();
    let solved = view.solve(
        view_rect,
        input.scroll_y,
        input.mouse_x.into(),
        input.mouse_y.into(),
        &mut Atlas::new(&mut *slot.atlas_dynamic, slot.atlas_dynamic_base),
        &mut *slot.primitives,
    );
    timings.solve_us += solve_started.elapsed().as_secs_f64() * 1e6;
    solved
}

fn build_frame_context(
    input: &InputState,
    viewport_w: u32,
    viewport_h: u32,
    started: Instant,
    clicked_id: u64,
) -> FrameContext {
    FrameContext {
        viewport_w: u16::try_from(viewport_w).unwrap_or(u16::MAX),
        viewport_h: u16::try_from(viewport_h).unwrap_or(u16::MAX),
        mouse_x: input.mouse_x,
        mouse_y: input.mouse_y,
        hot_id: input.hot_id,
        clicked_id,
        timestamp_us: started.elapsed().as_millis() as u64 * 1000,
        scroll_y: input.scroll_y,
        ..FrameContext::default()
    }
}

fn print_frame_timings(timings: &FrameTimings) {
    eprintln!(
        "guest {} instr {:.1} us\tpass 0 {:.1} us\tsolve {:.1} us ({} elements, {} prims)\trecord+submit {:.1} us\tgpu {:.1} us\tframe {:.1} us",
        timings.guest_instructions,
        timings.guest_us,
        timings.pass0_us,
        timings.solve_us,
        timings.elements,
        timings.primitives,
        timings.record_submit_us,
        timings.gpu_us,
        timings.frame_us,
    );
}
