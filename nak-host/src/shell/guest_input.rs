#![forbid(unsafe_code)]

use std::time::{Duration, Instant};

use winit::event::MouseScrollDelta;
use winit::keyboard::{Key, KeyCode, ModifiersState, NamedKey, PhysicalKey};

use nak_abi::{
    DEFAULT_SCALE_PERMILLE, HID_KEY_0, HID_KEY_1, HID_KEY_2, HID_KEY_3, HID_KEY_4, HID_KEY_5,
    HID_KEY_6, HID_KEY_7, HID_KEY_8, HID_KEY_9, HID_KEY_A, HID_KEY_ALT_LEFT, HID_KEY_ALT_RIGHT,
    HID_KEY_ARROW_DOWN, HID_KEY_ARROW_LEFT, HID_KEY_ARROW_RIGHT, HID_KEY_ARROW_UP, HID_KEY_B,
    HID_KEY_BACKQUOTE, HID_KEY_BACKSLASH, HID_KEY_BACKSPACE, HID_KEY_BRACKET_LEFT,
    HID_KEY_BRACKET_RIGHT, HID_KEY_C, HID_KEY_CAPS_LOCK, HID_KEY_COMMA, HID_KEY_CONTEXT_MENU,
    HID_KEY_CONTROL_LEFT, HID_KEY_CONTROL_RIGHT, HID_KEY_CONVERT, HID_KEY_D, HID_KEY_DELETE,
    HID_KEY_E, HID_KEY_END, HID_KEY_ENTER, HID_KEY_EQUAL, HID_KEY_ESCAPE, HID_KEY_F, HID_KEY_F1,
    HID_KEY_F2, HID_KEY_F3, HID_KEY_F4, HID_KEY_F5, HID_KEY_F6, HID_KEY_F7, HID_KEY_F8, HID_KEY_F9,
    HID_KEY_F10, HID_KEY_F11, HID_KEY_F12, HID_KEY_F13, HID_KEY_F14, HID_KEY_F15, HID_KEY_F16,
    HID_KEY_F17, HID_KEY_F18, HID_KEY_F19, HID_KEY_F20, HID_KEY_F21, HID_KEY_F22, HID_KEY_F23,
    HID_KEY_F24, HID_KEY_G, HID_KEY_H, HID_KEY_HOME, HID_KEY_I, HID_KEY_INSERT,
    HID_KEY_INTL_BACKSLASH, HID_KEY_INTL_RO, HID_KEY_INTL_YEN, HID_KEY_J, HID_KEY_K,
    HID_KEY_KANA_MODE, HID_KEY_L, HID_KEY_LANG1, HID_KEY_LANG2, HID_KEY_M, HID_KEY_MINUS,
    HID_KEY_N, HID_KEY_NON_CONVERT, HID_KEY_NUM_LOCK, HID_KEY_NUMPAD_0, HID_KEY_NUMPAD_1,
    HID_KEY_NUMPAD_2, HID_KEY_NUMPAD_3, HID_KEY_NUMPAD_4, HID_KEY_NUMPAD_5, HID_KEY_NUMPAD_6,
    HID_KEY_NUMPAD_7, HID_KEY_NUMPAD_8, HID_KEY_NUMPAD_9, HID_KEY_NUMPAD_ADD, HID_KEY_NUMPAD_COMMA,
    HID_KEY_NUMPAD_DECIMAL, HID_KEY_NUMPAD_DIVIDE, HID_KEY_NUMPAD_ENTER, HID_KEY_NUMPAD_EQUAL,
    HID_KEY_NUMPAD_MULTIPLY, HID_KEY_NUMPAD_SUBTRACT, HID_KEY_O, HID_KEY_P, HID_KEY_PAGE_DOWN,
    HID_KEY_PAGE_UP, HID_KEY_PAUSE, HID_KEY_PERIOD, HID_KEY_PRINT_SCREEN, HID_KEY_Q, HID_KEY_QUOTE,
    HID_KEY_R, HID_KEY_S, HID_KEY_SCROLL_LOCK, HID_KEY_SEMICOLON, HID_KEY_SHIFT_LEFT,
    HID_KEY_SHIFT_RIGHT, HID_KEY_SLASH, HID_KEY_SPACE, HID_KEY_SUPER_LEFT, HID_KEY_SUPER_RIGHT,
    HID_KEY_T, HID_KEY_TAB, HID_KEY_U, HID_KEY_V, HID_KEY_W, HID_KEY_X, HID_KEY_Y, HID_KEY_Z,
    KEY_NAMED_BIT, MOD_ALT, MOD_CTRL, MOD_SHIFT, MOD_SUPER, SUBPX_PER_UNIT, WHEEL_UNIT_LINE,
    WHEEL_UNIT_PIXEL, WheelEvent,
};

