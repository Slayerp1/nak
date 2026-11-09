#![forbid(unsafe_code)]

use std::borrow::Cow;
use std::mem;
use std::ops::Range;
use std::path::Path;
use std::time::Instant;

use winit::dpi::PhysicalPosition;
use winit::event::{KeyEvent, MouseScrollDelta};
use winit::keyboard::{Key, KeyCode, ModifiersState, NamedKey, PhysicalKey};

use crate::atlas::Atlas;
use crate::layout::{
    ClipRect, FontAtlas, LayoutSolveResult, LayoutSolver, NodeRect, measure_text_width,
};
use crate::pages::HostPage;
use crate::renderer::{FrameSlot, RING_SLOT_BYTES};
use crate::tab::Tab;
use crate::view::{FrameTimings, View, calculate_elapsed_us};
use nak_abi::{
    FrameContext, GpuPrimitive, ICON_CLOSE, ICON_DEVTOOLS, ICON_MENU, ICON_RELOAD, ICON_SPLIT,
    ICON_WARNING,
};
use nak_ui::{
    BUTTON_HEIGHT, PILL_MIN_WIDTH, Style, TEXT_FIELD_FONT_SIZE, TEXT_FIELD_PADDING, TextCursor,
    Tone, Ui, Variant, id, id_idx, with_alpha,
};

const BAR_ROW_HEIGHT: u16 = 36;
const BAR_HEIGHT: u16 = 2 * BAR_ROW_HEIGHT;
const BAR_PADDING_X: u16 = 4;
const BAR_PADDING_Y: u16 = (BAR_ROW_HEIGHT - BUTTON_HEIGHT) / 2;
const BAR_GAP: u16 = 4;
const TAB_ROW_BUTTONS: u32 = 3;
const TAB_ROW_GAPS: u32 = 4;
const PILL_MAX_WIDTH: u32 = 180;
const NEW_TAB_FONT_PX: u16 = 24;
const WORD_SEPARATORS: [char; 4] = [' ', '\\', '/', '.'];
const BODY_PADDING: u16 = 8;
const BANNER_GAP: u16 = 8;
const HUD_ALPHA: u8 = 0xE0;
const ABOUT_WIDTH: u16 = 320;
const ABOUT_PADDING: u16 = 12;
const MENU_WIDTH: u16 = 160;
const MENU_PADDING: u16 = 4;
const MENU_GAP: u16 = 2;
const NO_POINTER: i16 = -1;
const SCROLL_FONT_PX: u16 = 16;
const SCROLL_LINES_PER_NOTCH: f32 = 3.0;
const RING_SLOT_KB: usize = RING_SLOT_BYTES / 1024;
const SHELL_PRIMITIVES: usize = 16384;
// @INVARIANT The atlas bakes the Greek block and has no U+00B5, so the micro sign of the HUD is the Greek mu U+03BC
const MICROSECONDS: &str = "\u{3bc}s";
const TAB_ID_NAME: &str = "tab";
const TAB_CLOSE_ID_NAME: &str = "tab_close";
const MENU: u64 = id("menu");
const OPEN_ABOUT: u64 = id("open_about");
const OPEN_LICENSES: u64 = id("open_licenses");
const MENU_DEVTOOLS: u64 = id("menu_devtools");
const NEW_TAB: u64 = id("new_tab");
const ADDRESS: u64 = id("address");
const RELOAD: u64 = id("reload");
const SPLIT: u64 = id("split");
const DEVTOOLS: u64 = id("devtools");
const CLOSE: u64 = id("close");
const RELOAD_VIEW: u64 = id("reload_view");
const RESUME: u64 = id("resume");
const DISMISS_OPEN_ERROR: u64 = id("dismiss_open_error");
const ABOUT_CLOSE: u64 = id("about_close");
// @INVARIANT These five ids give the shell hit test a nonzero id over the bar, banner, menu, About and HUD boxes, which keeps hover and clicks away from the View underneath, and no code compares them
const BAR: u64 = id("bar");
const BANNER: u64 = id("banner");
const MENU_PANEL: u64 = id("menu_panel");
const ABOUT_PANEL: u64 = id("about_panel");
const HUD_PANEL: u64 = id("hud_panel");
const EXIT_FRAME: ShellFrame = ShellFrame {
    primitive_count: 0,
    exit_requested: true,
};

