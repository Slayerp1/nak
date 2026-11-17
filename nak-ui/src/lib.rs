//! Immediate mode UI builder shared by `rv32im` guests and the host shell.
//! Emits flat `UiElement` trees and text or pixel slices through `ElementSink` without allocation, while gating host text input helpers behind `HostSink`.
#![no_std]
#![forbid(unsafe_code)]

use core::fmt;

use nak_abi::{
    ALIGN_CENTER_CROSS, ALIGN_CENTER_MAIN, ANCHOR_BOTTOM, ANCHOR_CENTER_X, ANCHOR_CENTER_Y,
    ANCHOR_RIGHT, FRAME_INPUT_TEXT_EDITED, FRAME_INPUT_TEXT_SUBMITTED, FrameContext, ICON_CLOSE,
    ICON_DEVTOOLS, ICON_MENU, ICON_NEW_VIEW, ICON_RELOAD, ICON_SPLIT, ICON_WARNING, LAYOUT_COL,
    LAYOUT_EXPAND_H, LAYOUT_EXPAND_W, LAYOUT_MASONRY, LAYOUT_NO_SELECT, LAYOUT_OVERLAY,
    LAYOUT_RGBA_BUFFER, LAYOUT_ROW, LAYOUT_TEXT_INPUT, LAYOUT_WIDTH_PERMILLE, LAYOUT_WRAP,
    TextBufferRef, UiElement,
};

pub const BADGE_FONT_SIZE: u16 = 14;
pub const BADGE_PADDING_X: u16 = 8;
pub const BUTTON_HEIGHT: u16 = 32;
pub const KV_FONT_SIZE: u16 = 14;
pub const PILL_FONT_SIZE: u16 = 16;
pub const PILL_MIN_WIDTH: u16 = 2 * PILL_PADDING + PILL_CLOSE_SIZE;
pub const SELECTION_COLOR: u32 = with_alpha(MOCHA_BLUE, SELECTION_ALPHA);
pub const U32_DIGITS: usize = 10;
const FNV64_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
const FNV64_PRIME: u64 = 0x0000_0100_0000_01b3;
const ICON_FONT_SIZE: u16 = 20;
const TEXT_FIELD_PADDING: u16 = 10;
const TEXT_FIELD_FONT_SIZE: u16 = 16;
const TEXT_AREA_PADDING_Y: u16 = 6;
const KV_KEY_WIDTH: u16 = 110;
const TONE_FILL_ALPHA: u8 = 0x33;
const BANNER_PANEL: u64 = id("nak_ui::banner");
const MODAL_BACKDROP_ALPHA: u8 = 0xB0;
const MODAL_PANEL: u64 = 1;
const PROGRESS_BAR_HEIGHT: u16 = 8;
const PROGRESS_BAR_RADIUS: u16 = 4;
const PILL_PADDING: u16 = 6;
const PILL_GAP: u16 = 4;
const PILL_DOT_SIZE: u16 = 7;
const PILL_LABEL_MIN_WIDTH: u16 = 80;
const PILL_CLOSE_SIZE: u16 = 24;
const PILL_CLOSE_FONT_SIZE: u16 = 14;
const SELECTION_ALPHA: u8 = 0x55;
const PANEL_RADIUS: u16 = 8;
const TRANSPARENT: u32 = 0x0000_0000;
const MOCHA_CRUST: u32 = 0x1111_1BFF;
const MOCHA_BASE: u32 = 0x1E1E_2EFF;
const MOCHA_SURFACE0: u32 = 0x3132_44FF;
const MOCHA_SURFACE1: u32 = 0x4547_5AFF;
const MOCHA_SURFACE2: u32 = 0x585B_70FF;
const MOCHA_SUBTEXT0: u32 = 0xA6AD_C8FF;
const MOCHA_TEXT: u32 = 0xCDD6_F4FF;
const MOCHA_BLUE: u32 = 0x89B4_FAFF;
const MOCHA_LAVENDER: u32 = 0xB4BE_FEFF;
const MOCHA_SAPPHIRE: u32 = 0x74C7_ECFF;
const MOCHA_GREEN: u32 = 0xA6E3_A1FF;
const MOCHA_YELLOW: u32 = 0xF9E2_AFFF;
const MOCHA_RED: u32 = 0xF38B_A8FF;

