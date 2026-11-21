#![no_std]
#![no_main]

use nak_sdk::{FrameContext, Style, Ui, id, nak_main};

const GREETING: &str = "hello from nak";
const BUTTON: u64 = id("button");

struct App {
    clicks: u32,
}

fn render(ui: &mut Ui, _ctx: &FrameContext, app: &mut App) {
    ui.container(Style::new().col().pad(16).gap(8).bg(0x1E1E_2EFF), |ui| {
        ui.text(Style::new().font(20).text_color(0xFFFF_FFFF), GREETING);
        let button = Style::new()
            .id(BUTTON)
            .w(120)
            .h(32)
            .bg(0x89B4_FAFF)
            .radius(6);
        if ui.element(button).clicked {
            app.clicks += 1;
        }
        let label = Style::new().font(16).text_color(0xCDD6_F4FF);
        ui.text(label, ("clicks: ", app.clicks));
        ui.text(label, char::from(b'A' + (app.clicks % 26) as u8));
    });
}

nak_main!(render, state: App = App { clicks: 0 }, title = "Hello");
