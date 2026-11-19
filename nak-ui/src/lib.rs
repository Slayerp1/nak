//! Immediate mode UI builder shared by `rv32im` guests and the host shell.
//! Emits flat `UiElement` trees with their text or pixel slices and their ext records through `ElementSink` without allocation, while gating host text input helpers behind `HostSink`.
#![no_std]
#![forbid(unsafe_code)]

use core::fmt;

use nak_abi::{
    ALIGN_CENTER_CROSS, ALIGN_CENTER_MAIN, ANCHOR_BOTTOM, ANCHOR_CENTER_X, ANCHOR_CENTER_Y,
    ANCHOR_RIGHT, DISABLED_ID, EXT_ACTIVE_FIELDS_SHIFT, EXT_ACTIVE_PAINT, EXT_HOVER_FIELDS_SHIFT,
    EXT_HOVER_PAINT, EXT_PAINT_BG, EXT_PAINT_BLOCK_WORDS, EXT_PAINT_BORDER_COLOR,
    EXT_PAINT_BORDER_WIDTH, EXT_PAINT_RADIUS, EXT_PAINT_SHADOW, EXT_PAINT_TEXT_COLOR, EXT_SIZING,
    EXT_SIZING_BLOCK_WORDS, FRAME_HOVER_IDS, FRAME_INPUT_TEXT_EDITED, FRAME_INPUT_TEXT_SUBMITTED,
    FrameContext, ICON_CLOSE, ICON_DEVTOOLS, ICON_LICENSES, ICON_MENU, ICON_NEW_VIEW, ICON_RELOAD,
    ICON_SETTINGS, ICON_SPLIT, ICON_WARNING, LAYOUT_COL, LAYOUT_EXPAND_H, LAYOUT_EXPAND_W,
    LAYOUT_MASONRY, LAYOUT_NO_SELECT, LAYOUT_OVERLAY, LAYOUT_RGBA_BUFFER, LAYOUT_ROW,
    LAYOUT_TEXT_INPUT, LAYOUT_WIDTH_PERMILLE, LAYOUT_WRAP, MAX_EXT_RECORD_WORDS, TextBufferRef,
    UiElement, count_ext_record_words,
};

pub const BADGE_FONT_SIZE: u16 = 14;
pub const BADGE_PADDING_X: u16 = 8;
pub const BUTTON_HEIGHT: u16 = 32;
pub const DISABLED_ALPHA: u8 = 0x60;
pub const ICON_FONT_SIZE: u16 = 20;
pub const KV_FONT_SIZE: u16 = 16;
pub const PILL_FONT_SIZE: u16 = 16;
pub const PILL_MIN_WIDTH: u16 = 2 * PILL_PADDING + PILL_CLOSE_SIZE;
pub const SELECTION_COLOR: u32 = with_alpha(MOCHA_BLUE, SELECTION_ALPHA);
pub const U32_DIGITS: usize = 10;
const FNV64_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
const FNV64_PRIME: u64 = 0x0000_0100_0000_01b3;
const TEXT_FIELD_PADDING: u16 = 10;
const TEXT_FIELD_FONT_SIZE: u16 = 16;
const TEXT_AREA_PADDING_Y: u16 = 6;
const KV_KEY_WIDTH: u16 = 120;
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
const SELECTABLE_PILL_PADDING_X: u16 = 14;
const SELECTABLE_PILL_RADIUS: u16 = 7;
const PILL_GROUP_SPACING: u16 = 3;
const PILL_GROUP_RADIUS: u16 = 10;
const SELECTION_ALPHA: u8 = 0x55;
const PANEL_RADIUS: u16 = 8;
const TRANSPARENT: u32 = 0x0000_0000;
const MOCHA_CRUST: u32 = 0x1111_1BFF;
const MOCHA_MANTLE: u32 = 0x1818_25FF;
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
const PRIMARY_PAINT: usize = 0;
const SURFACE_PAINT: usize = 1;
const TOGGLE_ON_PAINT: usize = 2;
const TOGGLE_OFF_PAINT: usize = 3;
const COMPONENT_PAINTS: usize = 4;
const PAINT_FIELDS: u32 = EXT_PAINT_BG
    | EXT_PAINT_BORDER_COLOR
    | EXT_PAINT_TEXT_COLOR
    | EXT_PAINT_RADIUS
    | EXT_PAINT_BORDER_WIDTH
    | EXT_PAINT_SHADOW;
const BUTTON_STYLE: Style = Style::new()
    .center_main()
    .center_cross()
    .no_select()
    .h(BUTTON_HEIGHT)
    .pad_xy(12, 0)
    .font(14)
    .radius(6);
const _: () = assert!(size_of::<Style>() == size_of::<UiElement>());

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
    hover_wake_requested: bool,
    hover_ids: [u64; FRAME_HOVER_IDS],
    clicked_id: u64,
    focused_id: u64,
    input_flags: u32,
    requested_focus: u64,
    component_paints: [u32; COMPONENT_PAINTS],
    painted_theme: &'static Theme,
}