/// `style_button`, `style_badge` and `style_panel` return a widget `Style` ready to adjust and pass to `text` or `container`, and copying `ui.theme` into a local lets a child closure read colors while borrowing `ui`.
/// Builders and `ElementSink` writes carry `#[inline]` so `3` and `"s"` fold them into the caller while `"z"` keeps them as calls and multiplies frame instruction counts.
pub struct Ui<S> {
    pub theme: &'static Theme,
    sink: S,
    count: u32,
    current_parent: u32,
    overflow: bool,
    redraw_requested: bool,
    redraw_at_us: u64,
    capture_requested: bool,
    hot_id: u64,
    clicked_id: u64,
    focused_field: u64,
    input_flags: u32,
    requested_focus: u64,
}

impl<S: ElementSink> Ui<S> {
    pub fn new(sink: S, frame: &FrameContext) -> Self {
        Self {
            theme: &Theme::MOCHA,
            sink,
            count: 0,
            current_parent: 0,
            overflow: false,
            redraw_requested: false,
            redraw_at_us: 0,
            capture_requested: false,
            hot_id: frame.hot_id,
            clicked_id: frame.clicked_id,
            focused_field: frame.focused_field,
            input_flags: frame.input_flags,
            requested_focus: 0,
        }
    }

    /// The root scrolls vertically by itself, and no other container scrolls.
    #[inline]
    pub fn container(&mut self, style: Style, children: impl FnOnce(&mut Self)) -> Response {
        let index = self.count;
        let response = self.node(style);
        let parent = self.current_parent;
        self.current_parent = index;
        children(self);
        self.current_parent = parent;
        response
    }

    #[inline]
    pub fn node(&mut self, style: Style) -> Response {
        let element = self.build_element(style);
        self.emit(element)
    }

    /// In a guest a `&str` is written as its address and has to live until `render()` returns, `text_copy` takes text from the stack, a number or `format_args!` is written into the arena, and every part of a tuple such as `("clicks: ", clicks)` is copied into the arena, a `&str` from the stack included.
    #[inline]
    pub fn text(&mut self, style: Style, text: impl TextSource) -> Response {
        let mut element = self.build_element(style);
        if !self.overflow && !text.write_into(&mut self.sink, &mut element) {
            self.overflow = true;
        }
        self.emit(element)
    }

    pub fn text_copy(&mut self, style: Style, text: &str) -> Response {
        let mut element = self.build_element(style);
        if !text.is_empty() && !self.overflow && !self.sink.write_text_copy(&mut element, text) {
            self.overflow = true;
        }
        self.emit(element)
    }

    /// `pixels` holds `width * height` premultiplied `0xRRGGBBAA` words in rows, and the element takes that size unless the style sets `w` and `h`.
    /// In a guest the slice is written as its address and has to live until `render()` returns, so it lives in `.rodata`, `.data`, `.bss` or the heap, because the Host reads no slice on the stack.
    pub fn rgba_buffer(
        &mut self,
        style: Style,
        pixels: &[u32],
        width: u16,
        height: u16,
    ) -> Response {
        let mut element = self.build_element(style);
        element.layout_flags |= LAYOUT_RGBA_BUFFER;
        element.bg_color = u32::from(width) | u32::from(height) << 16;
        if !self.overflow && !self.sink.write_pixels(&mut element, pixels) {
            self.overflow = true;
        }
        self.emit(element)
    }

    pub fn button(&mut self, id: u64, label: &str, variant: Variant) -> Response {
        self.text(self.style_button(id, variant), label)
    }

    pub fn icon_button(&mut self, id: u64, icon: char) -> Response {
        self.text(self.style_icon_button(id), pick_icon_text(icon))
    }

    pub fn kv_row(&mut self, key: &str, value: impl TextSource) {
        self.kv_row_with(key, |ui| {
            let value_style = Style::new().font(KV_FONT_SIZE).text_color(ui.theme.text);
            ui.text(value_style, value);
        });
    }

    pub fn kv_row_with(&mut self, key: &str, value: impl FnOnce(&mut Self)) {
        self.container(Style::new().row().center_cross().gap(8), |ui| {
            let key_style = Style::new()
                .w(KV_KEY_WIDTH)
                .font(KV_FONT_SIZE)
                .text_color(ui.theme.text_muted);
            ui.text(key_style, key);
            value(ui);
        });
    }

