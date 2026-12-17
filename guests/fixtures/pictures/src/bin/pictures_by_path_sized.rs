#![no_std]
#![no_main]

use nak_sdk::{Frame, Style, Ui, nak_main};

const PICTURES: u16 = 500;
const MARK_PATH: &str = "/nak-mark-96.png";

fn render(_frame: &Frame, ui: &mut Ui) {
    let thumbnail = ui.bake(Style::new().w(96).h(96).radius(8).fit_cover());
    ui.container(Style::new().wrap().gap(8), |ui| {
        for index in 0..PICTURES {
            ui.image_path_sized(thumbnail, MARK_PATH, 1280 + index % 13, 960, "");
        }
    });
}

nak_main!(render, title = "500 pictures by path with a size");