impl<S: ElementSink> Ui<S> {
    pub fn new(sink: S, frame: &FrameContext) -> Self {
        let theme = &Theme::MOCHA;
        Self {
            theme,
            sink,
            count: 0,
            current_parent: 0,
            overflow: false,
            redraw_requested: false,
            redraw_at_us: 0,
            capture_requested: false,
            hover_wake_requested: false,
            hover_ids: frame.hover_ids,
            clicked_id: frame.clicked_id,
            focused_id: frame.focused_id,
            input_flags: frame.input_flags,
            requested_focus: 0,
            component_paints: [0; COMPONENT_PAINTS],
            painted_theme: theme,
        }
    }

    /// The root scrolls vertically by itself, and no other container scrolls.
    #[inline]
    pub fn container(
        &mut self,
        style: impl IntoStyle,
        children: impl FnOnce(&mut Self),
    ) -> Response {
        let index = self.count;
        let response = self.element(style);
        let parent = self.current_parent;
        self.current_parent = index;
        children(self);
        self.current_parent = parent;
        response
    }

    #[inline]
    pub fn element(&mut self, style: impl IntoStyle) -> Response {
        let element = self.build_element(style);
        self.emit(element)
    }

    /// In a guest a `&str` is written as its address and has to live until `render()` returns, `text_copy` takes text from the stack, a number or `format_args!` is written into the arena, and every part of a tuple such as `("clicks: ", clicks)` is copied into the arena, a `&str` from the stack included.
    #[inline]
    pub fn text(&mut self, style: impl IntoStyle, text: impl TextSource) -> Response {
        let mut element = self.build_element(style);
        if !self.overflow && !text.write_into(&mut self.sink, &mut element) {
            self.overflow = true;
        }
        self.emit(element)
    }

