#![no_std]
#![no_main]

use nak_sdk::{Frame, Style, Ui, nak_main};

const MS_PER_SECOND: u64 = 1000;
const MS_PER_MINUTE: i64 = 60_000;
const US_PER_MS: u64 = 1000;
const SECONDS_PER_MINUTE: u64 = 60;
const SECONDS_PER_HOUR: u64 = 60 * SECONDS_PER_MINUTE;
const SECONDS_PER_DAY: u64 = 24 * SECONDS_PER_HOUR;
const TIME_LEN: usize = 8;

struct App {
    utc_offset_minutes: i16,
    time: [u8; TIME_LEN],
    hidden_frames: u32,
}

fn render(frame: &Frame, ui: &mut Ui, app: &mut App) {
    // === Step 1. Read frame input and update app state ===
    // Read the host timezone offset delivered via EnvironmentEvent
    for event in frame.events() {
        if let Some(environment) = event.environment() {
            app.utc_offset_minutes = environment.utc_offset_minutes;
        }
    }
    let local_ms = frame.wall_clock_ms() as i64 + i64::from(app.utc_offset_minutes) * MS_PER_MINUTE;
    let second_of_day = (local_ms.max(0) as u64 / MS_PER_SECOND) % SECONDS_PER_DAY;
    format_time(second_of_day, &mut app.time);
    let time = core::str::from_utf8(&app.time).unwrap_or_default();

    // === Step 2. Update title, schedule next wake, and emit the UI tree ===
    ui.title(time);
    // Schedule the next wake on the exact second boundary even while the tab is hidden
    let left_ms = MS_PER_SECOND - frame.wall_clock_ms() % MS_PER_SECOND;
    ui.request_wake_at(frame.timestamp_us() + left_ms * US_PER_MS);
    // Skip building UI elements while hidden after updating the tab title
    if frame.is_hidden() {
        app.hidden_frames += 1;
        return;
    }
    let theme = ui.theme;
    let root = Style::new().col().pad(24).gap(16).bg(theme.bg);
    ui.container(root, |ui| {
        ui.text(Style::new().font_size(48), time);
        let line = Style::new();
        ui.text(line, ("Hidden frames: ", app.hidden_frames));
    });
}

fn format_time(second_of_day: u64, out: &mut [u8; TIME_LEN]) {
    let parts = [
        second_of_day / SECONDS_PER_HOUR,
        second_of_day / SECONDS_PER_MINUTE % SECONDS_PER_MINUTE,
        second_of_day % SECONDS_PER_MINUTE,
    ];
    for (index, part) in parts.into_iter().enumerate() {
        out[3 * index] = b'0' + (part / 10) as u8;
        out[3 * index + 1] = b'0' + (part % 10) as u8;
        if index < 2 {
            out[3 * index + 2] = b':';
        }
    }
}

nak_main!(
    render,
    state: App = App {
        utc_offset_minutes: 0,
        time: *b"00:00:00",
        hidden_frames: 0,
    },
    title = "Clock"
);