    pub fn tab_pill(
        &mut self,
        id: u64,
        close_id: u64,
        label: &str,
        width: u16,
        active: bool,
        dot_color: Option<u32>,
    ) -> Response {
        let theme = self.theme;
        let hover_id = if self.respond(close_id).hovered {
            close_id
        } else {
            id
        };
        let pill = self
            .style_button(hover_id, Variant::Ghost)
            .id(id)
            .row()
            .w(width)
            .pad_xy(PILL_PADDING, 0)
            .gap(PILL_GAP);
        let pill = if active { pill.bg(theme.surface) } else { pill };
        let label_color = if active { theme.text } else { theme.text_muted };
        let shows_close = active || width >= PILL_LABEL_MIN_WIDTH;
        let label_width = calculate_pill_label_width(width, active, dot_color.is_some());
        self.container(pill, |ui| {
            if let Some(color) = dot_color {
                let dot = Style::new()
                    .w(PILL_DOT_SIZE)
                    .h(PILL_DOT_SIZE)
                    .radius(4)
                    .bg(color);
                ui.node(dot);
            }
            if label_width > 0 {
                let label_style = Style::new()
                    .w(label_width)
                    .font(PILL_FONT_SIZE)
                    .text_color(label_color);
                ui.text(label_style, label);
            }
            if !shows_close {
                return;
            }
            let close = ui
                .style_button(close_id, Variant::Ghost)
                .w(PILL_CLOSE_SIZE)
                .h(PILL_CLOSE_SIZE)
                .pad(0)
                .radius(4)
                .font(PILL_CLOSE_FONT_SIZE);
            ui.text(close, pick_icon_text(ICON_CLOSE));
        })
    }

    pub fn text_field(&mut self, id: u64, buffer: TextBufferRef, placeholder: &str) -> Response {
        self.text_input(self.style_text_field(id), buffer, placeholder)
    }

    /// Enter writes a line break here, and Ctrl+Enter submits.
    pub fn text_area(&mut self, id: u64, buffer: TextBufferRef, placeholder: &str) -> Response {
        self.text_input(self.style_text_area(id), buffer, placeholder)
    }

    /// Writes a text input over `buffer` with a style from `style_text_field` or `style_text_area`, which the Host edits between two frames, with `placeholder` shown while the buffer is empty and the field has no focus.
    pub fn text_input(
        &mut self,
        mut style: Style,
        buffer: TextBufferRef,
        placeholder: &str,
    ) -> Response {
        style.0.layout_flags |= LAYOUT_TEXT_INPUT;
        style.0.text_offset = buffer.get_address();
        style.0.text_len = buffer.get_capacity();
        let shows_placeholder = buffer.get_len() == 0 && style.0.id != self.focused_field;
        let mut hint = Style::new()
            .overlay()
            .font(TEXT_FIELD_FONT_SIZE)
            .text_color(self.theme.text_muted);
        if style.0.layout_flags & LAYOUT_WRAP == 0 {
            hint = hint.anchor_center_y();
        }
        self.container(style, |ui| {
            if shows_placeholder {
                ui.text(hint, placeholder);
            }
        })
    }

    pub fn text_field_copy(&mut self, mut style: Style, text: &str) -> Response
    where
        S: HostSink,
    {
        style.0.layout_flags |= LAYOUT_TEXT_INPUT;
        self.text(style, text)
    }

    pub fn overlay_at(&mut self, x: i32, y: i32, children: impl FnOnce(&mut Self)) {
        self.container(Style::new().overlay().col(), |ui| {
            ui.node(Style::new().h(clamp_to_u16(y)));
            ui.container(Style::new().row(), |ui| {
                ui.node(Style::new().w(clamp_to_u16(x)));
                children(ui);
            });
        });
    }

    pub fn badge(&mut self, label: &str, tone: Tone) {
        self.text(self.style_badge(tone), label);
    }

    pub fn banner(&mut self, tone: Tone, text: &str, actions: impl FnOnce(&mut Self)) {
        let theme = self.theme;
        let color = theme.pick_tone_color(tone);
        let banner = Style::new()
            .row()
            .center_cross()
            .expand_w()
            .pad_xy(12, 8)
            .gap(10)
            .radius(PANEL_RADIUS)
            .bg(blend_opaque(theme.surface, color, TONE_FILL_ALPHA))
            .border(color, 1)
            .shadow(8)
            .id(BANNER_PANEL);
        self.container(banner, |ui| {
            if matches!(tone, Tone::Warning | Tone::Danger) {
                let icon_style = Style::new().font(ICON_FONT_SIZE).text_color(color);
                ui.text(icon_style, pick_icon_text(ICON_WARNING));
            }
            let message_style = Style::new()
                .expand_w()
                .wrap()
                .font(16)
                .text_color(theme.text);
            ui.text(message_style, text);
            actions(ui);
        });
    }

    pub fn separator(&mut self) {
        self.node(Style::new().expand_w().h(1).bg(self.theme.border));
    }

