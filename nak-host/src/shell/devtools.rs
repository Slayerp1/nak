#![forbid(unsafe_code)]

use std::array;
use std::borrow::Cow;
use std::fmt::Write;
use std::time::{Duration, Instant};

use super::BODY_PADDING;
use super::tab::Tab;
use super::ui::write_box_at;
use crate::console::{ConsoleLine, LineKind};
use crate::glyphs::TextMetrics;
use crate::gpu_primitive::GpuPrimitive;
use crate::layout::{
    ClipRect, FontMetrics, LayoutSolver, SizeMetrics, count_wrapped_lines, resolve_font_size, takes_pointer,
};
use crate::renderer::RING_SLOT_BYTES;
use crate::sandbox::RenderFuel;
use crate::scale::{CQ_PROGRESS_ONE, to_device_font_size, to_device_px, to_logical_offset, to_logical_size};
use crate::view::{FrameTimings, INDEX_ROW_OP, PICTURE_ROW_OP, RequestLog, RequestRow, View};
use nak_abi::element::{
    ALIGN_BASELINE, ALIGN_CENTER, ALIGN_END, ALIGN_SPACE_BETWEEN, ANCHOR_BLOCK_END, ANCHOR_CENTER_BLOCK,
    ANCHOR_CENTER_INLINE, ANCHOR_INLINE_END, CONTAINER_MODE_MASK, CONTAINER_PARAGRAPH, CONTAINER_ROW, CONTAINER_TABLE,
    CONTAINER_WRAP_COLUMNS, CONTAINER_WRAP_GREEDY, CONTAINER_WRAP_MASONRY, CONTAINER_WRAP_STACK, CROSS_ALIGN_MASK,
    CROSS_ALIGN_SHIFT, DISABLED_ID, FONT_BOLD, FONT_ELLIPSIS, FONT_ITALIC, FONT_MONO, FONT_PX_MASK, FONT_STRIKETHROUGH,
    FONT_UNDERLINE, LAYER_ALIGN_CENTER, LAYER_ALIGN_END, LAYER_ALIGN_INSIDE, LAYER_ALIGN_MASK, LAYER_SIDE_BLOCK_START,
    LAYER_SIDE_INLINE_END, LAYER_SIDE_INLINE_START, LAYER_SIDE_MASK, LAYOUT_EXPAND_H, LAYOUT_EXPAND_W,
    LAYOUT_HIDE_SCROLLBAR, LAYOUT_NO_SELECT, LAYOUT_OPTIONAL, LAYOUT_SCROLL_X, LAYOUT_SCROLL_Y, LAYOUT_STICK_TO_BOTTOM,
    LAYOUT_TEXT_WRAP, LAYOUT_WIDTH_PERMILLE, LEAF_KIND_MASK, LEAF_KIND_SHIFT, LEAF_PIXELS, LEAF_TEXT_INPUT,
    MAIN_ALIGN_MASK, MAIN_ALIGN_SHIFT, PLACEMENT_MASK, PLACEMENT_OVERLAY, PLACEMENT_SHIFT, PLACEMENT_STICKY_X,
    PLACEMENT_STICKY_XY, PLACEMENT_STICKY_Y, PLACEMENT_TOP_LAYER, PLACEMENT_TOP_LAYER_HOVER, UiElement,
};
use nak_abi::frame::FRAME_OUTPUT_ARENA_OVERFLOW;
use nak_abi::queue::{CQE_OUTCOME_APP_ERROR, CQE_OUTCOME_CANCELLED, CQE_OUTCOME_OK, OP_ACTION, OP_STREAM_OPEN};
use nak_abi::wire::{
    TRANSPORT_ERR_BUSY, TRANSPORT_ERR_CONNECT_FAILED, TRANSPORT_ERR_INTEGRITY, TRANSPORT_ERR_INVALID_ARG,
    TRANSPORT_ERR_NO_NETWORK_ORIGIN, TRANSPORT_ERR_NOT_FOUND, TRANSPORT_ERR_OUT_OF_MEMORY, TRANSPORT_ERR_OVERSIZED,
    TRANSPORT_ERR_PROTOCOL_ERROR, TRANSPORT_ERR_QUIC_UNAVAILABLE, TRANSPORT_ERR_RATE_LIMITED,
    TRANSPORT_ERR_REQUEST_TOO_LARGE, TRANSPORT_ERR_RESET_OR_TRUNCATED, TRANSPORT_ERR_TIMEOUT,
    TRANSPORT_ERR_TOO_MANY_OPS, TRANSPORT_ERR_UPSTREAM_UNAVAILABLE,
};
use nak_ui::{Cursor, Style, TextSource, Tone, Ui, Variant, id, with_alpha};

pub(super) const DEVTOOLS_TABS: [DevToolsTab; 5] = [
    DevToolsTab::Performance,
    DevToolsTab::Elements,
    DevToolsTab::Memory,
    DevToolsTab::Network,
    DevToolsTab::Console,
];
pub(super) const PRESENT_MODE: u64 = id("present_mode");
pub(super) const ENGINE: u64 = id("engine");
pub(super) const DEVTOOLS_LEFT_EDGE: u64 = id("devtools_left_edge");
pub(super) const DEVTOOLS_TOP_EDGE: u64 = id("devtools_top_edge");
pub(super) const DEVTOOLS_CORNER: u64 = id("devtools_corner");
pub(super) const DEVTOOLS_EDGES: [u64; 3] = [DEVTOOLS_LEFT_EDGE, DEVTOOLS_TOP_EDGE, DEVTOOLS_CORNER];
// The panel takes the pointer by `.takes_pointer()`, which keeps hover and clicks away from the View underneath. Its id is the
// nonzero id the shell hit test reads over the DevTools box, and the code does not compare it
pub(super) const DEVTOOLS_PANEL: u64 = id("devtools_panel");
const DEVTOOLS_ALPHA: u8 = 0xE0;
const CONSOLE_STRIPE_ALPHA: u8 = 0x80;
// The panel over its tabs at 14 px, the least size a drag leaves it
const DEVTOOLS_MIN_SIZE: [u16; 2] = [488, 546];
const DEVTOOLS_PADDING: u16 = 8;
const DEVTOOLS_GAP: u16 = 6;
const DEVTOOLS_ROW_GAP: u16 = 2;
const DEVTOOLS_FONT_PX: u16 = 14;
const DEVTOOLS_KEY_WIDTH: u16 = 104;
const DEVTOOLS_KEY_GAP: u16 = 8;
const DEVTOOLS_EDGE_PX: u16 = 6;
const DEVTOOLS_CORNER_PX: u16 = 14;
const DEVTOOLS_EDGE_LINE_PX: u16 = 2;
// The lit edge stops short of the rounded corners of the panel by their radius
const DEVTOOLS_EDGE_INSET: u16 = 8;
// The padding, the title, the tabs and the two gaps between them, which leave the rest of the height to the rows
const DEVTOOLS_CHROME_HEIGHT: u16 = 79;
const CONSOLE_LINE_CHARS: usize = 200;
const HOST_MARK: &str = "Host";
const REQUESTS_AT_MIN_HEIGHT: usize = 10;
const PRESENT_BUTTON_HEIGHT: u16 = 24;
const PRESENT_BUTTON_PADDING: u16 = 8;
const GAUGE_HEIGHT: u16 = 8;
const WHOLE_GAUGE_PERMILLE: u64 = 1000;
const INSPECTOR_CONTENT_ALPHA: u8 = 0x55;
const INSPECTOR_PADDING_ALPHA: u8 = 0x44;
const FRAME_SUCCESS_PERIOD_SHARE: f64 = 0.75;
const FPS_SUCCESS_RATE_SHARE: f64 = 0.95;
const FPS_WARNING_RATE_SHARE: f64 = 0.75;
const ELEMENT_BYTES: u64 = size_of::<UiElement>() as u64;
const KB_BYTES: u64 = 1 << 10;
const MB_BYTES: u64 = 1 << 20;
const GB_BYTES: u64 = 1 << 30;
const GROUPED_DIGITS: usize = 5;
const INSTRUCTIONS_BOX_WIDTH: u16 = 85;
const FRAME_US_BOX_WIDTH: u16 = 76;
const FRAME_KB_BOX_WIDTH: u16 = 70;
const RESULT_COLUMN_WIDTH: u16 = 64;
const CODE_COLUMN_WIDTH: u16 = 44;
const SIZE_COLUMN_WIDTH: u16 = 71;
const TIME_COLUMN_WIDTH: u16 = 80;
#[rustfmt::skip]
const LAYOUT_FLAG_NAMES: [LayoutFlagName; 35] = [
    LayoutFlagName::new(CONTAINER_MODE_MASK,    CONTAINER_ROW,                                "ROW"),
    LayoutFlagName::new(CONTAINER_MODE_MASK,    CONTAINER_WRAP_GREEDY,                        "WRAP_GREEDY"),
    LayoutFlagName::new(CONTAINER_MODE_MASK,    CONTAINER_WRAP_MASONRY,                       "WRAP_MASONRY"),
    LayoutFlagName::new(CONTAINER_MODE_MASK,    CONTAINER_WRAP_STACK,                         "WRAP_STACK"),
    LayoutFlagName::new(CONTAINER_MODE_MASK,    CONTAINER_WRAP_COLUMNS,                       "WRAP_COLUMNS"),
    LayoutFlagName::new(CONTAINER_MODE_MASK,    CONTAINER_PARAGRAPH,                          "PARAGRAPH"),
    LayoutFlagName::new(CONTAINER_MODE_MASK,    CONTAINER_TABLE,                              "TABLE"),
    LayoutFlagName::new(LAYOUT_EXPAND_W,        LAYOUT_EXPAND_W,                              "EXPAND_W"),
    LayoutFlagName::new(LAYOUT_EXPAND_H,        LAYOUT_EXPAND_H,                              "EXPAND_H"),
    LayoutFlagName::new(MAIN_ALIGN_MASK,        ALIGN_CENTER << MAIN_ALIGN_SHIFT,             "CENTER_MAIN"),
    LayoutFlagName::new(MAIN_ALIGN_MASK,        ALIGN_END << MAIN_ALIGN_SHIFT,                "END_MAIN"),
    LayoutFlagName::new(MAIN_ALIGN_MASK,        ALIGN_SPACE_BETWEEN << MAIN_ALIGN_SHIFT,      "SPACE_BETWEEN"),
    LayoutFlagName::new(CROSS_ALIGN_MASK,       ALIGN_CENTER << CROSS_ALIGN_SHIFT,            "CENTER_CROSS"),
    LayoutFlagName::new(CROSS_ALIGN_MASK,       ALIGN_END << CROSS_ALIGN_SHIFT,               "END_CROSS"),
    LayoutFlagName::new(CROSS_ALIGN_MASK,       ALIGN_BASELINE << CROSS_ALIGN_SHIFT,          "BASELINE_CROSS"),
    LayoutFlagName::new(LEAF_KIND_MASK,         LEAF_TEXT_INPUT << LEAF_KIND_SHIFT,           "TEXT_INPUT"),
    LayoutFlagName::new(LEAF_KIND_MASK,         LEAF_PIXELS << LEAF_KIND_SHIFT,               "PIXELS"),
    LayoutFlagName::new(PLACEMENT_MASK,         PLACEMENT_OVERLAY << PLACEMENT_SHIFT,         "OVERLAY"),
    LayoutFlagName::new(PLACEMENT_MASK,         PLACEMENT_STICKY_Y << PLACEMENT_SHIFT,        "STICKY_Y"),
    LayoutFlagName::new(PLACEMENT_MASK,         PLACEMENT_STICKY_X << PLACEMENT_SHIFT,        "STICKY_X"),
    LayoutFlagName::new(PLACEMENT_MASK,         PLACEMENT_STICKY_XY << PLACEMENT_SHIFT,       "STICKY_XY"),
    LayoutFlagName::new(PLACEMENT_MASK,         PLACEMENT_TOP_LAYER << PLACEMENT_SHIFT,       "TOP_LAYER"),
    LayoutFlagName::new(PLACEMENT_MASK,         PLACEMENT_TOP_LAYER_HOVER << PLACEMENT_SHIFT, "TOP_LAYER_HOVER"),
    LayoutFlagName::new(ANCHOR_INLINE_END,      ANCHOR_INLINE_END,                            "ANCHOR_INLINE_END"),
    LayoutFlagName::new(ANCHOR_BLOCK_END,       ANCHOR_BLOCK_END,                             "ANCHOR_BLOCK_END"),
    LayoutFlagName::new(ANCHOR_CENTER_INLINE,   ANCHOR_CENTER_INLINE,                         "ANCHOR_CENTER_INLINE"),
    LayoutFlagName::new(ANCHOR_CENTER_BLOCK,    ANCHOR_CENTER_BLOCK,                          "ANCHOR_CENTER_BLOCK"),
    LayoutFlagName::new(LAYOUT_WIDTH_PERMILLE,  LAYOUT_WIDTH_PERMILLE,                        "WIDTH_PERMILLE"),
    LayoutFlagName::new(LAYOUT_TEXT_WRAP,       LAYOUT_TEXT_WRAP,                             "TEXT_WRAP"),
    LayoutFlagName::new(LAYOUT_NO_SELECT,       LAYOUT_NO_SELECT,                             "NO_SELECT"),
    LayoutFlagName::new(LAYOUT_OPTIONAL,        LAYOUT_OPTIONAL,                              "OPTIONAL"),
    LayoutFlagName::new(LAYOUT_SCROLL_Y,        LAYOUT_SCROLL_Y,                              "SCROLL_Y"),
    LayoutFlagName::new(LAYOUT_SCROLL_X,        LAYOUT_SCROLL_X,                              "SCROLL_X"),
    LayoutFlagName::new(LAYOUT_STICK_TO_BOTTOM, LAYOUT_STICK_TO_BOTTOM,                       "STICK_TO_BOTTOM"),
    LayoutFlagName::new(LAYOUT_HIDE_SCROLLBAR,  LAYOUT_HIDE_SCROLLBAR,                        "HIDE_SCROLLBAR"),
];
// A top layer reads the bits of the anchors as its side and its alignment
#[rustfmt::skip]
const LAYER_FLAG_NAMES: [LayoutFlagName; 6] = [
    LayoutFlagName::new(LAYER_SIDE_MASK,  LAYER_SIDE_BLOCK_START,  "SIDE_BLOCK_START"),
    LayoutFlagName::new(LAYER_SIDE_MASK,  LAYER_SIDE_INLINE_END,   "SIDE_INLINE_END"),
    LayoutFlagName::new(LAYER_SIDE_MASK,  LAYER_SIDE_INLINE_START, "SIDE_INLINE_START"),
    LayoutFlagName::new(LAYER_ALIGN_MASK, LAYER_ALIGN_CENTER,      "ALIGN_CENTER"),
    LayoutFlagName::new(LAYER_ALIGN_MASK, LAYER_ALIGN_END,         "ALIGN_END"),
    LayoutFlagName::new(LAYER_ALIGN_MASK, LAYER_ALIGN_INSIDE,      "ALIGN_INSIDE"),
];
#[rustfmt::skip]
const FONT_STYLE_NAMES: [(u16, &str); 6] = [
    (FONT_BOLD,          "BOLD"),
    (FONT_ITALIC,        "ITALIC"),
    (FONT_MONO,          "MONO"),
    (FONT_UNDERLINE,     "UNDERLINE"),
    (FONT_STRIKETHROUGH, "STRIKETHROUGH"),
    (FONT_ELLIPSIS,      "ELLIPSIS"),
];
const TIMING_WINDOW: Duration = Duration::from_millis(500);
const MICROSECONDS: &str = "µs";
const PERFORMANCE_TAB: u64 = id("performance_tab");
const ELEMENTS_TAB: u64 = id("elements_tab");
const MEMORY_TAB: u64 = id("memory_tab");
const NETWORK_TAB: u64 = id("network_tab");
const CONSOLE_TAB: u64 = id("console_tab");

