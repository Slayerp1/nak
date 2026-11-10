#![forbid(unsafe_code)]

use std::borrow::Cow;
use std::mem;
use std::path::Path;
use std::time::Instant;

use winit::dpi::PhysicalPosition;
use winit::event::{KeyEvent, MouseScrollDelta};
use winit::keyboard::{Key, KeyCode, ModifiersState, NamedKey, PhysicalKey};
use winit::window::CursorIcon;

use crate::atlas::Atlas;
use crate::layout::{
    ClipRect, FontAtlas, LayoutSolveResult, LayoutSolver, NodeRect, TextSelection,
};
use crate::os_startup::{read_clipboard, write_clipboard};
use crate::pages::HostPage;
use crate::renderer::FrameSlot;
use crate::view::{FrameTimings, View, calculate_elapsed_us};
use address::AddressEdit;
use devtools::{
    DEVTOOLS_TABS, DevToolsTab, InspectedElement, PRESENT_MODE, write_devtools,
    write_inspector_boxes,
};
use nak_abi::{
    FrameContext, GpuPrimitive, ICON_CLOSE, ICON_DEVTOOLS, ICON_MENU, ICON_RELOAD, ICON_SPLIT,
    ICON_WARNING,
};
use nak_ui::{
    BUTTON_HEIGHT, PILL_MIN_WIDTH, Style, TEXT_FIELD_PADDING, Tone, Ui, Variant, id, id_idx,
};
use tab::Tab;

mod address;
mod devtools;
mod tab;