    pub fn modal(
        &mut self,
        backdrop_id: u64,
        width: u16,
        children: impl FnOnce(&mut Self),
    ) -> Response {
        let backdrop = Style::new()
            .overlay()
            .expand_w()
            .expand_h()
            .no_select()
            .bg(with_alpha(self.theme.bg, MODAL_BACKDROP_ALPHA))
            .id(backdrop_id);
        let panel = self
            .style_panel()
            .col()
            .overlay()
            .anchor_center()
            .w(width)
            .pad(16)
            .gap(12)
            .id(id_mix(backdrop_id, MODAL_PANEL));
        self.container(backdrop, |ui| {
            ui.container(panel, children);
        })
    }

    pub fn toggle(&mut self, id: u64, label: &str, on: bool) -> Response {
        let theme = self.theme;
        let hovered = self.respond(id).hovered;
        let track_bg = match (on, hovered) {
            (true, false) => theme.primary,
            (true, true) => theme.primary_hover,
            (false, false) => theme.surface_hover,
            (false, true) => theme.surface_active,
        };
        let row = Style::new().row().center_cross().gap(8).no_select().id(id);
        self.container(row, |ui| {
            let track = Style::new().w(40).h(22).pad(3).radius(11).bg(track_bg);
            ui.container(track, |ui| {
                let knob = Style::new()
                    .overlay()
                    .anchor_center_y()
                    .w(16)
                    .h(16)
                    .radius(8);
                let knob = if on {
                    knob.anchor_right().bg(theme.on_primary)
                } else {
                    knob.bg(theme.text)
                };
                ui.node(knob);
            });
            if !label.is_empty() {
                ui.text(Style::new().font(14).text_color(theme.text), label);
            }
        })
    }

    pub fn selectable_pill(&mut self, id: u64, label: &str, selected: bool) -> Response {
        let variant = if selected {
            Variant::Secondary
        } else {
            Variant::Ghost
        };
        let style = self
            .style_button(id, variant)
            .h(24)
            .pad_xy(8, 0)
            .font(KV_FONT_SIZE);
        self.text(style, label)
    }

    /// The track fills the width its parent gives it, and the fill takes `permille` thousandths of the track.
    pub fn progress_bar(&mut self, permille: u16, tone: Tone) {
        let theme = self.theme;
        let track = Style::new()
            .col()
            .expand_w()
            .h(PROGRESS_BAR_HEIGHT)
            .radius(PROGRESS_BAR_RADIUS)
            .bg(theme.surface_hover);
        self.container(track, |ui| {
            let fill = Style::new()
                .w_permille(permille)
                .h(PROGRESS_BAR_HEIGHT)
                .radius(PROGRESS_BAR_RADIUS)
                .bg(theme.pick_tone_color(tone));
            ui.node(fill);
        });
    }

    /// For a button of another size, `ui.text(ui.style_button(id, variant).h(24).pad_xy(8, 0).font(12), label)`.
    pub fn style_button(&self, id: u64, variant: Variant) -> Style {
        let theme = self.theme;
        let [rest_bg, hovered_bg, clicked_bg] = match variant {
            Variant::Primary => [theme.primary, theme.primary_hover, theme.primary_active],
            Variant::Secondary => [theme.surface, theme.surface_hover, theme.surface_active],
            Variant::Ghost => [TRANSPARENT, theme.surface_hover, theme.surface_active],
        };
        let response = self.respond(id);
        let bg = if response.clicked {
            clicked_bg
        } else if response.hovered {
            hovered_bg
        } else {
            rest_bg
        };
        let style = Style::new()
            .center_main()
            .center_cross()
            .no_select()
            .id(id)
            .h(BUTTON_HEIGHT)
            .pad_xy(12, 0)
            .font(14)
            .radius(6)
            .bg(bg);
        match variant {
            Variant::Primary => style.text_color(theme.on_primary),
            Variant::Secondary => style.text_color(theme.text).border(theme.border, 1),
            Variant::Ghost => style.text_color(theme.text),
        }
    }

    pub fn style_icon_button(&self, id: u64) -> Style {
        self.style_button(id, Variant::Ghost)
            .w(BUTTON_HEIGHT)
            .pad(0)
            .font(ICON_FONT_SIZE)
    }