#[rustfmt::skip]
pub(super) struct DevTools {
    pub(super) visible                : bool,
    pub(super) tab                    : DevToolsTab,
    pub(super) inspected_element      : Option<InspectedElement>,
    pub(super) present_mode_requested : bool,
    pub(super) timings                : FrameTimings,
    pub(super) name_of_gpu            : String,
    pub(super) driver_info            : String,
    pub(super) timing_window          : TimingWindow,
    pub(super) refresh_period         : Option<Duration>,
    pub(super) size                   : [u16; 2],
}

impl DevTools {
    pub(super) fn new() -> Self {
        Self {
            visible: false,
            tab: DevToolsTab::Performance,
            inspected_element: None,
            present_mode_requested: false,
            timings: FrameTimings::default(),
            name_of_gpu: String::new(),
            driver_info: String::new(),
            timing_window: TimingWindow::default(),
            refresh_period: None,
            size: DEVTOOLS_MIN_SIZE,
        }
    }

    pub(super) fn is_showing(&self, tab: DevToolsTab) -> bool {
        self.visible && self.tab == tab
    }

    pub(super) fn record_guest_timings(&mut self, rendered: &FrameTimings) {
        self.timings.guest_us = rendered.guest_us;
        self.timings.guest_fuel = rendered.guest_fuel;
        self.timings.pass0_us = rendered.pass0_us;
    }

    pub(super) fn add_frame(&mut self, frame_started: Instant) -> bool {
        let starts_after_pause = self.timing_window.add_frame(&self.timings, frame_started);
        // The panel of this frame was built before its timings entered the window, so a frame after a pause asks for
        // one more frame to show its own numbers
        starts_after_pause && self.is_showing(DevToolsTab::Performance)
    }

    // The size of the last drag between the least size and the window under the bar, so a window that shrinks shrinks
    // the panel, and the least size wins in a window smaller than it
    pub(super) fn calculate_shown_size(&self, body: ClipRect, scale_permille: u16) -> [u16; 2] {
        fit_size_to_body(self.size, body, scale_permille)
    }

    // The panel keeps its right and bottom edges, so a pointer that moves left or up grows it by the same logical pixels
    pub(super) fn resize(
        &mut self,
        drag: DevToolsDrag,
        pointer: [i32; 2],
        body: ClipRect,
        scale_permille: u16,
    ) -> bool {
        let moves = find_moved_axes(drag.edge);
        let dragged = array::from_fn(|axis| {
            if !moves[axis] {
                return self.size[axis];
            }
            let grown = to_logical_offset((drag.start_pointer[axis] - pointer[axis]).into(), scale_permille);
            let size = i64::from(drag.start_size[axis]) + grown;
            u16::try_from(size.max(0)).unwrap_or(u16::MAX)
        });
        let fitted = fit_size_to_body(dragged, body, scale_permille);
        let size = array::from_fn(|axis| if moves[axis] { fitted[axis] } else { self.size[axis] });
        let changed = size != self.size;
        self.size = size;
        changed
    }
}

#[derive(Copy, Clone, PartialEq, Eq)]
pub(super) enum DevToolsTab {
    Performance,
    Elements,
    Memory,
    Network,
    Console,
}

impl DevToolsTab {
    pub(super) fn id(self) -> u64 {
        match self {
            Self::Performance => PERFORMANCE_TAB,
            Self::Elements => ELEMENTS_TAB,
            Self::Memory => MEMORY_TAB,
            Self::Network => NETWORK_TAB,
            Self::Console => CONSOLE_TAB,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Performance => "Performance",
            Self::Elements => "Elements",
            Self::Memory => "Memory",
            Self::Network => "Network",
            Self::Console => "Console",
        }
    }
}

#[derive(Copy, Clone)]
pub(super) struct DevToolsDrag {
    pub(super) edge: u64,
    pub(super) start_pointer: [i32; 2],
    pub(super) start_size: [u16; 2],
}

#[derive(Copy, Clone, PartialEq, Eq)]
pub(super) struct InspectedElement {
    pub(super) serial: u32,
    pub(super) view_index: usize,
    pub(super) element_index: usize,
}

#[rustfmt::skip]
#[derive(Default)]
pub(super) struct TimingWindow {
    pub(super) shown              : FrameTimings,
    pub(super) shown_frame_max_us : f64,
    pub(super) shown_fps          : Option<f64>,
    first_frame                   : Option<Instant>,
    last_frame                    : Option<Instant>,
    frames                        : u32,
    sum                           : FrameTimings,
    frame_max_us                  : f64,
    shows_open_window             : bool,
}

impl TimingWindow {
    pub(super) fn add_frame(&mut self, timings: &FrameTimings, frame_started: Instant) -> bool {
        let since = |instant: Option<Instant>| instant.map(|instant| frame_started.saturating_duration_since(instant));
        let starts_after_pause = since(self.last_frame).is_none_or(|gap| gap >= TIMING_WINDOW);
        if starts_after_pause {
            self.start_window();
            self.shows_open_window = true;
        } else if since(self.first_frame).is_some_and(|age| age >= TIMING_WINDOW) {
            self.show_window();
            self.shows_open_window = false;
            self.start_window();
        }
        self.first_frame.get_or_insert(frame_started);
        self.last_frame = Some(frame_started);
        self.frames += 1;
        let sum = &mut self.sum;
        sum.guest_us += timings.guest_us;
        if timings.guest_fuel.instructions > sum.guest_fuel.instructions {
            sum.guest_fuel = timings.guest_fuel;
        }
        sum.pass0_us += timings.pass0_us;
        sum.solve_us += timings.solve_us;
        sum.views_solve_us += timings.views_solve_us;
        sum.shell_us += timings.shell_us;
        sum.record_submit_us += timings.record_submit_us;
        sum.gpu_us += timings.gpu_us;
        sum.frame_us += timings.frame_us;
        sum.wait_us += timings.wait_us;
        self.frame_max_us = self.frame_max_us.max(timings.frame_us);
        if self.shows_open_window {
            self.show_window();
        }
        starts_after_pause
    }

    pub(super) fn clear_last_frame(&mut self) {
        self.last_frame = None;
    }

    fn start_window(&mut self) {
        self.first_frame = None;
        self.frames = 0;
        self.sum = FrameTimings::default();
        self.frame_max_us = 0.0;
    }

    fn show_window(&mut self) {
        let frames = f64::from(self.frames);
        let sum = &self.sum;
        self.shown = FrameTimings {
            guest_fuel: sum.guest_fuel,
            guest_us: sum.guest_us / frames,
            pass0_us: sum.pass0_us / frames,
            solve_us: sum.solve_us / frames,
            views_solve_us: sum.views_solve_us / frames,
            shell_us: sum.shell_us / frames,
            record_submit_us: sum.record_submit_us / frames,
            gpu_us: sum.gpu_us / frames,
            frame_us: sum.frame_us / frames,
            wait_us: sum.wait_us / frames,
            ..FrameTimings::default()
        };
        self.shown_frame_max_us = self.frame_max_us;
        self.shown_fps = self
            .first_frame
            .zip(self.last_frame)
            .map(|(first, last)| last.saturating_duration_since(first).as_secs_f64())
            .filter(|&span_s| span_s > 0.0)
            .map(|span_s| (frames - 1.0) / span_s);
    }
}

