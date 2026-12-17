#![no_std]
#![no_main]

use nak_sdk::{Frame, Style, Ui, nak_main};

fn render(_frame: &Frame, ui: &mut Ui) {
    ui.container(Style::new().gap(8), |ui| {
        ui.image_path_sized(Style::new(), "/held.png", 120, 80, "");
        ui.image_path_sized(Style::new(), "/broken.png", 60, 40, "");
    });
}

nak_main!(render, title = "Pictures by path with a size");
