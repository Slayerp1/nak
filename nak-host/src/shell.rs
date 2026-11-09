#![forbid(unsafe_code)]

use std::borrow::Cow;
use std::fmt;
use std::fmt::Write;
use std::mem;
use std::ops::Range;
use std::path::Path;
use std::time::Instant;

use winit::dpi::PhysicalPosition;
use winit::event::{KeyEvent, MouseScrollDelta};
use winit::keyboard::{Key, KeyCode, ModifiersState, NamedKey, PhysicalKey};
use winit::window::CursorIcon;

use crate::atlas::Atlas;
use crate::layout::{
    ClipRect, FontAtlas, LayoutSolveResult, LayoutSolver, NodeRect, measure_text_width,
};
use crate::pages::HostPage;
use crate::renderer::{FrameSlot, RING_SLOT_BYTES};
use crate::tab::Tab;
use crate::view::{FrameTimings, View, calculate_elapsed_us};
use nak_abi::{
    ALIGN_CENTER_CROSS, ALIGN_CENTER_MAIN, ANCHOR_BOTTOM, ANCHOR_CENTER_X, ANCHOR_CENTER_Y,
    ANCHOR_RIGHT, FrameContext, GpuPrimitive, ICON_CLOSE, ICON_DEVTOOLS, ICON_MENU, ICON_RELOAD,
    ICON_SPLIT, ICON_WARNING, LAYOUT_COL, LAYOUT_EXPAND_H, LAYOUT_EXPAND_W, LAYOUT_OVERLAY,
    LAYOUT_RGBA_BUFFER, LAYOUT_ROW, LAYOUT_WRAP, UiElement,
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
const DIVIDER_BAND_PX: u16 = 8;
const DIVIDER_LINE_PX: u16 = 2;
const DEVTOOLS_ALPHA: u8 = 0xE0;
const DEVTOOLS_WIDTH: u16 = 300;
const DEVTOOLS_HEIGHT: u16 = 340;
const DEVTOOLS_PADDING: u16 = 8;
const DEVTOOLS_CONTENT_WIDTH: u16 = DEVTOOLS_WIDTH - 2 * DEVTOOLS_PADDING;
const DEVTOOLS_GAP: u16 = 6;
const DEVTOOLS_ROW_GAP: u16 = 2;
const DEVTOOLS_TAB_HEIGHT: u16 = 24;
const DEVTOOLS_TAB_PADDING: u16 = 8;
const DEVTOOLS_FONT_PX: u16 = 12;
const DEVTOOLS_TABS: [DevToolsTab; 4] = [
    DevToolsTab::Performance,
    DevToolsTab::Elements,
    DevToolsTab::Memory,
    DevToolsTab::Network,
];
const PRESENT_BUTTON_HEIGHT: u16 = 20;
const GAUGE_HEIGHT: u16 = 8;
const INSPECTOR_CONTENT_ALPHA: u8 = 0x55;
const INSPECTOR_PADDING_ALPHA: u8 = 0x44;
const ELEMENT_BYTES: u64 = size_of::<UiElement>() as u64;
const LAYOUT_FLAG_NAMES: [LayoutFlagName; 13] = [
    LayoutFlagName::new(LAYOUT_ROW, "ROW"),
    LayoutFlagName::new(LAYOUT_COL, "COL"),
    LayoutFlagName::new(LAYOUT_WRAP, "WRAP"),
    LayoutFlagName::new(LAYOUT_EXPAND_W, "EXPAND_W"),
    LayoutFlagName::new(LAYOUT_EXPAND_H, "EXPAND_H"),
    LayoutFlagName::new(ALIGN_CENTER_MAIN, "CENTER_MAIN"),
    LayoutFlagName::new(ALIGN_CENTER_CROSS, "CENTER_CROSS"),
    LayoutFlagName::new(LAYOUT_RGBA_BUFFER, "RGBA_BUFFER"),
    LayoutFlagName::new(LAYOUT_OVERLAY, "OVERLAY"),
    LayoutFlagName::new(ANCHOR_RIGHT, "ANCHOR_RIGHT"),
    LayoutFlagName::new(ANCHOR_BOTTOM, "ANCHOR_BOTTOM"),
    LayoutFlagName::new(ANCHOR_CENTER_X, "ANCHOR_CENTER_X"),
    LayoutFlagName::new(ANCHOR_CENTER_Y, "ANCHOR_CENTER_Y"),
];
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
// @INVARIANT The atlas bakes the Greek block and has no U+00B5, so the micro sign of the DevTools rows is the Greek mu U+03BC
const MICROSECONDS: &str = "\u{3bc}s";
const TAB_ID_NAME: &str = "tab";
const TAB_CLOSE_ID_NAME: &str = "tab_close";
const RELOAD_VIEW_ID_NAME: &str = "reload_view";
const RESUME_ID_NAME: &str = "resume";
const MENU: u64 = id("menu");
const OPEN_ABOUT: u64 = id("open_about");
const OPEN_LICENSES: u64 = id("open_licenses");
const MENU_DEVTOOLS: u64 = id("menu_devtools");
const NEW_TAB: u64 = id("new_tab");
const ADDRESS: u64 = id("address");
const RELOAD: u64 = id("reload");
const SPLIT: u64 = id("split");
const DEVTOOLS: u64 = id("devtools");
const PERFORMANCE_TAB: u64 = id("performance_tab");
const ELEMENTS_TAB: u64 = id("elements_tab");
const MEMORY_TAB: u64 = id("memory_tab");
const NETWORK_TAB: u64 = id("network_tab");
const PRESENT_MODE: u64 = id("present_mode");
const CLOSE: u64 = id("close");
const DIVIDER_X: u64 = id("divider_x");
const DIVIDER_Y: u64 = id("divider_y");
const DISMISS_OPEN_ERROR: u64 = id("dismiss_open_error");
const ABOUT_CLOSE: u64 = id("about_close");
// @INVARIANT These five ids give the shell hit test a nonzero id over the bar, banner, menu, About and DevTools boxes, which keeps hover and clicks away from the View underneath, and no code compares them
const BAR: u64 = id("bar");
const BANNER: u64 = id("banner");
const MENU_PANEL: u64 = id("menu_panel");
const ABOUT_PANEL: u64 = id("about_panel");
const DEVTOOLS_PANEL: u64 = id("devtools_panel");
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
    devtools_visible: bool,
    devtools_tab: DevToolsTab,
    inspected_element: Option<InspectedElement>,
    present_mode_requested: bool,
    about_visible: bool,
    timings: FrameTimings,
    started: Instant,
    shell_hot_id: u64,
    pointer_view: Option<usize>,
    body_rect: ClipRect,
    dragged_divider: Option<u64>,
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
            devtools_visible: false,
            devtools_tab: DevToolsTab::Performance,
            inspected_element: None,
            present_mode_requested: false,
            about_visible: false,
            timings: FrameTimings::default(),
            started: Instant::now(),
            shell_hot_id: 0,
            pointer_view: None,
            body_rect: ClipRect::default(),
            dragged_divider: None,
            scroll_line_px: Atlas::new_empty().line_height(SCROLL_FONT_PX) as f32,
        }
    }

    pub fn get_title(&self) -> Cow<'_, str> {
        self.get_active_view().get_title()
    }

    pub fn render_opening_frame(&mut self, window_w: u32, window_h: u32) {
        let index = self.get_tab().active_view;
        self.render_view_opening_frame(index, window_w, window_h);
    }

    pub fn render_frame(&mut self, slot: &mut FrameSlot<'_>) -> Result<ShellFrame, String> {
        let window_w = slot.viewport_w;
        let window_h = slot.viewport_h;
        self.body_rect = calculate_body_rect(window_w, window_h);
        self.shell_hot_id = self.find_shell_hot_id();
        let clicked = mem::take(&mut self.input.pending_click);
        let shell_clicked_id = if clicked { self.shell_hot_id } else { 0 };
        if clicked {
            self.dismiss_on_press(shell_clicked_id);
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
        let pointer_view = self.find_pointer_view(self.shell_hot_id);
        self.pointer_view = pointer_view;
        let view_clicked = clicked && shell_clicked_id == 0;
        if view_clicked && let Some(index) = pointer_view {
            self.get_tab_mut().active_view = index;
        }

        let rects = self.get_tab().calculate_view_rects(self.body_rect);
        let view_capacity = slot.primitives.len() - SHELL_PRIMITIVES;
        let mut atlas = Atlas::new(&mut *slot.atlas_dynamic, slot.atlas_dynamic_base);
        let mut view_primitives = 0;
        let mut view_dropped = 0;
        let view_count = self.get_tab().views.len();
        let active_view = self.get_tab().active_view;
        self.timings.solve_us = 0.0;
        self.timings.views_solve_us = 0.0;
        self.timings.views = view_count;
        for (index, &view_rect) in rects.iter().enumerate().take(view_count) {
            let has_pointer = pointer_view == Some(index);
            let solved = self.update_view(
                index,
                view_rect,
                has_pointer,
                index == active_view,
                view_clicked && has_pointer,
                &mut atlas,
                &mut slot.primitives[view_primitives..view_capacity],
            );
            view_primitives += solved.emitted_primitives;
            view_dropped += solved.dropped_primitives;
        }
        self.update_inspected_element();

        let shell_started = Instant::now();
        self.build_shell_ui(window_w, shell_clicked_id);
        let shell_solved =
            self.solve_shell(window_w, window_h, &mut slot.primitives[view_primitives..])?;
        self.shell_hot_id = shell_solved.hot_id;
        self.timings.shell_us = rerun_us + calculate_elapsed_us(shell_started);
        let total_primitives = view_primitives + shell_solved.emitted_primitives;
        self.timings.total_primitives = total_primitives;
        self.timings.dropped_primitives = view_dropped + shell_solved.dropped_primitives;
        Ok(ShellFrame {
            primitive_count: total_primitives,
            exit_requested: false,
            cursor: self.pick_cursor_icon(),
            cycle_present_mode: mem::take(&mut self.present_mode_requested),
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
        if let Some(divider) = self.dragged_divider {
            return self.move_divider(divider);
        }
        let hover_changed = self.has_hover_changed();
        self.update_inspected_element() || hover_changed
    }

    pub fn record_pointer_left(&mut self) -> bool {
        self.input.mouse_x = NO_POINTER;
        self.input.mouse_y = NO_POINTER;
        self.has_hover_changed()
    }

    pub fn record_click(&mut self) {
        let shell_hot_id = self.find_shell_hot_id();
        if [DIVIDER_X, DIVIDER_Y].contains(&shell_hot_id) {
            self.dragged_divider = Some(shell_hot_id);
            self.dismiss_on_press(shell_hot_id);
            return;
        }
        self.input.pending_click = true;
    }

    pub fn end_divider_drag(&mut self) -> bool {
        self.dragged_divider.take().is_some()
    }

    pub fn record_modifiers(&mut self, modifiers: ModifiersState) {
        self.modifiers = modifiers;
    }

    pub fn scroll(&mut self, delta: MouseScrollDelta) -> bool {
        let Some(index) = self.find_pointer_view(self.find_shell_hot_id()) else {
            return false;
        };
        let line_px = self.scroll_line_px;
        let view = self.get_view_mut(index);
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

    fn render_view_opening_frame(&mut self, index: usize, window_w: u32, window_h: u32) {
        self.inspected_element = None;
        self.body_rect = calculate_body_rect(window_w, window_h);
        let view_rect = self.get_tab().calculate_view_rects(self.body_rect)[index];
        let has_pointer = self.find_pointer_view(self.shell_hot_id) == Some(index);
        let rendered = self.render_view(index, view_rect, has_pointer, 0);
        if index == self.get_tab().active_view {
            self.record_guest_timings(&rendered);
        }
        // @INVARIANT The throttle counts only frames driven by an event, so the opening frame and a Reload never count toward it
        self.get_view_mut(index).reset_hot_frames();
    }

    fn render_view(
        &mut self,
        index: usize,
        view_rect: ClipRect,
        has_pointer: bool,
        clicked_id: u64,
    ) -> FrameTimings {
        let context = self.build_frame_context(index, view_rect, has_pointer, clicked_id);
        let mut timings = FrameTimings::default();
        self.get_view_mut(index).render(context, &mut timings);
        timings
    }

    fn record_guest_timings(&mut self, rendered: &FrameTimings) {
        self.timings.guest_us = rendered.guest_us;
        self.timings.guest_instructions = rendered.guest_instructions;
        self.timings.pass0_us = rendered.pass0_us;
    }

    fn update_view(
        &mut self,
        index: usize,
        view_rect: ClipRect,
        has_pointer: bool,
        is_active: bool,
        clicked: bool,
        atlas: &mut Atlas,
        primitives: &mut [GpuPrimitive],
    ) -> LayoutSolveResult {
        let mut rendered = None;
        let view_hot_id = self.find_view_hot_id(index, has_pointer);
        let view = self.get_view(index);
        if (clicked || view_hot_id != view.input.hot_id) && view.is_running() {
            self.get_view_mut(index).input.hot_id = view_hot_id;
            let clicked_id = if clicked { view_hot_id } else { 0 };
            rendered = Some(self.render_view(index, view_rect, has_pointer, clicked_id));
        }
        let mark = atlas.mark();
        let solve_started = Instant::now();
        let mut solved = self.solve_view(index, view_rect, has_pointer, atlas, primitives);
        let mut solve_us = calculate_elapsed_us(solve_started);
        let view = self.get_view_mut(index);
        if solved.hot_id != view.input.hot_id && view.is_running() {
            view.input.hot_id = solved.hot_id;
            rendered = Some(self.render_view(index, view_rect, has_pointer, 0));
            // @INVARIANT The second solve of a View rewinds the atlas to the mark of its first, so its RGBA buffers are allocated once per frame and the next View starts after them
            atlas.rewind(mark);
            let solve_started = Instant::now();
            solved = self.solve_view(index, view_rect, has_pointer, atlas, primitives);
            solve_us += calculate_elapsed_us(solve_started);
        }
        let view = self.get_view_mut(index);
        view.input.hot_id = solved.hot_id;
        let elements = view.count_elements();
        self.timings.views_solve_us += solve_us;
        if is_active {
            if let Some(rendered) = &rendered {
                self.record_guest_timings(rendered);
            }
            self.timings.solve_us = solve_us;
            self.timings.elements = elements;
            self.timings.primitives = solved.emitted_primitives;
        }
        solved
    }

    fn apply_shell_action(&mut self, id: u64, window_w: u32, window_h: u32) -> bool {
        if id != MENU {
            self.menu_visible = false;
        }
        if let Some(devtools_tab) = DEVTOOLS_TABS
            .into_iter()
            .find(|devtools_tab| devtools_tab.get_id() == id)
        {
            self.devtools_tab = devtools_tab;
            return true;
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
            RELOAD => {
                let index = self.get_tab().active_view;
                self.reload_view(index, window_w, window_h);
            }
            SPLIT => self.cycle_split(window_w, window_h),
            DEVTOOLS | MENU_DEVTOOLS => self.devtools_visible = !self.devtools_visible,
            PRESENT_MODE => self.present_mode_requested = true,
            DISMISS_OPEN_ERROR => self.get_tab_mut().open_error = None,
            ABOUT_CLOSE => self.about_visible = false,
            CLOSE => self.exit_requested = true,
            _ => {
                if let Some(index) = self.find_tab_index(TAB_CLOSE_ID_NAME, id) {
                    self.close_tab_at(index);
                } else if let Some(index) = self.find_tab_index(TAB_ID_NAME, id) {
                    self.select_tab(index);
                } else if let Some(index) = self.find_view_index(RELOAD_VIEW_ID_NAME, id) {
                    self.reload_view(index, window_w, window_h);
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
        atlas: &mut Atlas,
        primitives: &mut [GpuPrimitive],
    ) -> LayoutSolveResult {
        let [mouse_x, mouse_y] = if has_pointer {
            [self.input.mouse_x, self.input.mouse_y]
        } else {
            [NO_POINTER, NO_POINTER]
        };
        self.get_view_mut(index)
            .solve(view_rect, mouse_x.into(), mouse_y.into(), atlas, primitives)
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
        let body_rect = self.body_rect;
        let rects = tab.calculate_view_rects(body_rect);
        let highlighted_divider = self.dragged_divider.unwrap_or(self.shell_hot_id);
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
        let devtools_visible = self.devtools_visible;
        let devtools_tab = self.devtools_tab;
        let about_visible = self.about_visible;
        let inspected = self
            .find_inspected_element()
            .filter(|_| devtools_visible && devtools_tab == DevToolsTab::Elements);
        let pointer_view = self.find_pointer_view(self.shell_hot_id);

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
            write_cells(ui, tab, &rects);
            write_dividers(ui, tab, body_rect, &rects, highlighted_divider);
            if let Some(inspected) = inspected
                && pointer_view == Some(inspected.view_index)
            {
                write_inspector_boxes(
                    ui,
                    &tab.views[inspected.view_index],
                    inspected.element_index,
                    rects[inspected.view_index],
                );
            }
            if about_visible || devtools_visible {
                ui.container(Style::new().overlay().col().expand_w().expand_h(), |ui| {
                    ui.node(Style::new().h(BAR_HEIGHT));
                    let layer = Style::new().col().expand_w().expand_h().pad(BODY_PADDING);
                    ui.container(layer, |ui| {
                        if about_visible {
                            write_about(ui);
                        }
                        if devtools_visible {
                            write_devtools(ui, devtools_tab, &timings, tab, inspected);
                        }
                    });
                });
            }
            if menu_visible {
                write_overlay_at(ui, BAR_PADDING_X, BAR_ROW_HEIGHT, write_menu);
            }
        });
    }

    fn reload_view(&mut self, index: usize, window_w: u32, window_h: u32) {
        if self.get_view_mut(index).reload() {
            self.render_view_opening_frame(index, window_w, window_h);
        }
    }

    fn cycle_split(&mut self, window_w: u32, window_h: u32) {
        self.inspected_element = None;
        let added = self.get_tab_mut().cycle_split();
        for &index in added {
            self.render_view_opening_frame(index, window_w, window_h);
        }
        if !added.is_empty() {
            self.address_edit = None;
            self.focus_address();
        }
    }

    fn dismiss_on_press(&mut self, shell_clicked_id: u64) {
        if shell_clicked_id != MENU && mem::take(&mut self.menu_visible) {
            self.input.pending_shell_change = true;
        }
        if ![ADDRESS, DISMISS_OPEN_ERROR].contains(&shell_clicked_id) {
            self.address_edit = None;
        }
    }

    fn move_divider(&mut self, divider: u64) -> bool {
        let body = self.body_rect;
        let mouse_x = i32::from(self.input.mouse_x);
        let mouse_y = i32::from(self.input.mouse_y);
        let tab = self.get_tab_mut();
        if divider == DIVIDER_X {
            tab.move_divider(0, body.min_x, body.max_x, mouse_x)
        } else {
            tab.move_divider(1, body.min_y, body.max_y, mouse_y)
        }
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
        self.render_opening_frame(window_w, window_h);
    }

    fn open_address(&mut self, window_w: u32, window_h: u32) {
        let Some(edit) = &self.address_edit else {
            return;
        };
        let opened = View::open(&edit.text);
        let tab = self.get_tab_mut();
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
        self.inspected_element = None;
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

    fn find_view_index(&self, id_name: &str, clicked_id: u64) -> Option<usize> {
        (0..self.get_tab().views.len()).find(|&index| id_idx(id_name, index as u32) == clicked_id)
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
                Some(id_idx(TAB_CLOSE_ID_NAME, self.get_tab().serial))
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
        let pointer_view = self.find_pointer_view(shell_hot_id);
        shell_hot_id != self.shell_hot_id
            || pointer_view != self.pointer_view
            || (0..self.get_tab().views.len()).any(|index| {
                let view_hot_id = self.find_view_hot_id(index, pointer_view == Some(index));
                view_hot_id != self.get_view(index).input.hot_id
            })
    }

    fn find_shell_hot_id(&self) -> u64 {
        self.shell_solver
            .hit_test(self.input.mouse_x.into(), self.input.mouse_y.into())
    }

    fn find_pointer_view(&self, shell_hot_id: u64) -> Option<usize> {
        if shell_hot_id != 0 || self.dragged_divider.is_some() {
            return None;
        }
        self.get_tab().find_view_at(
            self.body_rect,
            self.input.mouse_x.into(),
            self.input.mouse_y.into(),
        )
    }

    fn find_view_hot_id(&self, index: usize, has_pointer: bool) -> u64 {
        if !has_pointer {
            return 0;
        }
        self.get_view(index)
            .hit_test(self.input.mouse_x.into(), self.input.mouse_y.into())
    }

    fn update_inspected_element(&mut self) -> bool {
        if !self.devtools_visible || self.devtools_tab != DevToolsTab::Elements {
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
        if found.is_none() || found == self.inspected_element {
            return false;
        }
        self.inspected_element = found;
        true
    }

    fn find_inspected_element(&self) -> Option<InspectedElement> {
        let tab = self.get_tab();
        self.inspected_element.filter(|inspected| {
            inspected.serial == tab.serial
                && tab.views.get(inspected.view_index).is_some_and(|view| {
                    inspected.element_index < view.get_solver().count_solved_nodes()
                })
        })
    }

    fn pick_cursor_icon(&self) -> CursorIcon {
        match self.dragged_divider.unwrap_or(self.shell_hot_id) {
            DIVIDER_X => CursorIcon::ColResize,
            DIVIDER_Y => CursorIcon::RowResize,
            _ => CursorIcon::Default,
        }
    }

    fn build_frame_context(
        &self,
        index: usize,
        view_rect: ClipRect,
        has_pointer: bool,
        clicked_id: u64,
    ) -> FrameContext {
        let [mouse_x, mouse_y] = if has_pointer {
            [
                (i32::from(self.input.mouse_x) - view_rect.min_x) as i16,
                (i32::from(self.input.mouse_y) - view_rect.min_y) as i16,
            ]
        } else {
            [NO_POINTER, NO_POINTER]
        };
        let view = self.get_view(index);
        FrameContext {
            viewport_w: calculate_rect_width(view_rect),
            viewport_h: calculate_rect_height(view_rect),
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

#[derive(Copy, Clone, PartialEq, Eq)]
enum DevToolsTab {
    Performance,
    Elements,
    Memory,
    Network,
}

impl DevToolsTab {
    fn get_id(self) -> u64 {
        match self {
            Self::Performance => PERFORMANCE_TAB,
            Self::Elements => ELEMENTS_TAB,
            Self::Memory => MEMORY_TAB,
            Self::Network => NETWORK_TAB,
        }
    }

    fn get_label(self) -> &'static str {
        match self {
            Self::Performance => "Performance",
            Self::Elements => "Elements",
            Self::Memory => "Memory",
            Self::Network => "Network",
        }
    }
}

#[derive(Copy, Clone, PartialEq, Eq)]
struct InspectedElement {
    serial: u32,
    view_index: usize,
    element_index: usize,
}

struct LayoutFlagName {
    flag: u32,
    name: &'static str,
}

impl LayoutFlagName {
    const fn new(flag: u32, name: &'static str) -> Self {
        Self { flag, name }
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

fn write_overlay_at(
    ui: &mut Ui<&mut LayoutSolver>,
    x: u16,
    y: u16,
    children: impl FnOnce(&mut Ui<&mut LayoutSolver>),
) {
    ui.container(Style::new().overlay().col(), |ui| {
        ui.node(Style::new().h(y));
        ui.container(Style::new().row(), |ui| {
            ui.node(Style::new().w(x));
            children(ui);
        });
    });
}

fn write_performance_rows(ui: &mut Ui<&mut LayoutSolver>, timings: &FrameTimings) {
    write_us_row(ui, "guest", timings.guest_us);
    ui.kv_row(
        "instructions",
        format_args!("{}", timings.guest_instructions),
    );
    write_us_row(ui, "pass 0", timings.pass0_us);
    write_us_row(ui, "solve", timings.solve_us);
    ui.kv_row(
        "view",
        format_args!(
            "{} elements, {} prims",
            timings.elements, timings.primitives
        ),
    );
    ui.kv_row(
        "views",
        format_args!(
            "{} panes, {:.1} {MICROSECONDS}",
            timings.views, timings.views_solve_us
        ),
    );
    write_us_row(ui, "shell", timings.shell_us);
    write_us_row(ui, "record+submit", timings.record_submit_us);
    write_us_row(ui, "gpu", timings.gpu_us);
    write_us_row(ui, "frame", timings.frame_us);
    ui.kv_row("draws", format_args!("1, descriptors: 0"));
    let ring_used_kb = (timings.total_primitives * size_of::<GpuPrimitive>()).div_ceil(1024);
    ui.kv_row("ring", format_args!("{ring_used_kb} / {RING_SLOT_KB} KB"));
    if timings.dropped_primitives > 0 {
        ui.kv_row("dropped", format_args!("{}", timings.dropped_primitives));
    }
    ui.kv_row_with("present", |ui| {
        let button = ui
            .style_button(PRESENT_MODE, Variant::Secondary)
            .h(PRESENT_BUTTON_HEIGHT)
            .pad_xy(DEVTOOLS_TAB_PADDING, 0)
            .font(DEVTOOLS_FONT_PX);
        ui.text(button, timings.present_mode);
    });
    ui.kv_row("resizes", format_args!("{}", timings.resizes));
    ui.kv_row("frames", format_args!("{}", timings.frames_presented));
}

fn write_elements_rows(
    ui: &mut Ui<&mut LayoutSolver>,
    tab: &Tab,
    inspected: Option<InspectedElement>,
) {
    let Some(inspected) = inspected else {
        ui.kv_row("element", format_args!("none, point at a pane"));
        return;
    };
    let solver = tab.views[inspected.view_index].get_solver();
    let element = solver.elements()[inspected.element_index];
    let rect = solver.get_node_rect(inspected.element_index);
    ui.kv_row(
        "element",
        format_args!(
            "{} in pane {}",
            inspected.element_index, inspected.view_index
        ),
    );
    if element.parent_idx == u32::MAX {
        ui.kv_row("parent", format_args!("none, the root"));
    } else {
        ui.kv_row("parent", format_args!("{}", element.parent_idx));
    }
    ui.kv_row(
        "rect",
        format_args!("x {}, y {}, w {}, h {}", rect.x, rect.y, rect.w, rect.h),
    );
    write_wide_row(
        ui,
        "flags",
        format_args!("{}", format_layout_flags(element.layout_flags)),
    );
    let [top, right, bottom, left] = element.padding;
    ui.kv_row("padding", format_args!("{top} {right} {bottom} {left}"));
    ui.kv_row("gap", format_args!("{}", element.gap));
    ui.kv_row("font", format_args!("{}", element.font_size));
    ui.kv_row("text", format_args!("{} B", element.text_len));
    if element.id != 0 {
        ui.kv_row("id", format_args!("{:016x}", element.id));
    }
}

fn write_memory_rows(ui: &mut Ui<&mut LayoutSolver>, view: &View) {
    let Some(guest) = view.get_guest() else {
        ui.kv_row("source", format_args!("host page, no arena"));
        return;
    };
    let header = guest.read_header();
    let frame = guest.read_frame_context();
    let element_bytes = u64::from(frame.element_count) * ELEMENT_BYTES;
    let tail_bytes = u64::from(frame.frame_bytes_used);
    ui.kv_row(
        "elements",
        format_args!(
            "{} x {ELEMENT_BYTES} B = {element_bytes} B",
            frame.element_count
        ),
    );
    ui.kv_row("frame tail", format_args!("{tail_bytes} B"));
    ui.kv_row("frame arena", format_args!("{} B", header.frame_arena_size));
    write_frame_gauge(
        ui,
        element_bytes,
        tail_bytes,
        u64::from(header.frame_arena_size),
    );
    ui.kv_row(
        "heap",
        format_args!("{} B, usage: guest-side", header.heap_size),
    );
    ui.kv_row("stack", format_args!("{} B", header.stack_size));
}

fn write_frame_gauge(
    ui: &mut Ui<&mut LayoutSolver>,
    element_bytes: u64,
    tail_bytes: u64,
    arena_bytes: u64,
) {
    let theme = ui.theme;
    let width = u64::from(DEVTOOLS_CONTENT_WIDTH);
    let arena_bytes = arena_bytes.max(1);
    let left = (element_bytes * width / arena_bytes).min(width);
    let right = (tail_bytes * width / arena_bytes).min(width - left);
    let gauge = Style::new()
        .row()
        .w(DEVTOOLS_CONTENT_WIDTH)
        .h(GAUGE_HEIGHT)
        .radius(2)
        .bg(theme.surface_hover);
    ui.container(gauge, |ui| {
        ui.node(
            Style::new()
                .w(left as u16)
                .h(GAUGE_HEIGHT)
                .bg(theme.primary),
        );
        ui.node(Style::new().expand_w());
        ui.node(
            Style::new()
                .w(right as u16)
                .h(GAUGE_HEIGHT)
                .bg(theme.warning),
        );
    });
}

fn write_network_rows(ui: &mut Ui<&mut LayoutSolver>, view: &View) {
    let Some(guest) = view.get_guest() else {
        ui.kv_row("source", format_args!("host page"));
        return;
    };
    let header = guest.read_header();
    write_wide_row(ui, "address", format_args!("{}", view.get_address()));
    ui.kv_row("image", format_args!("{} B", guest.get_image_len()));
    ui.kv_row("code", format_args!("{} B", header.code_size));
    ui.kv_row("rodata", format_args!("{} B", header.rodata_size));
    ui.kv_row("data", format_args!("{} B", header.data_size));
    ui.kv_row("bss", format_args!("{} B", header.bss_size));
    write_wide_row(ui, "app id", format_args!("{}", format_hex(&header.app_id)));
    ui.kv_row("app version", format_args!("{}", header.app_version));
    ui.kv_row(
        "pubkey",
        format_args!("{}", format_hex(&header.pubkey[..8])),
    );
    write_us_row(ui, "verify", guest.get_verify_us());
}

fn write_wide_row(ui: &mut Ui<&mut LayoutSolver>, key: &str, value: fmt::Arguments<'_>) {
    ui.kv_row_with(key, |_| {});
    let value_style = Style::new()
        .wrap()
        .w(DEVTOOLS_CONTENT_WIDTH)
        .font(DEVTOOLS_FONT_PX)
        .text_color(ui.theme.text);
    ui.text_fmt(value_style, value);
}

fn write_us_row(ui: &mut Ui<&mut LayoutSolver>, key: &str, us: f64) {
    ui.kv_row(key, format_args!("{us:.1} {MICROSECONDS}"));
}

fn format_layout_flags(flags: u32) -> String {
    let capacity = LAYOUT_FLAG_NAMES
        .iter()
        .map(|flag| flag.name.len() + 1)
        .sum();
    let mut names = String::with_capacity(capacity);
    for flag in LAYOUT_FLAG_NAMES
        .iter()
        .filter(|flag| flags & flag.flag != 0)
    {
        if !names.is_empty() {
            names.push(' ');
        }
        names.push_str(flag.name);
    }
    if names.is_empty() {
        names.push_str("none");
    }
    names
}

fn format_hex(bytes: &[u8]) -> String {
    let mut hex = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

fn write_cells(ui: &mut Ui<&mut LayoutSolver>, tab: &Tab, rects: &[ClipRect; 4]) {
    let columns = if tab.split.has_cut_x() { 2 } else { 1 };
    let rows = tab.views.len() / columns;
    ui.container(Style::new().col(), |ui| {
        for row in 0..rows {
            ui.container(Style::new().row(), |ui| {
                for column in 0..columns {
                    let index = row * columns + column;
                    write_cell(ui, tab, index, rects[index]);
                }
            });
        }
    });
}

fn write_cell(ui: &mut Ui<&mut LayoutSolver>, tab: &Tab, index: usize, rect: ClipRect) {
    let theme = ui.theme;
    let is_active = index == tab.active_view;
    let cell = Style::new()
        .col()
        .w(calculate_rect_width(rect))
        .h(calculate_rect_height(rect))
        .pad(BODY_PADDING);
    let cell = if is_active && tab.views.len() > 1 {
        cell.border(theme.primary, 1)
    } else {
        cell
    };
    let banner = tab.views[index].get_banner();
    let open_error = tab.open_error.as_deref().filter(|_| is_active);
    ui.container(cell, |ui| {
        if open_error.is_none() && banner.is_none() {
            return;
        }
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
            if let Some(banner) = &banner {
                write_banner(ui, banner.tone, &banner.text, |ui| {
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

fn write_dividers(
    ui: &mut Ui<&mut LayoutSolver>,
    tab: &Tab,
    body_rect: ClipRect,
    rects: &[ClipRect; 4],
    highlighted: u64,
) {
    let theme = ui.theme;
    let pick_line_color = |divider| {
        if highlighted == divider {
            theme.primary
        } else {
            theme.border
        }
    };
    let band_offset = i32::from(DIVIDER_BAND_PX / 2);
    if tab.split.has_cut_x() {
        let line_color = pick_line_color(DIVIDER_X);
        let x = clamp_offset(rects[0].max_x - band_offset);
        write_overlay_at(ui, x, clamp_offset(body_rect.min_y), |ui| {
            let band = Style::new()
                .row()
                .center_main()
                .w(DIVIDER_BAND_PX)
                .h(calculate_rect_height(body_rect))
                .id(DIVIDER_X);
            ui.container(band, |ui| {
                let line = Style::new().w(DIVIDER_LINE_PX).expand_h().bg(line_color);
                ui.node(line);
            });
        });
    }
    if tab.split.has_cut_y() {
        let line_color = pick_line_color(DIVIDER_Y);
        let y = clamp_offset(rects[0].max_y - band_offset);
        write_overlay_at(ui, clamp_offset(body_rect.min_x), y, |ui| {
            let band = Style::new()
                .col()
                .center_main()
                .w(calculate_rect_width(body_rect))
                .h(DIVIDER_BAND_PX)
                .id(DIVIDER_Y);
            ui.container(band, |ui| {
                let line = Style::new().h(DIVIDER_LINE_PX).expand_w().bg(line_color);
                ui.node(line);
            });
        });
    }
}

fn write_menu(ui: &mut Ui<&mut LayoutSolver>) {
    let panel = ui
        .style_panel()
        .col()
        .w(MENU_WIDTH)
        .pad(MENU_PADDING)
        .gap(MENU_GAP)
        .id(MENU_PANEL);
    ui.container(panel, |ui| {
        let about = ui.style_button(OPEN_ABOUT, Variant::Ghost).expand_w();
        ui.text(about, "About");
        let licenses = ui.style_button(OPEN_LICENSES, Variant::Ghost).expand_w();
        ui.text(licenses, "Licenses");
        let devtools = ui.style_button(MENU_DEVTOOLS, Variant::Ghost).expand_w();
        ui.text(devtools, "DevTools");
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
        ui.text_fmt(heading, format_args!("nak {}", env!("CARGO_PKG_VERSION")));
        ui.icon_button(ABOUT_CLOSE, ICON_CLOSE);
    });
}

fn write_devtools(
    ui: &mut Ui<&mut LayoutSolver>,
    current: DevToolsTab,
    timings: &FrameTimings,
    tab: &Tab,
    inspected: Option<InspectedElement>,
) {
    let panel = ui
        .style_panel()
        .col()
        .overlay()
        .anchor_right()
        .anchor_bottom()
        .w(DEVTOOLS_WIDTH)
        .h(DEVTOOLS_HEIGHT)
        .pad(DEVTOOLS_PADDING)
        .gap(DEVTOOLS_GAP)
        .bg(with_alpha(ui.theme.surface, DEVTOOLS_ALPHA))
        .id(DEVTOOLS_PANEL);
    ui.container(panel, |ui| {
        ui.container(Style::new().row().gap(DEVTOOLS_ROW_GAP), |ui| {
            for devtools_tab in DEVTOOLS_TABS {
                write_devtools_tab(ui, devtools_tab, devtools_tab == current);
            }
        });
        ui.container(
            Style::new().col().gap(DEVTOOLS_ROW_GAP),
            |ui| match current {
                DevToolsTab::Performance => write_performance_rows(ui, timings),
                DevToolsTab::Elements => write_elements_rows(ui, tab, inspected),
                DevToolsTab::Memory => write_memory_rows(ui, tab.get_active_view()),
                DevToolsTab::Network => write_network_rows(ui, tab.get_active_view()),
            },
        );
    });
}

fn write_devtools_tab(ui: &mut Ui<&mut LayoutSolver>, devtools_tab: DevToolsTab, selected: bool) {
    let variant = if selected {
        Variant::Secondary
    } else {
        Variant::Ghost
    };
    let style = ui
        .style_button(devtools_tab.get_id(), variant)
        .h(DEVTOOLS_TAB_HEIGHT)
        .pad_xy(DEVTOOLS_TAB_PADDING, 0)
        .font(DEVTOOLS_FONT_PX);
    ui.text(style, devtools_tab.get_label());
}

fn write_inspector_boxes(
    ui: &mut Ui<&mut LayoutSolver>,
    view: &View,
    element_index: usize,
    pane: ClipRect,
) {
    let theme = ui.theme;
    let solver = view.get_solver();
    let rect = solver.get_node_rect(element_index);
    let [top, right, bottom, left] = solver.elements()[element_index].padding.map(i32::from);
    let outer = ClipRect {
        min_x: rect.x,
        min_y: rect.y,
        max_x: rect.x.saturating_add(rect.w.max(0)),
        max_y: rect.y.saturating_add(rect.h.max(0)),
    };
    let content = ClipRect {
        min_x: outer.min_x.saturating_add(left),
        min_y: outer.min_y.saturating_add(top),
        max_x: outer.max_x.saturating_sub(right),
        max_y: outer.max_y.saturating_sub(bottom),
    };
    let padding_fill = Style::new().bg(with_alpha(theme.warning, INSPECTOR_PADDING_ALPHA));
    write_inspector_box(ui, pane.intersect(outer), padding_fill);
    let content_fill = Style::new().bg(with_alpha(theme.primary, INSPECTOR_CONTENT_ALPHA));
    write_inspector_box(ui, pane.intersect(content), content_fill);
    let clip_border = Style::new().border(theme.danger, 1);
    write_inspector_box(
        ui,
        pane.intersect(solver.get_node_clip(element_index)),
        clip_border,
    );
}

fn write_inspector_box(ui: &mut Ui<&mut LayoutSolver>, rect: ClipRect, style: Style) {
    if rect.is_empty() {
        return;
    }
    let x = clamp_offset(rect.min_x);
    let y = clamp_offset(rect.min_y);
    write_overlay_at(ui, x, y, |ui| {
        let size = style
            .w(calculate_rect_width(rect))
            .h(calculate_rect_height(rect));
        ui.node(size);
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

fn calculate_rect_width(rect: ClipRect) -> u16 {
    clamp_offset(rect.max_x - rect.min_x)
}

fn calculate_rect_height(rect: ClipRect) -> u16 {
    clamp_offset(rect.max_y - rect.min_y)
}

fn clamp_offset(value: i32) -> u16 {
    clamp_to_u16(value.max(0) as u32)
}

fn clamp_to_i32(value: u32) -> i32 {
    i32::try_from(value).unwrap_or(i32::MAX)
}

fn clamp_to_u16(value: u32) -> u16 {
    u16::try_from(value).unwrap_or(u16::MAX)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    use super::*;
    use crate::atlas::PIXELS;
    use crate::sandbox::test_support::counted_loop_image;
    use crate::sandbox::{NakInstance, verify_nak};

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

    // Catches a caret or word jump that lands inside a multi-byte character and panics on the slice, and a visible window that starts past the caret.
    #[test]
    fn a_greek_path_moves_selects_edits_and_scrolls_on_character_boundaries() {
        let mut edit = AddressEdit::new("C:\\έργα\\nak\\δοκιμή.nak".to_owned());
        let atlas = Atlas::new_empty();
        assert_eq!(edit.caret, 32);

        edit.move_caret(find_word_start(&edit.text, edit.caret), false);
        assert_eq!(edit.caret, 29);
        edit.move_caret(find_word_start(&edit.text, edit.caret), false);
        assert_eq!(edit.caret, 16);
        edit.move_caret(find_next_word_start(&edit.text, edit.caret), false);
        assert_eq!(edit.caret, 29);
        edit.move_caret(16, false);
        for _ in 0..2 {
            edit.move_caret(find_next_char(&edit.text, edit.caret), true);
        }
        assert_eq!(edit.get_selection(), Some(16..20));
        edit.insert("ΔΟΚ");
        assert_eq!(edit.caret, 22);
        edit.delete_backward();
        assert_eq!(edit.text, "C:\\έργα\\nak\\ΔΟκιμή.nak");
        assert_eq!(edit.caret, 20);
        edit.move_caret(find_word_start(&edit.text, edit.caret), false);
        assert_eq!(edit.caret, 16);

        edit.move_caret(edit.text.len(), false);
        edit.clamp_visible_start(40, &atlas);
        assert!(edit.visible_start > 0 && edit.visible_start <= edit.caret);
        assert!(edit.text.is_char_boundary(edit.visible_start));
        let visible = &edit.text[edit.visible_start..edit.caret];
        assert!(measure_text_width(&atlas, visible, TEXT_FIELD_FONT_SIZE) < 40);
        edit.move_caret(16, false);
        edit.clamp_visible_start(40, &atlas);
        assert_eq!(edit.visible_start, 16);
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
            shell.apply_shell_action(SPLIT, 1280, 800);
        }
        let mut draw = |shell: &mut Shell| {
            let mut slot = FrameSlot {
                primitives: &mut primitives,
                atlas_dynamic: &mut atlas,
                atlas_dynamic_base,
                viewport_w: 1280,
                viewport_h: 800,
            };
            shell.render_frame(&mut slot).unwrap()
        };
        draw(&mut shell);
        shell.record_pointer(PhysicalPosition::new(900.0, 600.0));
        let frame = draw(&mut shell);

        let rects = shell.get_tab().calculate_view_rects(shell.body_rect);
        let mut view_primitives = 0;
        for (index, rect) in rects.iter().enumerate() {
            let mut scratch = vec![GpuPrimitive::default(); 1024];
            let solved = shell.get_view_mut(index).solve(
                *rect,
                -1,
                -1,
                &mut Atlas::new_empty(),
                &mut scratch,
            );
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
            .unwrap()
            .emitted_primitives;
        assert_eq!(frame.primitive_count, view_primitives + shell_primitives);
    }

    // Catches a pointer that leaves the window from an element without id while the Elements tab shows its pane, which left the inspector boxes painted with no frame to clear them.
    #[test]
    fn leaving_the_window_from_an_inspected_pane_draws_a_frame() {
        let mut shell = Shell::new(View::from_page(HostPage::Home));
        shell.render_opening_frame(1280, 800);
        shell.apply_shell_action(DEVTOOLS, 1280, 800);
        shell.apply_shell_action(ELEMENTS_TAB, 1280, 800);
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
        shell.render_frame(&mut slot).unwrap();
        shell.record_pointer(PhysicalPosition::new(200.0, 700.0));
        shell.render_frame(&mut slot).unwrap();
        assert_eq!(shell.find_view_hot_id(0, true), 0);
        assert!(shell.inspected_element.is_some());
        assert!(shell.record_pointer_left());
    }

    // Catches a Reload that keeps the inspected element of the frame before it, so the Elements tab reads that index into the fresh opening frame.
    #[test]
    fn a_reload_forgets_the_inspected_element() {
        let image = counted_loop_image(1);
        let instance = NakInstance::new(&verify_nak(&image).unwrap()).unwrap();
        let view = View::new(PathBuf::new(), image, instance, BTreeMap::new(), 0.0);
        let mut shell = Shell::new(view);
        shell.render_opening_frame(1280, 800);
        shell.inspected_element = Some(InspectedElement {
            serial: 0,
            view_index: 0,
            element_index: 0,
        });
        shell.reload_view(0, 1280, 800);
        assert!(shell.inspected_element.is_none());
    }
}