pub struct ShellFrame {
    pub primitive_count: usize,
    pub exit_requested: bool,
}

pub struct Shell {
    tabs: Vec<Tab>,
    active: usize,
    next_serial: u32,
    shell_solver: LayoutSolver,
    input: WindowInput,
    modifiers: ModifiersState,
    address_edit: Option<AddressEdit>,
    exit_requested: bool,
    menu_visible: bool,
    hud_visible: bool,
    about_visible: bool,
    timings: FrameTimings,
    started: Instant,
    shell_hot_id: u64,
    scroll_line_px: f32,
}

impl Shell {
    pub fn new(view: View) -> Self {
        Self {
            tabs: vec![Tab::new(0, view)],
            active: 0,
            next_serial: 1,
            shell_solver: LayoutSolver::new(),
            input: WindowInput {
                mouse_x: NO_POINTER,
                mouse_y: NO_POINTER,
                pending_click: false,
                pending_shell_change: false,
            },
            modifiers: ModifiersState::default(),
            address_edit: None,
            exit_requested: false,
            menu_visible: false,
            hud_visible: false,
            about_visible: false,
            timings: FrameTimings::default(),
            started: Instant::now(),
            shell_hot_id: 0,
            scroll_line_px: Atlas::new_empty().line_height(SCROLL_FONT_PX) as f32,
        }
    }

    pub fn get_title(&self) -> Cow<'_, str> {
        self.get_active_view().get_title()
    }

    pub fn render_opening_frame(&mut self, window_w: u32, window_h: u32) {
        let view_rect = self.calculate_active_view_rect(window_w, window_h);
        self.render_active_view(view_rect, 0);
        // @INVARIANT The throttle counts only frames driven by an event, so the opening frame and a Reload never count toward it
        self.get_active_view_mut().reset_hot_frames();
    }

    pub fn render_frame(&mut self, slot: &mut FrameSlot<'_>) -> Result<ShellFrame, String> {
        let window_w = slot.viewport_w;
        let window_h = slot.viewport_h;
        self.shell_hot_id = self.find_shell_hot_id();
        let clicked = mem::take(&mut self.input.pending_click);
        let shell_clicked_id = if clicked { self.shell_hot_id } else { 0 };
        if clicked && ![ADDRESS, DISMISS_OPEN_ERROR].contains(&shell_clicked_id) {
            self.address_edit = None;
        }
        if clicked && shell_clicked_id != MENU {
            self.menu_visible = false;
        }
        let clicked_action = if shell_clicked_id == ADDRESS && self.address_edit.is_some() {
            self.place_address_caret();
            false
        } else {
            shell_clicked_id != 0 && self.apply_shell_action(shell_clicked_id, window_w, window_h)
        };
        if self.exit_requested {
            return Ok(EXIT_FRAME);
        }
        let key_action = mem::take(&mut self.input.pending_shell_change);
        let rerun_us = if clicked_action || key_action {
            self.solve_shell_hit_test(window_w, window_h)?
        } else {
            0.0
        };
        let view_hot_id = self.find_view_hot_id(self.shell_hot_id);

        self.timings.solve_us = 0.0;
        let view_rect = self.calculate_active_view_rect(window_w, window_h);
        let view_clicked = clicked && shell_clicked_id == 0;
        let view = self.get_active_view();
        if (view_clicked || view_hot_id != view.input.hot_id) && view.is_running() {
            self.get_active_view_mut().input.hot_id = view_hot_id;
            let clicked_id = if view_clicked { view_hot_id } else { 0 };
            self.render_active_view(view_rect, clicked_id);
        }
        let scroll_y = self.get_active_view().input.scroll_y;
        let mut solved = self.solve_view(view_rect, slot);
        let view = self.get_active_view_mut();
        if solved.hot_id != view.input.hot_id && view.is_running() {
            view.input.hot_id = solved.hot_id;
            self.render_active_view(view_rect, 0);
            solved = self.solve_view(view_rect, slot);
        } else if view.input.scroll_y != scroll_y {
            solved = self.solve_view(view_rect, slot);
        }
        let view = self.get_active_view_mut();
        view.input.hot_id = solved.hot_id;
        self.timings.elements = view.count_elements();
        self.timings.primitives = solved.emitted_primitives;

        let shell_started = Instant::now();
        self.build_shell_ui(window_w, shell_clicked_id);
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
        Ok(ShellFrame {
            primitive_count: total_primitives,
            exit_requested: false,
        })
    }

    pub fn record_renderer_timings(
        &mut self,
        record_submit_us: f64,
        gpu_us: f64,
        frame_us: f64,
        present_mode: &'static str,
        resizes: u64,
        frames_presented: u64,
    ) {
        self.timings.record_submit_us = record_submit_us;
        self.timings.gpu_us = gpu_us;
        self.timings.frame_us = frame_us;
        self.timings.present_mode = present_mode;
        self.timings.resizes = resizes;
        self.timings.frames_presented = frames_presented;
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

    pub fn record_modifiers(&mut self, modifiers: ModifiersState) {
        self.modifiers = modifiers;
    }

    pub fn scroll(&mut self, delta: MouseScrollDelta) -> bool {
        let line_px = self.scroll_line_px;
        let view = self.get_active_view_mut();
        let delta_px = match delta {
            MouseScrollDelta::LineDelta(_, lines) => {
                (lines * SCROLL_LINES_PER_NOTCH * line_px) as i32
            }
            MouseScrollDelta::PixelDelta(position) => {
                view.input.scroll_remainder += position.y;
                let whole = view.input.scroll_remainder.trunc();
                view.input.scroll_remainder -= whole;
                whole as i32
            }
        };
        view.scroll_by(delta_px)
    }

    pub fn apply_key_press(&mut self, event: &KeyEvent, window_w: u32, window_h: u32) -> bool {
        let is_shortcut = self.modifiers.control_key() && !self.modifiers.alt_key();
        let changes_shell = if event.repeat {
            false
        } else if let Some(id) = self.find_shortcut_id(event, is_shortcut) {
            self.apply_shell_action(id, window_w, window_h)
        } else {
            match &event.logical_key {
                Key::Named(NamedKey::Enter) if self.address_edit.is_some() => {
                    self.open_address(window_w, window_h);
                    true
                }
                Key::Named(NamedKey::Escape)
                    if self.menu_visible || self.address_edit.is_some() =>
                {
                    self.menu_visible = false;
                    self.address_edit = None;
                    true
                }
                _ => false,
            }
        };
        if changes_shell {
            self.input.pending_shell_change = true;
            return true;
        }
        self.edit_address(event, is_shortcut)
    }

    pub fn open_dropped_file(&mut self, path: &Path, window_w: u32, window_h: u32) {
        self.open_tab(View::open_file(path), window_w, window_h);
        self.input.pending_shell_change = true;
    }
}