const ESCAPE_HOLD: Duration = Duration::from_millis(600);

pub(super) struct Capture {
    pub(super) view_index: usize,
    pub(super) escape_deadline: Option<Instant>,
    pub(super) hidden_pointer: [i16; 2],
    motion_remainder: [f64; 2],
}

impl Capture {
    pub(super) fn new(view_index: usize, hidden_pointer: [i16; 2]) -> Self {
        Self {
            view_index,
            escape_deadline: None,
            hidden_pointer,
            motion_remainder: [0.0; 2],
        }
    }

    /// Starts the hold of Escape that ends the capture on a first press, and stops it on the release.
    pub(super) fn apply_escape_key(&mut self, key: PhysicalKey, is_pressed: bool, is_repeat: bool) {
        if key == PhysicalKey::Code(KeyCode::Escape) && !is_repeat {
            self.escape_deadline = is_pressed.then(|| Instant::now() + ESCAPE_HOLD);
        }
    }

    /// The motion of the mouse in whole sixteenths of a count, with the fraction left kept for the next motion.
    pub(super) fn take_motion(&mut self, delta_x: f64, delta_y: f64) -> [i32; 2] {
        let delta = [delta_x, delta_y];
        [0, 1].map(|axis| {
            let subpx = self.motion_remainder[axis] + delta[axis] * f64::from(SUBPX_PER_UNIT);
            let whole = subpx.trunc();
            self.motion_remainder[axis] = subpx - whole;
            whole.clamp(i32::MIN.into(), i32::MAX.into()) as i32
        })
    }
}

