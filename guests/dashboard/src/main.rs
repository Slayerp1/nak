#![no_std]
#![no_main]

use nak_sdk::{FrameContext, MB, Style, Tone, Ui, Variant, id_idx, nak_main};

const CARD_COUNT: u32 = 10_000;
const CARD_COUNT_LABEL: &str = "10000 cards";
const CARD_WIDTH: u16 = 220;
const CARD_PADDING: u16 = 12;
const CARD_INNER_WIDTH: u16 = CARD_WIDTH - 2 * CARD_PADDING;
const OPEN_ID_NAME: &str = "open";
const TITLES: [&str; 8] = [
    "Requests",
    "Latency",
    "Errors",
    "Queue depth",
    "Cache hits",
    "Throughput",
    "Sessions",
    "Disk usage",
];
const RISING_DELTAS: [&str; 4] = ["+0.4%", "+1.2%", "+3.8%", "+9.1%"];
const FALLING_DELTAS: [&str; 4] = ["-0.3%", "-1.7%", "-4.2%", "-8.6%"];
const HEALTHY: Status = Status {
    tone: Tone::Success,
    label: "ok",
};
const WATCHED: Status = Status {
    tone: Tone::Warning,
    label: "watch",
};
const ALERTING: Status = Status {
    tone: Tone::Danger,
    label: "alert",
};

fn render(ui: &mut Ui, _ctx: &FrameContext) {
    let theme = ui.theme;
    ui.container(Style::new().col().bg(theme.bg), |ui| {
        let page = Style::new().col().expand_w().pad(16).gap(12);
        ui.container(page, |ui| {
            ui.container(Style::new().row().center_cross().gap(12), |ui| {
                ui.text(Style::new().font(20).text_color(theme.text), "Dashboard");
                let count = Style::new().font(14).text_color(theme.text_muted);
                ui.text(count, CARD_COUNT_LABEL);
            });
            let grid = Style::new().row().wrap().expand_w().gap(12);
            ui.container(grid, |ui| {
                for index in 0..CARD_COUNT {
                    write_card(ui, index);
                }
            });
        });
    });
}

fn write_card(ui: &mut Ui, index: u32) {
    let theme = ui.theme;
    let value = index.wrapping_mul(7919) % 100_000;
    let permille = (index.wrapping_mul(37) % 1001) as u16;
    let status = pick_status(permille);
    let slot = index as usize % RISING_DELTAS.len();
    let rising = !index.is_multiple_of(3);
    let delta = if rising {
        RISING_DELTAS[slot]
    } else {
        FALLING_DELTAS[slot]
    };
    let delta_color = if rising { theme.success } else { theme.danger };
    let panel = ui
        .style_panel()
        .col()
        .w(CARD_WIDTH)
        .pad(CARD_PADDING)
        .gap(8);
    ui.container(panel, |ui| {
        ui.container(Style::new().row().center_cross().gap(8), |ui| {
            let title = Style::new().expand_w().font(16).text_color(theme.text);
            ui.text(title, TITLES[index as usize % TITLES.len()]);
            ui.badge(status.label, status.tone);
        });
        let value_style = Style::new().font(24).text_color(theme.text);
        ui.text(value_style, value);
        ui.text(Style::new().font(14).text_color(delta_color), delta);
        ui.progress_bar(CARD_INNER_WIDTH, permille, status.tone);
        ui.container(Style::new().row().gap(8), |ui| {
            ui.button(id_idx(OPEN_ID_NAME, index), "Open", Variant::Secondary);
        });
    });
}

fn pick_status(permille: u16) -> Status {
    if permille < 600 {
        HEALTHY
    } else if permille < 850 {
        WATCHED
    } else {
        ALERTING
    }
}

#[derive(Copy, Clone)]
struct Status {
    tone: Tone,
    label: &'static str,
}

nak_main!(render, frame_arena_size = 6 * MB);
