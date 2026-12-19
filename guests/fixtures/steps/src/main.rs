#![no_std]
#![no_main]

use nak_sdk::{Frame, Style, Ui, id, nak_main};

const VALUES: [u16; 5] = [50, 100, 125, 150, 400];
const BY_VALUE: u64 = id("by_value");
const EVENLY: u64 = id("evenly");
const WIDTH: u16 = 600;
const BAR_BAND: u16 = 200;

struct App {
    by_value: usize,
    evenly: usize,
}

fn render(_frame: &Frame, ui: &mut Ui, app: &mut App) {
    ui.container(ui.style_page().w(WIDTH), |ui| {
        // A pointer near the top of the pane shows the address bar of nak over the page, so the sliders start under it
        ui.text(Style::new().h(BAR_BAND), "Sliders with steps");
        ui.slider_steps(BY_VALUE, &mut app.by_value, &VALUES);
        ui.slider_steps(EVENLY, &mut app.evenly, &VALUES).evenly();
    });
}

nak_main!(
    render,
    state: App = App {
        by_value: 0,
        evenly: 0
    },
    title = "Sliders with steps"
);
