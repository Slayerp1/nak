#![forbid(unsafe_code)]

use std::mem;
use std::time::Instant;

use winit::dpi::PhysicalPosition;
use winit::event::MouseScrollDelta;
use winit::keyboard::{Key, NamedKey};

use crate::atlas::Atlas;
use crate::layout::{ClipRect, FontAtlas, LayoutSolveResult, LayoutSolver};
use crate::renderer::{FrameSlot, RING_SLOT_BYTES};
use crate::view::{FrameTimings, View, calculate_elapsed_us};
use nak_abi::{
    FrameContext, GpuPrimitive, ICON_CLOSE, ICON_DEVTOOLS, ICON_MENU, ICON_RELOAD, ICON_WARNING,
};
use nak_ui::{BUTTON_HEIGHT, Style, Tone, Ui, Variant, id, with_alpha};

const BAR_HEIGHT: u16 = 32;
const BODY_PADDING: u16 = 8;
const HUD_ALPHA: u8 = 0xE0;
const ABOUT_WIDTH: u16 = 560;
const ABOUT_PADDING: u16 = 12;
const ABOUT_GAP: u16 = 8;
const ABOUT_MARGIN: u32 = 56;
const LICENSE: &str = include_str!("../fonts/Inter-LICENSE");
const LICENSE_FONT_PX: u16 = 12;
const NO_POINTER: i16 = -1;
const SCROLL_FONT_PX: u16 = 16;
const SCROLL_LINES_PER_NOTCH: f32 = 3.0;
const RING_SLOT_KB: usize = RING_SLOT_BYTES / 1024;
const SHELL_PRIMITIVES: usize = 4096;
// @INVARIANT The atlas bakes the Greek block and has no U+00B5, so the micro sign of the HUD is the Greek mu U+03BC
const MICROSECONDS: &str = "\u{3bc}s";
const MENU: u64 = id("menu");
const RELOAD: u64 = id("reload");
const DEVTOOLS: u64 = id("devtools");
const CLOSE: u64 = id("close");
const RELOAD_VIEW: u64 = id("reload_view");
const RESUME: u64 = id("resume");
const ABOUT_CLOSE: u64 = id("about_close");
// @INVARIANT These four ids give the shell hit test a nonzero id over the bar, banner, About and HUD boxes, which keeps hover and clicks away from the View underneath, and no code compares them
const BAR: u64 = id("bar");
const BANNER: u64 = id("banner");
const ABOUT_PANEL: u64 = id("about_panel");
const HUD_PANEL: u64 = id("hud_panel");

pub struct Shell {
    view: View,
    shell_solver: LayoutSolver,
    input: InputState,
    hud_visible: bool,
    about_visible: bool,
    timings: FrameTimings,
    file_name: String,
    started: Instant,
    shell_hot_id: u64,
    scroll_line_px: f32,
    license_line_px: u16,
}

impl Shell {
    pub fn new(view: View, file_name: String) -> Self {
        let atlas = Atlas::new_empty();
        Self {
            view,
            shell_solver: LayoutSolver::new(),
            input: InputState {
                mouse_x: NO_POINTER,
                mouse_y: NO_POINTER,
                scroll_y: 0,
                scroll_remainder: 0.0,
                pending_click: false,
                pending_shell_change: false,
                hot_id: 0,
            },
            hud_visible: false,
            about_visible: false,
            timings: FrameTimings::default(),
            file_name,
            started: Instant::now(),
            shell_hot_id: 0,
            scroll_line_px: atlas.line_height(SCROLL_FONT_PX) as f32,
            license_line_px: atlas.line_height(LICENSE_FONT_PX) as u16,
        }
    }

    pub fn render_opening_frame(&mut self, window_w: u32, window_h: u32) {
        let context = self.build_frame_context(window_w, calculate_view_height(window_h), 0);
        self.view.render(context, &mut self.timings);
        // @INVARIANT The throttle counts only frames driven by an event, so the opening frame and a Reload never count toward it
        self.view.reset_hot_frames();
    }