    pub fn style_badge(&self, tone: Tone) -> Style {
        let color = self.theme.pick_tone_color(tone);
        Style::new()
            .center_main()
            .center_cross()
            .no_select()
            .h(24)
            .pad_xy(BADGE_PADDING_X, 0)
            .radius(12)
            .font(BADGE_FONT_SIZE)
            .bg(with_alpha(color, TONE_FILL_ALPHA))
            .border(color, 1)
            .text_color(color)
    }

    pub fn style_panel(&self) -> Style {
        Style::new()
            .radius(PANEL_RADIUS)
            .bg(self.theme.surface)
            .border(self.theme.border, 1)
    }

    /// A field fills the width of its row and takes no width from its text, and its text sits on one line centered in its height.
    pub fn style_text_field(&self, id: u64) -> Style {
        self.style_text_input(id)
            .row()
            .center_cross()
            .h(BUTTON_HEIGHT)
            .pad_xy(TEXT_FIELD_PADDING, 0)
    }

    /// A text area fills the width of its row, wraps its lines at that width and grows with them unless the style sets a height.
    pub fn style_text_area(&self, id: u64) -> Style {
        self.style_text_input(id)
            .wrap()
            .pad_xy(TEXT_FIELD_PADDING, TEXT_AREA_PADDING_Y)
    }

    #[inline]
    pub fn respond(&self, id: u64) -> Response {
        let focused = id != 0 && id == self.focused_field;
        Response {
            hovered: id != 0 && id == self.hot_id,
            clicked: id != 0 && id == self.clicked_id,
            focused,
            edited: focused && self.input_flags & FRAME_INPUT_TEXT_EDITED != 0,
            submitted: focused && self.input_flags & FRAME_INPUT_TEXT_SUBMITTED != 0,
        }
    }

    pub fn get_element_count(&self) -> u32 {
        self.count
    }

    pub fn has_overflowed(&self) -> bool {
        self.overflow
    }

    pub fn request_redraw(&mut self) {
        self.redraw_requested = true;
    }

    pub fn has_requested_redraw(&self) -> bool {
        self.redraw_requested
    }

    /// Asks the Host to call `render()` again once `FrameContext::timestamp_us` has reached `timestamp_us`. The earliest time asked in a frame wins, and 0 asks for nothing.
    pub fn request_redraw_at(&mut self, timestamp_us: u64) {
        if timestamp_us != 0 && (self.redraw_at_us == 0 || timestamp_us < self.redraw_at_us) {
            self.redraw_at_us = timestamp_us;
        }
    }

    pub fn get_requested_redraw_at(&self) -> u64 {
        self.redraw_at_us
    }

    /// A guest asks in every frame it wants the keys and the mouse, and a click inside its View then sends them to it.
    pub fn request_capture(&mut self) {
        self.capture_requested = true;
    }

    pub fn has_requested_capture(&self) -> bool {
        self.capture_requested
    }

    /// The Host moves the focus to the text input `id` of this frame in the active View, when neither the address bar nor the capture holds the keys.
    pub fn request_focus(&mut self, id: u64) {
        self.requested_focus = id;
    }

    pub fn get_requested_focus(&self) -> u64 {
        self.requested_focus
    }

    pub fn into_sink(self) -> S {
        self.sink
    }

    fn style_text_input(&self, id: u64) -> Style {
        let theme = self.theme;
        Style::new()
            .expand_w()
            .id(id)
            .radius(6)
            .font(TEXT_FIELD_FONT_SIZE)
            .bg(theme.surface)
            .border(theme.border, 1)
            .text_color(theme.text)
    }

    #[inline]
    fn build_element(&self, style: Style) -> UiElement {
        UiElement {
            parent_idx: if self.count == 0 {
                u32::MAX
            } else {
                self.current_parent
            },
            ..style.0
        }
    }

    #[inline]
    fn emit(&mut self, element: UiElement) -> Response {
        if !self.overflow && self.sink.write_element(element) {
            self.count += 1;
        } else {
            self.overflow = true;
        }
        self.respond(element.id)
    }
}

pub trait ElementSink {
    fn write_element(&mut self, element: UiElement) -> bool;

    fn write_text(&mut self, element: &mut UiElement, text: &str) -> bool;

    fn write_text_copy(&mut self, element: &mut UiElement, text: &str) -> bool {
        self.write_text(element, text)
    }

