#![forbid(unsafe_code)]

use std::borrow::Cow;

use super::shortcuts::{ShellAction, find_shortcut_label};
use super::tab::{MAX_VIEWS, OpenError, Tab};
use super::{AddressPreview, BAR_HEIGHT, BODY_PADDING, ShellPopover, ViewportSize, is_bar_always_shown};
use crate::glyphs::{KEYBOARD_ICON_TEXT, TextMetrics, UPDATE_ICON_TEXT};
use crate::layout::{ClipRect, LayoutSolver, measure_text_width};
use crate::net::RemoteAddress;
use crate::pages::{pick_key_colors, write_key, write_key_dots};
use crate::pins::{KeyStatus, PublisherKey, SameKey};
use crate::renderer::CLEAR_RGBA;
use crate::scale::{to_device_font_size, to_device_px, to_device_size, to_logical_offset, to_logical_size};
use crate::text_edit::TextEdit;
use crate::view::{BarReveal, View};
use nak_abi::element::{DISABLED_ID, FONT_BOLD, FONT_ITALIC, FONT_MONO, FONT_PX_MASK};
use nak_abi::icon;
use nak_ui::{
    BADGE_FONT_SIZE, BADGE_PADDING_X, BUTTON_HEIGHT, ButtonState, CLOSABLE_TAB_MIN_WIDTH, ICON_FONT_SIZE,
    INACTIVE_TAB_MIN_WIDTH, Style, TONE_FILL_ALPHA, Tone, Ui, Variant, blend_opaque, icon_text, id, item_id,
    with_alpha,
};

pub(super) const BAR_PADDING_X: u16 = 4;
pub(super) const TAB_ID_NAME: &str = "tab";
pub(super) const TAB_CLOSE_ID_NAME: &str = "tab_close";
pub(super) const RELOAD_VIEW_ID_NAME: &str = "reload_view";
pub(super) const ADDRESS_ID_NAME: &str = "address";
pub(super) const BAR_BACK_ID_NAME: &str = "bar_back";
pub(super) const BAR_FORWARD_ID_NAME: &str = "bar_forward";
pub(super) const BAR_RELOAD_ID_NAME: &str = "bar_reload";
pub(super) const RETRY_LOAD_ID_NAME: &str = "retry_load";
pub(super) const BANNER_UPDATES_ID_NAME: &str = "banner_updates";
pub(super) const SEARCH_ID_NAME: &str = "search";
pub(super) const DISMISS_LOAD_ID_NAME: &str = "dismiss_load";
pub(super) const VIEW_CLOSE_ID_NAME: &str = "view_close";
pub(super) const RESUME_ID_NAME: &str = "resume";
pub(super) const ZOOM_RESET_ID_NAME: &str = "zoom_reset";
pub(super) const KEY_ID_NAME: &str = "key";
pub(super) const COPY_KEY: u64 = id("copy_key");
pub(super) const KEY_PANEL: u64 = id("key_panel");
pub(super) const MENU: u64 = id("menu");
pub(super) const OPEN_LICENSES: u64 = id("open_licenses");
pub(super) const OPEN_SETTINGS: u64 = id("open_settings");
pub(super) const OPEN_SHORTCUTS: u64 = id("open_shortcuts");
pub(super) const OPEN_UPDATES: u64 = id("open_updates");
pub(super) const OPEN_SEARCH_SETTINGS: u64 = id("open_search_settings");
pub(super) const MENU_DEVTOOLS: u64 = id("menu_devtools");
pub(super) const NEW_TAB: u64 = id("new_tab");
pub(super) const NEW_TAB_BESIDE: u64 = id("new_tab_beside");
pub(super) const CONTEXT_MENU_PANEL: u64 = id("context_menu_panel");
pub(super) const ITEM_UNDO: u64 = id("item_undo");
pub(super) const ITEM_REDO: u64 = id("item_redo");
pub(super) const ITEM_CUT: u64 = id("item_cut");
pub(super) const ITEM_COPY: u64 = id("item_copy");
pub(super) const ITEM_PASTE: u64 = id("item_paste");
pub(super) const ITEM_PASTE_AND_GO: u64 = id("item_paste_and_go");
pub(super) const ITEM_SELECT_ALL: u64 = id("item_select_all");
pub(super) const ITEM_OPEN_LINK_TAB: u64 = id("item_open_link_tab");
pub(super) const ITEM_OPEN_LINK_VIEW: u64 = id("item_open_link_view");
pub(super) const ITEM_COPY_LINK: u64 = id("item_copy_link");
pub(super) const ITEM_BACK: u64 = id("item_back");
pub(super) const ITEM_FORWARD: u64 = id("item_forward");
pub(super) const ITEM_RELOAD: u64 = id("item_reload");
pub(super) const ITEM_ORIGIN_KEY: u64 = id("item_origin_key");
pub(super) const ITEM_APP_COLORS: u64 = id("item_app_colors");
pub(super) const ITEM_NEW_TAB: u64 = id("item_new_tab");
pub(super) const ITEM_RELOAD_TAB: u64 = id("item_reload_tab");
pub(super) const ITEM_CLOSE_TAB: u64 = id("item_close_tab");
pub(super) const ITEM_CLOSE_OTHERS: u64 = id("item_close_others");
pub(super) const ITEM_CLOSE_LEFT: u64 = id("item_close_left");
pub(super) const ITEM_CLOSE_RIGHT: u64 = id("item_close_right");
pub(super) const MENU_LINE: MenuEntry = MenuEntry::new(0, "", true);
pub(super) const NEW_VIEW: u64 = id("new_view");
pub(super) const SPLIT: u64 = id("split");
pub(super) const DEVTOOLS: u64 = id("devtools");
pub(super) const DIVIDER_X: u64 = id("divider_x");
pub(super) const DIVIDER_Y: u64 = id("divider_y");
pub(super) const DIVIDER_X2: u64 = id("divider_x2");
pub(super) const DIVIDER_CROSS: u64 = id("divider_cross");
// @INVARIANT The order follows the divider slots of the Tab, so the index of a band id here is its slot
pub(super) const DIVIDERS: [u64; 4] = [DIVIDER_X, DIVIDER_Y, DIVIDER_X2, DIVIDER_CROSS];
pub(super) const DISMISS_OPEN_ERROR: u64 = id("dismiss_open_error");
pub(super) const CORNER_BOX_FONT_PX: u16 = 14;
pub(super) const CORNER_BOX_PADDING_X: u16 = 6;
pub(super) const CORNER_BOX_PADDING_Y: u16 = 4;
// The window bar and the View bars take the pointer by `.takes_pointer()` and the menu by its kind as a top layer, which keeps
// hover and clicks away from the View underneath. These three ids are the nonzero ids the shell hit test reads over them, and
// the code does not compare them. A banner carries the id the UI builder gives every banner
pub(super) const VIEW_BAR: u64 = id("view_bar");
pub(super) const BAR: u64 = id("bar");
const MENU_PANEL: u64 = id("menu_panel");
const KEY_PANEL_MAX_WIDTH: u16 = 332;
const KEY_PANEL_GAP: u16 = 10;
const KEY_TARGET_GAP: u16 = 6;
const BAR_PADDING_Y: u16 = (BAR_HEIGHT - BUTTON_HEIGHT) / 2;
const BAR_GAP: u16 = 4;
const TAB_ROW_BUTTONS: u32 = 5;
const TAB_ROW_GAPS: u32 = 6;
const TAB_MAX_WIDTH: u32 = 220;
const BANNER_GAP: u16 = 8;
const DIVIDER_BAND_PX: u16 = 8;
const DIVIDER_LINE_PX: u16 = 2;
const MENU_FONT_PX: u16 = 14;
const MENU_ICON_GAP: u16 = 10;
const WARNING_DOT_PX: u16 = 8;
const BAR_DOT_INSET: u16 = 4;
const AUTOSCROLL_RING_PX: u16 = 22;
const AUTOSCROLL_DOT_PX: u16 = 4;
const CUT_TOOLTIP_PADDING_X: u16 = 6;
const CUT_TOOLTIP_PADDING_Y: u16 = 4;
const CUT_TOOLTIP_RADIUS: u16 = 6;
const CUT_TOOLTIP_BORDER_ALPHA: u8 = 0x55;
// A host of 253 bytes would push the other buttons of a banner out of a narrow pane
const SEARCH_BUTTON_MAX_WIDTH: u16 = 320;
const CAPTURE_HINT: &str = "Hold Esc to release the mouse";
pub(super) const CAPTURE_PILL: u64 = id("capture_pill");
pub(super) const SPINNER_DOTS: usize = 8;
pub(super) const SPINNER_ID_NAME: &str = "spinner";
pub(super) const LOADING_PILL: u64 = id("loading_pill");
const SPINNER_SIZE: u16 = 18;
const SPINNER_DOT_SIZE: u16 = 4;
const SPINNER_PILL_PADDING: u16 = 6;
// The places of the dots on a ring of `SPINNER_SIZE`, clockwise from the top
const SPINNER_DOT_OFFSETS: [[i32; 2]; SPINNER_DOTS] =
    [[7, 0], [12, 2], [14, 7], [12, 12], [7, 14], [2, 12], [0, 7], [2, 2]];
