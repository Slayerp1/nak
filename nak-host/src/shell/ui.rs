#![forbid(unsafe_code)]

use std::borrow::Cow;

use super::tab::{MAX_VIEWS, Tab};
use super::{BAR_HEIGHT, BODY_PADDING, is_bar_always_shown};
use crate::atlas::BakedAtlas;
use crate::layout::{ClipRect, LayoutSolver, measure_text_width};
use crate::pages::DISABLED_ALPHA;
use crate::view::{BarReveal, Guest, View};
use nak_abi::{ICON_CLOSE, ICON_DEVTOOLS, ICON_MENU, ICON_NEW_VIEW, ICON_RELOAD, ICON_SPLIT};
use nak_ui::{
    BADGE_FONT_SIZE, BADGE_PADDING_X, BUTTON_HEIGHT, PILL_FONT_SIZE, PILL_MIN_WIDTH, Style, Theme,
    Tone, Ui, Variant, calculate_pill_label_width, id, id_idx, pick_icon_text, with_alpha,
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
pub(super) const OPEN_ABOUT: u64 = id("open_about");
pub(super) const OPEN_LICENSES: u64 = id("open_licenses");
pub(super) const OPEN_SETTINGS: u64 = id("open_settings");
pub(super) const MENU_DEVTOOLS: u64 = id("menu_devtools");
pub(super) const NEW_TAB: u64 = id("new_tab");
pub(super) const NEW_VIEW: u64 = id("new_view");
pub(super) const SPLIT: u64 = id("split");
pub(super) const DEVTOOLS: u64 = id("devtools");
pub(super) const CLOSE: u64 = id("close");
pub(super) const DIVIDER_X: u64 = id("divider_x");
pub(super) const DIVIDER_Y: u64 = id("divider_y");
pub(super) const DIVIDER_X2: u64 = id("divider_x2");
pub(super) const DIVIDER_CROSS: u64 = id("divider_cross");
// @INVARIANT The order follows the divider slots of the Tab, so the index of a band id here is its slot
pub(super) const DIVIDERS: [u64; 4] = [DIVIDER_X, DIVIDER_Y, DIVIDER_X2, DIVIDER_CROSS];
pub(super) const DISMISS_OPEN_ERROR: u64 = id("dismiss_open_error");
pub(super) const ABOUT_CLOSE: u64 = id("about_close");
// These four ids give the shell hit test a nonzero id over the window bar, the View bars, the menu and the About box, which keeps hover and clicks away from the View underneath, and no code compares them. A banner carries the id the UI builder gives every banner
pub(super) const VIEW_BAR: u64 = id("view_bar");
const BAR: u64 = id("bar");
const MENU_PANEL: u64 = id("menu_panel");
const ABOUT_PANEL: u64 = id("about_panel");
const BAR_PADDING_Y: u16 = (BAR_HEIGHT - BUTTON_HEIGHT) / 2;
const BAR_GAP: u16 = 4;
const TAB_ROW_BUTTONS: u32 = 6;
const TAB_ROW_GAPS: u32 = 7;
const PILL_MAX_WIDTH: u32 = 220;
const NEW_TAB_FONT_PX: u16 = 24;
const BANNER_GAP: u16 = 8;
const DIVIDER_BAND_PX: u16 = 8;
const DIVIDER_LINE_PX: u16 = 2;
const SCROLLBAR_REST_ALPHA: u8 = 0x80;
const ABOUT_WIDTH: u16 = 320;
const ABOUT_PADDING: u16 = 12;
const MENU_WIDTH: u16 = 160;
const MENU_PADDING: u16 = 4;
const MENU_GAP: u16 = 2;
const MENU_FONT_PX: u16 = 16;
const WARNING_DOT_PX: u16 = 8;
const BAR_DOT_INSET: u16 = 4;
const MENU_DOT_INSET: u16 = 12;
const AUTOSCROLL_RING_PX: u16 = 22;
const AUTOSCROLL_DOT_PX: u16 = 4;
const CAPTURE_HINT: &str = "Hold Esc to release the mouse";
const PILL_TITLE_SEPARATOR: &str = " | ";
const PILL_TITLE_CUT: &str = "..";
const BAR_STYLE: Style = Style::new()
    .row()
    .center_cross()
    .expand_w()
    .h(BAR_HEIGHT)
    .pad_xy(BAR_PADDING_X, BAR_PADDING_Y)
    .gap(BAR_GAP);

pub(super) fn write_window_bar(
    ui: &mut Ui<&mut LayoutSolver>,
    tabs: &[Tab],
    active: usize,
    window_w: u32,
    has_capture: bool,
    has_settings_warning: bool,
) {
    let capture_hint_w = has_capture.then(|| {
        measure_text_width(&BakedAtlas, CAPTURE_HINT, BADGE_FONT_SIZE) as u32
            + 2 * u32::from(BADGE_PADDING_X)
    });
    let strip = calculate_tab_strip(window_w, tabs.len(), capture_hint_w);
    let theme = ui.theme;
    let bar = BAR_STYLE.bg(theme.bg).id(BAR);
    ui.container(bar, |ui| {
        ui.container(Style::new(), |ui| {
            ui.icon_button(MENU, ICON_MENU);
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
                let width = strip.get_pill_width(index);
                let is_active = index == active;
                let dot_color = pick_trust_color(tab, theme);
                let label_width = calculate_pill_label_width(width, is_active, dot_color.is_some());
                let title = fit_pill_title(format_tab_title(tab), label_width);
                ui.tab_pill(
                    id_idx(TAB_ID_NAME, tab.serial),
                    id_idx(TAB_CLOSE_ID_NAME, tab.serial),
                    &title,
                    width,
                    is_active,
                    dot_color,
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
        if has_capture {
            ui.badge(CAPTURE_HINT, Tone::Info);
        }
        let view_count = tabs[active].views.len();
        write_bar_button(ui, NEW_VIEW, ICON_NEW_VIEW, view_count < MAX_VIEWS);
        let has_layouts = (2..MAX_VIEWS).contains(&view_count);
        write_bar_button(ui, SPLIT, ICON_SPLIT, has_layouts);
        ui.icon_button(DEVTOOLS, ICON_DEVTOOLS);
        ui.icon_button(CLOSE, ICON_CLOSE);
    });
}

pub(super) fn write_scrollbars(
    ui: &mut Ui<&mut LayoutSolver>,
    tab: &Tab,
    rects: &[ClipRect; 4],
    highlighted: Option<usize>,
) {
    let theme = ui.theme;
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
        let band_x = rect.max_x - i32::from(SCROLLBAR_BAND_PX);
        ui.overlay_at(band_x, rect.min_y, |ui| {
            let band = Style::new()
                .col()
                .center_cross()
                .w(SCROLLBAR_BAND_PX)
                .h(rect.get_height())
                .id(id_idx(SCROLLBAR_ID_NAME, index as u32));
            ui.container(band, |ui| {
                ui.node(Style::new().h(clamp_to_u16(thumb.offset as u32)));
                let bar = Style::new()
                    .w(width)
                    .h(clamp_to_u16(thumb.length as u32))
                    .radius(width / 2)
                    .bg(color);
                ui.node(bar);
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
    ui.node(Style::new().expand_w().expand_h());
    for (index, &rect) in rects.iter().enumerate().take(tab.views.len()) {
        let edited = edited.filter(|_| index == tab.active_view);
        let is_revealed = revealed_view == Some(index);
        ui.overlay_at(rect.min_x, rect.min_y, |ui| {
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
) {
    let theme = ui.theme;
    let band_offset = i32::from(DIVIDER_BAND_PX / 2);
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
            ui.overlay_at(line.min_x - band_offset, line.min_y - band_offset, |ui| {
                ui.node(cross);
            });
        } else if line.min_x == line.max_x {
            let band = band.row().w(DIVIDER_BAND_PX).h(line.get_height());
            ui.overlay_at(line.min_x - band_offset, line.min_y, |ui| {
                ui.container(band, |ui| {
                    let line = Style::new().w(DIVIDER_LINE_PX).expand_h().bg(line_color);
                    ui.node(line);
                });
            });
        } else {
            let band = band.col().w(line.get_width()).h(DIVIDER_BAND_PX);
            ui.overlay_at(line.min_x, line.min_y - band_offset, |ui| {
                ui.container(band, |ui| {
                    let line = Style::new().h(DIVIDER_LINE_PX).expand_w().bg(line_color);
                    ui.node(line);
                });
            });
        }
    }
}

pub(super) fn write_active_border(ui: &mut Ui<&mut LayoutSolver>, rect: ClipRect) {
    let border = Style::new()
        .w(rect.get_width())
        .h(rect.get_height())
        .border(ui.theme.primary, 1);
    ui.overlay_at(rect.min_x, rect.min_y, |ui| {
        ui.node(border);
    });
}

pub(super) fn write_about(ui: &mut Ui<&mut LayoutSolver>) {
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
        ui.text(heading, format_args!("nak {}", env!("CARGO_PKG_VERSION")));
        ui.icon_button(ABOUT_CLOSE, ICON_CLOSE);
    });
}

pub(super) fn write_menu(ui: &mut Ui<&mut LayoutSolver>, has_settings_warning: bool) {
    ui.overlay_at(BAR_PADDING_X.into(), BAR_HEIGHT.into(), |ui| {
        let panel = ui
            .style_panel()
            .col()
            .w(MENU_WIDTH)
            .pad(MENU_PADDING)
            .gap(MENU_GAP)
            .id(MENU_PANEL);
        ui.container(panel, |ui| {
            ui.container(Style::new().col().expand_w(), |ui| {
                let settings = style_menu_item(ui, OPEN_SETTINGS);
                ui.text(settings, "Settings");
                if has_settings_warning {
                    let place = Style::new().overlay().anchor_right().anchor_center_y();
                    write_warning_dot(ui, place.pad_xy(MENU_DOT_INSET, 0));
                }
            });
            let about = style_menu_item(ui, OPEN_ABOUT);
            ui.text(about, "About");
            let licenses = style_menu_item(ui, OPEN_LICENSES);
            ui.text(licenses, "Licenses");
            let devtools = style_menu_item(ui, MENU_DEVTOOLS);
            ui.text(devtools, "DevTools");
        });
    });
}

pub(super) fn write_autoscroll_ring(ui: &mut Ui<&mut LayoutSolver>, origin: [i16; 2]) {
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
    let [x, y] = origin.map(|value| i32::from(value) - i32::from(AUTOSCROLL_RING_PX / 2));
    ui.overlay_at(x, y, |ui| {
        ui.container(ring, |ui| {
            ui.node(dot);
        });
    });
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

fn calculate_tab_strip(window_w: u32, tab_count: usize, capture_hint_w: Option<u32>) -> TabStrip {
    let tab_count = tab_count as u32;
    let gap = u32::from(BAR_GAP);
    let fixed = 2 * u32::from(BAR_PADDING_X)
        + TAB_ROW_BUTTONS * u32::from(BUTTON_HEIGHT)
        + TAB_ROW_GAPS * gap
        + capture_hint_w.map_or(0, |width| width + gap);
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

fn format_tab_title(tab: &Tab) -> Cow<'_, str> {
    if let [view] = tab.views.as_slice() {
        return view.get_title();
    }
    let titles: Vec<_> = tab.views.iter().map(View::get_title).collect();
    Cow::Owned(format!(
        "({}) {}",
        titles.len(),
        titles.join(PILL_TITLE_SEPARATOR)
    ))
}

fn fit_pill_title<'a>(title: Cow<'a, str>, width: u16) -> Cow<'a, str> {
    let width = i32::from(width);
    if measure_text_width(&BakedAtlas, &title, PILL_FONT_SIZE) <= width {
        return title;
    }
    let room = width - measure_text_width(&BakedAtlas, PILL_TITLE_CUT, PILL_FONT_SIZE);
    let end = title
        .char_indices()
        .map(|(index, _)| index)
        .take_while(|&index| {
            measure_text_width(&BakedAtlas, &title[..index], PILL_FONT_SIZE) <= room
        })
        .last()
        .unwrap_or(0);
    Cow::Owned(format!("{}{PILL_TITLE_CUT}", title[..end].trim_end()))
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
    ui.container(cell, |ui| {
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
                    ui.icon_button(DISMISS_OPEN_ERROR, ICON_CLOSE);
                });
            }
            if let Some(banner) = &banner {
                ui.banner(banner.tone, &banner.text, |ui| {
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
        ui.icon_button(id_idx(BAR_RELOAD_ID_NAME, index as u32), ICON_RELOAD);
        let field = ui.style_text_field(id_idx(ADDRESS_ID_NAME, index as u32));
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
            ui.icon_button(id_idx(VIEW_CLOSE_ID_NAME, index as u32), ICON_CLOSE);
        }
    });
}

fn write_bar_button(ui: &mut Ui<&mut LayoutSolver>, id: u64, icon: char, is_enabled: bool) {
    if is_enabled {
        ui.icon_button(id, icon);
        return;
    }
    let color = with_alpha(ui.theme.text_muted, DISABLED_ALPHA);
    let disabled = ui.style_icon_button(0).text_color(color);
    ui.text(disabled, pick_icon_text(icon));
}

fn style_menu_item(ui: &mut Ui<&mut LayoutSolver>, id: u64) -> Style {
    ui.style_button(id, Variant::Ghost)
        .expand_w()
        .font(MENU_FONT_PX)
}

fn write_warning_dot(ui: &mut Ui<&mut LayoutSolver>, place: Style) {
    let dot = Style::new()
        .w(WARNING_DOT_PX)
        .h(WARNING_DOT_PX)
        .radius(WARNING_DOT_PX / 2)
        .bg(ui.theme.pick_tone_color(Tone::Warning));
    ui.container(place, |ui| {
        ui.node(dot);
    });
}

fn clamp_to_u16(value: u32) -> u16 {
    u16::try_from(value).unwrap_or(u16::MAX)
}
