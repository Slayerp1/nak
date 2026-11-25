#![no_std]
#![no_main]

use nak_sdk::{Frame, Style, Tone, Ui, Variant, id, nak_main};

const PAUSE: u64 = id("pause");
const RESTART: u64 = id("restart");
const MAX_STEP_US: u64 = 100_000;
const SWEEP_US: u64 = 1_000_000;
const FILL_US: u64 = 3_000_000;
const SPIN_STEP_US: u64 = 125_000;
const SPINNER: [char; 4] = ['|', '/', '-', '\\'];
const TRACK_WIDTH: u16 = 400;
const DOT_SIZE: u16 = 24;
const PLAY_WIDTH: u16 = 80;
const TRAVEL: u64 = (TRACK_WIDTH - DOT_SIZE) as u64;

struct App {
    running: bool,
    elapsed_us: u64,
    last_us: u64,
}

fn render(ui: &mut Ui, frame: &Frame, app: &mut App) {
    // === Step 1. Read frame input and update app state ===
    if app.running {
        // Clamp each frame step so a paused or hidden tab never causes a large jump
        app.elapsed_us += (frame.timestamp_us() - app.last_us).min(MAX_STEP_US);
    }
    app.last_us = frame.timestamp_us();
    match frame.clicked_id() {
        PAUSE => app.running = !app.running,
        RESTART => app.elapsed_us = 0,
        _ => {}
    }

    // === Step 2. Request host wakes and emit the UI tree ===
    if app.running {
        // Request the next frame while running so the host keeps animating
        ui.request_redraw();
    }
    let theme = ui.theme;
    let root = Style::new().col().pad(24).gap(16).bg(theme.bg);
    ui.container(root, |ui| {
        ui.text(Style::new().font_size(24), "Animation");
        let panel = ui.style_panel().col().w(TRACK_WIDTH + 48).pad(24).gap(16);
        ui.container(panel, |ui| {
            write_clock(ui, app.elapsed_us);
            write_track(ui, app.elapsed_us);
            let fill = (app.elapsed_us % FILL_US * 1000 / FILL_US) as u16;
            ui.progress_bar(fill, Tone::Info);
            ui.container(Style::new().row().gap(8), |ui| {
                let label = if app.running { "Pause" } else { "Play" };
                let play = ui.style_button(PAUSE, Variant::Primary).w(PLAY_WIDTH);
                ui.text(play, label);
                ui.button(RESTART, "Restart", Variant::Secondary);
            });
        });
    });
}

fn write_clock(ui: &mut Ui, elapsed_us: u64) {
    let tenths = elapsed_us / 100_000;
    let seconds = (tenths / 10) as u32;
    let digit = char::from(b'0' + (tenths % 10) as u8);
    let spinner = SPINNER[(elapsed_us / SPIN_STEP_US) as usize % SPINNER.len()];
    let number = Style::new().font_size(24);
    ui.container(Style::new().row().center_cross().gap(16), |ui| {
        ui.text(number.w(DOT_SIZE), spinner);
        ui.text(number, (seconds, '.', digit, " s"));
    });
}

fn write_track(ui: &mut Ui, elapsed_us: u64) {
    let theme = ui.theme;
    let phase = elapsed_us % (2 * SWEEP_US);
    let along = if phase < SWEEP_US {
        phase
    } else {
        2 * SWEEP_US - phase
    };
    let x = (along * TRAVEL / SWEEP_US) as u16;
    let offset = i32::from(x) - (TRAVEL / 2) as i32;
    let track = Style::new()
        .row()
        .w(TRACK_WIDTH)
        .h(DOT_SIZE)
        .radius(DOT_SIZE / 2)
        .bg(theme.surface_active);
    ui.container(track, |ui| {
        ui.element(Style::new().w(x));
        let dot = Style::new()
            .w(DOT_SIZE)
            .h(DOT_SIZE)
            .radius(DOT_SIZE / 2)
            .bg(theme.primary);
        ui.element(dot);
    });
    let line = Style::new();
    ui.text(line, ("Offset from the middle: ", offset, " px"));
}

nak_main!(
    render,
    state: App = App {
        running: true,
        elapsed_us: 0,
        last_us: 0,
    },
    title = "Animation"
);