// The alpha of a dot by the steps it trails the brightest one
const SPINNER_DOT_ALPHAS: [u8; SPINNER_DOTS] = [0xFF, 0xC0, 0x90, 0x68, 0x48, 0x34, 0x28, 0x28];
const TAB_TITLE_SEPARATOR: &str = " | ";
const BAR_STYLE: Style = Style::new()
    .row()
    .center_cross()
    .expand_w()
    .h(BAR_HEIGHT)
    .pad_xy(BAR_PADDING_X, BAR_PADDING_Y)
    .gap(BAR_GAP);

/// An item of a menu of nak opened by a right press, with the id `DISABLED_ID` where it does not apply and the keys of its
/// shortcut, empty for none. The id 0 draws a line between groups.
#[derive(Clone, Copy)]
pub(super) struct MenuEntry {
    pub(super) id: u64,
    pub(super) label: &'static str,
    pub(super) shortcut: &'static str,
}

impl MenuEntry {
    pub(super) const fn new(id: u64, label: &'static str, applies: bool) -> Self {
        Self {
            id: if applies { id } else { DISABLED_ID },
            label,
            shortcut: "",
        }
    }
}

/// The whole text of a cut text of a View, the box inside its padding in device pixels cut to the View and placed from its
/// top left corner, its font in device pixels and whether it wraps, which the shell writes in place over it.
#[rustfmt::skip]
pub(super) struct CutTip {
    pub(super) inner      : ClipRect,
    pub(super) font_size  : u16,
    pub(super) wraps      : bool,
    pub(super) text_color : u32,
    pub(super) bg         : Option<u32>,
    pub(super) border     : Option<u32>,
    pub(super) text       : String,
}

