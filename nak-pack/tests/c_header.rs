//! The test of `guests/hello-c/nak.h` against `nak-abi` and `nak-ui`, with no C compiler. Every `NAK_*` constant, every
//! check of a size, an alignment or an offset and every color of `NAK_PALETTE_MOCHA` in the header holds the value of
//! the Rust crates.
#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::panic,
    reason = "a panic of a helper of the harness fails the test with its message"
)]

use std::collections::BTreeMap;
use std::fs;
use std::mem::{align_of, offset_of, size_of};
use std::path::{Path, PathBuf};

use nak_abi::element::UiElement;
use nak_abi::event::{
    DismissedEvent, EnvironmentEvent, InputEvent, KeyEvent, PointerEvent, TextCommittedEvent, ValueEvent, WheelEvent,
};
use nak_abi::frame::{FrameContext, RightClickInput, TextSplice, UserPaletteInput, WatchEntry};
use nak_abi::nak_file::NakManifestSection;
use nak_abi::queue::{Cqe, Sqe};
use nak_abi::{element, event, frame, icon, id, key, nak_file, queue};
use nak_ui::Palette;

const HEADER: &str = "guests/hello-c/nak.h";
#[rustfmt::skip]
const GUEST_MODULES: [(&str, &str); 7] = [
    ("element", ""     ),
    ("frame",   ""     ),
    ("event",   ""     ),
    ("queue",   ""     ),
    ("key",     "KEY_" ),
    ("icon",    "ICON_"),
    ("id",      ""     ),
];
const RUNTIME_DEFINES: [&str; 6] = [
    "NAK_H",
    "NAK_UI_DEPTH",
    "NAK_EXT_WORDS",
    "NAK_SQE_CAP",
    "NAK_MIB",
    "NAK_MEMORY",
];
const PALETTE_PREFIX: &str = "NAK_PALETTE_MOCHA_";
const CHECK_PREFIX: &str = "NAK_CHECK(";

macro_rules! constants {
    ($table:ident, $module:ident, $prefix:literal: $($name:ident),* $(,)?) => {
        $($table.insert(format!("NAK_{}{}", $prefix, stringify!($name)), $module::$name.into_value());)*
    };
}

