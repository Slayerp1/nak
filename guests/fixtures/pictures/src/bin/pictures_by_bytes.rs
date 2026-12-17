#![no_std]
#![no_main]

use nak_sdk::{Frame, Style, Ui, nak_main};

const PICTURES: u32 = 500;
const MARK: &[u8] = include_bytes!("../../../../showcase/assets/nak-mark-96.png");

fn render(_frame: &Frame, ui: &mut Ui) {
    let thumbnail = ui.bake(Style::new().w(96).h(96).radius(8).fit_cover());
    ui.container(Style::new().wrap().gap(8), |ui| {
        for _ in 0..PICTURES {
            ui.image_bytes(thumbnail, MARK, "");
        }
    });
}

nak_main!(render, title = "500 pictures by bytes");