/// The tooltips of the bars of a shell frame, the anchor of each and the id of the one the shell shows. The shell builds its
/// frame for every frame of the window, so it writes the tooltip it shows alone and names the anchors to the solver.
pub(super) struct BarTips {
    pub(super) shown_id: Option<u64>,
    pub(super) anchors: Vec<BarTip>,
}

/// The anchor of a tooltip of a bar, its index in the frame and the id that names the tooltip, the id of the button also
/// while the button is disabled.
#[derive(Copy, Clone)]
pub(super) struct BarTip {
    pub(super) index: u32,
    pub(super) id: u64,
}

pub(super) fn write_window_bar(
    ui: &mut Ui<&mut LayoutSolver>,
    metrics: &mut TextMetrics,
    tabs: &[Tab],
    active: usize,
    window_w: u32,
    has_capture: bool,
    has_settings_warning: bool,
    has_update_dot: bool,
    menu_visible: bool,
    tab_menu: Option<(u32, &[MenuEntry])>,
    shows_tab_dots: bool,
    tooltips: &mut BarTips,
    scale_permille: u16,
) {
    let capture_hint_w = has_capture.then(|| {
        let font_size = to_device_font_size(BADGE_FONT_SIZE, scale_permille);
        let device_w = measure_text_width(metrics, CAPTURE_HINT, font_size);
        to_logical_offset(device_w.into(), scale_permille) as u32 + 2 * u32::from(BADGE_PADDING_X)
    });
    let logical_w = to_logical_size(window_w.into(), scale_permille) as u32;
    let strip = calculate_tab_strip(logical_w, tabs.len(), active, capture_hint_w);
    let theme = ui.sink_mut(()).theme();
    let bar = BAR_STYLE.bg(theme.bar).id(BAR).takes_pointer();
    ui.container(bar, |ui| {
        ui.container(Style::new(), |ui| {
            let anchor = ui.element_count();
            ui.icon_button(MENU, icon::MENU, Variant::Ghost);
            write_tooltip(ui, tooltips, anchor, MENU, || "Menu".into());
            if menu_visible {
                write_menu(ui, has_settings_warning, has_update_dot);
            }
            if has_settings_warning || has_update_dot {
                write_warning_dot(ui, Style::new().overlay().anchor_right().pad(BAR_DOT_INSET));
            }
        });
        let strip_style = Style::new().row().w(strip.width).h(BUTTON_HEIGHT).gap(BAR_GAP);
        ui.container(strip_style, |ui| {
            for (index, tab) in tabs.iter().enumerate() {
                let width = strip.tab_width(index);
                let is_active = index == active;
                let dot_colors = (tab.active_view().shown_key())
                    .filter(|_| shows_tab_dots)
                    .map(|key| pick_key_colors(&key.genesis));
                let title = format_tab_title(tab);
                let tab_id = item_id(TAB_ID_NAME, tab.serial);
                let anchor = ui.element_count();
                ui.tab(
                    tab_id,
                    item_id(TAB_CLOSE_ID_NAME, tab.serial),
                    &title,
                    width,
                    is_active.then_some(theme.active_tab),
                    dot_colors,
                );
                if let Some((_, items)) = tab_menu.filter(|&(serial, _)| serial == tab.serial) {
                    ui.dropdown(CONTEXT_MENU_PANEL, |ui| write_menu_entries(ui, items));
                }
                write_tooltip(ui, tooltips, anchor, tab_id, || format_tab_tooltip(tab));
            }
        });
        let anchor = ui.element_count();
        ui.icon_button(NEW_TAB, icon::PLUS, Variant::Ghost);
        write_tooltip(ui, tooltips, anchor, NEW_TAB, || "New tab".into());
        ui.spacer();
        if has_capture {
            ui.badge(CAPTURE_HINT, Tone::Info);
        }
        let view_count = tabs[active].views.len();
        let anchor = ui.element_count();
        ui.icon_button(
            if view_count < MAX_VIEWS { NEW_VIEW } else { DISABLED_ID },
            icon::NEW_VIEW,
            Variant::Ghost,
        );
        write_tooltip(ui, tooltips, anchor, NEW_VIEW, || {
            format_action_tooltip("New view", ShellAction::NewView)
        });
        let has_layouts = (2..MAX_VIEWS).contains(&view_count);
        let anchor = ui.element_count();
        ui.icon_button(
            if has_layouts { SPLIT } else { DISABLED_ID },
            icon::SPLIT,
            Variant::Ghost,
        );
        write_tooltip(ui, tooltips, anchor, SPLIT, || {
            format_action_tooltip("Next split", ShellAction::Split)
        });
        let anchor = ui.element_count();
        ui.icon_button(DEVTOOLS, icon::DEVTOOLS, Variant::Ghost);
        write_tooltip(ui, tooltips, anchor, DEVTOOLS, || {
            format_action_tooltip("DevTools", ShellAction::DevTools)
        });
    });
}

pub(super) fn write_context_menu(ui: &mut Ui<&mut LayoutSolver>, items: &[MenuEntry]) {
    ui.context_menu(CONTEXT_MENU_PANEL, |ui| write_menu_entries(ui, items));
}