impl Shell {
    fn get_active_view(&self) -> &View {
        self.tabs[self.active].get_active_view()
    }

    fn get_active_view_mut(&mut self) -> &mut View {
        self.tabs[self.active].get_active_view_mut()
    }

    fn calculate_active_view_rect(&self, window_w: u32, window_h: u32) -> ClipRect {
        let body = ClipRect::from_viewport(
            0,
            BAR_HEIGHT.into(),
            clamp_to_i32(window_w),
            clamp_to_i32(calculate_view_height(window_h)),
        );
        let tab = &self.tabs[self.active];
        tab.calculate_view_rects(body)[tab.active_view]
    }

    fn render_active_view(&mut self, view_rect: ClipRect, clicked_id: u64) {
        let context = self.build_frame_context(view_rect, clicked_id);
        self.tabs[self.active]
            .get_active_view_mut()
            .render(context, &mut self.timings);
    }

    fn apply_shell_action(&mut self, id: u64, window_w: u32, window_h: u32) -> bool {
        if id != MENU {
            self.menu_visible = false;
        }
        match id {
            MENU => self.menu_visible = !self.menu_visible,
            OPEN_ABOUT => self.about_visible = true,
            OPEN_LICENSES => {
                let licenses = View::from_page(HostPage::Licenses);
                self.open_tab(Ok(licenses), window_w, window_h);
            }
            NEW_TAB => {
                self.open_tab(Ok(View::from_page(HostPage::Home)), window_w, window_h);
                self.focus_address();
            }
            ADDRESS => self.focus_address(),
            RELOAD | RELOAD_VIEW => self.reload_view(window_w, window_h),
            RESUME => self.get_active_view_mut().resume(),
            DEVTOOLS | MENU_DEVTOOLS => self.hud_visible = !self.hud_visible,
            DISMISS_OPEN_ERROR => self.tabs[self.active].open_error = None,
            ABOUT_CLOSE => self.about_visible = false,
            CLOSE => self.exit_requested = true,
            _ => {
                if let Some(index) = self.find_tab_index(TAB_CLOSE_ID_NAME, id) {
                    self.close_tab_at(index);
                } else if let Some(index) = self.find_tab_index(TAB_ID_NAME, id) {
                    self.select_tab(index);
                } else {
                    return false;
                }
            }
        }
        true
    }