    pub fn text_copy(&mut self, style: impl IntoStyle, text: &str) -> Response {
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
        style: impl IntoStyle,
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

    /// Writes the record of `style` into the ext table of the frame and returns a `Style` that names it. Called once before a loop, it gives every element of the loop its paint and its bounds with no write per element.
    #[inline(always)]
    pub fn bake(&mut self, style: Style<Ext>) -> Style {
        let Style { element, ext } = style;
        let base_ext_idx = element.ext_idx();
        let has_bounds = (ext.min_w | ext.max_w | ext.min_h | ext.max_h) != 0;
        let ext_idx = if base_ext_idx == 0 && !has_bounds {
            let hover = ext.hover.unwrap_or(Paint::NONE);
            let active = ext.active.unwrap_or(Paint::NONE);
            self.write_paint(hover, active, true)
        } else {
            let merged = merge_ext_record(self.sink.ext_table(), base_ext_idx, ext);
            match merged.words.get(..merged.len) {
                Some(record) if !record.is_empty() && !self.overflow => self.sink.write_ext(record),
                _ => 0,
            }
        };
        Style { element, ext: () }.ext(ext_idx)
    }

    pub fn button(&mut self, id: u64, label: &str, variant: Variant) -> Response {
        let style = self.style_button(id, variant);
        self.text(style, label)
    }

    pub fn icon_button(&mut self, id: u64, icon: char) -> Response {
        let style = self.style_icon_button(id);
        self.text(style, pick_icon_text(icon))
    }

    pub fn kv_row(&mut self, key: &str, value: impl TextSource) {
        let color = self.theme.text;
        self.kv_row_colored(key, value, color);
    }

    pub fn kv_row_colored(&mut self, key: &str, value: impl TextSource, color: u32) {
        self.write_kv_row(Style::new(), key, |ui| {
            let value_style = Style::new()
                .wrap()
                .expand_w()
                .font(KV_FONT_SIZE)
                .text_color(color);
            ui.text(value_style, value);
        });
    }

    pub fn kv_row_with(&mut self, key: &str, value: impl FnOnce(&mut Self)) {
        self.write_kv_row(Style::new().center_cross(), key, value);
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
        let pill = BUTTON_STYLE
            .id(id)
            .row()
            .w(width)
            .pad_xy(PILL_PADDING, 0)
            .gap(PILL_GAP);
        let pill = if active {
            pill.bg(theme.surface)
        } else {
            self.bake(pill.hover(Paint::new().bg(theme.surface_hover)))
        };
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
                ui.element(dot);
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

    pub fn text_field(
        &mut self,
        id: u64,
        buffer: impl Into<TextBufferRef>,
        placeholder: &str,
    ) -> Response {
        self.text_input(self.style_text_field(id), buffer, placeholder)
    }

    /// Enter writes a line break here, and Ctrl+Enter submits.
    pub fn text_area(
        &mut self,
        id: u64,
        buffer: impl Into<TextBufferRef>,
        placeholder: &str,
    ) -> Response {
        self.text_input(self.style_text_area(id), buffer, placeholder)
    }

    /// Writes a text input over `buffer` with a style from `style_text_field` or `style_text_area`, which the Host edits between two frames, with `placeholder` shown while the buffer is empty and the field has no focus.
    /// The field needs an `id` other than 0 that no other field of the frame has. The Host refuses a frame that breaks this, so a text input has no disabled form.
    pub fn text_input(
        &mut self,
        style: impl IntoStyle,
        buffer: impl Into<TextBufferRef>,
        placeholder: &str,
    ) -> Response {
        self.write_text_input(style, buffer.into(), placeholder)
    }

    pub fn text_field_copy(&mut self, style: impl IntoStyle, text: &str) -> Response
    where
        S: HostSink,
    {
        let mut style = style.into_style(self);
        style.element.layout_flags |= LAYOUT_TEXT_INPUT;
        self.text(style, text)
    }

    pub fn overlay_at(&mut self, x: i32, y: i32, children: impl FnOnce(&mut Self)) {
        self.container(Style::new().overlay().col(), |ui| {
            ui.element(Style::new().h(clamp_to_u16(y)));
            ui.container(Style::new().row(), |ui| {
                ui.element(Style::new().w(clamp_to_u16(x)));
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
        self.element(Style::new().expand_w().h(1).bg(self.theme.border));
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
            .id(child_id(backdrop_id, MODAL_PANEL));
        self.container(backdrop, |ui| {
            ui.container(panel, children);
        })
    }

    pub fn toggle(&mut self, id: u64, label: &str, on: bool) -> Response {
        let theme = self.theme;
        let (row_id, ext_idx, [track_bg, knob_bg, label_color]) = if id == 0 {
            (DISABLED_ID, 0, pick_disabled_toggle_colors(theme, on))
        } else {
            let [track_bg, knob_bg, hover_bg, active_bg] = pick_toggle_colors(theme, on);
            let slot = if on {
                TOGGLE_ON_PAINT
            } else {
                TOGGLE_OFF_PAINT
            };
            let hover = Paint::new().bg(hover_bg);
            let ext_idx = self.declare_component_paint(slot, hover, Paint::new().bg(active_bg));
            (id, ext_idx, [track_bg, knob_bg, theme.text])
        };
        let row = Style::new()
            .row()
            .center_cross()
            .gap(8)
            .no_select()
            .id(row_id);
        self.container(row, |ui| {
            let track = Style::new()
                .w(40)
                .h(22)
                .pad(3)
                .radius(11)
                .bg(track_bg)
                .ext(ext_idx);
            ui.container(track, |ui| {
                let knob = Style::new()
                    .overlay()
                    .anchor_center_y()
                    .w(16)
                    .h(16)
                    .radius(8)
                    .bg(knob_bg);
                ui.element(if on { knob.anchor_right() } else { knob });
            });
            if !label.is_empty() {
                ui.text(Style::new().font(16).text_color(label_color), label);
            }
        })
    }

    pub fn selectable_pill(&mut self, id: u64, label: &str, selected: bool) -> Response {
        let style = self.style_selectable_pill(id, selected);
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
            ui.element(fill);
        });
    }

    /// For a button of another size, `let style = ui.style_button(id, variant).h(24).pad_xy(8, 0).font(12)` and then `ui.text(style, label)`.
    /// The Host paints the hover and the pressed `bg` of the variant, and `.hover(Paint::NONE)` and `.active(Paint::NONE)` remove them from a button with another `bg`.
    /// An `id` of 0 gives a disabled button of the same size in the colors of its variant at `DISABLED_ALPHA`. The Host shows no hover, no pressed paint and no `Pointer` over it, and a press on it clicks nothing, the card around it included.
    pub fn style_button(&mut self, id: u64, variant: Variant) -> Style {
        let theme = self.theme;
        if id == 0 {
            return style_disabled_button(theme, variant);
        }
        let [rest_bg, hover_bg, active_bg] = match variant {
            Variant::Primary => [theme.primary, theme.primary_hover, theme.primary_active],
            Variant::Secondary => [theme.surface, theme.surface_hover, theme.surface_active],
            Variant::Ghost => [TRANSPARENT, theme.surface_hover, theme.surface_active],
        };
        let slot = match variant {
            Variant::Primary => PRIMARY_PAINT,
            Variant::Secondary | Variant::Ghost => SURFACE_PAINT,
        };
        let hover = Paint::new().bg(hover_bg);
        let ext_idx = self.declare_component_paint(slot, hover, Paint::new().bg(active_bg));
        let style = BUTTON_STYLE.id(id).bg(rest_bg).ext(ext_idx);
        match variant {
            Variant::Primary => style.text_color(theme.on_primary),
            Variant::Secondary => style.text_color(theme.text).border(theme.border, 1),
            Variant::Ghost => style.text_color(theme.text),
        }
    }

    pub fn style_icon_button(&mut self, id: u64) -> Style {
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

    pub fn style_pill_group(&self) -> Style {
        Style::new()
            .row()
            .wrap()
            .center_cross()
            .gap(PILL_GROUP_SPACING)
            .pad(PILL_GROUP_SPACING)
            .radius(PILL_GROUP_RADIUS)
            .bg(self.theme.bg)
            .border(self.theme.surface_active, 1)
    }

    pub fn style_selectable_pill(&mut self, id: u64, selected: bool) -> Style {
        let variant = if selected {
            Variant::Primary
        } else {
            Variant::Ghost
        };
        self.style_button(id, variant)
            .pad_xy(SELECTABLE_PILL_PADDING_X, 0)
            .radius(SELECTABLE_PILL_RADIUS)
            .font(KV_FONT_SIZE)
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

    /// Whether the pointer is over the element `id` or over an element inside it. Reading it asks the Host to call `render()` again whenever the element under the pointer changes, so a hover that only changes how an element looks goes into `Style::hover`, which costs no `render()`.
    /// The Host sends the id under the pointer and the ids of up to `FRAME_HOVER_IDS - 1` ancestors, so an element with more ids between it and the pointer reads false.
    #[inline]
    pub fn is_hovered(&mut self, id: u64) -> bool {
        self.hover_wake_requested = true;
        id != 0 && self.hover_ids.contains(&id)
    }

    pub fn has_requested_hover_wake(&self) -> bool {
        self.hover_wake_requested
    }

    #[inline]
    pub fn respond(&self, id: u64) -> Response {
        let focused = id != 0 && id == self.focused_id;
        Response {
            clicked: id != 0 && id == self.clicked_id,
            focused,
            edited: focused && self.input_flags & FRAME_INPUT_TEXT_EDITED != 0,
            submitted: focused && self.input_flags & FRAME_INPUT_TEXT_SUBMITTED != 0,
        }
    }

    pub fn element_count(&self) -> u32 {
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

    pub fn requested_redraw_at(&self) -> u64 {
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

    pub fn requested_focus(&self) -> u64 {
        self.requested_focus
    }

    pub fn into_sink(self) -> S {
        self.sink
    }

    fn write_kv_row(&mut self, row: Style, key: &str, value: impl FnOnce(&mut Self)) {
        self.container(row.row().expand_w().gap(8), |ui| {
            let key_style = Style::new()
                .w(KV_KEY_WIDTH)
                .font(KV_FONT_SIZE)
                .text_color(ui.theme.text_muted);
            ui.text(key_style, key);
            value(ui);
        });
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

    fn write_text_input(
        &mut self,
        style: impl IntoStyle,
        buffer: TextBufferRef,
        placeholder: &str,
    ) -> Response {
        let mut style = style.into_style(self);
        style.element.layout_flags |= LAYOUT_TEXT_INPUT;
        style.element.text_offset = buffer.address();
        style.element.text_len = buffer.capacity();
        let shows_placeholder = buffer.is_empty() && style.element.id != self.focused_id;
        let mut hint = Style::new()
            .overlay()
            .font(TEXT_FIELD_FONT_SIZE)
            .text_color(self.theme.text_muted);
        if style.element.layout_flags & LAYOUT_WRAP == 0 {
            hint = hint.anchor_center_y();
        }
        self.container(style, |ui| {
            if shows_placeholder {
                ui.text(hint, placeholder);
            }
        })
    }

    #[inline]
    fn build_element(&mut self, style: impl IntoStyle) -> UiElement {
        let style = style.into_style(self);
        UiElement {
            parent_idx: if self.count == 0 {
                u32::MAX
            } else {
                self.current_parent
            },
            ..style.element
        }
    }

    // @PERF The paint of a component is written at the first element of a frame that needs it and every later one takes it with one load, so a frame with no button and no toggle keeps an empty ext table
    // @INVARIANT A guest that sets another theme between two components gets the paints of that theme, because the kept indices belong to the theme they were written for
    #[inline(always)]
    fn declare_component_paint(&mut self, slot: usize, hover: Paint, active: Paint) -> u32 {
        let has_theme = core::ptr::eq(self.theme, self.painted_theme);
        let ext_idx = self.component_paints[slot];
        if has_theme && ext_idx != 0 {
            return ext_idx;
        }
        // @PERF The reset for another theme sits in this cold branch, because ahead of the hit test it cost 12 instructions on every button of the dashboard
        core::hint::cold_path();
        if !has_theme {
            self.painted_theme = self.theme;
            self.component_paints = [0; COMPONENT_PAINTS];
        }
        let ext_idx = self.write_paint(hover, active, false);
        self.component_paints[slot] = ext_idx;
        ext_idx
    }

    // @PERF Joins its caller and reaches the sink with no call that takes the Ui, because a call with the Ui inside a loop of the guest keeps the fields of the Ui in memory for every element of that loop
    // @PERF A paint the guest writes on a Style that names no record and sets no bound finds its record with no call for every element of a loop, and a component leaves the search to the call that writes its paint once per frame, because the search at every site of a component took a frame with two kinds of button per card from 4.66 M to 7.81 M instructions
    #[inline(always)]
    fn write_paint(&mut self, hover: Paint, active: Paint, finds_inline: bool) -> u32 {
        if (hover.fields | active.fields) == 0 {
            return 0;
        }
        let hover_mask = EXT_HOVER_PAINT | hover.fields << EXT_HOVER_FIELDS_SHIFT;
        let active_mask = EXT_ACTIVE_PAINT | active.fields << EXT_ACTIVE_FIELDS_SHIFT;
        let [h0, h1, h2, h3] = hover.block;
        let [a0, a1, a2, a3] = active.block;
        let (record, len) = match (hover.fields != 0, active.fields != 0) {
            (true, true) => (
                [hover_mask | active_mask, h0, h1, h2, h3, a0, a1, a2, a3],
                9,
            ),
            (true, false) => ([hover_mask, h0, h1, h2, h3, 0, 0, 0, 0], 5),
            _ => ([active_mask, a0, a1, a2, a3, 0, 0, 0, 0], 5),
        };
        let record = &record[..len];
        if finds_inline {
            let ext_idx = self.sink.find_ext_idx(record);
            if ext_idx != 0 {
                return ext_idx;
            }
            core::hint::cold_path();
        }
        if self.overflow {
            0
        } else {
            self.sink.write_ext(record)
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

    /// The words of the ext table of the frame, whole records one after another.
    fn ext_table(&self) -> &[u32];

    /// The `ext_idx` of the record of the ext table equal to `record`, or 0 when the table holds none.
    fn find_ext_idx(&self, record: &[u32]) -> u32;

    /// Writes an ext record into the ext table, or finds an equal one there, and returns its `ext_idx`, or 0 when the record found no room.
    fn write_ext(&mut self, record: &[u32]) -> u32;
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
pub struct Style<E = ()> {
    element: UiElement,
    ext: E,
}

impl Style {
    pub const fn new() -> Self {
        Self {
            element: UiElement {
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
            },
            ext: (),
        }
    }
}

impl<E: Copy> Style<E> {
    pub const fn row(mut self) -> Self {
        self.element.layout_flags = (self.element.layout_flags & !LAYOUT_COL) | LAYOUT_ROW;
        self
    }

    pub const fn col(mut self) -> Self {
        self.element.layout_flags = (self.element.layout_flags & !LAYOUT_ROW) | LAYOUT_COL;
        self
    }

    /// Breaks a row or a text into lines at the width of the element. Without `expand_w` the element is as wide as its content on one line, up to the width of the parent.
    /// The lines of a row start at its top. In a row taller than its lines they stay there, so a row with a `min_h` that wants its lines in the middle sits inside a parent that centers it.
    pub const fn wrap(mut self) -> Self {
        self.element.layout_flags |= LAYOUT_WRAP;
        self
    }

    /// Places the children in columns as wide as the first child, as many as the width holds, each child in the shortest column. A child with `expand_w` and a `w` or a `min_w` takes it as the narrowest column, and the columns share the whole width, also past the `max_w` of a child.
    pub const fn masonry(mut self) -> Self {
        self.element.layout_flags =
            (self.element.layout_flags & !LAYOUT_COL) | LAYOUT_ROW | LAYOUT_WRAP | LAYOUT_MASONRY;
        self
    }

    pub const fn no_select(mut self) -> Self {
        self.element.layout_flags |= LAYOUT_NO_SELECT;
        self
    }

    /// Shares the width left in a row equally with the other `expand_w` children. Fills the width of a column, and an overlay fills the width of its parent. A width set with `w` is the smallest the element gets.
    /// A wrapping row breaks its lines at the `w`, the `min_w` or the content width of each child. A wrapping text or a text field with no `w` and no `min_w` takes a whole line, up to its `max_w`. The width left on each line goes to its `expand_w` children.
    /// In a masonry a child with `w` or `min_w` fills its column.
    pub const fn expand_w(mut self) -> Self {
        self.element.layout_flags |= LAYOUT_EXPAND_W;
        self
    }

    /// Shares the height left in a column equally with the other `expand_h` children. Fills the height of a row, and an overlay fills the height of its parent. In a wrapping row the element fills the height of its line.
    pub const fn expand_h(mut self) -> Self {
        self.element.layout_flags |= LAYOUT_EXPAND_H;
        self
    }

    /// Centers the children along the main axis. A wrapping row centers each line, and a masonry centers its block of columns.
    pub const fn center_main(mut self) -> Self {
        self.element.layout_flags |= ALIGN_CENTER_MAIN;
        self
    }

    /// Centers each child across the main axis. In a wrapping row the child is centered in the height of its line.
    pub const fn center_cross(mut self) -> Self {
        self.element.layout_flags |= ALIGN_CENTER_CROSS;
        self
    }

    pub const fn overlay(mut self) -> Self {
        self.element.layout_flags |= LAYOUT_OVERLAY;
        self
    }

    pub const fn anchor_right(mut self) -> Self {
        self.element.layout_flags |= ANCHOR_RIGHT;
        self
    }

    pub const fn anchor_bottom(mut self) -> Self {
        self.element.layout_flags |= ANCHOR_BOTTOM;
        self
    }

    pub const fn anchor_center_x(mut self) -> Self {
        self.element.layout_flags |= ANCHOR_CENTER_X;
        self
    }

    pub const fn anchor_center_y(mut self) -> Self {
        self.element.layout_flags |= ANCHOR_CENTER_Y;
        self
    }

    pub const fn anchor_center(mut self) -> Self {
        self.element.layout_flags |= ANCHOR_CENTER_X | ANCHOR_CENTER_Y;
        self
    }

    pub const fn w(mut self, px: u16) -> Self {
        self.element.width = px;
        self.element.layout_flags &= !LAYOUT_WIDTH_PERMILLE;
        self
    }

    /// Sets the width in thousandths of the inner width of the parent. In a parent with no width and no `expand_w`, it is a share of the width the other children give that parent.
    pub const fn w_permille(mut self, permille: u16) -> Self {
        self.element.width = permille;
        self.element.layout_flags |= LAYOUT_WIDTH_PERMILLE;
        self
    }

    pub const fn h(mut self, px: u16) -> Self {
        self.element.height = px;
        self
    }

    pub const fn pad(mut self, px: u16) -> Self {
        self.element.padding = [px; 4];
        self
    }

    pub const fn pad_xy(mut self, x: u16, y: u16) -> Self {
        self.element.padding = [y, x, y, x];
        self
    }

    pub const fn gap(mut self, px: u16) -> Self {
        self.element.gap = px;
        self
    }

    pub const fn font(mut self, px: u16) -> Self {
        self.element.font_size = px;
        self
    }

    pub const fn bg(mut self, rgba: u32) -> Self {
        self.element.bg_color = rgba;
        self
    }

    pub const fn border(mut self, rgba: u32, px: u8) -> Self {
        self.element.border_color = rgba;
        self.element.border_width = px;
        self
    }

    pub const fn text_color(mut self, rgba: u32) -> Self {
        self.element.text_color = rgba;
        self
    }

    pub const fn radius(mut self, px: u16) -> Self {
        self.element.corner_radius = px;
        self
    }

    pub const fn shadow(mut self, px: u8) -> Self {
        self.element.shadow_blur = px;
        self
    }

    pub const fn id(mut self, id: u64) -> Self {
        self.element.id = id;
        self
    }
}

// Stable Rust has no const trait methods (`const_trait_impl`), so a const fn cannot call a method of `E`, and the six builders of the record are written for `Style<Ext>` and again for `Style`
impl Style<Ext> {
    pub const fn hover(mut self, paint: Paint) -> Self {
        self.ext.hover = Some(paint);
        self
    }

    pub const fn active(mut self, paint: Paint) -> Self {
        self.ext.active = Some(paint);
        self
    }

    pub const fn min_w(mut self, px: u16) -> Self {
        self.ext.min_w = px;
        self
    }

    pub const fn max_w(mut self, px: u16) -> Self {
        self.ext.max_w = px;
        self
    }

    pub const fn min_h(mut self, px: u16) -> Self {
        self.ext.min_h = px;
        self
    }

    pub const fn max_h(mut self, px: u16) -> Self {
        self.ext.max_h = px;
        self
    }
}

impl Style {
    /// The Host paints `paint` while the element with an id under the pointer is this element or lies inside it, and an element with no id follows its nearest ancestor with an id. Each call sets its own part of the record, the last call for a part wins, what the `Style` already names (from `style_button` or `bake`) stays, and `Paint::NONE` removes the hover.
    pub const fn hover(self, paint: Paint) -> Style<Ext> {
        self.to_ext_style().hover(paint)
    }

    /// The Host paints `paint` over the hover paint while the element is hovered and the element under the pointer is the one pressed, and shows the `Pointer` over it. What the `Style` already names stays, and `Paint::NONE` removes the pressed paint and the `Pointer` with it.
    pub const fn active(self, paint: Paint) -> Style<Ext> {
        self.to_ext_style().active(paint)
    }

    /// The Host makes the element at least `px` wide, also where its parent is narrower or its `max_w` is smaller. A bound of 0 keeps the bound the `Style` already names. A style with bounds for the elements of a loop is baked once before the loop with `Ui::bake`.
    pub const fn min_w(self, px: u16) -> Style<Ext> {
        self.to_ext_style().min_w(px)
    }

    /// The Host makes the element at most `px` wide, also when it expands or its content is wider, and its `min_w` wins where it is larger. In a row, and on each line of a wrapping row, the width a capped child leaves goes to the other expanding children. `center_main` centers what none of them takes. A bound of 0 keeps the bound the `Style` already names. A style with bounds for the elements of a loop is baked once before the loop with `Ui::bake`.
    pub const fn max_w(self, px: u16) -> Style<Ext> {
        self.to_ext_style().max_w(px)
    }

    /// The Host makes the element at least `px` tall, also where its parent is shorter or its `max_h` is smaller. A bound of 0 keeps the bound the `Style` already names. A style with bounds for the elements of a loop is baked once before the loop with `Ui::bake`.
    pub const fn min_h(self, px: u16) -> Style<Ext> {
        self.to_ext_style().min_h(px)
    }

    /// The Host makes the element at most `px` tall, also when it expands or its content is taller, and its `min_h` wins where it is larger. In a column the height a capped child leaves goes to the other expanding children, and `center_main` centers what none of them takes. A bound of 0 keeps the bound the `Style` already names. A style with bounds for the elements of a loop is baked once before the loop with `Ui::bake`.
    pub const fn max_h(self, px: u16) -> Style<Ext> {
        self.to_ext_style().max_h(px)
    }

    const fn to_ext_style(self) -> Style<Ext> {
        Style {
            element: self.element,
            ext: Ext {
                hover: None,
                active: None,
                min_w: 0,
                max_w: 0,
                min_h: 0,
                max_h: 0,
            },
        }
    }

    const fn ext(mut self, ext_idx: u32) -> Self {
        self.element.set_ext_idx(ext_idx);
        self
    }
}

impl Default for Style {
    fn default() -> Self {
        Self::new()
    }
}

/// The parts of the ext record a `Style` sets on top of the record it already names. A paint of `None` keeps the one of that record and an empty `Paint` removes it, and a bound of 0 keeps its bound.
#[derive(Copy, Clone)]
pub struct Ext {
    hover: Option<Paint>,
    active: Option<Paint>,
    min_w: u16,
    max_w: u16,
    min_h: u16,
    max_h: u16,
}

/// The fields of an element that one state replaces, and a field it does not name stays as the `Style` has it.
#[derive(Copy, Clone, Default)]
pub struct Paint {
    fields: u32,
    block: [u32; 4],
}

impl Paint {
    pub const NONE: Self = Self::new();

    pub const fn new() -> Self {
        Self {
            fields: 0,
            block: [0; 4],
        }
    }

    pub const fn bg(mut self, rgba: u32) -> Self {
        self.block[0] = rgba;
        self.fields |= EXT_PAINT_BG;
        self
    }

    pub const fn border(mut self, rgba: u32, px: u8) -> Self {
        let [radius_low, radius_high, _, shadow] = self.block[3].to_le_bytes();
        self.block[1] = rgba;
        self.block[3] = u32::from_le_bytes([radius_low, radius_high, px, shadow]);
        self.fields |= EXT_PAINT_BORDER_COLOR | EXT_PAINT_BORDER_WIDTH;
        self
    }

    pub const fn text_color(mut self, rgba: u32) -> Self {
        self.block[2] = rgba;
        self.fields |= EXT_PAINT_TEXT_COLOR;
        self
    }

    pub const fn radius(mut self, px: u16) -> Self {
        let [_, _, border_width, shadow] = self.block[3].to_le_bytes();
        let [radius_low, radius_high] = px.to_le_bytes();
        self.block[3] = u32::from_le_bytes([radius_low, radius_high, border_width, shadow]);
        self.fields |= EXT_PAINT_RADIUS;
        self
    }

    pub const fn shadow(mut self, px: u8) -> Self {
        let [radius_low, radius_high, border_width, _] = self.block[3].to_le_bytes();
        self.block[3] = u32::from_le_bytes([radius_low, radius_high, border_width, px]);
        self.fields |= EXT_PAINT_SHADOW;
        self
    }
}

/// What the builders of `Ui` build an element from, a `Style` as it is or a `Style<Ext>` whose record is written first.
pub trait IntoStyle {
    fn into_style<S: ElementSink>(self, ui: &mut Ui<S>) -> Style;
}

impl IntoStyle for Style {
    #[inline(always)]
    fn into_style<S: ElementSink>(self, _ui: &mut Ui<S>) -> Style {
        self
    }
}

impl IntoStyle for Style<Ext> {
    #[inline(always)]
    fn into_style<S: ElementSink>(self, ui: &mut Ui<S>) -> Style {
        ui.bake(self)
    }
}

#[derive(Copy, Clone)]
pub struct Response {
    pub clicked: bool,
    pub focused: bool,
    pub edited: bool,
    pub submitted: bool,
}

pub struct Theme {
    pub bg: u32,
    pub card: u32,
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
        card: MOCHA_MANTLE,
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
/// Ids are global within a frame. Two elements with the same id share the click, `is_hovered` and the pressed state, and the Host paints a declared hover on the one under the pointer.
pub const fn id(name: &str) -> u64 {
    replace_zero(hash_fnv1a_64(FNV64_OFFSET_BASIS, name.as_bytes()))
}

/// Ids are global within a frame. Two elements with the same id share the click, `is_hovered` and the pressed state, and the Host paints a declared hover on the one under the pointer.
#[inline]
pub const fn item_id(name: &str, idx: u32) -> u64 {
    let hash = hash_fnv1a_64(FNV64_OFFSET_BASIS, name.as_bytes());
    replace_zero((hash ^ idx as u64).wrapping_mul(FNV64_PRIME))
}

pub const fn child_id(parent_id: u64, id: u64) -> u64 {
    replace_zero(hash_fnv1a_64(parent_id, &id.to_le_bytes()))
}

pub const fn with_alpha(rgba: u32, alpha: u8) -> u32 {
    (rgba & 0xFFFF_FF00) | alpha as u32
}

pub const fn blend_opaque(base: u32, tint: u32, alpha: u8) -> u32 {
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
        ICON_SETTINGS => "\u{E007}",
        ICON_LICENSES => "\u{E008}",
        _ => "",
    }
}

/// The `ext_idx` of the record of `table` equal to `record`, or 0 when the table holds none. The table holds whole records, so the scan steps from one mask word to the next.
// @PERF Compares word by word, because the equality of two slices of u32 can become a memcmp call on rv32im
#[inline(always)]
pub fn find_ext_idx(table: &[u32], record: &[u32]) -> u32 {
    let mut start = 0;
    while let Some(candidate) = table.get(start..start + record.len()) {
        if candidate
            .iter()
            .zip(record)
            .all(|(word, wanted)| word == wanted)
        {
            return start as u32 + 1;
        }
        start += count_ext_record_words(candidate[0]);
    }
    0
}

/// The record a `Style<Ext>` names once merged with the record of its base, with a `len` of 0 when no component is left.
struct MergedRecord {
    words: [u32; MAX_EXT_RECORD_WORDS],
    len: usize,
}

// @PERF Takes the table and returns the record by value, because a call that takes the address of the Ui or of its sink inside a loop of the guest keeps their fields in memory for every element of that loop
#[cold]
#[inline(never)]
fn merge_ext_record(table: &[u32], base_ext_idx: u32, ext: Ext) -> MergedRecord {
    let base: &[u32] = match base_ext_idx {
        0 => &[],
        ext_idx => table.get(ext_idx as usize - 1..).unwrap_or_default(),
    };
    let base_mask = base.first().copied().unwrap_or(0);
    let base_blocks = base.get(1..).unwrap_or_default();
    let mut blocks = base_blocks
        .as_chunks::<EXT_PAINT_BLOCK_WORDS>()
        .0
        .iter()
        .copied();
    let mut words = [0; MAX_EXT_RECORD_WORDS];
    let mut len = 1;
    let mut merge_paint = |paint: Option<Paint>, component: u32, fields_shift: u32| {
        let base_paint = match base_mask & component {
            0 => Paint::NONE,
            _ => Paint {
                fields: (base_mask >> fields_shift) & PAINT_FIELDS,
                block: blocks.next().unwrap_or_default(),
            },
        };
        let paint = paint.unwrap_or(base_paint);
        if paint.fields != 0 {
            words[0] |= component | paint.fields << fields_shift;
            words[len..len + EXT_PAINT_BLOCK_WORDS].copy_from_slice(&paint.block);
            len += EXT_PAINT_BLOCK_WORDS;
        }
    };
    merge_paint(ext.hover, EXT_HOVER_PAINT, EXT_HOVER_FIELDS_SHIFT);
    merge_paint(ext.active, EXT_ACTIVE_PAINT, EXT_ACTIVE_FIELDS_SHIFT);
    let [base_width, base_height, _, _] = match base_mask & EXT_SIZING {
        0 => [0; EXT_SIZING_BLOCK_WORDS],
        _ => blocks.next().unwrap_or_default(),
    };
    let width = merge_bounds(base_width, ext.min_w, ext.max_w);
    let height = merge_bounds(base_height, ext.min_h, ext.max_h);
    if (width | height) != 0 {
        words[0] |= EXT_SIZING;
        words[len] = width;
        words[len + 1] = height;
        len += EXT_SIZING_BLOCK_WORDS;
    }
    if words[0] == 0 {
        len = 0;
    }
    MergedRecord { words, len }
}

fn merge_bounds(base: u32, min: u16, max: u16) -> u32 {
    let min = if min != 0 {
        u32::from(min)
    } else {
        base & 0xFFFF
    };
    let max = if max != 0 {
        u32::from(max) << 16
    } else {
        base & 0xFFFF_0000
    };
    min | max
}

const fn style_disabled_button(theme: &Theme, variant: Variant) -> Style {
    let style = BUTTON_STYLE.id(DISABLED_ID);
    match variant {
        Variant::Primary => style
            .bg(with_alpha(theme.primary, DISABLED_ALPHA))
            .text_color(with_alpha(theme.on_primary, DISABLED_ALPHA)),
        Variant::Secondary => style
            .bg(with_alpha(theme.surface, DISABLED_ALPHA))
            .text_color(with_alpha(theme.text_muted, DISABLED_ALPHA))
            .border(with_alpha(theme.border, DISABLED_ALPHA), 1),
        Variant::Ghost => style
            .bg(TRANSPARENT)
            .text_color(with_alpha(theme.text_muted, DISABLED_ALPHA)),
    }
}

const fn pick_toggle_colors(theme: &Theme, on: bool) -> [u32; 4] {
    if on {
        [
            theme.primary,
            theme.on_primary,
            theme.primary_hover,
            theme.primary_active,
        ]
    } else {
        [
            theme.surface_hover,
            theme.text,
            theme.surface_active,
            theme.border,
        ]
    }
}

const fn pick_disabled_toggle_colors(theme: &Theme, on: bool) -> [u32; 3] {
    let [track_bg, knob_bg, _, _] = pick_toggle_colors(theme, on);
    [
        with_alpha(track_bg, DISABLED_ALPHA),
        with_alpha(knob_bg, DISABLED_ALPHA),
        with_alpha(theme.text_muted, DISABLED_ALPHA),
    ]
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

    // Catches an item_id that maps two indices or two names with the same index to one id, or returns the id 0 that the Host never hit tests.
    #[test]
    fn item_id_gives_every_name_and_index_a_separate_nonzero_id() {
        let mut ids: Vec<u64> = INDEXED_NAMES
            .iter()
            .flat_map(|name| (0..INDEX_COUNT).map(|idx| item_id(name, idx)))
            .collect();
        assert!(ids.iter().all(|&id| id != 0));
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), INDEXED_NAMES.len() * INDEX_COUNT as usize);
    }
}