pub(super) fn write_devtools(
    ui: &mut Ui<&mut LayoutSolver>,
    devtools: &DevTools,
    tab: &Tab,
    inspected: Option<InspectedElement>,
    size: [u16; 2],
    highlighted_id: u64,
    default_zoom_pct: u16,
    metrics: &mut TextMetrics,
    scale_permille: u16,
) {
    let current = devtools.tab;
    let [width, height] = size;
    let line_h = find_line_height(metrics, scale_permille);
    let rows = count_body_rows(height, line_h, scale_permille);
    let extra_rows = rows.saturating_sub(count_body_rows(DEVTOOLS_MIN_SIZE[1], line_h, scale_permille));
    let panel = ui
        .style_panel()
        .overlay()
        .anchor_right()
        .anchor_bottom()
        .min_w(width)
        .h(height)
        .pad(DEVTOOLS_PADDING)
        .gap(DEVTOOLS_GAP)
        .bg(with_alpha(ui.theme.surface, DEVTOOLS_ALPHA))
        .id(DEVTOOLS_PANEL)
        .takes_pointer();
    let shown_view = match current {
        DevToolsTab::Elements => inspected.and_then(|inspected| tab.views.get(inspected.view_index)),
        _ => Some(tab.active_view()),
    };
    ui.container(panel, |ui| {
        let line_logical_h = to_logical_size(line_h.into(), scale_permille);
        let title = Style::new()
            .expand_w()
            .min_h(u16::try_from(line_logical_h).unwrap_or(u16::MAX))
            .tooltip_when_cut()
            .font_size(DEVTOOLS_FONT_PX)
            .text_color(ui.theme.text);
        ui.text(title, shown_view.map_or(Cow::Borrowed(""), View::format_title).as_ref());
        ui.container(ui.style_choice_group(), |ui| {
            for devtools_tab in DEVTOOLS_TABS {
                ui.choice(devtools_tab.id(), devtools_tab.label(), devtools_tab == current);
            }
        });
        ui.container(Style::new().expand_w().gap(DEVTOOLS_ROW_GAP), |ui| match current {
            DevToolsTab::Performance => write_performance_rows(ui, devtools, tab.active_view()),
            DevToolsTab::Elements => {
                write_elements_rows(ui, tab, inspected, default_zoom_pct);
            }
            DevToolsTab::Memory => write_memory_rows(ui, tab.active_view()),
            DevToolsTab::Network => write_network_rows(ui, tab.active_view(), extra_rows),
            DevToolsTab::Console => {
                write_console_rows(ui, tab.active_view(), width, rows, metrics, scale_permille);
            }
        });
        write_edges(ui, size, highlighted_id);
    });
}

pub(super) fn write_inspector_boxes(ui: &mut Ui<&mut LayoutSolver>, view: &View, element_index: usize, pane: ClipRect) {
    let theme = ui.theme;
    let solver = view.solver();
    let rect = solver.node_rect(element_index);
    let outer = ClipRect {
        min_x: rect.x,
        min_y: rect.y,
        max_x: rect.x.saturating_add(rect.w.max(0)),
        max_y: rect.y.saturating_add(rect.h.max(0)),
    };
    let content = solver.calculate_content_rect(element_index);
    let padding_fill = Style::new().bg(with_alpha(theme.warning, INSPECTOR_PADDING_ALPHA));
    write_box_at(ui, pane.intersect(outer), padding_fill);
    let content_fill = Style::new().bg(with_alpha(theme.primary, INSPECTOR_CONTENT_ALPHA));
    write_box_at(ui, pane.intersect(content), content_fill);
    let clip_border = Style::new().border(theme.danger, 1);
    write_box_at(ui, pane.intersect(solver.node_clip(element_index)), clip_border);
}

pub(super) fn format_hex(bytes: &[u8]) -> String {
    let mut hex = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

struct LayoutFlagName {
    mask: u32,
    value: u32,
    name: &'static str,
}

impl LayoutFlagName {
    const fn new(mask: u32, value: u32, name: &'static str) -> Self {
        Self { mask, value, name }
    }
}

#[rustfmt::skip]
struct BoxedRow<'a> {
    key       : &'a str,
    label     : &'a str,
    boxed     : &'a str,
    box_width : u16,
    rest      : &'a str,
    color     : u32,
}

struct RequestCells {
    result: &'static str,
    code: String,
    size: String,
    time: String,
}

impl RequestCells {
    fn new(result: &'static str) -> Self {
        Self {
            result,
            code: String::new(),
            size: String::new(),
            time: String::new(),
        }
    }
}

fn write_performance_rows(ui: &mut Ui<&mut LayoutSolver>, devtools: &DevTools, view: &View) {
    let timings = &devtools.timings;
    let timing_window = &devtools.timing_window;
    let shown = &timing_window.shown;
    write_engine_row(ui, view);
    write_us_row(ui, "guest", shown.guest_us);
    write_instructions_row(ui, shown.guest_fuel);
    let [width, height] = view.solver().valid_ranges();
    let valid_for = [format_valid_range("width", width), format_valid_range("height", height)].join(", ");
    write_row(ui, "valid for", &valid_for);
    write_us_row(ui, "pass 0", shown.pass0_us);
    write_us_row(ui, "solve", shown.solve_us);
    write_row(
        ui,
        "view",
        format_args!(
            "{} {}, {} {}",
            timings.elements,
            pick_noun(timings.elements, "element", "elements"),
            timings.primitives,
            pick_noun(timings.primitives, "primitive", "primitives")
        ),
    );
    write_row(
        ui,
        "views",
        format_args!(
            "{} {}, solved in {}",
            timings.views,
            pick_noun(timings.views, "pane", "panes"),
            format_us(shown.views_solve_us)
        ),
    );
    write_us_row(ui, "shell", shown.shell_us);
    write_us_row(ui, "record+submit", shown.record_submit_us);
    write_us_row(ui, "gpu", shown.gpu_us);
    let theme = ui.theme;
    let refresh_period = devtools.refresh_period;
    let frame_color = refresh_period.map_or(theme.text, |period| {
        theme.tone_color(pick_frame_tone(timing_window.shown_frame_max_us, period))
    });
    let frame_max = format_us(timing_window.shown_frame_max_us);
    write_boxed_row(
        ui,
        BoxedRow {
            key: "frame",
            label: "avg",
            boxed: &format_us(shown.frame_us),
            box_width: FRAME_US_BOX_WIDTH,
            rest: &format!("max {frame_max}"),
            color: frame_color,
        },
    );
    match timing_window.shown_fps {
        Some(fps) => {
            let fps_color = refresh_period
                .filter(|_| view.requests_every_frame())
                .map_or(theme.text, |period| theme.tone_color(pick_fps_tone(fps, period)));
            write_colored_row(ui, "fps", format_args!("{fps:.1}"), fps_color);
        }
        None => write_row(ui, "fps", "1 frame, no rate"),
    }
    write_us_row(ui, "wait", shown.wait_us);
    write_row(ui, "draws", "1 draw call, 1 descriptor set");
    let ring_bytes = (timings.total_primitives * size_of::<GpuPrimitive>()) as u64;
    write_frame_kb_row(ui, "ring", ring_bytes, RING_SLOT_BYTES as u64);
    write_frame_kb_row(
        ui,
        "uploads",
        timings.uploaded_bytes as u64,
        timings.staging_slot_bytes as u64,
    );
    if timings.dropped_primitives > 0 {
        let dropped = timings.dropped_primitives;
        let noun = pick_noun(dropped, "primitive", "primitives");
        write_row(ui, "dropped", format_args!("{dropped} {noun}"));
    }
    write_button_row(ui, "present", PRESENT_MODE, timings.present_mode);
    write_row(ui, "resizes", format_args!("{}", timings.resizes));
    let presented = timings.frames_presented;
    let noun = if presented == 1 { "frame" } else { "frames" };
    write_row(ui, "presented", format_args!("{} {noun}", format_count(presented)));
    write_row(ui, "device", devtools.name_of_gpu.as_str());
    write_row(ui, "driver", devtools.driver_info.as_str());
}

fn write_engine_row(ui: &mut Ui<&mut LayoutSolver>, view: &View) {
    let guest = view.guest();
    let engine = match guest {
        Some(guest) if guest.uses_jit() => "JIT",
        Some(_) => "interpreter",
        None if view.format_load_status().is_some() => "not loaded",
        None => "host page",
    };
    if view.is_running() && guest.is_some_and(|guest| guest.has_native_code()) {
        write_button_row(ui, "engine", ENGINE, engine);
    } else {
        write_row(ui, "engine", engine);
    }
}

fn write_button_row(ui: &mut Ui<&mut LayoutSolver>, key: &str, id: u64, label: &str) {
    write_row_with(ui, Style::new().center_cross(), key, |ui| {
        let button = ui
            .style_button(id, Variant::Secondary)
            .h(PRESENT_BUTTON_HEIGHT)
            .pad_xy(PRESENT_BUTTON_PADDING, 0)
            .font_size(DEVTOOLS_FONT_PX);
        ui.text(button, label);
    });
}

fn write_instructions_row(ui: &mut Ui<&mut LayoutSolver>, fuel: RenderFuel) {
    let RenderFuel {
        instructions,
        instruction_limit,
    } = fuel;
    let used = format_count(instructions.into());
    match (u64::from(instructions) * 100).checked_div(u64::from(instruction_limit)) {
        Some(share) => write_boxed_row(
            ui,
            BoxedRow {
                key: "instructions",
                label: "",
                boxed: &used,
                box_width: INSTRUCTIONS_BOX_WIDTH,
                rest: &format!("of {} ({share} %)", format_count(instruction_limit.into())),
                color: ui.theme.text,
            },
        ),
        None => write_row(ui, "instructions", &used),
    }
}

fn write_elements_rows(
    ui: &mut Ui<&mut LayoutSolver>,
    tab: &Tab,
    inspected: Option<InspectedElement>,
    default_zoom_pct: u16,
) {
    let Some(inspected) = inspected else {
        write_row(ui, "element", "none, point at a pane");
        return;
    };
    let view = &tab.views[inspected.view_index];
    let solver = view.solver();
    let element = solver.restore_written_element(inspected.element_index);
    let rect = solver.node_rect(inspected.element_index);
    let scale_permille = view.scale_permille();
    write_row(
        ui,
        "element",
        format_args!("{} in pane {}", inspected.element_index, inspected.view_index),
    );
    if element.parent_index == u32::MAX {
        write_row(ui, "parent", "none, the root");
    } else {
        write_row(ui, "parent", element.parent_index);
    }
    let pane = solver.solved_view_rect();
    let [x, y] = [rect.x - pane.min_x, rect.y - pane.min_y].map(|px| to_logical_offset(px.into(), scale_permille));
    let [w, h] = [rect.w, rect.h].map(|px| to_logical_size(px.into(), scale_permille));
    write_row(ui, "rect", format_args!("x {x}, y {y}, w {w}, h {h}"));
    let percent = f64::from(scale_permille) / 10.0;
    write_row(ui, "scale", format_args!("{percent} %"));
    let zoom_pct = view.zoom_pct().unwrap_or(default_zoom_pct);
    write_row(ui, "zoom", format_args!("{zoom_pct} %"));
    if let Some(progress) = solver.find_cq_progress(inspected.element_index) {
        let percent = u64::from(progress) * 100 / u64::from(CQ_PROGRESS_ONE);
        write_row(ui, "cq progress", format_args!("{percent} %"));
    }
    write_row(ui, "flags", &format_layout_flags(element.layout_flags));
    let [top, right, bottom, left] = element.padding;
    write_row(
        ui,
        "padding",
        format_args!("top {top}, right {right}, bottom {bottom}, left {left}"),
    );
    write_row(ui, "gap", format_args!("{}", element.gap));
    write_row(ui, "font", &format_font(element.font_size));
    write_row(ui, "text", format_args!("{} B", element.text_len));
    if takes_pointer(&solver.elements()[inspected.element_index]) {
        write_row(ui, "pointer", "target");
    } else {
        write_row(ui, "pointer", "passes through");
    }
    match element.id {
        0 => {}
        DISABLED_ID => write_row(ui, "id", "disabled"),
        id => write_row(ui, "id", format_args!("{id:016x}")),
    }
}

