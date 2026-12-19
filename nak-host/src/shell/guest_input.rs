#![forbid(unsafe_code)]

use std::time::{Duration, Instant};

use winit::event::MouseScrollDelta;
use winit::keyboard::{Key, KeyCode, ModifiersState, NamedKey, PhysicalKey};

use nak_abi::event::{SUBPX_PER_UNIT, WHEEL_UNIT_LINE, WHEEL_UNIT_PIXEL, WheelEvent};
use nak_abi::frame::DEFAULT_SCALE_PERMILLE;
use nak_abi::key;

const ESCAPE_HOLD: Duration = Duration::from_millis(600);
const HINT_OPENING: Duration = Duration::from_secs(5);
const HINT_HOLD: Duration = Duration::from_millis(200);
const HINT_LINGER: Duration = Duration::from_secs(2);

#[rustfmt::skip]
pub(super) struct Capture {
    pub(super) view_index      : usize,
    pub(super) escape_deadline : Option<Instant>,
    pub(super) hint_until      : Option<Instant>,
    pub(super) hidden_pointer  : [i16; 2],
    motion_remainder : [f64; 2],
}

impl Capture {
    pub(super) fn new(view_index: usize, hidden_pointer: [i16; 2], opens_hint: bool) -> Self {
        Self {
            view_index,
            escape_deadline: None,
            hint_until: opens_hint.then(|| Instant::now() + HINT_OPENING),
            hidden_pointer,
            motion_remainder: [0.0; 2],
        }
    }

    /// Starts the hold of Escape that ends the capture on a first press, and stops it on the release.
    pub(super) fn apply_escape_key(&mut self, key: PhysicalKey, is_pressed: bool, is_repeat: bool, now: Instant) {
        if key == PhysicalKey::Code(KeyCode::Escape) && !is_repeat {
            if !is_pressed && self.find_hint_hold_at().is_some_and(|hold_at| now >= hold_at) {
                self.hint_until = self.hint_until.max(Some(now + HINT_LINGER));
            }
            self.escape_deadline = is_pressed.then(|| now + ESCAPE_HOLD);
        }
    }

