#![forbid(unsafe_code)]

use std::borrow::Cow;

use super::tab::{MAX_VIEWS, Tab};
use super::{BAR_HEIGHT, BODY_PADDING, is_bar_always_shown};
use crate::glyphs::TextMetrics;
use crate::layout::{ClipRect, LayoutSolver, measure_text_width};
use crate::scale::{to_device_font_size, to_device_px, to_logical_offset, to_logical_size};
use crate::view::{BarReveal, Guest, View};
use nak_abi::{
    DISABLED_ID, ICON_CLOSE, ICON_DEVTOOLS, ICON_LICENSES, ICON_MENU, ICON_NEW_VIEW, ICON_PLUS,
    ICON_RELOAD, ICON_SETTINGS, ICON_SPLIT,
};
use nak_ui::{
    BADGE_FONT_SIZE, BADGE_PADDING_X, BUTTON_HEIGHT, ICON_FONT_SIZE, Style, TAB_FONT_SIZE,
    TAB_MIN_WIDTH, Theme, Tone, Ui, Variant, calculate_tab_label_width, icon_text, id, item_id,
    with_alpha,
};

pub(super) const BAR_PADDING_X: u16 = 4;
pub(super) const SCROLLBAR_BAND_PX: u16 = 14;
pub(super) const SCROLLBAR_THUMB_PX: u16 = 6;
pub(super) const SCROLLBAR_HOT_THUMB_PX: u16 = 10;
pub(super) const TAB_ID_NAME: &str = "tab";
pub(super) const TAB_CLOSE_ID_NAME: &str = "tab_close";
pub(super) const RELOAD_VIEW_ID_NAME: &str = "reload_view";
pub(super) const ADDRESS_ID_NAME: &str = "address";
pub(super) const BAR_RELOAD_ID_NAME: &str = "bar_reload";
pub(super) const VIEW_CLOSE_ID_NAME: &str = "view_close";
pub(super) const RESUME_ID_NAME: &str = "resume";
pub(super) const SCROLLBAR_ID_NAME: &str = "scrollbar";
pub(super) const MENU: u64 = id("menu");
pub(super) const OPEN_LICENSES: u64 = id("open_licenses");
pub(super) const OPEN_SETTINGS: u64 = id("open_settings");
pub(super) const MENU_DEVTOOLS: u64 = id("menu_devtools");
pub(super) const NEW_TAB: u64 = id("new_tab");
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
// These three ids give the shell hit test a nonzero id over the window bar, the View bars and the menu, which keeps hover and clicks away from the View underneath, and no code compares them. A banner carries the id the UI builder gives every banner
pub(super) const VIEW_BAR: u64 = id("view_bar");
const BAR: u64 = id("bar");
const MENU_PANEL: u64 = id("menu_panel");
const BAR_PADDING_Y: u16 = (BAR_HEIGHT - BUTTON_HEIGHT) / 2;
const BAR_GAP: u16 = 4;
const TAB_ROW_BUTTONS: u32 = 5;
const TAB_ROW_GAPS: u32 = 6;
const TAB_MAX_WIDTH: u32 = 220;
const BANNER_GAP: u16 = 8;
const DIVIDER_BAND_PX: u16 = 8;
const DIVIDER_LINE_PX: u16 = 2;
const SCROLLBAR_REST_ALPHA: u8 = 0x80;
const MENU_WIDTH: u16 = 160;
const MENU_PADDING: u16 = 4;
const MENU_GAP: u16 = 2;
const MENU_FONT_PX: u16 = 16;
const MENU_ICON_GAP: u16 = 10;
const MENU_ITEM_PADDING_X: u16 = 8;
const WARNING_DOT_PX: u16 = 8;
const BAR_DOT_INSET: u16 = 4;
const AUTOSCROLL_RING_PX: u16 = 22;
const AUTOSCROLL_DOT_PX: u16 = 4;
const CAPTURE_HINT: &str = "Hold Esc to release the mouse";
const TAB_TITLE_SEPARATOR: &str = " | ";
const TAB_TITLE_CUT: &str = "..";
const BAR_STYLE: Style = Style::new()
    .row()
    .center_cross()
    .expand_w()
    .h(BAR_HEIGHT)
    .pad_xy(BAR_PADDING_X, BAR_PADDING_Y)
    .gap(BAR_GAP);

