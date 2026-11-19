#![forbid(unsafe_code)]

use std::mem;
use std::time::{Duration, Instant};

use winit::event::{MouseButton, MouseScrollDelta};
use winit::keyboard::{KeyCode, PhysicalKey};

use nak_abi::{
    FRAME_BUTTON_BACKWARD, FRAME_BUTTON_ENTER, FRAME_BUTTON_FIRE, FRAME_BUTTON_FORWARD,
    FRAME_BUTTON_MAP, FRAME_BUTTON_MENU, FRAME_BUTTON_MENU_BACK, FRAME_BUTTON_NEXT_WEAPON,
    FRAME_BUTTON_PREVIOUS_WEAPON, FRAME_BUTTON_RUN, FRAME_BUTTON_STRAFE_LEFT,
    FRAME_BUTTON_STRAFE_RIGHT, FRAME_BUTTON_TURN_LEFT, FRAME_BUTTON_TURN_RIGHT, FRAME_BUTTON_USE,
    FRAME_BUTTON_YES, FRAME_TYPED_SIZE,
};

const ESCAPE_HOLD: Duration = Duration::from_millis(600);
// KeyCode names the physical key, so W A S D stay on the same keys under a Greek or an AZERTY layout
#[rustfmt::skip]
const BUTTON_INPUTS: [ButtonInput; 21] = [
    ButtonInput::key(KeyCode::KeyW,         FRAME_BUTTON_FORWARD),
    ButtonInput::key(KeyCode::ArrowUp,      FRAME_BUTTON_FORWARD),
    ButtonInput::key(KeyCode::KeyS,         FRAME_BUTTON_BACKWARD),
    ButtonInput::key(KeyCode::ArrowDown,    FRAME_BUTTON_BACKWARD),
    ButtonInput::key(KeyCode::KeyA,         FRAME_BUTTON_STRAFE_LEFT),
    ButtonInput::key(KeyCode::KeyD,         FRAME_BUTTON_STRAFE_RIGHT),
    ButtonInput::key(KeyCode::ArrowLeft,    FRAME_BUTTON_TURN_LEFT),
    ButtonInput::key(KeyCode::ArrowRight,   FRAME_BUTTON_TURN_RIGHT),
    ButtonInput::key(KeyCode::Space,        FRAME_BUTTON_FIRE),
    ButtonInput::key(KeyCode::KeyE,         FRAME_BUTTON_USE),
    ButtonInput::key(KeyCode::ShiftLeft,    FRAME_BUTTON_RUN),
    ButtonInput::key(KeyCode::ShiftRight,   FRAME_BUTTON_RUN),
    ButtonInput::key(KeyCode::KeyQ,         FRAME_BUTTON_PREVIOUS_WEAPON),
    ButtonInput::key(KeyCode::KeyR,         FRAME_BUTTON_NEXT_WEAPON),
    ButtonInput::key(KeyCode::Enter,        FRAME_BUTTON_ENTER),
    ButtonInput::key(KeyCode::Escape,       FRAME_BUTTON_MENU),
    ButtonInput::key(KeyCode::Tab,          FRAME_BUTTON_MAP),
    ButtonInput::key(KeyCode::KeyY,         FRAME_BUTTON_YES),
    ButtonInput::key(KeyCode::Backspace,    FRAME_BUTTON_MENU_BACK),
    ButtonInput::click(MouseButton::Left,   FRAME_BUTTON_FIRE),
    ButtonInput::click(MouseButton::Right,  FRAME_BUTTON_USE),
];
const _: () = assert!(BUTTON_INPUTS.len() <= u32::BITS as usize);

#[rustfmt::skip]
pub(super) struct Capture {
    pub(super) view_index      : usize,
    pub(super) escape_deadline : Option<Instant>,
    pub(super) hidden_pointer  : [i16; 2],
    held_inputs                : u32,
    motion                     : [f64; 2],
    wheel_remainder            : f32,
    pending_notches            : i32,
    is_wheel_lit               : bool,
    typed                      : String,
}

impl Capture {
    pub(super) fn new(view_index: usize, hidden_pointer: [i16; 2]) -> Self {
        Self {
            view_index,
            escape_deadline: None,
            hidden_pointer,
            held_inputs: 0,
            motion: [0.0; 2],
            wheel_remainder: 0.0,
            pending_notches: 0,
            is_wheel_lit: false,
            typed: String::new(),
        }
    }

