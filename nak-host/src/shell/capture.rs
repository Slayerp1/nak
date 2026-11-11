#![forbid(unsafe_code)]

use std::mem;
use std::time::{Duration, Instant};

use winit::keyboard::{KeyCode, PhysicalKey};

use nak_abi::{
    FRAME_BUTTON_BACKWARD, FRAME_BUTTON_ENTER, FRAME_BUTTON_FIRE, FRAME_BUTTON_FORWARD,
    FRAME_BUTTON_MAP, FRAME_BUTTON_MENU, FRAME_BUTTON_MENU_BACK, FRAME_BUTTON_NEXT_WEAPON,
    FRAME_BUTTON_PREVIOUS_WEAPON, FRAME_BUTTON_RUN, FRAME_BUTTON_STRAFE_LEFT,
    FRAME_BUTTON_STRAFE_RIGHT, FRAME_BUTTON_TURN_LEFT, FRAME_BUTTON_TURN_RIGHT, FRAME_BUTTON_USE,
    FRAME_BUTTON_YES, FRAME_STATUS_HAS_CAPTURE,
};

const ESCAPE_HOLD: Duration = Duration::from_millis(600);
// @INVARIANT KeyCode names the physical key, so W A S D stay on the same keys under a Greek or an AZERTY layout
const BUTTON_KEYS: [ButtonKey; 19] = [
    ButtonKey::new(KeyCode::KeyW, FRAME_BUTTON_FORWARD),
    ButtonKey::new(KeyCode::ArrowUp, FRAME_BUTTON_FORWARD),
    ButtonKey::new(KeyCode::KeyS, FRAME_BUTTON_BACKWARD),
    ButtonKey::new(KeyCode::ArrowDown, FRAME_BUTTON_BACKWARD),
    ButtonKey::new(KeyCode::KeyA, FRAME_BUTTON_STRAFE_LEFT),
    ButtonKey::new(KeyCode::KeyD, FRAME_BUTTON_STRAFE_RIGHT),
    ButtonKey::new(KeyCode::ArrowLeft, FRAME_BUTTON_TURN_LEFT),
    ButtonKey::new(KeyCode::ArrowRight, FRAME_BUTTON_TURN_RIGHT),
    ButtonKey::new(KeyCode::Space, FRAME_BUTTON_FIRE),
    ButtonKey::new(KeyCode::KeyE, FRAME_BUTTON_USE),
    ButtonKey::new(KeyCode::ShiftLeft, FRAME_BUTTON_RUN),
    ButtonKey::new(KeyCode::ShiftRight, FRAME_BUTTON_RUN),
    ButtonKey::new(KeyCode::KeyQ, FRAME_BUTTON_PREVIOUS_WEAPON),
    ButtonKey::new(KeyCode::KeyR, FRAME_BUTTON_NEXT_WEAPON),
    ButtonKey::new(KeyCode::Enter, FRAME_BUTTON_ENTER),
    ButtonKey::new(KeyCode::Escape, FRAME_BUTTON_MENU),
    ButtonKey::new(KeyCode::Tab, FRAME_BUTTON_MAP),
    ButtonKey::new(KeyCode::KeyY, FRAME_BUTTON_YES),
    ButtonKey::new(KeyCode::Backspace, FRAME_BUTTON_MENU_BACK),
];
const _: () = assert!(BUTTON_KEYS.len() <= u32::BITS as usize);

pub(super) struct Capture {
    pub(super) view_index: usize,
    pub(super) escape_deadline: Option<Instant>,
    held_keys: u32,
}

impl Capture {
    pub(super) fn new(view_index: usize) -> Self {
        Self {
            view_index,
            escape_deadline: None,
            held_keys: 0,
        }
    }

    pub(super) fn apply_key(
        &mut self,
        key: PhysicalKey,
        is_pressed: bool,
        is_repeat: bool,
    ) -> bool {
        let Some(slot) = BUTTON_KEYS
            .iter()
            .position(|button_key| PhysicalKey::Code(button_key.code) == key)
        else {
            return false;
        };
        if is_repeat {
            return false;
        }
        if key == PhysicalKey::Code(KeyCode::Escape) {
            self.escape_deadline = is_pressed.then(|| Instant::now() + ESCAPE_HOLD);
        }
        let bit = 1 << slot;
        let held_keys = if is_pressed {
            self.held_keys | bit
        } else {
            self.held_keys & !bit
        };
        mem::replace(&mut self.held_keys, held_keys) != held_keys
    }

    pub(super) fn calculate_status_flags(&self) -> u32 {
        BUTTON_KEYS
            .iter()
            .enumerate()
            .filter(|&(slot, _)| self.held_keys & 1 << slot != 0)
            .fold(FRAME_STATUS_HAS_CAPTURE, |buttons, (_, key)| {
                buttons | key.button
            })
    }
}

struct ButtonKey {
    code: KeyCode,
    button: u32,
}

impl ButtonKey {
    const fn new(code: KeyCode, button: u32) -> Self {
        Self { code, button }
    }
}
