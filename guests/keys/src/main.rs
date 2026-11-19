#![no_std]
#![no_main]

use nak_sdk::{
    FRAME_BUTTON_BACKWARD, FRAME_BUTTON_ENTER, FRAME_BUTTON_FIRE, FRAME_BUTTON_FORWARD,
    FRAME_BUTTON_MAP, FRAME_BUTTON_MENU, FRAME_BUTTON_MENU_BACK, FRAME_BUTTON_NEXT_WEAPON,
    FRAME_BUTTON_PREVIOUS_WEAPON, FRAME_BUTTON_RUN, FRAME_BUTTON_STRAFE_LEFT,
    FRAME_BUTTON_STRAFE_RIGHT, FRAME_BUTTON_TURN_LEFT, FRAME_BUTTON_TURN_RIGHT, FRAME_BUTTON_USE,
    FRAME_BUTTON_YES, FRAME_TYPED_SIZE, FrameContext, Style, TextBuffer, Tone, Ui, id, nak_main,
    typed_text,
};

const HINT: &str =
    "Click here to send the keys and the mouse to this pane, and hold Esc to take them back.";
const INPUT_LINE: u64 = id("input_line");
const HOVERED_LABEL: &str = "pointer on the input line";
const NOT_HOVERED_LABEL: &str = "pointer off the input line";
#[rustfmt::skip]
const BUTTONS: [Button; 16] = [
    Button::new(FRAME_BUTTON_FORWARD,         "Forward (W, Up)"),
    Button::new(FRAME_BUTTON_BACKWARD,        "Backward (S, Down)"),
    Button::new(FRAME_BUTTON_STRAFE_LEFT,     "Strafe left (A)"),
    Button::new(FRAME_BUTTON_STRAFE_RIGHT,    "Strafe right (D)"),
    Button::new(FRAME_BUTTON_TURN_LEFT,       "Turn left (Left)"),
    Button::new(FRAME_BUTTON_TURN_RIGHT,      "Turn right (Right)"),
    Button::new(FRAME_BUTTON_FIRE,            "Fire (Space, left click)"),
    Button::new(FRAME_BUTTON_USE,             "Use (E, right click)"),
    Button::new(FRAME_BUTTON_RUN,             "Run (Shift)"),
    Button::new(FRAME_BUTTON_PREVIOUS_WEAPON, "Previous weapon (Q, wheel up)"),
    Button::new(FRAME_BUTTON_NEXT_WEAPON,     "Next weapon (R, wheel down)"),
    Button::new(FRAME_BUTTON_ENTER,           "Enter (Enter)"),
    Button::new(FRAME_BUTTON_MENU,            "Menu (Esc)"),
    Button::new(FRAME_BUTTON_MAP,             "Map (Tab)"),
    Button::new(FRAME_BUTTON_YES,             "Yes (Y)"),
    Button::new(FRAME_BUTTON_MENU_BACK,       "Menu back (Backspace)"),

];

static TYPED: TextBuffer<FRAME_TYPED_SIZE> = TextBuffer::new();

struct Button {
    bit: u32,
    label: &'static str,
}

impl Button {
    const fn new(bit: u32, label: &'static str) -> Self {
        Self { bit, label }
    }
}

fn render(ui: &mut Ui, frame: &FrameContext) {
    ui.request_capture();
    let typed = typed_text(frame);
    if !typed.is_empty() {
        TYPED.set(typed);
    }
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
            .font(14)
            .text_color(theme.text_muted);
        ui.text(hint, HINT);
        ui.container(Style::new().row().wrap().expand_w().gap(8), |ui| {
            for button in &BUTTONS {
                let tone = if frame.buttons & button.bit != 0 {
                    Tone::Success
                } else {
                    Tone::Neutral
                };
                ui.badge(button.label, tone);
            }
        });
        let input_line = Style::new()
            .id(INPUT_LINE)
            .font(14)
            .text_color(theme.text_muted);
        ui.text(
            input_line,
            format_args!(
                "input_flags {:#010x} buttons {:#010x}",
                frame.input_flags, frame.buttons
            ),
        );
        let mouse = Style::new().font(14).text_color(theme.text_muted);
        ui.text(
            mouse,
            format_args!("mouse_x {} mouse_y {}", frame.mouse_x, frame.mouse_y),
        );
        TYPED.with_str(|text| ui.text(mouse, ("typed ", text)));
        let hover = if ui.is_hovered(INPUT_LINE) {
            HOVERED_LABEL
        } else {
            NOT_HOVERED_LABEL
        };
        ui.text(mouse, hover);
    });
}

nak_main!(render);