    fn solve_view(&mut self, view_rect: ClipRect, slot: &mut FrameSlot<'_>) -> LayoutSolveResult {
        let [mouse_x, mouse_y] = self
            .get_view_pointer(self.shell_hot_id)
            .unwrap_or([NO_POINTER, NO_POINTER]);
        let view_primitives = slot.primitives.len() - SHELL_PRIMITIVES;
        let solve_started = Instant::now();
        let solved = self.get_active_view_mut().solve(
            view_rect,
            mouse_x.into(),
            mouse_y.into(),
            &mut Atlas::new(&mut *slot.atlas_dynamic, slot.atlas_dynamic_base),
            &mut slot.primitives[..view_primitives],
        );
        self.timings.solve_us += calculate_elapsed_us(solve_started);
        solved
    }

    fn solve_shell_hit_test(&mut self, window_w: u32, window_h: u32) -> Result<f64, String> {
        if self.input.mouse_x < 0 || self.input.mouse_y < 0 {
            return Ok(0.0);
        }
        let hit_test_started = Instant::now();
        self.build_shell_ui(window_w, 0);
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

    fn build_shell_ui(&mut self, window_w: u32, clicked_id: u64) {
        let atlas = Atlas::new_empty();
        // @INVARIANT The field rect comes from the previous layout, so it is read before begin_host_frame clears the solver
        let address_rect = self
            .address_edit
            .as_ref()
            .and_then(|_| self.find_address_rect());
        if let Some(edit) = &mut self.address_edit {
            let inner_w = address_rect.map_or(i32::MAX, calculate_field_inner_width);
            edit.clamp_visible_start(inner_w, &atlas);
        }
        let tabs = &self.tabs;
        let active = self.active;
        let tab = &tabs[active];
        let view = tab.get_active_view();
        let view_banner = view.get_banner();
        let open_error = tab.open_error.as_deref();
        let address = match &self.address_edit {
            Some(edit) => Cow::Borrowed(&edit.text[edit.visible_start..]),
            None => view.get_address(),
        };
        let cursor = self
            .address_edit
            .as_ref()
            .map(|edit| edit.measure_cursor(&atlas));
        let strip = calculate_tab_strip(window_w, tabs.len());
        let timings = self.timings;
        let menu_visible = self.menu_visible;
        let hud_visible = self.hud_visible;
        let about_visible = self.about_visible;

        let mut ui = self
            .shell_solver
            .begin_host_frame(self.shell_hot_id, clicked_id);
        let theme = ui.theme;
        ui.container(Style::new().col(), |ui| {
            let bar = Style::new()
                .col()
                .expand_w()
                .h(BAR_HEIGHT)
                .bg(theme.bg)
                .id(BAR);
            let row = Style::new()
                .row()
                .center_cross()
                .expand_w()
                .h(BAR_ROW_HEIGHT)
                .pad_xy(BAR_PADDING_X, BAR_PADDING_Y)
                .gap(BAR_GAP);
            ui.container(bar, |ui| {
                ui.container(row, |ui| {
                    ui.icon_button(MENU, ICON_MENU);
                    let strip_style = Style::new()
                        .row()
                        .w(strip.width)
                        .h(BUTTON_HEIGHT)
                        .gap(BAR_GAP);
                    ui.container(strip_style, |ui| {
                        for (index, tab) in tabs.iter().enumerate() {
                            ui.tab_pill(
                                id_idx(TAB_ID_NAME, tab.serial),
                                id_idx(TAB_CLOSE_ID_NAME, tab.serial),
                                &tab.get_active_view().get_title(),
                                strip.get_pill_width(index),
                                index == active,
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
                    ui.icon_button(CLOSE, ICON_CLOSE);
                });
                ui.container(row, |ui| {
                    ui.icon_button(RELOAD, ICON_RELOAD);
                    ui.text_field(ADDRESS, &address, cursor);
                    ui.icon_button(SPLIT, ICON_SPLIT);
                    ui.icon_button(DEVTOOLS, ICON_DEVTOOLS);
                });
            });
            let body = Style::new().col().expand_w().expand_h().pad(BODY_PADDING);
            ui.container(body, |ui| {
                if open_error.is_some() || view_banner.is_some() {
                    let banners = Style::new()
                        .col()
                        .overlay()
                        .expand_w()
                        .gap(BANNER_GAP)
                        .id(BANNER);
                    ui.container(banners, |ui| {
                        if let Some(text) = open_error {
                            write_banner(ui, Tone::Danger, text, |ui| {
                                ui.icon_button(DISMISS_OPEN_ERROR, ICON_CLOSE);
                            });
                        }
                        if let Some(banner) = &view_banner {
                            write_banner(ui, banner.tone, &banner.text, |ui| {
                                ui.button(RELOAD_VIEW, "Reload", Variant::Secondary);
                                if banner.tone == Tone::Warning {
                                    ui.button(RESUME, "Resume", Variant::Secondary);
                                }
                            });
                        }
                    });
                }
                if about_visible {
                    let panel = Style::new()
                        .row()
                        .center_cross()
                        .overlay()
                        .anchor_center()
                        .w(ABOUT_WIDTH)
                        .pad(ABOUT_PADDING)
                        .radius(8)
                        .bg(theme.surface)
                        .border(theme.border, 1)
                        .id(ABOUT_PANEL);
                    ui.container(panel, |ui| {
                        let heading = Style::new().expand_w().font(16).text_color(theme.text);
                        ui.text_fmt(heading, format_args!("nak {}", env!("CARGO_PKG_VERSION")));
                        ui.icon_button(ABOUT_CLOSE, ICON_CLOSE);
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
            if menu_visible {
                ui.container(Style::new().overlay().col(), |ui| {
                    ui.node(Style::new().h(BAR_ROW_HEIGHT));
                    ui.container(Style::new().row(), |ui| {
                        ui.node(Style::new().w(BAR_PADDING_X));
                        let panel = Style::new()
                            .col()
                            .w(MENU_WIDTH)
                            .pad(MENU_PADDING)
                            .gap(MENU_GAP)
                            .radius(6)
                            .bg(theme.surface)
                            .border(theme.border, 1)
                            .id(MENU_PANEL);
                        ui.container(panel, |ui| {
                            let about = ui.style_button(OPEN_ABOUT, Variant::Ghost).expand_w();
                            ui.text(about, "About");
                            let licenses =
                                ui.style_button(OPEN_LICENSES, Variant::Ghost).expand_w();
                            ui.text(licenses, "Licenses");
                            let devtools =
                                ui.style_button(MENU_DEVTOOLS, Variant::Ghost).expand_w();
                            ui.text(devtools, "DevTools");
                        });
                    });
                });
            }
        });
    }

    fn reload_view(&mut self, window_w: u32, window_h: u32) {
        if self.get_active_view_mut().reload() {
            self.render_opening_frame(window_w, window_h);
        }
    }

    fn open_tab(&mut self, opened: Result<View, String>, window_w: u32, window_h: u32) {
        let view = match opened {
            Ok(view) => view,
            Err(message) => {
                self.tabs[self.active].open_error = Some(message);
                return;
            }
        };
        self.tabs.push(Tab::new(self.next_serial, view));
        self.next_serial += 1;
        self.select_tab(self.tabs.len() - 1);
        self.render_opening_frame(window_w, window_h);
    }

    fn open_address(&mut self, window_w: u32, window_h: u32) {
        let Some(edit) = &self.address_edit else {
            return;
        };
        let opened = View::open(&edit.text);
        let tab = &mut self.tabs[self.active];
        match opened {
            Ok(view) => {
                *tab.get_active_view_mut() = view;
                tab.open_error = None;
                self.address_edit = None;
                self.render_opening_frame(window_w, window_h);
            }
            Err(message) => tab.open_error = Some(message),
        }
    }

    fn close_tab_at(&mut self, index: usize) {
        if self.tabs.len() == 1 {
            self.exit_requested = true;
            return;
        }
        self.tabs.remove(index);
        if index < self.active {
            self.active -= 1;
        }
        self.active = self.active.min(self.tabs.len() - 1);
        self.address_edit = None;
    }

    fn select_tab(&mut self, index: usize) {
        if index != self.active {
            self.active = index;
            self.address_edit = None;
        }
    }

    fn find_tab_index(&self, id_name: &str, clicked_id: u64) -> Option<usize> {
        self.tabs
            .iter()
            .position(|tab| id_idx(id_name, tab.serial) == clicked_id)
    }

    fn find_shortcut_id(&self, event: &KeyEvent, is_shortcut: bool) -> Option<u64> {
        match &event.logical_key {
            Key::Named(NamedKey::F5) => Some(RELOAD),
            Key::Named(NamedKey::F12) => Some(DEVTOOLS),
            Key::Named(NamedKey::Tab) if is_shortcut && !self.modifiers.shift_key() => {
                let next = &self.tabs[(self.active + 1) % self.tabs.len()];
                Some(id_idx(TAB_ID_NAME, next.serial))
            }
            _ if !is_shortcut => None,
            _ if is_letter_key(event, "t", KeyCode::KeyT) => Some(NEW_TAB),
            _ if is_letter_key(event, "w", KeyCode::KeyW) => {
                Some(id_idx(TAB_CLOSE_ID_NAME, self.tabs[self.active].serial))
            }
            _ if is_letter_key(event, "l", KeyCode::KeyL) => Some(ADDRESS),
            _ => None,
        }
    }

    fn focus_address(&mut self) {
        if let Some(edit) = &mut self.address_edit {
            edit.select_all();
            return;
        }
        let address = self.get_active_view().get_address().into_owned();
        self.address_edit = Some(AddressEdit::new(address));
    }

    fn edit_address(&mut self, event: &KeyEvent, is_shortcut: bool) -> bool {
        let extends_selection = self.modifiers.shift_key();
        let Some(edit) = &mut self.address_edit else {
            return false;
        };
        match &event.logical_key {
            Key::Named(NamedKey::ArrowLeft) => {
                let to = match edit.get_selection() {
                    Some(selection) if !extends_selection => selection.start,
                    _ if is_shortcut => find_word_start(&edit.text, edit.caret),
                    _ => find_previous_char(&edit.text, edit.caret),
                };
                edit.move_caret(to, extends_selection);
            }
            Key::Named(NamedKey::ArrowRight) => {
                let to = match edit.get_selection() {
                    Some(selection) if !extends_selection => selection.end,
                    _ if is_shortcut => find_next_word_start(&edit.text, edit.caret),
                    _ => find_next_char(&edit.text, edit.caret),
                };
                edit.move_caret(to, extends_selection);
            }
            Key::Named(NamedKey::Home) => edit.move_caret(0, extends_selection),
            Key::Named(NamedKey::End) => edit.move_caret(edit.text.len(), extends_selection),
            Key::Named(NamedKey::Backspace) => edit.delete_backward(),
            Key::Named(NamedKey::Delete) => edit.delete_forward(),
            _ if is_shortcut => {
                if !is_letter_key(event, "a", KeyCode::KeyA) {
                    return false;
                }
                edit.select_all();
            }
            _ => {
                let Some(typed) = event
                    .text
                    .as_deref()
                    .filter(|text| !text.chars().any(char::is_control))
                else {
                    return false;
                };
                edit.insert(typed);
            }
        }
        true
    }

    fn place_address_caret(&mut self) {
        let Some(rect) = self.find_address_rect() else {
            return;
        };
        let click_x = i32::from(self.input.mouse_x) - rect.x - i32::from(TEXT_FIELD_PADDING);
        if let Some(edit) = &mut self.address_edit {
            edit.place_caret(click_x, &Atlas::new_empty());
        }
    }

    fn find_address_rect(&self) -> Option<NodeRect> {
        let index = self
            .shell_solver
            .elements()
            .iter()
            .position(|element| element.id == ADDRESS)?;
        Some(self.shell_solver.get_node_rect(index))
    }

    fn has_hover_changed(&self) -> bool {
        let shell_hot_id = self.find_shell_hot_id();
        shell_hot_id != self.shell_hot_id
            || self.find_view_hot_id(shell_hot_id) != self.get_active_view().input.hot_id
    }

    fn find_shell_hot_id(&self) -> u64 {
        self.shell_solver
            .hit_test(self.input.mouse_x.into(), self.input.mouse_y.into())
    }

    fn find_view_hot_id(&self, shell_hot_id: u64) -> u64 {
        self.get_view_pointer(shell_hot_id)
            .map_or(0, |[mouse_x, mouse_y]| {
                self.get_active_view()
                    .hit_test(mouse_x.into(), mouse_y.into())
            })
    }

    fn get_view_pointer(&self, shell_hot_id: u64) -> Option<[i16; 2]> {
        let [mouse_x, mouse_y] = [self.input.mouse_x, self.input.mouse_y];
        (shell_hot_id == 0 && mouse_x >= 0 && mouse_y >= BAR_HEIGHT as i16)
            .then_some([mouse_x, mouse_y])
    }

    fn build_frame_context(&self, view_rect: ClipRect, clicked_id: u64) -> FrameContext {
        let [mouse_x, mouse_y] = self.get_view_pointer(self.shell_hot_id).map_or(
            [NO_POINTER, NO_POINTER],
            |[mouse_x, mouse_y]| {
                [
                    (i32::from(mouse_x) - view_rect.min_x) as i16,
                    (i32::from(mouse_y) - view_rect.min_y) as i16,
                ]
            },
        );
        let view = self.get_active_view();
        FrameContext {
            viewport_w: clamp_to_u16((view_rect.max_x - view_rect.min_x).max(0) as u32),
            viewport_h: clamp_to_u16((view_rect.max_y - view_rect.min_y).max(0) as u32),
            mouse_x,
            mouse_y,
            hot_id: view.input.hot_id,
            clicked_id,
            timestamp_us: self.started.elapsed().as_millis() as u64 * 1000,
            scroll_y: view.input.scroll_y,
            ..FrameContext::default()
        }
    }
}

struct WindowInput {
    mouse_x: i16,
    mouse_y: i16,
    pending_click: bool,
    pending_shell_change: bool,
}

struct AddressEdit {
    text: String,
    caret: usize,
    anchor: Option<usize>,
    visible_start: usize,
}

impl AddressEdit {
    fn new(text: String) -> Self {
        Self {
            caret: text.len(),
            anchor: Some(0),
            visible_start: 0,
            text,
        }
    }

    fn get_selection(&self) -> Option<Range<usize>> {
        let anchor = self.anchor?;
        (anchor != self.caret).then(|| anchor.min(self.caret)..anchor.max(self.caret))
    }

    fn clamp_visible_start(&mut self, inner_w: i32, atlas: &impl FontAtlas) {
        self.visible_start = self.visible_start.min(self.caret);
        while self.visible_start < self.caret
            && measure_text_width(
                atlas,
                &self.text[self.visible_start..self.caret],
                TEXT_FIELD_FONT_SIZE,
            ) >= inner_w
        {
            self.visible_start = find_next_char(&self.text, self.visible_start);
        }
    }

    fn measure_cursor(&self, atlas: &impl FontAtlas) -> TextCursor {
        let visible = &self.text[self.visible_start..];
        // @INVARIANT Every position is the width of the prefix from the start of the visible text, because the subpixel phase of a glyph depends on the pen before it and a selection measured from its first character lands off the drawn glyphs
        let measure_to = |index: usize| {
            let prefix = &visible[..index.saturating_sub(self.visible_start)];
            clamp_to_u16(measure_text_width(atlas, prefix, TEXT_FIELD_FONT_SIZE).max(0) as u32)
        };
        let selection = self.get_selection().unwrap_or(self.caret..self.caret);
        TextCursor {
            caret_x: measure_to(self.caret),
            caret_height: atlas.line_height(TEXT_FIELD_FONT_SIZE) as u16,
            selection_start_x: measure_to(selection.start),
            selection_end_x: measure_to(selection.end),
        }
    }

    fn select_all(&mut self) {
        self.anchor = Some(0);
        self.caret = self.text.len();
    }

    fn move_caret(&mut self, to: usize, extends_selection: bool) {
        if extends_selection {
            self.anchor.get_or_insert(self.caret);
        } else {
            self.anchor = None;
        }
        self.caret = to;
    }

    fn place_caret(&mut self, click_x: i32, atlas: &impl FontAtlas) {
        let visible = &self.text[self.visible_start..];
        let nearest = visible
            .char_indices()
            .map(|(start, _)| start)
            .chain([visible.len()])
            .min_by_key(|&end| {
                let prefix_x = measure_text_width(atlas, &visible[..end], TEXT_FIELD_FONT_SIZE);
                (prefix_x - click_x).abs()
            })
            .unwrap_or(0);
        self.move_caret(self.visible_start + nearest, false);
    }

    fn insert(&mut self, typed: &str) {
        let range = self.get_selection().unwrap_or(self.caret..self.caret);
        self.replace(range, typed);
    }

    fn delete_backward(&mut self) {
        let range = self
            .get_selection()
            .unwrap_or_else(|| find_previous_char(&self.text, self.caret)..self.caret);
        self.replace(range, "");
    }

    fn delete_forward(&mut self) {
        let range = self
            .get_selection()
            .unwrap_or_else(|| self.caret..find_next_char(&self.text, self.caret));
        self.replace(range, "");
    }

    fn replace(&mut self, range: Range<usize>, typed: &str) {
        self.visible_start = self.visible_start.min(range.start);
        self.caret = range.start + typed.len();
        self.anchor = None;
        self.text.replace_range(range, typed);
    }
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

fn calculate_tab_strip(window_w: u32, tab_count: usize) -> TabStrip {
    let tab_count = tab_count as u32;
    let gap = u32::from(BAR_GAP);
    let fixed = 2 * u32::from(BAR_PADDING_X)
        + TAB_ROW_BUTTONS * u32::from(BUTTON_HEIGHT)
        + TAB_ROW_GAPS * gap;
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

fn calculate_field_inner_width(rect: NodeRect) -> i32 {
    rect.w - 2 * i32::from(TEXT_FIELD_PADDING)
}

// @INVARIANT A shortcut letter matches the logical key while the layout types ASCII and the physical key only on a layout such as Greek, because KeyCode KeyW sits on the Z of AZERTY
fn is_letter_key(event: &KeyEvent, letter: &str, code: KeyCode) -> bool {
    match &event.logical_key {
        Key::Character(text) if text.is_ascii() => text.eq_ignore_ascii_case(letter),
        _ => event.physical_key == PhysicalKey::Code(code),
    }
}

fn find_previous_char(text: &str, index: usize) -> usize {
    text[..index]
        .char_indices()
        .next_back()
        .map_or(0, |(start, _)| start)
}

fn find_next_char(text: &str, index: usize) -> usize {
    text[index..]
        .chars()
        .next()
        .map_or(index, |ch| index + ch.len_utf8())
}

fn find_word_start(text: &str, index: usize) -> usize {
    let head = text[..index].trim_end_matches(WORD_SEPARATORS);
    head.rfind(WORD_SEPARATORS)
        .map_or(0, |separator| separator + 1)
}

fn find_next_word_start(text: &str, index: usize) -> usize {
    let tail = &text[index..];
    let word_end = tail.find(WORD_SEPARATORS).unwrap_or(tail.len());
    let after_word = &tail[word_end..];
    let separators = after_word.len() - after_word.trim_start_matches(WORD_SEPARATORS).len();
    index + word_end + separators
}

fn write_banner(
    ui: &mut Ui<&mut LayoutSolver>,
    tone: Tone,
    text: &str,
    buttons: impl FnOnce(&mut Ui<&mut LayoutSolver>),
) {
    let theme = ui.theme;
    let banner = ui.style_banner(tone).expand_w();
    ui.container(banner, |ui| {
        let mut icon = [0u8; 4];
        let icon_style = Style::new()
            .font(16)
            .text_color(theme.pick_tone_color(tone));
        ui.text(icon_style, ICON_WARNING.encode_utf8(&mut icon));
        let message = Style::new().expand_w().font(14).text_color(theme.text);
        ui.text(message, text);
        buttons(ui);
    });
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
    ui.kv_row("resizes", format_args!("{}", timings.resizes));
    ui.kv_row("frames", format_args!("{}", timings.frames_presented));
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

#[cfg(test)]
mod tests {
    use super::*;

    // Catches a tab id built from the index, which sends a click or Ctrl+W to the wrong tab after a close, an active index that stays put when a tab to its left closes, and a close of the last tab that leaves a window with no tab or keeps the window open.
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
}