pub(super) fn write_window_bar(
    ui: &mut Ui<&mut LayoutSolver>,
    metrics: &mut TextMetrics,
    tabs: &[Tab],
    active: usize,
    window_w: u32,
    has_capture: bool,
    has_settings_warning: bool,
    scale_permille: u16,
) {
    let capture_hint_w = has_capture.then(|| {
        let font_size = to_device_font_size(BADGE_FONT_SIZE, scale_permille);
        let device_w = measure_text_width(metrics, CAPTURE_HINT, font_size);
        to_logical_offset(device_w.into(), scale_permille) as u32 + 2 * u32::from(BADGE_PADDING_X)
    });
    let logical_w = to_logical_size(window_w.into(), scale_permille) as u32;
    let strip = calculate_tab_strip(logical_w, tabs.len(), capture_hint_w);
    let theme = ui.theme;
    let bar = BAR_STYLE.bg(theme.bg).id(BAR);
    ui.container(bar, |ui| {
        ui.container(Style::new(), |ui| {
            ui.icon_button(MENU, ICON_MENU, Variant::Ghost);
            if has_settings_warning {
                write_warning_dot(ui, Style::new().overlay().anchor_right().pad(BAR_DOT_INSET));
            }
        });
        let strip_style = Style::new()
            .row()
            .w(strip.width)
            .h(BUTTON_HEIGHT)
            .gap(BAR_GAP);
        ui.container(strip_style, |ui| {
            for (index, tab) in tabs.iter().enumerate() {
                let width = strip.tab_width(index);
                let is_active = index == active;
                let dot_color = pick_trust_color(tab, theme);
                let label_width = calculate_tab_label_width(width, is_active, dot_color.is_some());
                let title = format_tab_title(tab);
                let title = fit_tab_title(metrics, title, label_width, scale_permille);
                ui.tab(
                    item_id(TAB_ID_NAME, tab.serial),
                    item_id(TAB_CLOSE_ID_NAME, tab.serial),
                    &title,
                    width,
                    is_active,
                    dot_color,
                );
            }
        });
        ui.icon_button(NEW_TAB, ICON_PLUS, Variant::Ghost);
        ui.spacer();
        if has_capture {
            ui.badge(CAPTURE_HINT, Tone::Info);
        }
        let view_count = tabs[active].views.len();
        ui.icon_button(
            if view_count < MAX_VIEWS {
                NEW_VIEW
            } else {
                DISABLED_ID
            },
            ICON_NEW_VIEW,
            Variant::Ghost,
        );
        let has_layouts = (2..MAX_VIEWS).contains(&view_count);
        ui.icon_button(
            if has_layouts { SPLIT } else { DISABLED_ID },
            ICON_SPLIT,
            Variant::Ghost,
        );
        ui.icon_button(DEVTOOLS, ICON_DEVTOOLS, Variant::Ghost);
    });
}

pub(super) fn write_scrollbars(
    ui: &mut Ui<&mut LayoutSolver>,
    tab: &Tab,
    rects: &[ClipRect; 4],
    highlighted: Option<usize>,
    scale_permille: u16,
) {
    let theme = ui.theme;
    let band_px = to_device(SCROLLBAR_BAND_PX, scale_permille);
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
        let band_x = rect.max_x - i32::from(band_px);
        write_overlay_at(ui, band_x, rect.min_y, |ui| {
            let band = Style::new()
                .col()
                .center_cross()
                .w(band_px)
                .h(rect.get_height())
                .id(item_id(SCROLLBAR_ID_NAME, index as u32));
            ui.device_px_container(band, |ui| {
                let gap = Style::new().h(clamp_to_u16(thumb.offset as u32));
                ui.device_px_container(gap, |_| {});
                let bar = Style::new()
                    .w(to_device(width, scale_permille))
                    .h(clamp_to_u16(thumb.length as u32))
                    .radius(to_device(width / 2, scale_permille))
                    .bg(color);
                ui.device_px_container(bar, |_| {});
            });
        });
    }
}

