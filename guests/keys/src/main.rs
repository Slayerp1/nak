#![no_std]
#![no_main]

use nak_sdk::{
    Frame, HID_KEY_A, HID_KEY_ARROW_DOWN, HID_KEY_ARROW_LEFT, HID_KEY_ARROW_RIGHT,
    HID_KEY_ARROW_UP, HID_KEY_BACKSPACE, HID_KEY_D, HID_KEY_E, HID_KEY_ENTER, HID_KEY_ESCAPE,
    HID_KEY_Q, HID_KEY_R, HID_KEY_S, HID_KEY_SHIFT_LEFT, HID_KEY_SPACE, HID_KEY_TAB, HID_KEY_W,
    HID_KEY_Y, POINTER_BUTTON_PRIMARY, POINTER_BUTTON_SECONDARY, Style, TextBuffer, Tone, Ui, id,
    nak_main, read_events, read_input_text,
};

const HINT: &str =
    "Click here to send the keys and the mouse to this pane, and hold Esc to take them back.";
const INPUT_LINE: u64 = id("input_line");
const HOVERED_LABEL: &str = "pointer on the input line";
const NOT_HOVERED_LABEL: &str = "pointer off the input line";
const TYPED_BYTES: usize = 64;
#[rustfmt::skip]
const KEYS: [Key; 18] = [
    Key::new(HID_KEY_W,           "W"),
    Key::new(HID_KEY_A,           "A"),
    Key::new(HID_KEY_S,           "S"),
    Key::new(HID_KEY_D,           "D"),
    Key::new(HID_KEY_ARROW_UP,    "Up"),
    Key::new(HID_KEY_ARROW_DOWN,  "Down"),
    Key::new(HID_KEY_ARROW_LEFT,  "Left"),
    Key::new(HID_KEY_ARROW_RIGHT, "Right"),
    Key::new(HID_KEY_SPACE,       "Space"),
    Key::new(HID_KEY_E,           "E"),
    Key::new(HID_KEY_SHIFT_LEFT,  "Shift"),
    Key::new(HID_KEY_Q,           "Q"),
    Key::new(HID_KEY_R,           "R"),
    Key::new(HID_KEY_ENTER,       "Enter"),
    Key::new(HID_KEY_ESCAPE,      "Esc"),
    Key::new(HID_KEY_TAB,         "Tab"),
    Key::new(HID_KEY_Y,           "Y"),
    Key::new(HID_KEY_BACKSPACE,   "Backspace"),
];
#[rustfmt::skip]
const BUTTONS: [MouseButton; 2] = [
    MouseButton::new(POINTER_BUTTON_PRIMARY,   "Left click"),
    MouseButton::new(POINTER_BUTTON_SECONDARY, "Right click"),
];

struct App {
    buttons: u8,
    motion: [i32; 2],
    wheel: i32,
    typed: TextBuffer<TYPED_BYTES>,
}

struct Key {
    scancode: u8,
    label: &'static str,
}

impl Key {
    const fn new(scancode: u8, label: &'static str) -> Self {
        Self { scancode, label }
    }
}

struct MouseButton {
    bit: u8,
    label: &'static str,
}

impl MouseButton {
    const fn new(bit: u8, label: &'static str) -> Self {
        Self { bit, label }
    }
}

fn render(ui: &mut Ui, frame: &Frame, app: &mut App) {
    // Ask the host to capture keyboard and pointer input when the user clicks this pane
    ui.request_capture();
    read_input(frame, app);
    let theme = ui.theme;
    let page = Style::new()
        .col()
        .expand_w()
        .expand_h()
        .pad(16)
        .gap(12)
        .bg(theme.bg);
    ui.container(page, |ui| {
        ui.text(Style::new().font(20).text_color(theme.text), "Keys");
        let hint = Style::new()
            .wrap()
            .expand_w()
            .font(16)
            .text_color(theme.text_muted);
        ui.text(hint, HINT);
        ui.container(Style::new().row().wrap().expand_w().gap(8), |ui| {
            for key in &KEYS {
                ui.badge(key.label, pick_tone(frame.is_scancode_down(key.scancode)));
            }
            for button in &BUTTONS {
                ui.badge(button.label, pick_tone(app.buttons & button.bit != 0));
            }
        });
        let input_line = Style::new().id(INPUT_LINE).font(16).text_color(theme.text);
        ui.text(
            input_line,
            format_args!(
                "input_flags {:#010x} scancodes {:#018x} {:#018x} buttons {:#04x}",
                frame.input_flags, frame.scancodes_down[0], frame.scancodes_down[1], app.buttons
            ),
        );
        let line = Style::new().font(16).text_color(theme.text);
        ui.text(
            line,
            format_args!(
                "mouse_x {} mouse_y {} motion {} {} wheel {}",
                frame.mouse_x, frame.mouse_y, app.motion[0], app.motion[1], app.wheel
            ),
        );
        ui.text(line, ("typed ", app.typed.as_str()));
        // Querying is_hovered asks the host to re-render when the hovered element changes
        let hover = if ui.is_hovered(INPUT_LINE) {
            HOVERED_LABEL
        } else {
            NOT_HOVERED_LABEL
        };
        ui.text(line, hover);
    });
}

// Drain raw pointer, wheel, and committed text events delivered since the previous frame
fn read_input(frame: &Frame, app: &mut App) {
    for event in read_events(frame) {
        if let Some(pointer) = event.pointer() {
            app.buttons = pointer.buttons;
            app.motion[0] = app.motion[0].wrapping_add(pointer.delta_x);
            app.motion[1] = app.motion[1].wrapping_add(pointer.delta_y);
        } else if let Some(wheel) = event.wheel() {
            app.wheel = app.wheel.wrapping_add(wheel.dy_subpx);
        } else if let Some(text) = event.text_committed() {
            app.typed
                .set(read_input_text(frame, text.text_offset, text.text_len));
        }
    }
}

fn pick_tone(is_held: bool) -> Tone {
    if is_held {
        Tone::Success
    } else {
        Tone::Neutral
    }
}

nak_main!(
    render,
    state: App = App {
        buttons: 0,
        motion: [0; 2],
        wheel: 0,
        typed: TextBuffer::new(),
    },
    title = "Keys"
);