fn write_memory_rows(ui: &mut Ui<&mut LayoutSolver>, view: &View) {
    let Some(guest) = view.guest() else {
        write_unloaded_rows(ui, view, "host page, no arena");
        return;
    };
    let header = guest.read_header();
    let element_count = view.element_count() as u64;
    let element_bytes = element_count * ELEMENT_BYTES;
    let tail_bytes = u64::from(view.solver().frame_bytes_used());
    write_row(
        ui,
        "elements",
        format_args!(
            "{element_count} x {ELEMENT_BYTES} B = {}",
            format_frame_kb(element_bytes)
        ),
    );
    write_row(ui, "frame tail", &format_frame_kb(tail_bytes));
    write_row(ui, "frame arena", &format_limit(header.frame_arena_size.into()));
    write_frame_gauge(ui, element_bytes, tail_bytes, u64::from(header.frame_arena_size));
    if view.solver().output_flags() & FRAME_OUTPUT_ARENA_OVERFLOW != 0 {
        let message = "the frame filled the arena, and the elements after it are missing";
        write_colored_row(ui, "overflow", message, ui.theme.danger);
    }
    let heap = format_limit(header.heap_size.into());
    write_row(ui, "heap", format_args!("{heap}, use tracked inside the app"));
    write_row(ui, "stack", &format_limit(header.stack_size.into()));
}

fn write_frame_gauge(ui: &mut Ui<&mut LayoutSolver>, element_bytes: u64, tail_bytes: u64, arena_bytes: u64) {
    let theme = ui.theme;
    let arena_bytes = arena_bytes.max(1);
    let element_permille = (element_bytes * WHOLE_GAUGE_PERMILLE / arena_bytes).min(WHOLE_GAUGE_PERMILLE);
    let tail_permille = (tail_bytes * WHOLE_GAUGE_PERMILLE / arena_bytes).min(WHOLE_GAUGE_PERMILLE - element_permille);
    let gauge = Style::new()
        .row()
        .expand_w()
        .h(GAUGE_HEIGHT)
        .radius(2)
        .bg(theme.surface_hover);
    ui.container(gauge, |ui| {
        ui.element(
            Style::new()
                .w_permille(element_permille as u16)
                .h(GAUGE_HEIGHT)
                .bg(theme.primary),
        );
        ui.spacer();
        ui.element(
            Style::new()
                .w_permille(tail_permille as u16)
                .h(GAUGE_HEIGHT)
                .bg(theme.warning),
        );
    });
}

fn write_network_rows(ui: &mut Ui<&mut LayoutSolver>, view: &View, extra_rows: usize) {
    if view.catalog().is_some() {
        write_row(ui, "address", &view.format_address_without_key());
        write_key_row(ui, view);
        return;
    }
    let Some(guest) = view.guest() else {
        write_unloaded_rows(ui, view, "host page");
        return;
    };
    let header = guest.read_header();
    write_cut_row(ui, "address", &guest.format_address_without_key());
    write_key_row(ui, view);
    if let Some(timings) = guest.timings() {
        write_ms_row(ui, "connect", timings.connect_us);
        write_ms_row(ui, "first byte", timings.first_byte_us);
        write_ms_row(ui, "total", timings.total_us);
    }
    if let Some(tx) = guest.tx_bytes()
        && let Some(rx) = guest.rx_bytes()
    {
        let [sent, received] = [tx, rx].map(|bytes| format_size(bytes as u64));
        write_row(ui, "traffic", format_args!("sent {sent}, received {received}"));
    }
    let app_size = format_size(guest.image_len() as u64);
    let cached = if guest.is_image_cached() { ", cached" } else { "" };
    write_row(ui, "nak app", format_args!("{app_size}{cached}"));
    let sections = [
        ("code", header.code_size),
        ("rodata", header.rodata_size),
        ("data", header.data_size),
        ("bss", header.bss_size),
    ]
    .map(|(name, bytes)| format!("{name} {}", format_size(bytes.into())))
    .join(", ");
    write_cut_row(ui, "sections", &sections);
    write_row(ui, "app id", &format_hex(&header.app_id));
    write_row(ui, "app version", header.app_version);
    write_row_with(ui, Style::new(), "pubkey", |ui| {
        let text = Style::new().font_size(DEVTOOLS_FONT_PX).text_color(ui.theme.text);
        ui.text(text, format_args!("{}\u{2026}", format_hex(&header.pubkey[..8])));
        ui.tooltip(&format_hex(&header.pubkey));
    });
    write_ms_row(ui, "verify", guest.verify_us());
    let shown_requests = REQUESTS_AT_MIN_HEIGHT + extra_rows;
    write_request_rows(ui, guest.requests(), shown_requests);
}

fn write_request_rows(ui: &mut Ui<&mut LayoutSolver>, requests: &RequestLog, shown_requests: usize) {
    let rows = requests.rows();
    if rows.is_empty() {
        return;
    }
    let older = requests.older_count() + rows.len().saturating_sub(shown_requests);
    if older > 0 {
        let noun = if older == 1 { "request" } else { "requests" };
        write_row(ui, "", format_args!("{older} older {noun}"));
    }
    let header = ui.style_text_muted().font_size(DEVTOOLS_FONT_PX);
    write_request_cells(ui, "op", header, ["path", "result", "code", "size", "time"]);
    for row in rows.iter().skip(rows.len().saturating_sub(shown_requests)) {
        let key = match row.op {
            OP_ACTION => "ACTION",
            OP_STREAM_OPEN => "STREAM",
            PICTURE_ROW_OP => "PICTURE",
            INDEX_ROW_OP => "INDEX",
            _ => "QUERY",
        };
        let cells = format_request_cells(row);
        let is_failed = row.op == PICTURE_ROW_OP
            || (row.elapsed.is_some() && !matches!(row.outcome, CQE_OUTCOME_OK | CQE_OUTCOME_CANCELLED));
        let color = if is_failed { ui.theme.danger } else { ui.theme.text };
        let style = Style::new().font_size(DEVTOOLS_FONT_PX).text_color(color);
        write_request_cells(
            ui,
            key,
            style,
            [&row.path, cells.result, &cells.code, &cells.size, &cells.time],
        );
    }
}

fn write_request_cells(ui: &mut Ui<&mut LayoutSolver>, key: &str, style: Style, cells: [&str; 5]) {
    let [path, result, code, size, time] = cells;
    write_row_with(ui, Style::new(), key, |ui| {
        ui.text(style.expand_w().tooltip_when_cut(), path);
        ui.text(style.w(RESULT_COLUMN_WIDTH).tooltip_when_cut(), result);
        for (width, number) in [
            (CODE_COLUMN_WIDTH, code),
            (SIZE_COLUMN_WIDTH, size),
            (TIME_COLUMN_WIDTH, time),
        ] {
            ui.row(Style::new().w(width).end_main(), |ui| ui.text(style, number));
        }
    });
}

fn format_request_cells(row: &RequestRow) -> RequestCells {
    let code = || row.code.to_string();
    let size = || format_size(row.bytes);
    let time = || {
        row.elapsed
            .map_or_else(String::new, |elapsed| format_ms(elapsed.as_secs_f64() * 1e6))
    };
    if row.op == PICTURE_ROW_OP {
        return match row.outcome {
            CQE_OUTCOME_OK => RequestCells {
                size: size(),
                ..RequestCells::new("broken")
            },
            CQE_OUTCOME_APP_ERROR => RequestCells {
                code: code(),
                ..RequestCells::new("error")
            },
            _ => RequestCells::new(format_transport_error(row.code)),
        };
    }
    if row.is_streaming {
        return RequestCells {
            code: code(),
            size: size(),
            ..RequestCells::new("open")
        };
    }
    if row.elapsed.is_none() {
        return RequestCells::new("waiting");
    }
    match row.outcome {
        CQE_OUTCOME_OK | CQE_OUTCOME_APP_ERROR => RequestCells {
            code: code(),
            size: size(),
            time: time(),
            ..RequestCells::new(if row.outcome == CQE_OUTCOME_OK { "ok" } else { "error" })
        },
        CQE_OUTCOME_CANCELLED => RequestCells {
            time: time(),
            ..RequestCells::new("cancelled")
        },
        _ => RequestCells {
            time: time(),
            ..RequestCells::new(format_transport_error(row.code))
        },
    }
}

fn format_transport_error(code: u32) -> &'static str {
    match code {
        TRANSPORT_ERR_INVALID_ARG => "InvalidArg",
        TRANSPORT_ERR_TOO_MANY_OPS => "TooManyOps",
        TRANSPORT_ERR_BUSY => "Busy",
        TRANSPORT_ERR_NO_NETWORK_ORIGIN => "NoNetworkOrigin",
        TRANSPORT_ERR_CONNECT_FAILED => "ConnectFailed",
        TRANSPORT_ERR_TIMEOUT => "Timeout",
        TRANSPORT_ERR_OVERSIZED => "Oversized",
        TRANSPORT_ERR_RESET_OR_TRUNCATED => "ResetOrTruncated",
        TRANSPORT_ERR_NOT_FOUND => "NotFound",
        TRANSPORT_ERR_UPSTREAM_UNAVAILABLE => "UpstreamUnavailable",
        TRANSPORT_ERR_RATE_LIMITED => "RateLimited",
        TRANSPORT_ERR_PROTOCOL_ERROR => "ProtocolError",
        TRANSPORT_ERR_OUT_OF_MEMORY => "OutOfMemory",
        TRANSPORT_ERR_QUIC_UNAVAILABLE => "QuicUnavailable",
        TRANSPORT_ERR_REQUEST_TOO_LARGE => "RequestTooLarge",
        TRANSPORT_ERR_INTEGRITY => "Integrity",
        _ => "TransportError",
    }
}

// The panel does not scroll, so it shows the newest lines that fit, each cut to one line, under the count of the older
// ones. The count of a repeated line sits in the key column in the color of text, so a line that comes in every frame
// keeps its place. The Host marks its own lines with a badge, which the text of an app cannot draw
// Each line wraps in the column right of the keys and shows `CONSOLE_LINE_CHARS` characters at most, so the rows of a
// line are counted before the solve on the device widths the solve gives that column, and the newest lines that fit the
// rows of the height of the panel are shown
fn write_console_rows(
    ui: &mut Ui<&mut LayoutSolver>,
    view: &View,
    width: u16,
    shown_rows: usize,
    metrics: &mut TextMetrics,
    scale_permille: u16,
) {
    let lines = view.console().lines();
    let font_size = to_device_font_size(DEVTOOLS_FONT_PX, scale_permille);
    let to_device = |px: u16| i64::from(to_device_px(px.into(), scale_permille));
    let text_w = to_device(width)
        - 2 * to_device(DEVTOOLS_PADDING)
        - to_device(DEVTOOLS_KEY_WIDTH)
        - to_device(DEVTOOLS_KEY_GAP);
    let text_w = i32::try_from(text_w.max(1)).unwrap_or(i32::MAX);
    let mut rows = 0;
    let mut older = lines.len();
    for (index, line) in lines.iter().enumerate().rev() {
        let line_rows = count_wrapped_lines(metrics, &format_console_text(line), font_size, text_w);
        if rows + line_rows + usize::from(index > 0) > shown_rows {
            break;
        }
        rows += line_rows;
        older = index;
    }
    if older > 0 {
        write_row(ui, "", format_args!("{older} older lines"));
    }
    let stripe = with_alpha(ui.theme.surface_hover, CONSOLE_STRIPE_ALPHA);
    for line in lines.iter().skip(older) {
        let background = if line.sequence % 2 == 1 { stripe } else { 0 };
        ui.row(Style::new().expand_w().gap(DEVTOOLS_KEY_GAP).bg(background), |ui| {
            ui.row(Style::new().w(DEVTOOLS_KEY_WIDTH).gap(8), |ui| {
                if line.kind == LineKind::Host {
                    ui.text(ui.style_badge(Tone::Info).h(0), HOST_MARK);
                }
                if line.count > 1 {
                    let count = Style::new().font_size(DEVTOOLS_FONT_PX).text_color(ui.theme.text);
                    ui.text(count, (line.count, "x"));
                }
            });
            let color = match line.kind {
                LineKind::Host | LineKind::Info => ui.theme.text,
                LineKind::Warning => ui.theme.tone_color(Tone::Warning),
                LineKind::Error => ui.theme.tone_color(Tone::Danger),
            };
            let text = Style::new()
                .expand_w()
                .wrap()
                .font_size(DEVTOOLS_FONT_PX)
                .text_color(color);
            let shown = format_console_text(line);
            let is_cut = shown.len() < line.text.len();
            ui.text(text, shown.as_ref());
            if is_cut {
                ui.tooltip(line.text.as_str());
            }
        });
    }
}