    pub fn render_frame(&mut self, slot: &mut FrameSlot<'_>) -> Result<Option<usize>, String> {
        let window_w = slot.viewport_w;
        let window_h = slot.viewport_h;
        self.shell_hot_id = self.find_shell_hot_id();
        let clicked = mem::take(&mut self.input.pending_click);
        let shell_clicked_id = if clicked { self.shell_hot_id } else { 0 };
        let clicked_action = match shell_clicked_id {
            MENU => {
                self.about_visible = !self.about_visible;
                true
            }
            RELOAD | RELOAD_VIEW => {
                self.reload_view(window_w, window_h);
                true
            }
            RESUME => {
                self.view.resume();
                true
            }
            DEVTOOLS => {
                self.hud_visible = !self.hud_visible;
                true
            }
            ABOUT_CLOSE => {
                self.about_visible = false;
                true
            }
            CLOSE => return Ok(None),
            _ => false,
        };
        let key_action = mem::take(&mut self.input.pending_shell_change);
        let rerun_us = if clicked_action || key_action {
            self.solve_shell_hit_test(window_w, window_h)?
        } else {
            0.0
        };
        let view_hot_id = self.find_view_hot_id(self.shell_hot_id);

        self.timings.solve_us = 0.0;
        let view_h = calculate_view_height(window_h);
        let view_rect = ClipRect::from_viewport(
            0,
            BAR_HEIGHT.into(),
            clamp_to_i32(window_w),
            clamp_to_i32(view_h),
        );
        let view_clicked = clicked && shell_clicked_id == 0;
        if (view_clicked || view_hot_id != self.input.hot_id) && self.view.is_running() {
            self.input.hot_id = view_hot_id;
            let clicked_id = if view_clicked { view_hot_id } else { 0 };
            let context = self.build_frame_context(window_w, view_h, clicked_id);
            self.view.render(context, &mut self.timings);
        }
        let mut solved = self.solve_view(view_rect, slot);
        if solved.hot_id != self.input.hot_id && self.view.is_running() {
            self.input.hot_id = solved.hot_id;
            let context = self.build_frame_context(window_w, view_h, 0);
            self.view.render(context, &mut self.timings);
            solved = self.solve_view(view_rect, slot);
        }
        self.input.hot_id = solved.hot_id;
        self.timings.elements = self.view.count_elements();
        self.timings.primitives = solved.emitted_primitives;

        let shell_started = Instant::now();
        self.build_shell_ui(window_h, shell_clicked_id);
        let shell_solved = self.solve_shell(
            window_w,
            window_h,
            &mut slot.primitives[solved.emitted_primitives..],
        )?;
        self.shell_hot_id = shell_solved.hot_id;
        self.timings.shell_us = rerun_us + calculate_elapsed_us(shell_started);
        let total_primitives = solved.emitted_primitives + shell_solved.emitted_primitives;
        self.timings.total_primitives = total_primitives;
        self.timings.dropped_primitives =
            solved.dropped_primitives + shell_solved.dropped_primitives;
        Ok(Some(total_primitives))
    }

    pub fn record_renderer_timings(
        &mut self,
        record_submit_us: f64,
        gpu_us: f64,
        frame_us: f64,
        present_mode: &'static str,
    ) {
        self.timings.record_submit_us = record_submit_us;
        self.timings.gpu_us = gpu_us;
        self.timings.frame_us = frame_us;
        self.timings.present_mode = present_mode;
    }

    pub fn record_pointer(&mut self, position: PhysicalPosition<f64>) -> bool {
        let mouse_x = position.x.clamp(i16::MIN.into(), i16::MAX.into()) as i16;
        let mouse_y = position.y.clamp(i16::MIN.into(), i16::MAX.into()) as i16;
        if [mouse_x, mouse_y] == [self.input.mouse_x, self.input.mouse_y] {
            return false;
        }
        self.input.mouse_x = mouse_x;
        self.input.mouse_y = mouse_y;
        self.has_hover_changed()
    }