pub(super) fn write_cells(
    ui: &mut Ui<&mut LayoutSolver>,
    tab: &Tab,
    rects: &[ClipRect; 4],
    edited: Option<&str>,
    revealed_view: Option<usize>,
    always_shows_address_bar: bool,
    has_search_engine: bool,
    is_app_mode: bool,
    spinner_steps: &[Option<usize>; 4],
    key_popover: Option<(&ShellPopover, usize)>,
    tooltips: &mut BarTips,
) {
    ui.element(Style::new().expand_w().expand_h());
    for (index, &rect) in rects.iter().enumerate().take(tab.views.len()) {
        let edited = edited.filter(|_| index == tab.active_view);
        let is_revealed = revealed_view == Some(index);
        let popover = key_popover
            .filter(|&(_, view_index)| view_index == index)
            .map(|(popover, _)| popover);
        write_cell(
            ui,
            tab,
            index,
            rect,
            edited,
            is_revealed,
            always_shows_address_bar,
            has_search_engine,
            is_app_mode,
            spinner_steps[index],
            popover,
            tooltips,
        );
    }
}

pub(super) fn write_capture_pill(ui: &mut Ui<&mut LayoutSolver>) {
    let place = Style::new()
        .overlay()
        .row()
        .expand_w()
        .center_main()
        .pad_top(BAR_PADDING_Y);
    ui.container(place, |ui| {
        let fill = blend_opaque(ui.palette.bg, ui.palette.tone_color(Tone::Info), TONE_FILL_ALPHA);
        let pill = ui.style_badge(Tone::Info).bg(fill).id(CAPTURE_PILL);
        ui.text(pill, CAPTURE_HINT);
    });
}

/// The spinner of a load that runs in a window in app mode, at the top of the View on an opaque round pill.
pub(super) fn write_loading_pill(ui: &mut Ui<&mut LayoutSolver>, step: usize) {
    let place = Style::new()
        .overlay()
        .row()
        .expand_w()
        .center_main()
        .pad_top(BAR_PADDING_Y);
    let palette = ui.palette;
    let pill = Style::new()
        .pad(SPINNER_PILL_PADDING)
        .radius(SPINNER_SIZE / 2 + SPINNER_PILL_PADDING)
        .bg(palette.bg)
        .border(palette.border, 1);
    ui.container(place, |ui| {
        ui.container(pill, |ui| write_spinner(ui, LOADING_PILL, step))
    });
}

pub(super) fn format_same_key(same_key: &SameKey) -> [Option<String>; 2] {
    let hosts = same_key.first_host.as_ref().map(|first| match same_key.more_hosts {
        0 => format!("Also saved for {first}"),
        1 => format!("Also saved for {first} and 1 more host"),
        more => format!("Also saved for {first} and {more} more hosts"),
    });
    let apps = match same_key.other_apps {
        0 => None,
        1 => Some("Also signed 1 other app opened on this computer".to_owned()),
        count => Some(format!("Also signed {count} other apps opened on this computer")),
    };
    [hosts, apps]
}

pub(super) fn write_dividers(
    ui: &mut Ui<&mut LayoutSolver>,
    lines: [Option<ClipRect>; 4],
    highlighted: u64,
    scale_permille: u16,
) {
    let palette = ui.palette;
    let band_px = to_device(DIVIDER_BAND_PX, scale_permille);
    let band_offset = i32::from(band_px / 2);
    for (divider, line) in DIVIDERS.into_iter().zip(lines) {
        let Some(line) = line else {
            continue;
        };
        let line_color = if highlighted == divider || highlighted == DIVIDER_CROSS {
            palette.accent
        } else {
            palette.border
        };
        let band = Style::new().overlay().center_main().id(divider).takes_pointer();
        if divider == DIVIDER_CROSS {
            let cross = band
                .offset(line.min_x - band_offset, line.min_y - band_offset)
                .w(band_px)
                .h(band_px);
            ui.device_px_container(cross, |_| {});
        } else if line.min_x == line.max_x {
            let band = band
                .row()
                .offset(line.min_x - band_offset, line.min_y)
                .w(band_px)
                .h(line.height());
            ui.device_px_container(band, |ui| {
                let line = Style::new().w(DIVIDER_LINE_PX).expand_h().bg(line_color);
                ui.element(line);
            });
        } else {
            let band = band
                .offset(line.min_x, line.min_y - band_offset)
                .w(line.width())
                .h(band_px);
            ui.device_px_container(band, |ui| {
                let line = Style::new().h(DIVIDER_LINE_PX).expand_w().bg(line_color);
                ui.element(line);
            });
        }
    }
}

pub(super) fn write_active_border(ui: &mut Ui<&mut LayoutSolver>, rect: ClipRect) {
    let border = Style::new().border(ui.palette.accent, 1);
    write_box_at(ui, rect, border);
}

pub(super) fn write_address_preview(ui: &mut Ui<&mut LayoutSolver>, preview: &AddressPreview, scale_permille: u16) {
    let color = if preview.is_refused {
        ui.palette.danger
    } else {
        ui.palette.text
    };
    write_corner_box(ui, preview.rect, &preview.text, color, scale_permille);
}

pub(super) fn write_viewport_size(ui: &mut Ui<&mut LayoutSolver>, size: &ViewportSize, scale_permille: u16) {
    let color = ui.palette.text;
    write_corner_box(ui, size.rect, &size.text, color, scale_permille);
}