fn format_console_text(line: &ConsoleLine) -> Cow<'_, str> {
    match line.text.char_indices().nth(CONSOLE_LINE_CHARS) {
        Some((cut, _)) => Cow::Owned(format!("{}\u{2026}", &line.text[..cut])),
        None => Cow::Borrowed(&line.text),
    }
}

fn write_key_row(ui: &mut Ui<&mut LayoutSolver>, view: &View) {
    if let Some(key) = view.publisher_key()
        && let Some(status) = key.format_status()
    {
        write_row_with(ui, Style::new().center_cross(), "key", |ui| {
            ui.badge(&status, key.pick_tone());
        });
    }
}

fn write_unloaded_rows(ui: &mut Ui<&mut LayoutSolver>, view: &View, page_source: &str) {
    let Some(status) = view.format_load_status() else {
        write_row(ui, "source", page_source);
        return;
    };
    write_row(ui, "address", &view.format_address());
    write_row(ui, "load", &status);
}

fn write_us_row(ui: &mut Ui<&mut LayoutSolver>, key: &str, us: f64) {
    write_row(ui, key, &format_us(us));
}

fn write_ms_row(ui: &mut Ui<&mut LayoutSolver>, key: &str, us: f64) {
    write_row(ui, key, &format_ms(us));
}

fn write_frame_kb_row(ui: &mut Ui<&mut LayoutSolver>, key: &str, bytes: u64, limit_bytes: u64) {
    write_boxed_row(
        ui,
        BoxedRow {
            key,
            label: "",
            boxed: &format_frame_kb(bytes),
            box_width: FRAME_KB_BOX_WIDTH,
            rest: &format!("of {}", format_limit(limit_bytes)),
            color: ui.theme.text,
        },
    );
}

fn write_boxed_row(ui: &mut Ui<&mut LayoutSolver>, row: BoxedRow) {
    write_row_with(ui, Style::new(), row.key, |ui| {
        let text = Style::new().font_size(DEVTOOLS_FONT_PX).text_color(row.color);
        if !row.label.is_empty() {
            ui.text(text, row.label);
        }
        ui.text(text.w(row.box_width), row.boxed);
        ui.text(text.expand_w(), row.rest);
    });
}

fn write_row(ui: &mut Ui<&mut LayoutSolver>, key: &str, value: impl TextSource) {
    write_colored_row(ui, key, value, ui.theme.text);
}

// Truncates long values to a single line with a full-text hover tooltip so fixed-height panel rows cannot wrap
fn write_cut_row(ui: &mut Ui<&mut LayoutSolver>, key: &str, value: &str) {
    write_row_with(ui, Style::new(), key, |ui| {
        let text = Style::new()
            .expand_w()
            .tooltip_when_cut()
            .font_size(DEVTOOLS_FONT_PX)
            .text_color(ui.theme.text);
        ui.text(text, value);
    });
}

fn write_colored_row(ui: &mut Ui<&mut LayoutSolver>, key: &str, value: impl TextSource, color: u32) {
    write_row_with(ui, Style::new(), key, |ui| {
        let value_style = Style::new()
            .wrap()
            .expand_w()
            .font_size(DEVTOOLS_FONT_PX)
            .text_color(color);
        ui.text(value_style, value);
    });
}

fn write_row_with(
    ui: &mut Ui<&mut LayoutSolver>,
    row: Style,
    key: &str,
    value: impl FnOnce(&mut Ui<&mut LayoutSolver>),
) {
    ui.row(row.expand_w().gap(DEVTOOLS_KEY_GAP), |ui| {
        let key_style = ui.style_text_muted().w(DEVTOOLS_KEY_WIDTH).font_size(DEVTOOLS_FONT_PX);
        ui.text(key_style, key);
        value(ui);
    });
}

// The strips take the pointer over the padding of the panel, the corner over both of them, and the line of an edge lights
// while the shell holds the id of its strip, under the pointer or in a drag. An overlay starts inside the padding, so
// each one moves back by the padding to the outer box
fn write_edges(ui: &mut Ui<&mut LayoutSolver>, [width, height]: [u16; 2], highlighted_id: u64) {
    let outside = -i32::from(DEVTOOLS_PADDING);
    let inset = i32::from(DEVTOOLS_EDGE_INSET);
    let strip = Style::new().overlay().takes_pointer();
    let left = strip.w(DEVTOOLS_EDGE_PX).h(height).id(DEVTOOLS_LEFT_EDGE);
    ui.element(left.offset(outside, outside).cursor(Cursor::ColResize));
    let top = strip.w(width).h(DEVTOOLS_EDGE_PX).id(DEVTOOLS_TOP_EDGE);
    ui.element(top.offset(outside, outside).cursor(Cursor::RowResize));
    let corner = strip.w(DEVTOOLS_CORNER_PX).h(DEVTOOLS_CORNER_PX).id(DEVTOOLS_CORNER);
    ui.element(corner.offset(outside, outside).cursor(Cursor::NwseResize));
    let [lit_left, lit_top] = if DEVTOOLS_EDGES.contains(&highlighted_id) {
        find_moved_axes(highlighted_id)
    } else {
        [false; 2]
    };
    let line = Style::new().overlay().bg(ui.theme.primary);
    if lit_left {
        let left = line
            .w(DEVTOOLS_EDGE_LINE_PX)
            .h(height.saturating_sub(2 * DEVTOOLS_EDGE_INSET));
        ui.element(left.offset(outside, outside + inset));
    }
    if lit_top {
        let top = line
            .w(width.saturating_sub(2 * DEVTOOLS_EDGE_INSET))
            .h(DEVTOOLS_EDGE_LINE_PX);
        ui.element(top.offset(outside + inset, outside));
    }
}

// The width moves with the left edge and the corner, the height with the top edge and the corner
fn find_moved_axes(edge: u64) -> [bool; 2] {
    [edge != DEVTOOLS_TOP_EDGE, edge != DEVTOOLS_LEFT_EDGE]
}

fn fit_size_to_body(size: [u16; 2], body: ClipRect, scale_permille: u16) -> [u16; 2] {
    let room = [body.width(), body.height()].map(|device_px| {
        let logical = to_logical_size(device_px.into(), scale_permille) - 2 * i64::from(BODY_PADDING);
        u16::try_from(logical.max(0)).unwrap_or(u16::MAX)
    });
    array::from_fn(|axis| size[axis].min(room[axis]).max(DEVTOOLS_MIN_SIZE[axis]))
}

fn find_line_height(metrics: &mut TextMetrics, scale_permille: u16) -> i32 {
    let font_size = to_device_font_size(DEVTOOLS_FONT_PX, scale_permille);
    metrics.find_size(resolve_font_size(font_size)).line_height()
}

// The rows of text that fit under the tabs, counted on the device pixels of a line and its gap, since the solve lays
// them out on those
fn count_body_rows(height: u16, line_h: i32, scale_permille: u16) -> usize {
    let to_device = |px: u16| i64::from(to_device_px(px.into(), scale_permille));
    let body = to_device(height.saturating_sub(DEVTOOLS_CHROME_HEIGHT)) + to_device(DEVTOOLS_ROW_GAP);
    let pitch = i64::from(line_h) + to_device(DEVTOOLS_ROW_GAP);
    usize::try_from(body.max(0) / pitch.max(1)).unwrap_or(0)
}

fn pick_frame_tone(frame_max_us: f64, refresh_period: Duration) -> Tone {
    let period_us = refresh_period.as_secs_f64() * 1e6;
    if frame_max_us <= period_us * FRAME_SUCCESS_PERIOD_SHARE {
        Tone::Success
    } else if frame_max_us <= period_us {
        Tone::Warning
    } else {
        Tone::Danger
    }
}

fn pick_fps_tone(fps: f64, refresh_period: Duration) -> Tone {
    let refresh_rate = 1.0 / refresh_period.as_secs_f64();
    if fps >= refresh_rate * FPS_SUCCESS_RATE_SHARE {
        Tone::Success
    } else if fps >= refresh_rate * FPS_WARNING_RATE_SHARE {
        Tone::Warning
    } else {
        Tone::Danger
    }
}

fn format_font(font_size: u16) -> String {
    let mut font = format!("{} px", font_size & FONT_PX_MASK);
    let styles = FONT_STYLE_NAMES.iter().filter(|(bit, _)| font_size & bit != 0);
    for (_, name) in styles {
        font.push(' ');
        font.push_str(name);
    }
    font
}

fn format_layout_flags(flags: u32) -> String {
    let capacity = (LAYOUT_FLAG_NAMES.iter().chain(&LAYER_FLAG_NAMES))
        .map(|flag| flag.name.len() + 1)
        .sum();
    let mut names = String::with_capacity(capacity);
    let is_layer = matches!(
        (flags & PLACEMENT_MASK) >> PLACEMENT_SHIFT,
        PLACEMENT_TOP_LAYER | PLACEMENT_TOP_LAYER_HOVER
    );
    let layer_bits = LAYER_SIDE_MASK | LAYER_ALIGN_MASK;
    let anchor_names = (LAYOUT_FLAG_NAMES.iter()).filter(|flag| !is_layer || (flag.mask & layer_bits) == 0);
    let layer_names = (LAYER_FLAG_NAMES.iter()).filter(|_| is_layer);
    for flag in anchor_names
        .chain(layer_names)
        .filter(|flag| flags & flag.mask == flag.value)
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

fn format_valid_range(axis: &str, [min, end]: [u16; 2]) -> String {
    match [min, end] {
        [0, 0] => format!("any {axis}"),
        [min, 0] => format!("{axis} {min} and up"),
        [min, end] if end - 1 == min => format!("{axis} {min}"),
        [min, end] => format!("{axis} {min} to {}", end - 1),
    }
}

fn format_us(us: f64) -> String {
    format!("{} {MICROSECONDS}", format_count(us.round() as u64))
}

fn format_ms(us: f64) -> String {
    format!("{:.2} ms", us / 1000.0)
}

fn format_count(count: u64) -> String {
    let digits = count.to_string();
    if digits.len() < GROUPED_DIGITS {
        return digits;
    }
    let mut grouped = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            grouped.push(' ');
        }
        grouped.push(digit);
    }
    grouped
}

fn format_size(bytes: u64) -> String {
    let scaled = |unit: u64| bytes as f64 / unit as f64;
    match bytes {
        ..KB_BYTES => format!("{bytes} B"),
        KB_BYTES..MB_BYTES => format!("{:.1} KB", scaled(KB_BYTES)),
        MB_BYTES..GB_BYTES => format!("{:.1} MB", scaled(MB_BYTES)),
        _ => format!("{:.1} GB", scaled(GB_BYTES)),
    }
}

fn format_frame_kb(bytes: u64) -> String {
    format!("{:.1} KB", bytes as f64 / KB_BYTES as f64)
}

