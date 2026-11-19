#![no_std]
#![no_main]

use nak_sdk::{
    FrameContext, ICON_MINUS, ICON_PLUS, Style, Ui, Variant, id, nak_main, pick_icon_text,
};

const MINUS: u64 = id("minus");
const PLUS: u64 = id("plus");
const RESET: u64 = id("reset");

struct App {
    count: i32,
    presses: u32,
}

fn render(ui: &mut Ui, frame: &FrameContext, app: &mut App) {
    match frame.clicked_id {
        MINUS => app.count -= 1,
        PLUS => app.count += 1,
        RESET => app.count = 0,
        _ => {}
    }
    if frame.clicked_id != 0 {
        app.presses += 1;
    }
    let theme = ui.theme;
    let root = Style::new().col().pad(24).gap(16).bg(theme.bg);
    ui.container(root, |ui| {
        ui.text(Style::new().font(24).text_color(theme.text), "Counter");
        let panel = ui.style_panel().col().pad(24).gap(16);
        ui.container(panel, |ui| {
            let number = Style::new().font(24).text_color(theme.text);
            ui.text(number, app.count);
            ui.container(Style::new().row().center_cross().gap(8), |ui| {
                ui.button(MINUS, pick_icon_text(ICON_MINUS), Variant::Secondary);
                ui.button(PLUS, pick_icon_text(ICON_PLUS), Variant::Primary);
                let reset = if app.count == 0 { 0 } else { RESET };
                ui.button(reset, "Reset", Variant::Ghost);
            });
            let line = Style::new().font(16).text_color(theme.text);
            ui.text(line, ("Buttons pressed: ", app.presses));
        });
    });
}

nak_main!(render, state: App = App { count: 0, presses: 0 });