    fn write_text_fmt(&mut self, element: &mut UiElement, args: fmt::Arguments<'_>) -> bool;

    fn write_text_parts(&mut self, element: &mut UiElement, parts: &[TextPart<'_>]) -> bool;

    fn write_text_u32(&mut self, element: &mut UiElement, value: u32) -> bool {
        self.write_text_parts(element, &[TextPart::U32(value)])
    }

    fn write_pixels(&mut self, element: &mut UiElement, pixels: &[u32]) -> bool;
}

/// Implemented by the Host's own sink, whose text inputs hold their text in the frame.
pub trait HostSink: ElementSink {}

pub trait TextSource {
    fn write_into<S: ElementSink>(self, sink: &mut S, element: &mut UiElement) -> bool;
}

impl<T: AsRef<str> + ?Sized> TextSource for &T {
    fn write_into<S: ElementSink>(self, sink: &mut S, element: &mut UiElement) -> bool {
        let text = self.as_ref();
        text.is_empty() || sink.write_text(element, text)
    }
}

impl TextSource for u32 {
    fn write_into<S: ElementSink>(self, sink: &mut S, element: &mut UiElement) -> bool {
        sink.write_text_u32(element, self)
    }
}

impl TextSource for fmt::Arguments<'_> {
    fn write_into<S: ElementSink>(self, sink: &mut S, element: &mut UiElement) -> bool {
        sink.write_text_fmt(element, self)
    }
}

impl<'a, A: Into<TextPart<'a>>, B: Into<TextPart<'a>>> TextSource for (A, B) {
    fn write_into<S: ElementSink>(self, sink: &mut S, element: &mut UiElement) -> bool {
        sink.write_text_parts(element, &[self.0.into(), self.1.into()])
    }
}

impl<'a, A: Into<TextPart<'a>>, B: Into<TextPart<'a>>, C: Into<TextPart<'a>>> TextSource
    for (A, B, C)
{
    fn write_into<S: ElementSink>(self, sink: &mut S, element: &mut UiElement) -> bool {
        sink.write_text_parts(element, &[self.0.into(), self.1.into(), self.2.into()])
    }
}

impl<'a, A: Into<TextPart<'a>>, B: Into<TextPart<'a>>, C: Into<TextPart<'a>>, D: Into<TextPart<'a>>>
    TextSource for (A, B, C, D)
{
    fn write_into<S: ElementSink>(self, sink: &mut S, element: &mut UiElement) -> bool {
        let parts = [self.0.into(), self.1.into(), self.2.into(), self.3.into()];
        sink.write_text_parts(element, &parts)
    }
}

#[derive(Copy, Clone)]
pub enum TextPart<'a> {
    Str(&'a str),
    U32(u32),
}

impl<'a> From<&'a str> for TextPart<'a> {
    fn from(text: &'a str) -> Self {
        Self::Str(text)
    }
}

impl From<u32> for TextPart<'_> {
    fn from(value: u32) -> Self {
        Self::U32(value)
    }
}

#[derive(Copy, Clone)]
pub struct Style(UiElement);

impl Style {
    pub const fn new() -> Self {
        Self(UiElement {
            id: 0,
            parent_idx: 0,
            layout_flags: 0,
            text_offset: 0,
            text_len: 0,
            width: 0,
            height: 0,
            padding: [0; 4],
            font_size: 0,
            gap: 0,
            bg_color: 0,
            border_color: 0,
            text_color: 0,
            corner_radius: 0,
            border_width: 0,
            shadow_blur: 0,
        })
    }

    pub const fn row(mut self) -> Self {
        self.0.layout_flags = (self.0.layout_flags & !LAYOUT_COL) | LAYOUT_ROW;
        self
    }

    pub const fn col(mut self) -> Self {
        self.0.layout_flags = (self.0.layout_flags & !LAYOUT_ROW) | LAYOUT_COL;
        self
    }

    /// Breaks a row or a text into lines at the width of the element. Without `expand_w` the element is as wide as its content on one line, up to the width of the parent.
    pub const fn wrap(mut self) -> Self {
        self.0.layout_flags |= LAYOUT_WRAP;
        self
    }

    /// Places the children in columns as wide as the first child, as many as the width holds, each child in the shortest column. A child with both `w` and `expand_w` takes `w` as the narrowest column, and the columns share the whole width.
    pub const fn masonry(mut self) -> Self {
        self.0.layout_flags =
            (self.0.layout_flags & !LAYOUT_COL) | LAYOUT_ROW | LAYOUT_WRAP | LAYOUT_MASONRY;
        self
    }

    pub const fn no_select(mut self) -> Self {
        self.0.layout_flags |= LAYOUT_NO_SELECT;
        self
    }

    /// Shares the width left in a row equally with the other `expand_w` children and fills the width of any other parent. A width set with `w` is the smallest the element gets. In a masonry a child with `w` fills its column.
    pub const fn expand_w(mut self) -> Self {
        self.0.layout_flags |= LAYOUT_EXPAND_W;
        self
    }