/// The USB HID usage of the place of `key` on the keyboard, or `None` for a key the table leaves out.
pub(super) fn find_hid_scancode(key: PhysicalKey) -> Option<u8> {
    let PhysicalKey::Code(code) = key else {
        return None;
    };
    Some(match code {
        KeyCode::KeyA => HID_KEY_A,
        KeyCode::KeyB => HID_KEY_B,
        KeyCode::KeyC => HID_KEY_C,
        KeyCode::KeyD => HID_KEY_D,
        KeyCode::KeyE => HID_KEY_E,
        KeyCode::KeyF => HID_KEY_F,
        KeyCode::KeyG => HID_KEY_G,
        KeyCode::KeyH => HID_KEY_H,
        KeyCode::KeyI => HID_KEY_I,
        KeyCode::KeyJ => HID_KEY_J,
        KeyCode::KeyK => HID_KEY_K,
        KeyCode::KeyL => HID_KEY_L,
        KeyCode::KeyM => HID_KEY_M,
        KeyCode::KeyN => HID_KEY_N,
        KeyCode::KeyO => HID_KEY_O,
        KeyCode::KeyP => HID_KEY_P,
        KeyCode::KeyQ => HID_KEY_Q,
        KeyCode::KeyR => HID_KEY_R,
        KeyCode::KeyS => HID_KEY_S,
        KeyCode::KeyT => HID_KEY_T,
        KeyCode::KeyU => HID_KEY_U,
        KeyCode::KeyV => HID_KEY_V,
        KeyCode::KeyW => HID_KEY_W,
        KeyCode::KeyX => HID_KEY_X,
        KeyCode::KeyY => HID_KEY_Y,
        KeyCode::KeyZ => HID_KEY_Z,
        KeyCode::Digit0 => HID_KEY_0,
        KeyCode::Digit1 => HID_KEY_1,
        KeyCode::Digit2 => HID_KEY_2,
        KeyCode::Digit3 => HID_KEY_3,
        KeyCode::Digit4 => HID_KEY_4,
        KeyCode::Digit5 => HID_KEY_5,
        KeyCode::Digit6 => HID_KEY_6,
        KeyCode::Digit7 => HID_KEY_7,
        KeyCode::Digit8 => HID_KEY_8,
        KeyCode::Digit9 => HID_KEY_9,
        KeyCode::Enter => HID_KEY_ENTER,
        KeyCode::Escape => HID_KEY_ESCAPE,
        KeyCode::Backspace => HID_KEY_BACKSPACE,
        KeyCode::Tab => HID_KEY_TAB,
        KeyCode::Space => HID_KEY_SPACE,
        KeyCode::Minus => HID_KEY_MINUS,
        KeyCode::Equal => HID_KEY_EQUAL,
        KeyCode::BracketLeft => HID_KEY_BRACKET_LEFT,
        KeyCode::BracketRight => HID_KEY_BRACKET_RIGHT,
        KeyCode::Backslash => HID_KEY_BACKSLASH,
        KeyCode::Semicolon => HID_KEY_SEMICOLON,
        KeyCode::Quote => HID_KEY_QUOTE,
        KeyCode::Backquote => HID_KEY_BACKQUOTE,
        KeyCode::Comma => HID_KEY_COMMA,
        KeyCode::Period => HID_KEY_PERIOD,
        KeyCode::Slash => HID_KEY_SLASH,
        KeyCode::CapsLock => HID_KEY_CAPS_LOCK,
        KeyCode::PrintScreen => HID_KEY_PRINT_SCREEN,
        KeyCode::ScrollLock => HID_KEY_SCROLL_LOCK,
        KeyCode::Pause => HID_KEY_PAUSE,
        KeyCode::Insert => HID_KEY_INSERT,
        KeyCode::Home => HID_KEY_HOME,
        KeyCode::PageUp => HID_KEY_PAGE_UP,
        KeyCode::Delete => HID_KEY_DELETE,
        KeyCode::End => HID_KEY_END,
        KeyCode::PageDown => HID_KEY_PAGE_DOWN,
        KeyCode::ArrowRight => HID_KEY_ARROW_RIGHT,
        KeyCode::ArrowLeft => HID_KEY_ARROW_LEFT,
        KeyCode::ArrowDown => HID_KEY_ARROW_DOWN,
        KeyCode::ArrowUp => HID_KEY_ARROW_UP,
        KeyCode::NumLock => HID_KEY_NUM_LOCK,
        KeyCode::NumpadDivide => HID_KEY_NUMPAD_DIVIDE,
        KeyCode::NumpadMultiply => HID_KEY_NUMPAD_MULTIPLY,
        KeyCode::NumpadSubtract => HID_KEY_NUMPAD_SUBTRACT,
        KeyCode::NumpadAdd => HID_KEY_NUMPAD_ADD,
        KeyCode::NumpadEnter => HID_KEY_NUMPAD_ENTER,
        KeyCode::NumpadDecimal => HID_KEY_NUMPAD_DECIMAL,
        KeyCode::IntlBackslash => HID_KEY_INTL_BACKSLASH,
        KeyCode::ContextMenu => HID_KEY_CONTEXT_MENU,
        KeyCode::NumpadEqual => HID_KEY_NUMPAD_EQUAL,
        KeyCode::NumpadComma => HID_KEY_NUMPAD_COMMA,
        KeyCode::IntlRo => HID_KEY_INTL_RO,
        KeyCode::KanaMode => HID_KEY_KANA_MODE,
        KeyCode::IntlYen => HID_KEY_INTL_YEN,
        KeyCode::Convert => HID_KEY_CONVERT,
        KeyCode::NonConvert => HID_KEY_NON_CONVERT,
        KeyCode::Lang1 => HID_KEY_LANG1,
        KeyCode::Lang2 => HID_KEY_LANG2,
        KeyCode::ControlLeft => HID_KEY_CONTROL_LEFT,
        KeyCode::ShiftLeft => HID_KEY_SHIFT_LEFT,
        KeyCode::AltLeft => HID_KEY_ALT_LEFT,
        KeyCode::SuperLeft => HID_KEY_SUPER_LEFT,
        KeyCode::ControlRight => HID_KEY_CONTROL_RIGHT,
        KeyCode::ShiftRight => HID_KEY_SHIFT_RIGHT,
        KeyCode::AltRight => HID_KEY_ALT_RIGHT,
        KeyCode::SuperRight => HID_KEY_SUPER_RIGHT,
        KeyCode::Numpad0 => HID_KEY_NUMPAD_0,
        KeyCode::Numpad1 => HID_KEY_NUMPAD_1,
        KeyCode::Numpad2 => HID_KEY_NUMPAD_2,
        KeyCode::Numpad3 => HID_KEY_NUMPAD_3,
        KeyCode::Numpad4 => HID_KEY_NUMPAD_4,
        KeyCode::Numpad5 => HID_KEY_NUMPAD_5,
        KeyCode::Numpad6 => HID_KEY_NUMPAD_6,
        KeyCode::Numpad7 => HID_KEY_NUMPAD_7,
        KeyCode::Numpad8 => HID_KEY_NUMPAD_8,
        KeyCode::Numpad9 => HID_KEY_NUMPAD_9,
        KeyCode::F1 => HID_KEY_F1,
        KeyCode::F2 => HID_KEY_F2,
        KeyCode::F3 => HID_KEY_F3,
        KeyCode::F4 => HID_KEY_F4,
        KeyCode::F5 => HID_KEY_F5,
        KeyCode::F6 => HID_KEY_F6,
        KeyCode::F7 => HID_KEY_F7,
        KeyCode::F8 => HID_KEY_F8,
        KeyCode::F9 => HID_KEY_F9,
        KeyCode::F10 => HID_KEY_F10,
        KeyCode::F11 => HID_KEY_F11,
        KeyCode::F12 => HID_KEY_F12,
        KeyCode::F13 => HID_KEY_F13,
        KeyCode::F14 => HID_KEY_F14,
        KeyCode::F15 => HID_KEY_F15,
        KeyCode::F16 => HID_KEY_F16,
        KeyCode::F17 => HID_KEY_F17,
        KeyCode::F18 => HID_KEY_F18,
        KeyCode::F19 => HID_KEY_F19,
        KeyCode::F20 => HID_KEY_F20,
        KeyCode::F21 => HID_KEY_F21,
        KeyCode::F22 => HID_KEY_F22,
        KeyCode::F23 => HID_KEY_F23,
        KeyCode::F24 => HID_KEY_F24,
        _ => return None,
    })
}

