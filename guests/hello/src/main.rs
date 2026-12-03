#![no_std]
#![no_main]

use nak_sdk::{Frame, Style, Ui, hex, id, nak_main};

const GREETING: &str = "hello from nak";
const BUTTON: u64 = id("button");
const PAGE_COLOR: u32 = hex("#1E1E2E");
const TITLE_COLOR: u32 = hex("#FFFFFF");
const BUTTON_COLOR: u32 = hex("#89B4FA");
const LABEL_COLOR: u32 = hex("#CDD6F4");

struct App {
    clicks: u32,
}

fn render(frame: &Frame, ui: &mut Ui, app: &mut App) {
    // === Step 1. Read frame input and update app state ===
    if frame.clicked_id() == BUTTON {
        app.clicks += 1;
    }

    // === Step 2. Emit the UI tree ===
    ui.container(Style::new().pad(16).gap(8).bg(PAGE_COLOR), |ui| {
        ui.text(Style::new().font_size(20).text_color(TITLE_COLOR), GREETING);
        let button = Style::new()
            .id(BUTTON)
            .takes_pointer()
            .w(120)
            .h(32)
            .bg(BUTTON_COLOR)
            .radius(6);
        ui.element(button);
        let label = Style::new().text_color(LABEL_COLOR);
        ui.text(label, ("clicks: ", app.clicks));
        // Cycle A through Z to demonstrate single-character text updates
        ui.text(label, char::from(b'A' + (app.clicks % 26) as u8));
    });
}

// Register render as the entry point, initialize persistent App state, and set the tab title
nak_main!(render, state: App = App { clicks: 0 }, title = "Hello");