// Writes the whole text of `tooltip` in place over its cut text, a panel in the top layer whose text starts where the
// cut text starts, and returns the index of its anchor, which the solver of the tooltip shows the tooltip of
pub(super) fn write_cut_tooltip(ui: &mut Ui<&mut LayoutSolver>, tooltip: &CutTip, scale_permille: u16) -> u32 {
    // @INVARIANT The tooltip belongs to the app, so its colors come from the app and the theme of nak gives it no color
    let bg = tooltip.bg.unwrap_or(u32::from_be_bytes(CLEAR_RGBA));
    let border_color = (tooltip.border).unwrap_or(with_alpha(tooltip.text_color, CUT_TOOLTIP_BORDER_ALPHA));
    let [pad_x, pad_y] = [CUT_TOOLTIP_PADDING_X, CUT_TOOLTIP_PADDING_Y].map(|px| to_device(px, scale_permille));
    let anchor = ClipRect::from_viewport(
        tooltip.inner.min_x - i32::from(pad_x),
        tooltip.inner.min_y - i32::from(pad_y),
        tooltip.inner.width().saturating_add(2 * pad_x).into(),
        tooltip.inner.height().saturating_add(2 * pad_y).into(),
    );
    let index = ui.element_count();
    let place = Style::new()
        .overlay()
        .offset(anchor.min_x, anchor.min_y)
        .w(anchor.width())
        .h(anchor.height());
    ui.device_px_container(place, |ui| {
        let border = to_device_size(1, scale_permille).min(u8::MAX.into()) as u8;
        let panel = Style::new()
            .hover_layer()
            .layer_inside()
            .no_select()
            .pad_xy(pad_x, pad_y)
            .radius(to_device(CUT_TOOLTIP_RADIUS, scale_permille))
            .font_size(tooltip.font_size & FONT_PX_MASK)
            .when((tooltip.font_size & FONT_BOLD) != 0, Style::bold)
            .when((tooltip.font_size & FONT_ITALIC) != 0, Style::italic)
            .when((tooltip.font_size & FONT_MONO) != 0, Style::mono)
            .bg(bg)
            .border(border_color, border)
            .text_color(tooltip.text_color)
            .wrap()
            .when(tooltip.wraps, Style::expand_w);
        ui.device_px_text(panel, &tooltip.text);
    });
    index
}

pub(super) fn write_autoscroll_ring(ui: &mut Ui<&mut LayoutSolver>, origin: [i16; 2], scale_permille: u16) {
    let color = ui.palette.text;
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
    let half_ring = i32::from(to_device(AUTOSCROLL_RING_PX, scale_permille)) / 2;
    let [x, y] = origin.map(|value| i32::from(value) - half_ring);
    let place = Style::new().overlay().row().offset(x, y);
    ui.device_px_container(place, |ui| {
        ui.container(ring, |ui| {
            ui.element(dot);
        });
    });
}

// The fill or the border lies on a child in logical pixels, so a border takes the width of the scale
pub(super) fn write_box_at(ui: &mut Ui<&mut LayoutSolver>, rect: ClipRect, style: Style) {
    if rect.is_empty() {
        return;
    }
    let place = Style::new()
        .overlay()
        .row()
        .offset(rect.min_x, rect.min_y)
        .w(rect.width())
        .h(rect.height());
    ui.device_px_container(place, |ui| {
        ui.element(style.expand_w().expand_h());
    });
}

#[rustfmt::skip]
struct TabStrip {
    width            : u16,
    base_tab_width   : u16,
    active_tab_width : u16,
    active           : usize,
    wider_tabs       : usize,
}

impl TabStrip {
    fn tab_width(&self, index: usize) -> u16 {
        if index == self.active {
            return self.active_tab_width;
        }
        let rank = index - usize::from(index > self.active);
        self.base_tab_width + u16::from(rank < self.wider_tabs)
    }
}

fn calculate_tab_strip(window_w: u32, tab_count: usize, active: usize, capture_hint_w: Option<u32>) -> TabStrip {
    let tab_count = tab_count as u32;
    let gap = u32::from(BAR_GAP);
    let fixed = 2 * u32::from(BAR_PADDING_X)
        + TAB_ROW_BUTTONS * u32::from(BUTTON_HEIGHT)
        + TAB_ROW_GAPS * gap
        + capture_hint_w.map_or(0, |width| width + gap);
    let space = window_w.saturating_sub(fixed);
    let tabs_space = space.saturating_sub((tab_count - 1) * gap);
    let focused_min = u32::from(CLOSABLE_TAB_MIN_WIDTH);
    let share = tabs_space / tab_count;
    let (base_tab_width, active_tab_width, wider_tabs) = if share >= focused_min || tab_count == 1 {
        let base = share.clamp(focused_min, TAB_MAX_WIDTH);
        let spare = if base == share && base < TAB_MAX_WIDTH {
            tabs_space % tab_count
        } else {
            0
        };
        let is_active_wider = (active as u32) < spare;
        (
            base,
            base + u32::from(is_active_wider),
            spare - u32::from(is_active_wider),
        )
    } else {
        let others = tab_count - 1;
        let rest = tabs_space.saturating_sub(focused_min);
        let others_share = rest / others;
        let base = others_share.max(u32::from(INACTIVE_TAB_MIN_WIDTH));
        let spare = if base == others_share { rest % others } else { 0 };
        (base, focused_min, spare)
    };
    let others = tab_count - 1;
    let width = (others * base_tab_width + active_tab_width + wider_tabs + others * gap)
        .min(space)
        .max(1);
    TabStrip {
        width: clamp_to_u16(width),
        base_tab_width: clamp_to_u16(base_tab_width),
        active_tab_width: clamp_to_u16(active_tab_width),
        active,
        wider_tabs: wider_tabs as usize,
    }
}