    pub(super) fn find_hint_hold_at(&self) -> Option<Instant> {
        self.escape_deadline.map(|deadline| deadline - ESCAPE_HOLD + HINT_HOLD)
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

/// The USB HID usage of the place of `physical` on the keyboard, or `None` for a key the table leaves out.
pub(super) fn find_hid_scancode(physical: PhysicalKey) -> Option<u8> {
    let PhysicalKey::Code(code) = physical else {
        return None;
    };
    Some(match code {
        KeyCode::KeyA => key::A,
        KeyCode::KeyB => key::B,
        KeyCode::KeyC => key::C,
        KeyCode::KeyD => key::D,
        KeyCode::KeyE => key::E,
        KeyCode::KeyF => key::F,
        KeyCode::KeyG => key::G,
        KeyCode::KeyH => key::H,
        KeyCode::KeyI => key::I,
        KeyCode::KeyJ => key::J,
        KeyCode::KeyK => key::K,
        KeyCode::KeyL => key::L,
        KeyCode::KeyM => key::M,
        KeyCode::KeyN => key::N,
        KeyCode::KeyO => key::O,
        KeyCode::KeyP => key::P,
        KeyCode::KeyQ => key::Q,
        KeyCode::KeyR => key::R,
        KeyCode::KeyS => key::S,
        KeyCode::KeyT => key::T,
        KeyCode::KeyU => key::U,
        KeyCode::KeyV => key::V,
        KeyCode::KeyW => key::W,
        KeyCode::KeyX => key::X,
        KeyCode::KeyY => key::Y,
        KeyCode::KeyZ => key::Z,
        KeyCode::Digit0 => key::DIGIT_0,
        KeyCode::Digit1 => key::DIGIT_1,
        KeyCode::Digit2 => key::DIGIT_2,
        KeyCode::Digit3 => key::DIGIT_3,
        KeyCode::Digit4 => key::DIGIT_4,
        KeyCode::Digit5 => key::DIGIT_5,
        KeyCode::Digit6 => key::DIGIT_6,
        KeyCode::Digit7 => key::DIGIT_7,
        KeyCode::Digit8 => key::DIGIT_8,
        KeyCode::Digit9 => key::DIGIT_9,
        KeyCode::Enter => key::ENTER,
        KeyCode::Escape => key::ESCAPE,
        KeyCode::Backspace => key::BACKSPACE,
        KeyCode::Tab => key::TAB,
        KeyCode::Space => key::SPACE,
        KeyCode::Minus => key::MINUS,
        KeyCode::Equal => key::EQUAL,
        KeyCode::BracketLeft => key::BRACKET_LEFT,
        KeyCode::BracketRight => key::BRACKET_RIGHT,
        KeyCode::Backslash => key::BACKSLASH,
        KeyCode::Semicolon => key::SEMICOLON,
        KeyCode::Quote => key::QUOTE,
        KeyCode::Backquote => key::BACKQUOTE,
        KeyCode::Comma => key::COMMA,
        KeyCode::Period => key::PERIOD,
        KeyCode::Slash => key::SLASH,
        KeyCode::CapsLock => key::CAPS_LOCK,
        KeyCode::PrintScreen => key::PRINT_SCREEN,
        KeyCode::ScrollLock => key::SCROLL_LOCK,
        KeyCode::Pause => key::PAUSE,
        KeyCode::Insert => key::INSERT,
        KeyCode::Home => key::HOME,
        KeyCode::PageUp => key::PAGE_UP,
        KeyCode::Delete => key::DELETE,
        KeyCode::End => key::END,
        KeyCode::PageDown => key::PAGE_DOWN,
        KeyCode::ArrowRight => key::ARROW_RIGHT,
        KeyCode::ArrowLeft => key::ARROW_LEFT,
        KeyCode::ArrowDown => key::ARROW_DOWN,
        KeyCode::ArrowUp => key::ARROW_UP,
        KeyCode::NumLock => key::NUM_LOCK,
        KeyCode::NumpadDivide => key::NUMPAD_DIVIDE,
        KeyCode::NumpadMultiply => key::NUMPAD_MULTIPLY,
        KeyCode::NumpadSubtract => key::NUMPAD_SUBTRACT,
        KeyCode::NumpadAdd => key::NUMPAD_ADD,
        KeyCode::NumpadEnter => key::NUMPAD_ENTER,
        KeyCode::NumpadDecimal => key::NUMPAD_DECIMAL,
        KeyCode::IntlBackslash => key::INTL_BACKSLASH,
        KeyCode::ContextMenu => key::CONTEXT_MENU,
        KeyCode::NumpadEqual => key::NUMPAD_EQUAL,
        KeyCode::NumpadComma => key::NUMPAD_COMMA,
        KeyCode::IntlRo => key::INTL_RO,
        KeyCode::KanaMode => key::KANA_MODE,
        KeyCode::IntlYen => key::INTL_YEN,
        KeyCode::Convert => key::CONVERT,
        KeyCode::NonConvert => key::NON_CONVERT,
        KeyCode::Lang1 => key::LANG1,
        KeyCode::Lang2 => key::LANG2,
        KeyCode::ControlLeft => key::CONTROL_LEFT,
        KeyCode::ShiftLeft => key::SHIFT_LEFT,
        KeyCode::AltLeft => key::ALT_LEFT,
        KeyCode::SuperLeft => key::SUPER_LEFT,
        KeyCode::ControlRight => key::CONTROL_RIGHT,
        KeyCode::ShiftRight => key::SHIFT_RIGHT,
        KeyCode::AltRight => key::ALT_RIGHT,
        KeyCode::SuperRight => key::SUPER_RIGHT,
        KeyCode::Numpad0 => key::NUMPAD_0,
        KeyCode::Numpad1 => key::NUMPAD_1,
        KeyCode::Numpad2 => key::NUMPAD_2,
        KeyCode::Numpad3 => key::NUMPAD_3,
        KeyCode::Numpad4 => key::NUMPAD_4,
        KeyCode::Numpad5 => key::NUMPAD_5,
        KeyCode::Numpad6 => key::NUMPAD_6,
        KeyCode::Numpad7 => key::NUMPAD_7,
        KeyCode::Numpad8 => key::NUMPAD_8,
        KeyCode::Numpad9 => key::NUMPAD_9,
        KeyCode::F1 => key::F1,
        KeyCode::F2 => key::F2,
        KeyCode::F3 => key::F3,
        KeyCode::F4 => key::F4,
        KeyCode::F5 => key::F5,
        KeyCode::F6 => key::F6,
        KeyCode::F7 => key::F7,
        KeyCode::F8 => key::F8,
        KeyCode::F9 => key::F9,
        KeyCode::F10 => key::F10,
        KeyCode::F11 => key::F11,
        KeyCode::F12 => key::F12,
        KeyCode::F13 => key::F13,
        KeyCode::F14 => key::F14,
        KeyCode::F15 => key::F15,
        KeyCode::F16 => key::F16,
        KeyCode::F17 => key::F17,
        KeyCode::F18 => key::F18,
        KeyCode::F19 => key::F19,
        KeyCode::F20 => key::F20,
        KeyCode::F21 => key::F21,
        KeyCode::F22 => key::F22,
        KeyCode::F23 => key::F23,
        KeyCode::F24 => key::F24,
        _ => return None,
    })
}

/// The `KeyEvent::logical_key` of `logical` in the layout of the keyboard.
pub(super) fn calculate_logical_key(logical: &Key) -> u32 {
    match logical {
        Key::Named(named) => find_named_hid_usage(*named).map_or(0, |usage| key::NAMED_BIT | u32::from(usage)),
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
        (modifiers.shift_key(), key::MOD_SHIFT),
        (modifiers.control_key(), key::MOD_CTRL),
        (modifiers.alt_key(), key::MOD_ALT),
        (modifiers.super_key(), key::MOD_SUPER),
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
    let [delta_x_subpx, delta_y_subpx] = [x, y].map(|axis| {
        (-axis * per_unit * f64::from(SUBPX_PER_UNIT))
            .round()
            .clamp(i32::MIN.into(), i32::MAX.into()) as i32
    });
    WheelEvent {
        delta_x_subpx,
        delta_y_subpx,
        unit,
        ..WheelEvent::default()
    }
}

fn find_named_hid_usage(named: NamedKey) -> Option<u8> {
    Some(match named {
        NamedKey::Enter => key::ENTER,
        NamedKey::Tab => key::TAB,
        NamedKey::Escape => key::ESCAPE,
        NamedKey::Backspace => key::BACKSPACE,
        NamedKey::Delete => key::DELETE,
        NamedKey::Space => key::SPACE,
        NamedKey::ArrowUp => key::ARROW_UP,
        NamedKey::ArrowDown => key::ARROW_DOWN,
        NamedKey::ArrowLeft => key::ARROW_LEFT,
        NamedKey::ArrowRight => key::ARROW_RIGHT,
        NamedKey::Home => key::HOME,
        NamedKey::End => key::END,
        NamedKey::PageUp => key::PAGE_UP,
        NamedKey::PageDown => key::PAGE_DOWN,
        NamedKey::F1 => key::F1,
        NamedKey::F2 => key::F2,
        NamedKey::F3 => key::F3,
        NamedKey::F4 => key::F4,
        NamedKey::F5 => key::F5,
        NamedKey::F6 => key::F6,
        NamedKey::F7 => key::F7,
        NamedKey::F8 => key::F8,
        NamedKey::F9 => key::F9,
        NamedKey::F10 => key::F10,
        NamedKey::F11 => key::F11,
        NamedKey::F12 => key::F12,
        NamedKey::F13 => key::F13,
        NamedKey::F14 => key::F14,
        NamedKey::F15 => key::F15,
        NamedKey::F16 => key::F16,
        NamedKey::F17 => key::F17,
        NamedKey::F18 => key::F18,
        NamedKey::F19 => key::F19,
        NamedKey::F20 => key::F20,
        NamedKey::F21 => key::F21,
        NamedKey::F22 => key::F22,
        NamedKey::F23 => key::F23,
        NamedKey::F24 => key::F24,
        NamedKey::ContextMenu => key::CONTEXT_MENU,
        _ => return None,
    })
}
