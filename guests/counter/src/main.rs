#![no_std]
#![no_main]

use nak_sdk::{DISABLED_ID, Frame, ICON_MINUS, ICON_PLUS, Style, Ui, Variant, id, nak_main};

const MINUS: u64 = id("minus");
const PLUS: u64 = id("plus");
const RESET: u64 = id("reset");

struct App {
    count: i32,
    presses: u32,
}

fn render(ui: &mut Ui, frame: &Frame, app: &mut App) {
    // === Step 1. Read frame input and update app state ===
    // Handle clicks before emitting elements so every widget below reflects the updated state
    match frame.clicked_id() {
        MINUS => app.count -= 1,
        PLUS => app.count += 1,
        RESET => app.count = 0,
        _ => {}
    }
    // 0 means no interactive element with an id was clicked in this frame
    if frame.clicked_id() != 0 {
        app.presses += 1;
    }

    // === Step 2. Emit the UI tree ===
    // Copy the theme reference once so inner closures stay concise
    let theme = ui.theme;
    let root = Style::new().col().pad(24).gap(16).bg(theme.bg);
    ui.container(root, |ui| {
        ui.text(Style::new().font_size(24), "Counter");
        let panel = ui.style_panel().col().pad(24).gap(16);
        ui.container(panel, |ui| {
            let number = Style::new().font_size(24);
            ui.text(number, app.count);
            ui.container(Style::new().row().center_cross().gap(8), |ui| {
                ui.icon_button(MINUS, ICON_MINUS, Variant::Secondary);
                ui.icon_button(PLUS, ICON_PLUS, Variant::Primary);
                // Passing DISABLED_ID renders the button disabled and stops clicks on it
                let reset = if app.count == 0 { DISABLED_ID } else { RESET };
                ui.button(reset, "Reset", Variant::Ghost);
            });
            let line = Style::new();
            ui.text(line, ("Buttons pressed: ", app.presses));
        });
    });
}

nak_main!(
    render,
    state: App = App { count: 0, presses: 0 },
    title = "Counter"
);
