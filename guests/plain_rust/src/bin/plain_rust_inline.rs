#![no_std]
#![no_main]

use nak_sdk::{Frame, Style, Tone, Ui, Variant, id, item_id, nak_main};

const CARD_COUNT: u32 = 1_000;
const TITLES: [&str; 4] = ["Requests", "Latency", "Disk", "Workers"];

struct App {
    is_live: bool,
    is_virtual: bool,
    is_compact: bool,
    step: u32,
}

fn render(ui: &mut Ui, _frame: &Frame, app: &mut App) {
    let theme = ui.theme;
    ui.container(Style::new().col().scroll_y().bg(theme.bg), |ui| {
        ui.container(Style::new().row().gap(8), |ui| {
            ui.toggle(id("live"), "Live", app.is_live);
            ui.toggle(id("virtual"), "Virtual", app.is_virtual);
            ui.checkbox(id("compact"), "Compact", app.is_compact);
        });
        ui.container(Style::new().row().wrap().gap(8), |ui| {
            for index in 0..CARD_COUNT {
                let permille = ((index.wrapping_add(app.step) * 37) % 1001) as u16;
                let panel = ui.style_panel().col().w(200).pad(8).gap(6);
                ui.container(panel, |ui| {
                    ui.container(Style::new().row().expand_w().gap(6), |ui| {
                        ui.text(Style::new().expand_w(), TITLES[(index as usize) & 3]);
                        ui.text(ui.style_badge(Tone::Success), "ok");
                    });
                    ui.text(Style::new().font_size(20), index.wrapping_add(app.step));
                    ui.progress_bar(permille, Tone::Success);
                    ui.container(Style::new().row().gap(6), |ui| {
                        let open = ui.style_button(item_id("open", index), Variant::Secondary);
                        ui.text(open, "Open");
                    });
                });
            }
        });
    });
}

nak_main!(
    render,
    state: App = App {
        is_live: false,
        is_virtual: false,
        is_compact: true,
        step: 0,
    },
    title = "Plain Rust, inline"
);