fn format_tab_title(tab: &Tab) -> Cow<'_, str> {
    if let [view] = tab.views.as_slice() {
        return view.format_title();
    }
    let titles: Vec<_> = tab.views.iter().map(View::format_title).collect();
    Cow::Owned(format!("({}) {}", titles.len(), titles.join(TAB_TITLE_SEPARATOR)))
}

// The title of each View of the tab on its line, a remote View with the state of its key
fn format_tab_tooltip(tab: &Tab) -> String {
    let lines: Vec<String> = (tab.views.iter())
        .map(|view| {
            let title = view.format_title();
            match view.publisher_key().and_then(PublisherKey::format_status) {
                Some(status) => format!("{title} ({status})"),
                None => title.into_owned(),
            }
        })
        .collect();
    lines.join("\n")
}

// Keeps the element `anchor` as the anchor of the tooltip `id`, and writes the tooltip with the text of `text` on the last
// element at the level while the shell shows it
fn write_tooltip(
    ui: &mut Ui<&mut LayoutSolver>,
    tooltips: &mut BarTips,
    anchor: u32,
    id: u64,
    text: impl FnOnce() -> String,
) {
    tooltips.anchors.push(BarTip { index: anchor, id });
    if tooltips.shown_id == Some(id) {
        ui.tooltip(&text());
    }
}