    pub const fn expand_h(mut self) -> Self {
        self.0.layout_flags |= LAYOUT_EXPAND_H;
        self
    }

    /// Centers the children along the main axis. A wrapping row centers each line, and a masonry centers its block of columns.
    pub const fn center_main(mut self) -> Self {
        self.0.layout_flags |= ALIGN_CENTER_MAIN;
        self
    }

    /// Centers each child across the main axis. In a wrapping row the child is centered in the height of its line.
    pub const fn center_cross(mut self) -> Self {
        self.0.layout_flags |= ALIGN_CENTER_CROSS;
        self
    }

    pub const fn overlay(mut self) -> Self {
        self.0.layout_flags |= LAYOUT_OVERLAY;
        self
    }

    pub const fn anchor_right(mut self) -> Self {
        self.0.layout_flags |= ANCHOR_RIGHT;
        self
    }

    pub const fn anchor_bottom(mut self) -> Self {
        self.0.layout_flags |= ANCHOR_BOTTOM;
        self
    }

    pub const fn anchor_center_x(mut self) -> Self {
        self.0.layout_flags |= ANCHOR_CENTER_X;
        self
    }

    pub const fn anchor_center_y(mut self) -> Self {
        self.0.layout_flags |= ANCHOR_CENTER_Y;
        self
    }

    pub const fn anchor_center(mut self) -> Self {
        self.0.layout_flags |= ANCHOR_CENTER_X | ANCHOR_CENTER_Y;
        self
    }

    pub const fn w(mut self, px: u16) -> Self {
        self.0.width = px;
        self.0.layout_flags &= !LAYOUT_WIDTH_PERMILLE;
        self
    }

    /// Sets the width in thousandths of the inner width of the parent. In a parent with no width and no `expand_w`, it is a share of the width the other children give that parent.
    pub const fn w_permille(mut self, permille: u16) -> Self {
        self.0.width = permille;
        self.0.layout_flags |= LAYOUT_WIDTH_PERMILLE;
        self
    }

    pub const fn h(mut self, px: u16) -> Self {
        self.0.height = px;
        self
    }

    pub const fn pad(mut self, px: u16) -> Self {
        self.0.padding = [px; 4];
        self
    }

    pub const fn pad_xy(mut self, x: u16, y: u16) -> Self {
        self.0.padding = [y, x, y, x];
        self
    }

    pub const fn gap(mut self, px: u16) -> Self {
        self.0.gap = px;
        self
    }

    pub const fn font(mut self, px: u16) -> Self {
        self.0.font_size = px;
        self
    }

    pub const fn bg(mut self, rgba: u32) -> Self {
        self.0.bg_color = rgba;
        self
    }

    pub const fn border(mut self, rgba: u32, px: u8) -> Self {
        self.0.border_color = rgba;
        self.0.border_width = px;
        self
    }

    pub const fn text_color(mut self, rgba: u32) -> Self {
        self.0.text_color = rgba;
        self
    }

    pub const fn radius(mut self, px: u16) -> Self {
        self.0.corner_radius = px;
        self
    }

    pub const fn shadow(mut self, px: u8) -> Self {
        self.0.shadow_blur = px;
        self
    }

    pub const fn id(mut self, id: u64) -> Self {
        self.0.id = id;
        self
    }
}

impl Default for Style {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Copy, Clone)]
pub struct Response {
    pub hovered: bool,
    pub clicked: bool,
    pub focused: bool,
    pub edited: bool,
    pub submitted: bool,
}

pub struct Theme {
    pub bg: u32,
    pub surface: u32,
    pub surface_hover: u32,
    pub surface_active: u32,
    pub border: u32,
    pub text: u32,
    pub text_muted: u32,
    pub primary: u32,
    pub primary_hover: u32,
    pub primary_active: u32,
    pub on_primary: u32,
    pub success: u32,
    pub warning: u32,
    pub danger: u32,
}

impl Theme {
    pub const MOCHA: Self = Self {
        bg: MOCHA_CRUST,
        surface: MOCHA_BASE,
        surface_hover: MOCHA_SURFACE0,
        surface_active: MOCHA_SURFACE1,
        border: MOCHA_SURFACE2,
        text: MOCHA_TEXT,
        text_muted: MOCHA_SUBTEXT0,
        primary: MOCHA_BLUE,
        primary_hover: MOCHA_LAVENDER,
        primary_active: MOCHA_SAPPHIRE,
        on_primary: MOCHA_CRUST,
        success: MOCHA_GREEN,
        warning: MOCHA_YELLOW,
        danger: MOCHA_RED,
    };