macro_rules! layout {
    ($table:ident, $ty:ident: $($field:ident),* $(,)?) => {{
        let name = stringify!($ty);
        $table.insert(format!("{name}_size"), size_of::<$ty>());
        $table.insert(format!("{name}_align"), align_of::<$ty>());
        $($table.insert(format!("{name}_{}", stringify!($field)), offset_of!($ty, $field));)*
    }};
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Value {
    Number(i128),
    Text(String),
}

trait IntoValue {
    fn into_value(self) -> Value;
}

macro_rules! number_values {
    ($($ty:ty),*) => {
        $(impl IntoValue for $ty {
            fn into_value(self) -> Value {
                Value::Number(i128::from(self))
            }
        })*
    };
}

number_values!(u8, u16, u32, u64, i32);

impl IntoValue for usize {
    fn into_value(self) -> Value {
        Value::Number(i128::try_from(self).unwrap())
    }
}

impl IntoValue for char {
    fn into_value(self) -> Value {
        Value::Text(self.to_string())
    }
}

#[test]
fn every_constant_of_nak_h_holds_the_value_of_nak_abi() {
    let header = read_defines();
    let expected = build_constant_table();
    for (name, value) in &expected {
        assert_eq!(header.get(name), Some(value), "{name}");
    }
    for name in header.keys() {
        assert!(
            expected.contains_key(name),
            "{name} of nak.h is not a constant of nak-abi"
        );
    }
}

#[test]
fn every_public_constant_of_a_guest_module_of_nak_abi_is_in_nak_h() {
    let header = read_defines();
    for (module, prefix) in GUEST_MODULES {
        let source = fs::read_to_string(find_workspace().join("nak-abi/src").join(format!("{module}.rs"))).unwrap();
        for line in source.lines() {
            let Some((name, _)) = line.strip_prefix("pub const ").and_then(|rest| rest.split_once(':')) else {
                continue;
            };
            if name.starts_with("fn ") {
                continue;
            }
            let name = format!("NAK_{prefix}{name}");
            assert!(header.contains_key(&name), "{module} has {name}, and nak.h does not");
        }
    }
}

#[test]
fn every_size_alignment_and_offset_check_of_nak_h_matches_nak_abi() {
    let header = read_checks();
    let expected = build_layout_table();
    assert_eq!(header, expected);
}

#[test]
fn the_mocha_colors_of_nak_h_are_those_of_palette_mocha_of_nak_ui() {
    let Palette {
        bg,
        card,
        surface,
        surface_hover,
        surface_active,
        border,
        text,
        text_muted,
        primary,
        primary_hover,
        primary_active,
        on_primary,
        accent,
        accent_hover,
        success,
        warning,
        danger,
    } = Palette::MOCHA;
    let expected = [
        ("BG", bg),
        ("CARD", card),
        ("SURFACE", surface),
        ("SURFACE_HOVER", surface_hover),
        ("SURFACE_ACTIVE", surface_active),
        ("BORDER", border),
        ("TEXT", text),
        ("TEXT_MUTED", text_muted),
        ("PRIMARY", primary),
        ("PRIMARY_HOVER", primary_hover),
        ("PRIMARY_ACTIVE", primary_active),
        ("ON_PRIMARY", on_primary),
        ("ACCENT", accent),
        ("ACCENT_HOVER", accent_hover),
        ("SUCCESS", success),
        ("WARNING", warning),
        ("DANGER", danger),
    ];
    let colors = read_palette();
    assert_eq!(colors.len(), expected.len());
    for (name, color) in expected {
        assert_eq!(colors.get(name), Some(&color.into_value()), "{PALETTE_PREFIX}{name}");
    }
}

fn build_constant_table() -> BTreeMap<String, Value> {
    let mut table = BTreeMap::new();
    constants!(table, element, "": CONTAINER_MODE_MASK, CONTAINER_COL, CONTAINER_ROW, CONTAINER_WRAP_GREEDY,
        CONTAINER_WRAP_MASONRY, CONTAINER_WRAP_STACK, CONTAINER_WRAP_COLUMNS, CONTAINER_PARAGRAPH, CONTAINER_TABLE, MAIN_ALIGN_SHIFT,
        MAIN_ALIGN_MASK, LAYOUT_SCROLL_Y, LAYOUT_SCROLL_X, CROSS_ALIGN_SHIFT, CROSS_ALIGN_MASK, ALIGN_START, ALIGN_CENTER, ALIGN_END,
        ALIGN_SPACE_BETWEEN, ALIGN_BASELINE, PLACEMENT_SHIFT, PLACEMENT_MASK, PLACEMENT_FLOW, PLACEMENT_OVERLAY,
        PLACEMENT_STICKY_Y, PLACEMENT_STICKY_X, PLACEMENT_STICKY_XY, PLACEMENT_TOP_LAYER, PLACEMENT_TOP_LAYER_HOVER,
        LAYOUT_STICK_TO_BOTTOM, LAYOUT_EXPAND_W, LAYOUT_EXPAND_H, LAYOUT_WIDTH_PERMILLE, LAYOUT_HEIGHT_PERMILLE,
        ANCHOR_INLINE_END, ANCHOR_BLOCK_END, ANCHOR_CENTER_INLINE, ANCHOR_CENTER_BLOCK, LAYER_SIDE_MASK,
        LAYER_SIDE_BLOCK_END, LAYER_SIDE_BLOCK_START, LAYER_SIDE_INLINE_END, LAYER_SIDE_INLINE_START,
        LAYER_ALIGN_MASK, LAYER_ALIGN_START, LAYER_ALIGN_CENTER, LAYER_ALIGN_END, LAYER_ALIGN_INSIDE, LAYER_AT_CONTEXT_POINT, WATCH_SHIFT,
        WATCH_MASK, WATCH_NONE, WATCH_SIZE_AND_VISIBILITY, WATCH_SCROLL, LEAF_KIND_SHIFT, LEAF_KIND_MASK, LEAF_BOX,
        LEAF_TEXT_INPUT, LEAF_PIXELS, LAYOUT_TEXT_WRAP, LAYOUT_NO_SELECT, LAYOUT_OPTIONAL, LAYOUT_HIDE_SCROLLBAR,
        LAYOUT_HOST_VIRTUAL, LAYOUT_HOST_SIZED, FONT_PX_MASK, DEFAULT_FONT_PX, FONT_BOLD, FONT_ITALIC, FONT_MONO,
        FONT_UNDERLINE, FONT_STRIKETHROUGH, FONT_ELLIPSIS, ROLE_NONE, ROLE_BUTTON, ROLE_LINK, ROLE_TEXT_INPUT,
        ROLE_CHECKBOX, ROLE_SWITCH, ROLE_TAB, ROLE_HEADING, ROLE_DIALOG, ROLE_BANNER, ROLE_PROGRESS, ROLE_IMAGE,
        ROLE_RADIO, ROLE_RADIO_GROUP, ROLE_SLIDER, ROLE_MENU, ROLE_MENU_ITEM, ROLE_LISTBOX, ROLE_OPTION, ROLE_TOOLTIP,
        ROLE_TABLE, ROLE_ROW, ROLE_HEADER_ROW, ROLE_LIST, ROLE_LIST_ITEM, ROLE_QUOTE, ROLE_CODE,
        MAX_ROLE, DIR_MASK, DIR_INHERIT, DIR_LTR, DIR_RTL, DIR_AUTO, HEADING_LEVEL_SHIFT, HEADING_LEVEL_MASK,
        MAX_HEADING_LEVEL, ALIGN_SIDE_MASK, ALIGN_SIDE_LEFT, ALIGN_SIDE_RIGHT, ALIGN_SIDE_CENTER,
        DIR_LEVEL_SIDE_RESERVED_BITS,
        A11Y_DISABLED, A11Y_TOGGLED, A11Y_SELECTED, A11Y_EXPANDED, A11Y_INVALID, A11Y_READ_ONLY, A11Y_PASSWORD,
        A11Y_MODAL, A11Y_LIVE, A11Y_BUSY, A11Y_TOOLTIP_WHEN_CUT,
        A11Y_TAKES_POINTER, A11Y_EXPANDABLE, A11Y_TAKES_RIGHT_CLICK, A11Y_SELECTS_ON_FOCUS, A11Y_KNOWN_BITS, MAX_EXT_WORDS, EXT_HOVER_PAINT, EXT_ACTIVE_PAINT, EXT_HOVER_FIELDS_SHIFT,
        EXT_ACTIVE_FIELDS_SHIFT, EXT_PAINT_BG, EXT_PAINT_BORDER_COLOR, EXT_PAINT_TEXT_COLOR, EXT_PAINT_RADIUS,
        EXT_PAINT_BORDER_WIDTH, EXT_PAINT_SHADOW, EXT_SIZING, EXT_CQ_LERP, CQ_LERP_LINEAR, CQ_LERP_PADDING,
        CQ_LERP_GAP, CQ_LERP_FONT_SIZE, CQ_LERP_RADIUS, CQ_LERP_SHADOW, CQ_LERP_WIDTH, CQ_LERP_HEIGHT,
        CQ_LERP_LENGTH_FLAGS, CQ_LERP_FLAGS_SHIFT, EXT_OFFSET, EXT_CQ_TRACK, EXT_VIRTUAL_LIST, EXT_IMAGE,
        IMAGE_FIT_CONTAIN, IMAGE_FIT_COVER, IMAGE_FIT_FILL, IMAGE_FIT_SCALE_DOWN, IMAGE_FIT_NONE, IMAGE_FIT_MASK,
        IMAGE_PIXELATED, IMAGE_SOURCE_SHIFT, IMAGE_SOURCE_MASK, IMAGE_SOURCE_PATH, IMAGE_TRANSPARENCY_SHIFT,
        IMAGE_MODE_BITS, EXT_DRAG_CAPTURE, EXT_CURSOR_SHIFT, EXT_CURSOR_MASK, CURSOR_AUTO, CURSOR_DEFAULT,
        CURSOR_POINTER, CURSOR_TEXT, CURSOR_COL_RESIZE, CURSOR_ROW_RESIZE, CURSOR_NWSE_RESIZE, CURSOR_NESW_RESIZE,
        CURSOR_MOVE, CURSOR_GRAB, CURSOR_GRABBING, CURSOR_CROSSHAIR, CURSOR_NOT_ALLOWED, MAX_CURSOR,
        EXT_BORDER_SIDES_SHIFT, EXT_BORDER_SIDES_MASK, EXT_OFFSET_X_PERMILLE, EXT_OFFSET_Y_PERMILLE, EXT_MORE,
        EXT_LINK, EXT_KEEPS_SCROLL, EXT_LABEL_FOR, EXT_SLIDER, SLIDER_KEY_NONE, EXT_COLOR_FIELD, COLOR_FIELD_SQUARE, COLOR_FIELD_HUE, COLOR_FIELD_ALPHA, EXT_MORE_BITS, BORDER_TOP, BORDER_RIGHT, BORDER_BOTTOM, BORDER_LEFT, MAX_OFFSET_PX,
        MAX_OFFSET_PERMILLE, MAX_VIEW_PERMILLE, MAX_VIRTUAL_PX, EXT_MASK_BITS, EXT_PAINT_BLOCK_WORDS,
        EXT_SIZING_BLOCK_WORDS, EXT_SIZING_W_WEIGHT_SHIFT, EXT_SIZING_H_WEIGHT_SHIFT, EXT_CQ_LERP_BLOCK_WORDS,
        EXT_OFFSET_BLOCK_WORDS, EXT_CQ_TRACK_BLOCK_WORDS, EXT_VIRTUAL_LIST_BLOCK_WORDS, EXT_IMAGE_BLOCK_WORDS,
        EXT_LINK_BLOCK_WORDS, EXT_LABEL_FOR_BLOCK_WORDS, EXT_SLIDER_BLOCK_WORDS, EXT_COLOR_FIELD_BLOCK_WORDS, MAX_EXT_RECORD_WORDS, TEXT_INPUT_HEADER_BYTES, DISABLED_ID);
    constants!(table, frame, "": FRAME_CONTEXT_BYTES, FRAME_ELEMENTS_OFFSET, FRAME_HOVER_IDS,
        MAX_HOST_INPUT_DIVISOR, HOST_INPUT_ALIGN, DEFAULT_SCALE_PERMILLE, WATCH_FLAG_VISIBLE, FRAME_INPUT_HAS_CAPTURE,
        FRAME_INPUT_TEXT_EDITED, FRAME_INPUT_TEXT_SUBMITTED, FRAME_INPUT_HIDDEN, FRAME_INPUT_SHOWN,
        FRAME_INPUT_ROUTE_CHANGED, FRAME_INPUT_CLOSING, FRAME_INPUT_FILES_CHANGED, FRAME_INPUT_RIGHT_CLICK, FRAME_INPUT_USER_PALETTE, FRAME_OUTPUT_ARENA_OVERFLOW, FRAME_OUTPUT_REQUEST_REDRAW,
        FRAME_OUTPUT_REQUEST_CAPTURE, FRAME_OUTPUT_HOVER_WAKE, FRAME_OUTPUT_HOLD, MAX_HOLD_US,
        FRAME_OUTPUT_UNSAVED_WORK, FRAME_OUTPUT_USER_PALETTE, FRAME_OUTPUT_ACTIVE_BITS);
    constants!(table, event, "": EVENT_KEY_DOWN, EVENT_KEY_UP, EVENT_TEXT_COMMITTED, EVENT_POINTER,
        EVENT_WHEEL, EVENT_ENVIRONMENT, EVENT_GAMEPAD, EVENT_DROP, EVENT_DISMISSED, EVENT_VALUE_CHANGED, POINTER_KIND_MOUSE,
        POINTER_KIND_TOUCH, POINTER_KIND_PEN, POINTER_BUTTON_PRIMARY, POINTER_BUTTON_SECONDARY, POINTER_BUTTON_MIDDLE,
        POINTER_BUTTON_BACK, POINTER_BUTTON_FORWARD, POINTER_ACTION_MOVE, POINTER_ACTION_DOWN, POINTER_ACTION_UP,
        POINTER_ACTION_ENTER, POINTER_ACTION_LEAVE, POINTER_ACTION_CANCEL, SUBPX_PER_UNIT, WHEEL_UNIT_PIXEL,
        WHEEL_UNIT_LINE, WHEEL_UNIT_PAGE, ENV_DARK, ENV_REDUCED_MOTION, ENV_HIGH_CONTRAST);
    constants!(table, queue, "": MAX_SQES, MAX_WAITING_CQES, MAX_IN_FLIGHT_OPS, MAX_OPEN_STREAMS,
        MAX_TIMEOUT_MS, OP_QUERY, OP_ACTION, OP_STREAM_OPEN, OP_STREAM_READ, OP_CANCEL, OP_NAVIGATE_ROUTE,
        OP_SCROLL_INTO_VIEW, OP_LOG_INFO, OP_LOG_WARNING, OP_LOG_ERROR, MAX_LOG_BYTES, SQE_NO_0RTT, SQE_REPLACE_ROUTE,
        SQE_DROP_ERROR_BODY, SQE_QUIC_ONLY, SQE_SCROLL_START, CQE_MORE, CQE_0RTT_USED, CQE_UTF8, CQE_DEGRADED,
        CQE_OUTCOME_OK, CQE_OUTCOME_APP_ERROR, CQE_OUTCOME_TRANSPORT_ERROR, CQE_OUTCOME_CANCELLED);
    constants!(table, key, "KEY_": MOD_SHIFT, MOD_CTRL, MOD_ALT, MOD_SUPER, NAMED_BIT, A, B, C, D, E, F, G,
        H, I, J, K, L, M, N, O, P, Q, R, S, T, U, V, W, X, Y, Z, DIGIT_1, DIGIT_2, DIGIT_3, DIGIT_4, DIGIT_5, DIGIT_6,
        DIGIT_7, DIGIT_8, DIGIT_9, DIGIT_0, ENTER, ESCAPE, BACKSPACE, TAB, SPACE, MINUS, EQUAL, BRACKET_LEFT,
        BRACKET_RIGHT, BACKSLASH, SEMICOLON, QUOTE, BACKQUOTE, COMMA, PERIOD, SLASH, CAPS_LOCK, F1, F2, F3, F4, F5,
        F6, F7, F8, F9, F10, F11, F12, PRINT_SCREEN, SCROLL_LOCK, PAUSE, INSERT, HOME, PAGE_UP, DELETE, END,
        PAGE_DOWN, ARROW_RIGHT, ARROW_LEFT, ARROW_DOWN, ARROW_UP, NUM_LOCK, NUMPAD_DIVIDE, NUMPAD_MULTIPLY,
        NUMPAD_SUBTRACT, NUMPAD_ADD, NUMPAD_ENTER, NUMPAD_1, NUMPAD_2, NUMPAD_3, NUMPAD_4, NUMPAD_5, NUMPAD_6,
        NUMPAD_7, NUMPAD_8, NUMPAD_9, NUMPAD_0, NUMPAD_DECIMAL, INTL_BACKSLASH, CONTEXT_MENU, NUMPAD_EQUAL, F13, F14,
        F15, F16, F17, F18, F19, F20, F21, F22, F23, F24, NUMPAD_COMMA, INTL_RO, KANA_MODE, INTL_YEN, CONVERT,
        NON_CONVERT, LANG1, LANG2, CONTROL_LEFT, SHIFT_LEFT, ALT_LEFT, SUPER_LEFT, CONTROL_RIGHT, SHIFT_RIGHT,
        ALT_RIGHT, SUPER_RIGHT);
    constants!(table, icon, "ICON_": COUNT, CLOSE, MENU, RELOAD, SPLIT, DEVTOOLS, WARNING, NEW_VIEW,
        SETTINGS, LICENSES, MINUS, PLUS, CHECK, RESIZE_CORNER, RESIZE_X, RESIZE_Y, CHEVRON_RIGHT, CHEVRON_DOWN, INFO,
        ARROW_LEFT, ARROW_RIGHT, EXTERNAL_LINK, LIST, TEMPLATE, HEART, COMMENT);
    constants!(table, id, "": ID_PLAIN_MASK);
    constants!(table, nak_file, "": MAX_TITLE_BYTES, MAX_DESCRIPTION_BYTES, KNOWN_PERMISSIONS_MASK,
        MANIFEST_PREFETCH_ROUTE, MANIFEST_PREFERS_APP_MODE, KNOWN_MANIFEST_FLAGS, OS_PAGE_BYTES, DEFAULT_STACK_BYTES,
        DEFAULT_FRAME_ARENA_BYTES, DEFAULT_HEAP_BYTES, MAX_STACK_BYTES, MIN_FRAME_ARENA_BYTES, MAX_FRAME_ARENA_BYTES,
        MAX_HEAP_BYTES);
    constants!(table, nak_abi, "": ABI_VERSION, MIN_ABI_VERSION);
    table
}

fn build_layout_table() -> BTreeMap<String, usize> {
    let mut table = BTreeMap::new();
    layout!(table, FrameContext: viewport_width, viewport_height, scale_permille, modifiers, pointer_x, pointer_y,
        input_flags, pressed_id, clicked_id, focused_id, timestamp_us, frame_arena_offset, frame_arena_size,
        heap_offset, heap_size, hover_ids, route_offset, route_len, events_offset, events_count, output_flags,
        element_count, frame_bytes_used, ext_offset, ext_count, sqe_offset, valid_w_min, valid_w_end, valid_h_min,
        valid_h_end, redraw_at_us, wake_at_us, requested_focus_id, title_offset, title_len, sqe_count, scancodes_down,
        cqe_offset, cqe_count, watch_offset, watch_count, wall_clock_ms, host_input_bytes, env_flags, reserved_in);
    layout!(table, UiElement: id, parent_index, layout_flags, text_offset, text_len, width, height, padding,
        font_size, gap, bg_color, border_color, text_color, corner_radius, border_width, shadow_blur, ext_index, role,
        dir_level_side, a11y_flags);
    layout!(table, TextSplice: field_id, base_len, start, removed, inserted_len);
    layout!(table, RightClickInput: right_clicked_id, right_pressed_id, context_menu_id);
    layout!(table, UserPaletteInput: colors, count);
    layout!(table, WatchEntry: id, anchor_id, x, y, width, height, content_width, content_height, scroll_x,
        scroll_y, anchor_offset, rendered_height, dev_inner_width, dev_inner_height, flags);
    layout!(table, InputEvent: kind, modifiers, payload);
    layout!(table, KeyEvent: scancode, repeat, reserved0, logical_key, reserved);
    layout!(table, TextCommittedEvent: text_offset, text_len, reserved);
    layout!(table, PointerEvent: x_subpx, y_subpx, delta_x_subpx, delta_y_subpx, pointer_id, pointer_kind,
        buttons, pressure, tilt_x, tilt_y, action, button, reserved0);
    layout!(table, WheelEvent: delta_x_subpx, delta_y_subpx, unit, reserved0, reserved);
    layout!(table, EnvironmentEvent: locale_offset, locale_len, utc_offset_minutes, env_flags, host_abi_version,
        reserved0, reserved);
    layout!(table, DismissedEvent: id_low, id_high, reserved);
    layout!(table, ValueEvent: id_low, id_high, value, reserved);
    layout!(table, Sqe: user_data, op, flags, handle, timeout_ms, path_offset, path_len, meta_offset, meta_len,
        send_offset, send_len, recv_offset, recv_len, content_type, reserved0, reserved1);
    layout!(table, Cqe: user_data, op, outcome, reserved, flags, content_type, handle, bytes_written, code,
        body_len_hint);
    layout!(table, NakManifestSection: abi_version, app_id, app_version, permissions, stack_size,
        frame_arena_size, heap_size, flags, title, description);
    table
}

fn read_defines() -> BTreeMap<String, Value> {
    read_header()
        .lines()
        .filter_map(|line| line.strip_prefix("#define ")?.split_once(' '))
        .filter(|(name, _)| !name.contains('('))
        .filter(|(name, _)| !RUNTIME_DEFINES.contains(name) && !name.starts_with(PALETTE_PREFIX))
        .map(|(name, literal)| (name.to_owned(), parse_literal(literal.trim())))
        .collect()
}

fn read_palette() -> BTreeMap<String, Value> {
    read_header()
        .lines()
        .filter_map(|line| line.strip_prefix("#define ")?.split_once(' '))
        .filter_map(|(name, literal)| {
            Some((
                name.strip_prefix(PALETTE_PREFIX)?.to_owned(),
                parse_literal(literal.trim()),
            ))
        })
        .collect()
}

fn read_checks() -> BTreeMap<String, usize> {
    let mut checks = BTreeMap::new();
    for line in read_header().lines() {
        let Some(check) = line.strip_prefix(CHECK_PREFIX).and_then(|rest| rest.strip_suffix(");")) else {
            continue;
        };
        let (name, condition) = check.split_once(',').unwrap();
        let (operand, value) = condition.split_once("==").unwrap();
        let (function, arguments) = operand.trim().strip_suffix(')').unwrap().split_once('(').unwrap();
        let (type_name, field) = match arguments.split_once(", ") {
            Some((type_name, field)) => (type_name, field),
            None => (arguments, ""),
        };
        let rust_name = match type_name {
            "NakManifestSection" => type_name,
            _ => type_name.strip_prefix("Nak").unwrap(),
        };
        let key = match function {
            "sizeof" => format!("{rust_name}_size"),
            "__alignof__" => format!("{rust_name}_align"),
            "offsetof" => format!("{rust_name}_{field}"),
            _ => panic!("{line}"),
        };
        assert_eq!(name, key, "{line}");
        checks.insert(key, value.trim().parse().unwrap());
    }
    checks
}

fn parse_literal(literal: &str) -> Value {
    if let Some(text) = literal.strip_prefix('"').and_then(|text| text.strip_suffix('"')) {
        let bytes = text
            .split("\\x")
            .skip(1)
            .map(|pair| u8::from_str_radix(pair, 16).unwrap())
            .collect();
        return Value::Text(String::from_utf8(bytes).unwrap());
    }
    let literal = literal.trim_start_matches('(').trim_end_matches(')');
    let digits = literal.trim_end_matches("ull").trim_end_matches('u');
    let number = match digits.strip_prefix("0x") {
        Some(hex) => i128::from_str_radix(hex, 16).unwrap(),
        None => digits.parse().unwrap(),
    };
    Value::Number(number)
}

fn read_header() -> String {
    fs::read_to_string(find_workspace().join(HEADER)).unwrap()
}

fn find_workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_owned()
}
