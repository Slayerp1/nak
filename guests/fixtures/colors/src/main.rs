#![no_std]
#![no_main]

use nak_sdk::{Frame, PickedColor, Style, Ui, id, nak_main};

const FIRST: u64 = id("first");
const SECOND: u64 = id("second");
const GRAY: u32 = 0x8080_80FF;
const HEX_FIELD_OFFSET: u64 = 3;
const SET_ON_ENTER: u32 = 0x3366_99FF;
const WIDTH: u16 = 600;
const BAR_BAND: u16 = 200;

struct App {
    first: PickedColor,
    second: PickedColor,
}

fn render(frame: &Frame, ui: &mut Ui, app: &mut App) {
    if frame.submitted_id() == FIRST + HEX_FIELD_OFFSET {
        app.first.set_rgba(SET_ON_ENTER);
    }
    ui.container(ui.style_page().w(WIDTH), |ui| {
        // A pointer near the top of the pane shows the address bar of nak over the page, so the pickers start under it
        ui.text(Style::new().h(BAR_BAND), "Two color pickers");
        ui.row(Style::new().gap(16), |ui| {
            ui.container(Style::new().w(WIDTH / 3), |ui| {
                ui.color_picker(FIRST, &mut app.first);
            });
            ui.container(Style::new().w(WIDTH / 3), |ui| {
                ui.color_picker(SECOND, &mut app.second);
            });
        });
    });
}

nak_main!(
    render,
    state: App = App {
        first: PickedColor::from_rgba(GRAY),
        second: PickedColor::from_rgba(GRAY)
    },
    title = "Two color pickers"
);