    pub fn record_pointer_left(&mut self) -> bool {
        self.input.mouse_x = NO_POINTER;
        self.input.mouse_y = NO_POINTER;
        self.has_hover_changed()
    }

    pub fn record_click(&mut self) {
        self.input.pending_click = true;
    }

    pub fn scroll(&mut self, delta: MouseScrollDelta) -> bool {
        let delta_px = match delta {
            MouseScrollDelta::LineDelta(_, lines) => {
                (lines * SCROLL_LINES_PER_NOTCH * self.scroll_line_px) as i32
            }
            MouseScrollDelta::PixelDelta(position) => {
                self.input.scroll_remainder += position.y;
                let whole = self.input.scroll_remainder.trunc();
                self.input.scroll_remainder -= whole;
                whole as i32
            }
        };
        let scroll_y = self.input.scroll_y.saturating_sub(delta_px).max(0);
        let changed = scroll_y != self.input.scroll_y;
        self.input.scroll_y = scroll_y;
        changed
    }

    pub fn apply_key_press(&mut self, key: &Key, window_w: u32, window_h: u32) -> bool {
        match key {
            Key::Named(NamedKey::F5) => self.reload_view(window_w, window_h),
            Key::Named(NamedKey::F12) => self.hud_visible = !self.hud_visible,
            _ => return false,
        }
        self.input.pending_shell_change = true;
        true
    }
}

impl Shell {
    fn solve_view(&mut self, view_rect: ClipRect, slot: &mut FrameSlot<'_>) -> LayoutSolveResult {
        let [mouse_x, mouse_y] = self
            .get_view_pointer(self.shell_hot_id)
            .unwrap_or([NO_POINTER, NO_POINTER]);
        let view_primitives = slot.primitives.len() - SHELL_PRIMITIVES;
        let solve_started = Instant::now();
        let solved = self.view.solve(
            view_rect,
            self.input.scroll_y,
            mouse_x.into(),
            mouse_y.into(),
            &mut Atlas::new(&mut *slot.atlas_dynamic, slot.atlas_dynamic_base),
            &mut slot.primitives[..view_primitives],
        );
        self.timings.solve_us += calculate_elapsed_us(solve_started);
        solved
    }

    fn solve_shell_hit_test(&mut self, window_w: u32, window_h: u32) -> Result<f64, String> {
        if self.input.mouse_x < 0 || self.input.mouse_y < BAR_HEIGHT as i16 {
            return Ok(0.0);
        }
        let hit_test_started = Instant::now();
        self.build_shell_ui(window_h, 0);
        self.shell_hot_id = self.solve_shell(window_w, window_h, &mut [])?.hot_id;
        Ok(calculate_elapsed_us(hit_test_started))
    }

    fn solve_shell(
        &mut self,
        window_w: u32,
        window_h: u32,
        out_primitives: &mut [GpuPrimitive],
    ) -> Result<LayoutSolveResult, String> {
        self.shell_solver
            .solve(
                ClipRect::from_viewport(0, 0, clamp_to_i32(window_w), clamp_to_i32(window_h)),
                0,
                self.input.mouse_x.into(),
                self.input.mouse_y.into(),
                None,
                &mut Atlas::new_empty(),
                out_primitives,
            )
            .map_err(|error| format!("the shell frame fails layout with {error:?}"))
    }