fn format_limit(bytes: u64) -> String {
    if bytes >= MB_BYTES && bytes.is_multiple_of(MB_BYTES) {
        format!("{} MB", bytes / MB_BYTES)
    } else if bytes >= KB_BYTES && bytes.is_multiple_of(KB_BYTES) {
        format!("{} KB", bytes / KB_BYTES)
    } else {
        format!("{bytes} B")
    }
}

fn pick_noun(count: usize, one: &'static str, many: &'static str) -> &'static str {
    if count == 1 { one } else { many }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::console::CONSOLE_LINES;
    use crate::glyphs::HostFonts;
    use crate::layout::NodeRect;
    use crate::net::test_support::build_idle_client;
    use crate::net::{LoadError, LoadTimings, RemoteAddress, RemoteLoad};
    use crate::pins::KeyStatus;
    use crate::pins::tests::build_memory_pins;
    use crate::sandbox::test_support::{build_ranged_frame_image, build_static_frame_image, counted_loop_image};
    use crate::sandbox::{MAX_FIRST_FRAME_INSTRUCTIONS, MAX_FRAME_INSTRUCTIONS};
    use crate::scale::DEFAULT_ZOOM_PCT;
    use crate::scroll::ScrollStates;
    use crate::shell::BODY_PADDING;
    use crate::view::GuestAddress;
    use crate::view::tests::create_test_instance;
    use nak_abi::frame::{DEFAULT_SCALE_PERMILLE, FrameContext};

    const LONG_NAME_OF_GPU: &str = "NVIDIA GeForce RTX 4090 Laptop GPU";
    const LONG_DRIVER_INFO: &str = "2026.04.17 (AMD proprietary shader compiler)";

    // Catches a DevTools row at 14 px that runs into the right or the bottom padding of the panel at its least or its most
    // width, for a guest pane, for an element of a host page, with the dropped row shown, with long GPU and driver names
    // and with the longest valid ranges.
    #[test]
    fn every_devtools_tab_fits_inside_the_panel_at_14_px() {
        let key = "8f".repeat(32);
        let remote = |link: &str| GuestAddress::Remote(RemoteAddress::parse(link).unwrap());
        let slowest = LoadTimings {
            connect_us: 3_000_000.0,
            first_byte_us: 8_000_000.0,
            total_us: 30_000_000.0,
        };
        let slowest = RemoteLoad {
            slug: "hello".to_owned(),
            tx_bytes: 4096 + 40,
            rx_bytes: 16 << 20,
            timings: slowest,
            rtt_us: 250_000,
            is_cached: false,
        };
        let guests = [
            (GuestAddress::file(PathBuf::from("guests/hello.nak")), None),
            (
                remote(&format!("nak://127.0.0.1:65535/hello?nak-key={key}")),
                Some(slowest.clone()),
            ),
            (remote("nak://127.0.0.1:65535/hello"), Some(slowest)),
        ];
        let link = format!("nak://127.0.0.1:65535/hello?nak-key={key}");
        let net = build_idle_client();
        let loading = View::open_remote(RemoteAddress::parse(&link).unwrap(), &net, &mut build_memory_pins());
        assert_tabs_fit(loading);
        let mut failed = View::open_remote(RemoteAddress::parse(&link).unwrap(), &net, &mut build_memory_pins());
        failed.complete_load(
            Err(LoadError::Connect(
                "No connection could be made because the target machine actively refused it. (os error 10061)"
                    .to_owned(),
            )),
            &mut build_memory_pins(),
            false,
        );
        assert_tabs_fit(failed);
        for (address, remote_load) in guests {
            let image = counted_loop_image(1);
            let key_status = match &address {
                GuestAddress::File { .. } | GuestAddress::Bundle { .. } => KeyStatus::File,
                GuestAddress::Folder { .. } => KeyStatus::Folder,
                GuestAddress::Remote(_) => KeyStatus::Unsaved,
            };
            let created = create_test_instance(&image, None, 12.3);
            let mut guest = View::new(address, image, created, remote_load, key_status);
            guest.fill_test_request_log();
            assert_tabs_fit(guest);
        }
        let root = UiElement {
            parent_index: u32::MAX,
            ..UiElement::default()
        };
        let longest_ranges = [[u16::MAX - 1, u16::MAX]; 2];
        let image = build_ranged_frame_image(&[root], longest_ranges);
        let address = GuestAddress::file(PathBuf::from("ranged.nak"));
        let created = create_test_instance(&image, None, 12.3);
        let mut ranged = View::new(address, image, created, None, KeyStatus::File);
        let at_the_ranges = FrameContext {
            viewport_width: u16::MAX - 1,
            viewport_height: u16::MAX - 1,
            ..FrameContext::default()
        };
        ranged.render(at_the_ranges, &mut FrameTimings::default());
        assert_eq!(ranged.solver().valid_ranges(), longest_ranges);
        assert_tabs_fit(ranged);
    }

    // Catches a window that shows numbers from before a pause, hides sparse frames, averages over frames of another
    // window, loses the maximum of the instructions or of the frame, pairs that maximum with the limit of another
    // frame, or claims a rate from one frame.
    #[test]
    fn the_timing_window_starts_over_after_a_pause_and_publishes_half_seconds_of_steady_frames() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let frame = build_window_timings;
        let mut window = TimingWindow::default();

        window.add_frame(&frame(100.0, 10, MAX_FRAME_INSTRUCTIONS), at(0));
        assert_eq!(window.shown, frame(100.0, 10, MAX_FRAME_INSTRUCTIONS));
        assert_eq!(window.shown_fps, None);
        window.add_frame(&frame(300.0, 30, MAX_FRAME_INSTRUCTIONS), at(10));
        assert_eq!(window.shown, frame(200.0, 30, MAX_FRAME_INSTRUCTIONS));
        assert_rate(window.shown_fps, 100.0);
        window.add_frame(&frame(200.0, 20, MAX_FRAME_INSTRUCTIONS), at(250));
        window.add_frame(&frame(200.0, 20, MAX_FRAME_INSTRUCTIONS), at(450));
        window.add_frame(&frame(1000.0, 5, MAX_FRAME_INSTRUCTIONS), at(500));
        assert_eq!(window.shown, frame(200.0, 30, MAX_FRAME_INSTRUCTIONS));
        assert_eq!(window.shown_frame_max_us, 300.0);
        assert_rate(window.shown_fps, 3.0 / 0.45);
        window.add_frame(&frame(5000.0, 50, MAX_FRAME_INSTRUCTIONS), at(600));
        assert_eq!(window.shown, frame(200.0, 30, MAX_FRAME_INSTRUCTIONS));
        window.add_frame(&frame(10.0, 1, MAX_FRAME_INSTRUCTIONS), at(1000));
        assert_eq!(window.shown, frame(3000.0, 50, MAX_FRAME_INSTRUCTIONS));
        assert_eq!(window.shown_frame_max_us, 5000.0);
        assert_rate(window.shown_fps, 10.0);

        window.add_frame(&frame(20.0, 2, MAX_FRAME_INSTRUCTIONS), at(3000));
        assert_eq!(window.shown, frame(20.0, 2, MAX_FRAME_INSTRUCTIONS));
        assert_eq!(window.shown_fps, None);

        for (frame_us, ms) in [(40.0, 4000), (80.0, 5000), (160.0, 6000)] {
            window.add_frame(&frame(frame_us, 1, MAX_FRAME_INSTRUCTIONS), at(ms));
            assert_eq!(window.shown, frame(frame_us, 1, MAX_FRAME_INSTRUCTIONS));
            assert_eq!(window.shown_frame_max_us, frame_us);
            assert_eq!(window.shown_fps, None);
        }

        window.add_frame(&frame(100.0, 1, MAX_FRAME_INSTRUCTIONS), at(7000));
        window.add_frame(&frame(300.0, 3, MAX_FRAME_INSTRUCTIONS), at(7100));
        assert_eq!(window.shown, frame(200.0, 3, MAX_FRAME_INSTRUCTIONS));
        assert_rate(window.shown_fps, 10.0);
        window.add_frame(&frame(200.0, 2, MAX_FRAME_INSTRUCTIONS), at(7200));
        window.add_frame(&frame(900.0, 9, MAX_FRAME_INSTRUCTIONS), at(7500));
        assert_eq!(window.shown, frame(200.0, 3, MAX_FRAME_INSTRUCTIONS));
        assert_eq!(window.shown_frame_max_us, 300.0);
        assert_rate(window.shown_fps, 10.0);
        window.add_frame(&frame(1100.0, 11, MAX_FRAME_INSTRUCTIONS), at(7600));
        assert_eq!(window.shown, frame(200.0, 3, MAX_FRAME_INSTRUCTIONS));

        window.add_frame(&frame(500.0, 16_000_000, MAX_FIRST_FRAME_INSTRUCTIONS), at(9000));
        window.add_frame(&frame(100.0, 3_000_000, MAX_FRAME_INSTRUCTIONS), at(9010));
        assert_eq!(window.shown, frame(300.0, 16_000_000, MAX_FIRST_FRAME_INSTRUCTIONS));
        window.add_frame(&frame(100.0, 2_000_000, MAX_FIRST_FRAME_INSTRUCTIONS), at(11000));
        window.add_frame(&frame(100.0, 5_000_000, MAX_FRAME_INSTRUCTIONS), at(11010));
        assert_eq!(window.shown, frame(100.0, 5_000_000, MAX_FRAME_INSTRUCTIONS));
    }

    // Catches a frame or fps tone on the wrong side of its limit, limits that ignore the refresh period, and 140 fps
    // on a 144 Hz screen shown as missed frames.
    #[test]
    fn the_frame_and_fps_tones_follow_the_refresh_period_of_the_screen() {
        let at_60_hz = Duration::from_nanos(16_666_667);
        let at_144_hz = Duration::from_nanos(6_944_444);
        let frames = [
            (12_400.0, at_60_hz, Tone::Success),
            (12_600.0, at_60_hz, Tone::Warning),
            (16_600.0, at_60_hz, Tone::Warning),
            (16_700.0, at_60_hz, Tone::Danger),
            (5_200.0, at_144_hz, Tone::Success),
            (5_300.0, at_144_hz, Tone::Warning),
            (6_900.0, at_144_hz, Tone::Warning),
            (7_000.0, at_144_hz, Tone::Danger),
        ];
        for (frame_max_us, period, tone) in frames {
            assert!(
                pick_frame_tone(frame_max_us, period) == tone,
                "a frame of {frame_max_us} us at {period:?}"
            );
        }
        let rates = [
            (57.5, at_60_hz, Tone::Success),
            (56.5, at_60_hz, Tone::Warning),
            (45.5, at_60_hz, Tone::Warning),
            (44.5, at_60_hz, Tone::Danger),
            (140.0, at_144_hz, Tone::Success),
            (136.0, at_144_hz, Tone::Warning),
            (108.5, at_144_hz, Tone::Warning),
            (107.5, at_144_hz, Tone::Danger),
        ];
        for (fps, period, tone) in rates {
            assert!(pick_fps_tone(fps, period) == tone, "{fps} fps at {period:?}");
        }
    }

    // Catches a least panel wider than its row of tabs, a panel that ignores the width of a drag or passes the window, a
    // panel off the right edge of the window, a gauge that keeps a fixed width in a wider panel, and gauge parts measured
    // on another width than the bar
    #[test]
    fn the_panel_takes_the_width_of_its_drag_inside_the_window_and_the_gauge_follows() {
        let rest = ScrollStates::default();
        let image = counted_loop_image(1);
        let address = GuestAddress::file(PathBuf::from("guests/hello.nak"));
        let created = create_test_instance(&image, None, 12.3);
        let tab = Tab::new(0, View::new(address, image, created, None, KeyStatus::File));
        let mut devtools = DevTools::new();
        devtools.tab = DevToolsTab::Memory;
        let body = i32::from(BODY_PADDING);
        let padding = i32::from(DEVTOOLS_PADDING);
        let windows = [700, 1280, 2000].map(|window_w| ClipRect::from_viewport(0, 0, window_w, 800));
        let dragged_widths = [DEVTOOLS_MIN_SIZE[0], 900, u16::MAX];
        for (window, dragged_w) in windows
            .into_iter()
            .flat_map(|window| dragged_widths.map(|w| (window, w)))
        {
            let window_w = i32::from(window.width());
            devtools.size = [dragged_w, DEVTOOLS_MIN_SIZE[1]];
            let size = devtools.calculate_shown_size(window, DEFAULT_SCALE_PERMILLE);
            let mut solver = LayoutSolver::new();
            let mut ui = solver.begin_host_frame(0);
            let layer = Style::new().col().expand_w().expand_h().pad(BODY_PADDING);
            ui.container(layer, |ui| {
                write_devtools(
                    ui,
                    &devtools,
                    &tab,
                    None,
                    size,
                    0,
                    DEFAULT_ZOOM_PCT,
                    &mut HostFonts::new().metrics,
                    DEFAULT_SCALE_PERMILLE,
                )
            });
            solver.solve(window, &rest, -1, -1, 0, None, None, &mut HostFonts::new(), &mut []);
            let [panel, tabs] = find_panel_and_tabs(&solver);
            let expected_w = i32::from(dragged_w).clamp(tabs.w + 2 * padding, window_w - 2 * body);
            assert_eq!(panel.w, expected_w, "window {window_w}, drag {dragged_w}");
            assert_eq!(panel.x + panel.w, window_w - body, "window {window_w}");
            let first_part = (solver.elements().iter())
                .position(|element| element.layout_flags & LAYOUT_WIDTH_PERMILLE != 0)
                .expect("the Memory tab of a guest has a frame gauge");
            let gauge = solver.elements()[first_part].parent_index as usize;
            let bar = solver.node_rect(gauge);
            assert_eq!(bar.w, panel.w - 2 * padding, "window {window_w}");
            let parts_w: i32 = (first_part..first_part + 3).map(|part| solver.node_rect(part).w).sum();
            assert_eq!(parts_w, bar.w, "window {window_w}");

            let mut solver = LayoutSolver::new();
            let mut ui = solver.begin_host_frame(0);
            let column = Style::new().col().w(bar.w as u16);
            ui.container(column, |ui| write_frame_gauge(ui, 300, 250, 1000));
            solver.solve(window, &rest, -1, -1, 0, None, None, &mut HostFonts::new(), &mut []);
            let [element_part, free_part, tail_part] = [2, 3, 4].map(|part| solver.node_rect(part).w);
            assert_eq!(element_part, bar.w * 300 / 1000, "window {window_w}");
            assert_eq!(element_part + tail_part, bar.w * 550 / 1000, "window {window_w}");
            assert_eq!(element_part + free_part + tail_part, bar.w, "window {window_w}");
        }
    }

    // Catches a content box that takes the logical padding of an element off its device rect, boxes of the inspector that the
    // conversion scales again at 1250, and a rect row in device pixels beside the logical padding of the same element.
    #[test]
    fn the_inspector_at_1250_covers_the_device_boxes_of_an_element_and_its_rect_row_reads_logical_pixels_from_its_pane()
    {
        let rest = ScrollStates::default();
        let root = UiElement {
            parent_index: u32::MAX,
            ..UiElement::default()
        };
        let card = UiElement {
            parent_index: 0,
            width: 200,
            height: 40,
            padding: [8; 4],
            ..UiElement::default()
        };
        let image = build_static_frame_image(&[root, card], "");
        let address = GuestAddress::file(PathBuf::from("card.nak"));
        let created = create_test_instance(&image, None, 0.0);
        let mut tab = Tab::new(0, View::new(address, image, created, None, KeyStatus::File));
        let pane = ClipRect::from_viewport(801, 38, 500, 400);
        let mut fonts = HostFonts::new();
        let scaled = FrameContext {
            scale_permille: 1250,
            ..FrameContext::default()
        };
        tab.views[0].set_scale(1250);
        tab.views[0].render(scaled, &mut FrameTimings::default());
        tab.views[0].solve(pane, -1, -1, &mut fonts, &mut []);
        let solver = tab.views[0].solver();
        let to_clip = |rect: NodeRect| ClipRect::from_viewport(rect.x, rect.y, rect.w, rect.h);
        let card_box = to_clip(solver.node_rect(1));
        let content = solver.calculate_content_rect(1);
        assert_eq!(
            [content.min_x - card_box.min_x, card_box.max_x - content.max_x],
            [10, 10]
        );

        let mut boxes = LayoutSolver::new();
        boxes.set_scale(1250);
        let mut ui = boxes.begin_host_frame(0);
        ui.container(Style::new().col(), |ui| {
            write_inspector_boxes(ui, &tab.views[0], 1, pane);
        });
        let window = ClipRect::from_viewport(0, 0, 1400, 600);
        boxes.solve(window, &rest, -1, -1, 0, None, None, &mut fonts, &mut []);
        let clip = solver.node_clip(1).intersect(pane);
        let painted = [2, 4, 6].map(|index| to_clip(boxes.node_rect(index)));
        assert_eq!(painted, [card_box, content, clip]);

        let inspected = InspectedElement {
            serial: 0,
            view_index: 0,
            element_index: 1,
        };
        let mut rows = LayoutSolver::new();
        let mut ui = rows.begin_host_frame(0);
        ui.container(Style::new().col(), |ui| {
            write_elements_rows(ui, &tab, Some(inspected), DEFAULT_ZOOM_PCT);
        });
        let texts: Vec<&str> = (0..rows.elements().len()).map(|index| rows.frame_text(index)).collect();
        let read_row = |key: &str| texts[texts.iter().position(|&text| text == key).unwrap() + 1];
        assert_eq!(read_row("rect"), "x 0, y 0, w 200, h 40");
        assert_eq!(read_row("scale"), "125 %");
        assert_eq!(read_row("padding"), "top 8, right 8, bottom 8, left 8");
    }

    fn build_window_timings(frame_us: f64, instructions: u32, instruction_limit: u32) -> FrameTimings {
        FrameTimings {
            guest_fuel: RenderFuel {
                instructions,
                instruction_limit,
            },
            guest_us: frame_us * 0.5,
            pass0_us: frame_us * 0.25,
            solve_us: frame_us * 0.75,
            views_solve_us: frame_us * 1.5,
            shell_us: frame_us * 2.0,
            record_submit_us: frame_us * 3.0,
            gpu_us: frame_us * 4.0,
            frame_us,
            wait_us: frame_us * 6.0,
            ..FrameTimings::default()
        }
    }

    fn assert_rate(fps: Option<f64>, expected: f64) {
        let fps = fps.expect("a window of two frames or more has a rate");
        assert!((fps - expected).abs() < 1e-6, "fps {fps}, expected {expected}");
    }

    fn assert_tabs_fit(mut guest: View) {
        let long_line = |index: usize| format!("line {index} {}", "of the Console ".repeat(20));
        for index in 0..=CONSOLE_LINES {
            guest.console_mut().push_host(&long_line(index));
        }
        guest.console_mut().push_host(&long_line(CONSOLE_LINES));
        let rest = ScrollStates::default();
        let mut tab = Tab::new(0, guest);
        tab.add_view();
        let page = &mut tab.views[1];
        page.render(FrameContext::default(), &mut FrameTimings::default());
        let page_rect = ClipRect::from_viewport(0, 0, 600, 400);
        page.solve(page_rect, -1, -1, &mut HostFonts::new(), &mut []);
        tab.active_view = 0;
        let inspected = Some(InspectedElement {
            serial: 0,
            view_index: 1,
            element_index: 1,
        });
        let timings = FrameTimings {
            guest_fuel: RenderFuel {
                instructions: MAX_FIRST_FRAME_INSTRUCTIONS,
                instruction_limit: MAX_FIRST_FRAME_INSTRUCTIONS,
            },
            dropped_primitives: 1,
            wait_us: 1_000_000.0,
            present_mode: "Mailbox",
            ..FrameTimings::default()
        };
        let mut devtools = DevTools::new();
        devtools.name_of_gpu = LONG_NAME_OF_GPU.to_owned();
        devtools.driver_info = LONG_DRIVER_INFO.to_owned();
        devtools.timings = FrameTimings {
            frame_us: 1_000_000.0,
            ..timings
        };
        let started = Instant::now();
        devtools.add_frame(started);
        devtools.add_frame(started + Duration::from_millis(1));
        devtools.timings = timings;
        let windows = [[700, 600], [1280, 1000]].map(|[w, h]| ClipRect::from_viewport(0, 0, w, h));
        let sizes = [DEVTOOLS_MIN_SIZE, [u16::MAX; 2]];
        let cases = DEVTOOLS_TABS.into_iter().flat_map(|devtools_tab| {
            windows
                .into_iter()
                .flat_map(move |window| sizes.map(|size| (devtools_tab, window, size)))
        });
        for (devtools_tab, window, size) in cases {
            devtools.tab = devtools_tab;
            devtools.size = size;
            let shown = devtools.calculate_shown_size(window, DEFAULT_SCALE_PERMILLE);
            let mut solver = LayoutSolver::new();
            let mut ui = solver.begin_host_frame(0);
            let layer = Style::new().col().expand_w().expand_h().pad(BODY_PADDING);
            ui.container(layer, |ui| {
                let metrics = &mut HostFonts::new().metrics;
                write_devtools(
                    ui,
                    &devtools,
                    &tab,
                    inspected,
                    shown,
                    0,
                    DEFAULT_ZOOM_PCT,
                    metrics,
                    DEFAULT_SCALE_PERMILLE,
                );
            });
            solver.solve(window, &rest, -1, -1, 0, None, None, &mut HostFonts::new(), &mut []);
            let [panel, tabs] = find_panel_and_tabs(&solver);
            let padding = i32::from(DEVTOOLS_PADDING);
            assert!(tabs.w + 2 * padding <= panel.w);
            assert_eq!(
                [panel.w, panel.h],
                shown.map(i32::from),
                "{} for {} left the size {:?} at window {}",
                devtools_tab.label(),
                tab.active_view().format_address(),
                shown,
                window.width()
            );
            let rows = find_index(&solver, DEVTOOLS_PANEL) + 1..find_index(&solver, DEVTOOLS_LEFT_EDGE);
            for index in rows.filter(|&index| !is_in_top_layer(&solver, index)) {
                let rect = solver.node_rect(index);
                assert!(
                    rect.x >= panel.x + padding
                        && rect.y >= panel.y + padding
                        && rect.x + rect.w <= panel.x + panel.w - padding
                        && rect.y + rect.h <= panel.y + panel.h - padding,
                    "node {index} of {} for {} at x {} y {} w {} h {} leaves the panel at x {} y {} w {} h {}",
                    devtools_tab.label(),
                    tab.active_view().format_address(),
                    rect.x,
                    rect.y,
                    rect.w,
                    rect.h,
                    panel.x,
                    panel.y,
                    panel.w,
                    panel.h
                );
            }
        }
    }

    // A tooltip is a top layer that sits outside the panel where its trigger leaves room
    fn is_in_top_layer(solver: &LayoutSolver, index: usize) -> bool {
        let elements = solver.elements();
        let mut index = index;
        while index > 0 {
            let placement = (elements[index].layout_flags & PLACEMENT_MASK) >> PLACEMENT_SHIFT;
            if matches!(placement, PLACEMENT_TOP_LAYER | PLACEMENT_TOP_LAYER_HOVER) {
                return true;
            }
            index = elements[index].parent_index as usize;
        }
        false
    }

    fn find_index(solver: &LayoutSolver, id: u64) -> usize {
        (solver.elements().iter())
            .position(|element| element.id == id)
            .expect("the panel writes the element")
    }

    fn find_panel_and_tabs(solver: &LayoutSolver) -> [NodeRect; 2] {
        let tabs = solver.elements()[find_index(solver, PERFORMANCE_TAB)].parent_index as usize;
        [find_index(solver, DEVTOOLS_PANEL), tabs].map(|index| solver.node_rect(index))
    }

    // The bottom of the lowest row of the panel, the strips of its edges left out
    fn find_rows_bottom(solver: &LayoutSolver) -> i32 {
        let rows = find_index(solver, DEVTOOLS_PANEL) + 1..find_index(solver, DEVTOOLS_LEFT_EDGE);
        rows.map(|index| solver.node_rect(index))
            .map(|rect| rect.y + rect.h)
            .max()
            .expect("the panel shows its rows")
    }

    fn find_pitch(scale_permille: u16) -> i32 {
        let line_h = find_line_height(&mut HostFonts::new().metrics, scale_permille);
        line_h + to_device_px(DEVTOOLS_ROW_GAP.into(), scale_permille) as i32
    }

    fn solve_devtools(devtools: &DevTools, tab: &Tab, inspected: Option<InspectedElement>) -> LayoutSolver {
        solve_devtools_at(devtools, tab, inspected, DEFAULT_SCALE_PERMILLE)
    }

    fn solve_devtools_at(
        devtools: &DevTools,
        tab: &Tab,
        inspected: Option<InspectedElement>,
        scale_permille: u16,
    ) -> LayoutSolver {
        let window = ClipRect::from_viewport(0, 0, 1280, 800);
        let size = devtools.calculate_shown_size(window, scale_permille);
        let mut solver = LayoutSolver::new();
        solver.set_scale(scale_permille);
        let mut ui = solver.begin_host_frame(0);
        let layer = Style::new().col().expand_w().expand_h().pad(BODY_PADDING);
        ui.container(layer, |ui| {
            let metrics = &mut HostFonts::new().metrics;
            write_devtools(
                ui,
                devtools,
                tab,
                inspected,
                size,
                0,
                DEFAULT_ZOOM_PCT,
                metrics,
                scale_permille,
            );
        });
        solver.solve(
            window,
            &ScrollStates::default(),
            -1,
            -1,
            0,
            None,
            None,
            &mut HostFonts::new(),
            &mut [],
        );
        solver
    }

    // Catches a row budget of the Console that runs past the bottom of the panel with lines of one row each, which take a
    // gap of the column per row, one that keeps the rows of the least height in a taller panel, and one counted on logical
    // rows that leaves an empty band under the lines at 125 and 150 %
    #[test]
    fn a_console_of_one_row_lines_fills_the_height_of_the_panel_without_passing_it() {
        let image = counted_loop_image(1);
        let created = create_test_instance(&image, None, 0.0);
        let address = GuestAddress::file(PathBuf::from("guests/hello.nak"));
        let mut view = View::new(address, image, created, None, KeyStatus::File);
        for index in 0..CONSOLE_LINES {
            view.console_mut()
                .push_app(LineKind::Info, format!("line {index}").as_bytes());
        }
        let tab = Tab::new(0, view);
        let mut devtools = DevTools::new();
        devtools.tab = DevToolsTab::Console;
        for scale_permille in [DEFAULT_SCALE_PERMILLE, 1250, 1500] {
            let pitch = find_pitch(scale_permille);
            for height in [DEVTOOLS_MIN_SIZE[1], 600, 620] {
                devtools.size = [DEVTOOLS_MIN_SIZE[0], height];
                let solver = solve_devtools_at(&devtools, &tab, None, scale_permille);
                let [panel, _] = find_panel_and_tabs(&solver);
                let bottom = find_rows_bottom(&solver);
                let floor = panel.y + panel.h - to_device_px(DEVTOOLS_PADDING.into(), scale_permille) as i32;
                assert!(bottom <= floor, "{scale_permille} {height} {bottom} {panel:?}");
                assert!(bottom > floor - pitch, "{scale_permille} {height} {bottom} {panel:?}");
            }
        }
    }

    // Catches a table of requests that keeps its ten rows of the least height in a taller panel
    #[test]
    fn a_taller_panel_shows_a_request_more_for_each_row_it_gains() {
        let image = counted_loop_image(1);
        let created = create_test_instance(&image, None, 0.0);
        let address = GuestAddress::file(PathBuf::from("guests/hello.nak"));
        let mut view = View::new(address, image, created, None, KeyStatus::File);
        view.fill_test_request_log();
        let tab = Tab::new(0, view);
        let mut devtools = DevTools::new();
        devtools.tab = DevToolsTab::Network;
        let pitch = find_pitch(DEFAULT_SCALE_PERMILLE) as u16;
        let shown = [0, 5].map(|rows| {
            devtools.size = [DEVTOOLS_MIN_SIZE[0], DEVTOOLS_MIN_SIZE[1] + rows * pitch];
            let solver = solve_devtools(&devtools, &tab, None);
            let keys = ["QUERY", "ACTION", "STREAM", "PICTURE"];
            (0..solver.elements().len())
                .filter(|&index| keys.contains(&solver.element_text(index)))
                .count()
        });
        assert_eq!(shown, [REQUESTS_AT_MIN_HEIGHT, REQUESTS_AT_MIN_HEIGHT + 5]);
    }

    #[test]
    fn the_size_and_time_columns_of_a_request_hold_their_place_while_a_stream_grows() {
        let columns = [(999, "999 B"), (76_949, "75.1 KB")].map(|(bytes, size)| {
            let image = counted_loop_image(1);
            let created = create_test_instance(&image, None, 0.0);
            let address = GuestAddress::file(PathBuf::from("guests/hello.nak"));
            let mut view = View::new(address, image, created, None, KeyStatus::File);
            view.push_test_stream(bytes);
            let tab = Tab::new(0, view);
            let mut devtools = DevTools::new();
            devtools.tab = DevToolsTab::Network;
            let solver = solve_devtools(&devtools, &tab, None);
            let size_index = (0..solver.count_solved_nodes())
                .find(|&index| solver.element_text(index) == size)
                .unwrap_or_else(|| panic!("the request row shows {size}"));
            let size_box = solver.elements()[size_index].parent_index as usize;
            let [size_cell, size_text, time_cell] =
                [size_box, size_index, size_index + 1].map(|index| solver.node_rect(index));
            assert_eq!(
                size_text.x + size_text.w,
                size_cell.x + size_cell.w,
                "{size} ends at its column"
            );
            [size_cell.x, size_cell.w, time_cell.x, time_cell.w]
        });
        assert_eq!(columns[0], columns[1]);
    }

    // Catches a title row that names the active pane on the Elements tab, where the rows read the pane under the pointer,
    // a pane other than the active one on the other tabs, and an empty title that drops the tabs by its line
    #[test]
    fn the_title_row_names_the_app_of_the_pane_each_tab_reads() {
        let image = counted_loop_image(1);
        let created = create_test_instance(&image, None, 0.0);
        let address = GuestAddress::file(PathBuf::from("guests/hello.nak"));
        let mut tab = Tab::new(0, View::new(address, image, created, None, KeyStatus::File));
        tab.add_view();
        let page = &mut tab.views[1];
        page.render(FrameContext::default(), &mut FrameTimings::default());
        let page_rect = ClipRect::from_viewport(0, 0, 600, 400);
        page.solve(page_rect, -1, -1, &mut HostFonts::new(), &mut []);
        tab.active_view = 0;
        let [active, pointed] = [0, 1].map(|index| tab.views[index].format_title().into_owned());
        assert_ne!(active, pointed);
        let inspected = Some(InspectedElement {
            serial: 0,
            view_index: 1,
            element_index: 0,
        });
        let mut devtools = DevTools::new();
        let mut tab_rows = Vec::new();
        for devtools_tab in DEVTOOLS_TABS {
            devtools.tab = devtools_tab;
            let solver = solve_devtools(&devtools, &tab, inspected);
            let [expected, other] = if devtools_tab == DevToolsTab::Elements {
                [&pointed, &active]
            } else {
                [&active, &pointed]
            };
            let panel = find_index(&solver, DEVTOOLS_PANEL) as u32;
            let is_title = |title: &str| {
                (0..solver.elements().len())
                    .any(|index| solver.elements()[index].parent_index == panel && solver.element_text(index) == title)
            };
            assert!(is_title(expected) && !is_title(other), "{}", devtools_tab.label());
            tab_rows.push(find_panel_and_tabs(&solver)[1]);
        }
        devtools.tab = DevToolsTab::Elements;
        let unpointed = solve_devtools(&devtools, &tab, None);
        tab_rows.push(find_panel_and_tabs(&unpointed)[1]);
        assert!(tab_rows.windows(2).all(|pair| pair[0] == pair[1]), "{tab_rows:?}");
    }

    // Catches a stripe of the Console that moves to the next message when a new line pushes the oldest out of a full log
    // or a repeat raises a count, and two messages in a row with one background
    #[test]
    fn each_message_of_the_console_keeps_its_stripe_while_newer_lines_push_it_up() {
        let image = counted_loop_image(1);
        let created = create_test_instance(&image, None, 0.0);
        let address = GuestAddress::file(PathBuf::from("guests/hello.nak"));
        let mut tab = Tab::new(0, View::new(address, image, created, None, KeyStatus::File));
        for index in 0..CONSOLE_LINES {
            let line = format!("line {index}");
            tab.views[0].console_mut().push_app(LineKind::Info, line.as_bytes());
        }
        let mut devtools = DevTools::new();
        devtools.tab = DevToolsTab::Console;
        let read_stripes = |tab: &Tab| {
            let solver = solve_devtools(&devtools, tab, None);
            (0..solver.elements().len())
                .filter(|&index| solver.element_text(index).starts_with("line "))
                .map(|index| {
                    let row = solver.elements()[index].parent_index as usize;
                    (solver.element_text(index).to_owned(), solver.elements()[row].bg_color)
                })
                .collect::<Vec<_>>()
        };
        let before = read_stripes(&tab);
        assert!(before.windows(2).all(|pair| pair[0].1 != pair[1].1), "{before:?}");
        let newest = format!("line {CONSOLE_LINES}");
        for _ in 0..2 {
            tab.views[0].console_mut().push_app(LineKind::Info, newest.as_bytes());
            let after = read_stripes(&tab);
            for (text, stripe) in &after {
                if let Some((_, kept)) = before.iter().find(|(old, _)| old == text) {
                    assert_eq!(stripe, kept, "{text}");
                }
            }
            assert!(after.windows(2).all(|pair| pair[0].1 != pair[1].1), "{after:?}");
        }
    }

    // Catches a flag of the element that the inspector leaves out of its flags row, and a sticky placement named by a
    // single bit, which names `STICKY_XY` as two placements.
    #[test]
    fn the_flags_row_names_both_scrolls_the_stick_to_the_bottom_a_hidden_scrollbar_and_each_sticky() {
        let scrolls = LAYOUT_SCROLL_Y | LAYOUT_SCROLL_X;
        let flags = format_layout_flags(scrolls | LAYOUT_STICK_TO_BOTTOM | LAYOUT_HIDE_SCROLLBAR);
        assert_eq!(flags, "SCROLL_Y SCROLL_X STICK_TO_BOTTOM HIDE_SCROLLBAR");
        let placements = [PLACEMENT_STICKY_Y, PLACEMENT_STICKY_X, PLACEMENT_STICKY_XY];
        let names = placements.map(|placement| format_layout_flags(placement << PLACEMENT_SHIFT));
        assert_eq!(names, ["STICKY_Y", "STICKY_X", "STICKY_XY"]);
    }
}