/// The `KeyEvent::logical_key` of `key` in the layout of the keyboard.
pub(super) fn calculate_logical_key(key: &Key) -> u32 {
    match key {
        Key::Named(named) => {
            find_named_hid_usage(*named).map_or(0, |usage| KEY_NAMED_BIT | u32::from(usage))
        }
        Key::Character(text) => {
            let mut chars = text.chars();
            match (chars.next(), chars.next()) {
                (Some(character), None) => character.into(),
                _ => 0,
            }
        }
        _ => 0,
    }
}

pub(super) fn calculate_modifiers(modifiers: ModifiersState) -> u16 {
    [
        (modifiers.shift_key(), MOD_SHIFT),
        (modifiers.control_key(), MOD_CTRL),
        (modifiers.alt_key(), MOD_ALT),
        (modifiers.super_key(), MOD_SUPER),
    ]
    .iter()
    .filter(|(is_held, _)| *is_held)
    .fold(0, |bits, (_, bit)| bits | bit)
}

// winit moves the content right and down for a positive delta, which scrolls toward the start of the page, so the signs turn.
// A delta in device pixels becomes logical pixels rounded to the nearest, since a floor would pull each of the many events
// of a touchpad toward minus infinity
pub(super) fn calculate_wheel(delta: MouseScrollDelta, scale_permille: u16) -> WheelEvent {
    let (unit, [x, y], per_unit) = match delta {
        MouseScrollDelta::LineDelta(x, y) => (WHEEL_UNIT_LINE, [f64::from(x), f64::from(y)], 1.0),
        MouseScrollDelta::PixelDelta(position) => {
            let per_pixel = f64::from(DEFAULT_SCALE_PERMILLE) / f64::from(scale_permille);
            (WHEEL_UNIT_PIXEL, [position.x, position.y], per_pixel)
        }
    };
    let [dx_subpx, dy_subpx] = [x, y].map(|axis| {
        (-axis * per_unit * f64::from(SUBPX_PER_UNIT))
            .round()
            .clamp(i32::MIN.into(), i32::MAX.into()) as i32
    });
    WheelEvent {
        dx_subpx,
        dy_subpx,
        unit,
        ..WheelEvent::default()
    }
}

