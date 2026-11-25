#![no_std]
#![no_main]

use nak_sdk::{Frame, Style, Ui, id, nak_main};

const GREETING: &str = "hello from nak";
const BUTTON: u64 = id("button");

struct App {
    clicks: u32,
}

fn render(frame: &Frame, ui: &mut Ui, app: &mut App) {
    // === Step 1. Read frame input and update app state ===
    if frame.clicked_id() == BUTTON {
        app.clicks += 1;
    }

    // === Step 2. Emit the UI tree ===
    ui.container(Style::new().col().pad(16).gap(8).bg(0x1E1E_2EFF), |ui| {
        ui.text(Style::new().font_size(20).text_color(0xFFFF_FFFF), GREETING);
        let button = Style::new()
            .id(BUTTON)
            .w(120)
            .h(32)
            .bg(0x89B4_FAFF)
            .radius(6);
        ui.element(button);
        let label = Style::new().text_color(0xCDD6_F4FF);
        ui.text(label, ("clicks: ", app.clicks));
        // Cycle A through Z to demonstrate single-character text updates
        ui.text(label, char::from(b'A' + (app.clicks % 26) as u8));
    });
}

// Register render as the entry point, initialize persistent App state, and set the tab title
nak_main!(render, state: App = App { clicks: 0 }, title = "Hello");
