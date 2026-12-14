#![no_std]
#![no_main]

use nak_sdk::{Frame, Style, Ui, nak_main};

fn render(_frame: &Frame, ui: &mut Ui) {
    ui.container(ui.style_page(), |ui| {
        ui.text(Style::new().font_size(20), "App mode");
    });
}

nak_main!(
    render,
    title = "App mode",
    description = "An app that prefers app mode",
    prefers_app_mode = true
);