    pub fn pick_tone_color(&self, tone: Tone) -> u32 {
        match tone {
            Tone::Neutral => self.text_muted,
            Tone::Info => self.primary,
            Tone::Success => self.success,
            Tone::Warning => self.warning,
            Tone::Danger => self.danger,
        }
    }
}

#[derive(Copy, Clone)]
pub enum Variant {
    Primary,
    Secondary,
    Ghost,
}

#[derive(Copy, Clone, PartialEq, Eq)]
pub enum Tone {
    Neutral,
    Info,
    Success,
    Warning,
    Danger,
}

/// FNV-1a 64 of `name`, with 0 mapped to 1 because the Host hit tests only elements whose id is not 0.
/// Ids are global within a frame, and two elements with the same id share hover and click.
pub const fn id(name: &str) -> u64 {
    replace_zero(hash_fnv1a_64(FNV64_OFFSET_BASIS, name.as_bytes()))
}

/// Ids are global within a frame, and two elements with the same id share hover and click.
#[inline]
pub const fn id_idx(name: &str, idx: u32) -> u64 {
    let hash = hash_fnv1a_64(FNV64_OFFSET_BASIS, name.as_bytes());
    replace_zero((hash ^ idx as u64).wrapping_mul(FNV64_PRIME))
}

pub const fn id_mix(parent_id: u64, child_id: u64) -> u64 {
    replace_zero(hash_fnv1a_64(parent_id, &child_id.to_le_bytes()))
}

pub const fn with_alpha(rgba: u32, alpha: u8) -> u32 {
    (rgba & 0xFFFF_FF00) | alpha as u32
}

pub const fn calculate_pill_label_width(width: u16, active: bool, has_dot: bool) -> u16 {
    let mut taken = 2 * PILL_PADDING;
    if active || width >= PILL_LABEL_MIN_WIDTH {
        taken += PILL_GAP + PILL_CLOSE_SIZE;
    }
    if has_dot {
        taken += PILL_DOT_SIZE + PILL_GAP;
    }
    width.saturating_sub(taken)
}

pub const fn pick_icon_text(icon: char) -> &'static str {
    match icon {
        ICON_CLOSE => "\u{E000}",
        ICON_MENU => "\u{E001}",
        ICON_RELOAD => "\u{E002}",
        ICON_SPLIT => "\u{E003}",
        ICON_DEVTOOLS => "\u{E004}",
        ICON_WARNING => "\u{E005}",
        ICON_NEW_VIEW => "\u{E006}",
        _ => "",
    }
}

const fn hash_fnv1a_64(mut hash: u64, bytes: &[u8]) -> u64 {
    let mut i = 0;
    while i < bytes.len() {
        hash ^= bytes[i] as u64;
        hash = hash.wrapping_mul(FNV64_PRIME);
        i += 1;
    }
    hash
}

const fn replace_zero(hash: u64) -> u64 {
    if hash == 0 { 1 } else { hash }
}

const fn blend_opaque(base: u32, tint: u32, alpha: u8) -> u32 {
    let alpha = alpha as u32;
    let mut blended = 0xFF;
    let mut shift = 8;
    while shift < 32 {
        let tint_channel = (tint >> shift) & 0xFF;
        let base_channel = (base >> shift) & 0xFF;
        let channel = (tint_channel * alpha + base_channel * (255 - alpha) + 127) / 255;
        blended |= channel << shift;
        shift += 8;
    }
    blended
}

fn clamp_to_u16(value: i32) -> u16 {
    u16::try_from(value.max(0)).unwrap_or(u16::MAX)
}

#[cfg(test)]
mod tests {
    extern crate std;

    use std::vec::Vec;

    use super::*;

    const INDEXED_NAMES: [&str; 2] = ["open", "hide"];
    const INDEX_COUNT: u32 = 10_000;

    // Catches an id_idx that maps two indices or two names with the same index to one id, or returns the id 0 that the Host never hit tests.
    #[test]
    fn id_idx_gives_every_name_and_index_its_own_nonzero_id() {
        let mut ids: Vec<u64> = INDEXED_NAMES
            .iter()
            .flat_map(|name| (0..INDEX_COUNT).map(|idx| id_idx(name, idx)))
            .collect();
        assert!(ids.iter().all(|&id| id != 0));
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), INDEXED_NAMES.len() * INDEX_COUNT as usize);
    }
}