    fn build_shell_ui(&mut self, window_h: u32, clicked_id: u64) {
        let banner = self.view.get_banner();
        let timings = self.timings;
        let file_name = self.file_name.as_str();
        let hud_visible = self.hud_visible;
        let about_visible = self.about_visible;
        let about_height =
            clamp_to_u16(calculate_view_height(window_h).saturating_sub(2 * ABOUT_MARGIN));
        let license_space =
            about_height.saturating_sub(2 * ABOUT_PADDING + BUTTON_HEIGHT + ABOUT_GAP);
        let license_height = license_space - license_space % self.license_line_px;

        let mut ui = self
            .shell_solver
            .begin_host_frame(self.shell_hot_id, clicked_id);
        let theme = ui.theme;
        ui.container(Style::new().col(), |ui| {
            let bar = Style::new()
                .row()
                .center_cross()
                .expand_w()
                .h(BAR_HEIGHT)
                .pad_xy(4, 2)
                .gap(4)
                .bg(theme.bg)
                .id(BAR);
            ui.container(bar, |ui| {
                ui.icon_button(MENU, ICON_MENU);
                let title = Style::new()
                    .expand_w()
                    .font(14)
                    .text_color(theme.text_muted);
                ui.text(title, file_name);
                ui.icon_button(RELOAD, ICON_RELOAD);
                ui.icon_button(DEVTOOLS, ICON_DEVTOOLS);
                ui.icon_button(CLOSE, ICON_CLOSE);
            });
            let body = Style::new().col().expand_w().expand_h().pad(BODY_PADDING);
            ui.container(body, |ui| {
                if let Some(banner) = &banner {
                    let banner_style = ui.style_banner(banner.tone).overlay().expand_w().id(BANNER);
                    ui.container(banner_style, |ui| {
                        let mut icon = [0u8; 4];
                        let icon_style = Style::new()
                            .font(16)
                            .text_color(theme.pick_tone_color(banner.tone));
                        ui.text(icon_style, ICON_WARNING.encode_utf8(&mut icon));
                        let message = Style::new().expand_w().font(14).text_color(theme.text);
                        ui.text(message, &banner.text);
                        ui.button(RELOAD_VIEW, "Reload", Variant::Secondary);
                        if banner.tone == Tone::Warning {
                            ui.button(RESUME, "Resume", Variant::Secondary);
                        }
                    });
                }
                if about_visible {
                    let panel = Style::new()
                        .col()
                        .overlay()
                        .anchor_center()
                        .w(ABOUT_WIDTH)
                        .h(about_height)
                        .pad(ABOUT_PADDING)
                        .gap(ABOUT_GAP)
                        .radius(8)
                        .bg(theme.surface)
                        .border(theme.border, 1)
                        .id(ABOUT_PANEL);
                    ui.container(panel, |ui| {
                        let header = Style::new()
                            .row()
                            .center_cross()
                            .expand_w()
                            .h(BUTTON_HEIGHT);
                        ui.container(header, |ui| {
                            let heading = Style::new().expand_w().font(16).text_color(theme.text);
                            ui.text_fmt(heading, format_args!("nak {}", env!("CARGO_PKG_VERSION")));
                            ui.icon_button(ABOUT_CLOSE, ICON_CLOSE);
                        });
                        let license = Style::new()
                            .wrap()
                            .w(ABOUT_WIDTH - 2 * ABOUT_PADDING)
                            .h(license_height)
                            .font(LICENSE_FONT_PX)
                            .text_color(theme.text_muted);
                        ui.text(license, LICENSE);
                    });
                }
                if hud_visible {
                    let panel = Style::new()
                        .col()
                        .overlay()
                        .anchor_right()
                        .anchor_bottom()
                        .pad(8)
                        .gap(2)
                        .radius(6)
                        .bg(with_alpha(theme.bg, HUD_ALPHA))
                        .id(HUD_PANEL);
                    ui.container(panel, |ui| {
                        write_hud_rows(ui, &timings);
                    });
                }
            });
        });
    }

    fn reload_view(&mut self, window_w: u32, window_h: u32) {
        self.input.hot_id = 0;
        self.input.scroll_y = 0;
        self.input.scroll_remainder = 0.0;
        self.view.reload();
        if self.view.is_running() {
            self.render_opening_frame(window_w, window_h);
        }
    }