const BAR_ROW_HEIGHT: u16 = 36;
const BAR_HEIGHT: u16 = 2 * BAR_ROW_HEIGHT;
const BAR_PADDING_X: u16 = 4;
const BAR_PADDING_Y: u16 = (BAR_ROW_HEIGHT - BUTTON_HEIGHT) / 2;
const BAR_GAP: u16 = 4;
const TAB_ROW_BUTTONS: u32 = 3;
const TAB_ROW_GAPS: u32 = 4;
const PILL_MAX_WIDTH: u32 = 180;
const NEW_TAB_FONT_PX: u16 = 24;
const BODY_PADDING: u16 = 8;
const BANNER_GAP: u16 = 8;
const DIVIDER_BAND_PX: u16 = 8;
const DIVIDER_LINE_PX: u16 = 2;
const ABOUT_WIDTH: u16 = 320;
const ABOUT_PADDING: u16 = 12;
const MENU_WIDTH: u16 = 160;
const MENU_PADDING: u16 = 4;
const MENU_GAP: u16 = 2;
const NO_POINTER: i16 = -1;
const SCROLL_FONT_PX: u16 = 16;
const SCROLL_LINES_PER_NOTCH: f32 = 3.0;
const SHELL_PRIMITIVES: usize = 16384;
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
const CLOSE: u64 = id("close");
const DIVIDER_X: u64 = id("divider_x");
const DIVIDER_Y: u64 = id("divider_y");
const DISMISS_OPEN_ERROR: u64 = id("dismiss_open_error");
const ABOUT_CLOSE: u64 = id("about_close");
// @INVARIANT These four ids give the shell hit test a nonzero id over the bar, banner, menu and About boxes, which keeps hover and clicks away from the View underneath, and no code compares them
const BAR: u64 = id("bar");
const BANNER: u64 = id("banner");
const MENU_PANEL: u64 = id("menu_panel");
const ABOUT_PANEL: u64 = id("about_panel");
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
    drag: Option<Drag>,
    shell_selection: Option<TextSelection>,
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
            drag: None,
            shell_selection: None,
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
            self.place_address_caret(self.modifiers.shift_key());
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
        match self.drag {
            Some(Drag::Divider(divider)) => return self.move_divider(divider),
            Some(Drag::Address) => return self.place_address_caret(true),
            Some(Drag::Text { view_index }) => {
                return self.select_text_to_pointer(view_index, false);
            }
            None => {}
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
            self.drag = Some(Drag::Divider(shell_hot_id));
            self.dismiss_on_press(shell_hot_id);
            return;
        }
        let view_index = self.find_pointer_view(shell_hot_id);
        if view_index.is_some() {
            self.clear_text_selections();
        }
        self.drag = if shell_hot_id == ADDRESS && self.address_edit.is_some() {
            Some(Drag::Address)
        } else {
            self.select_text_to_pointer(view_index, true)
                .then_some(Drag::Text { view_index })
        };
        self.input.pending_click = true;
    }

    pub fn end_drag(&mut self) -> bool {
        self.drag.take().is_some()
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
        if !event.repeat && is_shortcut && is_letter_key(event, "c", KeyCode::KeyC) {
            self.copy_selected_text();
            return false;
        }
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
                self.shell_selection,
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
            edit.clamp_visible_start(address_rect, &atlas);
        }
        let tabs = &self.tabs;
        let active = self.active;
        let tab = &tabs[active];
        let view = tab.get_active_view();
        let body_rect = self.body_rect;
        let rects = tab.calculate_view_rects(body_rect);
        let highlighted_divider = match self.drag {
            Some(Drag::Divider(divider)) => divider,
            _ => self.shell_hot_id,
        };
        let address = match &self.address_edit {
            Some(edit) => Cow::Borrowed(edit.get_visible_text()),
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
                ui.overlay_at(BAR_PADDING_X.into(), BAR_ROW_HEIGHT.into(), write_menu);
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
        let opened = View::open(edit.get_text());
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
        self.drag = None;
    }

    fn select_tab(&mut self, index: usize) {
        if index != self.active {
            self.active = index;
            self.address_edit = None;
            self.drag = None;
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
        if is_shortcut && is_letter_key(event, "a", KeyCode::KeyA) {
            edit.select_all();
            return true;
        }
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
            edit.insert(&text.replace(char::is_control, ""));
            return true;
        }
        edit.apply_key(event, is_shortcut, extends_selection)
    }

    fn place_address_caret(&mut self, extends_selection: bool) -> bool {
        let Some(rect) = self.find_address_rect() else {
            return false;
        };
        let click_x = i32::from(self.input.mouse_x) - rect.x - i32::from(TEXT_FIELD_PADDING);
        let Some(edit) = &mut self.address_edit else {
            return false;
        };
        edit.place_caret(click_x, extends_selection, &Atlas::new_empty());
        true
    }

    fn select_text_to_pointer(
        &mut self,
        view_index: Option<usize>,
        starts_selection: bool,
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
        let atlas = Atlas::new_empty();
        let extends_selection = !starts_selection;
        let Some(focus) = solver.hit_test_text_pos(mouse_x, mouse_y, extends_selection, &atlas)
        else {
            return false;
        };
        let element_count = solver.elements().len();
        if starts_selection {
            self.clear_text_selections();
        }
        let selection = match view_index {
            Some(index) => &mut self.get_view_mut(index).input.selection,
            None => &mut self.shell_selection,
        };
        match selection {
            Some(selection) if selection.element_count == element_count => {
                if selection.focus == focus {
                    return false;
                }
                selection.focus = focus;
            }
            _ => {
                *selection = Some(TextSelection {
                    anchor: focus,
                    focus,
                    element_count,
                });
            }
        }
        true
    }

    fn clear_text_selections(&mut self) {
        self.shell_selection = None;
        for view in &mut self.get_tab_mut().views {
            view.input.selection = None;
        }
    }

    fn copy_selected_text(&self) {
        let text = match &self.address_edit {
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
        };
        if let Some(text) = text {
            write_clipboard(&text);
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
        if shell_hot_id != 0 || matches!(self.drag, Some(Drag::Divider(_))) {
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
        let hot_id = match self.drag {
            Some(Drag::Divider(divider)) => divider,
            Some(Drag::Address | Drag::Text { .. }) => return CursorIcon::Text,
            None => self.shell_hot_id,
        };
        match hot_id {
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
            viewport_w: view_rect.get_width(),
            viewport_h: view_rect.get_height(),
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

#[derive(Copy, Clone)]
enum Drag {
    Divider(u64),
    Address,
    Text { view_index: Option<usize> },
}

struct WindowInput {
    mouse_x: i16,
    mouse_y: i16,
    pending_click: bool,
    pending_shell_change: bool,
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

// @INVARIANT A shortcut letter matches the logical key while the layout types ASCII and the physical key only on a layout such as Greek, because KeyCode KeyW sits on the Z of AZERTY
fn is_letter_key(event: &KeyEvent, letter: &str, code: KeyCode) -> bool {
    match &event.logical_key {
        Key::Character(text) if text.is_ascii() => text.eq_ignore_ascii_case(letter),
        _ => event.physical_key == PhysicalKey::Code(code),
    }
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
        .w(rect.get_width())
        .h(rect.get_height())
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
        ui.overlay_at(rects[0].max_x - band_offset, body_rect.min_y, |ui| {
            let band = Style::new()
                .row()
                .center_main()
                .w(DIVIDER_BAND_PX)
                .h(body_rect.get_height())
                .id(DIVIDER_X);
            ui.container(band, |ui| {
                let line = Style::new().w(DIVIDER_LINE_PX).expand_h().bg(line_color);
                ui.node(line);
            });
        });
    }
    if tab.split.has_cut_y() {
        let line_color = pick_line_color(DIVIDER_Y);
        ui.overlay_at(body_rect.min_x, rects[0].max_y - band_offset, |ui| {
            let band = Style::new()
                .col()
                .center_main()
                .w(body_rect.get_width())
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
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    use super::*;
    use crate::atlas::PIXELS;
    use crate::layout::TextPos;
    use crate::renderer::RING_SLOT_BYTES;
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
        shell.render_frame(&mut slot).unwrap();
        shell.record_pointer(PhysicalPosition::new(200.0, 700.0));
        shell.render_frame(&mut slot).unwrap();
        assert_eq!(shell.find_view_hot_id(0, true), 0);
        assert!(shell.inspected_element.is_some());
        assert!(shell.record_pointer_left());
    }

    // Catches a Reload that keeps the inspected element or the text selection of the frame before it, so the Elements tab reads that index into the fresh opening frame and Ctrl+C copies text the guest no longer draws.
    #[test]
    fn a_reload_forgets_the_inspected_element_and_the_selection() {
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
        assert!(shell.inspected_element.is_none());
        assert!(shell.get_view(0).input.selection.is_none());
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
        shell.render_frame(&mut slot).unwrap();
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
                shell.record_pointer(PhysicalPosition::new(f64::from(x), f64::from(rect.y + 4)))
            };
            move_to(shell, rect.x);
            shell.record_click();
            shell.render_frame(slot).unwrap();
            move_to(shell, rect.x + 1);
            move_to(shell, rect.x + rect.w);
            assert_eq!(shell.render_frame(slot).unwrap().cursor, CursorIcon::Text);
            assert!(shell.end_drag());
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
        shell.record_click();
        shell.render_frame(&mut slot).unwrap();
        assert!(!shell.end_drag());
        assert!(shell.get_view(0).input.selection.is_some());

        shell.apply_shell_action(ADDRESS, 1280, 800);
        shell.render_frame(&mut slot).unwrap();
        drag_across(&mut shell, &mut slot, devtools_row);
        assert!(shell.get_view(0).input.selection.is_none());
        let shell_selection = shell.shell_selection.unwrap();
        let selected_row_text = shell.shell_solver.collect_selected_text(shell_selection);
        assert_eq!(selected_row_text.as_deref(), Some("guest"));

        let on_row =
            PhysicalPosition::new(f64::from(devtools_row.x), f64::from(devtools_row.y + 4));
        shell.record_pointer(on_row);
        shell.record_click();
        shell.apply_shell_action(NEW_TAB, 1280, 800);
        assert!(!shell.end_drag());
    }
}