pub(super) fn write_cells(
    ui: &mut Ui<&mut LayoutSolver>,
    tab: &Tab,
    rects: &[ClipRect; 4],
    edited: Option<&str>,
    revealed_view: Option<usize>,
    always_shows_address_bar: bool,
) {
    ui.element(Style::new().expand_w().expand_h());
    for (index, &rect) in rects.iter().enumerate().take(tab.views.len()) {
        let edited = edited.filter(|_| index == tab.active_view);
        let is_revealed = revealed_view == Some(index);
        write_overlay_at(ui, rect.min_x, rect.min_y, |ui| {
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

pub(super) fn write_dividers(
    ui: &mut Ui<&mut LayoutSolver>,
    lines: [Option<ClipRect>; 4],
    highlighted: u64,
    scale_permille: u16,
) {
    let theme = ui.theme;
    let band_px = to_device(DIVIDER_BAND_PX, scale_permille);
    let band_offset = i32::from(band_px / 2);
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
            write_overlay_at(
                ui,
                line.min_x - band_offset,
                line.min_y - band_offset,
                |ui| {
                    ui.element(cross);
                },
            );
        } else if line.min_x == line.max_x {
            let band = band.row().w(band_px).h(line.get_height());
            write_overlay_at(ui, line.min_x - band_offset, line.min_y, |ui| {
                ui.device_px_container(band, |ui| {
                    let line = Style::new().w(DIVIDER_LINE_PX).expand_h().bg(line_color);
                    ui.element(line);
                });
            });
        } else {
            let band = band.col().w(line.get_width()).h(band_px);
            write_overlay_at(ui, line.min_x, line.min_y - band_offset, |ui| {
                ui.device_px_container(band, |ui| {
                    let line = Style::new().h(DIVIDER_LINE_PX).expand_w().bg(line_color);
                    ui.element(line);
                });
            });
        }
    }
}

pub(super) fn write_active_border(ui: &mut Ui<&mut LayoutSolver>, rect: ClipRect) {
    let border = Style::new().border(ui.theme.primary, 1);
    write_box_at(ui, rect, border);
}

pub(super) fn write_menu(ui: &mut Ui<&mut LayoutSolver>, has_settings_warning: bool) {
    let place = Style::new()
        .overlay()
        .row()
        .offset(BAR_PADDING_X.into(), BAR_HEIGHT.into());
    ui.container(place, |ui| {
        let panel = ui
            .style_panel()
            .col()
            .w(MENU_WIDTH)
            .pad(MENU_PADDING)
            .gap(MENU_GAP)
            .id(MENU_PANEL);
        ui.container(panel, |ui| {
            write_menu_item(
                ui,
                OPEN_SETTINGS,
                ICON_SETTINGS,
                "Settings",
                has_settings_warning,
            );
            write_menu_item(ui, OPEN_LICENSES, ICON_LICENSES, "Licenses", false);
            write_menu_item(ui, MENU_DEVTOOLS, ICON_DEVTOOLS, "DevTools", false);
        });
    });
}

pub(super) fn write_autoscroll_ring(
    ui: &mut Ui<&mut LayoutSolver>,
    origin: [i16; 2],
    scale_permille: u16,
) {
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
    let half_ring = i32::from(to_device(AUTOSCROLL_RING_PX, scale_permille)) / 2;
    let [x, y] = origin.map(|value| i32::from(value) - half_ring);
    write_overlay_at(ui, x, y, |ui| {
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
        .w(rect.get_width())
        .h(rect.get_height());
    ui.device_px_container(place, |ui| {
        ui.element(style.expand_w().expand_h());
    });
}

struct TabStrip {
    width: u16,
    base_tab_width: u16,
    wider_tabs: usize,
}

impl TabStrip {
    fn tab_width(&self, index: usize) -> u16 {
        self.base_tab_width + u16::from(index < self.wider_tabs)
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
    let tabs_space = space.saturating_sub((tab_count - 1) * gap);
    let share = tabs_space / tab_count;
    let base_tab_width = share.clamp(u32::from(TAB_MIN_WIDTH), TAB_MAX_WIDTH);
    let wider_tabs = if base_tab_width == share && base_tab_width < TAB_MAX_WIDTH {
        tabs_space % tab_count
    } else {
        0
    };
    let width = (tab_count * base_tab_width + wider_tabs + (tab_count - 1) * gap)
        .min(space)
        .max(1);
    TabStrip {
        width: clamp_to_u16(width),
        base_tab_width: clamp_to_u16(base_tab_width),
        wider_tabs: wider_tabs as usize,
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
        titles.join(TAB_TITLE_SEPARATOR)
    ))
}

fn fit_tab_title<'a>(
    metrics: &mut TextMetrics,
    title: Cow<'a, str>,
    width: u16,
    scale_permille: u16,
) -> Cow<'a, str> {
    let font_size = to_device_font_size(TAB_FONT_SIZE, scale_permille);
    let device_w = i32::from(to_device(width, scale_permille));
    if measure_text_width(metrics, &title, font_size) <= device_w {
        return title;
    }
    let room = device_w - measure_text_width(metrics, TAB_TITLE_CUT, font_size);
    let end = title
        .char_indices()
        .map(|(index, _)| index)
        .take_while(|&index| measure_text_width(metrics, &title[..index], font_size) <= room)
        .last()
        .unwrap_or(0);
    Cow::Owned(format!("{}{TAB_TITLE_CUT}", title[..end].trim_end()))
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
    ui.device_px_container(cell, |ui| {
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
                    ui.icon_button(DISMISS_OPEN_ERROR, ICON_CLOSE, Variant::Ghost);
                });
            }
            if let Some(banner) = &banner {
                ui.banner(banner.tone, &banner.text, |ui| {
                    let reload = item_id(RELOAD_VIEW_ID_NAME, index as u32);
                    ui.button(reload, "Reload", Variant::Secondary);
                    if banner.tone == Tone::Warning {
                        let resume = item_id(RESUME_ID_NAME, index as u32);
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
        ui.icon_button(
            item_id(BAR_RELOAD_ID_NAME, index as u32),
            ICON_RELOAD,
            Variant::Ghost,
        );
        let field = ui.style_text_field(item_id(ADDRESS_ID_NAME, index as u32));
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
            ui.icon_button(
                item_id(VIEW_CLOSE_ID_NAME, index as u32),
                ICON_CLOSE,
                Variant::Ghost,
            );
        }
    });
}

fn write_menu_item(
    ui: &mut Ui<&mut LayoutSolver>,
    id: u64,
    icon: char,
    label: &str,
    has_warning: bool,
) {
    let color = ui.theme.text;
    let item = ui
        .style_button(id, Variant::Ghost)
        .row()
        .expand_w()
        .pad_xy(MENU_ITEM_PADDING_X, 0)
        .gap(MENU_ICON_GAP);
    ui.container(item, |ui| {
        let icon_style = Style::new().font_size(ICON_FONT_SIZE).text_color(color);
        ui.text(icon_style, icon_text(icon));
        let label_style = Style::new()
            .expand_w()
            .font_size(MENU_FONT_PX)
            .text_color(color);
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
        .bg(ui.theme.tone_color(Tone::Warning));
    ui.container(place, |ui| {
        ui.element(dot);
    });
}

fn write_overlay_at(
    ui: &mut Ui<&mut LayoutSolver>,
    x: i32,
    y: i32,
    children: impl FnOnce(&mut Ui<&mut LayoutSolver>),
) {
    ui.device_px_container(Style::new().overlay().row().offset(x, y), children);
}

fn clamp_to_u16(value: u32) -> u16 {
    u16::try_from(value).unwrap_or(u16::MAX)
}

fn to_device(px: u16, scale_permille: u16) -> u16 {
    clamp_to_u16(to_device_px(px.into(), scale_permille))
}