fn find_named_hid_usage(key: NamedKey) -> Option<u8> {
    Some(match key {
        NamedKey::Enter => HID_KEY_ENTER,
        NamedKey::Tab => HID_KEY_TAB,
        NamedKey::Escape => HID_KEY_ESCAPE,
        NamedKey::Backspace => HID_KEY_BACKSPACE,
        NamedKey::Delete => HID_KEY_DELETE,
        NamedKey::Space => HID_KEY_SPACE,
        NamedKey::ArrowUp => HID_KEY_ARROW_UP,
        NamedKey::ArrowDown => HID_KEY_ARROW_DOWN,
        NamedKey::ArrowLeft => HID_KEY_ARROW_LEFT,
        NamedKey::ArrowRight => HID_KEY_ARROW_RIGHT,
        NamedKey::Home => HID_KEY_HOME,
        NamedKey::End => HID_KEY_END,
        NamedKey::PageUp => HID_KEY_PAGE_UP,
        NamedKey::PageDown => HID_KEY_PAGE_DOWN,
        NamedKey::F1 => HID_KEY_F1,
        NamedKey::F2 => HID_KEY_F2,
        NamedKey::F3 => HID_KEY_F3,
        NamedKey::F4 => HID_KEY_F4,
        NamedKey::F5 => HID_KEY_F5,
        NamedKey::F6 => HID_KEY_F6,
        NamedKey::F7 => HID_KEY_F7,
        NamedKey::F8 => HID_KEY_F8,
        NamedKey::F9 => HID_KEY_F9,
        NamedKey::F10 => HID_KEY_F10,
        NamedKey::F11 => HID_KEY_F11,
        NamedKey::F12 => HID_KEY_F12,
        NamedKey::F13 => HID_KEY_F13,
        NamedKey::F14 => HID_KEY_F14,
        NamedKey::F15 => HID_KEY_F15,
        NamedKey::F16 => HID_KEY_F16,
        NamedKey::F17 => HID_KEY_F17,
        NamedKey::F18 => HID_KEY_F18,
        NamedKey::F19 => HID_KEY_F19,
        NamedKey::F20 => HID_KEY_F20,
        NamedKey::F21 => HID_KEY_F21,
        NamedKey::F22 => HID_KEY_F22,
        NamedKey::F23 => HID_KEY_F23,
        NamedKey::F24 => HID_KEY_F24,
        _ => return None,
    })
}