    pub(super) fn apply_key(
        &mut self,
        key: PhysicalKey,
        is_pressed: bool,
        is_repeat: bool,
    ) -> bool {
        let PhysicalKey::Code(code) = key else {
            return false;
        };
        if is_repeat {
            return false;
        }
        if code == KeyCode::Escape {
            self.escape_deadline = is_pressed.then(|| Instant::now() + ESCAPE_HOLD);
        }
        self.update_held_input(InputSource::Key(code), is_pressed)
    }

    pub(super) fn record_text(&mut self, text: &str) -> bool {
        let queued = self.typed.len();
        self.typed
            .extend(text.chars().filter(|ch| !ch.is_control()));
        self.typed.len() != queued
    }

    pub(super) fn apply_mouse_button(&mut self, button: MouseButton, is_pressed: bool) -> bool {
        self.update_held_input(InputSource::Click(button), is_pressed)
    }

    pub(super) fn record_motion(&mut self, delta_x: f64, delta_y: f64) -> bool {
        let had_motion = self.has_motion();
        self.motion[0] += delta_x;
        self.motion[1] += delta_y;
        !had_motion && self.has_motion()
    }

    pub(super) fn record_wheel(&mut self, delta: MouseScrollDelta, notch_px: f32) -> bool {
        self.wheel_remainder += match delta {
            MouseScrollDelta::LineDelta(_, notches) => notches,
            MouseScrollDelta::PixelDelta(position) => position.y as f32 / notch_px,
        };
        let notches = self.wheel_remainder.trunc();
        self.wheel_remainder -= notches;
        self.pending_notches = self.pending_notches.saturating_sub(notches as i32);
        notches != 0.0
    }

    pub(super) fn has_motion(&self) -> bool {
        self.motion.iter().any(|axis| axis.abs() >= 1.0)
    }

    pub(super) fn has_pending_wheel(&self) -> bool {
        self.pending_notches != 0 || self.is_wheel_lit
    }

    pub(super) fn has_typed_text(&self) -> bool {
        !self.typed.is_empty()
    }

    pub(super) fn copy_typed_text(&self, typed: &mut [u8; FRAME_TYPED_SIZE]) -> u32 {
        let len = self.typed.floor_char_boundary(FRAME_TYPED_SIZE);
        typed[..len].copy_from_slice(&self.typed.as_bytes()[..len]);
        len as u32
    }

    pub(super) fn calculate_frame_motion(&self) -> [i16; 2] {
        self.motion
            .map(|axis| axis.trunc().clamp(i16::MIN.into(), i16::MAX.into()) as i16)
    }

    pub(super) fn calculate_buttons(&self) -> u32 {
        BUTTON_INPUTS
            .iter()
            .enumerate()
            .filter(|&(slot, _)| self.held_inputs & 1 << slot != 0)
            .fold(self.calculate_wheel_button(), |buttons, (_, input)| {
                buttons | input.button
            })
    }

    // A notch reaches the guest as one render with its button lit and the next with it dark, so a guest that reads the edges of the mask sees two notches in a row as two presses
    pub(super) fn finish_render(&mut self) {
        self.motion = self.motion.map(f64::fract);
        self.typed
            .drain(..self.typed.floor_char_boundary(FRAME_TYPED_SIZE));
        self.is_wheel_lit = !self.is_wheel_lit && self.pending_notches != 0;
        if self.is_wheel_lit {
            self.pending_notches -= self.pending_notches.signum();
        }
    }

    fn calculate_wheel_button(&self) -> u32 {
        if self.is_wheel_lit {
            return 0;
        }
        match self.pending_notches.signum() {
            1 => FRAME_BUTTON_NEXT_WEAPON,
            -1 => FRAME_BUTTON_PREVIOUS_WEAPON,
            _ => 0,
        }
    }

    fn update_held_input(&mut self, source: InputSource, is_pressed: bool) -> bool {
        let Some(slot) = BUTTON_INPUTS
            .iter()
            .position(|input| input.source == source)
        else {
            return false;
        };
        let bit = 1 << slot;
        let held_inputs = if is_pressed {
            self.held_inputs | bit
        } else {
            self.held_inputs & !bit
        };
        mem::replace(&mut self.held_inputs, held_inputs) != held_inputs
    }
}

struct ButtonInput {
    source: InputSource,
    button: u32,
}

impl ButtonInput {
    const fn key(code: KeyCode, button: u32) -> Self {
        Self {
            source: InputSource::Key(code),
            button,
        }
    }

    const fn click(mouse_button: MouseButton, button: u32) -> Self {
        Self {
            source: InputSource::Click(mouse_button),
            button,
        }
    }
}

#[derive(PartialEq)]
enum InputSource {
    Key(KeyCode),
    Click(MouseButton),
}