    fn has_hover_changed(&self) -> bool {
        let shell_hot_id = self.find_shell_hot_id();
        shell_hot_id != self.shell_hot_id
            || self.find_view_hot_id(shell_hot_id) != self.input.hot_id
    }

    fn find_shell_hot_id(&self) -> u64 {
        self.shell_solver
            .hit_test(self.input.mouse_x.into(), self.input.mouse_y.into())
    }

    fn find_view_hot_id(&self, shell_hot_id: u64) -> u64 {
        self.get_view_pointer(shell_hot_id)
            .map_or(0, |[mouse_x, mouse_y]| {
                self.view.hit_test(mouse_x.into(), mouse_y.into())
            })
    }

    fn get_view_pointer(&self, shell_hot_id: u64) -> Option<[i16; 2]> {
        let [mouse_x, mouse_y] = [self.input.mouse_x, self.input.mouse_y];
        (shell_hot_id == 0 && mouse_x >= 0 && mouse_y >= BAR_HEIGHT as i16)
            .then_some([mouse_x, mouse_y])
    }

    fn build_frame_context(&self, view_w: u32, view_h: u32, clicked_id: u64) -> FrameContext {
        let [mouse_x, mouse_y] = self
            .get_view_pointer(self.shell_hot_id)
            .map_or([NO_POINTER, NO_POINTER], |[mouse_x, mouse_y]| {
                [mouse_x, mouse_y - BAR_HEIGHT as i16]
            });
        FrameContext {
            viewport_w: clamp_to_u16(view_w),
            viewport_h: clamp_to_u16(view_h),
            mouse_x,
            mouse_y,
            hot_id: self.input.hot_id,
            clicked_id,
            timestamp_us: self.started.elapsed().as_millis() as u64 * 1000,
            scroll_y: self.input.scroll_y,
            ..FrameContext::default()
        }
    }
}

struct InputState {
    mouse_x: i16,
    mouse_y: i16,
    scroll_y: i32,
    scroll_remainder: f64,
    pending_click: bool,
    pending_shell_change: bool,
    hot_id: u64,
}

fn write_hud_rows(ui: &mut Ui<&mut LayoutSolver>, timings: &FrameTimings) {
    write_hud_us(ui, "guest", timings.guest_us);
    ui.kv_row(
        "instructions",
        format_args!("{}", timings.guest_instructions),
    );
    write_hud_us(ui, "pass 0", timings.pass0_us);
    write_hud_us(ui, "solve", timings.solve_us);
    ui.kv_row(
        "view",
        format_args!(
            "{} elements, {} prims",
            timings.elements, timings.primitives
        ),
    );
    write_hud_us(ui, "shell", timings.shell_us);
    write_hud_us(ui, "record+submit", timings.record_submit_us);
    write_hud_us(ui, "gpu", timings.gpu_us);
    write_hud_us(ui, "frame", timings.frame_us);
    ui.kv_row("draws", format_args!("1, descriptors: 0"));
    let ring_used_kb = (timings.total_primitives * size_of::<GpuPrimitive>()).div_ceil(1024);
    ui.kv_row("ring", format_args!("{ring_used_kb} / {RING_SLOT_KB} KB"));
    if timings.dropped_primitives > 0 {
        ui.kv_row("dropped", format_args!("{}", timings.dropped_primitives));
    }
    ui.kv_row("present", format_args!("{}", timings.present_mode));
}

fn write_hud_us(ui: &mut Ui<&mut LayoutSolver>, key: &str, us: f64) {
    ui.kv_row(key, format_args!("{us:.1} {MICROSECONDS}"));
}

fn calculate_view_height(window_h: u32) -> u32 {
    window_h.saturating_sub(BAR_HEIGHT.into())
}

fn clamp_to_i32(value: u32) -> i32 {
    i32::try_from(value).unwrap_or(i32::MAX)
}

fn clamp_to_u16(value: u32) -> u16 {
    u16::try_from(value).unwrap_or(u16::MAX)
}