fn format_action_tooltip(action: &str, shortcut: ShellAction) -> String {
    match find_shortcut_label(shortcut) {
        Some(keys) => format!("{action} ({keys})"),
        None => action.to_owned(),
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
    has_search_engine: bool,
    is_app_mode: bool,
    spinner_step: Option<usize>,
    popover: Option<&ShellPopover>,
    tooltips: &mut BarTips,
) {
    let view = &tab.views[index];
    let banner = view.build_banner();
    let open_error = tab.open_error.as_ref().filter(|_| index == tab.active_view);
    let load_banner = view.load_banner();
    let search_offer = view.find_search_offer().filter(|_| has_search_engine && !is_app_mode);
    let has_banners = open_error.is_some() || banner.is_some() || load_banner.is_some();
    let shows_bar = !is_app_mode
        && (is_bar_always_shown(view, always_shows_address_bar)
            || edited.is_some()
            || is_revealed
            || has_banners
            || view.has_pending_load()
            || popover.is_some()
            || view.bar_reveal != BarReveal::None);
    let cell = Style::new()
        .overlay()
        .offset(rect.min_x, rect.min_y)
        .w(rect.width())
        .h(rect.height());
    ui.device_px_container(cell, |ui| {
        if shows_bar {
            let is_closable = tab.views.len() > 1;
            write_view_bar(ui, index, view, edited, is_closable, spinner_step, popover, tooltips);
        }
        if !has_banners {
            return;
        }
        let banners = Style::new().expand_w().pad(BODY_PADDING).gap(BANNER_GAP);
        ui.container(banners, |ui| {
            if let Some(error) = open_error {
                let tone = match error {
                    OpenError::SearchEngineUnset => Tone::Info,
                    OpenError::Refused(_) => Tone::Danger,
                };
                ui.banner(tone, error.text(), |ui| {
                    if *error == OpenError::SearchEngineUnset {
                        ui.button(OPEN_SEARCH_SETTINGS, "Settings", Variant::Secondary);
                    }
                    ui.icon_button(DISMISS_OPEN_ERROR, icon::CLOSE, Variant::Ghost);
                });
            }
            if let Some(failed) = load_banner {
                ui.banner(Tone::Danger, failed.format_text().as_str(), |ui| {
                    let retry = item_id(RETRY_LOAD_ID_NAME, index as u32);
                    ui.button(retry, "Retry", Variant::Secondary);
                    if failed.error.needs_newer_nak() && !is_app_mode {
                        write_updates_button(ui, index);
                    }
                    if let Some(text) = search_offer {
                        write_search_button(ui, index, text);
                    }
                    let dismiss = item_id(DISMISS_LOAD_ID_NAME, index as u32);
                    ui.button(dismiss, "Dismiss", Variant::Secondary);
                });
            }
            if let Some(banner) = &banner {
                ui.banner(banner.tone, &banner.text, |ui| {
                    let reload = item_id(RELOAD_VIEW_ID_NAME, index as u32);
                    ui.button(reload, "Reload", Variant::Secondary);
                    // One Updates button per View, since both banners would give it one id
                    if banner.offers_updates
                        && !is_app_mode
                        && !load_banner.is_some_and(|failed| failed.error.needs_newer_nak())
                    {
                        write_updates_button(ui, index);
                    }
                    if let Some(text) = search_offer.filter(|_| load_banner.is_none()) {
                        write_search_button(ui, index, text);
                    }
                    if banner.tone == Tone::Warning {
                        let resume = item_id(RESUME_ID_NAME, index as u32);
                        ui.button(resume, "Resume", Variant::Secondary);
                    }
                });
            }
        });
    });
}

// The ring of the dots of a spinner, whose brightest dot is the one at `step`
fn write_spinner(ui: &mut Ui<&mut LayoutSolver>, id: u64, step: usize) {
    let color = ui.palette.text;
    let ring = Style::new().w(SPINNER_SIZE).h(SPINNER_SIZE).no_select().id(id);
    ui.container(ring, |ui| {
        for (index, [x, y]) in SPINNER_DOT_OFFSETS.into_iter().enumerate() {
            let trail = (step + SPINNER_DOTS - index) % SPINNER_DOTS;
            let dot = Style::new()
                .overlay()
                .offset(x, y)
                .w(SPINNER_DOT_SIZE)
                .h(SPINNER_DOT_SIZE)
                .radius(SPINNER_DOT_SIZE / 2)
                .bg(with_alpha(color, SPINNER_DOT_ALPHAS[trail]));
            ui.element(dot);
        }
    });
}

fn write_updates_button(ui: &mut Ui<&mut LayoutSolver>, index: usize) {
    ui.button(
        item_id(BANNER_UPDATES_ID_NAME, index as u32),
        "Updates",
        Variant::Secondary,
    );
}

fn write_search_button(ui: &mut Ui<&mut LayoutSolver>, index: usize, text: &str) {
    let search = item_id(SEARCH_ID_NAME, index as u32);
    let style = (ui.style_button(search, Variant::Secondary))
        .max_w(SEARCH_BUTTON_MAX_WIDTH)
        .ellipsis();
    ui.text(style, format_args!("Search \"{text}\""));
}

fn write_view_bar(
    ui: &mut Ui<&mut LayoutSolver>,
    index: usize,
    view: &View,
    edited: Option<&str>,
    is_closable: bool,
    spinner_step: Option<usize>,
    popover: Option<&ShellPopover>,
    tooltips: &mut BarTips,
) {
    let theme = ui.sink_mut(()).theme();
    let bar = BAR_STYLE.bg(theme.bar).id(VIEW_BAR).takes_pointer();
    let address = view.format_address();
    ui.container(bar, |ui| {
        let steps = [
            (BAR_BACK_ID_NAME, -1, icon::ARROW_LEFT, "Back", ShellAction::Back),
            (
                BAR_FORWARD_ID_NAME,
                1,
                icon::ARROW_RIGHT,
                "Forward",
                ShellAction::Forward,
            ),
        ];
        for (name, delta, glyph, label, action) in steps {
            let tooltip = item_id(name, index as u32);
            let step = if view.can_step(delta) { tooltip } else { DISABLED_ID };
            let anchor = ui.element_count();
            ui.icon_button(step, glyph, Variant::Ghost);
            write_tooltip(ui, tooltips, anchor, tooltip, || format_action_tooltip(label, action));
        }
        let reload = item_id(BAR_RELOAD_ID_NAME, index as u32);
        let anchor = ui.element_count();
        ui.icon_button(reload, icon::RELOAD, Variant::Ghost);
        write_tooltip(ui, tooltips, anchor, reload, || {
            format_action_tooltip("Reload", ShellAction::Reload)
        });
        let field = ui.style_text_field(item_id(ADDRESS_ID_NAME, index as u32));
        let field = field.bg(theme.address_field);
        let field = if edited.is_some() {
            field.border(theme.palette.accent, 1)
        } else {
            field
        };
        let draft = view.address_draft.as_ref().map(TextEdit::text);
        ui.text_field_copy(field, edited.or(draft).unwrap_or(&address));
        if let Some(step) = spinner_step {
            write_spinner(ui, item_id(SPINNER_ID_NAME, index as u32), step);
        }
        if let Some(key) = view.shown_key() {
            let target = (ui.style_button(item_id(KEY_ID_NAME, index as u32), Variant::Ghost))
                .row()
                .center_cross()
                .gap(KEY_TARGET_GAP);
            ui.container(target, |ui| {
                write_key_dots(ui, &key.genesis);
                if let Some(status) = key.format_status() {
                    ui.badge(&status, key.pick_tone());
                }
            });
            if let Some(ShellPopover::Key {
                same_key, is_copied, ..
            }) = popover
            {
                let remote = view.remote();
                write_key_popover(ui, key, remote, same_key.as_ref(), *is_copied);
            }
        }
        if let Some(zoom_pct) = view.zoom_pct() {
            let reset = item_id(ZOOM_RESET_ID_NAME, index as u32);
            let anchor = ui.element_count();
            ui.button(reset, format_args!("{zoom_pct}%"), Variant::Ghost);
            write_tooltip(ui, tooltips, anchor, reset, || "Reset zoom".into());
        }
        if is_closable {
            let close = item_id(VIEW_CLOSE_ID_NAME, index as u32);
            let anchor = ui.element_count();
            ui.icon_button(close, icon::CLOSE, Variant::Ghost);
            write_tooltip(ui, tooltips, anchor, close, || {
                format_action_tooltip("Close view", ShellAction::CloseView)
            });
        }
    });
}

fn write_key_popover(
    ui: &mut Ui<&mut LayoutSolver>,
    key: &PublisherKey,
    remote: Option<&RemoteAddress>,
    same_key: Option<&SameKey>,
    is_copied: bool,
) {
    let text = Style::new().wrap();
    ui.popover(KEY_PANEL, |ui| {
        let column = Style::new().max_w(KEY_PANEL_MAX_WIDTH).gap(KEY_PANEL_GAP);
        ui.container(column, |ui| {
            write_key(ui, "Publisher key", &key.genesis);
            ui.text(text, format_key_sentence(key, remote).as_str());
            match key.rotations {
                0 => {}
                1 => ui.text(text, "This publisher rotated its signing key once."),
                rotations => ui.text(
                    text,
                    format!("This publisher rotated its signing key {rotations} times.").as_str(),
                ),
            }
            for line in same_key.map(format_same_key).into_iter().flatten().flatten() {
                ui.text(text, line.as_str());
            }
            let state = if is_copied {
                ButtonState::Success
            } else {
                ButtonState::Ready
            };
            ui.button_with_state(COPY_KEY, "Copy key", Variant::Secondary, state);
        });
    });
}

fn format_key_sentence(key: &PublisherKey, remote: Option<&RemoteAddress>) -> String {
    let host = remote.map(|remote| remote.format_host_with_port()).unwrap_or_default();
    match key.status {
        KeyStatus::Pinned => format!("{host} matched the key saved on an earlier visit."),
        KeyStatus::FirstVisit => {
            format!("This is the first visit to {host}. The key is saved and later visits must match it.")
        }
        KeyStatus::Verified => format!("The link included this key, and {host} matched it."),
        KeyStatus::Unsaved => "Keys of local addresses are not saved.".to_owned(),
        KeyStatus::File if key.rotations > 0 => "This file is signed by a later key of this publisher.".to_owned(),
        KeyStatus::File => "This file is signed with this key.".to_owned(),
        KeyStatus::Folder if key.rotations > 0 => {
            "This app of the folder is signed by a later key of this publisher.".to_owned()
        }
        KeyStatus::Folder => "This app of the folder is signed with this key.".to_owned(),
    }
}

fn write_menu(ui: &mut Ui<&mut LayoutSolver>, has_settings_warning: bool, has_update_dot: bool) {
    ui.dropdown(MENU_PANEL, |ui| {
        write_menu_item(
            ui,
            OPEN_SETTINGS,
            icon_text(icon::SETTINGS),
            "Settings",
            has_settings_warning,
        );
        write_menu_item(ui, OPEN_UPDATES, UPDATE_ICON_TEXT, "Updates", has_update_dot);
        write_menu_item(ui, OPEN_SHORTCUTS, KEYBOARD_ICON_TEXT, "Keyboard shortcuts", false);
        write_menu_item(ui, OPEN_LICENSES, icon_text(icon::LICENSES), "Licenses", false);
        write_menu_item(ui, MENU_DEVTOOLS, icon_text(icon::DEVTOOLS), "DevTools", false);
    });
}

fn write_menu_entries(ui: &mut Ui<&mut LayoutSolver>, items: &[MenuEntry]) {
    let palette = ui.palette;
    for item in items {
        if item.id == 0 {
            ui.separator();
        } else if item.shortcut.is_empty() {
            ui.menu_item(item.id, item.label);
        } else {
            let row = ui.style_menu_item(item.id).gap(MENU_ICON_GAP);
            ui.container(row, |ui| {
                ui.text(
                    Style::new().expand_w().font_size(MENU_FONT_PX).text_color(palette.text),
                    item.label,
                );
                ui.text(
                    Style::new().font_size(MENU_FONT_PX).text_color(palette.text_muted),
                    item.shortcut,
                );
            });
        }
    }
}

// An icon of the Host past `nak_abi::icon` has no `icon_text`, so the item takes the text of its icon
fn write_menu_item(ui: &mut Ui<&mut LayoutSolver>, id: u64, icon: &str, label: &str, has_warning: bool) {
    let color = ui.palette.text;
    let item = ui.style_menu_item(id).gap(MENU_ICON_GAP);
    ui.container(item, |ui| {
        let icon_style = Style::new().font_size(ICON_FONT_SIZE).text_color(color);
        ui.text(icon_style, icon);
        let label_style = Style::new().expand_w().font_size(MENU_FONT_PX).text_color(color);
        ui.text(label_style, label);
        if has_warning {
            write_warning_dot(ui, Style::new());
        }
    });
}

fn write_warning_dot(ui: &mut Ui<&mut LayoutSolver>, place: Style) {
    let dot = Style::new()
        .w(WARNING_DOT_PX)
        .h(WARNING_DOT_PX)
        .radius(WARNING_DOT_PX / 2)
        .bg(ui.palette.tone_color(Tone::Warning));
    ui.container(place, |ui| {
        ui.element(dot);
    });
}

// A box of text over a corner of a View on an opaque background with a border, so a guest cannot hide it by painting the
// corner. It does not take the pointer and stays out of the selection, and a text wider than the box is cut at its end
fn write_corner_box(ui: &mut Ui<&mut LayoutSolver>, rect: ClipRect, text: &str, color: u32, scale_permille: u16) {
    let palette = ui.palette;
    let [pad_x, pad_y] = [CORNER_BOX_PADDING_X, CORNER_BOX_PADDING_Y].map(|px| to_device(px, scale_permille));
    let border = to_device_size(1, scale_permille).min(u8::MAX.into()) as u8;
    let panel = Style::new()
        .no_select()
        .expand_w()
        .expand_h()
        .pad_xy(pad_x, pad_y)
        .font_size(to_device_font_size(CORNER_BOX_FONT_PX, scale_permille))
        .bg(palette.bg)
        .border(palette.border, border)
        .text_color(color)
        .ellipsis();
    let place = Style::new()
        .overlay()
        .row()
        .offset(rect.min_x, rect.min_y)
        .w(rect.width())
        .h(rect.height());
    ui.device_px_container(place, |ui| {
        ui.device_px_text(panel, text);
    });
}

fn clamp_to_u16(value: u32) -> u16 {
    u16::try_from(value).unwrap_or(u16::MAX)
}

fn to_device(px: u16, scale_permille: u16) -> u16 {
    clamp_to_u16(to_device_px(px.into(), scale_permille))
}
